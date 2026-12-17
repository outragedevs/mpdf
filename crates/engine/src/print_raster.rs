//! Print as image (Acrobat's Advanced Print Setup ▸ Print As Image): every page
//! sent to the printer as a picture at a chosen resolution, for printers that skip text,
//! shading or transparency. The pages are rendered the way the viewer shows them (reading
//! colours off, the print's own colours) with only what the print's content choice keeps, made
//! into an image-only document, and that document is imposed on the paper like any other. The
//! print is no longer searchable text.

use pdfcraft_cos::{Dict, Document as CosDocument, Object, SaveOptions, Stream, write_full, write_incremental};
use pdfcraft_print::{Content, Raster};
use pdfcraft_render::{PRINT_TAG, PageRenderer, RenderRequest};

use crate::{Document, EditError, guard, print_layer_states};

/// ISO 32000-2 Annex C largest default user-space page side (14,400 pt = 200 in).
const MAX_PAGE_SIDE: f64 = 14_400.0;
/// Cap accumulated compressed page image streams in Print as Image (1 GiB) so an enormous
/// multi-hundred-page job at high DPI fails cleanly instead of exhausting RAM on a shared RDS host,
/// while ordinary multi-dozen-page 300 DPI colour scans print without hitting the ceiling.
const MAX_PRINT_RASTER_BYTES: usize = 1 << 30;

/// `doc`'s pages `pages` (0-based, each once, in the order given) as an image-only PDF, one
/// page per entry, the size of the source page as displayed, drawing what `content` prints.
/// Pages too large for the renderer at `raster.dpi` render at the largest resolution it allows.
pub fn rasterize(doc: &Document, pages: &[usize], raster: &Raster, content: Content) -> Result<Vec<u8>, String> {
    let out_doc = rasterize_doc(doc, pages, raster, content).map_err(|e| e.to_string())?;
    let bytes = write_full(&out_doc, &SaveOptions::default()).map_err(|e| e.to_string())?;
    drop(out_doc);
    Ok(bytes)
}

/// Like [`rasterize`], returning the in-memory COS document directly so `Session::print_pdf`
/// can impose it without serializing and re-parsing an intermediate multi-megabyte PDF.
pub(crate) fn rasterize_doc(doc: &Document, pages: &[usize], raster: &Raster, content: Content) -> Result<CosDocument, EditError> {
    rasterize_doc_with_limit(doc, pages, raster, content, MAX_PRINT_RASTER_BYTES)
}

