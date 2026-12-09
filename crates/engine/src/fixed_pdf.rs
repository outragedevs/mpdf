//! Build a clean, flat, non-editable raster PDF (`_fixiert.pdf`).
//!
//! Renders each displayed page of an [`ExportSource`] (respecting unsaved edits such as cover
//! sheets, stamps, filled form fields, comments and visible layers) at the requested resolution
//! (300 DPI by default) and assembles a brand-new PDF containing only one flat JPEG image per page
//! at the original page dimensions in points—with no editable text, form fields, annotations,
//! layers, JavaScript, embedded files, metadata or incremental history.
//!
//! Pure grayscale pages are encoded as single-channel `DeviceGray` JPEGs while pages with colour
//! (such as a blue cover sheet or red stamp) are encoded as `DeviceRGB` JPEGs. Optionally applies
//! an AES-256 permissions lock (no open password, high-resolution printing allowed, editing and
//! copying disallowed) using either a caller-supplied or randomly generated owner password.

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, PoisonError, mpsc};
use std::time::Duration;

use pdfcraft_cos::{Algorithm, Dict, Document, NewEncryption, Object, SaveOptions, Stream, write_full};
use pdfcraft_render::{PageRenderer, RenderRequest, RenderWarning};

use crate::export::ExportSource;
use crate::{Changes, Printing, Protection};

/// Default resolution for non-editable PDFs: 300 DPI keeps fine numbers and stamps sharp.
pub const DEFAULT_FIXED_DPI: f64 = 300.0;
/// Default JPEG quality (1–100): high clarity on text/tables with compact file sizes.
pub const DEFAULT_FIXED_JPEG_QUALITY: u8 = 88;
/// Suffix appended before `.pdf` for the suggested output file name.
pub const FIXED_PDF_SUFFIX: &str = "_fixiert";

const MIN_DPI: f64 = 72.0;
const MAX_DPI: f64 = 600.0;
const MIN_QUALITY: u8 = 50;
const MAX_QUALITY: u8 = 100;
/// Cap concurrent workers so multi-user RDS hosts stay within modest CPU and RAM budgets.
const MAX_WORKERS: usize = 4;
/// Approximate working-memory cap across parallel page workers (512 MiB).
const WORKER_MEMORY_BUDGET: f64 = 512.0 * 1024.0 * 1024.0;
/// Cumulative cap on accumulated page image bytes before serialization (512 MiB, matching
/// `spooler::MAX_FLATTENED_BYTES`), preventing OOM on huge or hostile documents.
const MAX_FIXED_PDF_BYTES: usize = 512 << 20;
/// ISO 32000-2 Annex C largest default user-space page side (14,400 units).
const MAX_PAGE_SIDE: f64 = 14_400.0;
/// ISO 32000-2 Annex C largest `/UserUnit` multiplier.
const MAX_USER_UNIT: f64 = 75_000.0;

/// Options controlling [`build_fixed_pdf`].
#[derive(Clone, PartialEq)]
pub struct FixedPdfOptions {
    /// Target rasterization resolution in dots per inch (72–600; default 300).
    pub dpi: f64,
    /// JPEG compression quality (50–100; default 88).
    pub jpeg_quality: u8,
    /// When `true`, also encrypt the output PDF with AES-256 permissions restrictions (open
    /// without password, high-resolution printing allowed, changes and copying disallowed).
    pub lock_permissions: bool,
    /// Optional owner password when `lock_permissions` is `true`. `None` or empty generates a
    /// random 256-bit owner password automatically.
    pub permissions_password: Option<String>,
}

impl Default for FixedPdfOptions {
    fn default() -> Self {
        Self { dpi: DEFAULT_FIXED_DPI, jpeg_quality: DEFAULT_FIXED_JPEG_QUALITY, lock_permissions: false, permissions_password: None }
    }
}

impl std::fmt::Debug for FixedPdfOptions {
    // Never log passwords.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FixedPdfOptions")
            .field("dpi", &self.dpi)
            .field("jpeg_quality", &self.jpeg_quality)
            .field("lock_permissions", &self.lock_permissions)
            .field("permissions_password", &self.permissions_password.as_ref().map(|_| "…"))
            .finish()
    }
}

/// Output of [`build_fixed_pdf`].
#[derive(Clone, Debug)]
pub struct FixedPdfResult {
    /// Complete serialized PDF bytes ready to write atomically to disk.
    pub bytes: Vec<u8>,
    /// Number of pages written.
    pub pages: usize,
    /// Number of oversized pages whose effective DPI had to be lowered to fit renderer limits.
    pub lowered_pages: usize,
    /// Lowest effective DPI used when `lowered_pages > 0`.
    pub lowest_dpi: Option<f64>,
    /// Whether AES-256 permissions locking was applied.
    pub locked: bool,
    /// Non-truncating render warnings observed per 0-based page index (e.g. colour fallbacks).
    pub warnings: Vec<(usize, RenderWarning)>,
}

