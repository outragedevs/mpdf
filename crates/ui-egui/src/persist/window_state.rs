//! The window's saved size and place across starts. eframe stores them just before
//! `App::save`, from the window as it is at that moment, and that moment can be a bad one:
//!
//! - A minimized window has no size: Windows reports it as 0 × 0 at (-32000, -32000), and
//!   minimizing a maximized window clears winit's maximized flag. So a close while minimized
//!   stored a 0 × 0 window that was not maximized.
//! - eframe keeps the last normal geometry it stored while the window is maximized, so once an
//!   autosave ran while the window was minimized, every later save while maximized carried that
//!   0 × 0 as the size to restore to. The next start opened "maximized" with a tiny restore size
//!   (egui raises a stored size to 64 points), or at 1440 × 920 once it was repaired at runtime.
//! - A Remote Desktop session that is disconnected or logged off may leave the window without a
//!   size, without the window being reported minimized.
//! - An idle window is not autosaved, so a window maximized, moved or resized after the last
//!   autosave and then closed while minimized had nothing good stored for how it was shown.
//!
//! So the app notes each frame how the window is shown ([`WindowState::observe`]), and what
//! eframe stores is checked after each save: a size or place no shown window has, or flags read
//! from a minimized window, are replaced by those of the last time the window was shown (or of
//! the last good save). Settings stored badly before this check need nothing at the start:
//! eframe raises a stored size to 64 points and fits it to the screens, the window's minimum
//! size (`MIN_WINDOW_SIZE`) does the rest, and the first save after is repaired here.

use serde::{Deserialize, Serialize};

/// eframe's storage key for the window settings.
const WINDOW_KEY: &str = "window";
/// The size the window opens at without settings (apps/pdfcraft opens a first start at it too).
pub const DEFAULT_SIZE: egui::Vec2 = egui::vec2(1440.0, 920.0);
/// The smallest size, in points each way, a shown window has. A minimized window is 0 × 0. No
/// larger floor: sizes are stored divided by the interface zoom, which is the chosen interface
/// scale divided by the monitor's, and the window keeps the minimum size it was created with, so
/// a real window can be far smaller than `MIN_WINDOW_SIZE` in points.
const MIN_SIZE: f32 = 1.0;
/// Where Windows parks a minimized window, in pixels. Only this exact place is taken as off
/// screen: monitors arranged left of or above the main one have real negative positions.
const MINIMIZED_PLACE: egui::Pos2 = egui::pos2(-32000.0, -32000.0);

/// eframe's `WindowSettings` (egui-winit), as it stores them in RON: the fields read here, with
/// the same names and types, so a value written back is one eframe reads.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Stored {
    normal_geometry: Geometry,
    fullscreen: bool,
    maximized: bool,
}

/// eframe's `WindowGeometry`: the window's place and size when neither maximized nor full screen.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Geometry {
    outer_position_pixels: Option<egui::Pos2>,
    scale_factor: f32,
    inner_size_points: egui::Vec2,
}

impl Geometry {
    /// A size and place a shown window has: at least [`MIN_SIZE`], on a screen, finite.
    fn plausible(&self) -> bool {
        let size = self.inner_size_points;
        let size_ok = size.x.is_finite() && size.y.is_finite() && size.x >= MIN_SIZE && size.y >= MIN_SIZE;
        let place_ok = self.outer_position_pixels.is_none_or(|p| p.x.is_finite() && p.y.is_finite() && p != MINIMIZED_PLACE);
        size_ok && place_ok && self.scale_factor.is_finite() && self.scale_factor > 0.0
    }

    /// The default size, placed by the system.
    fn default_size(scale_factor: f32) -> Self {
        let scale_factor = if scale_factor.is_finite() && scale_factor > 0.0 { scale_factor } else { 1.0 };
        Geometry { outer_position_pixels: None, scale_factor, inner_size_points: DEFAULT_SIZE }
    }
}

fn parse(text: &str) -> Option<Stored> {
    ron::from_str(text).ok()
}

