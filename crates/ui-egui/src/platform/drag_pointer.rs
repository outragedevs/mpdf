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

fn tab_drag_recovery_id() -> egui::Id {
    egui::Id::unique("pdfcraft-tab-drag-recovery")
}

fn frame_escape_id() -> egui::Id {
    egui::Id::unique("pdfcraft-frame-escape-pressed")
}

fn primary_press_mouse_id() -> egui::Id {
    egui::Id::unique("pdfcraft-primary-press-mouse")
}

fn recovered_cancel_id() -> egui::Id {
    egui::Id::unique("pdfcraft-tab-drag-recovered-cancel")
}

/// Whether lost-release recovery cancelled a stuck drag this frame because the pointer had already
/// re-entered the window after an outside mouse-up (so the true drop location is unknown).
pub(crate) fn recovered_drag_cancelled(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(recovered_cancel_id())).unwrap_or(false)
}

/// Whether an active tab drag has received `CursorLeft` (`Event::PointerGone`) without returning
/// inside the window yet.
pub(crate) fn tab_drag_pointer_gone(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<TabDragRecovery>(tab_drag_recovery_id())).is_some_and(|s| s.active_places != 0 && s.pointer_gone)
}

/// Outcome of [`step_lost_tab_drag`] for one input frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LostDragOutcome {
    /// No synthetic release was needed.
    None,
    /// Pointer remained outside after `PointerGone`; synthesized move + release to commit the drop.
    SynthesizedDrop,
    /// Pointer had already re-entered before the lost outside release was noticed; synthesized a
    /// release only to clear egui's stuck held-button state, and `tab_drag` must cancel without
    /// committing a drop at the new inside position.
    SynthesizedCancel,
}

/// Update whether the most recent primary button press originated from a physical mouse (never
/// from touch), so even a fast flick that leaves the window and releases before egui recognizes
/// the drag still arms lost-release recovery for mouse drags while leaving touch drags alone.
pub(crate) fn record_primary_press_source(events: &[egui::Event], any_touches: bool, press_was_mouse: &mut bool) {
    let saw_touch = any_touches || events.iter().any(|e| matches!(e, egui::Event::Touch { .. }));
    if saw_touch {
        *press_was_mouse = false;
        return;
    }
    for event in events {
        if let egui::Event::PointerButton { button: egui::PointerButton::Primary, pressed, .. } = event {
            *press_was_mouse = *pressed;
        }
    }
}

/// Record whether `Key::Escape` was pressed this frame before application shortcuts can consume it
/// (works in both real windows and headless `egui_kittest` harnesses that skip `raw_input_hook`).
pub(crate) fn record_frame_escape(ctx: &egui::Context) {
    let escape = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    ctx.data_mut(|d| d.insert_temp(frame_escape_id(), escape));
}

/// Whether `Key::Escape` was pressed in this frame before application shortcuts could consume it.
pub(crate) fn escape_pressed_this_frame(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(frame_escape_id())).unwrap_or(false)
}

/// Fold `events` into `pointer_gone`: `PointerGone` sets it, while a pointer move or button
/// inside `window` clears it (out-of-window moves after `CursorLeft` keep it armed).
fn advance_pointer_gone(events: &[egui::Event], window: egui::Rect, pointer_gone: &mut bool) {
    for event in events {
        match event {
            egui::Event::PointerGone => {
                *pointer_gone = true;
            }
            egui::Event::PointerMoved(pos) if window.is_positive() && window.contains(*pos) => {
                *pointer_gone = false;
            }
            egui::Event::PointerButton { button: egui::PointerButton::Primary, pressed: false, .. } => {
                *pointer_gone = false;
            }
            egui::Event::PointerButton { pos, .. } if window.is_positive() && window.contains(*pos) => {
                *pointer_gone = false;
            }
            _ => {}
        }
    }
}

