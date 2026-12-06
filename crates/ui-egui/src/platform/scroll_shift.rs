//! The page view's scroll region, told to the desktop app's CPU painter.
//!
//! While the CPU painter draws the window, the page view says each pass where its pages scroll on
//! screen and how far, in whole device pixels. Between two frames the painter can then move the
//! pixels already drawn by the difference and paint only what scrolled in, instead of painting
//! the whole region again.
//!
//! The scroll offset itself is left exactly as egui and the page view keep it, fractions
//! included, so slow motion (auto-scroll, a glide's tail, a touch pan) and egui's own momentum
//! move as with any other renderer. egui already places the scrolled content on the nearest
//! device pixel each pass ([`snap`]); what is published is measured from where the content was
//! actually placed ([`drawn`]), so it is exact by construction. Nothing is published with another
//! renderer, while more than one page view is on screen (split view), or when the content did
//! not land on a whole pixel: the painter then repaints as before.

/// Where the pages scroll on screen and how far, as published in one pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollShift {
    /// The page view's scroll region on screen, in points (the scroll bars float over it).
    pub viewport: egui::Rect,
    /// How far the content is scrolled, in device pixels: right and down are positive. The
    /// region's origin in pixels is `(viewport.min * pixels_per_point).round()` per axis, with
    /// `f32::round` (halves away from zero); `viewport` need not start on a whole pixel (134
    /// points at 1.25 pixels per point are 167.5 pixels, so the origin is pixel 168). A pixel at
    /// screen pixel `p` shows content pixel `p - origin + offset_px`. Two frames' offsets differ
    /// by exactly how far the content moved.
    pub offset_px: [i32; 2],
    /// Identifies the scrolled content's view, zoom and layout mode. When this changes between
    /// frames, the content was rescaled or replaced rather than rigidly scrolled, so the CPU
    /// painter compares tiles in place instead of shifting pixels from the previous layout.
    pub layout_key: u64,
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

/// Where the page view's own shapes start and end among the window's shapes.
///
/// The CPU painter moves only what the page view draws inside its scroll area with the pages.
/// Its clip alone does not say so: the page area's backdrop behind the scroll area, and the
/// scroll bars and edge shades over it, are drawn with the same clip whenever nothing sits above
/// the pages in their column, yet they stay put on screen. Treated as pages they moved with the
/// pages in the painter's eyes, and the whole view was drawn again every scroll frame. Between a
/// [`ContentMark::Start`] and a [`ContentMark::End`] egui keeps the scroll area's own shapes,
/// in the order they were painted, and they never share a mesh with what is outside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentMark {
    /// The page view's shapes start after this.
    Start,
    /// The page view's shapes end before this.
    End,
}

/// Puts `mark` among the shapes `ui` paints, as a paint callback no renderer draws: the CPU
/// painter reads it ([`content_mark`]) and the GPU renderers skip callbacks that are not theirs.
/// Only the CPU painter's passes paint one.
pub fn mark_content(ui: &egui::Ui, mark: ContentMark) {
    ui.painter().add(egui::Shape::Callback(egui::PaintCallback { rect: ui.clip_rect(), callback: std::sync::Arc::new(mark) }));
}

/// The mark `callback` carries, when it is one of [`mark_content`]'s.
pub fn content_mark(callback: &egui::PaintCallback) -> Option<ContentMark> {
    callback.callback.downcast_ref::<ContentMark>().copied()
}

/// At most this many floating rectangles are told in one pass; more are dropped, which leaves
/// what is drawn in them to be moved with the pages and drawn again where they float.
const MAX_FLOATING: usize = 8;

/// What this pass published with [`publish_floating`], and the pass it was written in.
#[derive(Clone, Debug)]
struct Floating {
    pass: u64,
    rects: Vec<egui::Rect>,
}

fn floating_key() -> egui::Id {
    egui::Id::unique("pdfcraft-page-scroll-floating")
}

/// Something drawn over the page view that stays where it is while the pages scroll, such as the
/// quick-action bar: `rect` in points, holding everything it draws. The painter draws what lies
/// wholly inside it where egui put it, instead of moving it with the pages and drawing it again
/// where it floats. Called during the pass.
pub fn publish_floating(ctx: &egui::Context, rect: egui::Rect) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        let mut rects = match d.get_temp::<Floating>(floating_key()) {
            Some(floating) if floating.pass == pass => floating.rects,
            _ => Vec::new(),
        };
        if rects.len() < MAX_FLOATING {
            rects.push(rect);
        }
        d.insert_temp(floating_key(), Floating { pass, rects });
    });
}

/// What the pass that just ended published with [`publish_floating`], once. Called between
/// passes.
pub fn take_floating(ctx: &egui::Context) -> Vec<egui::Rect> {
    let Some(last) = ctx.cumulative_pass_nr().checked_sub(1) else { return Vec::new() };
    let floating = ctx.data_mut(|d| {
        let floating = d.get_temp::<Floating>(floating_key());
        d.remove::<Floating>(floating_key());
        floating
    });
    floating.filter(|floating| floating.pass == last).map(|floating| floating.rects).unwrap_or_default()
}