#[derive(Debug, Default)]
pub struct WindowState {
    /// The last stored settings whose normal size and place were good, as eframe wrote them.
    good: Option<String>,
    /// How the window was shown the last time it was shown at a real size. A save while
    /// minimized can't tell: minimizing clears winit's maximized flag, and an idle window is not
    /// autosaved, so it may have been maximized, moved or resized after the last good save.
    shown: Option<Flags>,
    /// The size and place of the window the last time it was shown at a real size, neither
    /// maximized nor full screen, in eframe's units.
    shown_normal: Option<Geometry>,
}

/// The maximized and full-screen flags of a shown window.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Flags {
    maximized: bool,
    fullscreen: bool,
}

impl WindowState {
    /// The settings the window started with: what to put back if the window is saved in a bad
    /// state before eframe stores a good one. Settings that are bad themselves are not kept.
    pub fn started_with(storage: Option<&dyn eframe::Storage>) -> Self {
        let good = storage.and_then(|s| s.get_string(WINDOW_KEY)).filter(|text| parse(text).is_some_and(|s| s.normal_geometry.plausible()));
        Self { good, shown: None, shown_normal: None }
    }

    /// Each frame: note how a window shown at a real size is shown. A minimized window, or one
    /// a disconnected Remote Desktop session shrank, says nothing about it. `zoom_factor` is
    /// egui's interface zoom, by which the viewport's rectangles are divided.
    ///
    /// Not on macOS: egui-winit doesn't update the maximized and minimized flags there while the
    /// app runs (they could deadlock), so a maximized window would pass for a normal one. There
    /// the last good save is all this goes by.
    pub fn observe(&mut self, info: &egui::ViewportInfo, zoom_factor: f32) {
        if cfg!(target_os = "macos") || info.minimized == Some(true) {
            return;
        }
        let Some(inner) = info.inner_rect else { return };
        let size = inner.size();
        if !(size.x.is_finite() && size.y.is_finite() && size.x >= MIN_SIZE && size.y >= MIN_SIZE) {
            return;
        }
        let flags = Flags { maximized: info.maximized == Some(true), fullscreen: info.fullscreen == Some(true) };
        self.shown = Some(flags);
        if flags.maximized || flags.fullscreen {
            return;
        }
        // As egui-winit's `WindowGeometry::from_window` computes it: the inner size in points
        // (the viewport's, also divided by the zoom) and the outer position in pixels.
        let Some(scale_factor) = info.native_pixels_per_point else { return };
        let pixels_per_point = zoom_factor * scale_factor;
        let outer_position_pixels = info.outer_rect.map(|r| (r.min.to_vec2() * pixels_per_point).round().to_pos2());
        let geometry = Geometry { outer_position_pixels, scale_factor, inner_size_points: size };
        if geometry.plausible() {
            self.shown_normal = Some(geometry);
        }
    }

