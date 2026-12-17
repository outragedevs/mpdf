//! Local click-to-snap character-box detector for Fill & Sign `Boxed text` (`Kästchentext`).
//!
//! Given a click point on a page, renders a small horizontal strip around the click at 2× scale
//! (144 DPI) and checks whether the cursor sits inside a regular row of character boxes (closed
//! `[ ][ ][ ]` grids or open-top `|_|_|_|` combs, whether scanned raster or vector PDF).
//!
//! Designed to be fast (a few milliseconds on CPU, zero network, zero ML) and conservative: when
//! no high-confidence regular box row is found (plain text, underlined fields, wide tables,
//! barcodes, blank paper), it returns `None` so the caller falls back cleanly to the user's
//! remembered spacing.

use std::sync::Arc;

use pdfcraft_annot::{comb_box_size, valid_comb_pitch};
use pdfcraft_render::{PageInfo, PageRenderer, ReadingColors, RenderConfig, RenderRequest, Tile};

use crate::{DocId, Document, EditError, Session, guard};

/// Half-width (view points) of the rendered strip around the click point (wide enough to cover a
/// full A4 portrait or landscape row even when clicking the first box at the left margin).
const HALF_WIDTH_PT: f32 = 560.0;
/// Half-height (view points) of the rendered strip around the click point (~28 mm total height).
const HALF_HEIGHT_PT: f32 = 40.0;
/// Target rendering resolution in device pixels per view point (144 DPI).
const TARGET_SCALE: f32 = 2.0;
/// Hard pixel budget for the local detection strip so huge pages stay bounded and fast.
const MAX_STRIP_PIXELS: f32 = 400_000.0;
/// Plausible character-box pitch range in view points (≈ 2.8–12.7 mm).
const MIN_PITCH_PT: f64 = 8.0;
const MAX_PITCH_PT: f64 = 36.0;
/// Plausible character-box height range in view points (≈ 3.2–14.8 mm).
const MIN_BOX_HEIGHT_PT: f64 = 9.0;
const MAX_BOX_HEIGHT_PT: f64 = 42.0;
/// Maximum aspect ratio (`box_height / pitch`) accepted as character boxes.
const MIN_ASPECT: f64 = 0.55;
const MAX_ASPECT: f64 = 2.8;
/// Luminance drop below estimated paper tone needed to count a pixel as ink.
const INK_DROP: u8 = 28;
/// Upper cap on the ink threshold so faint JPEG compression noise on pure white paper is ignored.
const MAX_INK_THRESH: u8 = 225;
/// Minimum paper luminance required (rejects dark photos / inverted black regions).
const MIN_PAPER_LUMA: u8 = 100;
/// Maximum allowed interior ink density inside the clicked cell (rejects barcodes / solid fills).
const MAX_INTERIOR_INK: f64 = 0.35;
/// Suggested font size clamp (in PDF user-space points).
const MIN_SNAP_FONT_PT: f64 = 4.0;
const MAX_SNAP_FONT_PT: f64 = 24.0;

/// A character-box row detected around a click point, in PDF user space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CombSnap {
    /// Displayed top-left anchor of the clicked cell (in PDF user space, ready for `TypeBox::at`
    /// and `comb_box_at` with `font_size` and zero border).
    pub at: [f64; 2],
    /// Exact displayed top-left corner of the printed cell itself (in PDF user space), used by
    /// [`Self::anchor_for`] to re-centre when a caller overrides `font_size` or adds a `border`.
    pub cell_top_left: [f64; 2],
    /// Detected horizontal spacing between neighbouring box walls (in PDF user-space points).
    pub comb_pitch: f64,
    /// Suggested font size (in PDF user-space points) fitting comfortably inside the box.
    pub font_size: f64,
    /// Detected box height in PDF user-space points.
    pub box_height: f64,
    /// Number of consecutive detected boxes starting at the clicked cell and running right.
    pub cells_from_click: usize,
    /// Total consecutive boxes detected in the row.
    pub total_cells: usize,
}

impl CombSnap {
    /// Displayed top-left anchor (in PDF user space) for placing a comb annotation with the final
    /// `font_size`, `comb_pitch` and `border` on a page rotated by `rotation` (`/Rotate`), keeping
    /// cell 0's inner left edge aligned with the detected wall and vertically centred in the box.
    pub fn anchor_for(&self, rotation: i64, font_size: f64, comb_pitch: f64, border: f64) -> [f64; 2] {
        let bw = border.max(0.0);
        let (_, dh) = comb_box_size("A", font_size, comb_pitch, bw);
        crate::displayed_offset(rotation, self.cell_top_left, -bw, (dh - self.box_height) * 0.5)
    }
}

/// Self-contained inputs for detecting a character-box row on a background worker thread without
/// blocking the UI thread.
pub struct CombSnapJob {
    bytes: Arc<Vec<u8>>,
    config: RenderConfig,
    info: PageInfo,
    page: usize,
    at_user: [f64; 2],
    cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl CombSnapJob {
    /// Attach a cooperative cancellation flag checked before, during, and after rendering so
    /// superseded clicks abort immediately without finishing a slow page render.
    pub fn with_cancel(mut self, cancel: Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.cancel = Some(cancel);
        self
    }

    /// Render the local strip and detect a character-box row, propagating any page rendering error.
    pub fn run_checked(self) -> Result<Option<CombSnap>, String> {
        guard(move || detect_comb_job(self)).map_err(|m| format!("box detection failed unexpectedly ({m})"))?
    }

    /// Render the local strip and detect a character-box row. Panic-safe, returning `None` if no
    /// regular box row is found or rendering fails (for best-effort UI snapping).
    pub fn run(self) -> Option<CombSnap> {
        self.run_checked().ok().flatten()
    }
}

/// Raw detection result in strip pixel coordinates (independent of PDF coordinate transforms).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StripSnap {
    pub left_px: f64,
    pub top_px: f64,
    pub bottom_px: f64,
    pub pitch_px: f64,
    pub cells_from_click: usize,
    pub total_cells: usize,
}

