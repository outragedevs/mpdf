//! A frame built on the last one is the frame drawn whole, pixel for pixel.
//!
//! Generated sequences of what happens to a window (resizes down to nothing, scale changes,
//! scrolling, a menu, a tooltip, typing, a blinking caret, a stray paint request, an edited image)
//! drive two composers: one keeps its buffer from frame to frame, as the painter does, and one
//! starts afresh for every frame with the same textures. After every frame the kept buffer and a
//! "screen" that only ever receives what a frame presents must both equal the fresh drawing.
//! Scrolling with the scroll region published is among the steps, so content tiles kept from
//! one frame to the next are held to the same standard.

use egui::TexturesDelta;
use proptest::collection::vec;
use proptest::prelude::*;

use super::tests::scene::{FrameData, Scene, Step};
use super::{Composed, Composer};
use crate::soft::damage::TILE;
use crate::soft::raster::PixelRect;

/// What the system leaves where it lost the window's picture.
const LOST: u32 = 0xDEAD_BEEF;

/// One window, its painter's buffer and what the screen shows of it.
struct Run {
    scene: Scene,
    /// The composer that builds every frame on the last one.
    incremental: Composer,
    /// Its buffer, as the system keeps it between frames.
    buffer: Vec<u32>,
    /// What the window shows: only what a frame presents reaches it.
    screen: Vec<u32>,
    /// Whether `buffer` still holds the last frame (not after a resize).
    kept: bool,
    /// Every texture change taken in so far, in order, for the fresh composers.
    history: Vec<TexturesDelta>,
    /// The state of the garbage a new buffer starts with.
    noise: u32,
    /// Frames whose pixels moved so far: every other one the screen moves its own pixels
    /// (`ScrollPresent`), the others copy them, as when the window can't move them.
    scrolled: usize,
}

/// What one frame gave.
struct Frame {
    composed: Composed,
    /// The kept buffer after the frame.
    buffer: Vec<u32>,
    /// The screen after the frame.
    screen: Vec<u32>,
    /// The same frame drawn whole by a fresh composer into a zeroed buffer.
    full: Vec<u32>,
    width: usize,
}

impl Run {
    fn new(reduced_effects: bool) -> Self {
        Self::wide(reduced_effects, false)
    }

    /// The window of [`new`](Self::new), its list several windows wide when `wide`.
    fn wide(reduced_effects: bool, wide: bool) -> Self {
        let mut scene = Scene::new(320, 200);
        scene.focused = true;
        scene.reduced_effects = reduced_effects;
        scene.wide = wide;
        Self::of(scene)
    }

    fn of(scene: Scene) -> Self {
        let mut run = Self {
            scene,
            incremental: Composer::default(),
            buffer: Vec::new(),
            screen: Vec::new(),
            kept: false,
            history: Vec::new(),
            noise: 0x1234_5678,
            scrolled: 0,
        };
        run.reallocate();
        run
    }

    /// A new buffer and a new screen for the scene's size, both full of garbage, as after a resize.
    fn reallocate(&mut self) {
        let len = (self.scene.size.0 as usize) * (self.scene.size.1 as usize);
        self.buffer = self.garbage(len);
        self.screen = self.garbage(len);
        self.kept = false;
    }

    fn garbage(&mut self, len: usize) -> Vec<u32> {
        (0..len)
            .map(|_| {
                // xorshift32: anything but a picture.
                self.noise ^= self.noise << 13;
                self.noise ^= self.noise >> 17;
                self.noise ^= self.noise << 5;
                self.noise
            })
            .collect()
    }