    /// After eframe has stored the window: remember settings with a good size and place, and
    /// replace bad ones. `minimized` is whether the window is minimized, as far as the app knows;
    /// a minimized window that the app still thinks is shown is caught by its size and place.
    pub fn keep(&mut self, storage: &mut dyn eframe::Storage, minimized: bool) {
        let Some(text) = storage.get_string(WINDOW_KEY) else { return };
        let Some(now) = parse(&text) else {
            // A format this doesn't know (a newer eframe): leave it to eframe.
            return;
        };
        if !minimized && now.normal_geometry.plausible() {
            // eframe stores the window after applying the frame's viewport commands, so the flags
            // can be newer than the last frame's observation: they are how the window is shown now.
            self.shown = Some(Flags { maximized: now.maximized, fullscreen: now.fullscreen });
            if !(now.maximized || now.fullscreen) {
                // So is the size and place of a window shown at its normal size.
                self.shown_normal = Some(now.normal_geometry);
                self.good = Some(text);
                return;
            }
            // Maximized or full screen: eframe's size to restore to is the one from its last save
            // at the normal size, older than a resize the frames saw since. Keep the newer one.
            match self.shown_normal.clone() {
                Some(normal_geometry) if normal_geometry != now.normal_geometry => {
                    self.store(storage, Stored { normal_geometry, ..now });
                }
                _ => {
                    self.shown_normal = Some(now.normal_geometry);
                    self.good = Some(text);
                }
            }
            return;
        }
        let good = self.good.as_deref().and_then(parse);
        // The flags: a window shown maximized or full screen says so itself; otherwise they come
        // from the last time it was shown (minimizing clears the maximized flag), else from the
        // last good settings.
        let flags = if !minimized && (now.maximized || now.fullscreen) {
            // Newer than the last frame's observation, like a good save.
            let flags = Flags { maximized: now.maximized, fullscreen: now.fullscreen };
            self.shown = Some(flags);
            flags
        } else {
            self.shown
                .or(good.as_ref().map(|g| Flags { maximized: g.maximized, fullscreen: g.fullscreen }))
                .unwrap_or(Flags { maximized: false, fullscreen: false })
        };
        // The size and place to restore to: the last ones the window was shown at, else the last
        // good stored ones. Without either, a window that is neither maximized nor full screen
        // stores none, so the next start opens at the default size; one that is gets the
        // default size, placed by the system, to restore to.
        let normal_geometry = match self.shown_normal.clone().or(good.map(|g| g.normal_geometry)) {
            Some(geometry) => geometry,
            None if flags.maximized || flags.fullscreen => Geometry::default_size(now.normal_geometry.scale_factor),
            None => {
                storage.remove_string(WINDOW_KEY);
                return;
            }
        };
        self.store(storage, Stored { normal_geometry, fullscreen: flags.fullscreen, maximized: flags.maximized });
    }