impl Session {
    /// Detect a regular character-box row around `at_user` (PDF user space) on `page` (0-based).
    /// Returns `Ok(None)` when no high-confidence box grid lies under the point, or `Err` if the
    /// document/page is invalid or rendering the page strip fails.
    pub fn detect_comb_at(&self, id: DocId, page: usize, at_user: [f64; 2]) -> Result<Option<CombSnap>, EditError> {
        let doc = self.get(id).ok_or(EditError::NoDocument)?;
        if page >= doc.info.pages.len() {
            return Err(EditError::Invalid(format!("there is no page {}: the document has {}", page.saturating_add(1), doc.info.pages.len())));
        }
        if !at_user[0].is_finite() || !at_user[1].is_finite() {
            return Err(EditError::Invalid("at coordinates must be finite".into()));
        }
        let Some(job) = doc.comb_snap_job(page, at_user) else { return Ok(None) };
        job.run_checked().map_err(EditError::Invalid)
    }
}

impl Document {
    /// Prepare a self-contained [`CombSnapJob`] for `page` (0-based) around `at_user` (PDF user
    /// space) that can run on a background worker thread.
    pub fn comb_snap_job(&self, page: usize, at_user: [f64; 2]) -> Option<CombSnapJob> {
        let info = self.info.pages.get(page)?.clone();
        if !at_user[0].is_finite() || !at_user[1].is_finite() || info.width <= 1.0 || info.height <= 1.0 {
            return None;
        }
        let [vx, vy] = info.user_to_view(at_user[0] as f32, at_user[1] as f32);
        if !vx.is_finite() || !vy.is_finite() || vx < 0.0 || vy < 0.0 || vx > info.width || vy > info.height {
            return None;
        }
        // Render with neutral reading colours so dark/sepia viewing modes don't invert box ink,
        // while keeping document password and OCG visibility from `self.config`.
        let config = RenderConfig { reading_colors: ReadingColors::default(), ..self.config.clone() };
        Some(CombSnapJob { bytes: self.bytes.clone(), config, info, page, at_user, cancel: None })
    }

    /// Detect a regular character-box row around `at_user` (PDF user space) on `page` (0-based)
    /// by rendering a small local strip around the click point.
    pub fn detect_comb_at(&self, page: usize, at_user: [f64; 2]) -> Option<CombSnap> {
        self.comb_snap_job(page, at_user)?.run()
    }
}