fn rasterize_doc_with_limit(
    doc: &Document,
    pages: &[usize],
    raster: &Raster,
    content: Content,
    max_stream_bytes: usize,
) -> Result<CosDocument, EditError> {
    if pages.is_empty() {
        return Err(EditError::Print("no images".into()));
    }
    let dpi = raster.dpi.clamp(72.0, 600.0);
    let src = doc.export_source();

    // Validate all requested pages and determine each page's render scale and the shared output
    // DPI up front, so pages stream directly into the output COS document without holding all
    // intermediate PNGs in RAM.
    let mut scales = Vec::with_capacity(pages.len());
    let mut used: Option<f64> = None;
    for &page in pages {
        let (w, h) = src.sizes.get(page).copied().ok_or_else(|| EditError::Print(format!("page {} does not exist", page + 1)))?;
        let scale = pdfcraft_render::effective_scale(w, h, (dpi / 72.0) as f32);
        let page_dpi = f64::from(scale) * 72.0;
        // Every page of the image document shares one resolution, so its pages keep the
        // source's sizes; the lowest a page needed is used for all.
        used = Some(used.map_or(page_dpi, |u: f64| u.min(page_dpi)));
        scales.push(scale);
    }
    let final_dpi = used.unwrap_or(dpi);
    if !final_dpi.is_finite() || final_dpi <= 0.0 {
        return Err(EditError::Print("invalid rasterization resolution".into()));
    }
    let limit_mib = (max_stream_bytes >> 20).max(1);
    // Up-front lower-bound check before opening the renderer: even a pure 1-bit Flate stream
    // cannot compress past the RFC 1951 ~1032:1 theoretical ceiling plus zlib framing. Reject
    // obviously impossible jobs immediately instead of after rendering dozens of pages.
    let mut min_possible_bytes: usize = 0;
    for (&page, &scale) in pages.iter().zip(&scales) {
        let Some(&(w_pt, h_pt)) = src.sizes.get(page) else {
            return Err(EditError::Print(format!("page {} does not exist", page + 1)));
        };
        let w_px = (f64::from(w_pt) * f64::from(scale)).round().max(1.0) as usize;
        let h_px = (f64::from(h_pt) * f64::from(scale)).round().max(1.0) as usize;
        let bilevel_raw = w_px.div_ceil(8).saturating_mul(h_px);
        // 2-byte zlib header + >=2-byte deflate block + 4-byte Adler-32 = 8 guaranteed overhead bytes.
        let page_min = (bilevel_raw / 1032).saturating_add(8);
        let next = min_possible_bytes.checked_add(page_min);
        if next.is_none_or(|n| n > max_stream_bytes) {
            return Err(EditError::PrintMemoryLimit { limit_mib, page: page + 1 });
        }
        if let Some(n) = next {
            min_possible_bytes = n;
        }
    }

    let mut config = src.config.clone();
    // The copy below holds only what prints, so the viewer's own comment hiding plays no part.
    config.hide_comments = false;
    // Printing is not the View event: a layer the auto state turns off on screen keeps its
    // configured state on paper, as in a print that goes out as vectors.
    config.for_print = true;
    let (printed, layers) = guard(|| -> Result<(Vec<u8>, Option<Vec<pdfcraft_render::Layer>>), String> {
        let mut cos = pdfcraft_cos::Document::open_with_password(src.bytes.clone(), config.password.as_deref()).map_err(|e| e.to_string())?;
        pdfcraft_print::keep_printed(&mut cos, content);
        // The layers as the vector print sets them: as shown, then the Print event's auto state.
        let layers = print_layer_states(&cos, &doc.info.layers);
        Ok((write_incremental(&cos, &SaveOptions::default()).map_err(|e| e.to_string())?, layers))
    })
    .map_err(EditError::Print)?
    .map_err(EditError::Print)?;
    drop(src);
    if let Some(layers) = layers {
        config.layers = std::sync::Arc::new(layers.iter().map(|l| (l.id.0 as i32, l.id.1 as i32, l.visible)).collect());
    }

    let mut out_doc = CosDocument::new_empty();
    let tree = out_doc
        .trailer()
        .reference(b"Root")
        .and_then(|r| out_doc.get(r).as_dict().and_then(|d| d.reference(b"Pages")))
        .ok_or_else(|| EditError::Print("could not create print document page tree".into()))?;
    let mut kids = Vec::with_capacity(pages.len());
    let mut accumulated_bytes: usize = 0;

    let mut renderer = PageRenderer::new(std::sync::Arc::new(printed), config);
    renderer.with_cache(|renderer| -> Result<(), EditError> {
        for (&page, &scale) in pages.iter().zip(&scales) {
            let r = renderer.render(RenderRequest { page, scale, tag: PRINT_TAG, ..Default::default() });
            if let Some(e) = r.error {
                return Err(EditError::Print(format!("page {}: {e}", page + 1)));
            }
            let width = r.width;
            let height = r.height;
            if width == 0 || height == 0 {
                return Err(EditError::Print(format!("page {}: rendered image has no pixels", page + 1)));
            }
            let encoding = encode_print_page(width, height, r.rgba, raster.grayscale).map_err(EditError::Print)?;
            let next = accumulated_bytes.checked_add(encoding.raw_len());
            if next.is_none_or(|n| n > max_stream_bytes) {
                return Err(EditError::PrintMemoryLimit { limit_mib, page: page + 1 });
            }
            if let Some(n) = next {
                accumulated_bytes = n;
            }
            append_raster_page(&mut out_doc, tree, &mut kids, EncodedPrintPage { width, height, dpi: final_dpi, encoding });
        }
        Ok(())
    })?;
    drop(renderer);

    let count = i64::try_from(kids.len()).map_err(|_| EditError::Print("too many pages".into()))?;
    out_doc
        .update_dict(tree, |d| {
            d.set(b"Count".to_vec(), Object::Int(count));
            d.set(b"Kids".to_vec(), Object::Array(kids));
        })
        .map_err(|e| EditError::Print(e.to_string()))?;
    Ok(out_doc)
}

