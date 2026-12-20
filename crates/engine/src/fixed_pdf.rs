//! Build a clean, flat, non-editable raster PDF (`_fixiert.pdf`).
//!
//! Renders each displayed page of an [`ExportSource`] (respecting unsaved edits such as cover
//! sheets, stamps, filled form fields, visible markup and visible layers) at the requested
//! resolution (300 DPI by default, or 200 / 150 DPI in Compact / Small modes) and assembles a
//! brand-new PDF containing only one flat raster image per page at the exact original physical page
//! dimensions—with no editable text, form fields, annotations, layers, JavaScript, embedded files,
//! metadata or incremental history.
//!
//! Per-page encoding chooses the smallest sharp representation automatically:
//! - Pure 1-bit black-and-white pages → lossless 1-bit `DeviceGray` + `FlateDecode`.
//! - Grayscale pages → lossless 8-bit `DeviceGray` + `FlateDecode` (PNG Up predictor) or
//!   `DeviceGray` JPEG, whichever is smaller (text/table pages compress sharply & losslessly to a
//!   fraction of JPEG size; noisy scans use JPEG).
//! - Colour pages (such as a blue cover sheet or red stamp) → lossless `DeviceRGB` + `FlateDecode`
//!   (PNG Up predictor) or 4:4:4 `DeviceRGB` JPEG (`jpeg_chroma_subsampling: false`, preventing
//!   colour fringes around stamps and coloured text), whichever is smaller.
//!
//! Optionally applies an AES-256 permissions lock (no open password, high-resolution printing
//! allowed, editing and copying disallowed) using either a caller-supplied or randomly generated
//! owner password.

use std::collections::BTreeMap;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};
use std::time::Duration;

use pdfcraft_cos::{Algorithm, Dict, Document, NewEncryption, Object, SaveOptions, Stream, write_full, write_incremental};
use pdfcraft_render::{PageRenderer, RenderRequest, RenderWarning};

use crate::export::ExportSource;
use crate::{Changes, Printing, Protection};

/// Default resolution for non-editable PDFs: 300 DPI keeps fine numbers and stamps sharp.
pub const DEFAULT_FIXED_DPI: f64 = 300.0;
/// Compact resolution preset: 200 DPI yields smaller files for bank/ELSTER upload limits while
/// keeping financial tables and stamps clearly legible.
pub const COMPACT_FIXED_DPI: f64 = 200.0;
/// Small resolution preset: 150 DPI produces the smallest files (e.g. for strict email attachment
/// limits or very long scanned documents) while keeping regular office text legible.
pub const SMALL_FIXED_DPI: f64 = 150.0;
/// Default JPEG quality (1–100) when JPEG beats lossless FlateDecode (e.g. photographic scans).
pub const DEFAULT_FIXED_JPEG_QUALITY: u8 = 88;
/// Suffix appended before `.pdf` for the suggested output file name.
pub const FIXED_PDF_SUFFIX: &str = "_fixiert";

const MIN_DPI: f64 = 72.0;
const MAX_DPI: f64 = 600.0;
const MIN_QUALITY: u8 = 50;
const MAX_QUALITY: u8 = 100;
/// Cap concurrent workers so multi-user RDS hosts stay within modest CPU and RAM budgets.
const MAX_WORKERS: usize = 4;
/// Approximate working-memory cap across parallel page workers (320 MiB, including each worker's
/// `PageRenderer` decoded-image cache). Keeps A4 300 DPI at 2 workers (instead of 4 × ~160 MiB),
/// A4 200/150 DPI at up to 3 workers, and A3 300 DPI at 1 worker.
const WORKER_MEMORY_BUDGET: f64 = 320.0 * 1024.0 * 1024.0;
/// Each worker constructs its own `PageRenderer`, whose `hayro` `DecodedImageCache` can hold up
/// to 64 MiB of decoded source images. Account for it explicitly in worker sizing.
const WORKER_RENDERER_CACHE_BYTES: f64 = 64.0 * 1024.0 * 1024.0;
/// Largest uncompressed 8-bit grayscale or RGB buffer (48 MiB) on which we attempt a lossless
/// Flate + PNG-Up trial alongside JPEG. Covers A4 300 DPI RGB (~26 MiB) and A3 300 DPI gray
/// (~17 MiB) while preventing giant 20–64 MP colour rasters from allocating hundreds of MiB of
/// Flate scratch before choosing JPEG.
const MAX_FLATE_TRY_BYTES: usize = 48 << 20;
/// Conservative per-worker peak scratch memory per pixel (bytes):
/// RGBA (4) is dropped before Flate runs, leaving RGB (3) + PNG-Up scratch (3) + worst-case
/// incompressible Flate output (~3.1) plus deflate/Vec overhead (~1.9).
const WORKER_BYTES_PER_PIXEL: f64 = 11.0;
/// Cumulative cap on accumulated encoded page image bytes before serialization (200 MiB).
/// Keeping encoded streams ≤ 200 MiB bounds peak memory during `write_full` + optional AES-256
/// encryption to roughly ~500–600 MiB on multi-user RDS hosts while still fitting hundreds of
/// dense 300 DPI pages.
const MAX_FIXED_PDF_BYTES: usize = 200 << 20;
/// ISO 32000-2 Annex C largest default user-space page side (14,400 units).
const MAX_PAGE_SIDE: f64 = 14_400.0;
/// ISO 32000-2 Annex C largest `/UserUnit` multiplier.
const MAX_USER_UNIT: f64 = 75_000.0;

/// Structured errors returned by [`build_fixed_pdf`] and [`validate_options`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FixedPdfError {
    InvalidDpi,
    InvalidQuality,
    InvalidPassword(String),
    NoPages,
    Cancelled,
    RenderPage { page: usize, detail: String },
    ContentTruncated { page: usize },
    InvalidDimensions { page: usize },
    DimensionsTooLarge { page: usize },
    SizeLimitExceeded { limit_mib: usize, page: usize },
    OutOfMemory,
    NoRandomness,
    HiddenCommentsFilterFailed,
    Encode(String),
    Pdf(String),
}

impl FixedPdfError {
    /// Whether this error represents invalid caller arguments (maps to `InvalidArgs` in CLI/MCP).
    pub fn is_invalid_args(&self) -> bool {
        matches!(self, Self::InvalidDpi | Self::InvalidQuality | Self::InvalidPassword(_))
    }
}

impl fmt::Display for FixedPdfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDpi => write!(f, "DPI must be finite and between {MIN_DPI:.0} and {MAX_DPI:.0}"),
            Self::InvalidQuality => write!(f, "JPEG quality must be between {MIN_QUALITY} and {MAX_QUALITY}"),
            Self::InvalidPassword(detail) => write!(f, "{detail}"),
            Self::NoPages => write!(f, "the document has no pages"),
            Self::Cancelled => write!(f, "cancelled"),
            Self::RenderPage { page, detail } => write!(f, "page {page}: {detail}"),
            Self::ContentTruncated { page } => {
                write!(f, "page {page}: content was truncated while rendering; cannot produce a complete non-editable PDF")
            }
            Self::InvalidDimensions { page } => write!(f, "page {page}: invalid physical dimensions"),
            Self::DimensionsTooLarge { page } => write!(f, "page {page}: physical dimensions exceed PDF limits"),
            Self::SizeLimitExceeded { limit_mib, page } => {
                write!(f, "output exceeds the {limit_mib} MiB limit (stopped at page {page})")
            }
            Self::OutOfMemory => write!(f, "not enough memory to encode page image"),
            Self::NoRandomness => write!(f, "no secure randomness available"),
            Self::HiddenCommentsFilterFailed => {
                write!(f, "could not filter hidden comments on every page while preserving Fill & Sign entries; show comments before exporting")
            }
            Self::Encode(detail) | Self::Pdf(detail) => write!(f, "{detail}"),
        }
    }
}

impl std::error::Error for FixedPdfError {}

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

