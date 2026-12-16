//! Implementation of software buffering for Windows.
//!
//! This module converts the input buffer into a bitmap and then stretches it to the window.
//!
//! PdfCraft patch: nothing in this backend panics. A failed bitmap or device context, an
//! allocator thread that cannot start or has stopped, a poisoned lock, a buffer asked for before
//! `resize` and a size Windows cannot take are returned as errors. A present validates only the
//! rectangles it copied, so a region Windows still wants repainted stays pending and arrives as
//! `WM_PAINT`, which `Surface::present_kept` answers from the kept bitmap. `present_with_scroll`
//! moves the window's own pixels with `ScrollDC` when the window shows the last present.

use crate::backend_interface::*;
use crate::error::SwResultExt;
use crate::util::{clip_rect, rect_from_edges, scroll_plan, WindowState};
use crate::{Rect, Scroll, Scrolled, SoftBufferError};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawWindowHandle};

use std::io;
use std::marker::PhantomData;
use std::mem;
use std::num::{NonZeroI32, NonZeroU32};
use std::ptr::{self, NonNull};
use std::slice;
use std::sync::{mpsc, Mutex, OnceLock};
use std::thread;

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi;
use windows_sys::Win32::UI::WindowsAndMessaging;

const ZERO_QUAD: Gdi::RGBQUAD = Gdi::RGBQUAD {
    rgbBlue: 0,
    rgbGreen: 0,
    rgbRed: 0,
    rgbReserved: 0,
};

#[derive(Debug)]
struct Buffer {
    dc: Gdi::HDC,
    bitmap: Gdi::HBITMAP,
    pixels: NonNull<u32>,
    // PdfCraft patch: the size as the interface returns it and the pixel count, both checked once
    // in `Buffer::new`, so no accessor converts or multiplies (and so none can fail).
    width: NonZeroU32,
    height: NonZeroU32,
    len: usize,
    // PdfCraft patch: the object `bitmap` replaced in `dc` (the stock bitmap), selected back
    // before `bitmap` is deleted, since a bitmap still selected into a DC is not freed.
    previous: Gdi::HGDIOBJ,
    presented: bool,
}

unsafe impl Send for Buffer {}

impl Drop for Buffer {
    fn drop(&mut self) {
        // PdfCraft patch: select the stock bitmap back first, so `DeleteObject` frees ours.
        unsafe {
            Gdi::SelectObject(self.dc, self.previous);
            Gdi::DeleteObject(self.bitmap);
        }

        // PdfCraft patch: if the allocator is gone the device context is leaked, not a panic.
        if let Ok(allocator) = Allocator::get() {
            allocator.deallocate(self.dc).ok();
        }
    }
}

