//! Interface implemented by backends

use crate::{InitError, Rect, Scroll, Scrolled, SoftBufferError};

use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use std::num::NonZeroU32;

pub(crate) trait ContextInterface<D: HasDisplayHandle + ?Sized> {
    fn new(display: D) -> Result<Self, InitError<D>>
    where
        D: Sized,
        Self: Sized;
}

pub(crate) trait SurfaceInterface<D: HasDisplayHandle + ?Sized, W: HasWindowHandle + ?Sized> {
    type Context: ContextInterface<D>;
    type Buffer<'a>: BufferInterface
    where
        Self: 'a;

    fn new(window: W, context: &Self::Context) -> Result<Self, InitError<W>>
    where
        W: Sized,
        Self: Sized;
    /// Get the inner window handle.
    fn window(&self) -> &W;
    /// Resize the internal buffer to the given width and height.
    fn resize(&mut self, width: NonZeroU32, height: NonZeroU32) -> Result<(), SoftBufferError>;
    /// Get a mutable reference to the buffer.
    fn buffer_mut(&mut self) -> Result<Self::Buffer<'_>, SoftBufferError>;
    /// Fetch the buffer from the window.
    fn fetch(&mut self) -> Result<Vec<u32>, SoftBufferError> {
        Err(SoftBufferError::Unimplemented)
    }
    /// PdfCraft patch: copy `rects` of the last presented buffer to the window again, without a
    /// new buffer. Only the Win32 backend keeps that buffer where it can do this.
    fn present_kept(&mut self, _rects: &[Rect]) -> Result<(), SoftBufferError> {
        Err(SoftBufferError::Unimplemented)
    }
    /// PdfCraft patch: drop the kept offscreen pixel buffer (if any) so idle minimized/occluded
    /// windows release their framebuffer RAM until the next [`Self::resize`].
    fn release_buffer(&mut self) {}
}

pub(crate) trait BufferInterface {
    fn width(&self) -> NonZeroU32;
    fn height(&self) -> NonZeroU32;
    fn pixels(&self) -> &[u32];
    fn pixels_mut(&mut self) -> &mut [u32];
    fn age(&self) -> u8;
    fn present_with_damage(self, damage: &[Rect]) -> Result<(), SoftBufferError>;
    fn present(self) -> Result<(), SoftBufferError>;
    /// PdfCraft patch: `Buffer::present_with_scroll`. Without a way to move the window's own
    /// pixels, the moved pixels are copied with the damage.
    fn present_with_scroll(
        self,
        scroll: Scroll,
        damage: &[Rect],
    ) -> Result<Scrolled, SoftBufferError>
    where
        Self: Sized,
    {
        let rects: Vec<Rect> = damage.iter().copied().chain([scroll.moved]).collect();
        let copied = crate::util::copied_pixels(&rects, self.width(), self.height());
        self.present_with_damage(&rects)
            .map(|()| Scrolled::Copied { copied })
    }
}