fn detect_comb_job(job: CombSnapJob) -> Result<Option<CombSnap>, String> {
    let CombSnapJob { bytes, config, info, page, at_user, cancel } = job;
    let is_cancelled = || cancel.as_ref().is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed));
    if is_cancelled() {
        return Ok(None);
    }
    let [vx, vy] = info.user_to_view(at_user[0] as f32, at_user[1] as f32);

    let x0 = (vx - HALF_WIDTH_PT).max(0.0);
    let x1 = (vx + HALF_WIDTH_PT).min(info.width);
    let y0 = (vy - HALF_HEIGHT_PT).max(0.0);
    let y1 = (vy + HALF_HEIGHT_PT).min(info.height);
    if x1 <= x0 + 8.0 || y1 <= y0 + 8.0 {
        return Ok(None);
    }

    let raw_pixels = (x1 - x0) * (y1 - y0) * TARGET_SCALE * TARGET_SCALE;
    let scale = if raw_pixels > MAX_STRIP_PIXELS { TARGET_SCALE * (MAX_STRIP_PIXELS / raw_pixels).sqrt() } else { TARGET_SCALE };
    if !scale.is_finite() || scale < 0.5 {
        return Ok(None);
    }

    let page_w_px = (info.width * scale).ceil().max(1.0);
    let page_h_px = (info.height * scale).ceil().max(1.0);
    let tx0 = (x0 * scale).floor().clamp(0.0, page_w_px - 1.0) as u32;
    let ty0 = (y0 * scale).floor().clamp(0.0, page_h_px - 1.0) as u32;
    let tx1 = (x1 * scale).ceil().clamp(tx0 as f32 + 1.0, page_w_px) as u32;
    let ty1 = (y1 * scale).ceil().clamp(ty0 as f32 + 1.0, page_h_px) as u32;
    let tile = Tile { x: tx0, y: ty0, w: tx1.saturating_sub(tx0), h: ty1.saturating_sub(ty0) };
    if tile.w < 32 || tile.h < 16 {
        return Ok(None);
    }

    let shot =
        PageRenderer::new(bytes, config).render_cancelable(RenderRequest { page, scale, tile: Some(tile), ..Default::default() }, cancel.clone());
    if is_cancelled() {
        return Ok(None);
    }
    if let Some(err) = shot.error {
        return Err(err);
    }
    if shot.width == 0 || shot.height == 0 {
        return Ok(None);
    }

    let click_x = f64::from(vx) * f64::from(scale) - f64::from(tx0);
    let click_y = f64::from(vy) * f64::from(scale) - f64::from(ty0);
    let Some(snap) = detect_comb_in_rgba(&shot.rgba, shot.width, shot.height, click_x, click_y, f64::from(scale)) else {
        return Ok(None);
    };

    let vx_left = (f64::from(tx0) + snap.left_px) / f64::from(scale);
    let vy_top = (f64::from(ty0) + snap.top_px) / f64::from(scale);
    let vy_bottom = (f64::from(ty0) + snap.bottom_px) / f64::from(scale);
    let pitch_view = snap.pitch_px / f64::from(scale);
    let box_h_view = (vy_bottom - vy_top).max(1.0);

    // Convert pitch and box height into PDF user space using `view_to_user` so page `/Rotate`,
    // `/CropBox` and `/UserUnit` are respected automatically. Reject pitches or box heights
    // outside the supported range rather than clamping them to a misleading size.
    let u0 = info.view_to_user(vx_left as f32, vy_top as f32);
    let u_right = info.view_to_user((vx_left + pitch_view) as f32, vy_top as f32);
    let u_bottom = info.view_to_user(vx_left as f32, (vy_top + box_h_view) as f32);
    let pitch_user = f64::from(u_right[0] - u0[0]).hypot(f64::from(u_right[1] - u0[1]));
    let box_h_user = f64::from(u_bottom[0] - u0[0]).hypot(f64::from(u_bottom[1] - u0[1]));
    let pitch_rounded = (pitch_user * 100.0).round() / 100.0;
    let Some(comb_pitch) = valid_comb_pitch(pitch_rounded) else { return Ok(None) };

    // Refuse boxes too short in PDF user space to fit even the minimum supported font size.
    if box_h_user < MIN_SNAP_FONT_PT * 1.35 {
        return Ok(None);
    }
    let height_fit = (box_h_user / 1.35).min((box_h_user - 4.0).max(MIN_SNAP_FONT_PT));
    let raw_size = height_fit.min(comb_pitch * 0.90).clamp(MIN_SNAP_FONT_PT, MAX_SNAP_FONT_PT);
    let font_size = (raw_size * 2.0).round() / 2.0;

    let cell_top_left = [f64::from(u0[0]), f64::from(u0[1])];
    if !cell_top_left[0].is_finite() || !cell_top_left[1].is_finite() {
        return Ok(None);
    }
    let out = CombSnap {
        at: cell_top_left,
        cell_top_left,
        comb_pitch,
        font_size,
        box_height: (box_h_user * 100.0).round() / 100.0,
        cells_from_click: snap.cells_from_click,
        total_cells: snap.total_cells,
    };
    let at = out.anchor_for(i64::from(info.rotation), font_size, comb_pitch, 0.0);
    if !at[0].is_finite() || !at[1].is_finite() {
        return Ok(None);
    }
    Ok(Some(CombSnap { at, ..out }))
}

/// Detect a regular character-box row around `(click_x, click_y)` inside an RGBA pixel strip
/// rendered at `px_per_pt` pixels per PDF point.
pub fn detect_comb_in_rgba(rgba: &[u8], width: u32, height: u32, click_x: f64, click_y: f64, px_per_pt: f64) -> Option<StripSnap> {
    let (w, h) = (width as usize, height as usize);
    if w < 32 || h < 16 || !px_per_pt.is_finite() || !(0.5..=8.0).contains(&px_per_pt) {
        return None;
    }
    let expected = w.checked_mul(h)?.checked_mul(4)?;
    if rgba.len() != expected || !click_x.is_finite() || !click_y.is_finite() {
        return None;
    }
    if click_x < 0.0 || click_y < 0.0 || click_x >= w as f64 || click_y >= h as f64 {
        return None;
    }

    let ink = binarize_strip(rgba, w, h)?;
    let rules = find_horizontal_rules(&ink, w, h, click_x.round() as usize, px_per_pt);
    let max_box_h = MAX_BOX_HEIGHT_PT * px_per_pt;
    let min_box_h = MIN_BOX_HEIGHT_PT * px_per_pt;

    // Nearest horizontal rule at or below the click point acts as the baseline.
    if let Some(bottom) =
        rules.iter().filter(|r| r.y_center >= click_y - 1.0 && r.y_center <= click_y + max_box_h).min_by(|a, b| a.y_center.total_cmp(&b.y_center))
    {
        // Optional matching top rule above the click point (present on closed boxes, absent on open-top combs).
        let top = rules
            .iter()
            .filter(|r| {
                r.y_center <= click_y + 1.0
                    && bottom.y_center - r.y_center >= min_box_h
                    && bottom.y_center - r.y_center <= max_box_h
                    && horizontal_overlap(r, bottom) >= (24.0 * px_per_pt).min(r.span().min(bottom.span()) * 0.5)
            })
            .max_by(|a, b| a.y_center.total_cmp(&b.y_center));

        if let Some(top_rule) = top
            && let Some(snap) = detect_closed_boxes(&ink, w, h, top_rule, bottom, click_x, px_per_pt)
        {
            return Some(snap);
        }
        if let Some(snap) = detect_open_comb(&ink, w, h, bottom, click_x, click_y, px_per_pt) {
            return Some(snap);
        }
    }
    detect_separated_boxes(&ink, w, h, click_x, click_y, px_per_pt)
}