impl Buffer {
    // PdfCraft patch: every failure is returned, and what was made before it is released.
    fn new(
        window_dc: Gdi::HDC,
        width: NonZeroU32,
        height: NonZeroU32,
    ) -> Result<Self, SoftBufferError> {
        let out_of_range = || SoftBufferError::SizeOutOfRange { width, height };
        let (Ok(gdi_width), Ok(gdi_height)) =
            (NonZeroI32::try_from(width), NonZeroI32::try_from(height))
        else {
            return Err(out_of_range());
        };
        // The pixel count, and its size in bytes for `slice::from_raw_parts`, must fit.
        let len = usize::try_from(width.get())
            .ok()
            .zip(usize::try_from(height.get()).ok())
            .and_then(|(w, h)| w.checked_mul(h))
            .filter(|len| {
                len.checked_mul(mem::size_of::<u32>())
                    .is_some_and(|bytes| isize::try_from(bytes).is_ok())
            })
            .ok_or_else(out_of_range)?;

        let allocator = Allocator::get()?;
        let dc = allocator.allocate(window_dc)?;
        if dc.is_null() {
            return Err(SoftBufferError::PlatformError(
                Some("CreateCompatibleDC failed".into()),
                None,
            ));
        }

        // Create a new bitmap info struct.
        let bitmap_info = BitmapInfo {
            bmi_header: Gdi::BITMAPINFOHEADER {
                biSize: mem::size_of::<Gdi::BITMAPINFOHEADER>() as u32,
                biWidth: gdi_width.get(),
                biHeight: -gdi_height.get(),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: Gdi::BI_BITFIELDS,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmi_colors: [
                Gdi::RGBQUAD {
                    rgbRed: 0xff,
                    ..ZERO_QUAD
                },
                Gdi::RGBQUAD {
                    rgbGreen: 0xff,
                    ..ZERO_QUAD
                },
                Gdi::RGBQUAD {
                    rgbBlue: 0xff,
                    ..ZERO_QUAD
                },
            ],
        };

        // XXX alignment?
        // XXX better to use CreateFileMapping, and pass hSection?
        let mut pixels: *mut u32 = ptr::null_mut();
        let bitmap = unsafe {
            Gdi::CreateDIBSection(
                dc,
                &bitmap_info as *const BitmapInfo as *const _,
                Gdi::DIB_RGB_COLORS,
                &mut pixels as *mut *mut u32 as _,
                ptr::null_mut(),
                0,
            )
        };
        // Neither failure below leaves `bitmap` selected into `dc`, so it can be deleted as is.
        let failure = |what: &str, error: Option<io::Error>| {
            if !bitmap.is_null() {
                unsafe {
                    Gdi::DeleteObject(bitmap);
                }
            }
            allocator.deallocate(dc).ok();
            let error = error.map(|error| Box::new(error) as Box<dyn std::error::Error>);
            SoftBufferError::PlatformError(Some(what.into()), error)
        };
        let Some(pixels) = NonNull::new(pixels).filter(|_| !bitmap.is_null()) else {
            return Err(failure(
                "CreateDIBSection failed",
                Some(io::Error::last_os_error()),
            ));
        };

        // A bitmap is selected into a fresh memory DC; NULL means it could not be. SelectObject
        // does not set the last OS error, so none is attached.
        let previous = unsafe { Gdi::SelectObject(dc, bitmap) };
        if previous.is_null() {
            return Err(failure("SelectObject failed", None));
        }

        Ok(Self {
            dc,
            bitmap,
            width,
            height,
            len,
            pixels,
            previous,
            presented: false,
        })
    }

    #[inline]
    fn pixels(&self) -> &[u32] {
        // PdfCraft patch: `len` is the pixel count `Buffer::new` checked.
        unsafe { slice::from_raw_parts(self.pixels.as_ptr(), self.len) }
    }

    #[inline]
    fn pixels_mut(&mut self) -> &mut [u32] {
        // PdfCraft patch: `len` is the pixel count `Buffer::new` checked.
        unsafe { slice::from_raw_parts_mut(self.pixels.as_ptr(), self.len) }
    }
}

/// The handle to a window for software buffering.
#[derive(Debug)]
pub struct Win32Impl<D: ?Sized, W> {
    /// The window handle.
    window: OnlyUsedFromOrigin<HWND>,

    /// The device context for the window.
    dc: OnlyUsedFromOrigin<Gdi::HDC>,

    /// The buffer used to hold the image.
    buffer: Option<Buffer>,

    /// The handle for the window.
    ///
    /// This should be kept alive in order to keep `window` valid.
    handle: W,