enum PrintPageEncoding {
    /// Lossless 1-bit `DeviceGray` (`FlateDecode`), for pure black-and-white scans/pages.
    Bilevel(Vec<u8>),
    /// Lossless 8-bit `DeviceGray` (`FlateDecode` + PNG Optimum `/Predictor 15`).
    Gray(Vec<u8>),
    /// Lossless 8-bit `DeviceRGB` (`FlateDecode` + PNG Optimum `/Predictor 15`).
    Rgb(Vec<u8>),
}

impl PrintPageEncoding {
    fn raw_len(&self) -> usize {
        match self {
            Self::Bilevel(b) | Self::Gray(b) | Self::Rgb(b) => b.len(),
        }
    }
}

/// Rec. 601 luma for a premultiplied RGBA pixel composited over white paper.
#[inline]
fn gray_over_white(px: &[u8; 4]) -> u8 {
    let gap = 255 - u32::from(px[3]);
    let r = (u32::from(px[0]) + gap).min(255);
    let g = (u32::from(px[1]) + gap).min(255);
    let b = (u32::from(px[2]) + gap).min(255);
    ((299 * r + 587 * g + 114 * b) / 1000).min(255) as u8
}

/// PNG Paeth predictor (ISO 32000-2 §7.4.4.4 / RFC 2083 §6.6).
#[inline]
fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let a = i32::from(a);
    let b = i32::from(b);
    let c = i32::from(c);
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