/// Convert RGBA pixels to a boolean ink mask relative to the strip's 85th-percentile paper tone.
fn binarize_strip(rgba: &[u8], w: usize, h: usize) -> Option<Vec<bool>> {
    let n = w.checked_mul(h)?;
    let mut luma = Vec::with_capacity(n);
    let mut hist = [0u64; 256];
    for px in rgba.as_chunks::<4>().0 {
        // Composite premultiplied/straight alpha over white paper if transparent.
        let a = u32::from(px[3]);
        let (r, g, b) = if a == 255 {
            (u32::from(px[0]), u32::from(px[1]), u32::from(px[2]))
        } else {
            let inv = 255 - a;
            ((u32::from(px[0]) + inv).min(255), (u32::from(px[1]) + inv).min(255), (u32::from(px[2]) + inv).min(255))
        };
        let l = ((77 * r + 150 * g + 29 * b) >> 8) as u8;
        hist[usize::from(l)] += 1;
        luma.push(l);
    }
    let target = (n as u64 * 85) / 100;
    let mut acc = 0u64;
    let mut paper = 255u8;
    for (v, &c) in hist.iter().enumerate() {
        acc += c;
        if acc >= target {
            paper = v as u8;
            break;
        }
    }
    if paper < MIN_PAPER_LUMA {
        return None;
    }
    let thresh = paper.saturating_sub(INK_DROP).min(MAX_INK_THRESH);
    Some(luma.into_iter().map(|v| v < thresh).collect())
}

#[derive(Clone, Copy, Debug)]
struct HRule {
    y_min: usize,
    y_max: usize,
    y_center: f64,
    x_left: usize,
    x_right: usize,
}

impl HRule {
    fn span(&self) -> f64 {
        self.x_right.saturating_sub(self.x_left) as f64
    }
}

fn horizontal_overlap(a: &HRule, b: &HRule) -> f64 {
    let l = a.x_left.max(b.x_left);
    let r = a.x_right.min(b.x_right);
    r.saturating_sub(l) as f64
}

/// Find continuous horizontal rules passing near `click_x`, grouping adjacent dark rows into
/// discrete thin rules.
fn find_horizontal_rules(ink: &[bool], w: usize, h: usize, click_x: usize, px_per_pt: f64) -> Vec<HRule> {
    let min_span = (MIN_PITCH_PT * 2.0 * px_per_pt).round().max(16.0) as usize;
    let max_gap = (1.5 * px_per_pt).round().clamp(2.0, 5.0) as usize;
    let max_thickness = (3.5 * px_per_pt).ceil().max(4.0) as usize;
    let seed_rad = (1.5 * px_per_pt).round().clamp(2.0, 4.0) as usize;

    let mut raw: Vec<(usize, usize, usize)> = Vec::new();
    for y in 0..h {
        let s0 = click_x.saturating_sub(seed_rad);
        let s1 = (click_x + seed_rad).min(w - 1);
        let Some(seed_x) = (s0..=s1).find(|&x| ink[y * w + x]) else { continue };

        let has_near = |x: usize| ink[y * w + x] || (y > 0 && ink[(y - 1) * w + x]) || (y + 1 < h && ink[(y + 1) * w + x]);

        // Trace left allowing tiny scan dropouts or 1 px vertical wobble.
        let mut xl = seed_x;
        let mut gap = 0usize;
        let mut x = seed_x;
        while x > 0 {
            x -= 1;
            if has_near(x) {
                xl = x;
                gap = 0;
            } else {
                gap += 1;
                if gap > max_gap {
                    break;
                }
            }
        }
        // Trace right.
        let mut xr = seed_x;
        gap = 0;
        x = seed_x;
        while x + 1 < w {
            x += 1;
            if has_near(x) {
                xr = x;
                gap = 0;
            } else {
                gap += 1;
                if gap > max_gap {
                    break;
                }
            }
        }
        let span = xr.saturating_sub(xl) + 1;
        if span < min_span {
            continue;
        }
        let dark = (xl..=xr).filter(|&cx| has_near(cx)).count();
        if dark * 100 >= span * 68 {
            raw.push((y, xl, xr));
        }
    }

    // Group contiguous rows into horizontal rules, rejecting thick dark banners.
    let mut rules = Vec::new();
    let mut idx = 0;
    while idx < raw.len() {
        let (y_min, mut xl, mut xr) = raw[idx];
        let mut y_max = y_min;
        let mut end = idx + 1;
        while end < raw.len() && raw[end].0 <= y_max + 2 {
            y_max = raw[end].0;
            xl = xl.min(raw[end].1);
            xr = xr.max(raw[end].2);
            end += 1;
        }
        if y_max - y_min < max_thickness {
            rules.push(HRule { y_min, y_max, y_center: (y_min + y_max) as f64 * 0.5, x_left: xl, x_right: xr });
        }
        idx = end;
    }
    rules
}