    /// Lets `step` happen to the window and composes the frame that follows, if the window has pixels.
    fn step(&mut self, step: &Step) -> Option<Frame> {
        match step {
            Step::Resize(..) => {
                let frame = self.scene.step(step);
                self.reallocate();
                return frame.map(|frame| self.frame(frame));
            }
            Step::Expose(rect) => {
                // A stray paint request: the system lost what the window showed there.
                let (width, height) = (self.scene.size.0 as i32, self.scene.size.1 as i32);
                let lost = rect.intersect(PixelRect::new(0, 0, width, height));
                for y in lost.y0..lost.y1.max(lost.y0) {
                    for x in lost.x0..lost.x1.max(lost.x0) {
                        if let Some(pixel) = self.screen.get_mut((y * width + x) as usize) {
                            *pixel = LOST;
                        }
                    }
                }
                self.incremental.expose(*rect);
            }
            _ => {}
        }
        self.scene.step(step).map(|frame| self.frame(frame))
    }

    fn frame(&mut self, mut frame: FrameData) -> Frame {
        let delta = frame.textures.clone();
        let composed = frame.compose(&mut self.incremental, &mut self.buffer, self.kept);
        self.kept = true;
        let width = frame.size.0;
        let copy_moved = composed.scroll.is_some() && {
            self.scrolled += 1;
            self.scrolled.is_multiple_of(2)
        };
        super::tests::show(&mut self.screen, &self.buffer, width, &composed, copy_moved);

        let mut fresh = Composer::default();
        for earlier in &self.history {
            fresh.take_in(&mut earlier.clone(), |_| ());
        }
        frame.textures = delta.clone();
        let mut full = frame.buffer();
        frame.compose(&mut fresh, &mut full, true);
        self.history.push(delta);
        Frame { composed, buffer: self.buffer.clone(), screen: self.screen.clone(), full, width }
    }
}

impl Drop for Run {
    /// The history's copies were taken in by composers; egui checks that no change is dropped unseen.
    fn drop(&mut self) {
        for delta in &mut self.history {
            delta.clear();
        }
    }
}

/// The first pixel where `got` differs from `want`: (x, y, got, want).
fn first_difference(got: &[u32], want: &[u32], width: usize) -> Option<(usize, usize, u32, u32)> {
    if got.len() != want.len() {
        return Some((usize::MAX, usize::MAX, got.len() as u32, want.len() as u32));
    }
    got.iter().zip(want).position(|(a, b)| a != b).map(|at| (at % width.max(1), at / width.max(1), got[at], want[at]))
}

/// Runs `steps` from a fresh window and fails at the first frame whose kept buffer or screen is
/// not the full repaint. Returns every frame's result.
fn check(steps: &[Step], reduced_effects: bool) -> Result<Vec<Option<Composed>>, String> {
    check_run(Run::new(reduced_effects), steps)
}

/// Where the list sits and what is drawn under it alone (`Scene::list_inset`,
/// `Scene::view_backdrop`).
#[derive(Clone, Copy, Debug, Default)]
struct Placement {
    inset: (f32, f32),
    view_backdrop: bool,
}

/// [`check`] on a window whose list is several windows wide when `wide`, with a stationary fill
/// behind everything when `backdrop`, the list moved by `placement.inset` points and, when asked,
/// a stationary fill under it painted with its own clip.
fn check_placed(steps: &[Step], reduced_effects: bool, wide: bool, backdrop: bool, placement: Placement) -> Result<Vec<Option<Composed>>, String> {
    let mut run = Run::wide(reduced_effects, wide);
    run.scene.backdrop = backdrop;
    run.scene.list_inset = egui::vec2(placement.inset.0, placement.inset.1);
    run.scene.view_backdrop = placement.view_backdrop;
    check_run(run, steps)
}

fn check_run(mut run: Run, steps: &[Step]) -> Result<Vec<Option<Composed>>, String> {
    let (reduced_effects, wide) = (run.scene.reduced_effects, run.scene.wide);
    let mut composed = Vec::new();
    for (at, step) in steps.iter().enumerate() {
        let Some(frame) = run.step(step) else {
            composed.push(None);
            continue;
        };
        if let Some(diff) = first_difference(&frame.buffer, &frame.full, frame.width) {
            return Err(format!(
                "buffer after step {at} {step:?} (reduced effects {reduced_effects}, wide {wide}): (x, y, got, want) {diff:x?}, {:?}",
                frame.composed
            ));
        }
        if let Some(diff) = first_difference(&frame.screen, &frame.full, frame.width) {
            return Err(format!(
                "screen after step {at} {step:?} (reduced effects {reduced_effects}, wide {wide}): (x, y, got, want) {diff:x?}, {:?}",
                frame.composed
            ));
        }
        composed.push(Some(frame.composed));
    }
    Ok(composed)
}

