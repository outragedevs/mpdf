//! Copy Image: find the picture under a point and hand it to the clipboard, as pixels or as a
//! file in its original format. A picture drawn through grouped
//! Form artwork (as Word, InDesign and many scanners write them) is found inside the group.

use std::collections::{HashMap, HashSet};

use pdfcraft_cos::{Dict, Document as Cos, ObjRef, Object};

use crate::Document;

/// Clipboards copy the whole bitmap; past this many pixels a pixel copy is refused.
const MAX_COPY_PIXELS: u64 = 64_000_000;
/// How deep Form artwork is searched for its picture.
const MAX_FORM_DEPTH: usize = 12;

/// A picture on a page, with its index in [`Document::page_images`].
pub type PagePicture = (usize, pdfcraft_edit::PageImage);

/// How the UI should obtain a page's pictures without stalling the window thread.
pub enum PagePicturesPlan {
    /// Already known at negligible cost (no XObjects on the page, or a tiny page scanned inline
    /// without cloning the COS document).
    Ready(Vec<PagePicture>),
    /// Heavy page whose content streams should be walked on a background thread.
    Background(Box<dyn FnOnce() -> Vec<PagePicture> + Send>),
}

/// Raw `/Contents` byte threshold above which [`Document::page_pictures_plan`] moves the operator
/// walk off the UI thread. Even inside a small compressed PDF, >8 KiB of FlateDecode content can
/// expand to tens of thousands of drawing operators.
const INLINE_CONTENT_BYTES: usize = 8 * 1024;
/// Maximum XObjects in `/Resources /XObject` for inline scanning.
const INLINE_XOBJECTS: usize = 8;
/// Maximum overall file size for inline inspection and scanning on the UI thread.
const INLINE_FILE_BYTES: usize = 512 * 1024;
/// Maximum 0-based page index for inline page-tree inspection on the UI thread: `page_at` walks
/// the `/Pages` tree linearly up to `page`, so deeper pages always inspect off the UI thread.
const INLINE_MAX_PAGE: usize = 64;

/// The topmost of `pictures` under user-space point `at` (`[x, y]`). `pictures` is bottom first,
/// as [`Document::page_pictures_job`] lists them, so the last one that holds `at` wins.
pub fn picture_at(pictures: &[PagePicture], at: [f64; 2]) -> Option<&PagePicture> {
    pictures.iter().rev().find(|(_, image)| image.contains(at))
}

/// The pictures on `page`, bottom first: raster images, and Form artwork that holds one.
fn pictures(cos: &Cos, page: usize) -> Vec<PagePicture> {
    let images = pdfcraft_edit::page_images(cos, page).unwrap_or_default();
    // Artwork drawn many times is searched once.
    let mut holds_one: HashMap<ObjRef, bool> = HashMap::new();
    images
        .into_iter()
        .enumerate()
        .filter(|(_, i)| match (i.is_form, i.object) {
            (false, Some(_)) => true,
            (true, Some(form)) => *holds_one.entry(form).or_insert_with(|| picture_in_form(cos, form).is_some()),
            _ => false,
        })
        .collect()
}

impl Document {
    /// The topmost picture on `page` under user-space point `at`, as its index in
    /// [`Document::page_images`]: a raster image, or Form artwork that holds one.
    pub fn page_image_at(&self, page: usize, at: [f64; 2]) -> Option<usize> {
        let editor = self.editor.as_ref()?;
        self.page_images(page).iter().rposition(|i| {
            i.contains(at)
                && match (i.is_form, i.object) {
                    (false, Some(_)) => true,
                    (true, Some(form)) => picture_in_form(&editor.cos, form).is_some(),
                    _ => false,
                }
        })
    }