/// `offset` points moved to the nearest whole device pixel at `pixels_per_point`, halves away
/// from zero: how egui places a scroll area's content. A scale that isn't a positive finite number
/// leaves the offset as it is.
pub fn snap(offset: f32, pixels_per_point: f32) -> f32 {
    if !(pixels_per_point.is_finite() && pixels_per_point > 0.0) {
        return offset;
    }
    (offset * pixels_per_point).round() / pixels_per_point
}

/// How far from a whole device pixel content may start and still count as on one. egui rounds the
/// content's position to a pixel and then to 1/32 point, which can leave it a few hundredths of a
/// pixel off at scales like 1.25.
const ON_PIXEL: f32 = 1.0 / 16.0;

/// The shift for content placed at `content_origin` (points) inside `viewport` (points) at
/// `pixels_per_point`, or `None` when the content doesn't start on a whole device pixel (the
/// painter can't move pixels by a fraction) or the numbers are out of range.
pub(crate) fn drawn(viewport: egui::Rect, content_origin: egui::Pos2, pixels_per_point: f32) -> Option<ScrollShift> {
    if !(pixels_per_point.is_finite() && pixels_per_point > 0.0) {
        return None;
    }
    let axis = |region: f32, content: f32| -> Option<i32> {
        let exact = content * pixels_per_point;
        let content_px = exact.round();
        if !exact.is_finite() || (exact - content_px).abs() > ON_PIXEL {
            return None;
        }
        let offset = (region * pixels_per_point).round() - content_px;
        // Only offsets an `i32` holds exactly; anything bigger is no real window.
        (offset.is_finite() && offset.abs() < 1.0e9).then_some(offset as i32)
    };
    let offset_px = [axis(viewport.min.x, content_origin.x)?, axis(viewport.min.y, content_origin.y)?];
    Some(ScrollShift { viewport, offset_px, layout_key: 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shift(y: i32) -> ScrollShift {
        ScrollShift { viewport: egui::Rect::from_min_size(egui::pos2(0.0, 40.0), egui::vec2(800.0, 600.0)), offset_px: [0, y], layout_key: 0 }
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
    fn floating_rectangles_are_taken_once_after_their_pass_and_capped() {
        let ctx = egui::Context::default();
        let rect = |x: f32| egui::Rect::from_min_size(egui::pos2(x, 0.0), egui::vec2(10.0, 10.0));
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for i in 0..12 {
                publish_floating(ui.ctx(), rect(i as f32));
            }
        });
        output.textures_delta.clear();
        assert_eq!(take_floating(&ctx), (0..MAX_FLOATING).map(|i| rect(i as f32)).collect::<Vec<_>>());
        assert_eq!(take_floating(&ctx), vec![], "taken once");
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| publish_floating(ui.ctx(), rect(1.0)));
        output.textures_delta.clear();
        pass(&ctx, &[]);
        assert_eq!(take_floating(&ctx), vec![], "not from an earlier pass");
    }

    #[test]
    fn a_bad_scale_leaves_the_offset() {
        for ppp in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert_eq!(snap(10.3, ppp), 10.3, "{ppp}");
        }
    }

    fn region() -> egui::Rect {
        egui::Rect::from_min_size(egui::pos2(0.0, 134.0), egui::vec2(800.0, 600.0))
    }

    #[test]
    fn the_offset_is_measured_from_where_the_content_was_placed() {
        // The region starts at pixel 167.5, counted as 168; the content at pixel 103.
        let s = drawn(region(), egui::pos2(0.0, 103.0 / 1.25), 1.25).expect("on a pixel");
        assert_eq!(s.offset_px, [0, 65]);
        assert_eq!(s.viewport, region());
        // egui's 1/32-point rounding after the pixel rounding still counts as on the pixel.
        let s = drawn(region(), egui::pos2(0.0, (103.0f32 / 1.25 * 32.0).round() / 32.0), 1.25).expect("on a pixel");
        assert_eq!(s.offset_px, [0, 65]);
    }

    #[test]
    fn content_off_the_pixel_grid_publishes_nothing() {
        // Half a pixel off (what a rubber band or an unrounded position would draw).
        assert_eq!(drawn(region(), egui::pos2(0.0, 103.5 / 1.25), 1.25), None);
        assert_eq!(drawn(region(), egui::pos2(0.3, 82.4), 1.25), None);
        for ppp in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert_eq!(drawn(region(), egui::pos2(0.0, 80.0), ppp), None, "{ppp}");
        }
        assert_eq!(drawn(region(), egui::pos2(0.0, 1.0e30), 1.0), None);
    }
}