/// One side of a window, weighted towards nothing and a single pixel.
fn side(max: u32) -> impl Strategy<Value = u32> {
    prop_oneof![1 => Just(0_u32), 1 => Just(1_u32), 4 => 2..=max]
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        2 => (side(400), side(300)).prop_map(|(width, height)| Step::Resize(width, height)),
        1 => prop::sample::select(vec![1.0_f32, 1.25, 1.5, 2.0]).prop_map(Step::Scale),
        2 => (-60.0_f32..60.0).prop_map(Step::Scroll),
        4 => prop_oneof![3 => -8.0_f32..8.0, 1 => -300.0_f32..300.0].prop_map(Step::ScrollShifted),
        3 => prop_oneof![3 => -8.0_f32..8.0, 1 => -400.0_f32..400.0].prop_map(Step::ScrollShiftedAcross),
        1 => Just(Step::ToggleMenu),
        2 => (0.0_f32..400.0, 0.0_f32..300.0).prop_map(|(x, y)| Step::Hover(x, y)),
        1 => Just(Step::HoverButton),
        2 => prop::sample::select(vec!['a', 'm', 'Z', ' ', '7', 'ä', '€']).prop_map(Step::Type),
        3 => (0_u32..1500).prop_map(Step::Tick),
        2 => (0_i32..400, 0_i32..300, 1_i32..200, 1_i32..150).prop_map(|(x, y, w, h)| Step::Expose(PixelRect::new(x, y, x + w, y + h))),
        1 => Just(Step::TextureEdit),
        1 => Just(Step::Nothing),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })] // PROPTEST_CASES raises it
    #[test]
    fn an_incrementally_built_frame_is_the_full_repaint_bit_for_bit(
        steps in vec(step(), 1..40),
        wide in any::<bool>(),
        backdrop in any::<bool>(),
        inset in prop_oneof![1 => Just((0.0_f32, 0.0_f32)), 3 => (0.0_f32..70.0, 0.0_f32..70.0)],
        view_backdrop in any::<bool>(),
    ) {
        let placement = Placement { inset, view_backdrop };
        for reduced_effects in [true, false] {
            if let Err(message) = check_placed(&steps, reduced_effects, wide, backdrop, placement) {
                prop_assert!(false, "{}", message);
            }
        }
    }
}

fn whole(width: i32, height: i32) -> Vec<PixelRect> {
    vec![PixelRect::new(0, 0, width, height)]
}

#[test]
fn a_window_shrunk_to_nothing_and_back_is_painted_whole() {
    let steps = [Step::Resize(0, 0), Step::Resize(1, 1), Step::Resize(0, 0), Step::Resize(320, 200)];
    for reduced_effects in [true, false] {
        let composed = check(&steps, reduced_effects).unwrap_or_else(|message| panic!("{message}"));
        assert_eq!(composed[0], None, "a window without pixels is not drawn");
        assert_eq!(composed[1].as_ref().map(|c| c.present.clone()), Some(whole(1, 1)));
        assert_eq!(composed[2], None);
        assert_eq!(composed[3].as_ref().map(|c| c.present.clone()), Some(whole(320, 200)), "the reallocated buffer is drawn whole");
    }
}

