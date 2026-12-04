//! mPDF drawn on the processor, for Remote Desktop sessions without a graphics processor.
//!
//! On such a machine wgpu still starts: Direct3D 12 offers WARP, a software adapter. But a GPU
//! renderer draws the whole window for every frame and presents it whole, and Remote Desktop then
//! encodes and sends the whole window for every frame. Viewers that paint with GDI tell the system
//! the rectangles they changed, and scroll far faster there.
//!
//! This renderer does what those do. Carried over by hand from upstream PdfCraft's software
//! renderer (storytold/pdfcraft#8129); the modules below hold no platform code, so their tests run
//! everywhere:
//!
//! - [`damage`] finds the parts of the window that differ from the last frame, and the one
//!   rectangle a frame presents;
//! - [`marks`] adds a frame's meshes to the damage tiles, the way [`raster`] draws them;
//! - [`raster`] draws only the changed parts, on the processor, copying page tiles row by row;
//! - [`pacing`] decides when the next frame may start, and whether a frame needs painting at all;
//! - [`storage`] reads and writes eframe's settings file, whose own store is private to eframe;
//! - [`stats`] sums up in the log how much the painter draws and presents.
//!
//! On Windows, `painter` puts a frame's pixels in the window, one rectangle per frame, and
//! `runner` owns the window and its event loop where eframe would, on eframe's own event loop so
//! that eframe's wgpu path can take over when the painter can't start.

#![allow(dead_code, reason = "the painter and runner that use these are not wired in yet")]

mod damage;
mod marks;
mod pacing;
#[cfg(windows)]
mod painter;
mod raster;
#[cfg(windows)]
mod runner;
mod stats;
mod storage;
