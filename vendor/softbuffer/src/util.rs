// Not needed on all platforms
#![allow(dead_code)]

use std::cmp;
use std::fmt;
use std::num::NonZeroU32;
use std::ops;

use crate::Rect;
use crate::Scroll;
use crate::SoftBufferError;

/// Takes a mutable reference to a container and a function deriving a
/// reference into it, and stores both, making it possible to get back the
/// reference to the container once the other reference is no longer needed.
///
/// This should be consistent with stacked borrow rules, and miri seems to
/// accept it at least in simple cases.
pub struct BorrowStack<'a, T: 'a + ?Sized, U: 'a + ?Sized> {
    container: *mut T,
    member: *mut U,
    _phantom: std::marker::PhantomData<&'a mut T>,
}

unsafe impl<'a, T: 'a + Send + ?Sized, U: 'a + Send + ?Sized> Send for BorrowStack<'a, T, U> {}

impl<'a, T: 'a + ?Sized, U: 'a + ?Sized> BorrowStack<'a, T, U> {
    pub fn new<F>(container: &'a mut T, f: F) -> Result<Self, SoftBufferError>
    where
        F: for<'b> FnOnce(&'b mut T) -> Result<&'b mut U, SoftBufferError>,
    {
        let container = container as *mut T;
        let member = f(unsafe { &mut *container })? as *mut U;
        Ok(Self {
            container,
            member,
            _phantom: std::marker::PhantomData,
        })
    }

    pub fn member(&self) -> &U {
        unsafe { &*self.member }
    }

    pub fn member_mut(&mut self) -> &mut U {
        unsafe { &mut *self.member }
    }

    pub fn into_container(self) -> &'a mut T {
        // SAFETY: Since we consume self and no longer reference member, this
        // mutable reference is unique.
        unsafe { &mut *self.container }
    }
}

impl<'a, T: 'a + ?Sized, U: 'a + ?Sized + fmt::Debug> fmt::Debug for BorrowStack<'a, T, U> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BorrowStack")
            .field("member", &self.member())
            .finish_non_exhaustive()
    }
}

/// Calculates the smallest `Rect` necessary to represent all damaged `Rect`s.
pub(crate) fn union_damage(damage: &[Rect]) -> Option<Rect> {
    struct Region {
        left: u32,
        top: u32,
        bottom: u32,
        right: u32,
    }

    let region = damage
        .iter()
        .map(|rect| Region {
            left: rect.x,
            top: rect.y,
            right: rect.x + rect.width.get(),
            bottom: rect.y + rect.height.get(),
        })
        .reduce(|mut prev, next| {
            prev.left = cmp::min(prev.left, next.left);
            prev.top = cmp::min(prev.top, next.top);
            prev.right = cmp::max(prev.right, next.right);
            prev.bottom = cmp::max(prev.bottom, next.bottom);
            prev
        })?;

    Some(Rect {
        x: region.left,
        y: region.top,
        width: NonZeroU32::new(region.right - region.left)
            .expect("`right` must always be bigger then `left`"),
        height: NonZeroU32::new(region.bottom - region.top)
            .expect("`bottom` must always be bigger then `top`"),
    })
}

/// PdfCraft patch: the part of `rect` that lies inside a buffer of `width` × `height` pixels,
/// or `None` when no pixel of it does.
///
/// The Win32 backend copies only this part to the window and validates only it, so a part of the
/// window the buffer does not cover is not marked as painted. The sums are taken in `u64`, so no
/// rectangle overflows, however large its coordinates.
pub(crate) fn clip_rect(rect: Rect, width: NonZeroU32, height: NonZeroU32) -> Option<Rect> {
    let right = (u64::from(rect.x) + u64::from(rect.width.get())).min(u64::from(width.get()));
    let bottom = (u64::from(rect.y) + u64::from(rect.height.get())).min(u64::from(height.get()));
    let clipped_width = right.checked_sub(u64::from(rect.x))?;
    let clipped_height = bottom.checked_sub(u64::from(rect.y))?;
    Some(Rect {
        x: rect.x,
        y: rect.y,
        width: NonZeroU32::new(u32::try_from(clipped_width).ok()?)?,
        height: NonZeroU32::new(u32::try_from(clipped_height).ok()?)?,
    })
}

