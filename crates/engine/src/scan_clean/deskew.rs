//! Automatic small-angle deskew for scanned page images.
//!
//! Scanners frequently feed sheets slightly crooked (typically 0.5°–5°). For filled forms and
//! comb-box grids (`Kästchentext`) even a 1.5° tilt causes typed characters to drift out of
//! their boxes across a wide row.
//!
//! Method (pure Rust, panic-free, bounded memory):
//! 1. Downsample the image to at most [`MAX_DETECT_DIM`] pixels on its longer side using
//!    block-minimum luminance, so thin 1 px form rules survive downsampling.
//! 2. Ignore the outermost 4% border margin (copier edges / book gutters), threshold the
//!    interior with Otsu's method, and reject blank or nearly solid pages.
//! 3. Score candidate skew angles across `[-SEARCH_MAX_DEG, +SEARCH_MAX_DEG]` using the
//!    differential projection-profile energy `Σ (p[i+1] − p[i])²` along both horizontal and
//!    vertical axes. Searching beyond [`MAX_ANGLE_DEG`] distinguishes true `±8°` skew from steeper
//!    tilts that exceed the straightening limit.
//! 4. Refine around the coarse winner in 0.1° steps.
//! 5. Check the rotated bounding box of all dark foreground pixels: if needed, translate (without
//!    scaling) so every foreground pixel stays inside the frame; if foreground spans edge-to-edge
//!    and would still clip, refuse with [`DeskewOutcome::WouldClipEdges`] instead of dropping
//!    content silently.
//! 6. Rotate the full-resolution samples in place: bilinear interpolation with paper-tone border
//!    fill for grey/RGB, nearest-neighbour for 1-bit.

/// Longest side of the downsampled detection grid.
const MAX_DETECT_DIM: usize = 600;
/// Images smaller than this on either side are left alone.
const MIN_SIDE: u32 = 64;
/// Minimum downsampled interior grid side.
const MIN_DETECT_SIDE: usize = 32;
/// Maximum skew angle corrected, in degrees (either direction).
const MAX_ANGLE_DEG: f64 = 8.0;
/// Wider search range used to detect scans tilted past [`MAX_ANGLE_DEG`] so they are skipped
/// rather than partially rotated.
const SEARCH_MAX_DEG: f64 = 14.0;
/// Coarse search step, in degrees.
const COARSE_STEP_DEG: f64 = 0.5;
/// Half-width of the fine search around the coarse winner, in degrees.
const FINE_HALF_WINDOW_DEG: f64 = 0.6;
/// Fine search step, in degrees.
const FINE_STEP_DEG: f64 = 0.1;
/// Angles smaller than this (degrees) are treated as already straight.
const MIN_ANGLE_DEG: f64 = 0.15;
/// Required relative gain in differential projection energy over 0°.
const MIN_GAIN_RATIO: f64 = 1.05;
/// Minimum interior luminance spread needed before treating a page as having ink.
const MIN_CONTRAST: u8 = 24;
/// Minimum number of interior ink pixels in the downsampled grid.
const MIN_INK_PIXELS: usize = 32;
/// Maximum ink share of the interior before rejecting (solid dark page / photo).
const MAX_INK_RATIO: f64 = 0.55;
/// Minimum ink share of the interior before rejecting (blank page).
const MIN_INK_RATIO: f64 = 0.0005;
/// Minimum channel value for corner fill on grey/RGB scans so dark pages don't get dark corners.
const MIN_PAPER_FILL: u8 = 180;

/// Result of attempting to straighten a single scan image.
#[derive(Debug, PartialEq)]
pub(crate) enum DeskewOutcome {
    /// The image was straightened by rotating `−angle_deg`.
    Straightened { data: Vec<u8>, angle_deg: f64 },
    /// The scan is already straight (`|angle| < 0.15°`).
    AlreadyStraight,
    /// Too small or malformed to measure skew reliably.
    TooSmall,
    /// Blank, uniform, too dense, or no clear skew peak could be measured.
    NoConfidentSkew,
    /// A clear skew peak was found, but it exceeds `±8°`.
    TooSkewed(f64),
    /// Rotating by the detected angle would push foreground content outside the image bounds.
    WouldClipEdges,
    /// Not enough memory to allocate the rotated output buffer.
    OutOfMemory,
}