    /// The display handle.
    ///
    /// We don't use this, but other code might.
    _display: PhantomData<D>,
}

impl<D: ?Sized, W> Drop for Win32Impl<D, W> {
    fn drop(&mut self) {
        // Release our resources.
        // PdfCraft patch: if the allocator is gone the device context is leaked, not a panic.
        if let Ok(allocator) = Allocator::get() {
            allocator.release(self.window.0, self.dc.0).ok();
        }
    }
}

/// The Win32-compatible bitmap information.
#[repr(C)]
struct BitmapInfo {
    bmi_header: Gdi::BITMAPINFOHEADER,
    bmi_colors: [Gdi::RGBQUAD; 3],
}

/// PdfCraft patch: copy `rects` from the buffer to the window and validate exactly what was
/// copied.
///
/// Each rectangle is first clipped to the buffer (`clip_rect`); one wholly outside it is skipped.
/// Upstream validated the whole window after copying the damage, so a region Windows had
/// invalidated outside the damage (after a restore from minimized, or a Remote Desktop
/// reconnect) was marked as painted while it still showed nothing. Now it stays pending and
/// arrives as `WM_PAINT`. A rectangle whose copy fails is not validated either, and, unlike
/// upstream, the failed copy is an error (`util::copy_outcome`): the frame doesn't count as
/// presented, so the caller tries again with a new presenter instead of keeping a stale window.
fn copy_to_window(
    window: HWND,
    window_dc: Gdi::HDC,
    buffer: &Buffer,
    rects: &[Rect],
) -> Result<(), SoftBufferError> {
    for rect in rects
        .iter()
        .filter_map(|rect| clip_rect(*rect, buffer.width, buffer.height))
    {
        // Clipped to the buffer, whose sides fit `i32`, so these conversions hold.
        let (Ok(x), Ok(y), Ok(width), Ok(height)) = (
            i32::try_from(rect.x),
            i32::try_from(rect.y),
            i32::try_from(rect.width.get()),
            i32::try_from(rect.height.get()),
        ) else {
            return Err(SoftBufferError::DamageOutOfRange { rect });
        };
        let (Some(right), Some(bottom)) = (x.checked_add(width), y.checked_add(height)) else {
            return Err(SoftBufferError::DamageOutOfRange { rect });
        };
        let copied = unsafe {
            Gdi::BitBlt(
                window_dc,
                x,
                y,
                width,
                height,
                buffer.dc,
                x,
                y,
                Gdi::SRCCOPY,
            )
        };
        crate::util::copy_outcome(copied != 0, rect, io::Error::last_os_error)?;
        let area = RECT {
            left: x,
            top: y,
            right,
            bottom,
        };
        unsafe {
            Gdi::ValidateRect(window, &area);
        }
    }
    Ok(())
}

/// PdfCraft patch: the `RECT` of a buffer rectangle, `None` if a side doesn't fit `i32`.
fn gdi_rect(rect: Rect) -> Option<RECT> {
    let left = i32::try_from(rect.x).ok()?;
    let top = i32::try_from(rect.y).ok()?;
    let right = left.checked_add(i32::try_from(rect.width.get()).ok()?)?;
    let bottom = top.checked_add(i32::try_from(rect.height.get()).ok()?)?;
    Some(RECT {
        left,
        top,
        right,
        bottom,
    })
}

/// PdfCraft patch: what the window is known to show before its pixels move (`scroll_plan`).
fn window_state(window: HWND, buffer: &Buffer) -> WindowState {
    // SAFETY: `window` is the live window this surface was made for; a null rectangle pointer
    // asks only whether an update region exists, and `FALSE` erases nothing.
    let pending = unsafe { Gdi::GetUpdateRect(window, ptr::null_mut(), 0) } != 0;
    // SAFETY: as above; `IsIconic` only reads the window's state.
    let minimized = unsafe { WindowsAndMessaging::IsIconic(window) } != 0;
    let mut client = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: as above; `client` is a valid `RECT` the call writes into.
    let read = unsafe { WindowsAndMessaging::GetClientRect(window, &mut client) } != 0;
    let client = read
        .then(|| rect_from_edges(client.left, client.top, client.right, client.bottom))
        .flatten()
        .filter(|rect| (rect.x, rect.y) == (0, 0))
        .map(|rect| (rect.width.get(), rect.height.get()));
    WindowState {
        presented: buffer.presented,
        pending,
        minimized,
        client,
    }
}

/// PdfCraft patch: move the window's pixels of `area` by (`dx`, `dy`) into `moved` with
/// `ScrollDC`, a copy within the screen that Remote Desktop sends as one order instead of the
/// pixels. Returns what the move could not fill (a source part that was covered or off screen,
/// bounded by one rectangle, to be copied from the buffer), or `Err` if it failed, in which case
/// all of `moved` must be copied from the buffer.
fn scroll_window(
    window_dc: Gdi::HDC,
    area: Rect,
    moved: Rect,
    dx: i32,
    dy: i32,
) -> Result<Option<Rect>, ()> {
    let (Some(source), Some(clip)) = (gdi_rect(area), gdi_rect(moved)) else {
        return Err(());
    };
    let mut uncovered = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: `window_dc` is this surface's live window DC; `source`, `clip` and `uncovered`
    // are valid `RECT`s for the call's duration, and a null region asks for no `HRGN`.
    let scrolled = unsafe {
        WindowsAndMessaging::ScrollDC(
            window_dc,
            dx,
            dy,
            &source,
            &clip,
            ptr::null_mut(),
            &mut uncovered,
        )
    };
    if scrolled == 0 {
        return Err(());
    }
    Ok(rect_from_edges(
        uncovered.left,
        uncovered.top,
        uncovered.right,
        uncovered.bottom,
    ))
}

impl<D: HasDisplayHandle, W: HasWindowHandle> SurfaceInterface<D, W> for Win32Impl<D, W> {
    type Context = D;
    type Buffer<'a>
        = BufferImpl<'a, D, W>
    where
        Self: 'a;