/// Apply PNG Optimum per-row adaptive filtering (None / Sub / Up / Average / Paeth, choosing the
/// filter with minimum sum of absolute signed residuals) and append `(filter_tag, row)` to `out`.
fn push_png_optimum_row(cur: &[u8], prev: &[u8], bpp: usize, best_row: &mut Vec<u8>, cand_row: &mut Vec<u8>, out: &mut Vec<u8>) {
    // 0: None
    let mut best_filter: u8 = 0;
    let mut best_sum: u64 = 0;
    best_row.clear();
    for &c in cur {
        best_sum = best_sum.saturating_add(u64::from((c as i8).unsigned_abs()));
        best_row.push(c);
    }

    // 1: Sub
    {
        let mut sum: u64 = 0;
        cand_row.clear();
        for (x, &c) in cur.iter().enumerate() {
            let left = x.checked_sub(bpp).and_then(|i| cur.get(i)).copied().unwrap_or(0);
            let f = c.wrapping_sub(left);
            sum = sum.saturating_add(u64::from((f as i8).unsigned_abs()));
            if sum >= best_sum {
                break;
            }
            cand_row.push(f);
        }
        if cand_row.len() == cur.len() && sum < best_sum {
            best_sum = sum;
            best_filter = 1;
            std::mem::swap(best_row, cand_row);
        }
    }

    // 2: Up
    {
        let mut sum: u64 = 0;
        cand_row.clear();
        for (&c, &u) in cur.iter().zip(prev.iter()) {
            let f = c.wrapping_sub(u);
            sum = sum.saturating_add(u64::from((f as i8).unsigned_abs()));
            if sum >= best_sum {
                break;
            }
            cand_row.push(f);
        }
        if cand_row.len() == cur.len() && sum < best_sum {
            best_sum = sum;
            best_filter = 2;
            std::mem::swap(best_row, cand_row);
        }
    }

    // 3: Average
    {
        let mut sum: u64 = 0;
        cand_row.clear();
        for (x, (&c, &u)) in cur.iter().zip(prev.iter()).enumerate() {
            let left = x.checked_sub(bpp).and_then(|i| cur.get(i)).copied().unwrap_or(0);
            let avg = ((u16::from(left) + u16::from(u)) >> 1) as u8;
            let f = c.wrapping_sub(avg);
            sum = sum.saturating_add(u64::from((f as i8).unsigned_abs()));
            if sum >= best_sum {
                break;
            }
            cand_row.push(f);
        }
        if cand_row.len() == cur.len() && sum < best_sum {
            best_sum = sum;
            best_filter = 3;
            std::mem::swap(best_row, cand_row);
        }
    }

    // 4: Paeth
    {
        let mut sum: u64 = 0;
        cand_row.clear();
        for (x, (&c, &u)) in cur.iter().zip(prev.iter()).enumerate() {
            let left = x.checked_sub(bpp).and_then(|i| cur.get(i)).copied().unwrap_or(0);
            let up_left = x.checked_sub(bpp).and_then(|i| prev.get(i)).copied().unwrap_or(0);
            let f = c.wrapping_sub(paeth(left, u, up_left));
            sum = sum.saturating_add(u64::from((f as i8).unsigned_abs()));
            if sum >= best_sum {
                break;
            }
            cand_row.push(f);
        }
        if cand_row.len() == cur.len() && sum < best_sum {
            best_filter = 4;
            std::mem::swap(best_row, cand_row);
        }
    }

    out.push(best_filter);
    out.extend_from_slice(best_row);
}

/// Fill `cur_row` from `row_px` according to `force_grayscale`.
#[inline]
fn fill_print_row(cur_row: &mut [u8], row_px: &[[u8; 4]], force_grayscale: bool) {
    if force_grayscale {
        for (dst, px) in cur_row.iter_mut().zip(row_px) {
            *dst = gray_over_white(px);
        }
    } else {
        for (dst, px) in cur_row.as_chunks_mut::<3>().0.iter_mut().zip(row_px) {
            let gap = 255 - u32::from(px[3]);
            dst[0] = (u32::from(px[0]) + gap).min(255) as u8;
            dst[1] = (u32::from(px[1]) + gap).min(255) as u8;
            dst[2] = (u32::from(px[2]) + gap).min(255) as u8;
        }
    }
}

