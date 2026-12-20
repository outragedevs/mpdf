//! Print as image (Acrobat's Advanced Print Setup ▸ Print As Image): every page
//! sent to the printer as a picture at a chosen resolution, for printers that skip text,
//! shading or transparency. The pages are rendered the way the viewer shows them (reading
//! colours off, the print's own colours) with only what the print's content choice keeps, made
//! into an image-only document, and that document is imposed on the paper like any other. The
//! print is no longer searchable text.

use pdfcraft_cos::{Dict, Document as CosDocument, Object, SaveOptions, Stream, write_full, write_incremental};
use pdfcraft_print::{Content, Raster};
use pdfcraft_render::{PRINT_TAG, PageRenderer, RenderRequest};

use crate::fixed_pdf::{estimate_flate_bytes, flate_may_beat_jpeg};
use crate::{Document, EditError, guard, print_layer_states};

/// ISO 32000-2 Annex C largest default user-space page side (14,400 pt = 200 in).
const MAX_PAGE_SIDE: f64 = 14_400.0;
/// Cap accumulated compressed page image streams in Print as Image (256 MiB). Combined with
/// smart per-strip JPEG/Flate encoding and `impose_owned` (no `CosDocument::clone`), this keeps
/// peak private memory well under ~600 MiB on shared RDS hosts while comfortably fitting 100+
/// pages of 300 DPI colour scans or thousands of black-and-white text pages.
const MAX_PRINT_RASTER_BYTES: usize = 256 * 1024 * 1024;
/// JPEG quality for noisy/photographic print strips (4:4:4 without chroma subsampling so red
/// stamps and coloured text stay crisp without colour halos).
const PRINT_JPEG_QUALITY: u8 = 92;
/// Maximum pixels per emitted image XObject strip (`2^22`, matching
/// `pdfcraft_optimize::tiles::DOWNSAMPLED_ABOVE`): Windows' PDF print renderer downsamples any
/// single image above this threshold (#5131), and keeping each strip at or below it also lets
/// `spooler_copy`'s tiling pass skip Print as Image output with zero re-decoding or memory copy.
const MAX_STRIP_PIXELS: u64 = 1 << 22;
/// Minimum distinct page count at which a fast 3-page probe (start, middle, end) runs before
/// rendering the full job, so over-budget jobs fail in ~1 second instead of minutes.
const PROBE_MIN_PAGES: usize = 8;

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
/// can impose it via `impose_owned` without cloning or re-parsing an intermediate PDF.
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

    // Validate all requested pages and determine each page's render scale, pixel count, and the
    // shared output DPI up front.
    let mut scales = Vec::with_capacity(pages.len());
    let mut page_pixels = Vec::with_capacity(pages.len());
    let mut used: Option<f64> = None;
    for &page in pages {
        let (w, h) = src.sizes.get(page).copied().ok_or_else(|| EditError::Print(format!("page {} does not exist", page + 1)))?;
        let scale = pdfcraft_render::effective_scale(w, h, (dpi / 72.0) as f32);
        let page_dpi = f64::from(scale) * 72.0;
        // Every page of the image document shares one resolution, so its pages keep the
        // source's sizes; the lowest a page needed is used for all.
        used = Some(used.map_or(page_dpi, |u: f64| u.min(page_dpi)));
        let w_px = (f64::from(w) * f64::from(scale)).round().max(1.0) as u64;
        let h_px = (f64::from(h) * f64::from(scale)).round().max(1.0) as u64;
        page_pixels.push(w_px.saturating_mul(h_px).max(1));
        scales.push(scale);
    }
    let final_dpi = used.unwrap_or(dpi);
    if !final_dpi.is_finite() || final_dpi <= 0.0 {
        return Err(EditError::Print("invalid rasterization resolution".into()));
    }
    let limit_mib = (max_stream_bytes >> 20).max(1);

    // Up-front lower-bound check before opening the renderer: even a pure 1-bit Flate stream
    // cannot compress past the RFC 1951 ~1032:1 theoretical ceiling plus zlib framing. Reject
    // obviously impossible jobs immediately before doing any work.
    let mut min_possible_bytes: usize = 0;
    for (idx, (&page, &scale)) in pages.iter().zip(&scales).enumerate() {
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
            return Err(EditError::PrintMemoryLimit { limit_mib, page: page + 1, approx_pages: idx });
        }
        if let Some(n) = next {
            min_possible_bytes = n;
        }
    }
    let total_pixels: u128 = page_pixels.iter().fold(0u128, |acc, &px| acc.saturating_add(u128::from(px)));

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
        let mut probe_cache: Vec<(usize, Option<EncodedPrintPage>)> = Vec::new();
        if pages.len() >= PROBE_MIN_PAGES {
            let probe_positions = [0usize, pages.len() / 2, pages.len() - 1];
            let mut probe_bytes: u128 = 0;
            let mut probe_pixels: u128 = 0;
            let mut min_density: Option<(u128, u128)> = None;
            for (seen, &pos) in probe_positions.iter().enumerate() {
                let page = pages[pos];
                let scale = scales[pos];
                let encoded = render_and_encode_page(renderer, page, scale, final_dpi, raster.grayscale)?;
                let len = u128::try_from(encoded.raw_len()).unwrap_or(u128::MAX);
                let px = u128::from(page_pixels[pos]);
                probe_bytes = probe_bytes.saturating_add(len);
                probe_pixels = probe_pixels.saturating_add(px);
                if probe_bytes > u128::try_from(max_stream_bytes).unwrap_or(u128::MAX) {
                    return Err(EditError::PrintMemoryLimit { limit_mib, page: page + 1, approx_pages: seen });
                }
                let is_smaller = min_density.is_none_or(|(mb, mp)| len.saturating_mul(mp) < mb.saturating_mul(px));
                if is_smaller {
                    min_density = Some((len, px));
                }
                probe_cache.push((pos, Some(encoded)));
            }
            // Reject early when even the most compressible of the 3 sampled pages (with a 25%
            // safety margin) still projects above the memory cap. A single heavy colour cover page
            // in an otherwise black-and-white document therefore never causes a false rejection.
            if let Some((min_b, min_p)) = min_density
                && min_p > 0
                && probe_pixels > 0
            {
                let remaining_pixels = total_pixels.saturating_sub(probe_pixels);
                let projected_remaining_min = remaining_pixels.saturating_mul(min_b) / min_p;
                let conservative_total = probe_bytes.saturating_add(projected_remaining_min.saturating_mul(3) / 4);
                let cap_u128 = u128::try_from(max_stream_bytes).unwrap_or(u128::MAX);
                if conservative_total > cap_u128 {
                    let approx_pages = estimate_fitting_pages(cap_u128, probe_bytes, probe_pixels, total_pixels, pages.len());
                    let fail_idx = approx_pages.min(pages.len().saturating_sub(1));
                    return Err(EditError::PrintMemoryLimit { limit_mib, page: pages[fail_idx] + 1, approx_pages });
                }
            }
        }

        for (idx, (&page, &scale)) in pages.iter().zip(&scales).enumerate() {
            let encoded = if let Some((_, slot)) = probe_cache.iter_mut().find(|(pos, _)| *pos == idx)
                && let Some(cached) = slot.take()
            {
                cached
            } else {
                render_and_encode_page(renderer, page, scale, final_dpi, raster.grayscale)?
            };
            let next = accumulated_bytes.checked_add(encoded.raw_len());
            if next.is_none_or(|n| n > max_stream_bytes) {
                return Err(EditError::PrintMemoryLimit { limit_mib, page: page + 1, approx_pages: idx });
            }
            if let Some(n) = next {
                accumulated_bytes = n;
            }
            append_raster_page(&mut out_doc, tree, &mut kids, encoded);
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

fn estimate_fitting_pages(cap_bytes: u128, probe_bytes: u128, probe_pixels: u128, total_pixels: u128, page_count: usize) -> usize {
    if probe_bytes == 0 || probe_pixels == 0 || total_pixels == 0 || page_count == 0 {
        return 0;
    }
    let projected_total = probe_bytes.saturating_mul(total_pixels) / probe_pixels;
    if projected_total == 0 {
        return page_count.saturating_sub(1);
    }
    let est = cap_bytes.saturating_mul(u128::try_from(page_count).unwrap_or(1)) / projected_total;
    usize::try_from(est).unwrap_or(page_count).clamp(1, page_count.saturating_sub(1).max(1))
}

fn render_and_encode_page(
    renderer: &mut pdfcraft_render::CachedRenderer<'_>,
    page: usize,
    scale: f32,
    dpi: f64,
    force_grayscale: bool,
) -> Result<EncodedPrintPage, EditError> {
    let r = renderer.render(RenderRequest { page, scale, tag: PRINT_TAG, ..Default::default() });
    if let Some(e) = r.error {
        return Err(EditError::Print(format!("page {}: {e}", page + 1)));
    }
    let width = r.width;
    let height = r.height;
    if width == 0 || height == 0 {
        return Err(EditError::Print(format!("page {}: rendered image has no pixels", page + 1)));
    }
    let strips = encode_print_page_strips(width, height, r.rgba, force_grayscale, dpi).map_err(EditError::Print)?;
    Ok(EncodedPrintPage { width, height, dpi, strips })
}

enum PrintStripEncoding {
    /// Lossless 1-bit `DeviceGray` (`FlateDecode`), for pure black-and-white strips.
    Bilevel(Vec<u8>),
    /// Lossless 8-bit `DeviceGray` (`FlateDecode` + PNG Up `/Predictor 12`).
    GrayFlateUp(Vec<u8>),
    /// High-quality 8-bit `DeviceGray` JPEG (`DCTDecode`).
    GrayJpeg(Vec<u8>),
    /// Lossless 8-bit `DeviceRGB` (`FlateDecode` + PNG Up `/Predictor 12`).
    RgbFlateUp(Vec<u8>),
    /// High-quality 4:4:4 `DeviceRGB` JPEG (`DCTDecode`, no chroma subsampling).
    RgbJpeg(Vec<u8>),
}

impl PrintStripEncoding {
    fn raw_len(&self) -> usize {
        match self {
            Self::Bilevel(b) | Self::GrayFlateUp(b) | Self::GrayJpeg(b) | Self::RgbFlateUp(b) | Self::RgbJpeg(b) => b.len(),
        }
    }
}

struct EncodedStrip {
    y0: u32,
    y1: u32,
    encoding: PrintStripEncoding,
}

struct EncodedPrintPage {
    width: u32,
    height: u32,
    dpi: f64,
    strips: Vec<EncodedStrip>,
}

impl EncodedPrintPage {
    fn raw_len(&self) -> usize {
        self.strips.iter().fold(0usize, |acc, s| acc.saturating_add(s.encoding.raw_len()))
    }
}

/// Partition `0..height` into horizontal strips whose pixel count never exceeds
/// [`MAX_STRIP_PIXELS`], overlapping adjacent strips by 1 pixel so printer drivers that smooth
/// image edges never open a hairline seam. Pages at or below [`MAX_STRIP_PIXELS`] stay one strip.
fn strip_ranges(width: u32, height: u32) -> Vec<(u32, u32)> {
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let total = u64::from(width).saturating_mul(u64::from(height));
    if total <= MAX_STRIP_PIXELS {
        return vec![(0, height)];
    }
    let max_rows = (MAX_STRIP_PIXELS / u64::from(width)).clamp(1, u64::from(height)) as u32;
    let overlap = u32::from(max_rows >= 2);
    let step_rows = max_rows.saturating_sub(overlap).max(1);
    let num_strips = height.div_ceil(step_rows).max(1);
    let mut out = Vec::with_capacity(num_strips as usize);
    for i in 0..num_strips {
        let y0 = (u64::from(i) * u64::from(height) / u64::from(num_strips)) as u32;
        let y1_base = (u64::from(i + 1) * u64::from(height) / u64::from(num_strips)) as u32;
        let y1 = if i + 1 < num_strips {
            y1_base.saturating_add(overlap).min(height).min(y0.saturating_add(max_rows))
        } else {
            height.min(y0.saturating_add(max_rows))
        };
        if y1 > y0 {
            out.push((y0, y1));
        }
    }
    out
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

/// Apply PNG Up row prediction (filter byte `2`, ISO 32000-2 §7.4.4.4 `/Predictor 12`) and
/// Flate-compress `raw` (`height` rows of `row_bytes` each).
fn encode_flate_png_up(raw: &[u8], row_bytes: usize, height: usize) -> Result<Vec<u8>, String> {
    let stride = row_bytes.checked_add(1).ok_or_else(|| "page raster stride overflow".to_string())?;
    let pred_len = stride.checked_mul(height).ok_or_else(|| "page raster buffer overflow".to_string())?;
    let mut predicted = Vec::new();
    predicted.try_reserve_exact(pred_len).map_err(|_| "out of memory encoding print page".to_string())?;
    let mut prev: &[u8] = &[];
    for y in 0..height {
        let start = y * row_bytes;
        let Some(row) = raw.get(start..start + row_bytes) else {
            return Err("truncated print raster row".into());
        };
        predicted.push(2);
        if prev.is_empty() {
            predicted.extend_from_slice(row);
        } else {
            for (&cur, &up) in row.iter().zip(prev.iter()) {
                predicted.push(cur.wrapping_sub(up));
            }
        }
        prev = row;
    }
    let stream = Stream::flate(Dict::new(), &predicted);
    drop(predicted);
    // Copy into an exact-sized `Vec` so `Stream::flate`'s ~50% pre-allocated capacity is freed now.
    Ok(stream.raw.to_vec())
}

/// Compose premultiplied RGBA over white paper into one or more horizontal strips (each at most
/// [`MAX_STRIP_PIXELS`] pixels), picking the smallest representation per strip: lossless 1-bit
/// Flate for pure black-and-white strips, lossless PNG-Up Flate when it beats JPEG (digital text,
/// tables, vector graphics), and high-quality 4:4:4 JPEG for noisy photographic scans.
fn encode_print_page_strips(
    width: u32,
    height: u32,
    premultiplied: impl std::ops::Deref<Target = [u8]>,
    force_grayscale: bool,
    dpi: f64,
) -> Result<Vec<EncodedStrip>, String> {
    let w = usize::try_from(width).map_err(|_| "page raster too wide".to_string())?;
    let h = usize::try_from(height).map_err(|_| "page raster too tall".to_string())?;
    let expected = w.checked_mul(h).and_then(|n| n.checked_mul(4)).ok_or_else(|| "page raster size overflow".to_string())?;
    if premultiplied.len() != expected {
        return Err(format!("a {width}×{height} raster is {expected} bytes of RGBA, got {}", premultiplied.len()));
    }
    let ranges = strip_ranges(width, height);
    let mut strips = Vec::with_capacity(ranges.len());
    if ranges.len() == 1 {
        let encoding = encode_single_buffer(width, height, premultiplied, force_grayscale, dpi)?;
        strips.push(EncodedStrip { y0: 0, y1: height, encoding });
        return Ok(strips);
    }
    let pixels = premultiplied.as_chunks::<4>().0;
    for (y0, y1) in ranges {
        let sh = y1 - y0;
        let start = (y0 as usize).checked_mul(w).ok_or_else(|| "strip offset overflow".to_string())?;
        let end = (y1 as usize).checked_mul(w).ok_or_else(|| "strip offset overflow".to_string())?;
        let Some(strip_px) = pixels.get(start..end) else {
            return Err("truncated print raster strip".into());
        };
        let encoding = encode_strip_pixels(width, sh, strip_px, force_grayscale, dpi)?;
        strips.push(EncodedStrip { y0, y1, encoding });
    }
    drop(premultiplied);
    Ok(strips)
}

/// Fast path for a single-strip page that drops `premultiplied` before JPEG/Flate encoding so
/// the 4 B/px RGBA buffer is never held simultaneously with the encoder's working memory.
fn encode_single_buffer(
    width: u32,
    height: u32,
    premultiplied: impl std::ops::Deref<Target = [u8]>,
    force_grayscale: bool,
    dpi: f64,
) -> Result<PrintStripEncoding, String> {
    let w = usize::try_from(width).map_err(|_| "page raster too wide".to_string())?;
    let h = usize::try_from(height).map_err(|_| "page raster too tall".to_string())?;
    let pixels = premultiplied.as_chunks::<4>().0;
    let (is_gray, is_binary) = classify_pixels(pixels, force_grayscale);
    if is_binary {
        let packed = pack_bilevel(pixels, w, h, force_grayscale)?;
        drop(premultiplied);
        let stream = Stream::flate(Dict::new(), &packed);
        drop(packed);
        return Ok(PrintStripEncoding::Bilevel(stream.raw.to_vec()));
    }
    if is_gray {
        let gray = extract_gray(pixels, force_grayscale)?;
        drop(premultiplied);
        return encode_gray_buffer(width, height, gray, dpi);
    }
    let rgb = extract_rgb(pixels)?;
    drop(premultiplied);
    encode_rgb_buffer(width, height, rgb, dpi)
}

fn encode_strip_pixels(width: u32, height: u32, pixels: &[[u8; 4]], force_grayscale: bool, dpi: f64) -> Result<PrintStripEncoding, String> {
    let w = usize::try_from(width).map_err(|_| "page raster too wide".to_string())?;
    let h = usize::try_from(height).map_err(|_| "page raster too tall".to_string())?;
    let (is_gray, is_binary) = classify_pixels(pixels, force_grayscale);
    if is_binary {
        let packed = pack_bilevel(pixels, w, h, force_grayscale)?;
        let stream = Stream::flate(Dict::new(), &packed);
        drop(packed);
        return Ok(PrintStripEncoding::Bilevel(stream.raw.to_vec()));
    }
    if is_gray {
        let gray = extract_gray(pixels, force_grayscale)?;
        return encode_gray_buffer(width, height, gray, dpi);
    }
    let rgb = extract_rgb(pixels)?;
    encode_rgb_buffer(width, height, rgb, dpi)
}

fn classify_pixels(pixels: &[[u8; 4]], force_grayscale: bool) -> (bool, bool) {
    let mut is_gray = true;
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
            let k = 255 - px[3];
            let r = px[0].saturating_add(k);
            let g = px[1].saturating_add(k);
            let b = px[2].saturating_add(k);
            if r != g || g != b {
                is_gray = false;
                is_binary = false;
                break;
            }
            if r != 0 && r != 255 {
                is_binary = false;
            }
        }
    }
    (is_gray, is_binary)
}

