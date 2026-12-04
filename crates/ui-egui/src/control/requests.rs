use super::screenshot::Geometry;
use super::{Action, Control, Host, NodeId, Reply, Value, accesskit, json};

/// Most notches one `ui.wheel` call spreads over, one a frame. At the default frame cap while
/// scrolling (15 a second) they take 4 s, inside the 5 s every queued request gets
/// (`NOT_DRAWN_TIMEOUT`), so a valid call is not cut off halfway.
pub(super) const MAX_WHEEL_STEPS: u64 = 60;

/// Most `ui.wheel` steps that finish in 4 s under a frame cap of `fps` while scrolling (the
/// request's 5 s with a second to spare); [`MAX_WHEEL_STEPS`] without a cap. A lower cap
/// (`PDFCRAFT_MAX_FPS`, `PDFCRAFT_SCROLL_FPS`) allows fewer, rather than a call that times out
/// halfway and leaves the view scrolled part of the way.
fn wheel_steps_within_timeout(fps: Option<u32>) -> u64 {
    fps.map_or(MAX_WHEEL_STEPS, |fps| (u64::from(fps) * 4).clamp(1, MAX_WHEEL_STEPS))
}
// The bound above must hold when either number changes.
const _: () = assert!((MAX_WHEEL_STEPS as f64) / (crate::platform::effects::DEFAULT_SCROLL_FPS as f64) < super::NOT_DRAWN_TIMEOUT);

/// [`wheel_steps_within_timeout`], less the frame that releases held modifiers after the last
/// step, which falls inside the same deadline.
fn wheel_steps_fit(fps: Option<u32>, modifiers_held: bool) -> u64 {
    wheel_steps_within_timeout(fps).saturating_sub(u64::from(modifiers_held)).max(1)
}