    /// Create a new `Win32Impl` from a `Win32WindowHandle`.
    fn new(window: W, _display: &D) -> Result<Self, crate::error::InitError<W>> {
        let raw = window.window_handle()?.as_raw();
        let RawWindowHandle::Win32(handle) = raw else {
            return Err(crate::InitError::Unsupported(window));
        };

        // Get the handle to the device context.
        // SAFETY: We have confirmed that the window handle is valid.
        let hwnd = handle.hwnd.get() as HWND;
        // PdfCraft patch: an allocator that cannot start or answer is an error, not a panic.
        let dc = Allocator::get()?.get_dc(hwnd)?;

        // GetDC returns null if there is a platform error.
        if dc.is_null() {
            return Err(SoftBufferError::PlatformError(
                Some("Device Context is null".into()),
                Some(Box::new(io::Error::last_os_error())),
            )
            .into());
        }

        Ok(Self {
            dc: dc.into(),
            window: hwnd.into(),
            buffer: None,
            handle: window,
            _display: PhantomData,
        })
    }

    #[inline]
    fn window(&self) -> &W {
        &self.handle
    }

    fn resize(&mut self, width: NonZeroU32, height: NonZeroU32) -> Result<(), SoftBufferError> {
        if let Some(buffer) = self.buffer.as_ref() {
            if buffer.width == width && buffer.height == height {
                return Ok(());
            }
        }

        // PdfCraft patch: `Buffer::new` checks the size and returns its failures; on failure the
        // previous buffer, if any, is kept.
        self.buffer = Some(Buffer::new(self.dc.0, width, height)?);

        Ok(())
    }

    fn buffer_mut(&mut self) -> Result<BufferImpl<'_, D, W>, SoftBufferError> {
        // PdfCraft patch: an error, not a panic, before `resize`.
        let buffer = self
            .buffer
            .as_mut()
            .swbuf_err("Must set size of surface before calling `buffer_mut()`")?;

        Ok(BufferImpl {
            buffer,
            window: self.window.0.into(),
            dc: self.dc.0.into(),
            _surface: PhantomData,
        })
    }

    /// PdfCraft patch: copy `rects` of the kept bitmap to the window again and validate them.
    fn present_kept(&mut self, rects: &[Rect]) -> Result<(), SoftBufferError> {
        let buffer = self
            .buffer
            .as_ref()
            .swbuf_err("Must set size of surface before calling `present_kept()`")?;
        if !buffer.presented {
            return Err(SoftBufferError::PlatformError(
                Some("Nothing has been presented yet, so no pixels are kept".into()),
                None,
            ));
        }
        copy_to_window(self.window.0, self.dc.0, buffer, rects)
    }

    /// PdfCraft patch: release the kept DIBSection bitmap until the next `resize`.
    fn release_buffer(&mut self) {
        self.buffer = None;
    }

    /// Fetch the buffer from the window.
    fn fetch(&mut self) -> Result<Vec<u32>, SoftBufferError> {
        Err(SoftBufferError::Unimplemented)
    }
}