impl fmt::Debug for FixedPdfOptions {
    // Never log passwords.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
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

/// Encoded image payload for one page. Each buffer is exact-sized before storing so `Stream::flate`
/// or JPEG encoder scratch capacity is never retained across pages.
enum PageImage {
    /// Lossless 1-bit `DeviceGray` stream encoded with `FlateDecode`.
    BilevelFlate(Vec<u8>),
    /// Lossless 8-bit `DeviceGray` stream encoded with `FlateDecode` + PNG Up predictor (`/Predictor 12`).
    GrayFlateUp(Vec<u8>),
    /// Lossy 8-bit `DeviceGray` stream encoded with `DCTDecode`.
    GrayJpeg(Vec<u8>),
    /// Lossless 8-bit `DeviceRGB` stream encoded with `FlateDecode` + PNG Up predictor (`/Predictor 12`).
    RgbFlateUp(Vec<u8>),
    /// Lossy 8-bit `DeviceRGB` stream encoded with 4:4:4 `DCTDecode` (no chroma subsampling).
    RgbJpeg(Vec<u8>),
}

impl PageImage {
    fn encoded_len(&self) -> usize {
        match self {
            Self::BilevelFlate(b) | Self::GrayFlateUp(b) | Self::GrayJpeg(b) | Self::RgbFlateUp(b) | Self::RgbJpeg(b) => b.len(),
        }
    }
}

/// Encoded page image ready to embed into the output PDF.
struct EncodedPage {
    width_px: u32,
    height_px: u32,
    box_w: f64,
    box_h: f64,
    user_unit: f64,
    image: PageImage,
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
pub fn validate_options(opts: &FixedPdfOptions) -> Result<(), FixedPdfError> {
    if !opts.dpi.is_finite() || !(MIN_DPI..=MAX_DPI).contains(&opts.dpi) {
        return Err(FixedPdfError::InvalidDpi);
    }
    if !(MIN_QUALITY..=MAX_QUALITY).contains(&opts.jpeg_quality) {
        return Err(FixedPdfError::InvalidQuality);
    }
    if opts.lock_permissions
        && let Some(pw) = opts.permissions_password.as_deref().filter(|s| !s.is_empty())
    {
        let prot = permissions_protection(pw.to_string());
        prot.validate().map_err(|e| FixedPdfError::InvalidPassword(e.to_string()))?;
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

fn random_entropy() -> Result<[u8; 32], FixedPdfError> {
    let mut out = [0u8; 32];
    getrandom::fill(&mut out).map_err(|_| FixedPdfError::NoRandomness)?;
    if out == [0u8; 32] {
        return Err(FixedPdfError::NoRandomness);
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

fn page_geometry(page: usize, size: Option<&(f32, f32)>, px_w: u32, px_h: u32, used_dpi: f64) -> Result<(f64, f64, f64), FixedPdfError> {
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
        return Err(FixedPdfError::DimensionsTooLarge { page: page + 1 });
    }
    let box_w = w / user_unit;
    let box_h = h / user_unit;
    if !box_w.is_finite() || !box_h.is_finite() || box_w <= 0.0 || box_h <= 0.0 {
        return Err(FixedPdfError::InvalidDimensions { page: page + 1 });
    }
    Ok((box_w, box_h, user_unit))
}

/// Apply PNG Up row prediction (filter byte `2`, ISO 32000-2 §7.4.4.4 `/Predictor 12`) and
/// Flate-compress `raw` (`height` rows of `row_bytes` each).
fn encode_flate_png_up(raw: &[u8], row_bytes: usize, height: usize) -> Result<Vec<u8>, FixedPdfError> {
    let stride = row_bytes.checked_add(1).ok_or(FixedPdfError::OutOfMemory)?;
    let pred_len = stride.checked_mul(height).ok_or(FixedPdfError::OutOfMemory)?;
    let mut predicted = Vec::new();
    predicted.try_reserve_exact(pred_len).map_err(|_| FixedPdfError::OutOfMemory)?;
    let mut prev: &[u8] = &[];
    for y in 0..height {
        let start = y * row_bytes;
        let Some(row) = raw.get(start..start + row_bytes) else {
            return Err(FixedPdfError::Encode("raster row out of bounds".into()));
        };
        predicted.push(2); // PNG Up filter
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
    // `Stream::flate` reserves ~50% of uncompressed input capacity inside `Bytes`; copy out the
    // compressed bytes into an exact-sized `Vec` so multi-MiB spare capacity is released at once.
    Ok(stream.raw.to_vec())
}

/// Pack a pure binary (0 or 255) grayscale buffer into 1-bit MSB-first rows and Flate-compress.
fn encode_bilevel_flate(gray: &[u8], width: usize, height: usize) -> Result<Vec<u8>, FixedPdfError> {
    let row_bytes = width.div_ceil(8);
    let total = row_bytes.checked_mul(height).ok_or(FixedPdfError::OutOfMemory)?;
    let mut packed = Vec::new();
    packed.try_reserve_exact(total).map_err(|_| FixedPdfError::OutOfMemory)?;
    for y in 0..height {
        let row_start = y * width;
        let Some(row) = gray.get(row_start..row_start + width) else {
            return Err(FixedPdfError::Encode("bilevel row out of bounds".into()));
        };
        for chunk in row.chunks(8) {
            let mut byte = 0u8;
            for (bit, &px) in chunk.iter().enumerate() {
                if px != 0 {
                    byte |= 1u8 << (7 - bit);
                }
            }
            packed.push(byte);
        }
    }
    let stream = Stream::flate(Dict::new(), &packed);
    drop(packed);
    Ok(stream.raw.to_vec())
}

/// Fast lossless Flate size estimate before allocating full-page PNG-Up / Flate buffers.
///
/// Applies PNG-Up prediction to contiguous 6-row strips distributed across the page (up to ~256
/// KiB of raw bytes total) and takes the smaller of:
/// 1. Compressing all strips together (capturing cross-strip LZ77 repetition on repeating
///    horizontal textures), and
/// 2. The median per-strip compressed size scaled to the full raster (robust against multiple
///    narrow textured bands landing on sampled strips of an otherwise white digital page, while
///    scans with widespread noise stay well above JPEG size).
pub(crate) fn estimate_flate_bytes(raw: &[u8], row_bytes: usize, height: usize) -> Option<usize> {
    if raw.len() > MAX_FLATE_TRY_BYTES || row_bytes == 0 {
        return None;
    }
    if height < 2 {
        return Some(raw.len());
    }
    // Scale strip thickness down on very wide pages so the 256 KiB sample budget still spreads
    // across at least 6 vertical positions instead of sampling only the top header rows.
    let max_sample_rows = (256 * 1024 / row_bytes).clamp(4, 36);
    let strip_rows = (max_sample_rows / 6).clamp(1, 6);
    let max_strips = (max_sample_rows / strip_rows).max(1);
    let usable = height - 1;
    let strips = max_strips.min((usable / strip_rows).max(1));
    let span = usable.saturating_sub(strip_rows);
    let total_cap = (strips * strip_rows).checked_mul(row_bytes)?;
    let mut all_strips = Vec::new();
    all_strips.try_reserve_exact(total_cap).ok()?;
    let mut per_strip: Vec<(usize, usize)> = Vec::with_capacity(strips);
    let mut last_y = 0usize;
    for s in 0..strips {
        let base_y = if strips == 1 { 1 } else { 1 + (s * span) / (strips - 1) };
        let start = all_strips.len();
        for offset in 0..strip_rows {
            let y = base_y + offset;
            if y >= height || y <= last_y {
                continue;
            }
            last_y = y;
            let Some(cur) = raw.get(y * row_bytes..(y + 1) * row_bytes) else { break };
            let Some(up) = raw.get((y - 1) * row_bytes..y * row_bytes) else { break };
            for (&a, &b) in cur.iter().zip(up.iter()) {
                all_strips.push(a.wrapping_sub(b));
            }
        }
        if let Some(strip_slice) = all_strips.get(start..)
            && !strip_slice.is_empty()
        {
            let compressed = Stream::flate(Dict::new(), strip_slice);
            per_strip.push((compressed.raw.len(), strip_slice.len()));
        }
    }
    if all_strips.is_empty() || per_strip.is_empty() {
        return None;
    }
    let raw_len = u128::try_from(raw.len()).ok()?;
    let combined_comp = u128::try_from(Stream::flate(Dict::new(), &all_strips).raw.len()).ok()?;
    let combined_est = combined_comp.checked_mul(raw_len)? / u128::try_from(all_strips.len()).ok()?;

    per_strip.sort_unstable_by_key(|&(comp, raw_s)| {
        u128::try_from(comp).unwrap_or(0).saturating_mul(raw_len).checked_div(u128::try_from(raw_s).unwrap_or(1)).unwrap_or(u128::MAX)
    });
    let est = per_strip
        .get((per_strip.len() - 1) / 2)
        .and_then(|&(med_comp, med_raw)| u128::try_from(med_comp).ok()?.checked_mul(raw_len)?.checked_div(u128::try_from(med_raw).ok()?))
        .map_or(combined_est, |med_est| combined_est.min(med_est));
    usize::try_from(est).ok()
}

/// Whether `est` is small enough (within 10% margin of `jpeg_len`) to justify running full-page
/// PNG-Up Flate compression.
pub(crate) fn flate_may_beat_jpeg(est: Option<usize>, jpeg_len: usize) -> bool {
    est.is_some_and(|e| e.saturating_mul(10) <= jpeg_len.saturating_mul(11))
}

fn encode_page_image(
    width: u32,
    height: u32,
    premultiplied: impl std::ops::Deref<Target = [u8]>,
    quality: u8,
    dpi: f64,
    cancelled: &dyn Fn() -> bool,
) -> Result<PageImage, FixedPdfError> {
    if width == 0 || height == 0 {
        return Err(FixedPdfError::Encode(format!("a {width}×{height} raster has no pixels")));
    }
    let w = usize::try_from(width).map_err(|_| FixedPdfError::OutOfMemory)?;
    let h = usize::try_from(height).map_err(|_| FixedPdfError::OutOfMemory)?;
    let expected = w.checked_mul(h).and_then(|n| n.checked_mul(4)).ok_or(FixedPdfError::OutOfMemory)?;
    if expected != premultiplied.len() {
        return Err(FixedPdfError::Encode(format!("a {width}×{height} raster is {expected} bytes of RGBA, got {}", premultiplied.len())));
    }
    let pixels = premultiplied.as_chunks::<4>().0;
    let mut is_gray = true;
    let mut is_binary = true;
    for p in pixels {
        let k = 255 - p[3];
        let r = p[0].saturating_add(k);
        let g = p[1].saturating_add(k);
        let b = p[2].saturating_add(k);
        if r != g || g != b {
            is_gray = false;
            is_binary = false;
            break;
        }
        if r != 0 && r != 255 {
            is_binary = false;
        }
    }

    let d = dpi.round() as f32;
    if is_gray {
        let mut gray = Vec::new();
        gray.try_reserve_exact(pixels.len()).map_err(|_| FixedPdfError::OutOfMemory)?;
        for p in pixels {
            let k = 255 - p[3];
            gray.push(p[0].saturating_add(k));
        }
        // Release the 4 B/px RGBA raster before allocating JPEG / PNG-Up / Flate buffers.
        drop(premultiplied);
        if is_binary {
            return Ok(PageImage::BilevelFlate(encode_bilevel_flate(&gray, w, h)?));
        }
        if cancelled() {
            return Err(FixedPdfError::Cancelled);
        }
        let mut img = craft_image_codecs::Image::from_u8(width, height, craft_image_codecs::ChannelLayout::Gray, gray)
            .map_err(|e| FixedPdfError::Encode(e.to_string()))?;
        img.meta.dpi = Some((d, d));
        let opts = craft_image_codecs::EncodeOptions {
            jpeg_quality: quality.clamp(1, 100),
            jpeg_chroma_subsampling: false,
            embed_metadata: false,
            ..Default::default()
        };
        let mut jpeg = craft_image_codecs::encode(&img, craft_image_codecs::Format::Jpeg, &opts).map_err(|e| FixedPdfError::Encode(e.to_string()))?;
        if cancelled() {
            return Err(FixedPdfError::Cancelled);
        }
        // Only run full-page lossless Flate + PNG Up when the ~1 ms row sample predicts it can
        // beat JPEG (with a 10% margin): digital text/table pages win losslessly while scans skip
        // the expensive full-page Flate pass completely.
        if flate_may_beat_jpeg(estimate_flate_bytes(img.data(), w, h), jpeg.len()) {
            let flate = encode_flate_png_up(img.data(), w, h)?;
            if flate.len() <= jpeg.len() {
                return Ok(PageImage::GrayFlateUp(flate));
            }
        }
        drop(img);
        jpeg.shrink_to_fit();
        Ok(PageImage::GrayJpeg(jpeg))
    } else {
        let rgb_len = pixels.len().checked_mul(3).ok_or(FixedPdfError::OutOfMemory)?;
        let mut rgb = Vec::new();
        rgb.try_reserve_exact(rgb_len).map_err(|_| FixedPdfError::OutOfMemory)?;
        for p in pixels {
            let k = 255 - p[3];
            rgb.push(p[0].saturating_add(k));
            rgb.push(p[1].saturating_add(k));
            rgb.push(p[2].saturating_add(k));
        }
        // Release the 4 B/px RGBA raster before allocating JPEG / PNG-Up / Flate buffers.
        drop(premultiplied);
        if cancelled() {
            return Err(FixedPdfError::Cancelled);
        }
        let row_bytes = w.checked_mul(3).ok_or(FixedPdfError::OutOfMemory)?;
        let mut img = craft_image_codecs::Image::from_u8(width, height, craft_image_codecs::ChannelLayout::Rgb, rgb)
            .map_err(|e| FixedPdfError::Encode(e.to_string()))?;
        img.meta.dpi = Some((d, d));
        let opts = craft_image_codecs::EncodeOptions {
            jpeg_quality: quality.clamp(1, 100),
            jpeg_chroma_subsampling: false,
            embed_metadata: false,
            ..Default::default()
        };
        let mut jpeg = craft_image_codecs::encode(&img, craft_image_codecs::Format::Jpeg, &opts).map_err(|e| FixedPdfError::Encode(e.to_string()))?;
        if cancelled() {
            return Err(FixedPdfError::Cancelled);
        }
        // For coloured pages (e.g. cover sheets or red stamps on white text pages), compare
        // lossless RGB Flate (PNG Up) against 4:4:4 JPEG only when the sampled estimate predicts
        // Flate can beat JPEG (10% margin), so noisy colour scans never waste CPU on Flate.
        if flate_may_beat_jpeg(estimate_flate_bytes(img.data(), row_bytes, h), jpeg.len()) {
            let flate = encode_flate_png_up(img.data(), row_bytes, h)?;
            if flate.len() <= jpeg.len() {
                return Ok(PageImage::RgbFlateUp(flate));
            }
        }
        drop(img);
        jpeg.shrink_to_fit();
        Ok(PageImage::RgbJpeg(jpeg))
    }
}

fn render_and_encode(
    renderer: &mut PageRenderer,
    page: usize,
    size: Option<&(f32, f32)>,
    used_dpi: f64,
    opts: &FixedPdfOptions,
    cancel: Option<&Arc<AtomicBool>>,
    stop: Option<&AtomicBool>,
) -> Result<EncodedPage, FixedPdfError> {
    let cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed)) || stop.is_some_and(|s| s.load(Ordering::Relaxed));
    if cancelled() {
        return Err(FixedPdfError::Cancelled);
    }
    let r = renderer.render_cancelable(RenderRequest { page, scale: (opts.dpi / 72.0) as f32, ..Default::default() }, cancel.cloned());
    if cancelled() {
        return Err(FixedPdfError::Cancelled);
    }
    if let Some(e) = r.error {
        return Err(FixedPdfError::RenderPage { page: page + 1, detail: e });
    }
    if r.warnings.contains(&RenderWarning::ContentTruncated) {
        return Err(FixedPdfError::ContentTruncated { page: page + 1 });
    }
    let image = encode_page_image(r.width, r.height, r.rgba, opts.jpeg_quality, used_dpi, &cancelled)?;
    let (box_w, box_h, user_unit) = page_geometry(page, size, r.width, r.height, used_dpi)?;
    Ok(EncodedPage { width_px: r.width, height_px: r.height, box_w, box_h, user_unit, image, warnings: r.warnings })
}

fn choose_workers(src: &ExportSource, dpi: f64) -> usize {
    // Honour the engine's global render-thread limit (e.g. reduced-effects RDS cap) as well as
    // `MAX_WORKERS`, and include each worker's 64 MiB `PageRenderer` decoded-image cache in the
    // memory budget so multi-user RDS hosts stay bounded.
    let cores = crate::render_thread_count().clamp(1, MAX_WORKERS);
    choose_workers_with_cores(src.pages, &src.sizes, dpi, cores)
}

fn choose_workers_with_cores(pages: usize, sizes: &[(f32, f32)], dpi: f64, cores: usize) -> usize {
    if pages <= 1 {
        return 1;
    }
    let cores = cores.clamp(1, MAX_WORKERS);
    let largest_scratch = sizes
        .iter()
        .map(|&(w, h)| {
            let s = f64::from(pdfcraft_render::effective_scale(w, h, (dpi / 72.0) as f32));
            (f64::from(w) * s).ceil() * (f64::from(h) * s).ceil() * WORKER_BYTES_PER_PIXEL
        })
        .fold(0.0, f64::max);
    let per_worker = largest_scratch + WORKER_RENDERER_CACHE_BYTES;
    let by_memory = if per_worker.is_finite() && per_worker > 0.0 { (WORKER_MEMORY_BUDGET / per_worker) as usize } else { cores };
    cores.min(by_memory).min(pages).max(1)
}

fn png_up_decode_parms(colors: i64, width_px: u32) -> Object {
    let mut parms = Dict::new();
    parms.set(b"Predictor".to_vec(), Object::Int(12));
    parms.set(b"Colors".to_vec(), Object::Int(colors));
    parms.set(b"BitsPerComponent".to_vec(), Object::Int(8));
    parms.set(b"Columns".to_vec(), Object::Int(i64::from(width_px)));
    Object::Dict(parms)
}

fn append_page(doc: &mut Document, tree: pdfcraft_cos::ObjRef, kids: &mut Vec<Object>, p: EncodedPage) {
    let mut img_dict = Dict::new();
    img_dict.set(b"Type".to_vec(), Object::name("XObject"));
    img_dict.set(b"Subtype".to_vec(), Object::name("Image"));
    img_dict.set(b"Width".to_vec(), Object::Int(i64::from(p.width_px)));
    img_dict.set(b"Height".to_vec(), Object::Int(i64::from(p.height_px)));
    let raw_stream = match p.image {
        PageImage::BilevelFlate(data) => {
            img_dict.set(b"ColorSpace".to_vec(), Object::name("DeviceGray"));
            img_dict.set(b"BitsPerComponent".to_vec(), Object::Int(1));
            img_dict.set(b"Filter".to_vec(), Object::name("FlateDecode"));
            data
        }
        PageImage::GrayFlateUp(data) => {
            img_dict.set(b"ColorSpace".to_vec(), Object::name("DeviceGray"));
            img_dict.set(b"BitsPerComponent".to_vec(), Object::Int(8));
            img_dict.set(b"Filter".to_vec(), Object::name("FlateDecode"));
            img_dict.set(b"DecodeParms".to_vec(), png_up_decode_parms(1, p.width_px));
            data
        }
        PageImage::GrayJpeg(data) => {
            img_dict.set(b"ColorSpace".to_vec(), Object::name("DeviceGray"));
            img_dict.set(b"BitsPerComponent".to_vec(), Object::Int(8));
            img_dict.set(b"Filter".to_vec(), Object::name("DCTDecode"));
            data
        }
        PageImage::RgbFlateUp(data) => {
            img_dict.set(b"ColorSpace".to_vec(), Object::name("DeviceRGB"));
            img_dict.set(b"BitsPerComponent".to_vec(), Object::Int(8));
            img_dict.set(b"Filter".to_vec(), Object::name("FlateDecode"));
            img_dict.set(b"DecodeParms".to_vec(), png_up_decode_parms(3, p.width_px));
            data
        }
        PageImage::RgbJpeg(data) => {
            img_dict.set(b"ColorSpace".to_vec(), Object::name("DeviceRGB"));
            img_dict.set(b"BitsPerComponent".to_vec(), Object::Int(8));
            img_dict.set(b"Filter".to_vec(), Object::name("DCTDecode"));
            data
        }
    };
    let img_ref = doc.add(Object::Stream(Stream::from_raw(img_dict, raw_stream)));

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
/// cleanly and returns `Err(FixedPdfError::Cancelled)`.
pub fn build_fixed_pdf(
    src: ExportSource,
    opts: &FixedPdfOptions,
    cancel: Option<&Arc<AtomicBool>>,
    on_page: impl FnMut(usize, usize),
) -> Result<FixedPdfResult, FixedPdfError> {
    build_fixed_pdf_with_limit(src, opts, cancel, MAX_FIXED_PDF_BYTES, on_page)
}

/// Optional content group `(num, gen, name)` entries in `/Root /OCProperties /OCGs` order.
fn ocg_entries(cos: &Document) -> Vec<(i32, i32, Option<String>)> {
    let props =
        cos.trailer().get(b"Root").map(|r| cos.resolve(r)).and_then(|r| r.as_dict().and_then(|r| r.get(b"OCProperties").map(|p| cos.resolve(p))));
    let groups = props.as_deref().and_then(|p| p.as_dict()).and_then(|p| p.get(b"OCGs").map(|g| cos.resolve(g)));
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for group in groups.as_deref().and_then(|g| g.as_array()).into_iter().flatten() {
        let Some(r) = group.as_ref() else { continue };
        let Some(d) = cos.resolve(group).as_dict().cloned() else { continue };
        let id = (r.num as i32, i32::from(r.generation));
        if !seen.insert(id) {
            continue;
        }
        let name = d.get(b"Name").map(|n| cos.resolve(n)).and_then(|n| n.as_string().map(|s| s.to_text()));
        out.push((id.0, id.1, name));
    }
    out
}

type LayerOverrides = Arc<Vec<(i32, i32, bool)>>;

/// Remap `layers` overrides after a rewrite that may have renumbered OCG objects (for instance
/// when `write_incremental` falls back to a full rewrite on a repaired xref table).
fn remap_layer_overrides(
    layers: &[(i32, i32, bool)],
    old_ocgs: &[(i32, i32, Option<String>)],
    new_ocgs: &[(i32, i32, Option<String>)],
) -> LayerOverrides {
    if layers.is_empty() || old_ocgs.iter().map(|(n, g, _)| (*n, *g)).eq(new_ocgs.iter().map(|(n, g, _)| (*n, *g))) {
        return Arc::new(layers.to_vec());
    }
    let mut remapped = Vec::with_capacity(layers.len());
    if old_ocgs.len() == new_ocgs.len() {
        let old_index: std::collections::HashMap<(i32, i32), usize> = old_ocgs.iter().enumerate().map(|(i, &(n, g, _))| ((n, g), i)).collect();
        for &(old_num, old_gen, vis) in layers {
            if let Some(&idx) = old_index.get(&(old_num, old_gen))
                && let Some(&(new_num, new_gen, _)) = new_ocgs.get(idx)
            {
                remapped.push((new_num, new_gen, vis));
            }
        }
    } else {
        let vis_by_id: std::collections::HashMap<(i32, i32), bool> = layers.iter().map(|&(n, g, vis)| ((n, g), vis)).collect();
        let mut old_by_name: std::collections::HashMap<Option<&str>, Vec<bool>> = std::collections::HashMap::new();
        for (old_num, old_gen, old_name) in old_ocgs {
            if let Some(&vis) = vis_by_id.get(&(*old_num, *old_gen)) {
                old_by_name.entry(old_name.as_deref()).or_default().push(vis);
            }
        }
        let mut seen: std::collections::HashMap<Option<&str>, usize> = std::collections::HashMap::new();
        for (new_num, new_gen, new_name) in new_ocgs {
            let nth = seen.entry(new_name.as_deref()).or_insert(0);
            if let Some(vis) = old_by_name.get(&new_name.as_deref()).and_then(|v| v.get(*nth)) {
                remapped.push((*new_num, *new_gen, *vis));
            }
            *nth += 1;
        }
    }
    Arc::new(remapped)
}

struct FilteredFixedSource {
    bytes: Arc<Vec<u8>>,
    layers: LayerOverrides,
}

/// Maximum source PDF size (512 MiB) allowed for creating an in-memory filtered copy when hiding
/// ordinary comments while keeping Fill & Sign entries, bounding peak RAM on shared RDS hosts.
const MAX_FILTER_COPY_BYTES: usize = 512 << 20;

struct PageAnnotsEntry {
    page_ref: Option<pdfcraft_cos::ObjRef>,
    annots: Option<Object>,
}

/// Walk `/Root /Pages`, visiting both indirect page references and direct page dictionaries in
/// `/Kids` (matching `hayro`), without copying inherited `/Resources`. Returns each page's
/// optional indirect reference and `/Annots` value.
fn collect_page_annots(cos: &Document, max_pages: usize, is_cancelled: &(dyn Fn() -> bool + Sync)) -> Result<Vec<PageAnnotsEntry>, FixedPdfError> {
    const MAX_TREE_NODES: usize = 1_000_000;
    let Some(root) = cos.root() else {
        return Err(FixedPdfError::HiddenCommentsFilterFailed);
    };
    let Some(pages_obj) = cos.get(root).as_dict().and_then(|d| d.get(b"Pages").cloned()) else {
        return Err(FixedPdfError::HiddenCommentsFilterFailed);
    };
    let mut visited = std::collections::HashSet::new();
    let mut out = Vec::new();
    let mut queued: usize = 1;
    let mut stack: Vec<(Option<pdfcraft_cos::ObjRef>, Object, bool)> = vec![(pages_obj.as_ref(), pages_obj, true)];
    while let Some((obj_ref, obj, is_root)) = stack.pop() {
        if is_cancelled() {
            return Err(FixedPdfError::Cancelled);
        }
        if let Some(r) = obj_ref
            && !visited.insert(r)
        {
            continue;
        }
        let resolved = cos.resolve(&obj);
        let Some(dict) = resolved.as_dict() else {
            continue;
        };
        let node_type = dict.get(b"Type").map(|t| cos.resolve(t));
        // Match `hayro-syntax`'s page-tree walk: the catalog `/Pages` root and any `/Type /Pages`
        // node descend into `/Kids`; any other dictionary node is treated as a leaf page.
        if is_root || node_type.as_deref().and_then(Object::as_name) == Some(b"Pages") {
            if let Some(kids_obj) = dict.get(b"Kids") {
                let kids_resolved = cos.resolve(kids_obj);
                if let Some(kids) = kids_resolved.as_array() {
                    queued = queued.saturating_add(kids.len());
                    if queued > MAX_TREE_NODES {
                        return Err(FixedPdfError::OutOfMemory);
                    }
                    for kid in kids.iter().rev() {
                        stack.push((kid.as_ref(), kid.clone(), false));
                    }
                }
            }
        } else {
            if out.len() >= max_pages {
                return Err(FixedPdfError::HiddenCommentsFilterFailed);
            }
            out.push(PageAnnotsEntry { page_ref: obj_ref, annots: dict.get(b"Annots").cloned() });
        }
    }
    Ok(out)
}

/// When `hide_comments` is active in the view, keep only mPDF's explicitly marked Fill & Sign
/// items (`/PCFillSign true` and mPDF's `PC*` stamps) in the fixed PDF while omitting every other
/// annotation that the renderer itself hides under `hide_comments: true` (matching `hayro-interpret`:
/// only `/Widget` and `/Link` stay visible, plus our marked Fill & Sign exception — never foreign
/// `/IT /FreeTextTypeWriter` notes or foreign `Ink` comments). Also remaps `layers` overrides if
/// rewriting a repaired PDF renumbers OCG objects.
///
/// Returns `Ok(None)` when the document has no visible Fill & Sign marks (so the caller can render
/// with `hide_comments: true` untouched). Returns `Err` if Fill & Sign marks are present but not
/// every rendered page can be filtered or rewritten cleanly — never silently dropping Fill & Sign
/// marks or leaking hidden comments from unvisited pages.
fn keep_fill_sign_when_hiding_comments(
    bytes: &Arc<Vec<u8>>,
    password: Option<&str>,
    layers: &[(i32, i32, bool)],
    expected_pages: usize,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Option<FilteredFixedSource>, FixedPdfError> {
    if is_cancelled() {
        return Err(FixedPdfError::Cancelled);
    }
    crate::guard(|| -> Result<Option<FilteredFixedSource>, FixedPdfError> {
        let Ok(mut cos) = Document::open_with_password(bytes.clone(), password) else {
            return Ok(None);
        };
        if is_cancelled() {
            return Err(FixedPdfError::Cancelled);
        }
        // Walk all pages (including direct `/Kids` page dicts) in one bounded pass before
        // deciding whether Fill & Sign marks exist.
        let pages = collect_page_annots(&cos, expected_pages, is_cancelled)?;
        if pages.len() != expected_pages {
            return Err(FixedPdfError::HiddenCommentsFilterFailed);
        }
        const FLAG_HIDDEN: u32 = 1 << 1;
        const FLAG_NO_VIEW: u32 = 1 << 5;
        const MAX_SCANNED_ANNOT_ENTRIES: usize = 1_000_000;
        let mut seen_annots_refs = std::collections::HashSet::new();
        let mut scanned_entries: usize = 0;
        let mut has_visible_fill_sign = false;
        let mut updates: Vec<(Option<pdfcraft_cos::ObjRef>, Option<pdfcraft_cos::ObjRef>, Vec<Object>)> = Vec::new();
        for PageAnnotsEntry { page_ref, annots: annots_opt } in pages {
            if is_cancelled() {
                return Err(FixedPdfError::Cancelled);
            }
            let Some(annots_entry) = annots_opt else {
                continue;
            };
            let indirect_ref = annots_entry.as_ref();
            if let Some(r) = indirect_ref
                && !seen_annots_refs.insert(r)
            {
                continue;
            }
            let resolved_annots = cos.resolve(&annots_entry);
            let Some(annots) = resolved_annots.as_array() else {
                continue;
            };
            scanned_entries = scanned_entries.saturating_add(annots.len());
            if scanned_entries > MAX_SCANNED_ANNOT_ENTRIES {
                return Err(FixedPdfError::OutOfMemory);
            }
            let before = annots.len();
            let mut kept = Vec::new();
            let mut removed_any = false;
            for entry in annots {
                if is_cancelled() {
                    return Err(FixedPdfError::Cancelled);
                }
                let resolved = cos.resolve(entry);
                let Some(d) = resolved.as_dict() else {
                    removed_any = true;
                    continue;
                };
                if pdfcraft_annot::is_marked_fill_sign(&cos, d) {
                    // Match `hayro-syntax`'s `/F` parsing: real truncated to i64, out-of-range
                    // (including negative) values treated as 0 flags.
                    let raw_flags = match d.get(b"F").map(|f| cos.resolve(f)).as_deref() {
                        Some(Object::Int(i)) => *i,
                        Some(Object::Real(r)) => *r as i64,
                        _ => 0,
                    };
                    let flags = u32::try_from(raw_flags).unwrap_or(0);
                    if flags & (FLAG_HIDDEN | FLAG_NO_VIEW) == 0 {
                        has_visible_fill_sign = true;
                    }
                    kept.push(entry.clone());
                    continue;
                }
                // Match `hayro-interpret`'s `hide_comments` rule: only Widget and Link
                // annotations remain drawn when comments are hidden.
                let subtype = d.get(b"Subtype").map(|s| cos.resolve(s));
                if matches!(subtype.as_deref().and_then(Object::as_name), Some(b"Widget" | b"Link")) {
                    kept.push(entry.clone());
                } else {
                    removed_any = true;
                }
            }
            if removed_any && kept.len() != before {
                updates.push((page_ref, indirect_ref, kept));
            }
        }
        if !has_visible_fill_sign {
            return Ok(None);
        }
        if updates.is_empty() {
            return Ok(Some(FilteredFixedSource { bytes: bytes.clone(), layers: Arc::new(layers.to_vec()) }));
        }
        if is_cancelled() {
            return Err(FixedPdfError::Cancelled);
        }
        if bytes.len() > MAX_FILTER_COPY_BYTES {
            return Err(FixedPdfError::OutOfMemory);
        }
        for (page_ref, indirect_ref, kept) in updates {
            if let Some(r) = indirect_ref {
                cos.set(r, Object::Array(kept));
            } else if let Some(pr) = page_ref {
                cos.update_dict(pr, |d| {
                    d.set(b"Annots".to_vec(), Object::Array(kept));
                })
                .map_err(|_| FixedPdfError::HiddenCommentsFilterFailed)?;
            } else {
                // Direct page dict in `/Kids` with a direct `/Annots` array that holds removable comments.
                return Err(FixedPdfError::HiddenCommentsFilterFailed);
            }
        }
        let old_ocgs = if layers.is_empty() { Vec::new() } else { ocg_entries(&cos) };
        let filtered = Arc::new(write_incremental(&cos, &SaveOptions::default()).map_err(|_| FixedPdfError::HiddenCommentsFilterFailed)?);
        if is_cancelled() {
            return Err(FixedPdfError::Cancelled);
        }
        let mapped_layers = if layers.is_empty() {
            Arc::new(Vec::new())
        } else {
            let reopened = Document::open_with_password(filtered.clone(), password).map_err(|_| FixedPdfError::HiddenCommentsFilterFailed)?;
            let new_ocgs = ocg_entries(&reopened);
            remap_layer_overrides(layers, &old_ocgs, &new_ocgs)
        };
        Ok(Some(FilteredFixedSource { bytes: filtered, layers: mapped_layers }))
    })
    .map_err(|_| FixedPdfError::HiddenCommentsFilterFailed)?
}

fn build_fixed_pdf_with_limit(
    src: ExportSource,
    opts: &FixedPdfOptions,
    cancel: Option<&Arc<AtomicBool>>,
    max_output_bytes: usize,
    mut on_page: impl FnMut(usize, usize),
) -> Result<FixedPdfResult, FixedPdfError> {
    validate_options(opts)?;
    if src.pages == 0 {
        return Err(FixedPdfError::NoPages);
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
        .ok_or_else(|| FixedPdfError::Pdf("the new document has no page tree".into()))?;
    let mut kids = Vec::new();
    kids.try_reserve_exact(total).map_err(|_| FixedPdfError::OutOfMemory)?;
    let mut warnings = Vec::new();
    let mut accumulated_bytes = 0usize;
    let limit_mib = (max_output_bytes >> 20).max(1);
    let check_budget = |accumulated: &mut usize, added: usize, page: usize| -> Result<(), FixedPdfError> {
        let next = accumulated.checked_add(added);
        if next.is_none_or(|n| n > max_output_bytes) {
            return Err(FixedPdfError::SizeLimitExceeded { limit_mib, page: page + 1 });
        }
        if let Some(n) = next {
            *accumulated = n;
        }
        Ok(())
    };

    let workers = choose_workers(&src, opts.dpi);
    let is_cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed));

    // Destructure `src` so replacing `render_bytes` with a filtered copy releases the original
    // handle immediately rather than retaining two source buffers across the whole render loop.
    let ExportSource { bytes: mut render_bytes, sizes, config: mut render_config, .. } = src;
    // Display-only view settings (accessibility reading colours, transparent overlay mode) must
    // not alter the exported page. Ordinary comments hidden in the view stay omitted, while Fill
    // & Sign marks (typed/boxed text, checkmarks, signatures) are treated as document content so
    // filled forms are never exported blank when comments are hidden.
    render_config.reading_colors = pdfcraft_render::ReadingColors::default();
    render_config.transparent = false;
    if render_config.hide_comments
        && let Some(filtered) =
            keep_fill_sign_when_hiding_comments(&render_bytes, render_config.password.as_deref(), &render_config.layers, total, &is_cancelled)?
    {
        render_bytes = filtered.bytes;
        render_config.layers = filtered.layers;
        render_config.hide_comments = false;
    }

    let mut ran_parallel = false;
    if workers > 1 {
        let next = AtomicUsize::new(0);
        let stop = AtomicBool::new(false);
        let handed_over = (Mutex::new(0usize), Condvar::new());
        let (tx, rx) = mpsc::channel::<(usize, Result<EncodedPage, FixedPdfError>)>();
        let parallel_result: Option<Result<(), FixedPdfError>> = std::thread::scope(|s| {
            let mut handles = Vec::with_capacity(workers);
            for idx in 0..workers {
                let tx = tx.clone();
                let (bytes, config, sizes, used_dpis) = (&render_bytes, &render_config, &sizes, &used_dpis);
                let (next, stop, handed_over) = (&next, &stop, &handed_over);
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
                        let encoded = catch_unwind(AssertUnwindSafe(|| {
                            render_and_encode(&mut renderer, page, sizes.get(page), used_dpi, opts, cancel, Some(stop))
                        }))
                        .unwrap_or_else(|_| Err(FixedPdfError::RenderPage { page: page + 1, detail: "rendering failed unexpectedly".into() }));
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
                    outcome = Err(FixedPdfError::Cancelled);
                    break;
                }
                let Some(item) = ready.remove(&taken) else {
                    match rx.recv_timeout(Duration::from_millis(50)) {
                        Ok((idx, item)) => {
                            ready.insert(idx, item);
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            outcome = Err(FixedPdfError::RenderPage { page: taken + 1, detail: "rendering stopped unexpectedly".into() });
                            break;
                        }
                    }
                    continue;
                };
                match item {
                    Ok(mut encoded) => {
                        if let Err(e) = check_budget(&mut accumulated_bytes, encoded.image.encoded_len(), taken) {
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
        let mut renderer = PageRenderer::new(render_bytes.clone(), render_config);
        for (page, &used_dpi) in used_dpis.iter().enumerate() {
            if is_cancelled() {
                return Err(FixedPdfError::Cancelled);
            }
            let mut encoded =
                catch_unwind(AssertUnwindSafe(|| render_and_encode(&mut renderer, page, sizes.get(page), used_dpi, opts, cancel, None)))
                    .unwrap_or_else(|_| Err(FixedPdfError::RenderPage { page: page + 1, detail: "rendering failed unexpectedly".into() }))?;
            check_budget(&mut accumulated_bytes, encoded.image.encoded_len(), page)?;
            for w in encoded.warnings.drain(..) {
                warnings.push((page, w));
            }
            append_page(&mut doc, tree, &mut kids, encoded);
            on_page(page + 1, total);
        }
    }

    // Release source PDF bytes and page list before encryption and full serialization so peak RAM
    // does not hold both the input PDF and the serialized output concurrently.
    drop(render_bytes);
    drop(sizes);
    drop(used_dpis);

    let count = i64::try_from(kids.len()).map_err(|_| FixedPdfError::Pdf("too many pages".into()))?;
    doc.update_dict(tree, |d| {
        d.set(b"Count".to_vec(), Object::Int(count));
        d.set(b"Kids".to_vec(), Object::Array(kids));
    })
    .map_err(|e| FixedPdfError::Pdf(e.to_string()))?;

    if is_cancelled() {
        return Err(FixedPdfError::Cancelled);
    }

    if opts.lock_permissions {
        let owner_password = match opts.permissions_password.as_deref().filter(|s| !s.is_empty()) {
            Some(pw) => pw.to_string(),
            None => random_entropy()?.iter().map(|b| format!("{b:02x}")).collect(),
        };
        let prot = permissions_protection(owner_password.clone());
        prot.validate().map_err(|e| FixedPdfError::InvalidPassword(e.to_string()))?;
        let seed = random_entropy()?;
        let params = NewEncryption {
            algorithm: prot.algorithm,
            user_password: "",
            owner_password: &owner_password,
            permissions: prot.permission_bits(),
            encrypt_metadata: prot.encrypt_metadata,
            seed,
        };
        doc.set_encryption(&params).map_err(|e| FixedPdfError::Pdf(e.to_string()))?;
    }

    let bytes = write_full(&doc, &SaveOptions::default()).map_err(|e| FixedPdfError::Pdf(e.to_string()))?;
    // Release the COS object graph immediately before returning so callers never hold both copies.
    drop(doc);
    if is_cancelled() {
        return Err(FixedPdfError::Cancelled);
    }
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
        build_raw_pdf(&objects, "1.4")
    }

    fn build_raw_pdf(objects: &[Vec<u8>], version: &str) -> Vec<u8> {
        let mut out = format!("%PDF-{version}\n").into_bytes();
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

    fn image_stream_meta(bytes: Vec<u8>, page_idx: usize) -> (Vec<u8>, Vec<u8>, i64, Vec<u8>) {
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
            Object::Stream(s) => (
                s.dict.name(b"ColorSpace").unwrap().to_vec(),
                s.dict.name(b"Filter").unwrap().to_vec(),
                s.dict.int(b"BitsPerComponent").unwrap(),
                s.raw.to_vec(),
            ),
            other => panic!("expected image stream, got {other:?}"),
        }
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

        // Verify page 2 uses DeviceRGB while pure grayscale text page uses DeviceGray + compact lossless FlateDecode.
        let (cs2, _, _, _) = image_stream_meta(res.bytes, 1);
        assert_eq!(cs2, b"DeviceRGB");

        let mut s_gray = Session::new();
        let g_id = s_gray.open("gray.pdf", None, Arc::new(multi_page_mixed_pdf()), None).unwrap();
        let gray_res =
            build_fixed_pdf(s_gray.get(g_id).unwrap().export_source(), &FixedPdfOptions { dpi: 300.0, ..Default::default() }, None, |_, _| {})
                .unwrap();
        let (cs1, filter1, bpc1, data1) = image_stream_meta(gray_res.bytes, 0);
        assert_eq!(cs1, b"DeviceGray");
        assert_eq!(filter1, b"FlateDecode", "clean text/table grayscale page must pick smaller lossless FlateDecode");
        assert_eq!(bpc1, 8);
        assert!(data1.len() < 120_000, "300 DPI text page should compress compactly, got {} bytes", data1.len());
    }

    #[test]
    fn encode_page_image_uses_1bit_flate_for_bilevel_and_444_jpeg_for_noisy_colour() {
        // Pure 1-bit checkerboard/text raster (0 and 255 only) must encode as 1-bit FlateDecode.
        let (w, h) = (128u32, 128u32);
        let mut bi = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let v = if (x % 16) < 2 || (y % 16) < 2 { 0u8 } else { 255u8 };
                bi.extend_from_slice(&[v, v, v, 255]);
            }
        }
        let img = encode_page_image(w, h, bi, 88, 300.0, &|| false).unwrap();
        assert!(matches!(img, PageImage::BilevelFlate(_)), "pure binary raster must use 1-bit FlateDecode");

        // Noisy photographic RGB raster skips the expensive Flate trial and chooses 4:4:4 JPEG
        // (SOF0 sampling factors 0x11 for all 3 components).
        let mut state: u32 = 0x1234_5678;
        let mut noisy = Vec::with_capacity((w * h * 4) as usize);
        let mut noisy_rgb = Vec::with_capacity((w * h * 3) as usize);
        for _ in 0..(w * h) {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let r = (state >> 24) as u8;
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let g = (state >> 24) as u8;
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let b = (state >> 24) as u8;
            noisy.extend_from_slice(&[r, g, b, 255]);
            noisy_rgb.extend_from_slice(&[r, g, b]);
        }
        let PageImage::RgbJpeg(jpeg) = encode_page_image(w, h, noisy, 88, 300.0, &|| false).unwrap() else {
            panic!("noisy colour photo must pick RgbJpeg");
        };
        assert!(
            !flate_may_beat_jpeg(estimate_flate_bytes(&noisy_rgb, (w * 3) as usize, h as usize), jpeg.len()),
            "noisy scan must skip expensive Flate trial"
        );
        let flat_rgb = vec![255u8; (w * h * 3) as usize];
        assert!(
            flate_may_beat_jpeg(estimate_flate_bytes(&flat_rgb, (w * 3) as usize, h as usize), jpeg.len()),
            "flat digital page must try lossless Flate"
        );
        // Smooth vertical grayscale gradient: every row differs from the previous row by +1,
        // so PNG-Up produces a constant 1-delta stream that Flate compresses to a tiny fraction.
        let mut grad = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            let v = (y * 2).min(255) as u8;
            for _ in 0..w {
                grad.extend_from_slice(&[v, v, v, 255]);
            }
        }
        let grad_img = encode_page_image(w, h, grad, 88, 300.0, &|| false).unwrap();
        assert!(matches!(grad_img, PageImage::GrayFlateUp(_)), "vertical gradient must pick lossless PNG-Up Flate");
        // Find SOF0 marker (0xFF 0xC0) and confirm Y/Cb/Cr sampling factors are all 0x11 (4:4:4).
        let sof = jpeg.windows(2).position(|w| w == [0xFF, 0xC0]).expect("JPEG SOF0 marker");
        assert_eq!(jpeg[sof + 9], 3, "3 colour components");
        for comp in 0..3 {
            let sampling = jpeg[sof + 10 + comp * 3 + 1];
            assert_eq!(sampling, 0x11, "component {comp} must be 4:4:4 (0x11), got 0x{sampling:02x}");
        }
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
        let cancel = Arc::new(AtomicBool::new(true));
        let err = build_fixed_pdf(src, &FixedPdfOptions { dpi: 100.0, ..Default::default() }, Some(&cancel), |_, _| {}).unwrap_err();
        assert_eq!(err, FixedPdfError::Cancelled);

        // Mid-render cancellation across parallel workers (> MAX_WORKERS pages) must wake waiting
        // workers and return cleanly without deadlocking.
        let mut objs: Vec<Vec<u8>> = vec![b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()];
        let page_count = 10usize;
        let kids: Vec<String> = (0..page_count).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
        objs.push(format!("<< /Type /Pages /Kids [{}] /Count {page_count} /MediaBox [0 0 200 300] >>", kids.join(" ")).into_bytes());
        objs.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec());
        for i in 0..page_count {
            objs.push(format!("<< /Type /Page /Parent 2 0 R /Contents {} 0 R /Resources << /Font << /F1 3 0 R >> >> >>", 5 + 2 * i).into_bytes());
            let body = format!("BT /F1 18 Tf 20 150 Td (Page {}) Tj ET", i + 1);
            objs.push(format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len()).into_bytes());
        }
        let pdf = build_raw_pdf(&objs, "1.4");

        let mut s2 = Session::new();
        let id2 = s2.open("many.pdf", None, Arc::new(pdf), None).unwrap();
        let cancel2 = Arc::new(AtomicBool::new(false));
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
        assert_eq!(err, FixedPdfError::Cancelled);
    }

    #[test]
    fn build_fixed_pdf_preserves_large_user_unit_page_dimensions() {
        // Large-format page: 10,000 × 5,000 user units with /UserUnit 2 => 20,000 × 10,000 pt.
        let objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 10000 5000] /UserUnit 2 >>".to_vec(),
        ];
        let pdf = build_raw_pdf(&objects, "1.6");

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

    #[test]
    fn build_fixed_pdf_respects_hide_comments() {
        let ap = b"1 0 0 rg 0 0 100 100 re f";
        let objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Annots [4 0 R] >>".to_vec(),
            b"<< /Type /Annot /Subtype /Square /Rect [40 40 160 160] /F 4 /AP << /N 5 0 R >> >>".to_vec(),
            [
                format!("<< /Type /XObject /Subtype /Form /BBox [0 0 100 100] /Length {} >>\nstream\n", ap.len()).as_bytes(),
                ap.as_slice(),
                b"\nendstream",
            ]
            .concat(),
        ];
        let pdf = build_raw_pdf(&objects, "1.4");
        let mut s = Session::new();
        let id = s.open("commented.pdf", None, Arc::new(pdf), None).unwrap();

        let center_is_red = |bytes: Vec<u8>| {
            let mut r = PageRenderer::new(Arc::new(bytes), Default::default());
            let img = r.render(RenderRequest { page: 0, scale: 1.0, ..Default::default() });
            let idx = ((img.height / 2) * img.width + (img.width / 2)) as usize * 4;
            img.rgba[idx] > 200 && img.rgba[idx + 1] < 60 && img.rgba[idx + 2] < 60
        };

        let mut visible_src = s.get(id).unwrap().export_source();
        visible_src.config.hide_comments = false;
        let visible_res = build_fixed_pdf(visible_src, &FixedPdfOptions { dpi: 100.0, ..Default::default() }, None, |_, _| {}).unwrap();
        assert!(center_is_red(visible_res.bytes), "visible comment annotation must appear in fixed PDF");

        let mut hidden_src = s.get(id).unwrap().export_source();
        hidden_src.config.hide_comments = true;
        let hidden_res = build_fixed_pdf(hidden_src, &FixedPdfOptions { dpi: 100.0, ..Default::default() }, None, |_, _| {}).unwrap();
        assert!(!center_is_red(hidden_res.bytes), "hidden comment annotation must not leak into fixed PDF");
    }

    #[test]
    fn build_fixed_pdf_keeps_fill_sign_marks_when_comments_are_hidden() {
        let red_ap = b"1 0 0 rg 0 0 60 60 re f";
        let blue_ap = b"0 0 1 rg 0 0 60 60 re f";
        let objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Annots [4 0 R 6 0 R] >>".to_vec(),
            // Regular Square comment on the left half (red).
            b"<< /Type /Annot /Subtype /Square /Rect [20 70 80 130] /F 4 /AP << /N 5 0 R >> >>".to_vec(),
            [
                format!("<< /Type /XObject /Subtype /Form /BBox [0 0 60 60] /Length {} >>\nstream\n", red_ap.len()).as_bytes(),
                red_ap.as_slice(),
                b"\nendstream",
            ]
            .concat(),
            // Fill & Sign typewriter annotation on the right half (blue).
            b"<< /Type /Annot /Subtype /FreeText /IT /FreeTextTypeWriter /PCFillSign true /Rect [120 70 180 130] /F 4 /AP << /N 7 0 R >> >>".to_vec(),
            [
                format!("<< /Type /XObject /Subtype /Form /BBox [0 0 60 60] /Length {} >>\nstream\n", blue_ap.len()).as_bytes(),
                blue_ap.as_slice(),
                b"\nendstream",
            ]
            .concat(),
        ];
        let pdf = build_raw_pdf(&objects, "1.4");
        let mut s = Session::new();
        let id = s.open("filled.pdf", None, Arc::new(pdf), None).unwrap();

        let mut hidden_src = s.get(id).unwrap().export_source();
        hidden_src.config.hide_comments = true;
        let res = build_fixed_pdf(hidden_src, &FixedPdfOptions { dpi: 100.0, ..Default::default() }, None, |_, _| {}).unwrap();

        let mut r = PageRenderer::new(Arc::new(res.bytes), Default::default());
        let img = r.render(RenderRequest { page: 0, scale: 1.0, ..Default::default() });
        let px = |x: u32, y: u32| -> [u8; 4] {
            let idx = (y * img.width + x) as usize * 4;
            [img.rgba[idx], img.rgba[idx + 1], img.rgba[idx + 2], img.rgba[idx + 3]]
        };
        let left = px(img.width / 4, img.height / 2);
        let right = px((img.width * 3) / 4, img.height / 2);
        assert!(left[0] > 230 && left[1] > 230 && left[2] > 230, "hidden regular comment must stay omitted, got {left:?}");
        assert!(right[2] > 200 && right[0] < 60 && right[1] < 60, "Fill & Sign mark must remain visible in fixed PDF, got {right:?}");
    }