#[test]
fn a_stray_paint_request_is_answered_from_the_kept_buffer() {
    let rect = PixelRect::new(30, 40, 90, 70);
    let steps = [Step::Nothing, Step::Nothing, Step::Expose(rect), Step::Nothing];
    let composed = check(&steps, true).unwrap_or_else(|message| panic!("{message}"));
    let Some(Some(answer)) = composed.get(2) else { panic!("the window has pixels") };
    assert_eq!(answer.redrawn, Vec::new(), "nothing changed, so nothing is drawn");
    assert_eq!(answer.present, vec![rect], "the lost part is presented from the kept buffer");
}

#[test]
fn a_scale_change_repaints_everything() {
    let steps = [Step::Scale(1.0), Step::Scale(1.25)];
    for reduced_effects in [true, false] {
        let composed = check(&steps, reduced_effects).unwrap_or_else(|message| panic!("{message}"));
        assert_eq!(composed[1].as_ref().map(|c| c.present.clone()), Some(whole(320, 200)));
    }
}

/// Every kind of step the property test generates changes the picture, so the test covers what
/// it claims to: the menu, typing, scrolling, an edited image, a tooltip and the caret's blink.
#[test]
fn every_generated_kind_of_step_changes_the_picture() {
    let redraws = |reduced_effects: bool, steps: &[Step]| {
        let mut run = Run::new(reduced_effects);
        run.step(&Step::Nothing);
        run.step(&Step::Nothing);
        let mut last = None;
        for step in steps {
            last = run.step(step).map(|frame| !frame.composed.redrawn.is_empty());
        }
        last
    };
    for step in [Step::Type('a'), Step::Scroll(30.0), Step::TextureEdit, Step::Scale(2.0), Step::Resize(200, 100)] {
        assert_eq!(redraws(true, core::slice::from_ref(&step)), Some(true), "{step:?}");
    }
    // A brand-new egui `Area` (menu) runs an invisible sizing pass on its first frame (which only
    // allocates its glyphs in the font atlas) and paints visibly on the next pass.
    assert_eq!(redraws(true, &[Step::ToggleMenu, Step::Nothing]), Some(true), "ToggleMenu");
    assert_eq!(redraws(true, &[Step::Nothing]), Some(false), "a frame where nothing happened");
    assert_eq!(redraws(true, &[Step::Tick(600)]), Some(false), "with reduced effects the caret does not blink");
    assert_eq!(redraws(false, &[Step::Tick(600)]), Some(true), "the caret blinks");

    // The tooltip goes through the same check as everything else: hovering the button, waiting
    // until the hover has settled and the tooltip shows (sizing pass on `Tick`, visible on the
    // following pass).
    let mut layout = Scene::new(320, 200);
    // Nothing composes this pass, so its texture changes are let go on purpose.
    layout.run(Vec::new()).textures.clear();
    let Some(button) = layout.button else { panic!("the scene shows a button") };
    let steps = [Step::Nothing, Step::HoverButton, Step::Nothing, Step::Nothing, Step::Tick(1500), Step::Nothing];
    for reduced_effects in [true, false] {
        let composed = check(&steps, reduced_effects).unwrap_or_else(|message| panic!("{message}"));
        if reduced_effects {
            let Some(Some(before)) = composed.get(3) else { panic!("the window has pixels") };
            assert_eq!(before.redrawn, Vec::new(), "the hovered button has settled");
        }
        let Some(Some(tooltip)) = composed.get(5) else { panic!("the window has pixels") };
        assert!(
            tooltip.redrawn.iter().any(|rect| rect.y1 as f32 > button.max.y + 8.0),
            "the tooltip shows below the button (reduced effects {reduced_effects}): {tooltip:?}"
        );
    }
}

/// A window whose list fills it from below its top controls, publishing its scroll region from
/// the first frame, as the page view does.
fn tall_scene() -> Scene {
    let mut scene = Scene::new(320, 600);
    scene.reduced_effects = true;
    scene.publishing = true;
    scene.list_height = 1000.0;
    scene.lines = 120;
    scene
}

/// What [`run_steps`] gave: the last frame's result and the window's width.
struct Steps {
    last: Composed,
    width: u32,
}