/// Suggested default file name for a fixed copy of `doc_name`: `"JAB_2025.pdf"` →
/// `"JAB_2025_fixiert.pdf"`. Avoids duplicating `_fixiert` if already present.
pub fn fixed_pdf_filename(doc_name: &str) -> String {
    let trimmed = doc_name.trim();
    let base = trimmed
        .strip_suffix(".pdf")
        .or_else(|| trimmed.strip_suffix(".PDF"))
        .or_else(|| {
            if trimmed.len() >= 4 && trimmed.as_bytes().get(trimmed.len() - 4..).is_some_and(|ext| ext.eq_ignore_ascii_case(b".pdf")) {
                trimmed.get(..trimmed.len() - 4)
            } else {
                None
            }
        })
        .unwrap_or(trimmed);
    let stem = if base.is_empty() { "document" } else { base };
    if stem.ends_with(FIXED_PDF_SUFFIX) { format!("{stem}.pdf") } else { format!("{stem}{FIXED_PDF_SUFFIX}.pdf") }
}

/// Whether `a` and `b` refer to the same file path (used to avoid overwriting an open source PDF).
pub fn same_destination(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    if let (Ok(ra), Ok(rb)) = (std::fs::canonicalize(a), std::fs::canonicalize(b))
        && ra == rb
    {
        return true;
    }
    if let (Ok(aa), Ok(ab)) = (std::path::absolute(a), std::path::absolute(b)) {
        if aa == ab {
            return true;
        }
        #[cfg(windows)]
        if aa.to_string_lossy().eq_ignore_ascii_case(&ab.to_string_lossy()) {
            return true;
        }
    }
    false
}

/// Encoded page image ready to embed into the output PDF.
struct EncodedPage {
    width_px: u32,
    height_px: u32,
    box_w: f64,
    box_h: f64,
    user_unit: f64,
    grayscale: bool,
    jpeg: Vec<u8>,
    warnings: Vec<RenderWarning>,
}

struct StopWorkers<'a> {
    stop: &'a AtomicBool,
    handed_over: &'a (Mutex<usize>, Condvar),
}

impl Drop for StopWorkers<'_> {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        drop(self.handed_over.0.lock().unwrap_or_else(PoisonError::into_inner));
        self.handed_over.1.notify_all();
    }
}

