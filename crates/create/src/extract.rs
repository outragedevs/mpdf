//! Export a PDF ▸ Image ▸ Export all images, and Edit ▸ Save image as: the images that pages
//! use, as files. JPEG images are written unchanged where a viewer of the file shows what the
//! page shows; other images, and JPEG images with transparency or that the page reads otherwise
//! than a viewer of the file would (CMYK samples, a colour transform or `/Decode` of the PDF's
//! own), are decoded and written as PNG with their soft mask, stencil mask or colour key as
//! alpha. Images PdfCraft can't decode yet (JPEG 2000, separations) are reported, never
//! silently left out.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use pdfcraft_cos::{Dict, Document, ImageBudget, MAX_DECODED, ObjRef, Object, Stream};
use pdfcraft_filters::FilterError;

/// One image, ready to write.
#[derive(Clone, Debug, PartialEq)]
pub struct ExtractedImage {
    /// 0-based page the image was first found on.
    pub page: usize,
    pub object: ObjRef,
    pub width: u32,
    pub height: u32,
    /// "jpg" or "png".
    pub extension: &'static str,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImageExport {
    pub images: Vec<ExtractedImage>,
    /// Images left out: (page, object, why).
    pub skipped: Vec<(usize, ObjRef, String)>,
}

/// Images larger than this many pixels are skipped (memory).
const MAX_PIXELS: u64 = 100_000_000;

/// What one export may hold of the files it makes: they are all in memory until it ends, and a file
/// of a few KB can make gigabytes of PNG. Images past it are left out, with the reason.
const MAX_EXPORT_BYTES: usize = 2 << 30;

/// What an export of a file of `file_bytes` may hold: twice the file if that is more than
/// [`MAX_EXPORT_BYTES`], so that a file of large images is exported whole.
pub(crate) fn export_bytes(file_bytes: usize) -> usize {
    MAX_EXPORT_BYTES.max(file_bytes.saturating_mul(2))
}

/// The images of `pages` (0-based; each image once, on the first page using it), skipping
/// those with fewer than `min_side` pixels on their shorter side.
pub fn extract_images(doc: &Document, pages: &[usize], min_side: u32) -> ImageExport {
    extract_images_within(doc, pages, min_side, &mut ImageBudget::new(doc), export_bytes(doc.bytes().len()))
}

/// [`extract_images`] within `budget`, and holding `max_bytes` of files. An image past either is
/// left out, with the reason.
pub(crate) fn extract_images_within(doc: &Document, pages: &[usize], min_side: u32, budget: &mut ImageBudget, max_bytes: usize) -> ImageExport {
    let all = pdfcraft_model::pages(doc);
    let mut out = ImageExport::default();
    let mut seen = HashSet::new();
    let mut held = 0usize;
    for &p in pages {
        let Some(page) = all.get(p) else { continue };
        for (r, context) in drawn(doc, &page.dict) {
            if !seen.insert(r) {
                continue;
            }
            let obj = doc.get(r);
            let Object::Stream(s) = &*obj else { continue };
            let (w, h) = (s.dict.int(b"Width").unwrap_or(0), s.dict.int(b"Height").unwrap_or(0));
            if w <= 0 || h <= 0 || (w.min(h) as u64) < min_side as u64 {
                continue;
            }
            if held >= max_bytes {
                out.skipped.push((p, r, "more images than one export can hold".into()));
                continue;
            }
            match image(doc, s, &context, budget) {
                Ok((extension, data)) => {
                    held = held.saturating_add(data.len());
                    out.images.push(ExtractedImage { page: p, object: r, width: w as u32, height: h as u32, extension, data });
                }
                Err(why) => out.skipped.push((p, r, why)),
            }
        }
    }
    out
}

/// One image XObject as a file: JPEG as is, else PNG ("Save image as"). Its named colour space
/// and the default colour spaces are read in the resources of the first page that draws it.
pub fn image_file(doc: &Document, image: ObjRef) -> Result<(&'static str, Vec<u8>), String> {
    image_file_within(doc, image, &mut ImageBudget::new(doc))
}

/// [`image_file`] within `budget`, for a caller making a file of many images.
pub fn image_file_within(doc: &Document, image: ObjRef, budget: &mut ImageBudget) -> Result<(&'static str, Vec<u8>), String> {
    image_file_drawn(doc, image, budget, || first_context(doc, image))
}

/// [`image_file`] for the image as page `page` (0-based) draws it: its colour space read in that
/// page's resources.
pub fn page_image_file_within(doc: &Document, page: usize, image: ObjRef, budget: &mut ImageBudget) -> Result<(&'static str, Vec<u8>), String> {
    image_file_drawn(doc, image, budget, || PageImages::of(doc, page).contexts.remove(&image))
}

/// The images a page draws, each with the resources it is drawn with there, found once for a
/// caller making files of many of them ([`page_image_file_in`]). Finding them for each image
/// instead goes through the page's resources once an image, which on a page of thousands of
/// images is millions of steps that no image allowance pays for.
#[derive(Debug, Default)]
pub struct PageImages {
    contexts: HashMap<ObjRef, Arc<Context>>,
}

impl PageImages {
    /// The images page `page` (0-based) draws; none for a page that isn't there.
    pub fn of(doc: &Document, page: usize) -> Self {
        let mut contexts = HashMap::new();
        if let Some(page) = pdfcraft_model::page_at(doc, page) {
            for (image, context) in drawn(doc, &page.dict) {
                // Where it is drawn first, as the page's resources list it.
                contexts.entry(image).or_insert(context);
            }
        }
        Self { contexts }
    }

    /// How many copies of resources the images hold between them.
    #[cfg(test)]
    pub(crate) fn copies(&self) -> usize {
        self.contexts.values().map(|c| Arc::as_ptr(c).cast::<Dict>() as usize).collect::<HashSet<_>>().len()
    }
}

/// [`page_image_file_within`] for an image of the page `page` holds.
pub fn page_image_file_in(doc: &Document, page: &PageImages, image: ObjRef, budget: &mut ImageBudget) -> Result<(&'static str, Vec<u8>), String> {
    image_file_drawn(doc, image, budget, || page.contexts.get(&image).cloned())
}

/// The file of `image`, its device colour space read in the resources `context` gives (none: it
/// is drawn with none).
fn image_file_drawn(
    doc: &Document,
    image: ObjRef,
    budget: &mut ImageBudget,
    context: impl FnOnce() -> Option<Arc<Context>>,
) -> Result<(&'static str, Vec<u8>), String> {
    match &*doc.get(image) {
        Object::Stream(s) if s.dict.name(b"Subtype") == Some(b"Image") => {
            // The resources matter only to a device space, which their default replaces.
            let named = s.dict.get(b"ColorSpace").map(|c| doc.resolve(c)).is_some_and(|c| device_family(&c).is_some());
            let context = if named { context() } else { None };
            self::image(doc, s, context.as_deref().unwrap_or(&[]), budget)
        }
        _ => Err("not an image".into()),
    }
}