    /// Work that lists the pictures on `page`, bottom first, for another thread: it reads every
    /// drawing operator on the page, seconds on a dense one, so it must not run on the window
    /// thread. Look a point up with [`picture_at`].
    ///
    /// `None` when the document can't be read. The work reads the document as it is now: later
    /// edits aren't seen (key its answer by [`Document::edit_generation`]). It returns no pictures
    /// for a page that doesn't exist or can't be read.
    pub fn page_pictures_job(&self, page: usize) -> Option<impl FnOnce() -> Vec<PagePicture> + Send + 'static> {
        let cos = self.editor.as_ref()?.cos.clone();
        Some(move || crate::guard(|| pictures(&cos, page)).unwrap_or_default())
    }

    /// Returns the pictures on `page` immediately when the file and page index are small enough
    /// to inspect on the UI thread without stalling (and the page has no XObjects or tiny content
    /// streams, avoiding cloning the COS document), or returns a background closure for large
    /// files, deep page indexes, and dense pages so clicks never stall the UI thread.
    pub fn page_pictures_plan(&self, page: usize) -> PagePicturesPlan {
        let Some(editor) = self.editor.as_ref() else {
            return PagePicturesPlan::Ready(Vec::new());
        };
        if page >= self.info.pages.len() {
            return PagePicturesPlan::Ready(Vec::new());
        }
        if self.bytes.len() < INLINE_FILE_BYTES && page < INLINE_MAX_PAGE {
            let Some((xobjects, raw_bytes)) = pdfcraft_edit::page_picture_hint(&editor.cos, page) else {
                return PagePicturesPlan::Ready(Vec::new());
            };
            if xobjects == 0 {
                return PagePicturesPlan::Ready(Vec::new());
            }
            if xobjects <= INLINE_XOBJECTS && raw_bytes <= INLINE_CONTENT_BYTES {
                return PagePicturesPlan::Ready(crate::guard(|| pictures(&editor.cos, page)).unwrap_or_default());
            }
        }
        let cos = editor.cos.clone();
        PagePicturesPlan::Background(Box::new(move || crate::guard(|| pictures(&cos, page)).unwrap_or_default()))
    }

    /// Copy Image in Original Format: picture `index` on `page` as a file (extension, bytes):
    /// a JPEG as stored in the PDF, otherwise a lossless PNG.
    pub fn page_image_copy_file(&self, page: usize, index: usize) -> Result<(&'static str, Vec<u8>), String> {
        let editor = self.editor.as_ref().ok_or("the document can't be read")?;
        let img = self.page_images(page).into_iter().nth(index).ok_or_else(|| format!("page {} has no image {}", page + 1, index + 1))?;
        let object = img.object.ok_or("the image has no object")?;
        let picture = if img.is_form { picture_in_form(&editor.cos, object).ok_or("this artwork holds no picture")? } else { object };
        pdfcraft_create::page_image_file_within(&editor.cos, page, picture, &mut pdfcraft_cos::ImageBudget::new(&editor.cos))
    }

    /// Copy Image: picture `index` on `page` at its own resolution, as straight (unpremultiplied)
    /// RGBA pixels (width, height, pixels) for the clipboard. Soft masks become alpha.
    pub fn page_image_rgba(&self, page: usize, index: usize) -> Result<(u32, u32, Vec<u8>), String> {
        let (_, bytes) = self.page_image_copy_file(page, index)?;
        // As stored: a PDF draws an image's samples in the order of its stream, turned only by
        // the matrix it is drawn with, and never reads an Orientation tag a photo's JPEG still
        // carries (ISO 32000-2 §8.9.5). Turning the copy for the tag would give a picture the
        // page does not show.
        let opts = craft_image_codecs::DecodeOptions {
            keep_orientation: true,
            limits: craft_image_codecs::Limits { max_pixels: MAX_COPY_PIXELS, max_alloc: MAX_COPY_PIXELS * 4, ..Default::default() },
        };
        let img = craft_image_codecs::decode_with(&bytes, &opts).map_err(|e| match e {
            craft_image_codecs::CodecError::LimitExceeded(_) => "the image is too large to copy; use Save Image As".to_string(),
            other => other.to_string(),
        })?;
        let (w, h) = (img.width(), img.height());
        let raw = img.to_rgba8();
        Ok((w, h, raw))
    }

    /// Edit ▸ Copy of an added image (`index` among `page`'s added items): its picture as a file
    /// (extension, bytes), a JPEG or JPEG 2000 file as stored, otherwise a lossless PNG, for
    /// [`Edit::PasteContent`](crate::Edit::PasteContent). Refused when the document doesn't allow
    /// copying.
    pub fn added_image_file(&self, page: usize, index: usize) -> Result<(&'static str, Vec<u8>), String> {
        self.check_copying().map_err(|e| e.to_string())?;
        let editor = self.editor.as_ref().ok_or("the document can't be read")?;
        let item = self.added().iter().filter(|a| a.page == page).nth(index);
        let Some(pdfcraft_edit::Content::Image(img)) = item.map(|a| &a.content) else {
            return Err(format!("item {} on page {} is not an added image", index + 1, page + 1));
        };
        picture_file(&editor.cos, img.image)
    }
}