/// Detect a closed-box row `[ ][ ][ ]` between `top` and `bottom` horizontal rules.
fn detect_closed_boxes(ink: &[bool], w: usize, h: usize, top: &HRule, bottom: &HRule, click_x: f64, px_per_pt: f64) -> Option<StripSnap> {
    let inner_y0 = top.y_max + 1;
    let inner_y1 = bottom.y_min.saturating_sub(1);
    let min_inner_h = (5.0 * px_per_pt).round().max(6.0) as usize;
    if inner_y1 < inner_y0 + min_inner_h || inner_y1 >= h {
        return None;
    }
    let inner_h = inner_y1 - inner_y0 + 1;
    let xl = top.x_left.max(bottom.x_left);
    let xr = top.x_right.min(bottom.x_right);
    if xr <= xl + 8 {
        return None;
    }

    let max_wall_w = (3.5 * px_per_pt).ceil().max(4.0) as usize;
    let mut wall_cols = Vec::new();
    for x in xl..=xr {
        let dark = (inner_y0..=inner_y1).filter(|&y| ink[y * w + x]).count();
        if dark * 100 >= inner_h * 68 {
            wall_cols.push(x);
        }
    }
    let walls = group_wall_centers(&wall_cols, max_wall_w);
    if walls.len() < 3 {
        return None;
    }

    let chain = match_comb_chain(&walls, click_x, px_per_pt, 2)?;
    let box_h = bottom.y_center - top.y_center;
    let aspect = box_h / chain.pitch_px;
    if !(MIN_ASPECT..=MAX_ASPECT).contains(&aspect) {
        return None;
    }
    if interior_ink_ratio(ink, w, h, [chain.left_px, top.y_center, chain.left_px + chain.pitch_px, bottom.y_center], px_per_pt) > MAX_INTERIOR_INK {
        return None;
    }
    Some(StripSnap {
        left_px: chain.left_px,
        top_px: top.y_center,
        bottom_px: bottom.y_center,
        pitch_px: chain.pitch_px,
        cells_from_click: chain.cells_from_click,
        total_cells: chain.total_cells,
    })
}

/// Detect an open-top comb row `|_|_|_|` whose vertical ticks rise upward from `bottom`.
fn detect_open_comb(ink: &[bool], w: usize, h: usize, bottom: &HRule, click_x: f64, click_y: f64, px_per_pt: f64) -> Option<StripSnap> {
    let min_tick = (4.5 * px_per_pt).round().max(6.0) as usize;
    let max_tick = (36.0 * px_per_pt).round() as usize;
    let max_wall_w = (3.5 * px_per_pt).ceil().max(4.0) as usize;
    let start_y = bottom.y_min.saturating_sub(1);
    if start_y < min_tick || bottom.x_right <= bottom.x_left + 12 {
        return None;
    }

    let mut tick_cols: Vec<(usize, usize)> = Vec::new();
    for x in bottom.x_left..=bottom.x_right {
        // Measure contiguous vertical dark stroke rising from `bottom` (allowing 1 px scan gap).
        let mut run = 0usize;
        let mut gap = 0usize;
        let max_steps = start_y.min(max_tick);
        for step in 0..=max_steps {
            let y = start_y - step;
            if ink[y * w + x] {
                run = step + 1;
                gap = 0;
            } else {
                gap += 1;
                if gap > 1 {
                    break;
                }
            }
        }
        if run >= min_tick {
            tick_cols.push((x, run));
        }
    }

    // Group contiguous tick columns into `(center_x, max_height)` pairs.
    let mut walls = Vec::new();
    let mut heights = Vec::new();
    let mut i = 0;
    while i < tick_cols.len() {
        let start_x = tick_cols[i].0;
        let mut end_x = start_x;
        let mut max_h = tick_cols[i].1;
        let mut j = i + 1;
        while j < tick_cols.len() && tick_cols[j].0 <= end_x + 2 {
            end_x = tick_cols[j].0;
            max_h = max_h.max(tick_cols[j].1);
            j += 1;
        }
        if end_x - start_x < max_wall_w {
            walls.push((start_x + end_x) as f64 * 0.5);
            heights.push(max_h);
        }
        i = j;
    }
    if walls.len() < 4 {
        return None;
    }

    // Open-top combs lack a top horizontal rule, so require at least 3 consecutive cells (4 walls).
    let chain = match_comb_chain(&walls, click_x, px_per_pt, 3)?;
    let mut matched_h: Vec<usize> = chain.matched_indices.iter().filter_map(|&idx| heights.get(idx).copied()).collect();
    if matched_h.is_empty() {
        return None;
    }
    matched_h.sort_unstable();
    let med_tick = matched_h[matched_h.len() / 2] as f64;
    // Half-height ticks (e.g. 6 pt) still hold normal-height characters above the baseline.
    let box_h = med_tick.max(chain.pitch_px * 0.95).clamp(MIN_BOX_HEIGHT_PT * px_per_pt, MAX_BOX_HEIGHT_PT * px_per_pt);
    let top_px = (bottom.y_center - box_h).max(0.0);
    // The click must lie inside the open comb's vertical band (not far above short ticks).
    if click_y < top_px - 3.0 * px_per_pt {
        return None;
    }
    let aspect = (bottom.y_center - top_px) / chain.pitch_px;
    if !(MIN_ASPECT..=MAX_ASPECT).contains(&aspect) {
        return None;
    }
    if interior_ink_ratio(ink, w, h, [chain.left_px, top_px, chain.left_px + chain.pitch_px, bottom.y_center], px_per_pt) > MAX_INTERIOR_INK {
        return None;
    }
    Some(StripSnap {
        left_px: chain.left_px,
        top_px,
        bottom_px: bottom.y_center,
        pitch_px: chain.pitch_px,
        cells_from_click: chain.cells_from_click,
        total_cells: chain.total_cells,
    })
}

/// Group contiguous wall column indices into thin wall centres, dropping solid blocks wider than
/// `max_wall_w`.
fn group_wall_centers(cols: &[usize], max_wall_w: usize) -> Vec<f64> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < cols.len() {
        let start = cols[i];
        let mut end = start;
        let mut j = i + 1;
        while j < cols.len() && cols[j] <= end + 2 {
            end = cols[j];
            j += 1;
        }
        if end - start < max_wall_w {
            out.push((start + end) as f64 * 0.5);
        }
        i = j;
    }
    out
}