/// The image XObjects page dictionary `page` draws, through form XObjects, as [`collect`] finds them.
fn drawn(doc: &Document, page: &Dict) -> Vec<(ObjRef, Arc<Context>)> {
    let mut out = Vec::new();
    if let Some(res) = page.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()) {
        collect(doc, &res, &[], 0, &mut HashSet::new(), &mut out);
    }
    out
}

/// The image XObjects reachable from `res`, through form XObjects, in resource order, each with
/// the resources it is drawn with ([`Context`]); `outer` holds those of what draws `res`. The
/// images of one resource dictionary share one copy of them: a copy for each would be as many
/// copies of a dictionary naming every image, which on a page of thousands is gigabytes.
fn collect(doc: &Document, res: &Dict, outer: &Context, depth: usize, forms: &mut HashSet<ObjRef>, out: &mut Vec<(ObjRef, Arc<Context>)>) {
    if depth > 12 {
        return;
    }
    let context: Arc<Context> = std::iter::once(res.clone()).chain(outer.iter().cloned()).collect();
    let Some(xobjects) = res.get(b"XObject").map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned()) else { return };
    for (_, v) in xobjects.iter() {
        let Some(r) = v.as_ref() else { continue };
        let obj = doc.get(r);
        let Object::Stream(s) = &*obj else { continue };
        match s.dict.name(b"Subtype") {
            Some(b"Image") => out.push((r, Arc::clone(&context))),
            Some(b"Form") if forms.insert(r) => match s.dict.get(b"Resources").map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned()) {
                Some(inner) => collect(doc, &inner, &context, depth + 1, forms, out),
                // A form without resources of its own draws with those of what draws it.
                None => collect(doc, &Dict::new(), &context, depth + 1, forms, out),
            },
            _ => {}
        }
    }
}

/// The resources image `image` is drawn with on the first page that draws it (none: it is drawn
/// by no page's content, nor a form of it).
fn first_context(doc: &Document, image: ObjRef) -> Option<Arc<Context>> {
    pdfcraft_model::pages(doc).iter().find_map(|page| drawn(doc, &page.dict).into_iter().find(|(r, _)| *r == image).map(|(_, c)| c))
}

fn filters(s: &Stream) -> Vec<Vec<u8>> {
    match s.dict.get(b"Filter") {
        Some(Object::Name(n)) => vec![n.to_vec()],
        Some(Object::Array(a)) => a.iter().filter_map(|f| f.as_name().map(<[u8]>::to_vec)).collect(),
        _ => Vec::new(),
    }
}

/// The samples of image `s`, decoded ([`ImageBudget::decode`]): through its filters, with a
/// `/DecodeParms` dictionary given by reference, or as an array's entry, or with numbers inside by
/// reference, read too (a predictor given so would otherwise be lost); a CCITT fax or JBIG2 image
/// through its decoder too, behind other filters as well, a JBIG2 image with its `/JBIG2Globals`.
/// A JBIG2 page has to be the image's size, which the caller checked against the export's limit,
/// before the page is decoded.
fn decoded(doc: &Document, s: &Stream, budget: &mut ImageBudget) -> Result<Vec<u8>, String> {
    budget.decode(doc, s, MAX_DECODED).map_err(|e| e.to_string())
}