/// Internal result of skew angle estimation, carrying the Otsu ink threshold used for edge-clip
/// checking.
#[derive(Debug, PartialEq)]
pub(crate) enum SkewEstimate {
    Skewed { angle_deg: f64, ink_thresh: u8 },
    AlreadyStraight,
    TooSmall,
    NoConfidentSkew,
    TooSkewed(f64),
}

/// Estimate the skew angle (in degrees, `[-8, +8]`) and straighten `data` without clipping
/// foreground content.
pub(crate) fn deskew_samples(data: &[u8], components: usize, width: u32, height: u32, bilevel: bool) -> DeskewOutcome {
    let Some((angle, _ink_thresh)) = (match estimate_skew(data, components, width, height) {
        SkewEstimate::Skewed { angle_deg, ink_thresh } => Some((angle_deg, ink_thresh)),
        SkewEstimate::AlreadyStraight => return DeskewOutcome::AlreadyStraight,
        SkewEstimate::TooSmall => return DeskewOutcome::TooSmall,
        SkewEstimate::NoConfidentSkew => return DeskewOutcome::NoConfidentSkew,
        SkewEstimate::TooSkewed(a) => return DeskewOutcome::TooSkewed(a),
    }) else {
        return DeskewOutcome::NoConfidentSkew;
    };
    let (w, h) = (width as usize, height as usize);
    let fill = estimate_paper_fill(data, components, w, h, bilevel);
    // Use a conservative paper-relative luminance threshold for edge-clip protection so faint
    // grey stamps, pencil marks or light borders beside dark text are never clipped silently.
    let content_thresh = if bilevel {
        128
    } else {
        let paper_luma =
            if components == 1 { fill[0] } else { ((77u32 * u32::from(fill[0]) + 150 * u32::from(fill[1]) + 29 * u32::from(fill[2])) >> 8) as u8 };
        paper_luma.saturating_sub(MIN_CONTRAST)
    };
    let Some((shift_x, shift_y)) = fit_rotated_ink(data, components, w, h, angle, content_thresh) else {
        return DeskewOutcome::WouldClipEdges;
    };
    match rotate_samples(data, components, w, h, angle, (shift_x, shift_y), bilevel, fill) {
        Ok(rotated) => DeskewOutcome::Straightened { data: rotated, angle_deg: angle },
        Err(RotateError::OutOfMemory) => DeskewOutcome::OutOfMemory,
        Err(RotateError::Invalid) => DeskewOutcome::TooSmall,
    }
}

/// Estimate the skew angle of `data` in degrees.
pub(crate) fn estimate_skew(data: &[u8], components: usize, width: u32, height: u32) -> SkewEstimate {
    if width < MIN_SIDE || height < MIN_SIDE || (components != 1 && components != 3) {
        return SkewEstimate::TooSmall;
    }
    let (w, h) = (width as usize, height as usize);
    let Some(expected) = w.checked_mul(h).and_then(|n| n.checked_mul(components)) else {
        return SkewEstimate::TooSmall;
    };
    if data.len() != expected {
        return SkewEstimate::TooSmall;
    }

    let Some((luma, dw, dh)) = downsample_min_luma(data, components, w, h) else {
        return SkewEstimate::TooSmall;
    };
    if dw < MIN_DETECT_SIDE || dh < MIN_DETECT_SIDE {
        return SkewEstimate::TooSmall;
    }

    let Some((ink, ink_thresh)) = extract_interior_ink(&luma, dw, dh) else {
        return SkewEstimate::NoConfidentSkew;
    };
    let mut scorer = ProfileScorer::new(dw, dh);
    let zero_score = scorer.score(&ink, 0.0);
    if zero_score <= 0.0 {
        return SkewEstimate::NoConfidentSkew;
    }

    let mut best = (0.0f64, zero_score);
    let coarse_steps = (SEARCH_MAX_DEG / COARSE_STEP_DEG).round() as i32;
    for k in -coarse_steps..=coarse_steps {
        let phi = f64::from(k) * COARSE_STEP_DEG;
        let s = scorer.score(&ink, phi);
        if s > best.1 {
            best = (phi, s);
        }
    }

    let coarse_angle = best.0;
    let fine_steps = (FINE_HALF_WINDOW_DEG / FINE_STEP_DEG).round() as i32;
    for k in -fine_steps..=fine_steps {
        let phi = (coarse_angle + f64::from(k) * FINE_STEP_DEG).clamp(-SEARCH_MAX_DEG, SEARCH_MAX_DEG);
        let s = scorer.score(&ink, phi);
        if s > best.1 {
            best = (phi, s);
        }
    }

    let (angle, best_score) = best;
    if angle.abs() < MIN_ANGLE_DEG {
        return SkewEstimate::AlreadyStraight;
    }
    if best_score < zero_score * MIN_GAIN_RATIO {
        return SkewEstimate::NoConfidentSkew;
    }
    if angle.abs() > MAX_ANGLE_DEG {
        return SkewEstimate::TooSkewed(angle);
    }
    SkewEstimate::Skewed { angle_deg: angle, ink_thresh }
}