fn pack_bilevel(pixels: &[[u8; 4]], w: usize, h: usize, force_grayscale: bool) -> Result<Vec<u8>, String> {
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
                let v = if force_grayscale { gray_over_white(px) } else { px[0].saturating_add(255 - px[3]) };
                if v != 0 {
                    byte |= 1u8 << (7 - bit);
                }
            }
            packed.push(byte);
        }
    }
    Ok(packed)
}

fn extract_gray(pixels: &[[u8; 4]], force_grayscale: bool) -> Result<Vec<u8>, String> {
    let mut gray = Vec::new();
    gray.try_reserve_exact(pixels.len()).map_err(|_| "out of memory encoding print page".to_string())?;
    if force_grayscale {
        for px in pixels {
            gray.push(gray_over_white(px));
        }
    } else {
        for px in pixels {
            gray.push(px[0].saturating_add(255 - px[3]));
        }
    }
    Ok(gray)
}

fn extract_rgb(pixels: &[[u8; 4]]) -> Result<Vec<u8>, String> {
    let rgb_len = pixels.len().checked_mul(3).ok_or_else(|| "page raster buffer overflow".to_string())?;
    let mut rgb = Vec::new();
    rgb.try_reserve_exact(rgb_len).map_err(|_| "out of memory encoding print page".to_string())?;
    for px in pixels {
        let k = 255 - px[3];
        rgb.push(px[0].saturating_add(k));
        rgb.push(px[1].saturating_add(k));
        rgb.push(px[2].saturating_add(k));
    }
    Ok(rgb)
}