/// The file for one image: its JPEG data as is, or a PNG. An image with transparency (a soft
/// mask, a stencil `/Mask` or a colour-key `/Mask`) is always a PNG with that transparency as
/// alpha, JPEG images included, so cut-out images keep their transparent background. A JPEG is
/// written as is only where a decoder reading the file by itself shows what the page shows
/// ([`jpeg_reads_as_the_page`]); otherwise it is decoded as the page reads it, or left out when
/// it can't be.
fn image(doc: &Document, s: &Stream, context: &Context, budget: &mut ImageBudget) -> Result<(&'static str, Vec<u8>), String> {
    let f = filters(s);
    let jpeg = matches!(f.last().map(Vec::as_slice), Some(b"DCTDecode" | b"DCT"));
    if matches!(f.last().map(Vec::as_slice), Some(b"JPXDecode")) {
        return Err("JPEG 2000 images can't be exported yet".into());
    }
    // The JPEG decoder and as-is export below both need the unwrapped JPEG bytes.
    let jpeg_data = if jpeg { jpeg_bytes(doc, s, budget)? } else { std::borrow::Cow::Borrowed(s.raw.as_ref()) };
    let as_is = || Ok(("jpg", jpeg_data.to_vec()));
    let (w, h) = (s.dict.int(b"Width").unwrap_or(0), s.dict.int(b"Height").unwrap_or(0));
    let mask = s.dict.get(b"ImageMask").is_some_and(|m| matches!(&*doc.resolve(m), Object::Bool(true)));
    // Keep the existing JPEG and stencil-mask Decode handling separate from lossless colour images.
    let endpoint = |value: Option<&Object>| value.map(|v| doc.resolve(v)).and_then(|v| v.as_f64()).filter(|v| v.is_finite());
    let inverted = (jpeg || mask)
        && s.dict
            .get(b"Decode")
            .map(|d| doc.resolve(d))
            // Both ends have to be finite numbers, as for lossless images, or the default mapping stands.
            .and_then(|d| {
                let a = d.as_array()?;
                Some(endpoint(a.first())? > endpoint(a.get(1))?)
            })
            .unwrap_or(false);
    let entry = if jpeg { colour_transform(doc, s) } else { None };
    let colour_space = image_space(doc, s);
    // Written as is, a file has no transparency: an image with a mask is never written so, even
    // where its mask can't be read (it is then drawn opaque, as other images are).
    let masked = !mask && has_mask(doc, s);
    let faithful = |read: Option<&Result<Space, String>>| {
        jpeg && !masked && jpeg_reads_as_the_page(doc, s, colour_space.is_none(), &jpeg_data, read, inverted, entry)
    };
    let Some((w, h)) = size(w, h) else {
        let read = jpeg.then(|| space(doc, colour_space.as_ref(), context, budget));
        return match () {
            _ if faithful(read.as_ref()) => as_is(),
            _ if w <= 0 || h <= 0 => Err("the image has no size".into()),
            _ => Err(format!("{w} × {h} is too large to export")),
        };
    };
    // A stencil mask (`ImageMask true`) has no /SMask or /Mask of its own (8.9.6.2).
    let refused = budget.refused();
    let mut alpha = if mask { None } else { soft_mask(doc, s, w, h, budget).or_else(|| stencil_mask(doc, s, w, h, budget)) };
    // Without its mask the image would come out opaque, showing what the mask hides.
    if budget.refused() > refused {
        return Err(FilterError::Spent.to_string());
    }
    let key = if mask { None } else { colour_key(doc, s) };
    // Read after the mask, and once: an indexed space's lookup table is paid for each time.
    let read = jpeg.then(|| space(doc, colour_space.as_ref(), context, budget));
    let faithful = faithful(read.as_ref());
    if faithful && alpha.is_none() && key.is_none() {
        return as_is();
    }
    let mut space = match read {
        _ if mask => Space::Gray,
        // In no colour space, the renderer draws a JPEG in the colours of its own file.
        Some(Err(_)) if colour_space.is_none() => match jpeg_frame(&jpeg_data).map(|(_, _, n)| n) {
            Some(1) => Space::Gray,
            Some(3) => Space::Rgb,
            Some(4) => Space::Cmyk,
            _ => return Err("the image has no colour space".into()),
        },
        Some(read) => read?,
        // A lossless image the renderer reads in no colour space it names is drawn in grey.
        None if colour_space.is_none() && s.dict.get(b"ColorSpace").is_some() => {
            let name = s.dict.get(b"ColorSpace").map(|c| doc.resolve(c)).and_then(|c| c.as_name().map(|n| String::from_utf8_lossy(n).into_owned()));
            return Err(format!("images in the colour space named {} can't be exported yet", name.unwrap_or_default()));
        }
        None => space(doc, colour_space.as_ref(), context, budget)?,
    };
    let (samples, bpc) = if jpeg {
        if !budget.pay_jpeg((w as u64).saturating_mul(h as u64).saturating_mul(space.components() as u64), &jpeg_data) {
            return Err(FilterError::Spent.to_string());
        }
        // Grey, RGB or CMYK samples (YCCK is converted). A JPEG that doesn't decode, or an
        // indexed one (not valid), is written as is where a file of it shows the page's colours
        // and it has no mask; else it is left out.
        let Some((samples, decoded)) = jpeg_samples(&jpeg_data, &space, w, h, entry) else {
            return match () {
                _ if faithful => as_is(),
                _ if masked => Err("the JPEG image can't be decoded, and written as it is it would lose its transparency".into()),
                _ => Err("the JPEG image can't be decoded the way the page reads it".into()),
            };
        };
        space = decoded;
        (samples, 8)
    } else {
        let data = decoded(doc, s, budget)?;
        let bpc = if mask { 1 } else { s.dict.int(b"BitsPerComponent").unwrap_or(8) };
        let bpc = match bpc {
            1 => 1,
            2 => 2,
            4 => 4,
            8 => 8,
            16 => 16,
            other => return Err(format!("{other} bits per component isn't supported")),
        };
        (unpack(&data, w, h, space.components(), bpc).ok_or("the image data is shorter than its size says")?, bpc)
    };
    let n = space.components();
    // A JPEG's samples are in its colour space as a lossless image's are, so its /Decode maps them
    // the same way; one that is not well formed leaves the inversion read above.
    let decode = if mask { None } else { decode(doc, s, n) };
    if alpha.is_none() {
        alpha = key.and_then(|k| keyed_alpha(&samples, n, bpc, &k));
    }
    if faithful && alpha.is_none() {
        return as_is();
    }
    let invert = inverted ^ mask; // a stencil mask paints its 0 samples
    // `unpack` keeps only the high byte at 16 bits, so Decode uses an effective maximum of 255 too.
    let max = (1u32 << bpc.min(8)) - 1;
    let mut rgb = Vec::with_capacity(w * h * 3);
    for px in samples.chunks_exact(n) {
        let decoded = |i: usize| {
            decode.as_ref().and_then(|pairs| pairs.get(i)).map(|&[lo, hi]| {
                let t = f64::from(px.get(i).copied().unwrap_or(0)) / f64::from(max);
                // Avoid overflowing hi - lo for finite endpoints with opposite signs.
                (1.0 - t) * lo + t * hi
            })
        };
        let v = |i: usize| {
            if let Some(value) = decoded(i) {
                return (value.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
            let x = (px.get(i).copied().unwrap_or(0) as u32 * 255 / max) as u8;
            if invert { 255 - x } else { x }
        };
        match &space {
            Space::Gray => rgb.extend_from_slice(&[v(0); 3]),
            Space::Rgb => rgb.extend_from_slice(&[v(0), v(1), v(2)]),
            Space::Cmyk => rgb.extend_from_slice(&cmyk(v(0), v(1), v(2), v(3))),
            Space::Indexed(base, hival, table) => {
                // Explicit Decode maps into index units, rounded then clipped (8.6.6.3).
                // Without Decode, retain raw indices rather than normalizing to hival.
                let i = match decoded(0) {
                    Some(value) => value.round().clamp(0.0, f64::from(*hival)) as usize,
                    None => px.first().copied().unwrap_or(0).min(*hival) as usize,
                };
                let k = base.components();
                let e = table.get(i * k..i * k + k).unwrap_or(&[0, 0, 0, 0][..k]);
                rgb.extend_from_slice(&match **base {
                    Space::Gray => [e[0]; 3],
                    Space::Cmyk => cmyk(e[0], e[1], e[2], e[3]),
                    _ => [e[0], e[1], e[2]],
                });
            }
        }
    }
    if let (Some(a), Some(matte)) = (alpha.as_deref(), matte(doc, s, &space)) {
        unpremultiply(&mut rgb, a, matte);
    }
    png(w as u32, h as u32, &rgb, alpha.as_deref()).map(|p| ("png", p))
}

/// The explicit Decode intervals for a lossless colour image (8.9.5.2, Table 90).
///
/// A malformed array (not an array, the wrong length, a non-number or non-finite entry) gives
/// the default mapping, so the image still exports.
fn decode(doc: &Document, s: &Stream, n: usize) -> Option<Vec<[f64; 2]>> {
    let value = doc.resolve(s.dict.get(b"Decode")?);
    let values = value.as_array()?;
    if Some(values.len()) != n.checked_mul(2) {
        return None;
    }
    let endpoint = |value: &Object| doc.resolve(value).as_f64().filter(|v| v.is_finite());
    let mut pairs = Vec::with_capacity(n);
    for [lo, hi] in values.as_chunks::<2>().0 {
        pairs.push([endpoint(lo)?, endpoint(hi)?]);
    }
    Some(pairs)
}

/// The JPEG data of image `s`, whose last filter is DCT: its stream as stored, or what the
/// filters before DCT make of it, decoded within `budget` as other image filters are.
fn jpeg_bytes<'a>(doc: &Document, s: &'a Stream, budget: &mut ImageBudget) -> Result<std::borrow::Cow<'a, [u8]>, String> {
    if filters(s).len() < 2 {
        return Ok(std::borrow::Cow::Borrowed(s.raw.as_ref()));
    }
    let direct = doc.with_direct_parms(s);
    let chain = direct.filters();
    let Some(((pdfcraft_filters::Filter::Dct, _), prefix)) = chain.split_last() else {
        return Err("invalid JPEG filter chain".into());
    };
    Ok(std::borrow::Cow::Owned(budget.decode_chain(prefix, &s.raw, MAX_DECODED).map_err(|e| e.to_string())?))
}