/// Runs `steps` on [`tall_scene`], checking every frame against the full repaint.
fn run_steps(steps: &[Step]) -> Steps {
    let scene = tall_scene();
    let width = scene.size.0;
    let composed = check_run(Run::of(scene), steps).unwrap_or_else(|message| panic!("{message}"));
    let Some(Some(last)) = composed.last().cloned() else { panic!("the window has pixels") };
    Steps { last, width }
}

#[test]
fn the_tall_scene_publishes_its_list_as_a_scroll_region() {
    let mut scene = tall_scene();
    let mut frame = scene.run(Vec::new());
    // Nothing composes these passes, so their texture changes are let go on purpose.
    frame.textures.clear();
    let Some(region) = frame.scroll else { panic!("the list is published") };
    assert!(region.rect.y1 - region.rect.y0 > 400, "{region:?}");
    assert_eq!(region.rect.y1, 600, "clipped to the window");
    let Some(mut next) = scene.step(&Step::ScrollShifted(-40.0)) else { panic!("the window has pixels") };
    next.textures.clear();
    let Some(moved) = next.scroll else { panic!("still published") };
    assert_eq!(moved.rect, region.rect);
    assert_eq!(moved.offset[1] - region.offset[1], 40, "the content moved up by 40 pixels");
    let Some(mut plain) = scene.step(&Step::Scroll(10.0)) else { panic!("the window has pixels") };
    plain.textures.clear();
    assert_eq!(plain.scroll, None, "a scroll the painter isn't told about publishes nothing");
}

#[test]
fn an_overlay_over_scrolling_pages_is_not_dragged_along() {
    use Step::{HoverButton, Nothing, ScrollShifted, ScrollShiftedAcross, Tick, ToggleMenu};
    // The tooltip shows below the button, over the list; then the list scrolls under it.
    let mut scene = tall_scene();
    scene.list_height = 1000.0;
    let steps = [Nothing, HoverButton, Nothing, Nothing, Tick(1500), Nothing, ScrollShifted(-10.0), ScrollShifted(-25.0), ScrollShifted(-7.0)];
    let composed = check_run(Run::of(scene), &steps).unwrap_or_else(|message| panic!("{message}"));
    let Some(Some(tooltip)) = composed.get(5) else { panic!("the window has pixels") };
    assert!(!tooltip.redrawn.is_empty(), "the tooltip shows");
    for (at, frame) in composed.iter().enumerate().skip(6) {
        let Some(frame) = frame else { panic!("the window has pixels") };
        assert!(!frame.redrawn.is_empty(), "the list moved at step {at}");
    }
    // A menu in the middle of the list, away from its edges, while the list scrolls under it
    // down, up and across.
    for wide in [false, true] {
        let mut scene = if wide { wide_scene() } else { tall_scene() };
        scene.menu_at = egui::pos2(60.0, 300.0);
        let steps = [
            Nothing,
            ToggleMenu,
            Nothing,
            ScrollShifted(-10.0),
            ScrollShifted(-25.0),
            ScrollShifted(17.0),
            ScrollShiftedAcross(-12.0),
            ScrollShiftedAcross(5.0),
        ];
        check_run(Run::of(scene), &steps).unwrap_or_else(|message| panic!("{message}"));
    }
}

#[test]
fn a_pure_scroll_redraws_only_the_strip_that_scrolled_in() {
    use Step::{Nothing, ScrollShifted};
    let c = run_steps(&[Nothing, ScrollShifted(-40.0)]);
    assert!(c.last.painted.pixels <= (40 + 2 * TILE as u64) * u64::from(c.width), "{:?}", c.last.painted); // strip plus tile rounding
    assert!(c.last.painted.shifted > 0, "{:?}", c.last.painted);
}