/// Sample up to 8 evenly spaced 3-row strips (~128 KiB total) to decide whether PNG Up beats
/// per-row adaptive PNG Optimum on this page (for instance on alternating light/dark horizontal
/// textures where mixed per-row filter tags hurt LZ77 matches), without allocating a second
/// full-page predicted buffer.
fn prefer_png_up(pixels: &[[u8; 4]], w: usize, h: usize, colors: usize, force_grayscale: bool) -> bool {
    const STRIP_ROWS: usize = 3;
    let Some(row_bytes) = w.checked_mul(colors) else {
        return false;
    };
    if h < 4 || row_bytes == 0 {
        return false;
    }
    let max_sample_rows = (128 * 1024 / row_bytes).clamp(STRIP_ROWS, 24);
    let max_strips = (max_sample_rows / STRIP_ROWS).max(1);
    let usable = h - 1;
    let strips = max_strips.min((usable / STRIP_ROWS).max(1));
    let span = usable.saturating_sub(STRIP_ROWS);
    let Some(cap) = (strips * STRIP_ROWS).checked_mul(row_bytes.saturating_add(1)) else {
        return false;
    };
    let mut up_sample = Vec::new();
    let mut opt_sample = Vec::new();
    if up_sample.try_reserve_exact(cap).is_err() || opt_sample.try_reserve_exact(cap).is_err() {
        return false;
    }
    let mut prev_row = vec![0u8; row_bytes];
    let mut cur_row = vec![0u8; row_bytes];
    let mut best_row = Vec::with_capacity(row_bytes);
    let mut cand_row = Vec::with_capacity(row_bytes);
    let mut last_y = 0usize;
    for s in 0..strips {
        let base_y = if strips == 1 { 1 } else { 1 + (s * span) / (strips - 1) };
        let Some(seed_px) = pixels.get((base_y - 1) * w..base_y * w) else { break };
        fill_print_row(&mut prev_row, seed_px, force_grayscale);
        for offset in 0..STRIP_ROWS {
            let y = base_y + offset;
            if y >= h || y <= last_y {
                continue;
            }
            last_y = y;
            let Some(row_px) = pixels.get(y * w..(y + 1) * w) else { break };
            fill_print_row(&mut cur_row, row_px, force_grayscale);
            up_sample.push(2);
            for (&c, &u) in cur_row.iter().zip(prev_row.iter()) {
                up_sample.push(c.wrapping_sub(u));
            }
            push_png_optimum_row(&cur_row, &prev_row, colors, &mut best_row, &mut cand_row, &mut opt_sample);
            std::mem::swap(&mut prev_row, &mut cur_row);
        }
    }
    if up_sample.is_empty() {
        return false;
    }
    let up_len = Stream::flate(Dict::new(), &up_sample).raw.len();
    let opt_len = Stream::flate(Dict::new(), &opt_sample).raw.len();
    up_len < opt_len
}