/// Whether image `s` has transparency of its own (8.9.6): a soft mask (`/SMask`, or JPEG 2000's
/// `/SMaskInData`), a stencil mask or a colour key (`/Mask`).
fn has_mask(doc: &Document, s: &Stream) -> bool {
    let given = |key: &[u8]| s.dict.get(key).map(|v| doc.resolve(v));
    matches!(given(b"SMask").as_deref(), Some(Object::Stream(_)))
        || matches!(given(b"Mask").as_deref(), Some(Object::Stream(_) | Object::Array(_)))
        || given(b"SMaskInData").as_deref().and_then(Object::as_f64).is_some_and(|v| v != 0.0)
}

/// Whether a decoder reading JPEG `data` as a file by itself shows what the page shows of image
/// `s`, so that the file can be written as is:
///
/// - the transform the page renderer undoes ([`page_transform`]) is the one such a decoder
///   undoes ([`file_transform`]);
/// - its `/Decode` maps the samples as they are, or, for CMYK, inverts every one of them, which
///   is how image files hold CMYK (Adobe's convention): the page's ink amounts are stored
///   inverted in the file, and a viewer reads them so. A CMYK JPEG without an inverting
///   `/Decode` would show as a negative;
/// - its colour space is one the file can say (grey, RGB or CMYK, or none given, where viewers
///   go by the JPEG's own). A separation or Lab image as is would show other colours.
///
/// `read` is the image's colour space as read, `inverted` whether its `/Decode` inverts the
/// first component, `entry` its `/ColorTransform`.
fn jpeg_reads_as_the_page(
    doc: &Document,
    s: &Stream,
    no_space: bool,
    data: &[u8],
    read: Option<&Result<Space, String>>,
    inverted: bool,
    entry: Option<i64>,
) -> bool {
    let cmyk = match read {
        Some(Ok(space)) => matches!(space, Space::Cmyk),
        Some(Err(_)) if no_space => false,
        _ => return false,
    };
    if cmyk != inverted {
        return false;
    }
    if let Some(Ok(space)) = read
        && let Some(pairs) = decode(doc, s, space.components())
        && !pairs.iter().all(|&pair| pair == if cmyk { [1.0, 0.0] } else { [0.0, 1.0] })
    {
        return false;
    }
    // A file whose frame can't be read decodes nowhere, here as well: as is, as before.
    if jpeg_frame(data).is_none() {
        return true;
    }
    page_transform(data, entry).is_some_and(|page| Some(page) == file_transform(data))
}

/// Width and height as sizes, when both are positive and the image is at most `MAX_PIXELS`.
fn size(w: i64, h: i64) -> Option<(usize, usize)> {
    let (w, h) = (usize::try_from(w).ok()?, usize::try_from(h).ok()?);
    let pixels = (w as u64).checked_mul(h as u64)?;
    (w > 0 && h > 0 && pixels <= MAX_PIXELS).then_some((w, h))
}