#[test]
fn a_stationary_backdrop_under_the_list_does_not_redraw_it_when_it_scrolls() {
    use Step::{Nothing, ScrollShifted, ScrollShiftedAcross};
    for wide in [false, true] {
        let mut scene = if wide { wide_scene() } else { tall_scene() };
        scene.backdrop = true;
        let (width, height) = scene.size;
        let steps = [Nothing, ScrollShifted(-40.0), ScrollShifted(23.0), ScrollShiftedAcross(-30.0)];
        let composed = check_run(Run::of(scene), &steps).unwrap_or_else(|message| panic!("{message}"));
        let Some(Some(down)) = composed.get(1) else { panic!("the window has pixels") };
        // The strip, tile rounding, and the column of tiles at the left edge the backdrop leaves
        // uncovered.
        let bound = (40 + 2 * TILE as u64) * u64::from(width) + TILE as u64 * u64::from(height);
        assert!(down.painted.pixels <= bound, "wide {wide}: {:?}", down.painted);
        assert!(down.painted.shifted > 0, "{:?}", down.painted);
    }
}

#[test]
fn a_backdrop_with_the_lists_own_clip_does_not_redraw_it_when_it_scrolls_wherever_it_sits() {
    use Step::{Nothing, ScrollShifted};
    for (x, y) in [(0.0, 0.0), (13.0, 7.0), (37.5, 21.25), (64.0, 64.0)] {
        for scale in [1.0, 1.25] {
            let mut scene = tall_scene();
            scene.view_backdrop = true;
            scene.floating_left = false;
            scene.list_inset = egui::vec2(x, y);
            let (width, height) = scene.size;
            let steps = [Step::Scale(scale), Nothing, ScrollShifted(-40.0), ScrollShifted(-3.0)];
            let composed = check_run(Run::of(scene), &steps).unwrap_or_else(|message| panic!("{message}"));
            for (at, by) in [(2, 40.0), (3, 3.0)] {
                let Some(Some(frame)) = composed.get(at) else { panic!("the window has pixels") };
                // The strip in pixels and a row of tiles on either side of it; the fill under the
                // list stays put, so the rest of the list is moved, not drawn.
                let strip = (by * scale).ceil() as u64 + 2 * TILE as u64;
                assert!(
                    frame.painted.pixels <= strip * u64::from(width) && frame.painted.pixels < u64::from(width) * u64::from(height) / 2,
                    "inset ({x}, {y}) at {scale}, {by} points: {:?}",
                    frame.painted
                );
                assert!(frame.painted.shifted > 0, "{:?}", frame.painted);
            }
        }
    }
}

/// [`tall_scene`], wider, with a list several windows wide, which scrolls across too.
fn wide_scene() -> Scene {
    let mut scene = tall_scene();
    scene.size.0 = 800;
    scene.wide = true;
    scene
}

#[test]
fn the_wide_scene_scrolls_across_and_publishes_it() {
    let mut scene = wide_scene();
    let mut frame = scene.run(Vec::new());
    frame.textures.clear();
    let Some(region) = frame.scroll else { panic!("the list is published") };
    let Some(mut next) = scene.step(&Step::ScrollShiftedAcross(-50.0)) else { panic!("the window has pixels") };
    next.textures.clear();
    let Some(moved) = next.scroll else { panic!("still published") };
    assert_eq!(moved.rect, region.rect);
    assert_eq!((moved.offset[0] - region.offset[0], moved.offset[1] - region.offset[1]), (50, 0), "the content moved left by 50 pixels");
}

