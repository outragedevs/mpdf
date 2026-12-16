//! Reduced effects: drawing less while a software rasterizer draws the window.
//!
//! Without a graphics processor (a virtual machine, a Remote Desktop or Citrix session), the
//! window is drawn by the CPU: wgpu reports a CPU adapter, WARP on Windows or llvmpipe and
//! lavapipe elsewhere. Measured on lavapipe, a frame of a 1440×920 window costs about 100 ms of
//! CPU against 2 ms on a GPU, almost all of it filling pixels, so the cost follows the area
//! drawn (#1582). In reduced mode the window drops what costs pixels and adds nothing a reader
//! needs: page drop shadows and the paper under a loaded page, the viewport's edge fades, the
//! shadows of windows, menus and floating bars, the text cursor's blink, and the animations
//! the system setting allows ([`crate::motion::AnimationEffects::System`] acts as Off; an
//! explicit On stays on).
//!
//! The desktop app decides: it tells the app which adapter draws and applies an override from
//! `PDFCRAFT_REDUCED_EFFECTS` ([`ReducedEffects::from_env`]). Nothing here reads the
//! environment, so tests and screenshots never change behaviour by themselves.
//! None of this is saved except which adapter the last start drew on ([`KEY`]): egui's
//! dithering is fixed before the adapter is known, so the next start turns it off from that
//! ([`ReducedEffects::dithering_at_start`]).
//!
//! Cheaper frames alone don't lower the CPU while the pointer moves: egui draws a frame for every
//! move, and over Remote Desktop moves arrive faster than a software rasterizer draws, so frames
//! run back to back. With reduced effects the desktop app also caps the frame rate
//! ([`FrameCap`], [`DEFAULT_MAX_FPS`] unless `PDFCRAFT_MAX_FPS` says otherwise): input that
//! arrives meanwhile waits in the system's queue and is handled in the next frame.

use std::time::{Duration, Instant};

/// Whether effects are reduced: decided by the adapter, or forced either way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReducedEffects {
    /// Reduced while a software rasterizer draws the window.
    #[default]
    Auto,
    On,
    Off,
}

impl ReducedEffects {
    pub const ALL: [Self; 3] = [Self::Auto, Self::On, Self::Off];

    /// The name on the control channel and the command line.
    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Off => "off",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|choice| choice.name().eq_ignore_ascii_case(value.trim()))
    }

    /// `PDFCRAFT_REDUCED_EFFECTS`: `1` forces reduced effects, `0` forbids them, and anything
    /// else (unset included) leaves them to the adapter.
    pub fn from_env(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("1") => Self::On,
            Some("0") => Self::Off,
            _ => Self::Auto,
        }
    }

    /// Whether egui dithers this start. It is fixed before the adapter is known, so on its own
    /// it follows the adapter the last start drew on.
    pub fn dithering_at_start(self, last_start_software: bool) -> bool {
        match self {
            Self::On => false,
            Self::Off => true,
            Self::Auto => !last_start_software,
        }
    }
}

/// The saved-settings key for whether the last start drew on a software rasterizer.
pub const KEY: &str = "last_start_software_renderer";

/// Whether saved settings say the last start drew on a software rasterizer; false for anything
/// missing or malformed.
pub fn saved(settings: &serde_json::Value) -> bool {
    settings.get(KEY).and_then(serde_json::Value::as_bool).unwrap_or(false)
}

/// Frames a second while effects are reduced, unless `PDFCRAFT_MAX_FPS` says otherwise: Remote
/// Desktop's own default rate, so nothing it would show is lost.
pub const DEFAULT_MAX_FPS: u32 = 30;

/// The most frames a second [`FrameCap`] allows.
pub const MAX_FPS_LIMIT: u32 = 240;

/// `PDFCRAFT_MAX_FPS`: frames a second while effects are reduced, `0` for no cap. `None` for
/// anything else (unset, not a number, above [`MAX_FPS_LIMIT`]).
pub fn max_fps_from_env(value: Option<&str>) -> Option<u32> {
    value?.trim().parse::<u32>().ok().filter(|fps| *fps <= MAX_FPS_LIMIT)
}

