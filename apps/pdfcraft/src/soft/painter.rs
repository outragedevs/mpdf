//! Puts the composer's frames in a window on Windows, one rectangle per frame.
//!
//! [`Composer`] draws a frame into a buffer of the window's pixels and names the one rectangle to
//! hand over. The buffer here is softbuffer's GDI bitmap, which Windows keeps between frames, so a
//! frame redraws what changed and copies that rectangle to the window: Remote Desktop then encodes
//! and sends that rectangle, not the window. The vendored softbuffer returns errors where upstream
//! panics, validates only what it copied, and can copy the kept pixels again (`present_kept`).

use std::num::NonZeroU32;
use std::sync::Arc;

use egui::TexturesDelta;
use egui::epaint::ClippedShape;
use winit::window::Window;

use super::compose::{Composer, FrameInput, ScrollPresent, to_color_image};
use super::fault::{Fault, Schedule};
use super::loop_rules::flushed;
use super::raster::PixelRect;
use super::stats::Painted;

type Surface = softbuffer::Surface<Arc<Window>, Arc<Window>>;

pub(crate) struct Painter {
    surface: Surface,
    /// The size the surface was last given; (0, 0) before the first.
    size: (u32, u32),
    /// The surface presented a frame since it was made or resized, so its pixels are the window's
    /// picture and can be presented again.
    kept: bool,
    composer: Composer,
    /// The fault this painter has on purpose, and how far it got.
    faults: Schedule,
    /// A frame's rectangle that softbuffer can't take was reported in the log.
    warned_refused: bool,
}

impl Painter {
    pub(crate) fn new(window: &Arc<Window>) -> Result<Self, String> {
        Ok(Self {
            surface: surface(window)?,
            size: (0, 0),
            kept: false,
            composer: Composer::default(),
            faults: Schedule::default(),
            warned_refused: false,
        })
    }

    /// The painter has `fault` on purpose, to try the recovery from it.
    pub(crate) fn with_fault(mut self, fault: Fault) -> Self {
        self.faults = Schedule::new(fault);
        self
    }

    /// Sizes the surface to the window and reaches its pixels once, without presenting anything,
    /// so a window that can't be drawn this way (no device context, no bitmap for its pixels)
    /// shows before the app starts in it, while another renderer can still be chosen.
    pub(crate) fn probe(&mut self, window: &Window) -> Result<(), String> {
        if self.faults.probe_fails() {
            return Err(format!("{}=probe made the probe fail", super::fault::VAR));
        }
        let size = window.inner_size();
        // A window with no pixels yet still needs a surface to show anything: probe with one pixel.
        let width = NonZeroU32::new(size.width).unwrap_or(NonZeroU32::MIN);
        let height = NonZeroU32::new(size.height).unwrap_or(NonZeroU32::MIN);
        self.resize(width, height)?;
        // Borrowed and let go at once: nothing is drawn or presented yet.
        self.surface.buffer_mut().map(|_buffer| ()).map_err(|e| format!("the window's pixels can't be reached: {e}"))
    }

    /// A new softbuffer context and surface on the same window, after presenting failed. The
    /// textures stay; the next frame is drawn and presented whole.
    pub(crate) fn recreate(&mut self, window: &Arc<Window>) -> Result<(), String> {
        self.surface = surface(window)?;
        self.size = (0, 0);
        self.kept = false;
        self.composer.invalidate();
        Ok(())
    }

    /// Whether `shapes` look the same as the last frame's. See [`Composer::unchanged`].
    pub(crate) fn unchanged(&mut self, shapes: &mut [ClippedShape], pixels_per_point: f32, textures: &TexturesDelta, feathering: f32) -> bool {
        self.composer.unchanged(shapes, pixels_per_point, textures, feathering)
    }

    /// What the window shows is not to be relied on: the next frame is drawn and presented whole.
    pub(crate) fn invalidate(&mut self) {
        self.composer.invalidate();
    }

    /// Release the surface's kept pixel bitmap and invalidate composer state while the window is
    /// minimized or occluded. The next visible paint recreates the bitmap at the window's size and
    /// draws the whole frame.
    pub(crate) fn release_buffer(&mut self) {
        self.surface.release_buffer();
        self.size = (0, 0);
        self.kept = false;
        self.composer.invalidate();
    }