#[cfg(test)]
thread_local! {
    /// JPEGs decoded whole, for the tests that keep one from being decoded for nothing.
    pub(crate) static JPEGS_DECODED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What a JPEG's frame header gives, which is what decoding it goes by, whatever its dictionary
/// says: its width, its height and the number of its components. An image of one pixel can hold
/// a header of 500 megapixels.
pub(crate) fn jpeg_frame(data: &[u8]) -> Option<(usize, usize, u8)> {
    let mut frame = None;
    let _ = craft_image_codecs::jpeg_probe::walk_jpeg_segments(data, |marker, _span, seg| {
        if craft_image_codecs::jpeg_probe::is_sof_marker(marker) {
            if let Some(&[_, h0, h1, w0, w1, n]) = seg.get(..6) {
                frame = Some((usize::from(u16::from_be_bytes([w0, w1])), usize::from(u16::from_be_bytes([h0, h1])), n));
            }
            return Ok(craft_image_codecs::jpeg_probe::JpegVisit::Stop);
        }
        Ok(craft_image_codecs::jpeg_probe::JpegVisit::Continue)
    });
    frame
}

/// What decoding a JPEG of `w` × `h` with `n` components may take, so that a frame of another
/// size than the one that was checked and paid for is refused by the decoder too. It holds
/// eight bytes for each sample of each component, in whole coding units (which add no more than
/// 31 samples a side), and a map of each row and column, beside the samples it returns (two
/// bytes each at most).
pub(crate) fn jpeg_limits(w: usize, h: usize, n: u8) -> craft_jpeg::Limits {
    let (w, h, n) = (w as u64, h as u64, u64::from(n));
    let padded = (w.saturating_add(32)).saturating_mul(h.saturating_add(32));
    let held = n.saturating_mul(padded.saturating_mul(8).saturating_add(w.saturating_add(h).saturating_mul(64)));
    let mut limits = craft_jpeg::Limits::default();
    limits.max_pixels = w.saturating_mul(h);
    limits.max_alloc = limits.max_alloc.min(w.saturating_mul(h).saturating_mul(n).saturating_mul(2).saturating_add(held));
    limits
}

/// How the page renderer's JPEG decoder (zune-jpeg, read by `hayro-syntax`'s DCT filter) sees a
/// JPEG's colour before the PDF's `/ColorTransform` is read: what its Adobe APP14 segment and its
/// frame say, in the order they come.
#[derive(Clone, Copy, Debug, PartialEq)]
enum JpegInput {
    YCbCr,
    Rgb,
    Gray,
    Cmyk,
    Ycck,
}

/// What a JPEG's header says of its colour: the number of components, whether they are named R,
/// G and B, the Adobe segment's transform, and what the page renderer's decoder takes the samples
/// for ([`JpegInput`]); `None` for that last when it refuses the header (an Adobe segment too
/// short, or with a transform it doesn't know).
struct JpegColour {
    components: u8,
    rgb_names: bool,
    adobe: Option<u8>,
    input: Option<JpegInput>,
}

/// [`JpegColour`] of JPEG `data`, read as the page renderer's decoder reads it: it starts from
/// YCbCr; an Adobe segment says CMYK (0), YCbCr (1) or YCCK (2); a frame of one component is
/// grey, and one of four that is still YCbCr is CMYK; three components named R, G and B are RGB.
fn jpeg_colour(data: &[u8]) -> Option<JpegColour> {
    use craft_image_codecs::jpeg_probe::{JpegVisit, is_sof_marker, walk_jpeg_segments};
    let (mut input, mut refused, mut adobe, mut frame) = (Some(JpegInput::YCbCr), false, None, None);
    let _ = walk_jpeg_segments(data, |marker, _span, seg| {
        if marker == 0xEE && seg.starts_with(b"Adobe") {
            let transform = seg.get(11).copied();
            adobe = adobe.or(transform);
            input = match transform {
                Some(0) => Some(JpegInput::Cmyk),
                Some(1) => Some(JpegInput::YCbCr),
                Some(2) => Some(JpegInput::Ycck),
                _ => {
                    refused = true;
                    None
                }
            };
        } else if is_sof_marker(marker) {
            let n = seg.get(5).copied().unwrap_or(0);
            let names: Vec<u8> = (0..usize::from(n)).filter_map(|i| seg.get(6 + 3 * i).copied()).collect();
            frame = Some((n, names == b"RGB"));
            if n == 1 {
                input = Some(JpegInput::Gray);
            } else if n == 4 && input == Some(JpegInput::YCbCr) {
                input = Some(JpegInput::Cmyk);
            }
        } else if marker == 0xDA {
            return Ok(JpegVisit::Stop);
        }
        Ok(JpegVisit::Continue)
    });
    let (components, rgb_names) = frame?;
    if rgb_names && !refused {
        input = Some(JpegInput::Rgb);
    }
    Some(JpegColour { components, rgb_names, adobe, input: input.filter(|_| !refused) })
}

/// The transform the page renderer undoes for JPEG `data` under the DCT filter's
/// `/ColorTransform` `entry` (0 none, 1 YCbCr, 2 YCCK), which is what the export decodes it
/// with, so that a file and the page show the same colours: YCbCr samples are converted unless
/// `/ColorTransform` is given and is not 1 (it wins over an Adobe segment saying YCbCr), YCCK
/// ones always (`/ColorTransform` is not read for four components), and nothing else. `None` when
/// the renderer can't decode the JPEG (YCCK of other than four components, an Adobe segment it
/// refuses).
///
/// This mirrors `hayro-syntax`'s DCT filter (`filter/dct.rs`) and zune-jpeg's reading of the
/// header; `jpeg_exports_show_what_the_page_shows` in the engine compares the two for every
/// combination of Adobe segment, `/ColorTransform` and component count, so they can't drift apart
/// unnoticed.
fn page_transform(data: &[u8], entry: Option<i64>) -> Option<u8> {
    let entry = entry.and_then(|e| u8::try_from(e).ok());
    let colour = jpeg_colour(data)?;
    Some(match colour.input? {
        JpegInput::YCbCr if entry.is_none_or(|e| e == 1) => 1,
        // The decoder converts YCCK from four components only.
        JpegInput::Ycck if colour.components == 4 => 2,
        JpegInput::Ycck => return None,
        _ => 0,
    })
}

/// The transform a decoder reading JPEG `data` as a file by itself undoes (libjpeg's reading,
/// which image viewers share): for three components the Adobe segment's, else none for
/// components named R, G and B, else YCbCr; for four, YCCK where the Adobe segment says so; for
/// one, none.
///
/// `None` for three components with an Adobe segment saying none: libjpeg reads them as RGB, but
/// zune-jpeg, which this program's own image codecs use, refuses the file, so it isn't one every
/// viewer shows alike.
fn file_transform(data: &[u8]) -> Option<u8> {
    let colour = jpeg_colour(data)?;
    Some(match colour.components {
        3 if colour.adobe == Some(0) => return None,
        3 => colour.adobe.unwrap_or(if colour.rgb_names { 0 } else { 1 }),
        4 if colour.adobe == Some(2) => 2,
        _ => 0,
    })
}

/// The `/ColorTransform` of the DCT filter's parameters (ISO 32000-2 Table 13), the last filter
/// of image `s`, given directly or by reference.
fn colour_transform(doc: &Document, s: &Stream) -> Option<i64> {
    let direct = doc.with_direct_parms(s);
    let last = filters(s).len().checked_sub(1)?;
    match direct.dict.get(b"DecodeParms")? {
        // A dictionary by itself is the first filter's.
        Object::Dict(parms) if last == 0 => parms.int(b"ColorTransform"),
        Object::Array(parms) => parms.get(last)?.as_dict()?.int(b"ColorTransform"),
        _ => None,
    }
}

/// JPEG `data`, decoded, if its header says it is `w` × `h`: checked before the decoder makes
/// room for the frame, and the decoder is held to that size ([`jpeg_limits`]). `None` as well,
/// as for a JPEG that can't be read, when its metadata would take the decoder quadratic time
/// ([`decodable_metadata`](crate::upright_image::decodable_metadata)). `entry` is the filter's
/// `/ColorTransform`; the samples are decoded with the transform the page renderer undoes
/// ([`page_transform`]).
fn jpeg_of_size(data: &[u8], w: usize, h: usize, entry: Option<i64>) -> Option<craft_jpeg::Decoded> {
    if !crate::upright_image::decodable_metadata(data) {
        return None;
    }
    let (fw, fh, n) = jpeg_frame(data)?;
    if (fw, fh) != (w, h) {
        return None;
    }
    let transform = page_transform(data, entry)?;
    #[cfg(test)]
    JPEGS_DECODED.with(|n| n.set(n.get() + 1));
    craft_jpeg::decode(data, &jpeg_limits(w, h, n), Some(transform)).ok()
}

/// A JPEG's samples (8 bits): grey for a grey image, CMYK as stored for a CMYK one, else RGB,
/// with the space they are in.
fn jpeg_samples(data: &[u8], space: &Space, w: usize, h: usize, entry: Option<i64>) -> Option<(Vec<u8>, Space)> {
    match space {
        Space::Indexed(..) => return None,
        Space::Cmyk => return cmyk_jpeg_samples(data, w, h, entry).map(|px| (px, Space::Cmyk)),
        _ => {}
    }
    // Past the decoder's metadata bound, drop the Extended XMP chunks rather than the mask:
    // decoded as it stands, an over-chunked JPEG is written as is, without its /SMask.
    let stripped;
    let data = if crate::upright_image::decodable_metadata(data) {
        data
    } else {
        stripped = crate::upright_image::without_extended_xmp(data);
        &stripped[..]
    };
    let dec = jpeg_of_size(data, w, h, entry)?;
    let craft_jpeg::Samples::U8(px) = dec.samples else {
        return None;
    };
    Some(match space {
        Space::Gray => {
            let gray = match dec.components {
                1 => px,
                3 => px
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|&[r, g, b]| ((2126 * u32::from(r) + 7152 * u32::from(g) + 722 * u32::from(b) + 5000) / 10_000) as u8)
                    .collect(),
                4 => px
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|&[c, m, y, k]| {
                        let r = 255 - c.saturating_add(k);
                        let g = 255 - m.saturating_add(k);
                        let b = 255 - y.saturating_add(k);
                        ((2126 * u32::from(r) + 7152 * u32::from(g) + 722 * u32::from(b) + 5000) / 10_000) as u8
                    })
                    .collect(),
                _ => return None,
            };
            (gray, Space::Gray)
        }
        _ => {
            let rgb = match dec.components {
                3 => px,
                1 => px.into_iter().flat_map(|g| [g, g, g]).collect(),
                4 => px
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .flat_map(|&[c, m, y, k]| [255 - c.saturating_add(k), 255 - m.saturating_add(k), 255 - y.saturating_add(k)])
                    .collect(),
                _ => return None,
            };
            (rgb, Space::Rgb)
        }
    })
}