    /// Store settings this put together, and take them as the last good ones.
    fn store(&mut self, storage: &mut dyn eframe::Storage, settings: Stored) {
        match ron::to_string(&settings) {
            Ok(text) => {
                storage.set_string(WINDOW_KEY, text.clone());
                self.good = Some(text);
            }
            Err(e) => {
                log::warn!("window settings: {e}");
                storage.remove_string(WINDOW_KEY);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::Storage as _;

    #[derive(Default)]
    struct Store(std::collections::HashMap<String, String>);

    impl eframe::Storage for Store {
        fn get_string(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }
        fn set_string(&mut self, key: &str, value: String) {
            self.0.insert(key.to_string(), value);
        }
        fn remove_string(&mut self, key: &str) {
            self.0.remove(key);
        }
        fn flush(&mut self) {}
    }

    /// As eframe 0.37 (mPDF's egui fork) writes them; copied from an `app.ron` of a Windows run.
    const SHOWN: &str = "(normal_geometry:(outer_position_pixels:Some((x:200.0,y:200.0)),scale_factor:1.0,inner_size_points:(x:1320.0,y:940.0)),fullscreen:false,maximized:false)";
    const SHOWN_MAXIMIZED: &str = "(normal_geometry:(outer_position_pixels:Some((x:200.0,y:200.0)),scale_factor:1.0,inner_size_points:(x:1320.0,y:940.0)),fullscreen:false,maximized:true)";
    /// A minimized window: winit reports it 0 × 0 at (-32000, -32000), and not maximized.
    const MINIMIZED: &str = "(normal_geometry:(outer_position_pixels:Some((x:-32000.0,y:-32000.0)),scale_factor:1.0,inner_size_points:(x:0.0,y:0.0)),fullscreen:false,maximized:false)";
    /// Maximized again after an autosave while minimized: eframe's kept normal size is the 0 × 0.
    const MAXIMIZED_WITH_BAD_RESTORE: &str = "(normal_geometry:(outer_position_pixels:Some((x:-32000.0,y:-32000.0)),scale_factor:1.0,inner_size_points:(x:0.0,y:0.0)),fullscreen:false,maximized:true)";
    /// A window without a size that is not reported minimized, as a disconnected Remote Desktop
    /// session may leave it.
    const DISCONNECTED: &str = "(normal_geometry:(outer_position_pixels:Some((x:0.0,y:0.0)),scale_factor:1.0,inner_size_points:(x:0.0,y:0.0)),fullscreen:false,maximized:false)";

    fn stored(store: &Store) -> Option<Stored> {
        store.get_string(WINDOW_KEY).as_deref().and_then(parse)
    }

    /// Save as eframe does: store the window as it is now, then the app's `save`.
    fn save(store: &mut Store, state: &mut WindowState, window: &str, minimized: bool) {
        store.set_string(WINDOW_KEY, window.into());
        state.keep(store, minimized);
    }

    #[test]
    fn the_fixtures_are_what_eframe_stores() {
        for text in [SHOWN, SHOWN_MAXIMIZED, MINIMIZED, MAXIMIZED_WITH_BAD_RESTORE, DISCONNECTED] {
            let parsed = parse(text).unwrap();
            assert_eq!(ron::to_string(&parsed).unwrap(), text, "written back as eframe writes it");
        }
    }

    /// Closing mPDF while it was minimized stored a 0 × 0 window off screen.
    #[test]
    fn a_minimized_window_keeps_the_last_shown_settings() {
        let mut store = Store::default();
        store.set_string(WINDOW_KEY, SHOWN.into());
        let mut state = WindowState::started_with(Some(&store));
        save(&mut store, &mut state, MINIMIZED, true);
        assert_eq!(store.get_string(WINDOW_KEY).as_deref(), Some(SHOWN));
        // Shown again and moved: that is what is kept from then on.
        let moved = SHOWN.replace("200.0", "300.0");
        save(&mut store, &mut state, &moved, false);
        save(&mut store, &mut state, MINIMIZED, true);
        assert_eq!(store.get_string(WINDOW_KEY), Some(moved));
    }

    /// The app's own "minimized" comes from the last frame, which can predate the minimize: the
    /// size and place alone show it.
    #[test]
    fn a_minimized_window_the_app_thinks_shown_keeps_the_last_shown_settings() {
        let mut store = Store::default();
        let mut state = WindowState::default();
        save(&mut store, &mut state, SHOWN_MAXIMIZED, false);
        save(&mut store, &mut state, MINIMIZED, false);
        assert_eq!(store.get_string(WINDOW_KEY).as_deref(), Some(SHOWN_MAXIMIZED), "maximized, as when last shown");
    }

    #[test]
    fn a_disconnected_session_keeps_the_last_shown_settings() {
        let mut store = Store::default();
        let mut state = WindowState::default();
        save(&mut store, &mut state, SHOWN, false);
        save(&mut store, &mut state, DISCONNECTED, false);
        assert_eq!(store.get_string(WINDOW_KEY).as_deref(), Some(SHOWN));
    }

    /// Minimized while maximized, autosaved, maximized again, closed: the start after opened
    /// maximized with a 64-point restore size.
    #[test]
    fn a_maximized_window_keeps_the_last_good_restore_size() {
        let mut store = Store::default();
        let mut state = WindowState::default();
        save(&mut store, &mut state, SHOWN_MAXIMIZED, false);
        save(&mut store, &mut state, MINIMIZED, true);
        save(&mut store, &mut state, MAXIMIZED_WITH_BAD_RESTORE, false);
        let now = stored(&store).unwrap();
        assert!(now.maximized);
        assert_eq!(now.normal_geometry, parse(SHOWN).unwrap().normal_geometry);
    }

    /// The viewport as egui-winit reports it, at scale 1 with no zoom: the outer rectangle at
    /// `at`, the inner one below an 8-pixel frame and a 31-pixel title bar.
    fn shown_at(maximized: bool, minimized: bool, at: egui::Pos2, size: egui::Vec2) -> egui::ViewportInfo {
        egui::ViewportInfo {
            maximized: Some(maximized),
            minimized: Some(minimized),
            fullscreen: Some(false),
            native_pixels_per_point: Some(1.0),
            outer_rect: Some(egui::Rect::from_min_size(at, size + egui::vec2(16.0, 39.0))),
            inner_rect: Some(egui::Rect::from_min_size(at + egui::vec2(8.0, 31.0), size)),
            ..Default::default()
        }
    }

    fn shown(maximized: bool, minimized: bool, size: egui::Vec2) -> egui::ViewportInfo {
        shown_at(maximized, minimized, egui::pos2(200.0, 200.0), size)
    }

    /// Moved and resized after the last save, then minimized and closed before the next
    /// autosave (an idle window is not autosaved): the start after uses the new size and place.
    #[test]
    #[cfg_attr(target_os = "macos", ignore = "`observe` does nothing on macOS")]
    fn a_window_resized_after_the_last_save_keeps_its_new_size() {
        let mut store = Store::default();
        let mut state = WindowState::default();
        state.observe(&shown(false, false, egui::vec2(1320.0, 940.0)), 1.0);
        save(&mut store, &mut state, SHOWN, false);
        state.observe(&shown_at(false, false, egui::pos2(300.0, 150.0), egui::vec2(1084.0, 761.0)), 1.0);
        state.observe(&shown_at(false, true, egui::pos2(-32000.0, -32000.0), egui::Vec2::ZERO), 1.0);
        save(&mut store, &mut state, MINIMIZED, true);
        let now = stored(&store).unwrap();
        assert!(!now.maximized);
        assert_eq!(now.normal_geometry.outer_position_pixels, Some(egui::pos2(300.0, 150.0)));
        assert_eq!(now.normal_geometry.inner_size_points, egui::vec2(1084.0, 761.0));
    }

    /// The viewport's rectangles are divided by the interface zoom; eframe stores the inner size
    /// divided by it too, but the position in pixels.
    #[test]
    #[cfg_attr(target_os = "macos", ignore = "`observe` does nothing on macOS")]
    fn an_observed_place_is_stored_in_pixels() {
        let mut store = Store::default();
        let mut state = WindowState::default();
        let mut info = shown_at(false, false, egui::pos2(150.0, 75.0), egui::vec2(600.0, 400.0));
        info.native_pixels_per_point = Some(1.5);
        state.observe(&info, 2.0);
        save(&mut store, &mut state, MINIMIZED, true);
        let now = stored(&store).unwrap();
        assert_eq!(now.normal_geometry.outer_position_pixels, Some(egui::pos2(450.0, 225.0)));
        assert_eq!(now.normal_geometry.inner_size_points, egui::vec2(600.0, 400.0));
        assert_eq!(now.normal_geometry.scale_factor, 1.5);
    }

    /// Saved while shown at a normal size, then maximized, minimized and closed before the next
    /// autosave: the start after should be maximized, restoring to the saved size.
    #[test]
    #[cfg_attr(target_os = "macos", ignore = "`observe` does nothing on macOS")]
    fn a_window_maximized_after_the_last_save_stays_maximized() {
        let mut store = Store::default();
        let mut state = WindowState::default();
        state.observe(&shown(false, false, egui::vec2(1320.0, 940.0)), 1.0);
        save(&mut store, &mut state, SHOWN, false);
        state.observe(&shown(true, false, egui::vec2(1920.0, 1040.0)), 1.0);
        // Minimized: winit reports it neither maximized nor of any size, which changes nothing.
        state.observe(&shown(false, true, egui::Vec2::ZERO), 1.0);
        state.observe(&shown(false, false, egui::Vec2::ZERO), 1.0);
        save(&mut store, &mut state, MINIMIZED, true);
        assert_eq!(store.get_string(WINDOW_KEY).as_deref(), Some(SHOWN_MAXIMIZED));
    }

    /// Maximized and minimized before the first autosave, then closed: there is no saved size,
    /// so it opens maximized and restores to the default size.
    #[test]
    #[cfg_attr(target_os = "macos", ignore = "`observe` does nothing on macOS")]
    fn a_window_maximized_before_any_save_stays_maximized() {
        let mut store = Store::default();
        let mut state = WindowState::started_with(Some(&store));
        state.observe(&shown(true, false, egui::vec2(1920.0, 1040.0)), 1.0);
        save(&mut store, &mut state, MINIMIZED, true);
        let now = stored(&store).unwrap();
        assert!(now.maximized);
        assert_eq!(now.normal_geometry.inner_size_points, DEFAULT_SIZE);
        assert_eq!(now.normal_geometry.outer_position_pixels, None);
    }

    /// Shown maximized, restored to a normal size, minimized: the start after is not maximized.
    #[test]
    #[cfg_attr(target_os = "macos", ignore = "`observe` does nothing on macOS")]
    fn a_window_restored_after_the_last_save_is_not_maximized() {
        let mut store = Store::default();
        let mut state = WindowState::default();
        state.observe(&shown(true, false, egui::vec2(1920.0, 1040.0)), 1.0);
        save(&mut store, &mut state, SHOWN_MAXIMIZED, false);
        state.observe(&shown(false, false, egui::vec2(1320.0, 940.0)), 1.0);
        save(&mut store, &mut state, MINIMIZED, true);
        assert_eq!(store.get_string(WINDOW_KEY).as_deref(), Some(SHOWN));
    }

    /// Maximized or moved by a command in the frame before an autosave, then minimized before
    /// another frame: the save is newer than what the frame saw.
    #[test]
    fn a_save_newer_than_the_last_frame_wins() {
        let mut store = Store::default();
        let mut state = WindowState::default();
        state.observe(&shown(false, false, egui::vec2(1320.0, 940.0)), 1.0);
        save(&mut store, &mut state, SHOWN_MAXIMIZED, false);
        save(&mut store, &mut state, MINIMIZED, true);
        assert_eq!(store.get_string(WINDOW_KEY).as_deref(), Some(SHOWN_MAXIMIZED));
        let moved = SHOWN.replace("200.0", "300.0");
        save(&mut store, &mut state, &moved, false);
        save(&mut store, &mut state, MINIMIZED, true);
        assert_eq!(store.get_string(WINDOW_KEY), Some(moved));
    }

    /// Resized, then maximized before the next autosave: eframe stores the size to restore to
    /// from its last save at the normal size, which is older than the resize.
    #[test]
    #[cfg_attr(target_os = "macos", ignore = "`observe` does nothing on macOS")]
    fn a_window_resized_then_maximized_restores_to_the_new_size() {
        let mut store = Store::default();
        let mut state = WindowState::default();
        state.observe(&shown(false, false, egui::vec2(1320.0, 940.0)), 1.0);
        save(&mut store, &mut state, SHOWN, false);
        state.observe(&shown_at(false, false, egui::pos2(300.0, 150.0), egui::vec2(1084.0, 761.0)), 1.0);
        state.observe(&shown(true, false, egui::vec2(1920.0, 1040.0)), 1.0);
        save(&mut store, &mut state, SHOWN_MAXIMIZED, false);
        let resized = "(normal_geometry:(outer_position_pixels:Some((x:300.0,y:150.0)),scale_factor:1.0,inner_size_points:(x:1084.0,y:761.0)),fullscreen:false,maximized:true)";
        assert_eq!(store.get_string(WINDOW_KEY).as_deref(), Some(resized));
        save(&mut store, &mut state, MINIMIZED, true);
        assert_eq!(store.get_string(WINDOW_KEY).as_deref(), Some(resized));
        // Saved maximized again, with eframe's older size: still the new one.
        save(&mut store, &mut state, SHOWN_MAXIMIZED, false);
        assert_eq!(store.get_string(WINDOW_KEY).as_deref(), Some(resized));
    }

    /// Maximized by a command before an autosave that carried eframe's bad restore size, then
    /// minimized before another frame: still maximized.
    #[test]
    fn a_repaired_maximized_save_is_newer_than_the_last_frame() {
        let mut store = Store::default();
        let mut state = WindowState::default();
        state.observe(&shown(false, false, egui::vec2(1320.0, 940.0)), 1.0);
        save(&mut store, &mut state, SHOWN, false);
        save(&mut store, &mut state, MAXIMIZED_WITH_BAD_RESTORE, false);
        save(&mut store, &mut state, MINIMIZED, true);
        assert_eq!(store.get_string(WINDOW_KEY).as_deref(), Some(SHOWN_MAXIMIZED));
    }

    /// A disconnected session's window without a size says nothing about how it was shown.
    #[test]
    #[cfg_attr(target_os = "macos", ignore = "`observe` does nothing on macOS")]
    fn a_tiny_window_is_not_taken_as_shown() {
        let mut store = Store::default();
        let mut state = WindowState::default();
        state.observe(&shown(true, false, egui::vec2(1920.0, 1040.0)), 1.0);
        save(&mut store, &mut state, SHOWN_MAXIMIZED, false);
        state.observe(&shown(false, false, egui::Vec2::ZERO), 1.0);
        save(&mut store, &mut state, DISCONNECTED, false);
        assert_eq!(store.get_string(WINDOW_KEY).as_deref(), Some(SHOWN_MAXIMIZED));
    }

    #[test]
    fn a_maximized_window_with_no_good_size_restores_to_the_default() {
        let mut store = Store::default();
        let mut state = WindowState::default();
        save(&mut store, &mut state, MAXIMIZED_WITH_BAD_RESTORE, false);
        let now = stored(&store).unwrap();
        assert!(now.maximized);
        assert_eq!(now.normal_geometry.inner_size_points, DEFAULT_SIZE);
        assert_eq!(now.normal_geometry.outer_position_pixels, None);
    }

    #[test]
    fn with_nothing_shown_yet_a_minimized_save_stores_no_window() {
        let mut store = Store::default();
        let mut state = WindowState::started_with(Some(&store));
        save(&mut store, &mut state, MINIMIZED, true);
        assert_eq!(store.get_string(WINDOW_KEY), None, "the next start opens at the default size");
    }

    /// Settings stored badly before this check are not what a minimized close puts back.
    #[test]
    fn bad_settings_at_start_are_not_kept() {
        let mut store = Store::default();
        store.set_string(WINDOW_KEY, DISCONNECTED.into());
        let mut state = WindowState::started_with(Some(&store));
        save(&mut store, &mut state, MINIMIZED, true);
        assert_eq!(store.get_string(WINDOW_KEY), None);
    }

    /// A small window is a real one: created at 50 % interface scale on a 200 % monitor, then
    /// shown at 300 % on a 100 % monitor, the 480 × 520 minimum is 40 × 43 points.
    #[test]
    fn a_small_window_at_a_large_zoom_is_real() {
        let mut store = Store::default();
        let mut state = WindowState::default();
        let zoomed = SHOWN.replace("x:1320.0,y:940.0", "x:40.0,y:43.333332");
        save(&mut store, &mut state, &zoomed, false);
        save(&mut store, &mut state, MINIMIZED, true);
        assert_eq!(store.get_string(WINDOW_KEY), Some(zoomed));
    }

    /// Monitors far left of the main one have large negative positions, and those are real.
    #[test]
    fn a_window_far_left_of_the_main_monitor_is_real() {
        let mut store = Store::default();
        let mut state = WindowState::default();
        let far = SHOWN.replace("x:200.0,y:200.0", "x:-20480.0,y:-1200.0");
        save(&mut store, &mut state, &far, false);
        save(&mut store, &mut state, MINIMIZED, true);
        assert_eq!(store.get_string(WINDOW_KEY), Some(far));
    }

    #[test]
    fn settings_in_an_unknown_format_are_left_alone() {
        let mut store = Store::default();
        let mut state = WindowState::default();
        save(&mut store, &mut state, "(something:new)", true);
        assert_eq!(store.get_string(WINDOW_KEY).as_deref(), Some("(something:new)"));
    }
}