/// An added image's picture as a file: [`pdfcraft_create::image_file`], except that a JPEG 2000
/// picture, which PdfCraft's Add Image stored as the file it was given, is that file. mPDF no
/// longer reads JPEG 2000 files, so such a picture pastes into its own document only.
fn picture_file(cos: &Cos, image: ObjRef) -> Result<(&'static str, Vec<u8>), String> {
    match &*cos.get(image) {
        Object::Stream(s) if s.dict.name(b"Subtype") == Some(b"Image") && s.dict.name(b"Filter") == Some(b"JPXDecode") => Ok(("jp2", s.raw.to_vec())),
        _ => pdfcraft_create::image_file(cos, image),
    }
}

/// The size a PNG's or JPEG's header gives, as stored: what [`picture_file`] writes is one of
/// these, and anything else is not its file. Nothing is decoded or inflated for it.
fn header_size(file: &[u8]) -> Option<(u32, u32)> {
    if file.starts_with(b"\x89PNG\r\n\x1a\n") {
        let (w, h) = file.get(16..24)?.split_first_chunk::<4>()?;
        return (file.get(12..16)? == b"IHDR").then_some((u32::from_be_bytes(*w), u32::from_be_bytes(h.try_into().ok()?)));
    }
    let mut size = None;
    let _ = craft_image_codecs::jpeg_probe::walk_jpeg_segments(file, |marker, _span, seg| {
        use craft_image_codecs::jpeg_probe::JpegVisit;
        if !craft_image_codecs::jpeg_probe::is_sof_marker(marker) {
            return Ok(JpegVisit::Continue);
        }
        if let Some(&[_, h0, h1, w0, w1]) = seg.get(..5) {
            size = Some((u32::from(u16::from_be_bytes([w0, w1])), u32::from(u16::from_be_bytes([h0, h1]))));
        }
        Ok(JpegVisit::Stop)
    });
    size
}

/// Whether image object `image` in `cos` is the picture `file` (as [`picture_file`] writes it).
/// The sizes are compared first, so an unrelated image is not re-encoded to find out.
pub(crate) fn is_picture(cos: &Cos, image: ObjRef, file: &[u8]) -> bool {
    let size = |s: &pdfcraft_cos::Stream| Some((u32::try_from(s.dict.int(b"Width")?).ok()?, u32::try_from(s.dict.int(b"Height")?).ok()?));
    // The object at that number now, not one of an earlier generation of it.
    if cos.generation(image.num) != image.generation {
        return false;
    }
    let stored = match &*cos.get(image) {
        // A JPEG 2000 picture is stored as its file.
        Object::Stream(s) if s.dict.name(b"Subtype") == Some(b"Image") && s.dict.name(b"Filter") == Some(b"JPXDecode") => return s.raw[..] == *file,
        Object::Stream(s) if s.dict.name(b"Subtype") == Some(b"Image") => size(s),
        _ => return false,
    };
    let given = header_size(file);
    stored.is_some() && stored == given && picture_file(cos, image).is_ok_and(|(_, data)| data == file)
}