/// Validate [`FixedPdfOptions`] before launching a background render.
pub fn validate_options(opts: &FixedPdfOptions) -> Result<(), String> {
    if !opts.dpi.is_finite() || !(MIN_DPI..=MAX_DPI).contains(&opts.dpi) {
        return Err(format!("DPI must be finite and between {MIN_DPI:.0} and {MAX_DPI:.0}"));
    }
    if !(MIN_QUALITY..=MAX_QUALITY).contains(&opts.jpeg_quality) {
        return Err(format!("JPEG quality must be between {MIN_QUALITY} and {MAX_QUALITY}"));
    }
    if opts.lock_permissions
        && let Some(pw) = opts.permissions_password.as_deref().filter(|s| !s.is_empty())
    {
        let prot = permissions_protection(pw.to_string());
        prot.validate().map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn permissions_protection(owner_password: String) -> Protection {
    Protection {
        open_password: None,
        permissions_password: Some(owner_password),
        printing: Printing::High,
        changes: Changes::None,
        copy: false,
        accessibility: true,
        algorithm: Algorithm::Aes256,
        encrypt_metadata: true,
    }
}

fn random_entropy() -> Result<[u8; 32], String> {
    let mut out = [0u8; 32];
    getrandom::fill(&mut out).map_err(|e| format!("no secure randomness available: {e}"))?;
    if out == [0u8; 32] {
        return Err("no secure randomness available".into());
    }
    Ok(out)
}

fn effective_dpi(size: Option<&(f32, f32)>, dpi: f64) -> f64 {
    match size {
        Some(&(w, h)) if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 => {
            f64::from(pdfcraft_render::effective_scale(w, h, (dpi / 72.0) as f32)) * 72.0
        }
        _ => dpi,
    }
}

fn page_geometry(page: usize, size: Option<&(f32, f32)>, px_w: u32, px_h: u32, used_dpi: f64) -> Result<(f64, f64, f64), String> {
    let (w, h) = match size {
        Some(&(w, h)) if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 => (f64::from(w), f64::from(h)),
        _ => {
            let d = used_dpi.max(1.0);
            (f64::from(px_w) * 72.0 / d, f64::from(px_h) * 72.0 / d)
        }
    };
    let max_side = w.max(h);
    let user_unit = if max_side > MAX_PAGE_SIDE { (max_side / MAX_PAGE_SIDE).ceil() } else { 1.0 };
    if user_unit > MAX_USER_UNIT {
        return Err(format!("page {}: physical dimensions ({w:.0}×{h:.0} pt) exceed PDF limits", page + 1));
    }
    let box_w = w / user_unit;
    let box_h = h / user_unit;
    if !box_w.is_finite() || !box_h.is_finite() || box_w <= 0.0 || box_h <= 0.0 {
        return Err(format!("page {}: invalid physical dimensions ({w:.3}×{h:.3} pt)", page + 1));
    }
    Ok((box_w, box_h, user_unit))
}

fn encode_page_jpeg(width: u32, height: u32, premultiplied: &[u8], quality: u8, dpi: f64) -> Result<(bool, Vec<u8>), String> {
    if width == 0 || height == 0 {
        return Err(format!("a {width}×{height} raster has no pixels"));
    }
    let expected = usize::try_from(width).ok().zip(usize::try_from(height).ok()).and_then(|(w, h)| w.checked_mul(h)?.checked_mul(4));
    match expected {
        Some(n) if n == premultiplied.len() => {}
        Some(n) => return Err(format!("a {width}×{height} raster is {n} bytes of RGBA, got {}", premultiplied.len())),
        None => return Err(format!("a {width}×{height} raster is too large")),
    }
    let pixels = premultiplied.as_chunks::<4>().0;
    let is_gray = pixels.iter().all(|p| p[0] == p[1] && p[1] == p[2]);
    let (layout, data) = if is_gray {
        let mut gray = Vec::new();
        gray.try_reserve_exact(pixels.len()).map_err(|_| "not enough memory to encode page image".to_string())?;
        for p in pixels {
            let k = 255 - p[3];
            gray.push(p[0].saturating_add(k));
        }
        (craft_image_codecs::ChannelLayout::Gray, gray)
    } else {
        let rgb_len = pixels.len().checked_mul(3).ok_or_else(|| "page image too large".to_string())?;
        let mut rgb = Vec::new();
        rgb.try_reserve_exact(rgb_len).map_err(|_| "not enough memory to encode page image".to_string())?;
        for p in pixels {
            let k = 255 - p[3];
            rgb.push(p[0].saturating_add(k));
            rgb.push(p[1].saturating_add(k));
            rgb.push(p[2].saturating_add(k));
        }
        (craft_image_codecs::ChannelLayout::Rgb, rgb)
    };
    let mut img = craft_image_codecs::Image::from_u8(width, height, layout, data).map_err(|e| e.to_string())?;
    let d = dpi.round() as f32;
    img.meta.dpi = Some((d, d));
    let opts = craft_image_codecs::EncodeOptions { jpeg_quality: quality.clamp(1, 100), embed_metadata: false, ..Default::default() };
    let jpeg = craft_image_codecs::encode(&img, craft_image_codecs::Format::Jpeg, &opts).map_err(|e| e.to_string())?;
    Ok((is_gray, jpeg))
}

fn render_and_encode(
    renderer: &mut PageRenderer,
    page: usize,
    size: Option<&(f32, f32)>,
    dpi: f64,
    used_dpi: f64,
    quality: u8,
) -> Result<EncodedPage, String> {
    let r = renderer.render(RenderRequest { page, scale: (dpi / 72.0) as f32, ..Default::default() });
    if let Some(e) = r.error {
        return Err(format!("page {}: {e}", page + 1));
    }
    if r.warnings.contains(&RenderWarning::ContentTruncated) {
        return Err(format!("page {}: content was truncated while rendering; cannot produce a complete non-editable PDF", page + 1));
    }
    let (grayscale, jpeg) = encode_page_jpeg(r.width, r.height, &r.rgba, quality, used_dpi)?;
    let (box_w, box_h, user_unit) = page_geometry(page, size, r.width, r.height, used_dpi)?;
    Ok(EncodedPage { width_px: r.width, height_px: r.height, box_w, box_h, user_unit, grayscale, jpeg, warnings: r.warnings })
}

fn choose_workers(src: &ExportSource, dpi: f64) -> usize {
    if src.pages <= 1 {
        return 1;
    }
    let cores = std::thread::available_parallelism().map_or(2, std::num::NonZeroUsize::get).min(MAX_WORKERS);
    // Estimate per-worker peak memory (RGBA + RGB + JPEG buffer ~ 8 bytes/pixel).
    let largest = src
        .sizes
        .iter()
        .map(|&(w, h)| {
            let s = f64::from(pdfcraft_render::effective_scale(w, h, (dpi / 72.0) as f32));
            (f64::from(w) * s).ceil() * (f64::from(h) * s).ceil() * 8.0
        })
        .fold(0.0, f64::max);
    let by_memory = if largest > 0.0 { (WORKER_MEMORY_BUDGET / largest) as usize } else { cores };
    cores.min(by_memory).min(src.pages).max(1)
}

fn append_page(doc: &mut Document, tree: pdfcraft_cos::ObjRef, kids: &mut Vec<Object>, p: EncodedPage) {
    let mut img_dict = Dict::new();
    img_dict.set(b"Type".to_vec(), Object::name("XObject"));
    img_dict.set(b"Subtype".to_vec(), Object::name("Image"));
    img_dict.set(b"Width".to_vec(), Object::Int(i64::from(p.width_px)));
    img_dict.set(b"Height".to_vec(), Object::Int(i64::from(p.height_px)));
    img_dict.set(b"ColorSpace".to_vec(), Object::name(if p.grayscale { "DeviceGray" } else { "DeviceRGB" }));
    img_dict.set(b"BitsPerComponent".to_vec(), Object::Int(8));
    img_dict.set(b"Filter".to_vec(), Object::name("DCTDecode"));
    let img_ref = doc.add(Object::Stream(Stream::from_raw(img_dict, p.jpeg)));

    let mut xobj = Dict::new();
    xobj.set(b"Im0".to_vec(), Object::Ref(img_ref));
    let mut res = Dict::new();
    res.set(b"XObject".to_vec(), Object::Dict(xobj));

    let content = format!("q {:.3} 0 0 {:.3} 0 0 cm /Im0 Do Q\n", p.box_w, p.box_h).into_bytes();
    let content_ref = doc.add(Object::Stream(Stream::flate(Dict::new(), &content)));

    let mut page = Dict::new();
    page.set(b"Type".to_vec(), Object::name("Page"));
    page.set(b"Parent".to_vec(), Object::Ref(tree));
    page.set(b"MediaBox".to_vec(), Object::Array(vec![0.into(), 0.into(), Object::Real(p.box_w), Object::Real(p.box_h)]));
    if p.user_unit > 1.0 {
        page.set(b"UserUnit".to_vec(), Object::Real(p.user_unit));
    }
    page.set(b"Resources".to_vec(), Object::Dict(res));
    page.set(b"Contents".to_vec(), Object::Ref(content_ref));
    kids.push(Object::Ref(doc.add(page)));
}

/// Render every page of `src` and build a clean, flat, non-editable PDF.
///
/// Calls `on_page(done, total)` after each page is embedded. If `cancel` becomes `true`, aborts
/// cleanly and returns `Err("cancelled")`.
pub fn build_fixed_pdf(
    src: ExportSource,
    opts: &FixedPdfOptions,
    cancel: Option<&AtomicBool>,
    mut on_page: impl FnMut(usize, usize),
) -> Result<FixedPdfResult, String> {
    validate_options(opts)?;
    if src.pages == 0 {
        return Err("the document has no pages".into());
    }
    let total = src.pages;
    let used_dpis: Vec<f64> = (0..total).map(|p| effective_dpi(src.sizes.get(p), opts.dpi)).collect();
    let mut lowered_pages = 0usize;
    let mut lowest_dpi: Option<f64> = None;
    for &used in &used_dpis {
        if used < opts.dpi - 0.5 {
            lowered_pages += 1;
            lowest_dpi = Some(lowest_dpi.map_or(used, |cur| cur.min(used)));
        }
    }

    let mut doc = Document::new_empty();
    let tree = doc
        .root()
        .and_then(|r| doc.get(r).as_dict().and_then(|d| d.reference(b"Pages")))
        .ok_or_else(|| "the new document has no page tree".to_string())?;
    let mut kids = Vec::new();
    kids.try_reserve_exact(total).map_err(|_| "not enough memory for page list".to_string())?;
    let mut warnings = Vec::new();
    let mut accumulated_bytes = 0usize;
    let check_budget = |accumulated: &mut usize, added: usize, page: usize| -> Result<(), String> {
        let next = accumulated.checked_add(added);
        if next.is_none_or(|n| n > MAX_FIXED_PDF_BYTES) {
            return Err(format!("output exceeds the {} MiB limit (stopped at page {})", MAX_FIXED_PDF_BYTES >> 20, page + 1));
        }
        if let Some(n) = next {
            *accumulated = n;
        }
        Ok(())
    };

    // Display-only view settings (reading colours, Hide all comments, transparent overlay mode)
    // must never alter or omit content from the exported document.
    let mut render_config = src.config.clone();
    render_config.reading_colors = pdfcraft_render::ReadingColors::default();
    render_config.hide_comments = false;
    render_config.transparent = false;

    let workers = choose_workers(&src, opts.dpi);
    let is_cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));

    let mut ran_parallel = false;
    if workers > 1 {
        let next = AtomicUsize::new(0);
        let stop = AtomicBool::new(false);
        let handed_over = (Mutex::new(0usize), Condvar::new());
        let (tx, rx) = mpsc::channel::<(usize, Result<EncodedPage, String>)>();
        let parallel_result: Option<Result<(), String>> = std::thread::scope(|s| {
            let mut handles = Vec::with_capacity(workers);
            for idx in 0..workers {
                let tx = tx.clone();
                let (bytes, config, sizes, used_dpis) = (&src.bytes, &render_config, &src.sizes, &used_dpis);
                let (next, stop, handed_over) = (&next, &stop, &handed_over);
                let dpi = opts.dpi;
                let quality = opts.jpeg_quality;
                let spawned = std::thread::Builder::new().name(format!("pdfcraft-fixed-{idx}")).spawn_scoped(s, move || {
                    let mut renderer = PageRenderer::new(bytes.clone(), config.clone());
                    loop {
                        let page = next.fetch_add(1, Ordering::Relaxed);
                        let Some(&used_dpi) = used_dpis.get(page) else { break };
                        let mut taken = handed_over.0.lock().unwrap_or_else(PoisonError::into_inner);
                        while page >= taken.saturating_add(workers) && !stop.load(Ordering::Relaxed) && !is_cancelled() {
                            (taken, _) = handed_over.1.wait_timeout(taken, Duration::from_millis(50)).unwrap_or_else(PoisonError::into_inner);
                        }
                        drop(taken);
                        if stop.load(Ordering::Relaxed) || is_cancelled() {
                            break;
                        }
                        let encoded =
                            catch_unwind(AssertUnwindSafe(|| render_and_encode(&mut renderer, page, sizes.get(page), dpi, used_dpi, quality)))
                                .unwrap_or_else(|_| Err(format!("page {}: rendering failed unexpectedly", page + 1)));
                        if tx.send((page, encoded)).is_err() {
                            break;
                        }
                    }
                });
                if let Ok(h) = spawned {
                    handles.push(h);
                }
            }
            drop(tx);
            if handles.is_empty() {
                // OS could not create any worker thread (e.g. under resource pressure): fall back
                // to rendering sequentially on the caller's thread.
                return None;
            }
            let stopper = StopWorkers { stop: &stop, handed_over: &handed_over };
            let mut ready = BTreeMap::new();
            let mut outcome = Ok(());
            let mut taken = 0usize;
            while taken < total {
                if is_cancelled() {
                    outcome = Err("cancelled".into());
                    break;
                }
                let Some(item) = ready.remove(&taken) else {
                    match rx.recv_timeout(Duration::from_millis(50)) {
                        Ok((idx, item)) => {
                            ready.insert(idx, item);
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            outcome = Err(format!("page {}: rendering stopped unexpectedly", taken + 1));
                            break;
                        }
                    }
                    continue;
                };
                match item {
                    Ok(mut encoded) => {
                        if let Err(e) = check_budget(&mut accumulated_bytes, encoded.jpeg.len(), taken) {
                            outcome = Err(e);
                            break;
                        }
                        for w in encoded.warnings.drain(..) {
                            warnings.push((taken, w));
                        }
                        append_page(&mut doc, tree, &mut kids, encoded);
                        taken += 1;
                        *handed_over.0.lock().unwrap_or_else(PoisonError::into_inner) = taken;
                        handed_over.1.notify_all();
                        on_page(taken, total);
                    }
                    Err(e) => {
                        outcome = Err(e);
                        break;
                    }
                }
            }
            drop(stopper);
            drop(rx);
            for h in handles {
                let _ = h.join();
            }
            Some(outcome)
        });
        if let Some(res) = parallel_result {
            res?;
            ran_parallel = true;
        }
    }

    if !ran_parallel {
        let mut renderer = PageRenderer::new(src.bytes.clone(), render_config);
        for (page, &used_dpi) in used_dpis.iter().enumerate() {
            if is_cancelled() {
                return Err("cancelled".into());
            }
            let mut encoded =
                catch_unwind(AssertUnwindSafe(|| render_and_encode(&mut renderer, page, src.sizes.get(page), opts.dpi, used_dpi, opts.jpeg_quality)))
                    .unwrap_or_else(|_| Err(format!("page {}: rendering failed unexpectedly", page + 1)))?;
            check_budget(&mut accumulated_bytes, encoded.jpeg.len(), page)?;
            for w in encoded.warnings.drain(..) {
                warnings.push((page, w));
            }
            append_page(&mut doc, tree, &mut kids, encoded);
            on_page(page + 1, total);
        }
    }

    let count = i64::try_from(kids.len()).map_err(|_| "too many pages".to_string())?;
    doc.update_dict(tree, |d| {
        d.set(b"Count".to_vec(), Object::Int(count));
        d.set(b"Kids".to_vec(), Object::Array(kids));
    })
    .map_err(|e| e.to_string())?;

    if is_cancelled() {
        return Err("cancelled".into());
    }

    if opts.lock_permissions {
        let owner_password = match opts.permissions_password.as_deref().filter(|s| !s.is_empty()) {
            Some(pw) => pw.to_string(),
            None => random_entropy()?.iter().map(|b| format!("{b:02x}")).collect(),
        };
        let prot = permissions_protection(owner_password.clone());
        prot.validate().map_err(|e| e.to_string())?;
        let seed = random_entropy()?;
        let params = NewEncryption {
            algorithm: prot.algorithm,
            user_password: "",
            owner_password: &owner_password,
            permissions: prot.permission_bits(),
            encrypt_metadata: prot.encrypt_metadata,
            seed,
        };
        doc.set_encryption(&params).map_err(|e| e.to_string())?;
    }

    let bytes = write_full(&doc, &SaveOptions::default()).map_err(|e| e.to_string())?;
    Ok(FixedPdfResult { bytes, pages: total, lowered_pages, lowest_dpi, locked: opts.lock_permissions, warnings })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::{Edit, NewAnnotation, Session, Shape, Style};

    fn multi_page_mixed_pdf() -> Vec<u8> {
        // Page 1: pure black text on white (grayscale). Page 2: red rectangle + text (colour).
        let c1 = b"BT /F1 18 Tf 40 700 Td (Invoice 12345.67 EUR) Tj ET";
        let c2 = b"0.85 0.1 0.1 rg 50 500 200 80 re f 0 0 0 rg BT /F1 16 Tf 60 530 Td (Stamped) Tj ET";
        let objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 5 0 R >> >> /Contents 6 0 R >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 842 595] /Resources << /Font << /F1 5 0 R >> >> /Contents 7 0 R >>".to_vec(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
            [format!("<< /Length {} >>\nstream\n", c1.len()).as_bytes(), c1.as_slice(), b"\nendstream"].concat(),
            [format!("<< /Length {} >>\nstream\n", c2.len()).as_bytes(), c2.as_slice(), b"\nendstream"].concat(),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![0usize];
        for (i, obj) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(obj);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for off in &offsets[1..] {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());
        out
    }

    #[test]
    fn fixed_pdf_filename_appends_fixiert_once() {
        assert_eq!(fixed_pdf_filename("JAB_2025.pdf"), "JAB_2025_fixiert.pdf");
        assert_eq!(fixed_pdf_filename("JAB_2025.PDF"), "JAB_2025_fixiert.pdf");
        assert_eq!(fixed_pdf_filename("JAB.2025.Pdf"), "JAB.2025_fixiert.pdf");
        assert_eq!(fixed_pdf_filename("JAB_2025_fixiert.pdf"), "JAB_2025_fixiert.pdf");
        assert_eq!(fixed_pdf_filename("report"), "report_fixiert.pdf");
        assert_eq!(fixed_pdf_filename("   "), "document_fixiert.pdf");
    }

    #[test]
    fn build_fixed_pdf_bakes_pages_strips_text_and_annotations_and_picks_colorspace() {
        let mut s = Session::new();
        let id = s.open("jab.pdf", None, Arc::new(multi_page_mixed_pdf()), None).unwrap();
        let shape = Shape::Note { at: [80.0, 600.0], icon: pdfcraft_annot::NoteIcon::Comment };
        s.apply(
            id,
            Edit::AddAnnotation(NewAnnotation {
                page: 0,
                style: Style::default_for(&shape),
                shape,
                contents: "Secret draft note".into(),
                author: "Clerk".into(),
            }),
        )
        .unwrap();
        let src = s.get(id).unwrap().export_source();
        let mut progress = Vec::new();
        let res = build_fixed_pdf(
            src,
            &FixedPdfOptions { dpi: 150.0, jpeg_quality: 88, lock_permissions: false, permissions_password: None },
            None,
            |done, total| progress.push((done, total)),
        )
        .unwrap();

        assert_eq!(res.pages, 2);
        assert!(!res.locked);
        assert_eq!(progress, vec![(1, 2), (2, 2)]);

        // Reopen the generated PDF and verify structure, dimensions, colorspaces, and zero text/annots.
        let mut check = Session::new();
        let out_id = check.open("jab_fixiert.pdf", None, Arc::new(res.bytes.clone()), None).unwrap();
        let doc = check.get(out_id).unwrap();
        assert!(!doc.info.encrypted);
        assert_eq!(doc.info.pages.len(), 2);
        assert!((doc.info.pages[0].width - 595.0).abs() < 0.5 && (doc.info.pages[0].height - 842.0).abs() < 0.5);
        assert!((doc.info.pages[1].width - 842.0).abs() < 0.5 && (doc.info.pages[1].height - 595.0).abs() < 0.5);
        assert!(doc.info.annotations.is_empty(), "annotations must be stripped");
        assert!(doc.info.fields.is_empty());

        // No extractable text on either page, and page 2 renders the red block faithfully.
        let mut renderer = PageRenderer::new(Arc::new(res.bytes.clone()), Default::default());
        for p in 0..2 {
            let txt = renderer.render(RenderRequest { page: p, kind: pdfcraft_render::RequestKind::Text, scale: 1.0, ..Default::default() });
            assert!(txt.text.is_none_or(|t| t.plain_text().trim().is_empty()), "page {p} must have no editable text");
        }
        let page2_img = renderer.render(RenderRequest { page: 1, scale: 1.0, ..Default::default() });
        assert!(page2_img.error.is_none());
        let has_red = page2_img.rgba.as_chunks::<4>().0.iter().any(|px| px[0] > 170 && px[1] < 80 && px[2] < 80);
        assert!(has_red, "colour page must preserve red stamp/rectangle");

        // Verify page 2 uses DeviceRGB while pure grayscale pages use DeviceGray.
        let image_colorspace = |bytes: Vec<u8>, page_idx: usize| {
            let cos = Document::open(Arc::new(bytes)).unwrap();
            let root = cos.root().unwrap();
            let pages_ref = cos.get(root).as_dict().unwrap().reference(b"Pages").unwrap();
            let pages_obj = cos.get(pages_ref);
            let kids = pages_obj.as_dict().unwrap().get(b"Kids").unwrap().as_array().unwrap();
            let page_ref = kids[page_idx].as_ref().unwrap();
            let page_obj = cos.get(page_ref);
            let pd = page_obj.as_dict().unwrap();
            let res_obj = cos.resolve(pd.get(b"Resources").unwrap());
            let res_d = res_obj.as_dict().unwrap();
            let xobj_obj = cos.resolve(res_d.get(b"XObject").unwrap());
            let xobj = xobj_obj.as_dict().unwrap();
            let im_ref = xobj.reference(b"Im0").unwrap();
            match cos.get(im_ref).as_ref() {
                Object::Stream(s) => s.dict.name(b"ColorSpace").unwrap().to_vec(),
                other => panic!("expected image stream, got {other:?}"),
            }
        };
        assert_eq!(image_colorspace(res.bytes, 1), b"DeviceRGB");

        // Test pure grayscale on a clean note-free page.
        let mut s_gray = Session::new();
        let g_id = s_gray.open("gray.pdf", None, Arc::new(multi_page_mixed_pdf()), None).unwrap();
        let gray_res =
            build_fixed_pdf(s_gray.get(g_id).unwrap().export_source(), &FixedPdfOptions { dpi: 150.0, ..Default::default() }, None, |_, _| {})
                .unwrap();
        assert_eq!(image_colorspace(gray_res.bytes, 0), b"DeviceGray");
    }

    #[test]
    fn build_fixed_pdf_optional_permissions_lock_opens_without_password_and_forbids_edits() {
        let mut s = Session::new();
        let id = s.open("jab.pdf", None, Arc::new(multi_page_mixed_pdf()), None).unwrap();
        let src = s.get(id).unwrap().export_source();

        // Random owner password when permissions_password is None.
        let res = build_fixed_pdf(
            src.clone(),
            &FixedPdfOptions { dpi: 100.0, jpeg_quality: 85, lock_permissions: true, permissions_password: None },
            None,
            |_, _| {},
        )
        .unwrap();
        assert!(res.locked);
        let bytes = Arc::new(res.bytes);
        let cos = Document::open_with_password(bytes.clone(), None).expect("must open without a user password");
        let perms = cos.permissions().expect("must carry PDF permissions");
        assert!(!perms.owner, "opening without password must not grant owner rights");
        assert!(perms.print_high_quality(), "high-resolution printing must remain allowed");
        assert!(!perms.modify(), "modifying content must be disallowed");
        assert!(!perms.copy(), "copying must be disallowed");
        assert!(!perms.annotate(), "annotating must be disallowed");

        // Explicit owner password unlocks owner rights when supplied.
        let res_pw = build_fixed_pdf(
            src,
            &FixedPdfOptions { dpi: 100.0, jpeg_quality: 85, lock_permissions: true, permissions_password: Some("kanzlei-owner".into()) },
            None,
            |_, _| {},
        )
        .unwrap();
        let cos_owner = Document::open_with_password(Arc::new(res_pw.bytes), Some("kanzlei-owner")).unwrap();
        assert!(cos_owner.permissions().unwrap().owner);

        // Debug redaction sanity check.
        let opts = FixedPdfOptions { lock_permissions: true, permissions_password: Some("super-secret".into()), ..Default::default() };
        assert!(!format!("{opts:?}").contains("super-secret"));
    }

    #[test]
    fn build_fixed_pdf_honours_cancellation() {
        let mut s = Session::new();
        let id = s.open("jab.pdf", None, Arc::new(multi_page_mixed_pdf()), None).unwrap();
        let src = s.get(id).unwrap().export_source();
        let cancel = AtomicBool::new(true);
        let err = build_fixed_pdf(src, &FixedPdfOptions { dpi: 100.0, ..Default::default() }, Some(&cancel), |_, _| {}).unwrap_err();
        assert_eq!(err, "cancelled");

        // Mid-render cancellation across parallel workers (> MAX_WORKERS pages) must wake waiting
        // workers and return cleanly without deadlocking.
        let mut objs: Vec<String> = vec!["<< /Type /Catalog /Pages 2 0 R >>".into()];
        let page_count = 10usize;
        let kids: Vec<String> = (0..page_count).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
        objs.push(format!("<< /Type /Pages /Kids [{}] /Count {page_count} /MediaBox [0 0 200 300] >>", kids.join(" ")));
        objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
        for i in 0..page_count {
            objs.push(format!("<< /Type /Page /Parent 2 0 R /Contents {} 0 R /Resources << /Font << /F1 3 0 R >> >> >>", 5 + 2 * i));
            let body = format!("BT /F1 18 Tf 20 150 Td (Page {}) Tj ET", i + 1);
            objs.push(format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len()));
        }
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offs {
            pdf.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());

        let mut s2 = Session::new();
        let id2 = s2.open("many.pdf", None, Arc::new(pdf), None).unwrap();
        let cancel2 = AtomicBool::new(false);
        let err = build_fixed_pdf(
            s2.get(id2).unwrap().export_source(),
            &FixedPdfOptions { dpi: 100.0, ..Default::default() },
            Some(&cancel2),
            |done, _| {
                if done >= 1 {
                    cancel2.store(true, Ordering::Release);
                }
            },
        )
        .unwrap_err();
        assert_eq!(err, "cancelled");
    }

    #[test]
    fn build_fixed_pdf_preserves_large_user_unit_page_dimensions() {
        // Large-format page: 10,000 × 5,000 user units with /UserUnit 2 => 20,000 × 10,000 pt.
        let objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 10000 5000] /UserUnit 2 >>".to_vec(),
        ];
        let mut pdf = b"%PDF-1.6\n".to_vec();
        let mut offsets = vec![0usize];
        for (i, obj) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            pdf.extend_from_slice(obj);
            pdf.extend_from_slice(b"\nendobj\n");
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for off in &offsets[1..] {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());

        let mut s = Session::new();
        let id = s.open("blueprint.pdf", None, Arc::new(pdf), None).unwrap();
        let res = build_fixed_pdf(s.get(id).unwrap().export_source(), &FixedPdfOptions { dpi: 72.0, ..Default::default() }, None, |_, _| {}).unwrap();
        assert_eq!(res.lowered_pages, 1, "oversized blueprint must report lowered effective DPI");

        let mut check = Session::new();
        let out_id = check.open("blueprint_fixiert.pdf", None, Arc::new(res.bytes.clone()), None).unwrap();
        let p = &check.get(out_id).unwrap().info.pages[0];
        assert!(
            (p.width - 20_000.0).abs() < 1.0 && (p.height - 10_000.0).abs() < 1.0,
            "physical size must stay 20000x10000 pt, got {}x{}",
            p.width,
            p.height
        );

        let cos = Document::open(Arc::new(res.bytes)).unwrap();
        let root = cos.root().unwrap();
        let pages_ref = cos.get(root).as_dict().unwrap().reference(b"Pages").unwrap();
        let pages_obj = cos.get(pages_ref);
        let page_ref = pages_obj.as_dict().unwrap().get(b"Kids").unwrap().as_array().unwrap()[0].as_ref().unwrap();
        let page_obj = cos.get(page_ref);
        let pd = page_obj.as_dict().unwrap();
        assert_eq!(pd.get(b"UserUnit").and_then(Object::as_f64), Some(2.0), "must emit /UserUnit 2 to keep /MediaBox <= 14400");
    }

    #[test]
    fn build_fixed_pdf_ignores_display_only_reading_colors() {
        let mut s = Session::new();
        let id = s.open("jab.pdf", None, Arc::new(multi_page_mixed_pdf()), None).unwrap();
        let mut src = s.get(id).unwrap().export_source();
        // Enable white-on-black accessibility reading colours on the source config.
        src.config.reading_colors = pdfcraft_render::ReadingColors {
            params: Some(pdfcraft_render::ReadingParams { text: [255, 255, 255], background: [0, 0, 0], only_black: false, line_art: true }),
        };
        let res = build_fixed_pdf(src, &FixedPdfOptions { dpi: 100.0, ..Default::default() }, None, |_, _| {}).unwrap();
        let mut renderer = PageRenderer::new(Arc::new(res.bytes), Default::default());
        let img = renderer.render(RenderRequest { page: 0, scale: 1.0, ..Default::default() });
        assert!(img.error.is_none());
        // Corner pixel (0, 0) must stay white paper, not black accessibility background.
        assert!(img.rgba[0] > 230 && img.rgba[1] > 230 && img.rgba[2] > 230, "paper must remain white, got {:?}", &img.rgba[0..4]);
    }
}
