//! Where the pointer is when the windowing layer doesn't say: while files are dragged over the
//! window (it reports that a file hovers, but not where, and sends no pointer moves until the drag
//! ends), and when the wheel turns after switching back to the window (no move is sent until the
//! mouse moves, #1518). The system has to be asked.

/// The pointer in this window's coordinates (egui points), when the system can tell.
#[cfg(target_os = "macos")]
pub(crate) fn in_window(ctx: &egui::Context) -> Option<egui::Pos2> {
    use objc2_app_kit::{NSEvent, NSScreen};
    // AppKit's screen list is only for the main thread (where egui runs).
    let mtm = objc2::MainThreadMarker::new()?;
    // Screen coordinates start at the bottom-left of the first screen; windows at their top-left.
    let top = NSScreen::screens(mtm).firstObject()?.frame().size.height;
    let pointer = NSEvent::mouseLocation();
    let inner = ctx.input(|i| i.viewport().inner_rect)?;
    // egui's points are the system's, divided by the zoom factor.
    let zoom = ctx.zoom_factor().max(0.01) as f64;
    let (x, y) = (pointer.x / zoom, (top - pointer.y) / zoom);
    let pos = egui::pos2(x as f32 - inner.min.x, y as f32 - inner.min.y);
    (pos.x.is_finite() && pos.y.is_finite()).then_some(pos)
}

/// The pointer in this window's coordinates (egui points), when the system can tell.
#[cfg(windows)]
pub(crate) fn in_window(ctx: &egui::Context) -> Option<egui::Pos2> {
    // Physical screen pixels, whatever this thread's DPI awareness.
    let pointer = winsafe::GetPhysicalCursorPos().ok()?;
    let inner = ctx.input(|i| i.viewport().inner_rect)?;
    // egui places the window in points: physical pixels over the pixels per point (zoom included).
    let ppp = ctx.pixels_per_point();
    if !(ppp.is_finite() && ppp > 0.0) {
        return None;
    }
    let pos = egui::pos2(pointer.x as f32 / ppp - inner.min.x, pointer.y as f32 / ppp - inner.min.y);
    (pos.x.is_finite() && pos.y.is_finite()).then_some(pos)
}

#[cfg(not(any(target_os = "macos", windows)))]
pub(crate) fn in_window(_ctx: &egui::Context) -> Option<egui::Pos2> {
    None
}

/// Offset subtracted from the cursor drop point so a newly torn-off window's tab bar lands
/// directly under the cursor instead of starting below and to the right of it.
const TEAR_OFF_TAB_OFFSET: egui::Vec2 = egui::vec2(48.0, 16.0);

fn tab_drag_active_id() -> egui::Id {
    egui::Id::unique("pdfcraft-tab-drag-active")
}

/// Record whether a tab strip currently has an active drag in progress so [`finish_lost_tab_drag`]
/// can synthesize a missing release if `CursorLeft` (`PointerGone`) caused the windowing layer to
/// drop the native mouse-up event.
pub(crate) fn set_tab_drag_active(ctx: &egui::Context, active: bool) {
    ctx.data_mut(|d| {
        if active {
            d.insert_temp(tab_drag_active_id(), true);
        } else {
            d.remove::<bool>(tab_drag_active_id());
        }
    });
}

/// Whether the OS primary mouse button is currently held down (accounting for swapped mouse
/// buttons on Windows), or `None` when the platform / test environment does not query it.
#[cfg(all(windows, not(test)))]
fn primary_button_down() -> Option<bool> {
    let swapped = winsafe::GetSystemMetrics(winsafe::co::SM::SWAPBUTTON) != 0;
    let vk = if swapped { winsafe::co::VK::RBUTTON } else { winsafe::co::VK::LBUTTON };
    Some(winsafe::GetAsyncKeyState(vk))
}

#[cfg(all(target_os = "macos", not(test)))]
fn primary_button_down() -> Option<bool> {
    Some((objc2_app_kit::NSEvent::pressedMouseButtons() & 1) != 0)
}

#[cfg(any(test, not(any(target_os = "macos", windows))))]
fn primary_button_down() -> Option<bool> {
    None
}