/// Compute a pure translation `(shift_x, shift_y)` that keeps every foreground pixel (`luma <
/// ink_thresh`) inside `[0, w - 1] × [0, h - 1]` after rotating by `−angle_deg` around the image
/// centre. Returns `None` if the rotated foreground bounding box exceeds the image size so
/// rotating in place would clip content.
fn fit_rotated_ink(data: &[u8], components: usize, w: usize, h: usize, angle_deg: f64, ink_thresh: u8) -> Option<(f64, f64)> {
    let phi = angle_deg.to_radians();
    let (cos, sin) = (phi.cos(), phi.sin());
    let cx = (w - 1) as f64 * 0.5;
    let cy = (h - 1) as f64 * 0.5;
    let row_stride = w.checked_mul(components)?;

    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;

    for y in 0..h {
        let row = data.get(y * row_stride..(y + 1) * row_stride)?;
        let dy = y as f64 - cy;
        let base_fx = cx - cos * cx + sin * dy;
        let base_fy = cy + sin * cx + cos * dy;
        for x in 0..w {
            let luma = if components == 1 {
                row[x]
            } else {
                let off = x * 3;
                ((77u32 * u32::from(row[off]) + 150 * u32::from(row[off + 1]) + 29 * u32::from(row[off + 2])) >> 8) as u8
            };
            if luma < ink_thresh {
                let xf = x as f64;
                let fx = base_fx + cos * xf;
                let fy = base_fy - sin * xf;
                min_x = min_x.min(fx);
                max_x = max_x.max(fx);
                min_y = min_y.min(fy);
                max_y = max_y.max(fy);
            }
        }
    }

    if !min_x.is_finite() {
        return Some((0.0, 0.0));
    }
    let lim_x = (w - 1) as f64;
    let lim_y = (h - 1) as f64;
    if max_x - min_x > lim_x || max_y - min_y > lim_y {
        return None;
    }
    let shift_x = if min_x < 0.0 {
        -min_x
    } else if max_x > lim_x {
        lim_x - max_x
    } else {
        0.0
    };
    let shift_y = if min_y < 0.0 {
        -min_y
    } else if max_y > lim_y {
        lim_y - max_y
    } else {
        0.0
    };
    Some((shift_x, shift_y))
}

/// Downsample `data` to at most [`MAX_DETECT_DIM`] pixels on its longer side using the darkest
/// luminance in each `step × step` block so thin 1 px rules and box borders survive.
fn downsample_min_luma(data: &[u8], components: usize, w: usize, h: usize) -> Option<(Vec<u8>, usize, usize)> {
    let step = w.max(h).div_ceil(MAX_DETECT_DIM).max(1);
    let dw = w / step;
    let dh = h / step;
    let count = dw.checked_mul(dh)?;
    if count == 0 {
        return None;
    }
    let mut grid = vec![255u8; count];
    let row_stride = w.checked_mul(components)?;
    for y in 0..dh * step {
        let gy = y / step;
        let row = data.get(y * row_stride..(y + 1) * row_stride)?;
        let out_row = grid.get_mut(gy * dw..(gy + 1) * dw)?;
        if components == 1 {
            for (gx, dst) in out_row.iter_mut().enumerate() {
                let start = gx * step;
                if let Some(chunk) = row.get(start..start + step) {
                    let mut m = *dst;
                    for &v in chunk {
                        m = m.min(v);
                    }
                    *dst = m;
                }
            }
        } else {
            for (gx, dst) in out_row.iter_mut().enumerate() {
                let start = gx * step * 3;
                if let Some(chunk) = row.get(start..start + step * 3) {
                    let mut m = *dst;
                    for px in chunk.as_chunks::<3>().0 {
                        // Rec. 601 integer luma.
                        let l = ((77u32 * u32::from(px[0]) + 150 * u32::from(px[1]) + 29 * u32::from(px[2])) >> 8) as u8;
                        m = m.min(l);
                    }
                    *dst = m;
                }
            }
        }
    }
    Some((grid, dw, dh))
}