    #[test]
    fn build_fixed_pdf_hides_foreign_typewriter_and_ink_signature_when_comments_hidden() {
        let red_ap = b"1 0 0 rg 0 0 50 50 re f";
        let green_ap = b"0 1 0 rg 0 0 50 50 re f";
        let blue_ap = b"0 0 1 rg 0 0 50 50 re f";
        let ap_stream = |body: &[u8]| {
            [format!("<< /Type /XObject /Subtype /Form /BBox [0 0 50 50] /Length {} >>\nstream\n", body.len()).as_bytes(), body, b"\nendstream"]
                .concat()
        };
        let objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 240 200] /Annots [4 0 R 6 0 R 8 0 R] >>".to_vec(),
            // Foreign typewriter comment (no `/PCFillSign true`) on left (red) — must be hidden.
            b"<< /Type /Annot /Subtype /FreeText /IT /FreeTextTypeWriter /Rect [10 75 60 125] /F 4 /AP << /N 5 0 R >> >>".to_vec(),
            ap_stream(red_ap),
            // Foreign Ink with `/Subj (Signature)` (no `/PCFillSign true`) in middle (green) — must be hidden.
            b"<< /Type /Annot /Subtype /Ink /Subj (Signature) /Rect [95 75 145 125] /F 4 /AP << /N 7 0 R >> >>".to_vec(),
            ap_stream(green_ap),
            // mPDF Fill & Sign mark (`/PCFillSign true`) on right (blue) — must stay visible.
            b"<< /Type /Annot /Subtype /FreeText /IT /FreeTextTypeWriter /PCFillSign true /Rect [180 75 230 125] /F 4 /AP << /N 9 0 R >> >>".to_vec(),
            ap_stream(blue_ap),
        ];
        let pdf = build_raw_pdf(&objects, "1.4");
        let mut s = Session::new();
        let id = s.open("privacy.pdf", None, Arc::new(pdf), None).unwrap();