/// `PDFCRAFT_RENDER_THREADS`: how many threads draw page pictures, 1 to [`MAX_RENDER_THREADS`].
/// `None` for anything else.
pub fn render_threads_from_env(value: Option<&str>) -> Option<usize> {
    value?.trim().parse::<usize>().ok().filter(|threads| (1..=MAX_RENDER_THREADS).contains(threads))
}

/// `PDFCRAFT_ZOOM_STRETCH`: `1` keeps the CPU painter showing a zoomed page's old raster
/// stretched until the new one arrives, as wgpu does; anything else (unset included) shows the
/// page's paper meanwhile ([`Effects::zoom_shows_paper`]). A switch for comparing the two.
pub fn zoom_stretch_from_env(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

/// How many processors this process may use, asked once.
pub fn processors() -> usize {
    static PROCESSORS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *PROCESSORS.get_or_init(|| std::thread::available_parallelism().map_or(4, std::num::NonZeroUsize::get))
}

/// The most threads `PDFCRAFT_RENDER_THREADS` may ask for.
pub const MAX_RENDER_THREADS: usize = 16;

/// How many threads draw page pictures while a software rasterizer draws the window on a
/// machine with `cores` processors: the rasterizer needs processors of its own, and on a
/// terminal server other sessions share them.
pub fn software_render_threads(cores: usize) -> usize {
    (cores / 2).clamp(1, 3)
}

/// The shortest time between two frames while effects are reduced. Only the desktop app installs
/// one ([`Effects::frame_cap`]): tests and screenshots never wait.
#[derive(Debug, Clone)]
pub struct FrameCap {
    interval: Duration,
    last: Option<Instant>,
    /// The window size at the last frame: a resize is drawn at once.
    size: Option<egui::Vec2>,
}

impl FrameCap {
    /// A cap of `fps` frames a second; `None` for 0 (no cap). Above [`MAX_FPS_LIMIT`] is limited.
    pub fn per_second(fps: u32) -> Option<Self> {
        let fps = fps.min(MAX_FPS_LIMIT);
        (fps > 0).then(|| Self { interval: Duration::from_secs(1) / fps, last: None, size: None })
    }

    /// Frames a second this cap allows.
    pub fn fps(&self) -> u32 {
        let nanos = self.interval.as_nanos().max(1);
        u32::try_from(1_000_000_000 / nanos).unwrap_or(u32::MAX)
    }

    /// How long to wait before a frame of a window of `size` that starts `now`; `None` for none:
    /// the first frame, a resize, or the interval has passed. Every frame waits the same, a
    /// scrolled one too.
    pub(crate) fn wait(&self, now: Instant, size: egui::Vec2) -> Option<Duration> {
        if self.size != Some(size) {
            return None;
        }
        let elapsed = now.checked_duration_since(self.last?)?;
        self.interval.checked_sub(elapsed).filter(|wait| !wait.is_zero())
    }

    /// A frame of a window of `size` started at `at`.
    pub(crate) fn frame_started(&mut self, at: Instant, size: egui::Vec2) {
        self.last = Some(at);
        self.size = Some(size);
    }
}

/// What draws the window this start, as the desktop app chose it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Renderer {
    /// wgpu, on whatever adapter it found.
    Wgpu,
    /// OpenGL (glow).
    OpenGl,
    /// The desktop app's own painter on the processor, which presents only what changed.
    Software,
}

impl Renderer {
    /// The name the control channel reports (`ui.state.renderer`).
    pub fn name(self) -> &'static str {
        match self {
            Self::Wgpu => "wgpu",
            Self::OpenGl => "gl",
            Self::Software => "software",
        }
    }
}