struct ChainMatch {
    left_px: f64,
    pitch_px: f64,
    cells_from_click: usize,
    total_cells: usize,
    matched_indices: Vec<usize>,
    rms: f64,
}

struct ChainBounds {
    min_pitch: f64,
    max_pitch: f64,
    tol: f64,
}

/// Find the longest evenly spaced wall chain bracketing `click_x` and refine its pitch and origin
/// by linear least squares across all matched walls.
fn match_comb_chain(walls: &[f64], click_x: f64, px_per_pt: f64, min_cells: usize) -> Option<ChainMatch> {
    let bounds = ChainBounds { min_pitch: MIN_PITCH_PT * px_per_pt, max_pitch: MAX_PITCH_PT * px_per_pt, tol: (0.85 * px_per_pt).max(1.5) };
    let mut best: Option<ChainMatch> = None;

    for i in 0..walls.len().saturating_sub(1) {
        let wl = walls[i];
        let j = i + 1;
        let wr = walls[j];
        // Pick the actual cell containing `click_x` strictly by wall side (never crossing a
        // divider into the neighbouring cell via grid-matching tolerance).
        let on_last_wall = j + 1 == walls.len() && (click_x - wr).abs() <= 0.5;
        if click_x < wl || (click_x >= wr && !on_last_wall) {
            continue;
        }
        let cand_pitch = wr - wl;
        if !(bounds.min_pitch..=bounds.max_pitch).contains(&cand_pitch) {
            continue;
        }
        let Some(m) = evaluate_chain(walls, i, j, &bounds) else { continue };
        if m.total_cells < min_cells {
            continue;
        }
        let better = match &best {
            None => true,
            Some(prev) => m.total_cells > prev.total_cells || (m.total_cells == prev.total_cells && m.rms < prev.rms),
        };
        if better {
            best = Some(m);
        }
    }
    best
}

fn evaluate_chain(walls: &[f64], left_idx: usize, right_idx: usize, bounds: &ChainBounds) -> Option<ChainMatch> {
    let find_near = |target: f64| -> Option<(usize, f64)> {
        let mut best_match: Option<(usize, f64, f64)> = None;
        for (idx, &wx) in walls.iter().enumerate() {
            let d = (wx - target).abs();
            if d <= bounds.tol && best_match.is_none_or(|(_, _, bd)| d < bd) {
                best_match = Some((idx, wx, d));
            }
        }
        best_match.map(|(idx, wx, _)| (idx, wx))
    };

    let wl = walls[left_idx];
    let wr = walls[right_idx];
    let mut pts: Vec<(i32, usize, f64)> = vec![(0, left_idx, wl), (1, right_idx, wr)];

    // Walk right from k = 1, refining the running pitch as more cells match so small single-cell
    // scan quantization noise does not accumulate across wide rows (e.g. 22-box IBANs).
    let mut k_max = 1i32;
    let mut right_wx = wr;
    let mut k = 2i32;
    while k <= 64 {
        let step = (right_wx - wl) / f64::from(k_max);
        let target = right_wx + step;
        if let Some((idx, wx)) = find_near(target) {
            pts.push((k, idx, wx));
            k_max = k;
            right_wx = wx;
            k += 1;
        } else {
            break;
        }
    }

    // Walk left from k = 0 using the already-refined pitch.
    let mut k_min = 0i32;
    let mut left_wx = wl;
    let mut k = -1i32;
    while k >= -64 {
        let step = (right_wx - left_wx) / f64::from(k_max - k_min);
        let target = left_wx - step;
        if let Some((idx, wx)) = find_near(target) {
            pts.push((k, idx, wx));
            k_min = k;
            left_wx = wx;
            k -= 1;
        } else {
            break;
        }
    }

    let n = pts.len() as f64;
    if pts.len() < 3 {
        return None;
    }

    // Ordinary least-squares fit: x(k) ≈ x0 + k * pitch.
    let mean_k = pts.iter().map(|(kk, _, _)| f64::from(*kk)).sum::<f64>() / n;
    let mean_x = pts.iter().map(|(_, _, x)| *x).sum::<f64>() / n;
    let mut num = 0.0f64;
    let mut den = 0.0f64;
    for (kk, _, x) in &pts {
        let dk = f64::from(*kk) - mean_k;
        num += dk * (*x - mean_x);
        den += dk * dk;
    }
    if den <= 1e-9 {
        return None;
    }
    let pitch_px = num / den;
    if !(bounds.min_pitch..=bounds.max_pitch).contains(&pitch_px) {
        return None;
    }
    let left_px = mean_x - pitch_px * mean_k;

    // Verify every matched wall fits the refined regular grid within `tol`, and reject irregular
    // rows that contain an extra unmatched wall strictly inside the matched span.
    let mut sq_err = 0.0f64;
    for (kk, _, x) in &pts {
        let err = (*x - (left_px + f64::from(*kk) * pitch_px)).abs();
        if err > bounds.tol {
            return None;
        }
        sq_err += err * err;
    }
    let span_left = left_px + f64::from(k_min) * pitch_px + bounds.tol;
    let span_right = left_px + f64::from(k_max) * pitch_px - bounds.tol;
    let matched_indices: Vec<usize> = pts.iter().map(|(_, idx, _)| *idx).collect();
    for (idx, &wx) in walls.iter().enumerate() {
        if wx > span_left && wx < span_right && !matched_indices.contains(&idx) {
            return None;
        }
    }
    let rms = (sq_err / n).sqrt();
    let total_cells = (k_max - k_min).max(1) as usize;
    let cells_from_click = k_max.max(1) as usize;
    Some(ChainMatch { left_px, pitch_px, cells_from_click, total_cells, matched_indices, rms })
}