/// PdfCraft patch: what copying `rect` to the window comes to. `copied` is whether the copy
/// (`BitBlt`) succeeded, `os_error` reads the system's error right after it. A failed copy is an
/// error, so the caller doesn't count the window as presented: it tries again, with a new
/// presenter, instead of leaving the window showing old pixels.
pub(crate) fn copy_outcome(
    copied: bool,
    rect: Rect,
    os_error: impl FnOnce() -> std::io::Error,
) -> Result<(), SoftBufferError> {
    if copied {
        return Ok(());
    }
    Err(SoftBufferError::PlatformError(
        Some(format!(
            "copying {}x{} pixels at ({}, {}) to the window failed",
            rect.width, rect.height, rect.x, rect.y
        )),
        Some(Box::new(os_error())),
    ))
}

/// PdfCraft patch: what is known of the window before `present_with_scroll` moves its pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WindowState {
    /// The buffer was presented before, so the window shows its pixels.
    pub presented: bool,
    /// Part of the window waits to be repainted (after a restore, a reconnect, an uncovering):
    /// what it shows there is not the buffer's.
    pub pending: bool,
    /// The window is minimized.
    pub minimized: bool,
    /// The window's client area, `None` when it could not be read.
    pub client: Option<(u32, u32)>,
}

/// PdfCraft patch: whether the window's own pixels may move for `scroll` (`Some` with the
/// source and destination rectangles), or `None` when the moved pixels must be copied from the
/// buffer instead.
///
/// They may move only when the window shows exactly the last present: presented before, nothing
/// pending, not minimized, a client area the size of the buffer (else the size or the DPI
/// changed). The move must lie in the buffer, be a real move smaller than the buffer, and write
/// only where it finds a source: `moved` within `area` and within `area` moved by (`dx`, `dy`).
pub(crate) fn scroll_plan(
    scroll: Scroll,
    width: NonZeroU32,
    height: NonZeroU32,
    window: WindowState,
) -> Option<(Rect, Rect)> {
    let size = (width.get(), height.get());
    if !window.presented || window.pending || window.minimized || window.client != Some(size) {
        return None;
    }
    if (scroll.dx, scroll.dy) == (0, 0)
        || scroll.dx.unsigned_abs() >= size.0
        || scroll.dy.unsigned_abs() >= size.1
    {
        return None;
    }
    let inside = |rect: Rect| clip_rect(rect, width, height) == Some(rect);
    if !inside(scroll.area) || !inside(scroll.moved) {
        return None;
    }
    let edges = |rect: Rect| {
        let (x, y) = (i64::from(rect.x), i64::from(rect.y));
        (
            x,
            y,
            x + i64::from(rect.width.get()),
            y + i64::from(rect.height.get()),
        )
    };
    let (ax0, ay0, ax1, ay1) = edges(scroll.area);
    let (dx, dy) = (i64::from(scroll.dx), i64::from(scroll.dy));
    let (mx0, my0, mx1, my1) = edges(scroll.moved);
    let within =
        |(x0, y0, x1, y1): (i64, i64, i64, i64)| mx0 >= x0 && my0 >= y0 && mx1 <= x1 && my1 <= y1;
    if !within((ax0, ay0, ax1, ay1)) || !within((ax0 + dx, ay0 + dy, ax1 + dx, ay1 + dy)) {
        return None;
    }
    Some((scroll.area, scroll.moved))
}

/// PdfCraft patch: the pixels of `rects` clipped to a `width` × `height` buffer, as many as a
/// present copies (overlaps count twice).
pub(crate) fn copied_pixels(rects: &[Rect], width: NonZeroU32, height: NonZeroU32) -> u64 {
    rects
        .iter()
        .filter_map(|rect| clip_rect(*rect, width, height))
        .map(|rect| u64::from(rect.width.get()) * u64::from(rect.height.get()))
        .sum()
}

/// PdfCraft patch: the rectangle with these edges, `None` when it is empty or starts left of
/// or above the buffer (a rectangle Windows reports back, such as `ScrollDC`'s update rectangle).
pub(crate) fn rect_from_edges(left: i32, top: i32, right: i32, bottom: i32) -> Option<Rect> {
    let width = right
        .checked_sub(left)
        .and_then(|w| u32::try_from(w).ok())?;
    let height = bottom
        .checked_sub(top)
        .and_then(|h| u32::try_from(h).ok())?;
    Some(Rect {
        x: u32::try_from(left).ok()?,
        y: u32::try_from(top).ok()?,
        width: NonZeroU32::new(width)?,
        height: NonZeroU32::new(height)?,
    })
}