/// Compose premultiplied RGBA over white paper into the most compact lossless PDF representation:
/// 1-bit `DeviceGray` for pure black-and-white pages, 8-bit `DeviceGray` for grayscale pages, and
/// 8-bit `DeviceRGB` for colour pages, releasing the RGBA raster before Flate compression.
fn encode_print_page(
    width: u32,
    height: u32,
    premultiplied: impl std::ops::Deref<Target = [u8]>,
    force_grayscale: bool,
) -> Result<PrintPageEncoding, String> {
    let w = usize::try_from(width).map_err(|_| "page raster too wide".to_string())?;
    let h = usize::try_from(height).map_err(|_| "page raster too tall".to_string())?;
    let expected = w.checked_mul(h).and_then(|n| n.checked_mul(4)).ok_or_else(|| "page raster size overflow".to_string())?;
    if premultiplied.len() != expected {
        return Err(format!("a {width}×{height} raster is {expected} bytes of RGBA, got {}", premultiplied.len()));
    }
    let pixels = premultiplied.as_chunks::<4>().0;
    let mut is_binary = true;
    if force_grayscale {
        for px in pixels {
            let y = gray_over_white(px);
            if y != 0 && y != 255 {
                is_binary = false;
                break;
            }
        }
    } else {
        for px in pixels {
            let gap = 255 - u32::from(px[3]);
            let r = (u32::from(px[0]) + gap).min(255);
            let g = (u32::from(px[1]) + gap).min(255);
            let b = (u32::from(px[2]) + gap).min(255);
            if r != g || g != b || (r != 0 && r != 255) {
                is_binary = false;
                break;
            }
        }
    }

    if is_binary {
        let row_bytes = w.div_ceil(8);
        let total = row_bytes.checked_mul(h).ok_or_else(|| "page raster buffer overflow".to_string())?;
        let mut packed = Vec::new();
        packed.try_reserve_exact(total).map_err(|_| "out of memory encoding print page".to_string())?;
        for y in 0..h {
            let Some(row_px) = pixels.get(y * w..(y + 1) * w) else {
                return Err("truncated print raster row".into());
            };
            for chunk in row_px.chunks(8) {
                let mut byte = 0u8;
                for (bit, px) in chunk.iter().enumerate() {
                    let v = if force_grayscale { gray_over_white(px) } else { (u32::from(px[0]) + (255 - u32::from(px[3]))).min(255) as u8 };
                    if v != 0 {
                        byte |= 1u8 << (7 - bit);
                    }
                }
                packed.push(byte);
            }
        }
        drop(premultiplied);
        let stream = Stream::flate(Dict::new(), &packed);
        drop(packed);
        return Ok(PrintPageEncoding::Bilevel(stream.raw.to_vec()));
    }

    let colors: usize = if force_grayscale { 1 } else { 3 };
    let row_bytes = w.checked_mul(colors).ok_or_else(|| "page raster row overflow".to_string())?;
    let stride = row_bytes.checked_add(1).ok_or_else(|| "page raster stride overflow".to_string())?;
    let pred_len = stride.checked_mul(h).ok_or_else(|| "page raster buffer overflow".to_string())?;

    let use_up = prefer_png_up(pixels, w, h, colors, force_grayscale);

    // Build PNG-predicted rows directly in 1-row scratch buffers so we never hold a full
    // uncompressed RGB/Gray copy alongside the predicted buffer.
    let mut predicted = Vec::new();
    predicted.try_reserve_exact(pred_len).map_err(|_| "out of memory encoding print page".to_string())?;
    let mut prev_row = vec![0u8; row_bytes];
    let mut cur_row = vec![0u8; row_bytes];
    let mut best_row = if use_up { Vec::new() } else { Vec::with_capacity(row_bytes) };
    let mut cand_row = if use_up { Vec::new() } else { Vec::with_capacity(row_bytes) };
    for y in 0..h {
        let Some(row_px) = pixels.get(y * w..(y + 1) * w) else {
            return Err("truncated print raster row".into());
        };
        fill_print_row(&mut cur_row, row_px, force_grayscale);
        if use_up {
            predicted.push(2);
            if y == 0 {
                predicted.extend_from_slice(&cur_row);
            } else {
                for (&c, &u) in cur_row.iter().zip(prev_row.iter()) {
                    predicted.push(c.wrapping_sub(u));
                }
            }
        } else {
            push_png_optimum_row(&cur_row, &prev_row, colors, &mut best_row, &mut cand_row, &mut predicted);
        }
        std::mem::swap(&mut prev_row, &mut cur_row);
    }
    // Release the 4 B/px RGBA raster and row scratch before running Flate compression.
    drop(premultiplied);
    drop(prev_row);
    drop(cur_row);
    drop(best_row);
    drop(cand_row);

    let stream = Stream::flate(Dict::new(), &predicted);
    drop(predicted);
    // Copy into an exact-sized `Vec` so `Stream::flate`'s ~50% pre-allocated capacity is freed now.
    let raw = stream.raw.to_vec();
    Ok(if force_grayscale { PrintPageEncoding::Gray(raw) } else { PrintPageEncoding::Rgb(raw) })
}

struct EncodedPrintPage {
    width: u32,
    height: u32,
    dpi: f64,
    encoding: PrintPageEncoding,
}

fn png_optimum_parms(colors: i64, width: u32) -> Object {
    let mut parms = Dict::new();
    parms.set(b"Predictor".to_vec(), Object::Int(15));
    parms.set(b"Colors".to_vec(), Object::Int(colors));
    parms.set(b"BitsPerComponent".to_vec(), Object::Int(8));
    parms.set(b"Columns".to_vec(), Object::Int(i64::from(width)));
    Object::Dict(parms)
}