/// Per-context tracking for lost mouse-up recovery during tab drags.
///
/// Synthetic releases only fire when a drag was started with the physical primary mouse button
/// (never for touch drags, where `GetAsyncKeyState` reports the mouse as unpressed) AND after
/// `CursorLeft` (`Event::PointerGone`) cleared egui's pointer state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TabDragRecovery {
    /// Bitmask of strips (`1` = main, `2` = second) currently dragging a tab.
    pub(crate) active_places: u8,
    /// Observed the physical primary mouse button held with no active touch contact during this drag.
    pub(crate) mouse_held: bool,
    /// `Event::PointerGone` was delivered without a subsequent pointer move/button inside the window.
    pub(crate) pointer_gone: bool,
    /// The drag was already past the tear-off threshold while the primary button was still held,
    /// so a lost release outside the window may commit the tear-off rather than cancelling.
    pub(crate) armed_tear_off: bool,
}

/// Record whether the active primary tab drag is currently armed past the tear-off threshold
/// (showing the "Open in new window" hint while the button is still held).
pub(crate) fn set_tab_drag_armed(ctx: &egui::Context, armed: bool) {
    ctx.data_mut(|d| {
        if let Some(mut state) = d.get_temp::<TabDragRecovery>(tab_drag_recovery_id())
            && state.active_places != 0
        {
            state.armed_tear_off = armed;
            d.insert_temp(tab_drag_recovery_id(), state);
        }
    });
}