impl Control {
    /// Validate and dispatch one control method, rejecting unknown methods and malformed parameters with
    /// actionable errors.
    pub(super) fn handle(&mut self, ctx: &egui::Context, host: &mut impl Host, method: &str, p: &Value, since: std::time::Instant) -> Handled {
        let str_param = |k: &str| p.get(k).and_then(Value::as_str).ok_or_else(|| format!("{method}: missing string parameter {k}"));
        let r: Result<Handled, String> = (|| match method {
            "ui.state" => {
                let mut state = host.state();
                // Viewport info is fresh in `logic`; the last UI pass's rectangle can be stale.
                let geometry = Geometry::current(ctx, host.capture_epoch());
                let size = geometry.size;
                state["window"] = json!({ "width": size.x, "height": size.y, "pixels_per_point": geometry.pixels_per_point });
                Ok(Handled::Now(Ok(state)))
            }
            "ui.commands" => Ok(Handled::Now(Ok(host.commands()))),
            "ui.panel" | "ui.dock.reset" => Ok(Handled::Now(host.panel(method == "ui.dock.reset", p))),
            "ui.command" if str_param("id")? == "ui.panel" => Ok(Handled::Now(host.panel(false, p.get("params").unwrap_or(p)))),
            "ui.command" => Ok(Handled::Now(host.command(str_param("id")?))),
            "ui.set" => {
                let value = match p.get("value") {
                    Some(Value::String(s)) => s.clone(),
                    Some(v) => v.to_string(),
                    None => return Err("ui.set: missing parameter value".into()),
                };
                Ok(Handled::Now(host.set(str_param("key")?, &value)))
            }
            "ui.open" => Ok(Handled::Now(host.open(str_param("path")?))),
            "ui.inspect" => Ok(Handled::Now(Ok(self.inspect(p)))),
            "ui.click" => self.click(p, since),
            "ui.focus" => self.focus(p, since),
            "ui.resize" => {
                only_params(p, method, &["width", "height"])?;
                let dimension = |key: &str| -> Result<f32, String> {
                    p.get(key)
                        .and_then(Value::as_f64)
                        .filter(|n| n.is_finite() && (320.0..=8192.0).contains(n))
                        .map(|n| n as f32)
                        .ok_or_else(|| format!("ui.resize: {key} must be between 320 and 8192 logical points"))
                };
                let size = egui::vec2(dimension("width")?, dimension("height")?);
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
                ctx.request_repaint();
                Ok(Handled::AfterFrames(2, json!({ "requested": [size.x, size.y] })))
            }
            "ui.quit" => {
                only_params(p, method, &[])?;
                let quitting = host.quit(ctx);
                Ok(Handled::Now(Ok(json!({ "quitting": quitting, "needs_confirmation": !quitting }))))
            }
            "ui.drag" => self.drag(p, since),
            "ui.move" => {
                let point = |key: &str| -> Result<f32, String> {
                    p.get(key)
                        .and_then(Value::as_f64)
                        .map(|n| n as f32)
                        .filter(|n| n.is_finite())
                        .ok_or_else(|| format!("ui.move: {key} must be a finite coordinate in points"))
                };
                let pos = egui::pos2(point("x")?, point("y")?);
                self.after_input(vec![vec![egui::Event::PointerMoved(pos)]], json!({ "moved": [pos.x, pos.y] }), since)
            }
            "ui.type" => {
                let text = str_param("text")?.to_string();
                self.after_input(vec![vec![egui::Event::Text(text)]], json!({ "typed": true }), since)
            }
            "ui.key" => {
                let name = str_param("key")?;
                let key = egui::Key::from_name(name)
                    .ok_or_else(|| format!("ui.key: unknown key {name:?} (egui key names: A, Enter, Escape, ArrowDown, F5, …)"))?;
                let modifiers = modifiers(p.get("modifiers"), method)?;
                self.after_input(key_batches(key, modifiers), json!({ "key": name }), since)
            }
            "ui.wheel" => self.wheel(p, host.scroll_frame_cap(), ctx.options(|o| o.input_options.line_scroll_speed), since),
            "ui.screenshot" => {
                let region = match p.get("region") {
                    None | Some(Value::Null) => None,
                    Some(r) => Some(rect_param(r)?),
                };
                ctx.request_repaint();
                Ok(Handled::Screenshot(region))
            }
            other => Err(format!(
                "unknown method {other:?} (ui.state, ui.inspect, ui.click, ui.focus, ui.resize, ui.quit, ui.move, ui.drag, ui.wheel, ui.type, ui.key, ui.command, ui.commands, ui.set, ui.open, ui.screenshot)"
            )),
        })();
        r.unwrap_or_else(|e| Handled::Now(Err(e)))
    }