/// A four-component JPEG's CMYK samples as the page reads them: as stored, not inverted the way
/// a decoder converting to RGB inverts them, with YCCK converted to CMYK.
fn cmyk_jpeg_samples(data: &[u8], w: usize, h: usize, entry: Option<i64>) -> Option<Vec<u8>> {
    // Past the decoder's metadata bound, decode the image without its Extended XMP chunks
    // rather than not at all: written out as stored, a CMYK JPEG shows inverted colours.
    let stripped;
    let data = if crate::upright_image::decodable_metadata(data) {
        data
    } else {
        stripped = crate::upright_image::without_extended_xmp(data);
        &stripped[..]
    };
    // The frame is checked against the dictionary before it is decoded, not after.
    if !matches!(jpeg_frame(data), Some((_, _, 4))) {
        return None;
    }
    let decoded = jpeg_of_size(data, w, h, entry)?;
    if decoded.width as usize != w || decoded.height as usize != h || decoded.components != 4 {
        return None;
    }
    let craft_jpeg::Samples::U8(mut px) = decoded.samples else {
        return None;
    };
    if px.len() != w.checked_mul(h)?.checked_mul(4)? {
        return None;
    }
    for b in &mut px {
        *b = 255 - *b;
    }
    Some(px)
}

/// The colour-key `/Mask` (8.9.6.4): a [min max] pair per colour component, in sample values.
fn colour_key(doc: &Document, s: &Stream) -> Option<Vec<(u32, u32)>> {
    let m = doc.resolve(s.dict.get(b"Mask")?);
    let a = m.as_array()?;
    let v: Vec<u32> = a.iter().map(|o| doc.resolve(o).as_f64().map(|f| f.clamp(0.0, 65_535.0) as u32)).collect::<Option<_>>()?;
    (!v.is_empty() && v.len().is_multiple_of(2)).then(|| v.as_chunks::<2>().0.iter().map(|&[lo, hi]| (lo, hi)).collect())
}

/// Alpha from a colour key: pixels whose every component falls in its range are transparent.
fn keyed_alpha(samples: &[u8], n: usize, bpc: usize, key: &[(u32, u32)]) -> Option<Vec<u8>> {
    if key.len() != n {
        return None;
    }
    // 16-bit samples keep their high byte (see `unpack`), so compare the ranges' high bytes.
    let shift = if bpc == 16 { 8 } else { 0 };
    Some(
        samples
            .chunks_exact(n)
            .map(|px| {
                let hidden = px.iter().zip(key).all(|(&c, &(lo, hi))| (lo >> shift..=hi >> shift).contains(&(c as u32)));
                if hidden { 0 } else { 255 }
            })
            .collect(),
    )
}

/// The `/Matte` colour of the image's soft mask (11.6.5.3), for grey and RGB images: the colour
/// the image samples were pre-blended with.
fn matte(doc: &Document, s: &Stream, space: &Space) -> Option<Vec<u8>> {
    let r = s.dict.get(b"SMask")?.as_ref()?;
    let obj = doc.get(r);
    let Object::Stream(m) = &*obj else { return None };
    let a = doc.resolve(m.dict.get(b"Matte")?);
    let v: Vec<u8> =
        a.as_array()?.iter().map(|o| doc.resolve(o).as_f64().map(|f| (f.clamp(0.0, 1.0) * 255.0).round() as u8)).collect::<Option<_>>()?;
    match (space, v.len()) {
        (Space::Gray, 1) => Some(vec![v[0]; 3]),
        (Space::Rgb, 3) => Some(v),
        _ => None,
    }
}

/// Undo a pre-blend with `matte`: c = m + (c′ − m) / α.
fn unpremultiply(rgb: &mut [u8], alpha: &[u8], matte: Vec<u8>) {
    for (px, &a) in rgb.as_chunks_mut::<3>().0.iter_mut().zip(alpha) {
        if a == 0 {
            continue;
        }
        for (c, &m) in px.iter_mut().zip(&matte) {
            let v = m as i32 + (*c as i32 - m as i32) * 255 / a as i32;
            *c = v.clamp(0, 255) as u8;
        }
    }
}

#[derive(Clone, Debug)]
enum Space {
    Gray,
    Rgb,
    Cmyk,
    /// Base space, highest valid palette index, and lookup table.
    Indexed(Box<Space>, u8, Vec<u8>),
}

impl Space {
    fn components(&self) -> usize {
        match self {
            Space::Gray | Space::Indexed(..) => 1,
            Space::Rgb => 3,
            Space::Cmyk => 4,
        }
    }
}

/// A lookup table holds at most 256 entries of 4 bytes; decoding stops well past that.
const MAX_LOOKUP: usize = 64 << 10;

/// The resources an image is drawn with, innermost first: a form XObject's, then those of what
/// draws the form, out to its page's. The default colour spaces (`/DefaultGray`, `/DefaultRGB`,
/// `/DefaultCMYK`) are looked up in them in that order, as the page renderer looks a named
/// resource up through the resources a form inherits.
type Context = [Dict];

/// What colour space resource `name` is in `context` ([`Context`]), if any.
fn named_space(doc: &Document, context: &Context, name: &[u8]) -> Option<Object> {
    context.iter().find_map(|res| match res.get(b"ColorSpace")? {
        // Read in place: resolving a direct dictionary copies it, for every image drawn with it.
        Object::Dict(spaces) => spaces.get(name).cloned(),
        other => doc.resolve(other).as_dict()?.get(name).cloned(),
    })
}