/// Record whether strip `place_bit` (`1` = main, `2` = second) currently has an active tab drag so
/// [`finish_lost_tab_drag`] can synthesize a missing mouse release after `CursorLeft` (`PointerGone`).
pub(crate) fn set_tab_drag_active(ctx: &egui::Context, place_bit: u8, active: bool) {
    let window = ctx.content_rect();
    let (any_touches, frame_pointer_gone) = ctx.input(|i| {
        let mut gone = false;
        advance_pointer_gone(&i.events, window, &mut gone);
        let saw_touch = i.any_touches() || i.events.iter().any(|e| matches!(e, egui::Event::Touch { .. }));
        (saw_touch, gone)
    });
    let button_down = active.then(primary_button_down).flatten();
    ctx.data_mut(|d| {
        let press_was_mouse = d.get_temp::<bool>(primary_press_mouse_id()).unwrap_or(false);
        let mut state = d.get_temp::<TabDragRecovery>(tab_drag_recovery_id()).unwrap_or_default();
        if active {
            let was_inactive = state.active_places == 0;
            state.active_places |= place_bit;
            if was_inactive && frame_pointer_gone {
                state.pointer_gone = true;
            }
            if any_touches {
                state.mouse_held = false;
            } else if !state.mouse_held && (button_down == Some(true) || (was_inactive && press_was_mouse)) {
                state.mouse_held = true;
            }
            d.insert_temp(tab_drag_recovery_id(), state);
        } else {
            state.active_places &= !place_bit;
            if state.active_places == 0 {
                d.remove::<TabDragRecovery>(tab_drag_recovery_id());
            } else {
                d.insert_temp(tab_drag_recovery_id(), state);
            }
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

/// Advance `state` with this frame's `raw.events` and, if a physical-mouse tab drag is active after
/// `CursorLeft` (`Event::PointerGone`) and the OS primary mouse button is already up without a
/// release event in `raw`, either synthesize a move + release at the outside cursor position
/// ([`LostDragOutcome::SynthesizedDrop`]) or — if the pointer already re-entered the window and
/// the outside release position is lost — release egui's stuck button and ask `tab_drag` to cancel
/// ([`LostDragOutcome::SynthesizedCancel`]).
pub(crate) fn step_lost_tab_drag(
    raw: &mut egui::RawInput,
    state: &mut TabDragRecovery,
    any_touches: bool,
    window: egui::Rect,
    last_pos: Option<egui::Pos2>,
    button_down: impl FnOnce() -> Option<bool>,
    system_pos: impl FnOnce() -> Option<egui::Pos2>,
) -> LostDragOutcome {
    if state.active_places == 0 {
        return LostDragOutcome::None;
    }
    let saw_touch = any_touches || raw.events.iter().any(|e| matches!(e, egui::Event::Touch { .. }));
    let has_release = raw.events.iter().any(|e| matches!(e, egui::Event::PointerButton { button: egui::PointerButton::Primary, pressed: false, .. }));
    // Capture `pointer_gone` BEFORE updating it from this frame's events so if a release was lost
    // outside the window and the cursor re-entered before the next tick, we still detect the up
    // button and cancel the stuck drag cleanly instead of leaving egui stuck or dropping inside.
    let was_pointer_gone = state.pointer_gone;
    advance_pointer_gone(&raw.events, window, &mut state.pointer_gone);
    if saw_touch {
        state.mouse_held = false;
        return LostDragOutcome::None;
    }
    if has_release || !state.mouse_held || !(was_pointer_gone || state.pointer_gone) {
        return LostDragOutcome::None;
    }
    if button_down() != Some(false) {
        return LostDragOutcome::None;
    }
    let Some(pos) = system_pos().or(last_pos).filter(|p| p.x.is_finite() && p.y.is_finite()) else {
        return LostDragOutcome::None;
    };
    if !state.pointer_gone || !state.armed_tear_off || (window.is_positive() && window.contains(pos)) {
        // Either the pointer already re-entered the window, OR the drag was never armed past the
        // tear-off threshold while the button was held (e.g. released in the 24 pt deadzone before
        // moving further): clear egui's stuck held-button state without committing a drop.
        raw.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
        return LostDragOutcome::SynthesizedCancel;
    }
    raw.events.push(egui::Event::PointerMoved(pos));
    raw.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    LostDragOutcome::SynthesizedDrop
}

/// Called from `PdfCraftApp::raw_input_hook`: records whether a primary press came from a physical
/// mouse (not touch) and finishes a mouse tab drag whose native mouse-up was lost after
/// `CursorLeft` (`PointerGone`).
pub(crate) fn finish_lost_tab_drag(ctx: &egui::Context, raw: &mut egui::RawInput) {
    let any_touches = ctx.input(|i| i.any_touches());
    ctx.data_mut(|d| {
        d.insert_temp(recovered_cancel_id(), false);
        let mut press_was_mouse = d.get_temp::<bool>(primary_press_mouse_id()).unwrap_or(false);
        record_primary_press_source(&raw.events, any_touches, &mut press_was_mouse);
        d.insert_temp(primary_press_mouse_id(), press_was_mouse);
    });
    let Some(mut state) = ctx.data(|d| d.get_temp::<TabDragRecovery>(tab_drag_recovery_id())) else {
        return;
    };
    if state.active_places == 0 {
        return;
    }
    let window = ctx.content_rect();
    let last_pos = ctx.pointer_latest_pos();
    let outcome = step_lost_tab_drag(raw, &mut state, any_touches, window, last_pos, primary_button_down, || in_window(ctx));
    ctx.data_mut(|d| match outcome {
        LostDragOutcome::None => {
            d.insert_temp(tab_drag_recovery_id(), state);
        }
        LostDragOutcome::SynthesizedDrop => {
            d.remove::<TabDragRecovery>(tab_drag_recovery_id());
            d.insert_temp(primary_press_mouse_id(), false);
        }
        LostDragOutcome::SynthesizedCancel => {
            d.remove::<TabDragRecovery>(tab_drag_recovery_id());
            d.insert_temp(primary_press_mouse_id(), false);
            d.insert_temp(recovered_cancel_id(), true);
        }
    });
}

/// Live OS cursor position in the desktop coordinates `--window-pos` expects on this platform,
/// used only as a fallback when viewport `inner_rect` is unavailable.
#[cfg(all(windows, not(test)))]
fn os_screen_cursor() -> Option<egui::Pos2> {
    let pointer = winsafe::GetPhysicalCursorPos().ok()?;
    let pos = egui::pos2(pointer.x as f32, pointer.y as f32);
    (pos.x.is_finite() && pos.y.is_finite()).then_some(pos)
}

#[cfg(all(target_os = "macos", not(test)))]
fn os_screen_cursor() -> Option<egui::Pos2> {
    use objc2_app_kit::{NSEvent, NSScreen};
    let mtm = objc2::MainThreadMarker::new()?;
    let top = NSScreen::screens(mtm).firstObject()?.frame().size.height;
    let pointer = NSEvent::mouseLocation();
    let pos = egui::pos2(pointer.x as f32, (top - pointer.y) as f32);
    (pos.x.is_finite() && pos.y.is_finite()).then_some(pos)
}

#[cfg(any(test, not(any(target_os = "macos", windows))))]
fn os_screen_cursor() -> Option<egui::Pos2> {
    None
}

/// Work area and optional native backing scale of the monitor containing desktop point `point`
/// (physical pixels on Windows; top-down screen points on macOS), so subtracting the tab-bar
/// offset never pushes a drop near a monitor's left/top edge back onto the adjacent screen and
/// macOS cross-Retina drops scale the offset for the destination screen.
#[cfg(all(windows, not(test)))]
fn os_monitor_at(point: egui::Pos2) -> (Option<egui::Rect>, Option<f32>) {
    if !(point.x.is_finite() && point.y.is_finite()) {
        return (None, None);
    }
    let pt = winsafe::POINT { x: point.x.round() as i32, y: point.y.round() as i32 };
    let bounds = winsafe::HMONITOR::MonitorFromPoint(pt, winsafe::co::MONITOR::DEFAULTTONEAREST).GetMonitorInfo().ok().map(|mi| {
        let r = mi.rcWork;
        egui::Rect::from_min_max(egui::pos2(r.left as f32, r.top as f32), egui::pos2(r.right as f32, r.bottom as f32))
    });
    (bounds, None)
}

#[cfg(all(target_os = "macos", not(test)))]
fn os_monitor_at(point: egui::Pos2) -> (Option<egui::Rect>, Option<f32>) {
    use objc2_app_kit::NSScreen;
    if !(point.x.is_finite() && point.y.is_finite()) {
        return (None, None);
    }
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        return (None, None);
    };
    let screens = NSScreen::screens(mtm);
    let Some(first) = screens.firstObject() else {
        return (None, None);
    };
    let top = first.frame().size.height;
    let cocoa_x = f64::from(point.x);
    let cocoa_y = top - f64::from(point.y);
    for screen in screens {
        let f = screen.frame();
        if cocoa_x >= f.origin.x && cocoa_x < f.origin.x + f.size.width && cocoa_y >= f.origin.y && cocoa_y < f.origin.y + f.size.height {
            let v = screen.visibleFrame();
            let bounds = egui::Rect::from_min_max(
                egui::pos2(v.origin.x as f32, (top - (v.origin.y + v.size.height)) as f32),
                egui::pos2((v.origin.x + v.size.width) as f32, (top - v.origin.y) as f32),
            );
            let backing = screen.backingScaleFactor() as f32;
            let scale = (backing.is_finite() && backing > 0.0).then_some(backing);
            return (Some(bounds), scale);
        }
    }
    (None, None)
}

#[cfg(any(test, not(any(target_os = "macos", windows))))]
fn os_monitor_at(_point: egui::Pos2) -> (Option<egui::Rect>, Option<f32>) {
    (None, None)
}

/// Pure helper computing a new window's `--window-pos` from the release event's window-local
/// `local_pos` + viewport `inner_rect` (or an OS cursor fallback when `inner_rect` is missing),
/// selecting the destination monitor and target offset scale from that exact drop coordinate.
///
/// - `source_coord_scale`: scale converting egui points `(inner_rect.min + local_pos)` into
///   desktop `--window-pos` units (`ctx.pixels_per_point()` on Windows/Linux; `ctx.zoom_factor()`
///   on macOS).
/// - `monitor_bounds_at`: work area / bounds of the destination monitor containing the drop point.
/// - `dest_offset_scale_at`: scale converting `TEAR_OFF_TAB_OFFSET` (egui points) into desktop
///   units on the **destination** monitor.
fn compute_drop_window_position(
    inner_rect: Option<egui::Rect>,
    local_pos: egui::Pos2,
    source_coord_scale: f32,
    os_screen_fallback: Option<egui::Pos2>,
    monitor_bounds_at: impl FnOnce(egui::Pos2) -> Option<egui::Rect>,
    dest_offset_scale_at: impl FnOnce(egui::Pos2) -> Option<f32>,
) -> Option<egui::Pos2> {
    let coord_scale = if source_coord_scale.is_finite() && source_coord_scale > 0.0 { source_coord_scale } else { 1.0 };
    let cursor = inner_rect
        .and_then(|inner| {
            if !(local_pos.x.is_finite() && local_pos.y.is_finite()) {
                return None;
            }
            let pos = (inner.min + local_pos.to_vec2()) * coord_scale;
            (pos.x.is_finite() && pos.y.is_finite()).then_some(pos)
        })
        .or_else(|| os_screen_fallback.filter(|p| p.x.is_finite() && p.y.is_finite()))?;
    let offset_scale = dest_offset_scale_at(cursor).filter(|s| s.is_finite() && *s > 0.0).unwrap_or(coord_scale);
    let mut placed = cursor - TEAR_OFF_TAB_OFFSET * offset_scale;
    if let Some(bounds) = monitor_bounds_at(cursor).filter(|b| b.is_positive()) {
        // Keep the newly opened window (default size scaled for the destination monitor) inside
        // the destination monitor's usable work area rather than dangling off its right/bottom edge.
        let win_w = (crate::window_state::DEFAULT_SIZE[0] * offset_scale).max(1.0);
        let win_h = (crate::window_state::DEFAULT_SIZE[1] * offset_scale).max(1.0);
        let max_x = (bounds.right() - win_w).max(bounds.left());
        let max_y = (bounds.bottom() - win_h).max(bounds.top());
        placed.x = placed.x.clamp(bounds.left(), max_x);
        placed.y = placed.y.clamp(bounds.top(), max_y);
    }
    (placed.x.is_finite() && placed.y.is_finite()).then_some(placed)
}

/// Top-left desktop position (`--window-pos`) for a tab torn off at window-local `local_pos`.
///
/// On Windows and Linux (X11), desktop coordinates are unified physical screen pixels (matching
/// `startup::place_on_monitors` and `winit::dpi::PhysicalPosition`), the tab-bar offset is scaled
/// with [`crate::ui_scale::drawn`] for the destination monitor, and the result is clamped inside
/// the destination monitor's work area (or physical bounds from `monitor_at` on X11) so drops near
/// a monitor edge never snap back onto the previous screen. On macOS, coordinates are top-down
/// Cocoa screen points and the offset uses [`crate::ui_scale::zoom`] for the destination screen's
/// `backingScaleFactor`.
pub(crate) fn drop_window_position(
    ctx: &egui::Context,
    local_pos: egui::Pos2,
    ui_scale_pref: Option<f32>,
    system_text_scale: f32,
    monitor_at: Option<&crate::MonitorAtQuery>,
) -> Option<egui::Pos2> {
    let inner = ctx.input(|i| i.viewport().inner_rect);
    let zoom = ctx.zoom_factor().max(0.01);
    let source_coord_scale = if cfg!(target_os = "macos") { zoom } else { ctx.pixels_per_point() };
    let os_fallback = inner.is_none().then(os_screen_cursor).flatten();
    compute_drop_window_position(
        inner,
        local_pos,
        source_coord_scale,
        os_fallback,
        |cursor| {
            let (os_bounds, _) = os_monitor_at(cursor);
            os_bounds.or_else(|| monitor_at.and_then(|query| query(cursor)).map(|m| m.bounds))
        },
        |cursor| {
            if cfg!(target_os = "macos") {
                let (_, backing) = os_monitor_at(cursor);
                Some(backing.map_or(zoom, |native| crate::ui_scale::zoom(ui_scale_pref, system_text_scale, native)))
            } else {
                monitor_at
                    .and_then(|query| query(cursor))
                    .map(|m| m.scale)
                    .filter(|s| s.is_finite() && *s > 0.0)
                    .map(|native| crate::ui_scale::drawn(ui_scale_pref, system_text_scale, native))
            }
        },
    )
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
    fn drop_window_position_uses_drop_event_coordinates_target_monitor_and_target_dpi() {
        let left_monitor = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1920.0, 1080.0));
        let right_monitor = egui::Rect::from_min_max(egui::pos2(1920.0, 0.0), egui::pos2(5760.0, 2160.0));
        let monitor_for = |pt: egui::Pos2| if pt.x >= 1920.0 { Some(right_monitor) } else { Some(left_monitor) };
        let scale_for = |pt: egui::Pos2| if pt.x >= 1920.0 { Some(2.0) } else { Some(1.0) };

        // Source window at (100, 50) on 100% left monitor; user releases at local (2100, 100) ->
        // desktop (2200, 150) on 200% right monitor, even if live OS cursor already moved back to
        // monitor 1 at (300, 300). Destination offset uses monitor 2's 2.0 scale -> (96, 32).
        let inner = egui::Rect::from_min_size(egui::pos2(100.0, 50.0), egui::vec2(800.0, 600.0));
        assert_eq!(
            compute_drop_window_position(Some(inner), egui::pos2(2100.0, 100.0), 1.0, Some(egui::pos2(300.0, 300.0)), monitor_for, scale_for,),
            Some(egui::pos2(2104.0, 118.0))
        );

        // Dropping 40 px past monitor 2's left edge (x = 1960) with 200% target offset (96 px)
        // clamps inside monitor 2 (`x = 1920`) instead of snapping back onto monitor 1.
        assert_eq!(
            compute_drop_window_position(Some(inner), egui::pos2(1860.0, 10.0), 1.0, None, monitor_for, scale_for),
            Some(egui::pos2(1920.0, 28.0))
        );

        // When viewport `inner_rect` is unavailable, falls back to OS cursor and its monitor scale.
        assert_eq!(
            compute_drop_window_position(None, egui::pos2(0.0, 0.0), 1.0, Some(egui::pos2(-1200.0, 200.0)), |_| None, |_| Some(1.5)),
            Some(egui::pos2(-1272.0, 176.0))
        );

        // Fixed manual UI scale (100% = Some(1.0)) on a 200% destination monitor keeps the child's
        // drawn scale at 1.0 (offset 48x16 px), NOT 2.0 (96x32 px).
        let fixed_scale_for = |pt: egui::Pos2| {
            let native = if pt.x >= 1920.0 { 2.0 } else { 1.0 };
            Some(crate::ui_scale::drawn(Some(1.0), 1.0, native))
        };
        assert_eq!(
            compute_drop_window_position(Some(inner), egui::pos2(2100.0, 100.0), 1.0, None, monitor_for, fixed_scale_for),
            Some(egui::pos2(2152.0, 134.0))
        );

        // Dropping near the bottom-right corner of monitor 1 (`1920x1080`) clamps by default
        // window size (`1440x920`) so the whole new window stays visible inside the work area.
        assert_eq!(
            compute_drop_window_position(Some(inner), egui::pos2(1810.0, 1020.0), 1.0, None, monitor_for, scale_for),
            Some(egui::pos2(480.0, 160.0))
        );

        // Missing viewport geometry + no fallback, or non-finite local coordinates, yield None.
        assert_eq!(compute_drop_window_position(None, egui::pos2(900.0, 100.0), 1.0, None, |_| None, |_| None), None);
        assert_eq!(compute_drop_window_position(Some(inner), egui::pos2(f32::NAN, 100.0), 1.0, None, |_| None, |_| None), None);
    }

    #[test]
    fn lost_tab_drag_release_only_fires_for_physical_mouse_after_cursor_left() {
        let window = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0));
        let outside = egui::pos2(1500.0, 200.0);

        // 1. Physical mouse drag: before CursorLeft (PointerGone), never synthesize even if
        //    button_down reports false.
        let mut mouse = TabDragRecovery { active_places: 1, mouse_held: true, pointer_gone: false, armed_tear_off: true };
        let mut raw_inside = egui::RawInput::default();
        assert_eq!(
            step_lost_tab_drag(&mut raw_inside, &mut mouse, false, window, Some(egui::pos2(100.0, 20.0)), || Some(false), || Some(outside)),
            LostDragOutcome::None
        );
        assert!(raw_inside.events.is_empty());

        // 2. After PointerGone while armed past the tear-off threshold — even if Windows delivers
        //    a trailing PointerMoved outside the window — button up synthesizes move + release.
        let mut raw_gone =
            egui::RawInput { events: vec![egui::Event::PointerGone, egui::Event::PointerMoved(egui::pos2(1400.0, 200.0))], ..Default::default() };
        assert_eq!(
            step_lost_tab_drag(&mut raw_gone, &mut mouse, false, window, Some(egui::pos2(100.0, 20.0)), || Some(false), || Some(outside)),
            LostDragOutcome::SynthesizedDrop
        );
        assert_eq!(
            raw_gone.events,
            vec![
                egui::Event::PointerGone,
                egui::Event::PointerMoved(egui::pos2(1400.0, 200.0)),
                egui::Event::PointerMoved(outside),
                egui::Event::PointerButton { pos: outside, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE },
            ]
        );

        // 2b. If the drag was NOT armed past the 24 pt tear-off threshold before button-up (e.g.
        //     released in the deadzone and cursor drifted outside before the next poll), cancel
        //     instead of detaching.
        let mut deadzone = TabDragRecovery { active_places: 1, mouse_held: true, pointer_gone: true, armed_tear_off: false };
        let mut raw_deadzone = egui::RawInput::default();
        assert_eq!(
            step_lost_tab_drag(&mut raw_deadzone, &mut deadzone, false, window, Some(egui::pos2(1210.0, 20.0)), || Some(false), || Some(outside)),
            LostDragOutcome::SynthesizedCancel
        );

        // 3. Touch drag (mouse_held = false, or Event::Touch present): never synthesizes a release
        //    even after PointerGone when the physical mouse button is up.
        let mut touch = TabDragRecovery { active_places: 1, mouse_held: false, pointer_gone: false, armed_tear_off: true };
        let mut raw_touch = egui::RawInput { events: vec![egui::Event::PointerGone], ..Default::default() };
        assert_eq!(
            step_lost_tab_drag(&mut raw_touch, &mut touch, true, window, Some(outside), || Some(false), || Some(outside)),
            LostDragOutcome::None
        );
        assert_eq!(raw_touch.events, vec![egui::Event::PointerGone]);

        let mut mouse_then_touch = TabDragRecovery { active_places: 1, mouse_held: true, pointer_gone: true, armed_tear_off: true };
        let mut raw_touch_event = egui::RawInput {
            events: vec![egui::Event::Touch {
                device_id: egui::TouchDeviceId(1),
                id: egui::TouchId(1),
                phase: egui::TouchPhase::Move,
                pos: outside,
                force: None,
            }],
            ..Default::default()
        };
        assert_eq!(
            step_lost_tab_drag(&mut raw_touch_event, &mut mouse_then_touch, false, window, Some(outside), || Some(false), || Some(outside)),
            LostDragOutcome::None
        );
        assert!(!mouse_then_touch.mouse_held, "touch input disarms physical-mouse fallback");

        // 4. Re-entering the window (PointerMoved inside `window` after PointerGone) while the
        //    physical button is STILL held clears pointer_gone without synthesizing a release.
        let mut reentered = TabDragRecovery { active_places: 1, mouse_held: true, pointer_gone: true, armed_tear_off: true };
        let mut raw_back = egui::RawInput { events: vec![egui::Event::PointerMoved(egui::pos2(50.0, 50.0))], ..Default::default() };
        assert_eq!(
            step_lost_tab_drag(&mut raw_back, &mut reentered, false, window, Some(outside), || Some(true), || Some(egui::pos2(50.0, 50.0))),
            LostDragOutcome::None
        );
        assert!(!reentered.pointer_gone);

        // 4b. Re-entering the window AFTER a lost release outside (button is already up!) clears
        //     egui's stuck button state AND returns SynthesizedCancel so `tab_drag` cancels
        //     instead of committing a drop at the new inside position.
        let mut reentered_up = TabDragRecovery { active_places: 1, mouse_held: true, pointer_gone: true, armed_tear_off: true };
        let inside = egui::pos2(50.0, 50.0);
        let mut raw_back_up = egui::RawInput { events: vec![egui::Event::PointerMoved(inside)], ..Default::default() };
        assert_eq!(
            step_lost_tab_drag(&mut raw_back_up, &mut reentered_up, false, window, Some(outside), || Some(false), || Some(inside)),
            LostDragOutcome::SynthesizedCancel
        );
        assert_eq!(
            raw_back_up.events,
            vec![
                egui::Event::PointerMoved(inside),
                egui::Event::PointerButton { pos: inside, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE },
            ]
        );

        // 4c. Even when `state.pointer_gone` is still true (no PointerMoved inside `raw.events`
        //     yet), if the live OS cursor query already reports an inside coordinate, cancel
        //     instead of committing a drop inside the window.
        let mut live_back_up = TabDragRecovery { active_places: 1, mouse_held: true, pointer_gone: true, armed_tear_off: true };
        let mut raw_empty = egui::RawInput::default();
        assert_eq!(
            step_lost_tab_drag(&mut raw_empty, &mut live_back_up, false, window, Some(outside), || Some(false), || Some(inside)),
            LostDragOutcome::SynthesizedCancel
        );
        assert_eq!(
            raw_empty.events,
            vec![egui::Event::PointerButton { pos: inside, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE }]
        );

        // 5. PointerGone arriving on the same frame a drag starts is preserved unless a later
        //    in-window PointerMoved returns the cursor inside the window.
        let mut gone_at_start = false;
        advance_pointer_gone(&[egui::Event::PointerGone, egui::Event::PointerMoved(outside)], window, &mut gone_at_start);
        assert!(gone_at_start);
        advance_pointer_gone(&[egui::Event::PointerMoved(egui::pos2(50.0, 50.0))], window, &mut gone_at_start);
        assert!(!gone_at_start);

        // 6. Primary button press records mouse vs touch at press time so a fast drag that leaves
        //    and releases before drag recognition still distinguishes mouse from touch.
        let mut press_was_mouse = false;
        record_primary_press_source(
            &[egui::Event::PointerButton {
                pos: egui::pos2(10.0, 10.0),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
            false,
            &mut press_was_mouse,
        );
        assert!(press_was_mouse);
        record_primary_press_source(
            &[
                egui::Event::Touch {
                    device_id: egui::TouchDeviceId(1),
                    id: egui::TouchId(1),
                    phase: egui::TouchPhase::Start,
                    pos: egui::pos2(10.0, 10.0),
                    force: None,
                },
                egui::Event::PointerButton {
                    pos: egui::pos2(10.0, 10.0),
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            false,
            &mut press_was_mouse,
        );
        assert!(!press_was_mouse, "touch-backed primary press never arms mouse recovery");
    }
}