    /// Windows asked for `rect` of the window again. See [`Composer::expose`].
    pub(crate) fn expose(&mut self, rect: PixelRect) {
        self.composer.expose(rect);
    }

    /// Whether part of the window was asked for again since the last frame: a frame that looks
    /// like the last one is still painted, to present it.
    pub(crate) fn has_exposed(&self) -> bool {
        self.composer.has_exposed()
    }

    /// Whether the next frame must be drawn whole, so it can't be skipped even if it looks like
    /// the last one: the composer says so for the window's size, or the surface holds no
    /// presented picture (it is new, was resized, or never presented).
    pub(crate) fn needs_whole(&self, window: &Window) -> bool {
        let size = window.inner_size();
        self.composer.needs_whole((size.width, size.height)) || (size.width > 0 && size.height > 0 && !self.kept)
    }

    /// A frame that isn't painted still takes in its texture changes, so the textures stay those
    /// egui knows of and none of its changes is dropped unseen.
    pub(crate) fn skip(&mut self, textures: &mut TexturesDelta) {
        self.composer.take_in(textures, |_| ());
    }

    /// Windows asked for `rect` of the window and nothing in it changed: copies it from the pixels
    /// presented last. Returns `Ok(true)` when pixels were copied and flushed to the window, or
    /// `Ok(false)` when `rect` was empty or the surface has no presented picture yet (the area is
    /// then owed by the next frame, which [`Self::needs_whole`] says must be drawn whole). If
    /// copying fails the next frame is drawn and presented whole.
    pub(crate) fn present_kept(&mut self, rect: PixelRect) -> Result<bool, String> {
        let Some(damage) = present_rect(rect) else { return Ok(false) };
        if !self.kept {
            self.composer.expose(rect);
            return Ok(false);
        }
        let copied = self.surface.present_kept(&[damage]).map_err(|e| e.to_string());
        flushed(copied, flush_gdi).map(|()| true).map_err(|e| {
            self.composer.present_failed();
            self.composer.expose(rect);
            format!("the window's kept pixels couldn't be shown again: {e}")
        })
    }