fn encode_gray_buffer(width: u32, height: u32, gray: Vec<u8>, dpi: f64) -> Result<PrintStripEncoding, String> {
    let w = usize::try_from(width).map_err(|_| "page raster too wide".to_string())?;
    let h = usize::try_from(height).map_err(|_| "page raster too tall".to_string())?;
    let d = dpi.round() as f32;
    let mut img = craft_image_codecs::Image::from_u8(width, height, craft_image_codecs::ChannelLayout::Gray, gray).map_err(|e| e.to_string())?;
    img.meta.dpi = Some((d, d));
    let opts = craft_image_codecs::EncodeOptions {
        jpeg_quality: PRINT_JPEG_QUALITY,
        jpeg_chroma_subsampling: false,
        embed_metadata: false,
        ..Default::default()
    };
    let mut jpeg = craft_image_codecs::encode(&img, craft_image_codecs::Format::Jpeg, &opts).map_err(|e| e.to_string())?;
    if flate_may_beat_jpeg(estimate_flate_bytes(img.data(), w, h), jpeg.len()) {
        let flate = encode_flate_png_up(img.data(), w, h)?;
        if flate.len() <= jpeg.len() {
            return Ok(PrintStripEncoding::GrayFlateUp(flate));
        }
    }
    drop(img);
    jpeg.shrink_to_fit();
    Ok(PrintStripEncoding::GrayJpeg(jpeg))
}