/// Horizontal top/bottom border bands of a single separated closed box surrounding `(cx, cy)`.
struct SepBand {
    top_y0: usize,
    top_y1: usize,
    bot_y0: usize,
    bot_y1: usize,
}

fn find_separated_box_band(ink: &[bool], w: usize, h: usize, cx: usize, cy: usize, px_per_pt: f64) -> Option<SepBand> {
    let max_h = (MAX_BOX_HEIGHT_PT * px_per_pt).round() as usize;
    let min_h = (MIN_BOX_HEIGHT_PT * px_per_pt).round() as usize;
    let min_box_w = (6.5 * px_per_pt).round() as usize;
    let max_box_w = (34.0 * px_per_pt).round() as usize;
    let max_thickness = (3.5 * px_per_pt).ceil().max(4.0) as usize;
    let max_gap = (1.0 * px_per_pt).round().clamp(1.0, 2.0) as usize;

    let is_box_edge = |y: usize| -> bool {
        if !ink[y * w + cx] {
            return false;
        }
        let (mut xl, mut gap, mut x) = (cx, 0usize, cx);
        while x > 0 {
            x -= 1;
            if ink[y * w + x] {
                xl = x;
                gap = 0;
            } else {
                gap += 1;
                if gap > max_gap {
                    break;
                }
            }
        }
        let (mut xr, mut gap, mut x) = (cx, 0usize, cx);
        while x + 1 < w {
            x += 1;
            if ink[y * w + x] {
                xr = x;
                gap = 0;
            } else {
                gap += 1;
                if gap > max_gap {
                    break;
                }
            }
        }
        let span = xr.saturating_sub(xl);
        (min_box_w..=max_box_w).contains(&span)
    };

    let (bot_y0, bot_y1) = (cy..h.min(cy + max_h)).find_map(|y| {
        if !is_box_edge(y) {
            return None;
        }
        let mut y_max = y;
        while y_max + 1 < h && y_max - y < max_thickness && is_box_edge(y_max + 1) {
            y_max += 1;
        }
        Some((y, y_max))
    })?;
    let (top_y0, top_y1) = (cy.saturating_sub(max_h)..=cy).rev().find_map(|y| {
        if !is_box_edge(y) {
            return None;
        }
        let mut y_min = y;
        while y_min > 0 && y - y_min < max_thickness && is_box_edge(y_min - 1) {
            y_min -= 1;
        }
        Some((y_min, y))
    })?;

    let box_h = ((bot_y0 + bot_y1) as f64 - (top_y0 + top_y1) as f64) * 0.5;
    if !(min_h as f64..=max_h as f64).contains(&box_h) {
        return None;
    }
    Some(SepBand { top_y0, top_y1, bot_y0, bot_y1 })
}

/// Detect a regular row of separated closed character boxes (`┌─┐ ┌─┐ ┌─┐`) separated by small
/// uniform gaps (e.g. 1–10 pt) where horizontal borders do not connect across cells.
fn detect_separated_boxes(ink: &[bool], w: usize, h: usize, click_x: f64, click_y: f64, px_per_pt: f64) -> Option<StripSnap> {
    let band = find_separated_box_band(ink, w, h, click_x.round() as usize, click_y.round() as usize, px_per_pt)?;
    let inner_y0 = band.top_y1 + 1;
    let inner_y1 = band.bot_y0.saturating_sub(1);
    if inner_y1 <= inner_y0 + (4.0 * px_per_pt) as usize {
        return None;
    }
    let inner_h = inner_y1 - inner_y0 + 1;
    let max_wall_w = (3.5 * px_per_pt).ceil().max(4.0) as usize;
    let wall_cols: Vec<usize> = (0..w).filter(|&x| (inner_y0..=inner_y1).filter(|&y| ink[y * w + x]).count() * 100 >= inner_h * 68).collect();
    let walls = group_wall_centers(&wall_cols, max_wall_w);
    if walls.len() < 4 {
        return None;
    }

    let min_box_w = 6.5 * px_per_pt;
    let max_box_w = 34.0 * px_per_pt;
    let has_horiz = |x0: f64, x1: f64, y_lo: usize, y_hi: usize| -> bool {
        let a = x0.round().clamp(0.0, (w - 1) as f64) as usize;
        let b = x1.round().clamp(0.0, (w - 1) as f64) as usize;
        if b <= a + 2 {
            return false;
        }
        let span = b - a + 1;
        (a..=b).filter(|&x| (y_lo..=y_hi).any(|y| ink[y * w + x])).count() * 100 >= span * 72
    };
    let mut boxes: Vec<(f64, f64)> = Vec::new();
    let mut idx = 0;
    while idx + 1 < walls.len() {
        let (l, r) = (walls[idx], walls[idx + 1]);
        if (min_box_w..=max_box_w).contains(&(r - l)) && has_horiz(l, r, band.top_y0, band.top_y1) && has_horiz(l, r, band.bot_y0, band.bot_y1) {
            boxes.push((l, r));
            idx += 2;
        } else {
            idx += 1;
        }
    }
    match_separated_box_chain(ink, w, h, &boxes, &band, click_x, px_per_pt)
}