/// The app's reduced-effects state. Only [`Self::saved_value`] is saved.
#[derive(Debug, Default)]
pub struct Effects {
    /// The override for this session (environment, control channel, command line).
    pub mode: ReducedEffects,
    /// Whether this start's adapter is a software rasterizer; `None` when no adapter was
    /// reported (OpenGL, tests, the web).
    software_renderer: Option<bool>,
    /// What saved settings said about the last start.
    last_start_software: bool,
    /// The value last handed to egui ([`Self::publish`]).
    published: Option<bool>,
    /// The frame cap while effects are reduced; the desktop app installs it.
    pub frame_cap: Option<FrameCap>,
    /// `PDFCRAFT_RENDER_THREADS`, which decides alone when set.
    pub render_threads: Option<usize>,
    /// What draws the window; `None` until the desktop app says (tests, the web).
    pub renderer: Option<Renderer>,
    /// Whether the desktop app's CPU painter draws the window ([`Self::use_cpu_painter`]).
    cpu_painter: bool,
    /// `PDFCRAFT_ZOOM_STRETCH`: the CPU painter stretches a zoomed page's old raster too.
    pub zoom_stretch: bool,
}

impl Effects {
    /// Whether effects are reduced now.
    pub fn reduced(&self) -> bool {
        match self.mode {
            ReducedEffects::On => true,
            ReducedEffects::Off => false,
            ReducedEffects::Auto => self.software_renderer == Some(true) || self.cpu_painter,
        }
    }

    /// The desktop app's CPU painter draws the window: effects are reduced as on a software
    /// rasterizer. No adapter is reported, so what is saved stays what the last wgpu start said;
    /// a later start on a graphics processor doesn't begin with reduced effects because of this one.
    pub fn use_cpu_painter(&mut self) {
        self.cpu_painter = true;
    }

    /// Whether a zoomed page shows its paper, rather than its old raster stretched, until the
    /// raster at the new scale arrives: on the CPU painter, unless [`Self::zoom_stretch`]. Over
    /// Remote Desktop every frame of a zoom is sent: a stretched raster is new picture content
    /// in each one, which the CPU paints texel by texel and the server encodes again, while
    /// blank paper is one flat fill, cheap to paint and to send. wgpu keeps stretching.
    pub fn zoom_shows_paper(&self) -> bool {
        self.cpu_painter && !self.zoom_stretch
    }

    /// The adapter of this start, as the desktop app found it.
    pub fn set_software_renderer(&mut self, cpu: bool) {
        self.software_renderer = Some(cpu);
    }

    /// This start's adapter, if one was reported.
    pub fn software_renderer(&self) -> Option<bool> {
        self.software_renderer
    }

    /// What to save: this start's adapter, or, when none was reported, what the last start
    /// said, so an OpenGL start doesn't forget it.
    pub(crate) fn saved_value(&self) -> bool {
        self.software_renderer.unwrap_or(self.last_start_software)
    }

    pub(crate) fn restore(&mut self, settings: &serde_json::Value) {
        self.last_start_software = saved(settings);
    }

    /// How many threads draw page pictures, `None` for the engine's own choice: the
    /// environment's, or fewer while effects are reduced ([`software_render_threads`]).
    pub fn render_thread_limit(&self, cores: usize) -> Option<usize> {
        self.render_threads.or_else(|| self.reduced().then(|| software_render_threads(cores)))
    }

    /// How long to wait before this frame: only while effects are reduced and a cap is installed.
    /// Records the frame, so call it once a frame, then wait. Returns `None` on the CPU painter,
    /// whose own event loop paces frames via `ControlFlow::WaitUntil` without blocking Windows
    /// message dispatch.
    pub(crate) fn frame_wait(&mut self, now: Instant, size: egui::Vec2) -> Option<Duration> {
        if self.cpu_painter {
            return None;
        }
        let reduced = self.reduced();
        let cap = self.frame_cap.as_mut()?;
        let wait = if reduced { cap.wait(now, size) } else { None };
        cap.frame_started(now + wait.unwrap_or_default(), size);
        wait
    }