/// If a tab drag is active and the physical primary button is already released without egui
/// having received a `PointerButton { pressed: false }` (e.g. `CursorLeft` cleared `egui-winit`'s
/// pointer position before the button went up), synthesize a move + release at the pointer's
/// current window-relative position so the drag completes cleanly instead of staying stuck.
pub(crate) fn release_lost_tab_drag(
    raw: &mut egui::RawInput,
    active: bool,
    last_pos: Option<egui::Pos2>,
    button_down: impl FnOnce() -> Option<bool>,
    system_pos: impl FnOnce() -> Option<egui::Pos2>,
) -> bool {
    if !active {
        return false;
    }
    let has_release = raw.events.iter().any(|e| matches!(e, egui::Event::PointerButton { button: egui::PointerButton::Primary, pressed: false, .. }));
    if has_release || button_down() != Some(false) {
        return false;
    }
    let Some(pos) = system_pos().or(last_pos).filter(|p| p.x.is_finite() && p.y.is_finite()) else {
        return false;
    };
    raw.events.push(egui::Event::PointerMoved(pos));
    raw.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    true
}

/// Called from `PdfCraftApp::raw_input_hook`: finishes a tab drag whose native mouse-up was lost
/// after `CursorLeft` (`PointerGone`).
pub(crate) fn finish_lost_tab_drag(ctx: &egui::Context, raw: &mut egui::RawInput) {
    let active = ctx.data(|d| d.get_temp::<bool>(tab_drag_active_id())).unwrap_or(false);
    if !active {
        return;
    }
    let last_pos = ctx.pointer_latest_pos();
    if release_lost_tab_drag(raw, active, last_pos, primary_button_down, || in_window(ctx)) {
        set_tab_drag_active(ctx, false);
    }
}

/// The pointer's desktop screen coordinates (in the unit `--window-pos` expects on this platform)
/// together with the work area of the monitor containing that cursor point, so subtracting the
/// tab-bar offset never pushes a drop near a monitor's left/top edge back onto the previous screen.
#[cfg(all(windows, not(test)))]
fn screen_cursor_and_monitor(_ctx: &egui::Context) -> Option<(egui::Pos2, Option<egui::Rect>)> {
    let pointer = winsafe::GetPhysicalCursorPos().ok()?;
    let pos = egui::pos2(pointer.x as f32, pointer.y as f32);
    if !(pos.x.is_finite() && pos.y.is_finite()) {
        return None;
    }
    let monitor = winsafe::HMONITOR::MonitorFromPoint(pointer, winsafe::co::MONITOR::DEFAULTTONEAREST).GetMonitorInfo().ok().map(|mi| {
        let r = mi.rcWork;
        egui::Rect::from_min_max(egui::pos2(r.left as f32, r.top as f32), egui::pos2(r.right as f32, r.bottom as f32))
    });
    Some((pos, monitor))
}

#[cfg(all(target_os = "macos", not(test)))]
fn screen_cursor_and_monitor(_ctx: &egui::Context) -> Option<(egui::Pos2, Option<egui::Rect>)> {
    use objc2_app_kit::{NSEvent, NSScreen};
    let mtm = objc2::MainThreadMarker::new()?;
    let screens = NSScreen::screens(mtm);
    let top = screens.firstObject()?.frame().size.height;
    let pointer = NSEvent::mouseLocation();
    let pos = egui::pos2(pointer.x as f32, (top - pointer.y) as f32);
    if !(pos.x.is_finite() && pos.y.is_finite()) {
        return None;
    }
    let mut monitor = None;
    for screen in screens {
        let f = screen.frame();
        if pointer.x >= f.origin.x && pointer.x < f.origin.x + f.size.width && pointer.y >= f.origin.y && pointer.y < f.origin.y + f.size.height {
            let v = screen.visibleFrame();
            monitor = Some(egui::Rect::from_min_max(
                egui::pos2(v.origin.x as f32, (top - (v.origin.y + v.size.height)) as f32),
                egui::pos2((v.origin.x + v.size.width) as f32, (top - v.origin.y) as f32),
            ));
            break;
        }
    }
    Some((pos, monitor))
}

#[cfg(any(test, not(any(target_os = "macos", windows))))]
fn screen_cursor_and_monitor(_ctx: &egui::Context) -> Option<(egui::Pos2, Option<egui::Rect>)> {
    None
}