/// Extract dark ink coordinates inside the 4% border margin using Otsu's threshold, returning the
/// coordinates together with the threshold.
fn extract_interior_ink(luma: &[u8], dw: usize, dh: usize) -> Option<(Vec<(f64, f64)>, u8)> {
    let mx = (dw * 4 / 100).max(2);
    let my = (dh * 4 / 100).max(2);
    if dw <= mx * 2 + 8 || dh <= my * 2 + 8 {
        return None;
    }
    let x0 = mx;
    let x1 = dw - mx;
    let y0 = my;
    let y1 = dh - my;

    let mut hist = [0u64; 256];
    let mut lo = 255u8;
    let mut hi = 0u8;
    let mut total = 0u64;
    for y in y0..y1 {
        let row = luma.get(y * dw..(y + 1) * dw)?;
        for &v in row.get(x0..x1)? {
            hist[usize::from(v)] += 1;
            lo = lo.min(v);
            hi = hi.max(v);
            total += 1;
        }
    }
    if total == 0 || hi.saturating_sub(lo) < MIN_CONTRAST {
        return None;
    }

    let thresh = otsu_threshold(&hist, total);
    let mut ink = Vec::new();
    for y in y0..y1 {
        let row = luma.get(y * dw..(y + 1) * dw)?;
        for (dx, &v) in row.get(x0..x1)?.iter().enumerate() {
            if v < thresh {
                ink.push(((x0 + dx) as f64, y as f64));
            }
        }
    }

    let ratio = ink.len() as f64 / total as f64;
    if ink.len() < MIN_INK_PIXELS || !(MIN_INK_RATIO..=MAX_INK_RATIO).contains(&ratio) {
        return None;
    }
    Some((ink, thresh))
}

/// Classic Otsu threshold maximizing between-class variance on a 256-bin histogram, taking the
/// midpoint when the maximum forms a flat plateau between two intensity peaks.
fn otsu_threshold(hist: &[u64; 256], total: u64) -> u8 {
    let total_f = total as f64;
    let sum_all: f64 = hist.iter().enumerate().map(|(i, &c)| i as f64 * c as f64).sum();
    let mut w_bg = 0.0f64;
    let mut sum_bg = 0.0f64;
    let mut best_var = -1.0f64;
    let mut best_lo = 128usize;
    let mut best_hi = 128usize;
    for (t, &count) in hist.iter().enumerate() {
        w_bg += count as f64;
        if w_bg == 0.0 {
            continue;
        }
        let w_fg = total_f - w_bg;
        if w_fg == 0.0 {
            break;
        }
        sum_bg += t as f64 * count as f64;
        let m_bg = sum_bg / w_bg;
        let m_fg = (sum_all - sum_bg) / w_fg;
        let diff = m_bg - m_fg;
        let between = w_bg * w_fg * diff * diff;
        if between > best_var * (1.0 + 1e-12) {
            best_var = between;
            best_lo = t;
            best_hi = t;
        } else if (between - best_var).abs() <= best_var * 1e-12 {
            best_hi = t;
        }
    }
    ((best_lo + best_hi) / 2).saturating_add(1).min(255) as u8
}

/// Reusable scratch buffers for evaluating horizontal + vertical differential projection energy.
struct ProfileScorer {
    cx: f64,
    cy: f64,
    shift_h: i64,
    shift_v: i64,
    prof_h: Vec<u32>,
    prof_v: Vec<u32>,
}

impl ProfileScorer {
    fn new(dw: usize, dh: usize) -> Self {
        let max_tan = SEARCH_MAX_DEG.to_radians().tan();
        let shift_h = ((dw as f64 * 0.5) * max_tan).ceil() as i64 + 2;
        let shift_v = ((dh as f64 * 0.5) * max_tan).ceil() as i64 + 2;
        let len_h = (dh as i64 + 2 * shift_h + 2).max(2) as usize;
        let len_v = (dw as i64 + 2 * shift_v + 2).max(2) as usize;
        Self { cx: dw as f64 * 0.5, cy: dh as f64 * 0.5, shift_h, shift_v, prof_h: vec![0; len_h], prof_v: vec![0; len_v] }
    }