#[test]
fn a_sideways_scroll_redraws_only_the_strip_that_scrolled_in() {
    use Step::{Nothing, ScrollShifted, ScrollShiftedAcross};
    let mut scene = wide_scene();
    let (width, height) = scene.size;
    let mut first = scene.run(Vec::new());
    first.textures.clear();
    let Some(region) = first.scroll else { panic!("the list is published") };
    let steps = [Nothing, ScrollShiftedAcross(-50.0), ScrollShiftedAcross(30.0), ScrollShifted(-20.0), ScrollShiftedAcross(-7.0)];
    let composed = check_run(Run::of(wide_scene()), &steps).unwrap_or_else(|message| panic!("{message}"));
    let Some(Some(across)) = composed.get(1) else { panic!("the window has pixels") };
    let region_height = u64::from(region.rect.y1.abs_diff(region.rect.y0));
    // The strip, a tile of rounding, the tiles at the far edge whose glyphs egui culls, and the
    // row of tiles under the scroll bar, which floats over the list.
    let bound = (50 + 3 * TILE as u64) * region_height + TILE as u64 * u64::from(width);
    assert!(across.painted.pixels <= bound, "{across:?}");
    assert!(bound < u64::from(width) * u64::from(height) / 2, "the bound is well below the window");
    assert!(across.painted.shifted > 0, "{:?}", across.painted);
}

#[test]
fn a_refused_shift_draws_the_whole_region_and_matches_the_full_repaint() {
    let mut run = Run::of(tall_scene());
    let Some(first) = run.step(&Step::Nothing) else { panic!("the window has pixels") };
    let Some(region) = run.scene.run(Vec::new()).scroll.map(|region| region.rect) else { panic!("the list is published") };
    assert_eq!(first_difference(&first.buffer, &first.full, first.width), None);
    run.incremental.refuse_shift = true;
    let Some(frame) = run.step(&Step::ScrollShifted(-40.0)) else { panic!("the window has pixels") };
    assert_eq!(first_difference(&frame.buffer, &frame.full, frame.width), None, "buffer: {:?}", frame.composed);
    assert_eq!(first_difference(&frame.screen, &frame.full, frame.width), None, "screen: {:?}", frame.composed);
    assert_eq!(frame.composed.painted.shifted, 0, "nothing moved");
    let drawn: u64 = frame.composed.redrawn.iter().map(|rect| crate::soft::damage::area(rect.intersect(region))).sum();
    assert_eq!(drawn, crate::soft::damage::area(region), "the whole region is drawn: {:?}", frame.composed);
    // Moves work again once they are not refused.
    run.incremental.refuse_shift = false;
    let Some(next) = run.step(&Step::ScrollShifted(-40.0)) else { panic!("the window has pixels") };
    assert_eq!(first_difference(&next.buffer, &next.full, next.width), None, "{:?}", next.composed);
    assert!(next.composed.painted.shifted > 0, "{:?}", next.composed);
}

#[test]
fn a_scroll_frame_is_handed_over_as_a_move_unless_the_window_lost_pixels_in_it() {
    let mut run = Run::of(tall_scene());
    run.step(&Step::Nothing);
    let Some(moved) = run.step(&Step::ScrollShifted(-40.0)) else { panic!("the window has pixels") };
    let Some(scroll) = &moved.composed.scroll else { panic!("a pure scroll moves the window's pixels: {:?}", moved.composed) };
    assert_eq!((scroll.dx, scroll.dy), (0, -40), "{scroll:?}");
    assert_eq!(first_difference(&moved.screen, &moved.full, moved.width), None, "screen: {:?}", moved.composed);

    // The window loses pixels in the list, and the next frame scrolls before answering that:
    // moving the window's pixels would carry the lost ones along, so everything is copied.
    let width = run.scene.size.0 as i32;
    let lost = PixelRect::new(20, 100, 200, 140);
    for y in lost.y0..lost.y1 {
        for x in lost.x0..lost.x1 {
            run.screen[(y * width + x) as usize] = LOST;
        }
    }
    run.incremental.expose(lost);
    run.scrolled = 0; // the next scroll frame would move the window's pixels
    let Some(frame) = run.step(&Step::ScrollShifted(-30.0)) else { panic!("the window has pixels") };
    assert!(frame.composed.painted.shifted > 0 && frame.composed.scroll.is_none(), "{:?}", frame.composed);
    assert_eq!(first_difference(&frame.screen, &frame.full, frame.width), None, "screen: {:?}", frame.composed);
}