fn append_raster_page(doc: &mut CosDocument, tree: pdfcraft_cos::ObjRef, kids: &mut Vec<Object>, p: EncodedPrintPage) {
    let mut w = f64::from(p.width) * 72.0 / p.dpi;
    let mut h = f64::from(p.height) * 72.0 / p.dpi;
    let k = (MAX_PAGE_SIDE / w.max(h)).min(1.0);
    w *= k;
    h *= k;

    let mut img_dict = Dict::new();
    img_dict.set(b"Type".to_vec(), Object::name("XObject"));
    img_dict.set(b"Subtype".to_vec(), Object::name("Image"));
    img_dict.set(b"Width".to_vec(), Object::Int(i64::from(p.width)));
    img_dict.set(b"Height".to_vec(), Object::Int(i64::from(p.height)));
    img_dict.set(b"Filter".to_vec(), Object::name("FlateDecode"));
    let raw_stream = match p.encoding {
        PrintPageEncoding::Bilevel(raw) => {
            img_dict.set(b"ColorSpace".to_vec(), Object::name("DeviceGray"));
            img_dict.set(b"BitsPerComponent".to_vec(), Object::Int(1));
            raw
        }
        PrintPageEncoding::Gray(raw) => {
            img_dict.set(b"ColorSpace".to_vec(), Object::name("DeviceGray"));
            img_dict.set(b"BitsPerComponent".to_vec(), Object::Int(8));
            img_dict.set(b"DecodeParms".to_vec(), png_optimum_parms(1, p.width));
            raw
        }
        PrintPageEncoding::Rgb(raw) => {
            img_dict.set(b"ColorSpace".to_vec(), Object::name("DeviceRGB"));
            img_dict.set(b"BitsPerComponent".to_vec(), Object::Int(8));
            img_dict.set(b"DecodeParms".to_vec(), png_optimum_parms(3, p.width));
            raw
        }
    };
    let img_ref = doc.add(Object::Stream(Stream::from_raw(img_dict, raw_stream)));

    let mut xobj = Dict::new();
    xobj.set(b"Im0".to_vec(), Object::Ref(img_ref));
    let mut res = Dict::new();
    res.set(b"XObject".to_vec(), Object::Dict(xobj));

    let content = format!("q {w:.3} 0 0 {h:.3} 0 0 cm /Im0 Do Q\n").into_bytes();
    let content_ref = doc.add(Object::Stream(Stream::flate(Dict::new(), &content)));

    let mut page = Dict::new();
    page.set(b"Type".to_vec(), Object::name("Page"));
    page.set(b"Parent".to_vec(), Object::Ref(tree));
    page.set(b"MediaBox".to_vec(), Object::Array(vec![Object::Real(0.0), Object::Real(0.0), Object::Real(w), Object::Real(h)]));
    page.set(b"Resources".to_vec(), Object::Dict(res));
    page.set(b"Contents".to_vec(), Object::Ref(content_ref));
    let page_ref = doc.add(Object::Dict(page));
    kids.push(Object::Ref(page_ref));
}