    fn score(&mut self, ink: &[(f64, f64)], phi_deg: f64) -> f64 {
        self.prof_h.fill(0);
        self.prof_v.fill(0);
        let slope = phi_deg.to_radians().tan();
        for &(x, y) in ink {
            let rh = (y - (x - self.cx) * slope).round() as i64 + self.shift_h;
            if let Ok(idx) = usize::try_from(rh)
                && let Some(slot) = self.prof_h.get_mut(idx)
            {
                *slot = slot.saturating_add(1);
            }
            let rv = (x + (y - self.cy) * slope).round() as i64 + self.shift_v;
            if let Ok(idx) = usize::try_from(rv)
                && let Some(slot) = self.prof_v.get_mut(idx)
            {
                *slot = slot.saturating_add(1);
            }
        }
        diff_energy(&self.prof_h) + diff_energy(&self.prof_v)
    }
}

/// Differential projection energy `Σ (p[i+1] − p[i])²`.
fn diff_energy(profile: &[u32]) -> f64 {
    let mut sum = 0.0f64;
    for pair in profile.windows(2) {
        let d = f64::from(pair[1]) - f64::from(pair[0]);
        sum += d * d;
    }
    sum
}

/// Estimate the paper background tone (85th percentile per channel across the interior, clamped
/// to at least [`MIN_PAPER_FILL`]) so exposed rotation corners blend into light grey or yellowed
/// scans without leaving dark triangles.
fn estimate_paper_fill(data: &[u8], components: usize, w: usize, h: usize, bilevel: bool) -> [u8; 3] {
    if bilevel {
        return [255; 3];
    }
    let step = (w.max(h) / 100).max(1);
    let mut hists = [[0u64; 256]; 3];
    let mut count = 0u64;
    let row_stride = w.saturating_mul(components);
    let mut y = step / 2;
    while y < h {
        if let Some(row) = data.get(y * row_stride..(y + 1) * row_stride) {
            let mut x = step / 2;
            while x < w {
                let off = x * components;
                if let Some(px) = row.get(off..off + components) {
                    for (c, &v) in px.iter().enumerate() {
                        hists[c][usize::from(v)] += 1;
                    }
                    count += 1;
                }
                x += step;
            }
        }
        y += step;
    }
    if count == 0 {
        return [255; 3];
    }
    let target = (count * 85) / 100;
    let mut fill = [255u8; 3];
    for c in 0..components.min(3) {
        let mut acc = 0u64;
        for (v, &n) in hists[c].iter().enumerate() {
            acc += n;
            if acc >= target {
                fill[c] = (v as u8).max(MIN_PAPER_FILL);
                break;
            }
        }
    }
    fill
}

struct RotateGrid {
    w: usize,
    h: usize,
    components: usize,
    row_stride: usize,
    cx: f64,
    cy: f64,
    shift_x: f64,
    shift_y: f64,
    cos: f64,
    sin: f64,
    fill: [u8; 3],
}

enum RotateError {
    Invalid,
    OutOfMemory,
}

/// Rotate `data` by `−angle_deg` around its centre and translate by `shift` so all ink stays
/// within bounds (inverse map subtracts `shift` and rotates clockwise by `+angle_deg`).
#[allow(clippy::too_many_arguments)]
fn rotate_samples(
    data: &[u8],
    components: usize,
    w: usize,
    h: usize,
    angle_deg: f64,
    shift: (f64, f64),
    bilevel: bool,
    fill: [u8; 3],
) -> Result<Vec<u8>, RotateError> {
    let total = w.checked_mul(h).and_then(|n| n.checked_mul(components)).ok_or(RotateError::Invalid)?;
    if data.len() != total || w == 0 || h == 0 {
        return Err(RotateError::Invalid);
    }
    let phi = angle_deg.to_radians();
    let grid = RotateGrid {
        w,
        h,
        components,
        row_stride: w * components,
        cx: (w - 1) as f64 * 0.5,
        cy: (h - 1) as f64 * 0.5,
        shift_x: shift.0,
        shift_y: shift.1,
        cos: phi.cos(),
        sin: phi.sin(),
        fill,
    };
    let mut out = Vec::new();
    out.try_reserve_exact(total).map_err(|_| RotateError::OutOfMemory)?;
    out.resize(total, 255u8);

    if bilevel {
        rotate_nearest(data, &mut out, &grid);
    } else {
        rotate_bilinear(data, &mut out, &grid);
    }
    Ok(out)
}