    /// Turn the mouse wheel over a point, as `steps` equal notches over as many frames. Signs follow
    /// `egui::Event::MouseWheel`: a negative `dy` moves the content up, which scrolls a document down.
    fn wheel(&mut self, p: &Value, frame_cap: Option<u32>, line_points: f32, since: std::time::Instant) -> Result<Handled, String> {
        const METHOD: &str = "ui.wheel";
        // Far beyond any real wheel turn; keeps a typo from flinging the view to the end.
        const MAX_DELTA: f64 = 10_000.0;
        only_params(p, METHOD, &["x", "y", "dx", "dy", "unit", "steps", "modifiers"])?;
        let point = |key: &str| -> Result<f32, String> {
            p.get(key)
                .and_then(Value::as_f64)
                .map(|n| n as f32)
                .filter(|n| n.is_finite())
                .ok_or_else(|| format!("{METHOD}: {key} must be a finite coordinate in points"))
        };
        // An absent optional delta is 0; anything present must be a finite number within bounds.
        let delta = |key: &str, optional: bool| -> Result<f32, String> {
            match p.get(key) {
                None if optional => Ok(0.0),
                v => {
                    let n = v.and_then(Value::as_f64).filter(|n| n.is_finite()).ok_or_else(|| format!("{METHOD}: {key} must be a finite number"))?;
                    if n.abs() > MAX_DELTA {
                        return Err(format!("{METHOD}: {key} must be between -{MAX_DELTA} and {MAX_DELTA}"));
                    }
                    Ok(n as f32)
                }
            }
        };
        let pos = egui::pos2(point("x")?, point("y")?);
        let (dx, dy) = (delta("dx", true)?, delta("dy", false)?);
        let (unit, name) = match p.get("unit") {
            None => (egui::MouseWheelUnit::Line, "line"),
            Some(v) => match v.as_str() {
                Some("line") => (egui::MouseWheelUnit::Line, "line"),
                Some("point") => (egui::MouseWheelUnit::Point, "point"),
                Some("page") => (egui::MouseWheelUnit::Page, "page"),
                _ => return Err(format!("{METHOD}: unknown unit {v} (line, point, page)")),
            },
        };
        let steps = match p.get("steps") {
            None => 1,
            Some(v) => v
                .as_u64()
                .filter(|n| (1..=MAX_WHEEL_STEPS).contains(n))
                .ok_or_else(|| format!("{METHOD}: steps must be a whole number from 1 to {MAX_WHEEL_STEPS}"))?,
        };
        let modifiers = modifiers(p.get("modifiers"), METHOD)?;
        let fit = wheel_steps_fit(frame_cap, modifiers != egui::Modifiers::NONE);
        if steps > fit {
            return Err(format!(
                "{METHOD}: at the current frame cap of {} frames a second while scrolling, at most {fit} steps finish within {:.0} s; got {steps}. Split the turn into several calls",
                frame_cap.unwrap_or_default(),
                super::NOT_DRAWN_TIMEOUT
            ));
        }
        // `steps` is at most MAX_WHEEL_STEPS, so the conversion is exact.
        let notch = egui::vec2(dx, dy) / steps as f32;
        // The app scales a real wheel's ⌘/Ctrl line notches back to egui's own rate before this
        // input is injected (`ScrollSpeed::apply`), so a synthetic one gets the same scaling and
        // zooms as far as the real wheel would.
        let zooms = crate::canvas::scroll_speed::wheel_zooms(modifiers);
        let notch = if zooms && unit == egui::MouseWheelUnit::Line { notch * zoom_line_scale(line_points) } else { notch };
        let event =
            || egui::Event::MouseWheel { unit, delta: notch, phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel, modifiers };
        // As `ui.key` and `ui.drag`: the held set goes into the input state first and is released
        // after, so handlers reading `i.modifiers` (Ctrl+wheel zoom) see it.
        let held = |mut events: Vec<egui::Event>| {
            if modifiers != egui::Modifiers::NONE {
                events.insert(0, egui::Event::ModifiersChanged(modifiers));
            }
            events
        };
        // Every step puts the pointer over the point first: the real pointer may move between
        // frames, and a notch must land where it was asked to.
        let mut frames: Vec<Vec<egui::Event>> = (0..steps).map(|_| held(vec![egui::Event::PointerMoved(pos), event()])).collect();
        if modifiers != egui::Modifiers::NONE {
            frames.push(vec![egui::Event::ModifiersChanged(egui::Modifiers::NONE)]);
        }
        self.after_input_until_retarget(frames, json!({ "wheel": [dx, dy], "unit": name, "steps": steps }), since)
    }

    fn inspect(&self, p: &Value) -> Value {
        let query = p.get("query").and_then(Value::as_str).map(str::to_lowercase);
        let role = p.get("role").and_then(Value::as_str).map(str::to_lowercase);
        let focused = p.get("focused").and_then(Value::as_bool);
        let limit = p.get("limit").and_then(Value::as_u64).unwrap_or(500) as usize;
        let Ok(s) = self.shared.lock() else { return json!({ "widgets": [] }) };
        let mut out = Vec::new();
        let mut total = 0usize;
        let mut stack: Vec<(NodeId, usize)> = s.root.map(|r| vec![(r, 0)]).unwrap_or_default();
        while let Some((id, depth)) = stack.pop() {
            let Some(node) = s.nodes.get(&id) else { continue };
            for c in node.children().iter().rev() {
                stack.push((*c, depth + 1));
            }
            let w = widget(id, node, depth, s.focus == Some(id));
            let text =
                format!("{} {} {}", w["label"].as_str().unwrap_or(""), w["value"].as_str().unwrap_or(""), w["description"].as_str().unwrap_or(""))
                    .to_lowercase();
            let role_ok = role.as_ref().is_none_or(|r| w["role"].as_str().is_some_and(|x| x.to_lowercase() == *r));
            let query_ok = query.as_ref().is_none_or(|q| text.contains(q.as_str()));
            let focus_ok = focused.is_none_or(|want| (s.focus == Some(id)) == want);
            if role_ok && query_ok && focus_ok && id != s.root.unwrap_or(id) {
                total += 1;
                if out.len() < limit {
                    out.push(w);
                }
            }
        }
        json!({ "widgets": out, "count": total, "truncated": total > out.len() })
    }