/// Pure helper computing a new window's `--window-pos` from either an OS-queried desktop cursor
/// coordinate (plus the work area of the monitor containing that cursor) or the current window's
/// viewport `inner_rect` + window-local `local_pos`.
/// `offset_scale` is `pixels_per_point` on Windows (physical pixels) and `1.0` on macOS/Linux.
fn compute_drop_window_position(
    os_screen: Option<egui::Pos2>,
    monitor_bounds: Option<egui::Rect>,
    inner_rect: Option<egui::Rect>,
    local_pos: egui::Pos2,
    offset_scale: f32,
) -> Option<egui::Pos2> {
    let scale = if offset_scale.is_finite() && offset_scale > 0.0 { offset_scale } else { 1.0 };
    let offset = TEAR_OFF_TAB_OFFSET * scale;
    let cursor = os_screen.or_else(|| {
        let inner = inner_rect?;
        if !(local_pos.x.is_finite() && local_pos.y.is_finite()) {
            return None;
        }
        let pos = (inner.min + local_pos.to_vec2()) * scale;
        (pos.x.is_finite() && pos.y.is_finite()).then_some(pos)
    })?;
    let mut placed = cursor - offset;
    if let Some(bounds) = monitor_bounds.filter(|b| b.is_positive()) {
        let max_x = (bounds.right() - 1.0).max(bounds.left());
        let max_y = (bounds.bottom() - 1.0).max(bounds.top());
        placed.x = placed.x.clamp(bounds.left(), max_x);
        placed.y = placed.y.clamp(bounds.top(), max_y);
    }
    (placed.x.is_finite() && placed.y.is_finite()).then_some(placed)
}

/// Top-left desktop position (`--window-pos`) for a tab torn off at window-local `local_pos`.
pub(crate) fn drop_window_position(ctx: &egui::Context, local_pos: egui::Pos2) -> Option<egui::Pos2> {
    let inner = ctx.input(|i| i.viewport().inner_rect);
    let offset_scale = if cfg!(windows) { ctx.pixels_per_point() } else { 1.0 };
    let (os_screen, monitor_bounds) = match screen_cursor_and_monitor(ctx) {
        Some((pos, bounds)) => (Some(pos), bounds),
        None => (None, None),
    };
    compute_drop_window_position(os_screen, monitor_bounds, inner, local_pos, offset_scale)
}