fn rotate_nearest(data: &[u8], out: &mut [u8], g: &RotateGrid) {
    let (wi, hi) = (g.w as i64, g.h as i64);
    let dx0 = -g.shift_x - g.cx;
    for (y, dst_row) in out.chunks_exact_mut(g.w).enumerate() {
        let dy = y as f64 - g.shift_y - g.cy;
        let mut sx = g.cx + g.cos * dx0 - g.sin * dy;
        let mut sy = g.cy + g.sin * dx0 + g.cos * dy;
        for dst in dst_row.iter_mut() {
            let xi = sx.round() as i64;
            let yi = sy.round() as i64;
            if xi >= 0 && yi >= 0 && xi < wi && yi < hi {
                if let Some(&v) = data.get(yi as usize * g.w + xi as usize) {
                    *dst = v;
                }
            } else {
                *dst = 255;
            }
            sx += g.cos;
            sy += g.sin;
        }
    }
}

fn rotate_bilinear(data: &[u8], out: &mut [u8], g: &RotateGrid) {
    let max_x = (g.w - 1) as f64;
    let max_y = (g.h - 1) as f64;
    let dx0 = -g.shift_x - g.cx;
    for (y, dst_row) in out.chunks_exact_mut(g.row_stride).enumerate() {
        let dy = y as f64 - g.shift_y - g.cy;
        let mut sx = g.cx + g.cos * dx0 - g.sin * dy;
        let mut sy = g.cy + g.sin * dx0 + g.cos * dy;
        for dst in dst_row.chunks_exact_mut(g.components) {
            if sx >= 0.0 && sy >= 0.0 && sx < max_x && sy < max_y {
                let x0 = sx as usize;
                let y0 = sy as usize;
                let fx = (sx - x0 as f64) as f32;
                let fy = (sy - y0 as f64) as f32;
                let w00 = (1.0 - fx) * (1.0 - fy);
                let w10 = fx * (1.0 - fy);
                let w01 = (1.0 - fx) * fy;
                let w11 = fx * fy;
                let off0 = y0 * g.row_stride + x0 * g.components;
                let off1 = off0 + g.row_stride;
                if let (Some(r0), Some(r1)) = (data.get(off0..off0 + 2 * g.components), data.get(off1..off1 + 2 * g.components)) {
                    for c in 0..g.components {
                        let v = f32::from(r0[c]) * w00
                            + f32::from(r0[g.components + c]) * w10
                            + f32::from(r1[c]) * w01
                            + f32::from(r1[g.components + c]) * w11;
                        dst[c] = v.round().clamp(0.0, 255.0) as u8;
                    }
                }
            } else {
                sample_border(data, dst, g, sx, sy);
            }
            sx += g.cos;
            sy += g.sin;
        }
    }
}

/// Bilinear sample near or outside the image border, blending with `g.fill` for out-of-bounds taps.
fn sample_border(data: &[u8], dst: &mut [u8], g: &RotateGrid, sx: f64, sy: f64) {
    let x0 = sx.floor() as i64;
    let y0 = sy.floor() as i64;
    let (wi, hi) = (g.w as i64, g.h as i64);
    if x0 + 1 < 0 || y0 + 1 < 0 || x0 >= wi || y0 >= hi {
        for (c, out) in dst.iter_mut().enumerate() {
            *out = g.fill[c];
        }
        return;
    }
    let fx = (sx - x0 as f64) as f32;
    let fy = (sy - y0 as f64) as f32;
    let weights = [(x0, y0, (1.0 - fx) * (1.0 - fy)), (x0 + 1, y0, fx * (1.0 - fy)), (x0, y0 + 1, (1.0 - fx) * fy), (x0 + 1, y0 + 1, fx * fy)];
    let mut acc = [0.0f32; 3];
    for (xi, yi, wt) in weights {
        if xi >= 0 && yi >= 0 && xi < wi && yi < hi {
            let off = yi as usize * g.row_stride + xi as usize * g.components;
            if let Some(px) = data.get(off..off + g.components) {
                for c in 0..g.components {
                    acc[c] += f32::from(px[c]) * wt;
                }
                continue;
            }
        }
        for (slot, &f) in acc.iter_mut().zip(g.fill.iter()).take(g.components) {
            *slot += f32::from(f) * wt;
        }
    }
    for (c, out) in dst.iter_mut().enumerate() {
        *out = acc[c].round().clamp(0.0, 255.0) as u8;
    }
}