    /// Press at `from`, move to `to` in `steps` frames, release (drawing, selecting text, moving).
    fn drag(&mut self, p: &Value, since: std::time::Instant) -> Result<Handled, String> {
        let point = |k: &str| -> Result<egui::Pos2, String> {
            match p.get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_f64).collect::<Vec<_>>()).as_deref() {
                Some([x, y]) => Some(egui::pos2(*x as f32, *y as f32))
                    .filter(|pos| pos.is_finite())
                    .ok_or_else(|| format!("ui.drag: {k} must be [x, y], finite coordinates in points")),
                _ => Err(format!("ui.drag: {k} must be [x, y] in points")),
            }
        };
        let (from, to) = (point("from")?, point("to")?);
        if !(to - from).is_finite() {
            return Err("ui.drag: from and to must be a finite distance apart, in points".into());
        }
        let steps = p.get("steps").and_then(Value::as_u64).unwrap_or(8).clamp(1, 200) as usize;
        let modifiers = modifiers(p.get("modifiers"), "ui.drag")?;
        let which = pointer_button(p, "ui.drag")?;
        // The events carry the modifiers and so does the input state: gestures that read
        // `ui.input(|i| i.modifiers)` (a Ctrl-drag copy, an Alt-drag column select) see them.
        let held = |mut events: Vec<egui::Event>| {
            if modifiers != egui::Modifiers::NONE {
                events.insert(0, egui::Event::ModifiersChanged(modifiers));
            }
            events
        };
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: which, pressed, modifiers };
        let mut frames = vec![held(vec![egui::Event::PointerMoved(from)]), held(vec![button(from, true)])];
        for k in 1..=steps {
            frames.push(held(vec![egui::Event::PointerMoved(from + (to - from) * (k as f32 / steps as f32))]));
        }
        frames.push(held(vec![button(to, false)]));
        if modifiers != egui::Modifiers::NONE {
            frames.push(vec![egui::Event::ModifiersChanged(egui::Modifiers::NONE)]);
        }
        self.after_input(frames, json!({ "dragged": [[from.x, from.y], [to.x, to.y]] }), since)
    }

    /// Click at a point, or on an accesskit widget by id or unique enabled label.
    fn click(&mut self, p: &Value, since: std::time::Instant) -> Result<Handled, String> {
        if let (Some(x), Some(y)) = (p.get("x").and_then(Value::as_f64), p.get("y").and_then(Value::as_f64)) {
            let point = |key: &str, n: f64| {
                Some(n as f32).filter(|n| n.is_finite()).ok_or_else(|| format!("ui.click: {key} must be a finite coordinate in points"))
            };
            let pos = egui::pos2(point("x", x)?, point("y", y)?);
            let which = pointer_button(p, "ui.click")?;
            let button = |pressed| egui::Event::PointerButton { pos, button: which, pressed, modifiers: egui::Modifiers::NONE };
            // Keep hover/layout warmup, then make an instantaneous click even on slow frames.
            let frames = vec![vec![egui::Event::PointerMoved(pos)], vec![button(true), button(false)]];
            return self.after_input(frames, json!({ "clicked": [x, y] }), since);
        }
        let s = self.shared.lock().map_err(|_| "control state poisoned")?;
        let id = match (p.get("id"), p.get("label").and_then(Value::as_str)) {
            (Some(id), _) => {
                let id: u64 =
                    id.as_u64().or_else(|| id.as_str().and_then(|s| s.parse().ok())).ok_or("ui.click: id must be a widget id from ui.inspect")?;
                let id = NodeId(id);
                if !s.nodes.contains_key(&id) {
                    return Err(format!("ui.click: no widget with id {} on screen (run ui.inspect again)", id.0));
                }
                id
            }
            (None, Some(label)) => {
                let want = label.to_lowercase();
                let matches: Vec<NodeId> = s
                    .nodes
                    .iter()
                    .filter(|(_, n)| n.supports_action(Action::Click) && !n.is_disabled() && n.label().is_some_and(|l| l.to_lowercase() == want))
                    .map(|(id, _)| *id)
                    .collect();
                match matches.as_slice() {
                    [one] => *one,
                    [] => return Err(format!("ui.click: no enabled clickable widget labelled {label:?} (try ui.inspect with query)")),
                    many => return Err(format!("ui.click: {} widgets are labelled {label:?}; click one by id", many.len())),
                }
            }
            (None, None) => return Err("ui.click: pass id, label, or x and y".into()),
        };
        let node = &s.nodes[&id];
        if node.is_disabled() {
            return Err(format!("ui.click: widget {} ({}) is disabled", id.0, node.label().unwrap_or("unlabelled")));
        }
        let label = node.label().map(str::to_owned);
        let action = accesskit::ActionRequest { action: Action::Click, target_tree: accesskit::TreeId::ROOT, target_node: id, data: None };
        drop(s);
        let frames = vec![vec![egui::Event::AccessKitActionRequest(action)]];
        self.after_input(frames, json!({ "clicked": id.0.to_string(), "label": label }), since)
    }

    /// Focus an accesskit widget by id or unique enabled label.
    fn focus(&mut self, p: &Value, since: std::time::Instant) -> Result<Handled, String> {
        only_params(p, "ui.focus", &["id", "label"])?;
        let s = self.shared.lock().map_err(|_| "control state poisoned")?;
        let id = match (p.get("id"), p.get("label")) {
            (Some(id), None) => {
                NodeId(id.as_u64().or_else(|| id.as_str().and_then(|s| s.parse().ok())).ok_or("ui.focus: id must be a widget id from ui.inspect")?)
            }
            (None, Some(Value::String(label))) => {
                let matches: Vec<NodeId> = s
                    .nodes
                    .iter()
                    .filter(|(_, n)| n.supports_action(Action::Focus) && !n.is_disabled() && n.label().is_some_and(|l| l.eq_ignore_ascii_case(label)))
                    .map(|(id, _)| *id)
                    .collect();
                match matches.as_slice() {
                    [one] => *one,
                    [] => return Err(format!("ui.focus: no enabled focusable widget labelled {label:?}")),
                    many => return Err(format!("ui.focus: {} widgets are labelled {label:?}; use a widget id", many.len())),
                }
            }
            _ => return Err("ui.focus: pass exactly one widget id or label".into()),
        };
        let node = s.nodes.get(&id).ok_or_else(|| format!("ui.focus: no widget with id {} on screen (run ui.inspect again)", id.0))?;
        if node.is_disabled() || !node.supports_action(Action::Focus) {
            return Err(format!("ui.focus: widget {} is disabled or not focusable", id.0));
        }
        let action = accesskit::ActionRequest { action: Action::Focus, target_tree: accesskit::TreeId::ROOT, target_node: id, data: None };
        drop(s);
        let frames = vec![vec![egui::Event::AccessKitActionRequest(action)]];
        self.after_input(frames, json!({ "focus_requested": id.0.to_string() }), since)
    }
}