        let mut hidden_src = s.get(id).unwrap().export_source();
        hidden_src.config.hide_comments = true;
        let res = build_fixed_pdf(hidden_src, &FixedPdfOptions { dpi: 100.0, ..Default::default() }, None, |_, _| {}).unwrap();

        let mut r = PageRenderer::new(Arc::new(res.bytes), Default::default());
        let img = r.render(RenderRequest { page: 0, scale: 1.0, ..Default::default() });
        let px = |x: u32, y: u32| -> [u8; 4] {
            let idx = (y * img.width + x) as usize * 4;
            [img.rgba[idx], img.rgba[idx + 1], img.rgba[idx + 2], img.rgba[idx + 3]]
        };
        let left = px(35, img.height / 2);
        let mid = px(120, img.height / 2);
        let right = px(205, img.height / 2);
        assert!(left[0] > 230 && left[1] > 230 && left[2] > 230, "foreign typewriter note must stay hidden, got {left:?}");
        assert!(mid[0] > 230 && mid[1] > 230 && mid[2] > 230, "foreign ink signature comment must stay hidden, got {mid:?}");
        assert!(right[2] > 200 && right[0] < 60 && right[1] < 60, "mPDF Fill & Sign mark must remain visible, got {right:?}");
    }

    #[test]
    fn build_fixed_pdf_omits_watermark_annot_and_keeps_hidden_layer_on_repaired_xref() {
        let green_ap = b"0 1 0 rg 0 0 50 50 re f";
        let blue_ap = b"0 0 1 rg 0 0 50 50 re f";
        let content = b"/OC /L1 BDC 1 0 0 rg 20 120 60 60 re f EMC";
        // Build a repaired-xref PDF (corrupt startxref forces xref recovery, so `write_incremental`
        // falls back to a full rewrite that renumbers object 10 -> a lower number).
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut push_obj = |num: usize, body: &[u8]| {
            pdf.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
            pdf.extend_from_slice(body);
            pdf.extend_from_slice(b"\nendobj\n");
        };
        push_obj(1, b"<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [10 0 R] /D << /ON [10 0 R] >> >> >>");
        push_obj(2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
        push_obj(
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Properties << /L1 10 0 R >> >> /Contents 4 0 R /Annots [5 0 R 7 0 R] >>",
        );
        push_obj(4, &[format!("<< /Length {} >>\nstream\n", content.len()).as_bytes(), content, b"\nendstream"].concat());
        // Watermark annotation (hidden by renderer when `hide_comments = true`) on bottom-left (green).
        push_obj(5, b"<< /Type /Annot /Subtype /Watermark /Rect [20 20 70 70] /F 4 /AP << /N 6 0 R >> >>");
        push_obj(
            6,
            &[
                format!("<< /Type /XObject /Subtype /Form /BBox [0 0 50 50] /Length {} >>\nstream\n", green_ap.len()).as_bytes(),
                green_ap,
                b"\nendstream",
            ]
            .concat(),
        );
        // Fill & Sign annotation on right (blue).
        push_obj(7, b"<< /Type /Annot /Subtype /FreeText /IT /FreeTextTypeWriter /PCFillSign true /Rect [120 75 170 125] /F 4 /AP << /N 8 0 R >> >>");
        push_obj(
            8,
            &[
                format!("<< /Type /XObject /Subtype /Form /BBox [0 0 50 50] /Length {} >>\nstream\n", blue_ap.len()).as_bytes(),
                blue_ap,
                b"\nendstream",
            ]
            .concat(),
        );
        // OCG object deliberately at object number 10 (gap at 9) so full rewrite renumbers it.
        push_obj(10, b"<< /Type /OCG /Name (SecretLayer) >>");
        pdf.extend_from_slice(b"trailer\n<< /Size 11 /Root 1 0 R >>\nstartxref\n999999\n%%EOF\n");

        let mut s = Session::new();
        let id = s.open("repaired.pdf", None, Arc::new(pdf), None).unwrap();
        assert!(s.set_layer_visible(id, 0, false));
        assert!(s.set_hide_comments(id, true));

        let src = s.get(id).unwrap().export_source();
        let res = build_fixed_pdf(src, &FixedPdfOptions { dpi: 100.0, ..Default::default() }, None, |_, _| {}).unwrap();

        let mut r = PageRenderer::new(Arc::new(res.bytes), Default::default());
        let img = r.render(RenderRequest { page: 0, scale: 1.0, ..Default::default() });
        let px = |x_frac: f32, y_frac: f32| -> [u8; 4] {
            let x = ((img.width as f32 * x_frac) as u32).min(img.width - 1);
            let y = ((img.height as f32 * y_frac) as u32).min(img.height - 1);
            let idx = (y * img.width + x) as usize * 4;
            [img.rgba[idx], img.rgba[idx + 1], img.rgba[idx + 2], img.rgba[idx + 3]]
        };
        // Top-left (PDF y=150 -> image y=0.25): hidden red OCG layer must remain hidden!
        let layer_px = px(0.25, 0.25);
        assert!(layer_px[0] > 230 && layer_px[1] > 230 && layer_px[2] > 230, "hidden OCG layer leaked after rewrite: {layer_px:?}");
        // Bottom-left (PDF y=45 -> image y=0.775): hidden Watermark annot must remain omitted!
        let wm_px = px(0.225, 0.775);
        assert!(wm_px[0] > 230 && wm_px[1] > 230 && wm_px[2] > 230, "hidden Watermark annot leaked: {wm_px:?}");
        // Right (PDF y=100 -> image y=0.5): Fill & Sign mark must stay visible!
        let fs_px = px(0.725, 0.5);
        assert!(fs_px[2] > 200 && fs_px[0] < 60 && fs_px[1] < 60, "Fill & Sign mark missing: {fs_px:?}");
    }

    #[test]
    fn estimate_flate_bytes_skips_flate_for_noisy_scan_with_white_margins() {
        // Synthetic 400x400 scan: white margins around a noisy textured centre (mimics real
        // office scans where margins previously fooled the 50% sample ratio threshold).
        let (w, h) = (400usize, 400usize);
        let mut rgba = vec![255u8; w * h * 4];
        let mut state: u32 = 0x1234_5678;
        for y in 60..340 {
            for x in 60..340 {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let v = (state >> 24) as u8;
                let idx = (y * w + x) * 4;
                rgba[idx] = v;
                rgba[idx + 1] = v.wrapping_add(17);
                rgba[idx + 2] = v.wrapping_sub(23);
                rgba[idx + 3] = 255;
            }
        }
        let encoded = encode_page_image(w as u32, h as u32, rgba, 85, 300.0, &|| false).unwrap();
        assert!(matches!(encoded, PageImage::RgbJpeg(_)), "noisy scan with white margins must pick JPEG");

        // Sparse periodic 1-row stripes on white paper must NOT alias the strip sampler into
        // rejecting lossless Flate when Flate is much smaller than JPEG.
        let (sw, sh) = (600usize, 800usize);
        let mut striped = vec![255u8; sw * sh * 4];
        for y in (1..sh).step_by(50) {
            for x in 0..sw {
                let idx = (y * sw + x) * 4;
                striped[idx] = ((x * 37) & 0xff) as u8;
                striped[idx + 1] = ((x * 53) & 0xff) as u8;
                striped[idx + 2] = ((x * 71) & 0xff) as u8;
            }
        }
        let striped_encoded = encode_page_image(sw as u32, sh as u32, striped, 85, 300.0, &|| false).unwrap();
        assert!(matches!(striped_encoded, PageImage::RgbFlateUp(_)), "sparse striped digital page must still pick lossless Flate");

        // A single textured band landing on a sampled strip on a mostly white page must not skew
        // the trimmed-mean estimate into rejecting lossless Flate.
        let (bw, bh) = (800usize, 1000usize);
        let mut single_band = vec![255u8; bw * bh * 4];
        let mut rng: u32 = 0xDEAD_BEEF;
        for x in 0..bw {
            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let idx = (bw + x) * 4; // row y = 1 (always sampled in strip 0)
            single_band[idx] = (rng >> 24) as u8;
            single_band[idx + 1] = (rng >> 16) as u8;
            single_band[idx + 2] = (rng >> 8) as u8;
        }
        let band_encoded = encode_page_image(bw as u32, bh as u32, single_band, 85, 300.0, &|| false).unwrap();
        assert!(matches!(band_encoded, PageImage::RgbFlateUp(_)), "mostly white page with one textured row must pick lossless Flate");

        // Wide page (>7282 px RGB) with noisy top header rows and white body must still sample
        // rows across the full height rather than only rows 1..6.
        let (ww, wh) = (7500usize, 1500usize);
        let mut wide = vec![255u8; ww * wh * 4];
        let mut rng2: u32 = 0xCAFE_BABE;
        for y in 0..4 {
            for x in 0..ww {
                rng2 = rng2.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let idx = (y * ww + x) * 4;
                wide[idx] = (rng2 >> 24) as u8;
                wide[idx + 1] = (rng2 >> 16) as u8;
                wide[idx + 2] = (rng2 >> 8) as u8;
            }
        }
        let wide_encoded = encode_page_image(ww as u32, wh as u32, wide, 88, 300.0, &|| false).unwrap();
        assert!(matches!(wide_encoded, PageImage::RgbFlateUp(_)), "wide page with noisy top header only must still pick Flate");
    }

    #[test]
    fn build_fixed_pdf_handles_direct_page_dict_in_kids_with_hide_comments() {
        let objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Count 1 /Kids [<< /Type /Page /MediaBox [0 0 200 200] /Parent 2 0 R >>] >>".to_vec(),
        ];
        let pdf = build_raw_pdf(&objects, "1.4");
        let mut s = Session::new();
        let id = s.open("inline-page.pdf", None, Arc::new(pdf), None).unwrap();
        let mut src = s.get(id).unwrap().export_source();
        src.config.hide_comments = true;
        let res = build_fixed_pdf(src, &FixedPdfOptions { dpi: 100.0, ..Default::default() }, None, |_, _| {}).unwrap();
        assert_eq!(res.pages, 1);
    }

    #[test]
    fn build_fixed_pdf_refuses_truncated_page_and_enforces_size_limit() {
        // 1. Size limit exceeded: enforce tiny cap without allocating hundreds of megabytes.
        let mut s = Session::new();
        let id = s.open("jab.pdf", None, Arc::new(multi_page_mixed_pdf()), None).unwrap();
        let src = s.get(id).unwrap().export_source();
        let err = build_fixed_pdf_with_limit(src, &FixedPdfOptions { dpi: 150.0, ..Default::default() }, None, 64, |_, _| {}).unwrap_err();
        assert!(matches!(err, FixedPdfError::SizeLimitExceeded { page: 1, .. }), "got {err:?}");

        // 2. ContentTruncated: a JBIG2 image exceeding the page's JBIG2 work allowance triggers
        //    `RenderWarning::ContentTruncated`, which must fail loudly instead of writing a
        //    silently incomplete PDF.
        let mut page_info = Vec::new();
        page_info.extend_from_slice(&16u32.to_be_bytes());
        page_info.extend_from_slice(&2u32.to_be_bytes());
        page_info.extend_from_slice(&[0; 8]); // resolution
        page_info.extend_from_slice(&[4, 0, 0]); // flags (default pixel black), striping
        let mut jbig2 = Vec::new();
        jbig2.extend_from_slice(&0u32.to_be_bytes()); // segment 0
        jbig2.push(48); // page information segment
        jbig2.push(0); // 0 referred segments
        jbig2.push(1); // page association 1
        jbig2.extend_from_slice(&(page_info.len() as u32).to_be_bytes());
        jbig2.extend_from_slice(&page_info);

        let content = b"q 20 0 0 20 5 5 cm /Im1 Do Q";
        let mut img_obj = format!(
            "<< /Type /XObject /Subtype /Image /Width 16 /Height 2 /BitsPerComponent 1 /ColorSpace /DeviceGray /Filter /JBIG2Decode /Length {} >>\nstream\n",
            jbig2.len()
        )
        .into_bytes();
        img_obj.extend_from_slice(&jbig2);
        img_obj.extend_from_slice(b"\nendstream");
        let objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 40 40] /Contents 4 0 R /Resources << /XObject << /Im1 5 0 R >> >> >>".to_vec(),
            [format!("<< /Length {} >>\nstream\n", content.len()).as_bytes(), content.as_slice(), b"\nendstream"].concat(),
            img_obj,
        ];
        let jbig2_pdf = build_raw_pdf(&objects, "1.7");
        let mut s_trunc = Session::new();
        let tid = s_trunc.open("trunc.pdf", None, Arc::new(jbig2_pdf), None).unwrap();
        let mut trunc_src = s_trunc.get(tid).unwrap().export_source();
        trunc_src.config.jbig2_work = Some(0);
        let err = build_fixed_pdf(trunc_src, &FixedPdfOptions { dpi: 72.0, ..Default::default() }, None, |_, _| {}).unwrap_err();
        assert_eq!(err, FixedPdfError::ContentTruncated { page: 1 });
    }

    #[test]
    fn build_fixed_pdf_respects_hidden_layers() {
        // Page with one OCG layer (/OC1) painting a red rectangle. When /OC1 is hidden via
        // `Session::set_layer_visible`, the exported fixed PDF must omit the red rectangle.
        let content = b"/OC /OC1 BDC 0.9 0.1 0.1 rg 20 20 160 160 re f EMC";
        let objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [5 0 R] /D << /ON [5 0 R] >> >> >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Properties << /OC1 5 0 R >> >> /Contents 4 0 R >>".to_vec(),
            [format!("<< /Length {} >>\nstream\n", content.len()).as_bytes(), content.as_slice(), b"\nendstream"].concat(),
            b"<< /Type /OCG /Name (SecretLayer) >>".to_vec(),
        ];
        let pdf = build_raw_pdf(&objects, "1.5");
        let mut s = Session::new();
        let id = s.open("layers.pdf", None, Arc::new(pdf), None).unwrap();
        assert_eq!(s.get(id).unwrap().info.layers.len(), 1);
        assert!(s.set_layer_visible(id, 0, false));

        let res = build_fixed_pdf(s.get(id).unwrap().export_source(), &FixedPdfOptions { dpi: 72.0, ..Default::default() }, None, |_, _| {}).unwrap();
        let mut renderer = PageRenderer::new(Arc::new(res.bytes), Default::default());
        let img = renderer.render(RenderRequest { page: 0, scale: 1.0, ..Default::default() });
        let has_red = img.rgba.as_chunks::<4>().0.iter().any(|px| px[0] > 180 && px[1] < 80 && px[2] < 80);
        assert!(!has_red, "hidden OCG layer must stay omitted in the fixed PDF");
    }

    #[test]
    fn choose_workers_accounts_for_renderer_cache_and_thread_cap() {
        let a4 = vec![(595.0, 842.0); 10];
        let a3 = vec![(842.0, 1191.0); 10];
        // A4 at 300 DPI needs ~91 MiB scratch + 64 MiB PageRenderer cache ≈ 155 MiB per worker -> 2 workers in 320 MiB.
        assert_eq!(choose_workers_with_cores(10, &a4, 300.0, 4), 2);
        // A4 at 200 DPI needs ~41 MiB scratch + 64 MiB cache ≈ 105 MiB -> up to 3 workers, capped by global threads.
        assert_eq!(choose_workers_with_cores(10, &a4, 200.0, 4), 3);
        assert_eq!(choose_workers_with_cores(10, &a4, 200.0, 2), 2);
        // A3 at 300 DPI needs ~183 MiB scratch + 64 MiB cache ≈ 247 MiB -> 1 worker.
        assert_eq!(choose_workers_with_cores(10, &a3, 300.0, 4), 1);
        // Single page never spawns a worker pool.
        assert_eq!(choose_workers_with_cores(1, &a4[..1], 150.0, 4), 1);
    }

    #[test]
    fn encode_flate_releases_overallocated_capacity() {
        // Compress a 768 KiB uniform RGB raster: Stream::flate initially reserves ~384 KiB,
        // whereas the compressed output is a few KiB. Verify the returned buffer does not retain
        // the uncompressed-sized backing allocation.
        let rgb = vec![255u8; 512 * 512 * 3];
        let flate = encode_flate_png_up(&rgb, 512 * 3, 512).unwrap();
        assert!(flate.len() < 16 * 1024, "expected tiny compressed payload, got {}", flate.len());
        assert_eq!(flate.capacity(), flate.len(), "Flate output must not retain encoder spare capacity");
    }
}