fn encode_rgb_buffer(width: u32, height: u32, rgb: Vec<u8>, dpi: f64) -> Result<PrintStripEncoding, String> {
    let w = usize::try_from(width).map_err(|_| "page raster too wide".to_string())?;
    let h = usize::try_from(height).map_err(|_| "page raster too tall".to_string())?;
    let row_bytes = w.checked_mul(3).ok_or_else(|| "page raster row overflow".to_string())?;
    let d = dpi.round() as f32;
    let mut img = craft_image_codecs::Image::from_u8(width, height, craft_image_codecs::ChannelLayout::Rgb, rgb).map_err(|e| e.to_string())?;
    img.meta.dpi = Some((d, d));
    let opts = craft_image_codecs::EncodeOptions {
        jpeg_quality: PRINT_JPEG_QUALITY,
        jpeg_chroma_subsampling: false,
        embed_metadata: false,
        ..Default::default()
    };
    let mut jpeg = craft_image_codecs::encode(&img, craft_image_codecs::Format::Jpeg, &opts).map_err(|e| e.to_string())?;
    if flate_may_beat_jpeg(estimate_flate_bytes(img.data(), row_bytes, h), jpeg.len()) {
        let flate = encode_flate_png_up(img.data(), row_bytes, h)?;
        if flate.len() <= jpeg.len() {
            return Ok(PrintStripEncoding::RgbFlateUp(flate));
        }
    }
    drop(img);
    jpeg.shrink_to_fit();
    Ok(PrintStripEncoding::RgbJpeg(jpeg))
}

