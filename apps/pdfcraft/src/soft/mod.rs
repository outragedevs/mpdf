//! mPDF drawn on the processor, for Remote Desktop sessions without a graphics processor.
//!
//! On such a machine wgpu still starts: Direct3D 12 offers WARP, a software adapter. But a GPU
//! renderer draws the whole window for every frame and presents it whole, and Remote Desktop then
//! encodes and sends the whole window for every frame. Viewers that paint with GDI tell the system
//! the rectangles they changed, and scroll far faster there.
//!
//! This renderer does what those do. Carried over by hand from upstream PdfCraft's software
//! renderer (storytold/pdfcraft#8129, MIT OR Apache-2.0); the modules below hold no platform code,
//! so their tests run everywhere:
//!
//! - [`compose`] draws a frame into a buffer of the window's pixels and decides what of it to
//!   present, the part of the painter that needs no window;
//! - [`damage`] finds the parts of the window that differ from the last frame, and the one
//!   rectangle a frame presents;
//! - [`marks`] adds a frame's meshes to the damage tiles, the way [`raster`] draws them;
//! - [`raster`] draws only the changed parts, on the processor, copying page tiles row by row;
//! - [`pacing`] decides when the next frame may start, and whether a frame needs painting at all;
//! - [`fault`] makes the painter fail on purpose, to try the recovery;
//! - [`storage`] reads and writes eframe's settings file, whose own store is private to eframe;
//! - [`stats`] sums up in the log how much the painter draws and presents.
//!
//! On Windows a painter puts a frame's pixels in the window, one rectangle per frame, and a runner
//! owns the window and its event loop where eframe would.

#![cfg_attr(
    not(windows),
    allow(dead_code, reason = "the painter and runner that use these exist only on Windows; other systems compile them for their tests")
)]
// Until the runner is added nothing on Windows calls the painter, which uses the rest. `expect`
// rather than `allow`, so the line has to go once the runner uses them.
#![cfg_attr(windows, expect(dead_code, reason = "the Windows runner that drives the painter is not added yet"))]

mod compose;
mod damage;
mod fault;
mod marks;
mod pacing;
#[cfg(windows)]
mod painter;
mod raster;
mod stats;
mod storage;