/// Wheel input with no known pointer: after Alt+Tab back to the window, the windowing layer sends
/// no pointer move until the mouse moves, so egui doesn't know what is under the pointer and the
/// wheel scrolls nothing (#1518). When `raw` turns the wheel, has no pointer move of its own and
/// egui knows no pointer position (`known`), the pointer from `system` is put first, if it is
/// inside the window's `size` (egui points).
pub(crate) fn locate_wheel(raw: &mut egui::RawInput, known: bool, size: egui::Vec2, system: impl FnOnce() -> Option<egui::Pos2>) {
    let wheel = raw.events.iter().any(|e| matches!(e, egui::Event::MouseWheel { .. }));
    let moved = raw.events.iter().any(|e| matches!(e, egui::Event::PointerMoved(_) | egui::Event::PointerGone));
    if !wheel || moved || known {
        return;
    }
    if let Some(pos) = system().filter(|p| egui::Rect::from_min_size(egui::Pos2::ZERO, size).contains(*p)) {
        raw.events.insert(0, egui::Event::PointerMoved(pos));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wheel() -> egui::Event {
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: egui::vec2(0.0, -1.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
            source: egui::MouseWheelSource::Unknown,
        }
    }

    fn located(events: Vec<egui::Event>, known: bool, system: Option<egui::Pos2>) -> Vec<egui::Event> {
        let mut raw = egui::RawInput { events, ..Default::default() };
        locate_wheel(&mut raw, known, egui::vec2(800.0, 600.0), || system);
        raw.events
    }

    #[test]
    fn a_wheel_with_no_known_pointer_asks_the_system_where_it_is() {
        let at = egui::pos2(300.0, 200.0);
        // After Alt+Tab back: the wheel turns, nothing moved, egui knows no pointer.
        assert_eq!(located(vec![wheel()], false, Some(at)), vec![egui::Event::PointerMoved(at), wheel()]);
        // Otherwise nothing is added: egui knows the pointer, the frame moves it itself, there is
        // no wheel, the system can't tell, or the pointer is outside the window.
        assert_eq!(located(vec![wheel()], true, Some(at)), vec![wheel()]);
        let moved = egui::Event::PointerMoved(egui::pos2(1.0, 1.0));
        assert_eq!(located(vec![moved.clone(), wheel()], false, Some(at)), vec![moved, wheel()]);
        assert_eq!(located(vec![egui::Event::PointerGone, wheel()], false, Some(at)), vec![egui::Event::PointerGone, wheel()]);
        assert_eq!(
            located(
                vec![egui::Event::Key { key: egui::Key::A, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }],
                false,
                Some(at)
            )
            .len(),
            1
        );
        assert_eq!(located(vec![wheel()], false, None), vec![wheel()]);
        assert_eq!(located(vec![wheel()], false, Some(egui::pos2(900.0, 200.0))), vec![wheel()]);
        assert_eq!(located(vec![wheel()], false, Some(egui::pos2(f32::NAN, 0.0))), vec![wheel()]);
    }

    #[test]
    fn drop_window_position_offsets_cursor_for_tab_bar_and_handles_missing_geometry() {
        // OS-provided screen position wins and applies the scaled tab-bar offset (e.g. Windows 150%).
        assert_eq!(
            compute_drop_window_position(Some(egui::pos2(-1200.0, 200.0)), None, None, egui::pos2(0.0, 0.0), 1.5),
            Some(egui::pos2(-1272.0, 176.0))
        );
        // Dropping 30 px inside a second monitor's left edge (`x = 1950` on `[1920, 3840)`) clamps
        // the offset inside that destination monitor instead of snapping back onto monitor 1.
        let right_monitor = egui::Rect::from_min_max(egui::pos2(1920.0, 0.0), egui::pos2(3840.0, 1080.0));
        assert_eq!(
            compute_drop_window_position(Some(egui::pos2(1950.0, 10.0)), Some(right_monitor), None, egui::pos2(0.0, 0.0), 1.0),
            Some(egui::pos2(1920.0, 0.0))
        );
        // Without an OS cursor query, viewport inner_rect + window-local drag coordinates are used.
        let inner = egui::Rect::from_min_size(egui::pos2(100.0, 50.0), egui::vec2(800.0, 600.0));
        assert_eq!(compute_drop_window_position(None, None, Some(inner), egui::pos2(900.0, 100.0), 1.0), Some(egui::pos2(952.0, 134.0)));
        // Missing viewport geometry or non-finite coordinates cleanly yield None (OS chooses position).
        assert_eq!(compute_drop_window_position(None, None, None, egui::pos2(900.0, 100.0), 1.0), None);
        assert_eq!(compute_drop_window_position(None, None, Some(inner), egui::pos2(f32::NAN, 100.0), 1.0), None);
    }

    #[test]
    fn lost_tab_drag_release_synthesizes_move_and_button_up_after_cursor_left() {
        let outside = egui::pos2(1500.0, 200.0);
        // Active drag + physical button already released + no release event in `raw` -> synthesized.
        let mut raw = egui::RawInput { events: vec![egui::Event::PointerGone], ..Default::default() };
        assert!(release_lost_tab_drag(&mut raw, true, Some(egui::pos2(100.0, 20.0)), || Some(false), || Some(outside)));
        assert_eq!(
            raw.events,
            vec![
                egui::Event::PointerGone,
                egui::Event::PointerMoved(outside),
                egui::Event::PointerButton { pos: outside, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE },
            ]
        );
        // Button still down, inactive drag, or release already present -> untouched.
        let mut raw_held = egui::RawInput::default();
        assert!(!release_lost_tab_drag(&mut raw_held, true, None, || Some(true), || Some(outside)));
        assert!(raw_held.events.is_empty());
        let mut raw_inactive = egui::RawInput::default();
        assert!(!release_lost_tab_drag(&mut raw_inactive, false, None, || Some(false), || Some(outside)));
        assert!(raw_inactive.events.is_empty());
    }
}