fn png_up_parms(colors: i64, width: u32) -> Object {
    let mut parms = Dict::new();
    parms.set(b"Predictor".to_vec(), Object::Int(12));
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

    let mut xobj = Dict::new();
    let mut content = String::new();
    let total_h = f64::from(p.height.max(1));
    for (idx, strip) in p.strips.into_iter().enumerate() {
        let strip_h = strip.y1.saturating_sub(strip.y0).max(1);
        let mut img_dict = Dict::new();
        img_dict.set(b"Type".to_vec(), Object::name("XObject"));
        img_dict.set(b"Subtype".to_vec(), Object::name("Image"));
        img_dict.set(b"Width".to_vec(), Object::Int(i64::from(p.width)));
        img_dict.set(b"Height".to_vec(), Object::Int(i64::from(strip_h)));
        let raw_stream = match strip.encoding {
            PrintStripEncoding::Bilevel(raw) => {
                img_dict.set(b"ColorSpace".to_vec(), Object::name("DeviceGray"));
                img_dict.set(b"BitsPerComponent".to_vec(), Object::Int(1));
                img_dict.set(b"Filter".to_vec(), Object::name("FlateDecode"));
                raw
            }
            PrintStripEncoding::GrayFlateUp(raw) => {
                img_dict.set(b"ColorSpace".to_vec(), Object::name("DeviceGray"));
                img_dict.set(b"BitsPerComponent".to_vec(), Object::Int(8));
                img_dict.set(b"Filter".to_vec(), Object::name("FlateDecode"));
                img_dict.set(b"DecodeParms".to_vec(), png_up_parms(1, p.width));
                raw
            }
            PrintStripEncoding::GrayJpeg(raw) => {
                img_dict.set(b"ColorSpace".to_vec(), Object::name("DeviceGray"));
                img_dict.set(b"BitsPerComponent".to_vec(), Object::Int(8));
                img_dict.set(b"Filter".to_vec(), Object::name("DCTDecode"));
                raw
            }
            PrintStripEncoding::RgbFlateUp(raw) => {
                img_dict.set(b"ColorSpace".to_vec(), Object::name("DeviceRGB"));
                img_dict.set(b"BitsPerComponent".to_vec(), Object::Int(8));
                img_dict.set(b"Filter".to_vec(), Object::name("FlateDecode"));
                img_dict.set(b"DecodeParms".to_vec(), png_up_parms(3, p.width));
                raw
            }
            PrintStripEncoding::RgbJpeg(raw) => {
                img_dict.set(b"ColorSpace".to_vec(), Object::name("DeviceRGB"));
                img_dict.set(b"BitsPerComponent".to_vec(), Object::Int(8));
                img_dict.set(b"Filter".to_vec(), Object::name("DCTDecode"));
                raw
            }
        };
        let img_ref = doc.add(Object::Stream(Stream::from_raw(img_dict, raw_stream)));
        let name = format!("Im{idx}");
        xobj.set(name.as_bytes().to_vec(), Object::Ref(img_ref));
        let strip_h_pt = h * f64::from(strip_h) / total_h;
        let bottom_y_pt = h * f64::from(p.height.saturating_sub(strip.y1)) / total_h;
        use std::fmt::Write as _;
        let _ = writeln!(content, "q {w:.4} 0 0 {strip_h_pt:.4} 0 {bottom_y_pt:.4} cm /{name} Do Q");
    }

    let mut res = Dict::new();
    res.set(b"XObject".to_vec(), Object::Dict(xobj));
    let content_ref = doc.add(Object::Stream(Stream::flate(Dict::new(), content.as_bytes())));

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
        let strips = encode_print_page_strips(64, 64, bw, false, 150.0).unwrap();
        assert_eq!(strips.len(), 1);
        assert!(matches!(strips[0].encoding, PrintStripEncoding::Bilevel(_)));

        // Tiny memory cap fails cleanly with a structured, localizable EditError.
        let err = rasterize_doc_with_limit(doc, &[0], &Raster { dpi: 150.0, grayscale: false }, Content::Document, 16).unwrap_err();
        assert!(matches!(err, EditError::PrintMemoryLimit { limit_mib: 1, page: 1, approx_pages: 0 }), "got {err:?}");
    }

    #[test]
    fn png_up_round_trips_rgb_and_grayscale_pixels_exactly() {
        let (w, h) = (64u32, 48u32);
        let mut expected_rgb = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                let r = ((x * 7 + y * 3) & 0xff) as u8;
                let g = (((x * 5) ^ (y * 11)) & 0xff) as u8;
                let b = ((x * 2 + y * 13) & 0xff) as u8;
                expected_rgb.extend_from_slice(&[r, g, b]);
            }
        }
        let raw = encode_flate_png_up(&expected_rgb, (w * 3) as usize, h as usize).unwrap();
        let mut dict = Dict::new();
        dict.set(b"Filter".to_vec(), Object::name("FlateDecode"));
        dict.set(b"DecodeParms".to_vec(), png_up_parms(3, w));
        let decoded = Stream::from_raw(dict, raw).decoded().unwrap();
        assert_eq!(decoded, expected_rgb, "Predictor 12 RGB stream must decode byte-identically");

        let mut expected_gray = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                expected_gray.push(((x * 4 + y * 2) & 0xff) as u8);
            }
        }
        let raw_gray = encode_flate_png_up(&expected_gray, w as usize, h as usize).unwrap();
        let mut gdict = Dict::new();
        gdict.set(b"Filter".to_vec(), Object::name("FlateDecode"));
        gdict.set(b"DecodeParms".to_vec(), png_up_parms(1, w));
        let decoded_gray = Stream::from_raw(gdict, raw_gray).decoded().unwrap();
        assert_eq!(decoded_gray, expected_gray, "Predictor 12 Gray stream must decode byte-identically");
    }

    #[test]
    fn noisy_colour_scan_picks_jpeg_and_is_much_smaller_than_flate() {
        let (w, h) = (256u32, 256u32);
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        let mut state: u32 = 0x1234_5678;
        for y in 0..h {
            for x in 0..w {
                // Pseudo-random film-grain scan noise over a smooth paper tint.
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let n1 = ((state >> 24) & 0x3f) as u8;
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let n2 = ((state >> 24) & 0x3f) as u8;
                let r = (140u8.saturating_add((x / 4) as u8 % 50)).saturating_add(n1);
                let g = (120u8.saturating_add((y / 4) as u8 % 50)).saturating_add(n2);
                let b = (110u8.saturating_add(((x ^ y) / 4) as u8 % 50)).saturating_add(n1 / 2);
                rgba.extend_from_slice(&[r, g, b, 255]);
            }
        }
        let strips = encode_print_page_strips(w, h, &rgba[..], false, 300.0).unwrap();
        assert_eq!(strips.len(), 1);
        let PrintStripEncoding::RgbJpeg(jpeg) = &strips[0].encoding else {
            panic!("noisy colour scan should select 4:4:4 JPEG rather than bloated Flate");
        };
        let rgb = extract_rgb(rgba.as_chunks::<4>().0).unwrap();
        let flate = encode_flate_png_up(&rgb, (w * 3) as usize, h as usize).unwrap();
        assert!(jpeg.len() * 2 < flate.len(), "JPEG ({}) should be far smaller than Flate ({})", jpeg.len(), flate.len());
    }

    #[test]
    fn large_300_dpi_a4_page_splits_into_windows_safe_strips() {
        // 300 DPI A4 = 2480 x 3508 = 8.7 MP (> 2^22 Windows downsampling ceiling).
        let (w, h) = (2480u32, 3508u32);
        let ranges = strip_ranges(w, h);
        assert!(ranges.len() >= 3, "8.7 MP page must split into >= 3 strips, got {ranges:?}");
        assert_eq!(ranges[0].0, 0);
        assert_eq!(ranges.last().unwrap().1, h);
        for pair in ranges.windows(2) {
            assert!(pair[0].1 >= pair[1].0, "strips must cover every row without gaps: {pair:?}");
        }
        for &(y0, y1) in &ranges {
            let px = u64::from(w) * u64::from(y1 - y0);
            assert!(px <= MAX_STRIP_PIXELS, "strip {y0}..{y1} has {px} px > {MAX_STRIP_PIXELS}");
        }

        // A small page stays a single strip.
        assert_eq!(strip_ranges(1200, 1600), vec![(0, 1600)]);
    }

    #[test]
    fn early_probe_refuses_over_cap_multi_page_job_with_approx_pages() {
        let mut s = Session::new();
        // Build a 12-page PDF with distinct non-trivial content so each page takes several KiB.
        let single = s.create_from_text("p", "Early probe memory budget test page content line 1\nline 2\nline 3").unwrap();
        let sources: Vec<(String, Arc<Vec<u8>>)> = (0..12).map(|i| (format!("p{i}.pdf"), single.clone())).collect();
        let multi = s.combine(&sources).unwrap();
        let id = s.open("multi.pdf", None, multi, None).unwrap();
        let doc = s.get(id).unwrap();
        let pages: Vec<usize> = (0..12).collect();
        // Measure one page at 150 DPI, then set a cap that fits ~4 pages so the 3-page probe
        // rejects the 12-page job up front and reports an actionable approx_pages count.
        let one_doc = rasterize_doc_with_limit(doc, &[0], &Raster { dpi: 150.0, grayscale: false }, Content::Document, 16 << 20).unwrap();
        let one_bytes = write_full(&one_doc, &SaveOptions::default()).unwrap().len();
        let cap = one_bytes * 4;
        let err = rasterize_doc_with_limit(doc, &pages, &Raster { dpi: 150.0, grayscale: false }, Content::Document, cap).unwrap_err();
        match err {
            EditError::PrintMemoryLimit { approx_pages, .. } => {
                assert!((1..=8).contains(&approx_pages), "expected realistic approx_pages around 4, got {approx_pages}");
            }
            other => panic!("expected PrintMemoryLimit, got {other:?}"),
        }
    }
}