/// PdfCraft patch: the buffer itself instead of the surface whose `Option` held it, so no method
/// has to unwrap it; the window and its DC come along for presenting.
#[derive(Debug)]
pub struct BufferImpl<'a, D, W> {
    buffer: &'a mut Buffer,
    window: OnlyUsedFromOrigin<HWND>,
    dc: OnlyUsedFromOrigin<Gdi::HDC>,
    _surface: PhantomData<&'a mut Win32Impl<D, W>>,
}

impl<D: HasDisplayHandle, W: HasWindowHandle> BufferInterface for BufferImpl<'_, D, W> {
    fn width(&self) -> NonZeroU32 {
        self.buffer.width
    }

    fn height(&self) -> NonZeroU32 {
        self.buffer.height
    }

    #[inline]
    fn pixels(&self) -> &[u32] {
        self.buffer.pixels()
    }

    #[inline]
    fn pixels_mut(&mut self) -> &mut [u32] {
        self.buffer.pixels_mut()
    }

    fn age(&self) -> u8 {
        if self.buffer.presented {
            1
        } else {
            0
        }
    }

    fn present(self) -> Result<(), SoftBufferError> {
        let whole = Rect {
            x: 0,
            y: 0,
            width: self.buffer.width,
            height: self.buffer.height,
        };
        self.present_with_damage(&[whole])
    }

    fn present_with_damage(self, damage: &[Rect]) -> Result<(), SoftBufferError> {
        copy_to_window(self.window.0, self.dc.0, self.buffer, damage)?;
        self.buffer.presented = true;
        Ok(())
    }

    /// PdfCraft patch: the window moves its own pixels when it is known to show the last present
    /// (`scroll_plan`); otherwise, or if `ScrollDC` fails, the moved pixels are copied from the
    /// buffer like the damage. A session that is locked or disconnected needs no check of its
    /// own: Windows repaints the whole window on return (`WM_PAINT`, answered by `present_kept`
    /// from the buffer), so whatever a move did meanwhile is replaced.
    fn present_with_scroll(
        self,
        scroll: Scroll,
        damage: &[Rect],
    ) -> Result<Scrolled, SoftBufferError> {
        let state = window_state(self.window.0, self.buffer);
        let plan = scroll_plan(scroll, self.buffer.width, self.buffer.height, state);
        let mut rects = damage.to_vec();
        let in_window = match plan
            .map(|(area, moved)| scroll_window(self.dc.0, area, moved, scroll.dx, scroll.dy))
        {
            Some(Ok(uncovered)) => {
                rects.extend(uncovered);
                true
            }
            Some(Err(())) | None => {
                rects.push(scroll.moved);
                false
            }
        };
        copy_to_window(self.window.0, self.dc.0, self.buffer, &rects)?;
        self.buffer.presented = true;
        let copied = crate::util::copied_pixels(&rects, self.buffer.width, self.buffer.height);
        Ok(if in_window {
            Scrolled::InWindow { copied }
        } else {
            Scrolled::Copied { copied }
        })
    }
}

/// Allocator for device contexts.
///
/// Device contexts can only be allocated or freed on the thread that originated them.
/// So we spawn a thread specifically for allocating and freeing device contexts.
/// This is the interface to that thread.
struct Allocator {
    /// The channel for sending commands.
    sender: Mutex<mpsc::Sender<Command>>,
}

// PdfCraft patch: every method returns its failure instead of panicking.
impl Allocator {
    /// Get the global instance of the allocator.
    ///
    /// PdfCraft patch: a thread that cannot be spawned is an error, and the next call tries
    /// again. If two calls race, one allocator is kept; the other's thread ends when its sender
    /// is dropped here.
    fn get() -> Result<&'static Allocator, SoftBufferError> {
        static ALLOCATOR: OnceLock<Allocator> = OnceLock::new();
        if let Some(allocator) = ALLOCATOR.get() {
            return Ok(allocator);
        }

        let (sender, receiver) = mpsc::channel::<Command>();