pub(super) enum Handled {
    Now(Reply),
    /// Answer after this many accepted UI passes, without injecting input.
    AfterFrames(u32, Value),
    AfterInput {
        batches: Vec<u64>,
        frames: u32,
        value: Value,
    },
    Screenshot(Option<egui::Rect>),
}

fn widget(id: NodeId, n: &accesskit::Node, depth: usize, focused: bool) -> Value {
    let rect = n.bounds().map(|b| [b.x0, b.y0, b.x1, b.y1]);
    let mut w = json!({
        // A string: 64-bit ids don't survive JSON parsers that use doubles.
        "id": id.0.to_string(),
        "role": format!("{:?}", n.role()),
        "depth": depth,
        "enabled": !n.is_disabled(),
        "clickable": n.supports_action(Action::Click),
        "focusable": n.supports_action(Action::Focus),
    });
    let mut more = serde_json::Map::new();
    let obj = &mut more;
    if let Some(l) = n.label() {
        obj.insert("label".into(), json!(l));
    }
    if let Some(v) = n.value() {
        obj.insert("value".into(), json!(v));
    }
    if let Some(d) = n.description() {
        obj.insert("description".into(), json!(d));
    }
    if let Some(r) = rect {
        obj.insert("rect".into(), json!(r));
    }
    if let Some(t) = n.toggled() {
        obj.insert("toggled".into(), json!(format!("{t:?}").to_lowercase()));
    }
    if let Some(s) = n.is_selected() {
        obj.insert("selected".into(), json!(s));
    }
    if focused {
        obj.insert("focused".into(), json!(true));
    }
    if let Value::Object(m) = &mut w {
        m.extend(more);
    }
    w
}