/// A wrapper around a `Vec` of pixels that doesn't print the whole buffer on `Debug`.
#[derive(PartialEq, Eq, Hash, Clone)]
pub(crate) struct PixelBuffer(pub Vec<u32>);

impl fmt::Debug for PixelBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PixelBuffer").finish_non_exhaustive()
    }
}

impl ops::Deref for PixelBuffer {
    type Target = Vec<u32>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl ops::DerefMut for PixelBuffer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: u32, y: u32, width: u32, height: u32) -> Rect {
        Rect {
            x,
            y,
            width: NonZeroU32::new(width).unwrap(),
            height: NonZeroU32::new(height).unwrap(),
        }
    }

    /// PdfCraft patch: a window showing the last present of an 800 × 600 buffer.
    const SHOWN: WindowState = WindowState {
        presented: true,
        pending: false,
        minimized: false,
        client: Some((800, 600)),
    };

    /// PdfCraft patch: the view's pixels move 40 up: rows 40..500 of the area land in 0..460.
    fn up() -> Scroll {
        Scroll {
            area: rect(0, 0, 700, 500),
            moved: rect(0, 0, 700, 460),
            dx: 0,
            dy: -40,
        }
    }

    fn plan(scroll: Scroll, window: WindowState) -> Option<(Rect, Rect)> {
        scroll_plan(
            scroll,
            NonZeroU32::new(800).unwrap(),
            NonZeroU32::new(600).unwrap(),
            window,
        )
    }

    #[test]
    fn the_window_moves_its_pixels_only_when_it_shows_the_last_present() {
        assert_eq!(plan(up(), SHOWN), Some((up().area, up().moved)));
        let down = Scroll {
            moved: rect(0, 40, 700, 460),
            dy: 40,
            ..up()
        };
        assert_eq!(
            plan(down, SHOWN),
            Some((down.area, down.moved)),
            "moving down"
        );
        for (window, why) in [
            (
                WindowState {
                    presented: false,
                    ..SHOWN
                },
                "nothing presented yet",
            ),
            (
                WindowState {
                    pending: true,
                    ..SHOWN
                },
                "part of the window waits to be repainted",
            ),
            (
                WindowState {
                    minimized: true,
                    ..SHOWN
                },
                "minimized",
            ),
            (
                WindowState {
                    client: None,
                    ..SHOWN
                },
                "the client area unknown",
            ),
            (
                WindowState {
                    client: Some((1000, 600)),
                    ..SHOWN
                },
                "the window was resized",
            ),
        ] {
            assert_eq!(plan(up(), window), None, "{why}: copied from the buffer");
        }
    }

    #[test]
    fn a_move_that_could_write_what_it_has_no_source_for_is_copied() {
        for (scroll, why) in [
            (Scroll { dy: 0, ..up() }, "no move at all"),
            (Scroll { dy: -600, ..up() }, "a move as tall as the buffer"),
            (Scroll { dx: 900, ..up() }, "a move wider than the buffer"),
            (
                Scroll {
                    area: rect(0, 200, 700, 500),
                    ..up()
                },
                "an area past the bottom of the buffer",
            ),
            (
                Scroll {
                    moved: rect(0, 0, 900, 460),
                    ..up()
                },
                "a destination past the right of the buffer",
            ),
            (
                Scroll {
                    moved: rect(0, 0, 700, 500),
                    ..up()
                },
                "a destination with no source below it",
            ),
            (
                Scroll {
                    moved: rect(0, 0, 750, 460),
                    area: rect(0, 0, 700, 500),
                    ..up()
                },
                "a destination wider than the area",
            ),
        ] {
            assert_eq!(plan(scroll, SHOWN), None, "{why}");
        }
    }

    #[test]
    fn copied_pixels_count_what_lies_in_the_buffer() {
        let size = (NonZeroU32::new(800).unwrap(), NonZeroU32::new(600).unwrap());
        let rects = [
            rect(0, 0, 10, 10),
            rect(790, 590, 100, 100),
            rect(900, 0, 5, 5),
        ];
        assert_eq!(copied_pixels(&rects, size.0, size.1), 100 + 100);
    }

    #[test]
    fn rectangles_windows_reports_become_buffer_rectangles_or_none() {
        assert_eq!(
            rect_from_edges(10, 20, 110, 70),
            Some(rect(10, 20, 100, 50))
        );
        assert_eq!(rect_from_edges(10, 20, 10, 70), None, "empty across");
        assert_eq!(rect_from_edges(10, 20, 110, 20), None, "empty down");
        assert_eq!(rect_from_edges(110, 20, 10, 70), None, "inside out");
        assert_eq!(rect_from_edges(-5, 20, 10, 70), None, "left of the buffer");
        assert_eq!(
            rect_from_edges(i32::MIN, 0, i32::MAX, 1),
            None,
            "too wide to measure"
        );
    }

    /// PdfCraft patch: `clip_rect` against an 800 × 600 buffer, as `(x, y, width, height)`.
    fn clip(x: u32, y: u32, width: u32, height: u32) -> Option<(u32, u32, u32, u32)> {
        let rect = Rect {
            x,
            y,
            width: NonZeroU32::new(width).unwrap(),
            height: NonZeroU32::new(height).unwrap(),
        };
        let buffer = (NonZeroU32::new(800).unwrap(), NonZeroU32::new(600).unwrap());
        clip_rect(rect, buffer.0, buffer.1).map(|r| (r.x, r.y, r.width.get(), r.height.get()))
    }

    #[test]
    fn a_failed_copy_is_an_error() {
        let rect = Rect {
            x: 10,
            y: 20,
            width: NonZeroU32::new(30).unwrap(),
            height: NonZeroU32::new(40).unwrap(),
        };
        assert!(copy_outcome(true, rect, || unreachable!("read only after a failure")).is_ok());
        let err = copy_outcome(false, rect, || std::io::Error::other("no device"))
            .expect_err("a failed copy is not a presented frame");
        let text = err.to_string();
        assert!(text.contains("30x40 pixels at (10, 20)") && text.contains("no device"), "{text}");
    }

    #[test]
    fn a_rect_inside_the_buffer_is_kept() {
        assert_eq!(clip(10, 20, 100, 50), Some((10, 20, 100, 50)));
        assert_eq!(clip(0, 0, 800, 600), Some((0, 0, 800, 600)));
    }

    #[test]
    fn one_pixel_rects_in_the_corners_are_kept() {
        assert_eq!(clip(0, 0, 1, 1), Some((0, 0, 1, 1)));
        assert_eq!(clip(799, 0, 1, 1), Some((799, 0, 1, 1)));
        assert_eq!(clip(0, 599, 1, 1), Some((0, 599, 1, 1)));
        assert_eq!(clip(799, 599, 1, 1), Some((799, 599, 1, 1)));
    }

    #[test]
    fn a_rect_crossing_an_edge_is_clipped_to_the_buffer() {
        assert_eq!(clip(700, 500, 200, 200), Some((700, 500, 100, 100)));
        assert_eq!(clip(0, 0, 1000, 900), Some((0, 0, 800, 600)));
        assert_eq!(clip(799, 10, 2, 5), Some((799, 10, 1, 5)));
    }

    #[test]
    fn a_rect_outside_the_buffer_is_dropped() {
        assert_eq!(clip(800, 0, 10, 10), None);
        assert_eq!(clip(0, 600, 10, 10), None);
        assert_eq!(clip(900, 700, 100, 100), None);
    }

    #[test]
    fn extreme_coordinates_do_not_overflow() {
        assert_eq!(clip(u32::MAX, u32::MAX, u32::MAX, u32::MAX), None);
        assert_eq!(clip(0, 0, u32::MAX, u32::MAX), Some((0, 0, 800, 600)));
        assert_eq!(clip(799, 599, u32::MAX, u32::MAX), Some((799, 599, 1, 1)));
    }

    #[test]
    fn test_borrowstack_slice_int() {
        fn f(mut stack: BorrowStack<[u32], u32>) {
            assert_eq!(*stack.member(), 3);
            *stack.member_mut() = 42;
            assert_eq!(stack.into_container(), &[1, 2, 42, 4, 5]);
        }

        let mut v = vec![1, 2, 3, 4, 5];
        f(BorrowStack::new(v.as_mut(), |v: &mut [u32]| Ok(&mut v[2])).unwrap());
        assert_eq!(&v, &[1, 2, 42, 4, 5]);
    }
}
