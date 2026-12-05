//! The page view's scroll region, told to the desktop app's CPU painter.
//!
//! While the CPU painter draws the window, the page view says each pass where its pages scroll on
//! screen and how far they are scrolled, in whole device pixels. Between two frames the painter
//! can then move the pixels already drawn by the difference and paint only what scrolled in,
//! instead of painting the whole region again.
//!
//! The offset is exact because, with the CPU painter, the page view keeps its scroll offset on
//! whole device pixels ([`snap`]): what egui draws and what is reported never differ by a
//! fraction of a pixel. Nothing is published with another renderer, or while more than one page
//! view is on screen (split view): the painter then repaints as before.

/// Where the pages scroll on screen and how far, as published in one pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollShift {
    /// The page view's scroll region on screen, in points (the scroll bars float over it).
    pub viewport: egui::Rect,
    /// How far the content is scrolled, in device pixels: right and down are positive. egui
    /// places the content on the pixel nearest to `viewport.min` minus this offset; `viewport`
    /// itself need not start on a whole pixel (134 points at 1.25 pixels per point are 167.5
    /// pixels), but the content's pixel phase against it stays the same from frame to frame, so
    /// two frames' offsets differ by exactly how far the pixels moved.
    pub offset_px: [i32; 2],
}

/// What this pass published so far.
#[derive(Clone, Copy, Debug)]
enum Slot {
    /// One page view published this shift.
    One(ScrollShift),
    /// More than one page view is on screen: nothing to tell.
    Many,
}

/// The slot and the pass it was written in, so a shift from an earlier pass is never taken.
#[derive(Clone, Copy, Debug)]
struct Published {
    pass: u64,
    slot: Slot,
}

fn key() -> egui::Id {
    egui::Id::unique("pdfcraft-page-scroll-shift")
}

/// The page view's region in this pass. Called during the pass; a second call in the same pass
/// (two page views on screen) withdraws the shift.
pub fn publish(ctx: &egui::Context, shift: ScrollShift) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        let slot = match d.get_temp::<Published>(key()) {
            Some(p) if p.pass == pass => Slot::Many,
            _ => Slot::One(shift),
        };
        d.insert_temp(key(), Published { pass, slot });
    });
}

/// The region the pass that just ended published, once: `None` when it published none, or when
/// more than one page view was on screen. Called between passes.
pub fn take(ctx: &egui::Context) -> Option<ScrollShift> {
    // egui counts a pass as done when it ends, so the pass that just ended is one behind.
    let last = ctx.cumulative_pass_nr().checked_sub(1)?;
    let published = ctx.data_mut(|d| {
        let published = d.get_temp::<Published>(key());
        d.remove::<Published>(key());
        published
    })?;
    match published.slot {
        Slot::One(shift) if published.pass == last => Some(shift),
        _ => None,
    }
}

/// `offset` points moved to the nearest whole device pixel at `pixels_per_point`. A scale that
/// isn't a positive finite number leaves the offset as it is.
pub fn snap(offset: f32, pixels_per_point: f32) -> f32 {
    if !(pixels_per_point.is_finite() && pixels_per_point > 0.0) {
        return offset;
    }
    (offset * pixels_per_point).round() / pixels_per_point
}

/// `points` in whole device pixels, rounded; out-of-range values saturate.
pub(crate) fn to_pixels(points: egui::Vec2, pixels_per_point: f32) -> [i32; 2] {
    // `as` saturates on overflow and maps NaN to zero, so this can't fail.
    [(points.x * pixels_per_point).round() as i32, (points.y * pixels_per_point).round() as i32]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shift(y: i32) -> ScrollShift {
        ScrollShift { viewport: egui::Rect::from_min_size(egui::pos2(0.0, 40.0), egui::vec2(800.0, 600.0)), offset_px: [0, y] }
    }

    fn pass(ctx: &egui::Context, publishing: &[ScrollShift]) {
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for s in publishing {
                publish(ui.ctx(), *s);
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn a_shift_is_taken_once_after_the_pass_that_published_it() {
        let ctx = egui::Context::default();
        pass(&ctx, &[shift(12)]);
        assert_eq!(take(&ctx), Some(shift(12)));
        assert_eq!(take(&ctx), None, "taken once");
    }

    #[test]
    fn a_shift_from_an_earlier_pass_is_not_taken() {
        let ctx = egui::Context::default();
        pass(&ctx, &[shift(12)]);
        pass(&ctx, &[]);
        assert_eq!(take(&ctx), None);
    }

    #[test]
    fn two_page_views_in_one_pass_publish_nothing() {
        let ctx = egui::Context::default();
        pass(&ctx, &[shift(1), shift(2)]);
        assert_eq!(take(&ctx), None);
        pass(&ctx, &[shift(3)]);
        assert_eq!(take(&ctx), Some(shift(3)), "one page view again");
    }

    #[test]
    fn a_bad_scale_leaves_the_offset() {
        for ppp in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert_eq!(snap(10.3, ppp), 10.3, "{ppp}");
        }
        assert_eq!(to_pixels(egui::vec2(f32::NAN, 1e30), 1.0), [0, i32::MAX]);
    }
}