    /// The cap's frames a second while it applies: while effects are reduced, or always on the CPU
    /// painter whose event loop paces frames independently of reduced effects.
    pub fn max_fps(&self) -> Option<u32> {
        self.frame_cap.as_ref().filter(|_| self.reduced() || self.cpu_painter).map(FrameCap::fps)
    }

    /// Hand the current state to egui's context, where the theme and the painting code read it
    /// ([`reduced`]). Also absorbs any frame-cap update published by the CPU painter's runner on a
    /// session change ([`set_frame_cap`]). True when reduced effects changed, so the theme is
    /// applied again.
    pub(crate) fn publish(&mut self, ctx: &egui::Context) -> bool {
        if let Some(fps) = ctx.data_mut(|d| d.remove_temp::<u32>(frame_cap_key())) {
            self.frame_cap = FrameCap::per_second(fps);
        }
        let reduced = self.reduced();
        if self.published == Some(reduced) {
            return false;
        }
        self.published = Some(reduced);
        ctx.data_mut(|d| d.insert_temp(key(), reduced));
        true
    }
}

/// Return the stable egui id holding whether effects are reduced.
fn key() -> egui::Id {
    egui::Id::unique("pdfcraft-reduced-effects")
}

/// Return the stable egui id holding a pending frame-cap update from the CPU painter's runner.
fn frame_cap_key() -> egui::Id {
    egui::Id::unique("pdfcraft-frame-cap")
}

/// Publish a new frame cap (`0` for uncapped) from the CPU painter's runner after its session
/// switches between remote and local; [`Effects::publish`] applies it on the next pass.
pub fn set_frame_cap(ctx: &egui::Context, fps: u32) {
    ctx.data_mut(|d| d.insert_temp(frame_cap_key(), fps));
}

fn idle_release_request_key() -> egui::Id {
    egui::Id::unique("pdfcraft-idle-release-request")
}

fn idle_release_retry_key() -> egui::Id {
    egui::Id::unique("pdfcraft-idle-release-retry")
}

/// Ask the app to release idle raster caches and park render pools on its next logic pass.
pub fn request_idle_release(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(idle_release_request_key(), true));
}

/// Take any pending idle-release request published by the software runner.
pub(crate) fn take_idle_release_request(ctx: &egui::Context) -> bool {
    ctx.data_mut(|d| d.remove_temp::<bool>(idle_release_request_key())).unwrap_or(false)
}

/// Record whether the app needs a retry delay after an idle-release pass (a render worker was
/// still mid-page).
pub(crate) fn set_idle_release_retry(ctx: &egui::Context, retry: Option<Duration>) {
    ctx.data_mut(|d| match retry {
        Some(delay) => {
            d.insert_temp(idle_release_retry_key(), delay);
        }
        None => {
            d.remove_temp::<Duration>(idle_release_retry_key());
        }
    });
}

/// Read and clear the retry delay reported by the app's idle-release pass.
pub fn take_idle_release_retry(ctx: &egui::Context) -> Option<Duration> {
    ctx.data_mut(|d| d.remove_temp::<Duration>(idle_release_retry_key()))
}

/// Whether effects are reduced, as last published ([`Effects::publish`]); false before that.
pub(crate) fn reduced(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(key())).unwrap_or(false)
}

/// Return the stable egui id holding whether this frame scrolled the pages.
fn scrolled_key() -> egui::Id {
    egui::Id::unique("pdfcraft-pages-scrolled")
}

/// The page view moved this frame; the diagnostics count the passes after one (`perf`).
pub(crate) fn note_scroll(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(scrolled_key(), true));
}

/// Whether the page view moved in the frame before; asked once at the start of a frame.
pub(crate) fn take_scrolled(ctx: &egui::Context) -> bool {
    ctx.data_mut(|d| d.remove_temp::<bool>(scrolled_key())).unwrap_or(false)
}

#[cfg(test)]
mod tests;