/// The image object an added image in `cos` already draws picture `file` from, if any: where a
/// second paste from another document finds the first one's.
pub(crate) fn added_picture(cos: &Cos, file: &[u8]) -> Option<ObjRef> {
    let mut seen = std::collections::HashSet::new();
    pdfcraft_edit::list_added(cos).into_iter().find_map(|a| match a.content {
        pdfcraft_edit::Content::Image(img) if seen.insert(img.image) && is_picture(cos, img.image, file) => Some(img.image),
        _ => None,
    })
}

/// The largest raster image Form `form` draws through its resources (nested Forms included).
pub(crate) fn picture_in_form(cos: &Cos, form: ObjRef) -> Option<ObjRef> {
    let mut seen = HashSet::from([form]);
    let mut best: Option<(u64, ObjRef)> = None;
    let res = resources(cos, form)?;
    collect(cos, &res, 0, &mut seen, &mut best);
    best.map(|(_, r)| r)
}

fn resources(cos: &Cos, stream: ObjRef) -> Option<Dict> {
    match &*cos.get(stream) {
        Object::Stream(s) => s.dict.get(b"Resources").map(|r| cos.resolve(r)).and_then(|r| r.as_dict().cloned()),
        _ => None,
    }
}

fn collect(cos: &Cos, res: &Dict, depth: usize, seen: &mut HashSet<ObjRef>, best: &mut Option<(u64, ObjRef)>) {
    if depth > MAX_FORM_DEPTH {
        return;
    }
    let Some(xobjects) = res.get(b"XObject").map(|x| cos.resolve(x)).and_then(|x| x.as_dict().cloned()) else { return };
    for (_, v) in xobjects.iter() {
        let Some(r) = v.as_ref() else { continue };
        if !seen.insert(r) {
            continue;
        }
        let obj = cos.get(r);
        let Object::Stream(s) = &*obj else { continue };
        match s.dict.name(b"Subtype") {
            Some(b"Image") => {
                let px = |k: &[u8]| u64::try_from(s.dict.int(k).unwrap_or(0)).unwrap_or(0);
                let size = px(b"Width").saturating_mul(px(b"Height"));
                if size > 0 && best.is_none_or(|(b, _)| size > b) {
                    *best = Some((size, r));
                }
            }
            Some(b"Form") => {
                if let Some(inner) = resources(cos, r) {
                    collect(cos, &inner, depth + 1, seen, best);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod size_tests {
    use super::header_size;

    /// Only a PNG's or a JPEG's header is looked at: a picture of another kind, however large
    /// what it claims, is not decoded to find that it is not the stored one.
    #[test]
    fn the_size_comes_from_the_header_alone() {
        let img = craft_image_codecs::Image::from_u8(3, 2, craft_image_codecs::ChannelLayout::Rgb, vec![9; 18]).unwrap();
        let encode = |format| craft_image_codecs::encode(&img, format, &craft_image_codecs::EncodeOptions::default()).unwrap();
        for format in [craft_image_codecs::Format::Png, craft_image_codecs::Format::Jpeg] {
            assert_eq!(header_size(&encode(format)), Some((3, 2)), "{format:?}");
        }
        for file in [
            &b""[..],
            b"\x89PNG\r\n\x1a\n",
            b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0",
            b"\xFF\xD8",
            b"\xFF\xD8\xFF\xC0\0\x04\x08\0",
            b"GIF89a\x01\0\x01\0",
        ] {
            assert_eq!(header_size(file), None);
        }
        assert_eq!(header_size(&encode(craft_image_codecs::Format::Bmp)), None);
    }
}
