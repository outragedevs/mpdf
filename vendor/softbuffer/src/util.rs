// Not needed on all platforms
#![allow(dead_code)]

use std::cmp;
use std::fmt;
use std::num::NonZeroU32;
use std::ops;

use crate::Rect;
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