/// The device space `cs` selects (DeviceGray, DeviceRGB or DeviceCMYK, by its name or as the
/// first name of an array) and the key of its default colour space.
fn device_family(cs: &Object) -> Option<(Space, &'static [u8])> {
    let name = match cs {
        Object::Name(n) => n.as_slice(),
        Object::Array(a) => a.first().and_then(Object::as_name)?,
        _ => return None,
    };
    match name {
        b"DeviceGray" | b"G" => Some((Space::Gray, b"DefaultGray")),
        b"DeviceRGB" | b"RGB" => Some((Space::Rgb, b"DefaultRGB")),
        b"DeviceCMYK" | b"CMYK" => Some((Space::Cmyk, b"DefaultCMYK")),
        _ => None,
    }
}

/// Whether the page renderer reads image colour space `cs` as no colour space at all: a name
/// that is no colour space family. An image XObject names its space directly (ISO 32000-2
/// §8.9.5.1; a resource name is for inline images), so the renderer does not look such a name
/// up in the resources (`hayro-interpret`'s `x_object.rs`) and draws a JPEG in the colours of
/// its own file, as one without a colour space.
fn no_family(cs: &Object) -> bool {
    matches!(cs, Object::Name(n) if !matches!(n.as_slice(), b"DeviceGray" | b"G" | b"CalGray" | b"DeviceRGB" | b"RGB" | b"CalRGB" | b"DeviceCMYK" | b"CMYK" | b"CalCMYK" | b"Indexed" | b"I" | b"Pattern" | b"Lab" | b"ICCBased" | b"Separation" | b"DeviceN"))
}

/// The colour space image `s` gives, as the page renderer reads it: none for a name that is no
/// colour space family ([`no_family`]).
fn image_space(doc: &Document, s: &Stream) -> Option<Object> {
    let cs = s.dict.get(b"ColorSpace")?;
    let resolved = doc.resolve(cs);
    (!no_family(&resolved)).then(|| resolved.as_ref().clone())
}

/// The colour space `cs` names, read as the page renderer reads an image's (`hayro-interpret`'s
/// `x_object.rs`): a device space is replaced by the default colour space of the resources it is
/// drawn with ([`Context`]) when they give one that can stand in for it (of as many components,
/// and not a device, Lab, indexed or pattern space). An indexed one's lookup table is read
/// within `budget`, as the image's samples are, since each image reads it again and its filters
/// can do work that makes nothing.
fn space(doc: &Document, cs: Option<&Object>, context: &Context, budget: &mut ImageBudget) -> Result<Space, String> {
    let Some(cs) = cs else { return Err("the image has no colour space".into()) };
    let cs = doc.resolve(cs);
    if let Some((device, key)) = device_family(&cs)
        && let Some(default) = named_space(doc, context, key)
    {
        let default = doc.resolve(&default);
        let family = match &*default {
            Object::Name(n) => Some(n.as_slice()),
            Object::Array(a) => a.first().and_then(Object::as_name),
            _ => None,
        };
        let stands_in = match family {
            Some(b"Separation") => device.components() == 1,
            Some(b"DeviceN") => match &*default {
                Object::Array(a) => a.get(1).map(|n| doc.resolve(n)).and_then(|n| n.as_array().map(|n| n.len())) == Some(device.components()),
                _ => false,
            },
            Some(b"ICCBased" | b"CalGray" | b"CalRGB") => {
                matches!(space(doc, Some(&default), &[], budget), Ok(other) if other.components() == device.components())
            }
            _ => false,
        };
        return match family {
            // The renderer draws through it, a tint transform this export doesn't apply.
            Some(family @ (b"Separation" | b"DeviceN")) if stands_in => {
                Err(format!("{} images can't be exported yet", String::from_utf8_lossy(family)))
            }
            // An ICC or calibrated space of as many components reads the samples as the device
            // space does here.
            _ => Ok(device),
        };
    }
    let unsupported = |n: &[u8]| Err(format!("{} images can't be exported yet", String::from_utf8_lossy(n)));
    match &*cs {
        Object::Name(n) => match n.as_slice() {
            b"DeviceGray" | b"G" | b"CalGray" => Ok(Space::Gray),
            b"DeviceRGB" | b"RGB" | b"CalRGB" => Ok(Space::Rgb),
            b"DeviceCMYK" | b"CMYK" => Ok(Space::Cmyk),
            other => unsupported(other),
        },
        Object::Array(a) => match a.first().and_then(Object::as_name) {
            Some(b"ICCBased") => match a.get(1).map(|s| doc.resolve(s)).as_deref() {
                Some(Object::Stream(icc)) => match icc.dict.int(b"N") {
                    Some(1) => Ok(Space::Gray),
                    Some(3) => Ok(Space::Rgb),
                    Some(4) => Ok(Space::Cmyk),
                    _ => Err("an ICC colour space with an unusual number of components".into()),
                },
                _ => Err("a damaged ICC colour space".into()),
            },
            Some(b"CalGray") => Ok(Space::Gray),
            Some(b"CalRGB") => Ok(Space::Rgb),
            Some(b"Indexed" | b"I") => {
                // Checked before recursing: Indexed is the only space that recurses, so refusing
                // an Indexed base here also ends a cyclic base reference.
                let nested = match a.get(1).map(|b| doc.resolve(b)).as_deref() {
                    Some(Object::Array(b)) => matches!(b.first().and_then(Object::as_name), Some(b"Indexed" | b"I")),
                    Some(Object::Name(n)) => matches!(n.as_slice(), b"Indexed" | b"I"),
                    _ => false,
                };
                if nested {
                    return Err("nested indexed colour spaces aren't valid".into());
                }
                // The renderer replaces a device space by its default only where the image names
                // it, not as a base.
                let base = space(doc, a.get(1), &[], budget)?;
                let hival = match a.get(2).map(|value| doc.resolve(value)).as_deref() {
                    Some(Object::Int(value)) if (0..=255).contains(value) => *value as u8,
                    _ => return Err("an indexed colour space with an invalid hival".into()),
                };
                let table = match a.get(3).map(|t| doc.resolve(t)).as_deref() {
                    Some(Object::String(s)) => s.bytes.clone(),
                    // Through its parameters given by reference too, as the image's samples.
                    Some(Object::Stream(t)) => {
                        let refused = budget.refused();
                        match budget.decode_filters(doc, t, MAX_LOOKUP) {
                            Ok(table) => table,
                            Err(_) if budget.refused() > refused => return Err(FilterError::Spent.to_string()),
                            Err(_) => return Err("an indexed colour space with an oversized or damaged lookup table".into()),
                        }
                    }
                    _ => return Err("an indexed colour space without a lookup table".into()),
                };
                Ok(Space::Indexed(Box::new(base), hival, table))
            }
            Some(other) => unsupported(other),
            None => Err("a damaged colour space".into()),
        },
        _ => Err("a damaged colour space".into()),
    }
}