/// Premultiplied RGBA composed over white paper (opaque), in grey when asked (Rec. 601 luma).
pub(crate) fn over_white(rgba: &mut [u8], grayscale: bool) {
    for px in rgba.as_chunks_mut::<4>().0 {
        let gap = 255 - u32::from(px[3]);
        let (r, g, b) = ((u32::from(px[0]) + gap).min(255), (u32::from(px[1]) + gap).min(255), (u32::from(px[2]) + gap).min(255));
        let (r, g, b) = if grayscale {
            let y = ((299 * r + 587 * g + 114 * b) / 1000).min(255);
            (y, y, y)
        } else {
            (r, g, b)
        };
        px[0] = r as u8;
        px[1] = g as u8;
        px[2] = b as u8;
        px[3] = 255;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::Session;

    #[test]
    fn rasterize_streams_bilevel_grayscale_and_rgb_and_enforces_memory_limit() {
        let mut s = Session::new();
        let bytes = s.create_from_text("t", "Print raster streaming test").unwrap();
        let id = s.open("t.pdf", None, bytes, None).unwrap();
        let doc = s.get(id).unwrap();

        let color_pdf = rasterize(doc, &[0], &Raster { dpi: 150.0, grayscale: false }, Content::Document).unwrap();
        let color_cos = CosDocument::open(Arc::new(color_pdf)).unwrap();
        assert_eq!(pdfcraft_model::pages(&color_cos).len(), 1);

        let gray_pdf = rasterize(doc, &[0], &Raster { dpi: 150.0, grayscale: true }, Content::Document).unwrap();
        let gray_cos = CosDocument::open(Arc::new(gray_pdf)).unwrap();
        assert_eq!(pdfcraft_model::pages(&gray_cos).len(), 1);
        let mut r = PageRenderer::new(Arc::new(write_full(&gray_cos, &SaveOptions::default()).unwrap()), Default::default());
        let rendered = r.render(RenderRequest { page: 0, scale: 1.0, ..Default::default() });
        assert!(rendered.rgba.as_chunks::<4>().0.iter().all(|px| px[0] == px[1] && px[1] == px[2]));

        // Pure black-and-white pages preserve compact 1-bit DeviceGray Flate encoding.
        let mut bw = vec![255u8; 64 * 64 * 4];
        for px in bw.as_chunks_mut::<4>().0.iter_mut().take(64 * 8) {
            *px = [0, 0, 0, 255];
        }
        assert!(matches!(encode_print_page(64, 64, bw, false).unwrap(), PrintPageEncoding::Bilevel(_)));

        // Tiny memory cap fails cleanly with a structured, localizable EditError.
        let err = rasterize_doc_with_limit(doc, &[0], &Raster { dpi: 150.0, grayscale: false }, Content::Document, 16).unwrap_err();
        assert!(matches!(err, EditError::PrintMemoryLimit { limit_mib: 1, page: 1 }), "got {err:?}");
    }

    #[test]
    fn png_optimum_round_trips_rgb_and_grayscale_pixels_exactly() {
        let (w, h) = (64u32, 48u32);
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        let mut expected_rgb = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                let r = ((x * 7 + y * 3) & 0xff) as u8;
                let g = (((x * 5) ^ (y * 11)) & 0xff) as u8;
                let b = ((x * 2 + y * 13) & 0xff) as u8;
                rgba.extend_from_slice(&[r, g, b, 255]);
                expected_rgb.extend_from_slice(&[r, g, b]);
            }
        }
        let PrintPageEncoding::Rgb(raw) = encode_print_page(w, h, rgba, false).unwrap() else {
            panic!("expected RGB encoding");
        };
        let mut dict = Dict::new();
        dict.set(b"Filter".to_vec(), Object::name("FlateDecode"));
        dict.set(b"DecodeParms".to_vec(), png_optimum_parms(3, w));
        let decoded = Stream::from_raw(dict, raw).decoded().unwrap();
        assert_eq!(decoded, expected_rgb, "Predictor 15 RGB stream must decode byte-identically");

        // Grayscale print encodes as 8-bit DeviceGray and round-trips byte-identically.
        let mut gray_rgba = Vec::with_capacity((w * h * 4) as usize);
        let mut expected_gray = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let v = ((x * 4 + y * 2) & 0xff) as u8;
                gray_rgba.extend_from_slice(&[v, v, v, 255]);
                expected_gray.push(v);
            }
        }
        let PrintPageEncoding::Gray(raw_gray) = encode_print_page(w, h, gray_rgba, true).unwrap() else {
            panic!("expected Gray encoding for grayscale print");
        };
        let mut gdict = Dict::new();
        gdict.set(b"Filter".to_vec(), Object::name("FlateDecode"));
        gdict.set(b"DecodeParms".to_vec(), png_optimum_parms(1, w));
        let decoded_gray = Stream::from_raw(gdict, raw_gray).decoded().unwrap();
        assert_eq!(decoded_gray, expected_gray, "Predictor 15 Gray stream must decode byte-identically");
    }
}