        // Create a thread responsible for DC handling.
        thread::Builder::new()
            .name(concat!("softbuffer_", env!("CARGO_PKG_VERSION"), "_dc_allocator").into())
            .spawn(move || {
                while let Ok(command) = receiver.recv() {
                    command.handle();
                }
            })
            .map_err(|error| {
                SoftBufferError::PlatformError(
                    Some("failed to spawn the DC allocator thread".into()),
                    Some(Box::new(error)),
                )
            })?;

        Ok(ALLOCATOR.get_or_init(|| Allocator {
            sender: Mutex::new(sender),
        }))
    }

    /// Send a command to the allocator thread.
    fn send_command(&self, cmd: Command) -> Result<(), SoftBufferError> {
        let sender = self.sender.lock().ok().swbuf_err(
            "the DC allocator's lock is poisoned (a thread panicked while sending to it)",
        )?;
        sender
            .send(cmd)
            .ok()
            .swbuf_err("the DC allocator thread has stopped")
    }

    /// Send a command that answers with a device context, and wait for the answer.
    fn request(
        &self,
        command: impl FnOnce(mpsc::SyncSender<Gdi::HDC>) -> Command,
    ) -> Result<Gdi::HDC, SoftBufferError> {
        let (callback, waiter) = mpsc::sync_channel(1);

        // Send command to the allocator.
        self.send_command(command(callback))?;

        // Wait for the response back.
        waiter
            .recv()
            .ok()
            .swbuf_err("the DC allocator thread stopped before answering")
    }

    /// Get the device context for a window.
    fn get_dc(&self, window: HWND) -> Result<Gdi::HDC, SoftBufferError> {
        self.request(|callback| Command::GetDc { window, callback })
    }

    /// Allocate a new device context.
    fn allocate(&self, dc: Gdi::HDC) -> Result<Gdi::HDC, SoftBufferError> {
        self.request(|callback| Command::Allocate { dc, callback })
    }

    /// Deallocate a device context.
    fn deallocate(&self, dc: Gdi::HDC) -> Result<(), SoftBufferError> {
        self.send_command(Command::Deallocate(dc))
    }

    /// Release a device context.
    fn release(&self, owner: HWND, dc: Gdi::HDC) -> Result<(), SoftBufferError> {
        self.send_command(Command::Release { dc, owner })
    }
}

/// Commands to be sent to the allocator.
enum Command {
    /// Call `GetDc` to get the device context for the provided window.
    GetDc {
        /// The window to provide a device context for.
        window: HWND,

        /// Send back the device context.
        callback: mpsc::SyncSender<Gdi::HDC>,
    },

    /// Allocate a new device context using `GetCompatibleDc`.
    Allocate {
        /// The DC to be compatible with.
        dc: Gdi::HDC,

        /// Send back the device context.
        callback: mpsc::SyncSender<Gdi::HDC>,
    },

    /// Deallocate a device context.
    Deallocate(Gdi::HDC),

    /// Release a window-associated device context.
    Release {
        /// The device context to release.
        dc: Gdi::HDC,

        /// The window that owns this device context.
        owner: HWND,
    },
}

unsafe impl Send for Command {}

impl Command {
    /// Handle this command.
    ///
    /// This should be called on the allocator thread.
    fn handle(self) {
        match self {
            Self::GetDc { window, callback } => {
                // Get the DC and send it back.
                let dc = unsafe { Gdi::GetDC(window) };
                callback.send(dc).ok();
            }

            Self::Allocate { dc, callback } => {
                // Allocate a DC and send it back.
                let dc = unsafe { Gdi::CreateCompatibleDC(dc) };
                callback.send(dc).ok();
            }

            Self::Deallocate(dc) => {
                // Deallocate this DC.
                unsafe {
                    Gdi::DeleteDC(dc);
                }
            }

            Self::Release { dc, owner } => {
                // Release this DC.
                unsafe {
                    Gdi::ReleaseDC(owner, dc);
                }
            }
        }
    }
}

#[derive(Debug)]
struct OnlyUsedFromOrigin<T>(T);
unsafe impl<T> Send for OnlyUsedFromOrigin<T> {}

impl<T> From<T> for OnlyUsedFromOrigin<T> {
    fn from(t: T) -> Self {
        Self(t)
    }
}