fn only_params(p: &Value, method: &str, allowed: &[&str]) -> Result<(), String> {
    // The JSON-RPC transport represents omitted params as null.
    if p.is_null() && allowed.is_empty() {
        return Ok(());
    }
    let object = p.as_object().ok_or_else(|| format!("{method}: params must be an object"))?;
    if let Some(key) = object.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(format!("{method}: unknown parameter {key:?}"));
    }
    Ok(())
}

fn pointer_button(p: &Value, method: &str) -> Result<egui::PointerButton, String> {
    match p.get("button").and_then(Value::as_str).unwrap_or("primary") {
        "primary" | "left" => Ok(egui::PointerButton::Primary),
        "secondary" | "right" => Ok(egui::PointerButton::Secondary),
        "middle" => Ok(egui::PointerButton::Middle),
        other => Err(format!("{method}: unknown button {other:?} (primary, secondary, middle)")),
    }
}

/// The events for one synthetic key press. egui updates `InputState.modifiers` only from
/// `ModifiersChanged`, not from the `modifiers` field on a key event, so the held set goes in
/// before the press and is released after the key-up. Without this, handlers that read
/// `i.modifiers` (Shift+Tab, ⌘Enter) would see stale state.
pub(super) fn key_batches(key: egui::Key, modifiers: egui::Modifiers) -> Vec<Vec<egui::Event>> {
    let key_event = |pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
    let mut press = vec![key_event(true)];
    if modifiers != egui::Modifiers::NONE {
        press.insert(0, egui::Event::ModifiersChanged(modifiers));
    }
    let mut release = vec![key_event(false)];
    if modifiers != egui::Modifiers::NONE {
        release.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    }
    vec![press, release]
}

fn modifiers(v: Option<&Value>, method: &str) -> Result<egui::Modifiers, String> {
    let mut m = egui::Modifiers::NONE;
    // A modifier given as a bare string ("ctrl") would otherwise be ignored and the input sent
    // unmodified: a wheel meant to zoom would scroll.
    let names = match v {
        None | Some(Value::Null) => &[][..],
        Some(Value::Array(names)) => names.as_slice(),
        Some(other) => return Err(format!("{method}: modifiers must be a list such as [\"ctrl\"], got {other}")),
    };
    for name in names {
        match name.as_str().unwrap_or("") {
            "command" | "cmd" => m.command = true,
            "shift" => m.shift = true,
            "alt" | "option" => m.alt = true,
            "ctrl" | "control" => m.ctrl = true,
            "mac_cmd" => m.mac_cmd = true,
            other => return Err(format!("{method}: unknown modifier {other:?} (command, shift, alt, ctrl)")),
        }
    }
    Ok(as_keyboard_sets(m))
}