/// Samples as one byte each (16-bit samples keep their high byte).
fn unpack(data: &[u8], w: usize, h: usize, n: usize, bpc: usize) -> Option<Vec<u8>> {
    let row_bits = w * n * bpc;
    let row = row_bits.div_ceil(8);
    if data.len() < row * h {
        return None;
    }
    let mut out = Vec::with_capacity(w * h * n);
    for y in 0..h {
        let r = &data[y * row..(y + 1) * row];
        match bpc {
            8 => out.extend_from_slice(&r[..w * n]),
            16 => out.extend(r.as_chunks::<2>().0.iter().take(w * n).map(|c| c[0])),
            _ => {
                let per = 8 / bpc;
                let m = (1u8 << bpc) - 1;
                for i in 0..w * n {
                    let shift = 8 - bpc * (i % per + 1);
                    out.push((r[i / per] >> shift) & m);
                }
            }
        }
    }
    Some(out)
}

fn cmyk(c: u8, m: u8, y: u8, k: u8) -> [u8; 3] {
    let f = |x: u8| ((255 - x as u32) * (255 - k as u32) / 255) as u8;
    [f(c), f(m), f(y)]
}

/// The soft mask (`/SMask`) as 8-bit alpha, scaled to the image's size when it has another.
fn soft_mask(doc: &Document, s: &Stream, w: usize, h: usize, budget: &mut ImageBudget) -> Option<Vec<u8>> {
    let r = s.dict.get(b"SMask")?.as_ref()?;
    let obj = doc.get(r);
    let Object::Stream(m) = &*obj else { return None };
    gray_plane(doc, m, w, h, budget)
}

/// A stencil `/Mask` (an image mask stream, 8.9.6.3) as 8-bit alpha: its 1 samples (0 with
/// `/Decode [1 0]`) hide the image.
fn stencil_mask(doc: &Document, s: &Stream, w: usize, h: usize, budget: &mut ImageBudget) -> Option<Vec<u8>> {
    let r = s.dict.get(b"Mask")?.as_ref()?;
    let obj = doc.get(r);
    let Object::Stream(m) = &*obj else { return None };
    Some(gray_plane(doc, m, w, h, budget)?.into_iter().map(|v| 255 - v).collect())
}

/// A one-component mask image as 8-bit values (its `/Decode` interval applied), scaled to
/// `w` × `h`. `None` when it can't be decoded (JPEG 2000 masks).
fn gray_plane(doc: &Document, m: &Stream, w: usize, h: usize, budget: &mut ImageBudget) -> Option<Vec<u8>> {
    let (mw, mh) = size(m.dict.int(b"Width")?, m.dict.int(b"Height")?)?;
    let stencil = m.dict.get(b"ImageMask").is_some_and(|v| matches!(&*doc.resolve(v), Object::Bool(true)));
    let f = filters(m);
    let mut px = match f.last().map(Vec::as_slice) {
        Some(b"DCTDecode" | b"DCT") => {
            // Behind other filters as well, as the image itself.
            let data = jpeg_bytes(doc, m, budget).ok()?;
            // Past the allowance the image goes too: `image` sees this one refused.
            if !budget.pay_jpeg((mw as u64).saturating_mul(mh as u64), &data) {
                return None;
            }
            let dec = jpeg_of_size(&data, mw, mh, colour_transform(doc, m))?;
            let craft_jpeg::Samples::U8(px) = dec.samples else {
                return None;
            };
            match dec.components {
                1 => px,
                3 => px
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|&[r, g, b]| ((2126 * u32::from(r) + 7152 * u32::from(g) + 722 * u32::from(b) + 5000) / 10_000) as u8)
                    .collect(),
                _ => return None,
            }
        }
        Some(b"JPXDecode") => return None,
        _ => {
            let bpc = if stencil { 1 } else { m.dict.int(b"BitsPerComponent").unwrap_or(8) };
            let bpc = match bpc {
                1 => 1,
                2 => 2,
                4 => 4,
                8 => 8,
                16 => 16,
                _ => return None,
            };
            let max = (1u32 << bpc.min(8)) - 1;
            unpack(&decoded(doc, m, budget).ok()?, mw, mh, 1, bpc)?.into_iter().map(|v| (v as u32 * 255 / max) as u8).collect()
        }
    };
    if let Some([lo, hi]) = decode(doc, m, 1).and_then(|pairs| pairs.first().copied()) {
        for value in &mut px {
            let t = f64::from(*value) / 255.0;
            *value = (((1.0 - t) * lo + t * hi).clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
    if (mw, mh) == (w, h) {
        return Some(px);
    }
    let img = image::GrayImage::from_raw(mw as u32, mh as u32, px)?;
    Some(scaled(&img, w as u32, h as u32).into_raw())
}

/// `img` scaled to `w` × `h`. Scaling goes down first, through a buffer of `img`'s width by `h` at
/// 16 bytes a pixel, which a mask of other proportions than its image can make larger than any
/// machine: 100,000 × 1 on an image of 1 × 100,000 asks for 160 GB, and that aborts the process.
/// Such a mask is scaled across first, which holds no more pixels than one of the two has. Past a
/// quarter over the larger of them, so that rounding leaves a mask of its image's shape as it was.
pub(crate) fn scaled(img: &image::GrayImage, w: u32, h: u32) -> image::GrayImage {
    use image::imageops::{FilterType, resize};
    let (mw, mh) = (u64::from(img.width()), u64::from(img.height()));
    let largest = (mw * mh).max(u64::from(w) * u64::from(h));
    if (mw * u64::from(h)).saturating_mul(4) > largest.saturating_mul(5) {
        resize(&resize(img, w, img.height(), FilterType::Triangle), w, h, FilterType::Triangle)
    } else {
        resize(img, w, h, FilterType::Triangle)
    }
}

fn png(w: u32, h: u32, rgb: &[u8], alpha: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let (layout, data) = match alpha {
        Some(a) => (
            craft_image_codecs::ChannelLayout::Rgba,
            rgb.as_chunks::<3>().0.iter().zip(a).flat_map(|(c, a)| [c[0], c[1], c[2], *a]).collect::<Vec<u8>>(),
        ),
        None => (craft_image_codecs::ChannelLayout::Rgb, rgb.to_vec()),
    };
    let img = craft_image_codecs::Image::from_u8(w, h, layout, data).map_err(|e| e.to_string())?;
    let opts = craft_image_codecs::EncodeOptions { png_compression: craft_image_codecs::PngCompression::Fast, ..Default::default() };
    craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &opts).map_err(|e| e.to_string())
}