    /// Draws `frame` and presents the one rectangle that changed, or nothing. `screenshot` asks
    /// for the whole window's pixels as well. The texture changes are taken in whatever happens,
    /// but for the panic `PDFCRAFT_SOFTWARE_FAULT=panic` asks for. If presenting fails, the next
    /// frame is drawn whole and the error is returned.
    pub(crate) fn paint(
        &mut self,
        window: &Window,
        frame: &FrameInput<'_>,
        textures: &mut TexturesDelta,
        screenshot: bool,
    ) -> Result<(Painted, Option<egui::ColorImage>), String> {
        if self.faults.panics() {
            fail_on_purpose();
        }
        let size = window.inner_size();
        // A minimized window has no pixels.
        let (Some(width), Some(height)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else {
            self.skip(textures);
            return Ok((Painted::default(), None));
        };
        if let Err(e) = self.resize(width, height) {
            self.skip(textures);
            return Err(e);
        }
        let pixels_size = (usize::try_from(width.get()).unwrap_or(usize::MAX), usize::try_from(height.get()).unwrap_or(usize::MAX));
        let Self { surface, composer, kept, faults, warned_refused, .. } = self;
        let (result, presented) = composer.take_in(textures, |composer| {
            let mut buffer = match surface.buffer_mut() {
                Ok(buffer) => buffer,
                Err(e) => {
                    // Nothing was drawn, but don't rely on what the window shows either.
                    composer.present_failed();
                    return (Err(format!("the window's pixels can't be reached: {e}")), false);
                }
            };
            // A buffer the system did not keep (new, resized, or never presented) is drawn whole.
            let kept_buffer = buffer.age() != 0;
            let composed = composer.compose(&mut buffer, pixels_size, kept_buffer, frame);
            let image = screenshot.then(|| to_color_image(&buffer, pixels_size));
            let mut painted = composed.painted;
            let damage = match hand_over(&composed.present) {
                HandOver::Nothing => {
                    painted.presented = 0;
                    return (Ok((painted, image)), false);
                }
                HandOver::Refused(rect) => {
                    // The composer counts the rectangle as shown: have the next frame draw and
                    // present whole, so the area isn't left stale.
                    if !core::mem::replace(warned_refused, true) {
                        log::warn!("the frame's rectangle {rect:?} can't be handed to the window; the next frame is presented whole");
                    }
                    composer.present_failed();
                    painted.presented = 0;
                    return (Ok((painted, image)), false);
                }
                HandOver::Present(damage) => damage,
            };
            let presented = if faults.present_fails() {
                Err(format!("{}: presenting failed on purpose", super::fault::VAR))
            } else {
                let copied = match composed.scroll.as_ref().and_then(scroll_hand_over) {
                    // The window moves its own pixels and only the rest is copied; what was
                    // copied is what reached the window.
                    Some((scroll, copy)) => buffer.present_with_scroll(scroll, &copy).map(|scrolled| match scrolled {
                        softbuffer::Scrolled::InWindow { copied } => {
                            painted.presented = copied;
                            painted.moved = u64::from(scroll.moved.width.get()) * u64::from(scroll.moved.height.get());
                        }
                        softbuffer::Scrolled::Copied { copied } => painted.presented = copied,
                    }),
                    None => buffer.present_with_damage(&damage),
                };
                flushed(copied.map_err(|e| e.to_string()), flush_gdi).map_err(|e| format!("the window couldn't be updated: {e}"))
            };
            match presented {
                Ok(()) => (Ok((painted, image)), true),
                Err(e) => {
                    // Nothing reached the window: the next frame draws whole and owes what this
                    // one should have shown.
                    composer.present_failed();
                    (Err(e), false)
                }
            }
        });
        if presented {
            *kept = true;
        }
        result
    }

    fn resize(&mut self, width: NonZeroU32, height: NonZeroU32) -> Result<(), String> {
        if self.size != (width.get(), height.get()) {
            // The old size is no longer the surface's, whether or not the new one is taken.
            self.size = (0, 0);
            self.kept = false;
            self.surface.resize(width, height).map_err(|e| format!("the window's {width}×{height} pixels couldn't be allocated: {e}"))?;
            self.size = (width.get(), height.get());
        }
        Ok(())
    }
}

/// Carries out the GDI calls this thread has queued, the copies to the window among them, and
/// says whether any failed. A copy GDI batched has reported success without running; until it
/// runs, the next frame must not write the pixels it reads.
fn flush_gdi() -> Result<(), String> {
    winsafe::GdiFlush().map_err(|e| format!("a queued copy to the window failed: {e}"))
}

fn surface(window: &Arc<Window>) -> Result<Surface, String> {
    let context = softbuffer::Context::new(Arc::clone(window)).map_err(|e| format!("no drawing context for the window: {e}"))?;
    softbuffer::Surface::new(&context, Arc::clone(window)).map_err(|e| format!("no drawing surface for the window: {e}"))
}

/// The panic `PDFCRAFT_SOFTWARE_FAULT=panic` asks for, to try that a panic while painting is
/// caught and recovered from like a failed present.
#[expect(clippy::panic, reason = "a panic on purpose, asked for by PDFCRAFT_SOFTWARE_FAULT=panic to test the recovery")]
fn fail_on_purpose() {
    panic!("{}=panic: the painter panics on purpose", super::fault::VAR);
}

/// What a frame hands to the window.
#[derive(Debug)]
enum HandOver {
    /// Nothing changed: the window keeps its picture.
    Nothing,
    /// These disjoint rectangles of the buffer.
    Present(Vec<softbuffer::Rect>),
    /// The composer named a rectangle softbuffer can't take (empty, or starting outside the
    /// window); it never should.
    Refused(PixelRect),
}

/// What to hand to the window for the composer's `present`.
fn hand_over(present: &[PixelRect]) -> HandOver {
    if present.is_empty() {
        return HandOver::Nothing;
    }
    let mut out = Vec::with_capacity(present.len());
    for &rect in present {
        match present_rect(rect) {
            Some(rect) => out.push(rect),
            None => return HandOver::Refused(rect),
        }
    }
    HandOver::Present(out)
}

/// The composer's `ScrollPresent` as softbuffer's move and the rectangles to copy besides, or
/// `None` (the frame's one `present` rectangle is copied instead) when any of it can't be
/// handed over: never when the composer is right, so `None` costs only the copy it would spare.
/// Rectangles to copy that are empty are left out; they hold no pixels.
fn scroll_hand_over(scroll: &ScrollPresent) -> Option<(softbuffer::Scroll, Vec<softbuffer::Rect>)> {
    let copy = scroll.copy.iter().filter(|rect| !rect.is_empty()).map(|rect| present_rect(*rect)).collect::<Option<Vec<_>>>()?;
    let moves = softbuffer::Scroll { area: present_rect(scroll.area)?, moved: present_rect(scroll.moved)?, dx: scroll.dx, dy: scroll.dy };
    Some((moves, copy))
}

/// `rect` as softbuffer's rectangle; `None` when it is empty or starts left of or above the
/// window.
fn present_rect(rect: PixelRect) -> Option<softbuffer::Rect> {
    Some(softbuffer::Rect {
        x: u32::try_from(rect.x0).ok()?,
        y: u32::try_from(rect.y0).ok()?,
        width: NonZeroU32::new(u32::try_from(rect.x1.checked_sub(rect.x0)?).ok()?)?,
        height: NonZeroU32::new(u32::try_from(rect.y1.checked_sub(rect.y0)?).ok()?)?,
    })
}

#[cfg(test)]
mod tests {
    use super::{HandOver, PixelRect, ScrollPresent, hand_over, present_rect, scroll_hand_over};