/// The modifiers as a real keyboard reports them to egui: "command" is ⌘ on macOS and Ctrl
/// elsewhere, and the platform's command key always sets the logical `command` too. Every check
/// in the app then agrees: one reading only `command` (wheel paging, page scrolling) and one
/// matching ⌘ or Ctrl (egui's zoom) see the same zoom, so a wheel step never both zooms and
/// scrolls.
fn as_keyboard_sets(mut m: egui::Modifiers) -> egui::Modifiers {
    if cfg!(target_os = "macos") {
        m.mac_cmd |= m.command;
        m.command = m.mac_cmd;
    } else {
        // No key outside macOS sets mac_cmd: asked for, it means the command key, which is Ctrl.
        m.ctrl |= m.command || m.mac_cmd;
        m.mac_cmd = false;
        m.command = m.ctrl;
    }
    m
}

fn rect_param(v: &Value) -> Result<egui::Rect, String> {
    let a: Vec<f32> = v.as_array().map(|a| a.iter().filter_map(Value::as_f64).map(|f| f as f32).collect()).unwrap_or_default();
    match a.as_slice() {
        [x0, y0, x1, y1] if x1 > x0 && y1 > y0 => Ok(egui::Rect::from_min_max(egui::pos2(*x0, *y0), egui::pos2(*x1, *y1))),
        _ => Err("region must be [x0, y0, x1, y1] in points".into()),
    }
}

/// What `ScrollSpeed::apply` multiplies a ⌘/Ctrl line notch by: egui's line points over the
/// app's current ones (none for a speed of zero or less, which no setting gives).
fn zoom_line_scale(line_points: f32) -> f32 {
    if line_points > 0.0 { crate::canvas::scroll_speed::EGUI_LINE_POINTS / line_points } else { 1.0 }
}

#[cfg(test)]
mod wheel_tests {
    use super::{MAX_WHEEL_STEPS, as_keyboard_sets, wheel_steps_fit, wheel_steps_within_timeout, zoom_line_scale};

    #[test]
    fn modifiers_are_set_as_a_keyboard_sets_them() {
        let only = |f: fn(&mut egui::Modifiers)| {
            let mut m = egui::Modifiers::NONE;
            f(&mut m);
            as_keyboard_sets(m)
        };
        // The logical command key agrees with the platform's, so no check sees a different key.
        for m in [only(|m| m.mac_cmd = true), only(|m| m.command = true)] {
            assert!(m.command, "{m:?}");
            assert_eq!((m.mac_cmd, m.ctrl), if cfg!(target_os = "macos") { (true, false) } else { (false, true) }, "{m:?}");
        }
        // Ctrl is the command key outside macOS only.
        assert_eq!(only(|m| m.ctrl = true).command, !cfg!(target_os = "macos"));
        assert_eq!(only(|m| m.shift = true), egui::Modifiers::SHIFT);
    }

    #[test]
    fn synthetic_zoom_notches_are_scaled_like_real_ones() {
        // Normal speed off macOS: 100 points a line, so a ⌘/Ctrl notch is scaled to egui's 40.
        assert!((zoom_line_scale(100.0) - 0.4).abs() < 1e-6);
        assert!((zoom_line_scale(40.0) - 1.0).abs() < 1e-6);
        assert!((zoom_line_scale(0.0) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn wheel_steps_fit_the_frame_cap_while_scrolling() {
        assert_eq!(wheel_steps_within_timeout(None), MAX_WHEEL_STEPS);
        assert_eq!(wheel_steps_within_timeout(Some(15)), 60);
        // PDFCRAFT_MAX_FPS=10: 40 steps take 4 s; 60 would take 6 s and be cut off at 5 s.
        assert_eq!(wheel_steps_within_timeout(Some(10)), 40);
        assert_eq!(wheel_steps_within_timeout(Some(30)), MAX_WHEEL_STEPS);
        assert_eq!(wheel_steps_within_timeout(Some(0)), 1);
    }

    #[test]
    fn a_held_modifier_leaves_a_frame_for_its_release() {
        // PDFCRAFT_MAX_FPS=1: four frames fit, so three steps and the release.
        assert_eq!(wheel_steps_fit(Some(1), false), 4);
        assert_eq!(wheel_steps_fit(Some(1), true), 3);
        assert_eq!(wheel_steps_fit(None, true), MAX_WHEEL_STEPS - 1);
    }
}