fn match_separated_box_chain(
    ink: &[bool],
    w: usize,
    h: usize,
    boxes: &[(f64, f64)],
    band: &SepBand,
    click_x: f64,
    px_per_pt: f64,
) -> Option<StripSnap> {
    let clicked = boxes.iter().position(|&(l, r)| click_x >= l && click_x <= r)?;
    let (cl, cr) = boxes[clicked];
    let clicked_w = cr - cl;
    let tol = (0.85 * px_per_pt).max(1.5);
    let min_pitch = MIN_PITCH_PT * px_per_pt;
    let max_pitch = MAX_PITCH_PT * px_per_pt;

    let cand_pitch = [clicked.checked_sub(1), clicked.checked_add(1)].into_iter().flatten().find_map(|nb| {
        let &(nl, nr) = boxes.get(nb)?;
        let p = (nl - cl).abs();
        let gap = p - clicked_w;
        (((nr - nl) - clicked_w).abs() <= tol && (min_pitch..=max_pitch).contains(&p) && gap >= 0.5 * px_per_pt && gap <= 10.0 * px_per_pt)
            .then_some(p)
    })?;

    let mut matched: Vec<(i32, f64)> = vec![(0, (cl + cr) * 0.5)];
    let (mut k_max, mut right_c) = (0i32, matched[0].1);
    let mut cur = clicked;
    while cur + 1 < boxes.len() && k_max < 64 {
        let (nl, nr) = boxes[cur + 1];
        let step = if k_max == 0 { cand_pitch } else { (right_c - matched[0].1) / f64::from(k_max) };
        let nc = (nl + nr) * 0.5;
        if ((nr - nl) - clicked_w).abs() <= tol && (nc - (right_c + step)).abs() <= tol {
            k_max += 1;
            right_c = nc;
            matched.push((k_max, nc));
            cur += 1;
        } else {
            break;
        }
    }
    let (mut k_min, mut left_c) = (0i32, matched[0].1);
    let mut cur = clicked;
    while cur > 0 && k_min > -64 {
        let (pl, pr) = boxes[cur - 1];
        let span_k = k_max - k_min;
        let step = if span_k == 0 { cand_pitch } else { (right_c - left_c) / f64::from(span_k) };
        let pc = (pl + pr) * 0.5;
        if ((pr - pl) - clicked_w).abs() <= tol && (pc - (left_c - step)).abs() <= tol {
            k_min -= 1;
            left_c = pc;
            matched.push((k_min, pc));
            cur -= 1;
        } else {
            break;
        }
    }

    let total_cells = (k_max - k_min + 1) as usize;
    if total_cells < 2 {
        return None;
    }

    let n = matched.len() as f64;
    let mean_k = matched.iter().map(|(k, _)| f64::from(*k)).sum::<f64>() / n;
    let mean_c = matched.iter().map(|(_, c)| *c).sum::<f64>() / n;
    let (num, den) = matched.iter().fold((0.0, 0.0), |(num, den), &(k, c)| {
        let dk = f64::from(k) - mean_k;
        (num + dk * (c - mean_c), den + dk * dk)
    });
    if den <= 1e-9 {
        return None;
    }
    let pitch_px = num / den;
    let center0 = mean_c - pitch_px * mean_k;
    if !(min_pitch..=max_pitch).contains(&pitch_px) || matched.iter().any(|&(k, c)| (c - (center0 + f64::from(k) * pitch_px)).abs() > tol) {
        return None;
    }
    let top_c = (band.top_y0 + band.top_y1) as f64 * 0.5;
    let bot_c = (band.bot_y0 + band.bot_y1) as f64 * 0.5;
    if !(MIN_ASPECT..=MAX_ASPECT).contains(&((bot_c - top_c) / pitch_px)) {
        return None;
    }
    if interior_ink_ratio(ink, w, h, [cl, top_c, cr, bot_c], px_per_pt) > MAX_INTERIOR_INK {
        return None;
    }
    Some(StripSnap {
        left_px: center0 - pitch_px * 0.5,
        top_px: top_c,
        bottom_px: bot_c,
        pitch_px,
        cells_from_click: (k_max + 1) as usize,
        total_cells,
    })
}

/// Share of dark pixels strictly inside the clicked cell (excluding its border rules), used to
/// reject barcodes, hatching or solid dark fills.
fn interior_ink_ratio(ink: &[bool], w: usize, h: usize, [x0, y0, x1, y1]: [f64; 4], px_per_pt: f64) -> f64 {
    let inset = (2.0 * px_per_pt).round().max(2.0);
    let ix0 = (x0 + inset).ceil().clamp(0.0, (w - 1) as f64) as usize;
    let ix1 = (x1 - inset).floor().clamp(0.0, (w - 1) as f64) as usize;
    let iy0 = (y0 + inset).ceil().clamp(0.0, (h - 1) as f64) as usize;
    let iy1 = (y1 - inset).floor().clamp(0.0, (h - 1) as f64) as usize;
    if ix1 <= ix0 || iy1 <= iy0 {
        return 1.0;
    }
    let mut dark = 0usize;
    let mut total = 0usize;
    for y in iy0..=iy1 {
        for x in ix0..=ix1 {
            if ink[y * w + x] {
                dark += 1;
            }
            total += 1;
        }
    }
    if total == 0 { 1.0 } else { dark as f64 / total as f64 }
}

#[cfg(test)]
mod tests;