    #[test]
    fn a_scroll_is_handed_over_whole_or_not_at_all() {
        let scroll = ScrollPresent {
            area: PixelRect::new(0, 40, 800, 600),
            moved: PixelRect::new(0, 40, 800, 560),
            dx: 0,
            dy: -40,
            copy: vec![PixelRect::new(0, 560, 800, 600), PixelRect::new(5, 5, 5, 9)],
        };
        let (moves, copy) = scroll_hand_over(&scroll).expect("a scroll the composer named");
        assert_eq!((moves.area.y, moves.moved.height.get(), moves.dy), (40, 520, -40));
        assert_eq!(copy.iter().map(|r| (r.y, r.height.get())).collect::<Vec<_>>(), vec![(560, 40)], "the empty rectangle is left out");
        let outside = ScrollPresent { copy: vec![PixelRect::new(-4, 0, 8, 8)], ..scroll.clone() };
        assert!(scroll_hand_over(&outside).is_none(), "a rectangle starting outside the window");
        let empty = ScrollPresent { moved: PixelRect::new(0, 40, 0, 560), ..scroll };
        assert!(scroll_hand_over(&empty).is_none(), "nothing moved");
    }

    #[test]
    fn a_present_rectangle_is_refused_when_empty_or_negative() {
        assert!(present_rect(PixelRect::new(0, 0, 0, 5)).is_none());
        assert!(present_rect(PixelRect::new(-1, 0, 4, 5)).is_none());
        assert!(present_rect(PixelRect::new(4, 0, 2, 5)).is_none());
        assert_eq!(present_rect(PixelRect::new(2, 3, 12, 8)).map(|r| (r.x, r.y, r.width.get(), r.height.get())), Some((2, 3, 10, 5)));
    }

    #[test]
    fn a_rectangle_softbuffer_cannot_take_is_told_apart_from_nothing_to_present() {
        assert!(matches!(hand_over(&[]), HandOver::Nothing));
        let refused = PixelRect::new(-3, 0, 4, 5);
        assert!(matches!(hand_over(&[refused]), HandOver::Refused(r) if r == refused));
        assert!(matches!(hand_over(&[PixelRect::new(0, 0, 4, 5), refused]), HandOver::Refused(r) if r == refused));
        assert!(matches!(
            hand_over(&[PixelRect::new(0, 0, 4, 5), PixelRect::new(100, 100, 110, 112)]),
            HandOver::Present(rects) if rects.len() == 2 && (rects[0].x, rects[0].width.get()) == (0, 4) && (rects[1].x, rects[1].width.get()) == (100, 10)
        ));
    }
}
