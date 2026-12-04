use super::requests::Handled;
use super::{Arc, Control, Mutex, RequestBatches, Shared, Value, timeout};

/// Track only presses that reached egui and have not yet been released. A pointer release is
/// retained as an ownership marker, never as a timeout event.
fn note_pressed(release: &mut Vec<egui::Event>, events: &[egui::Event]) {
    for event in events {
        match event {
            egui::Event::Key { key, pressed: true, .. }
                if !release.iter().any(|event| matches!(event, egui::Event::Key { key: seen, pressed: false, .. } if seen == key)) =>
            {
                release.push(egui::Event::Key { key: *key, physical_key: None, pressed: false, repeat: false, modifiers: egui::Modifiers::NONE });
            }
            egui::Event::PointerButton { pos, button, pressed: true, .. }
                if !release
                    .iter()
                    .any(|event| matches!(event, egui::Event::PointerButton { button: seen, pressed: false, .. } if seen == button)) =>
            {
                release.push(egui::Event::PointerButton { pos: *pos, button: *button, pressed: false, modifiers: egui::Modifiers::NONE });
            }
            egui::Event::ModifiersChanged(modifiers)
                if *modifiers != egui::Modifiers::NONE && !release.contains(&egui::Event::ModifiersChanged(egui::Modifiers::NONE)) =>
            {
                release.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
            }
            egui::Event::Key { key, pressed: false, .. } => {
                release.retain(|event| !matches!(event, egui::Event::Key { key: seen, .. } if seen == key));
            }
            egui::Event::PointerButton { button, pressed: false, .. } => {
                release.retain(|event| !matches!(event, egui::Event::PointerButton { button: seen, .. } if seen == button));
            }
            egui::Event::ModifiersChanged(modifiers) if *modifiers == egui::Modifiers::NONE => {
                release.retain(|event| !matches!(event, egui::Event::ModifiersChanged(_)));
            }
            _ => {}
        }
    }
}

/// Cancel expired requests before egui computes interaction. Hidden logic calls this too, so
/// replies do not wait for a visible frame. Never complete an abandoned pointer gesture.
pub(super) fn expire_input(shared: &mut Shared, now: std::time::Instant) {
    let mut cut = Vec::new();
    shared.inject.retain_mut(|request| {
        if now.duration_since(request.since) <= timeout() {
            return true;
        }
        cut.push(cut_off(request, false));
        false
    });
    for c in cut {
        release_cut(shared, c);
    }
}

/// A request cut off: its record, and the presses it still held.
struct Cut {
    expired: super::Expired,
    release: Vec<egui::Event>,
}

/// Cuts `request` off where it got to.
fn cut_off(request: &mut super::RequestBatches, retargeted: bool) -> Cut {
    Cut {
        expired: super::Expired { request: request.request, applied: request.applied, total: request.applied + request.batches.len(), retargeted },
        release: std::mem::take(&mut request.release),
    }
}

/// Records a cut-off request and releases what it held: keys and modifiers through `cleanup`,
/// pointer presses by cancelling the pointer (replaying a release would click or drop the
/// abandoned gesture).
fn release_cut(shared: &mut Shared, cut: Cut) {
    shared.expired.push(cut.expired);
    for event in cut.release {
        if matches!(event, egui::Event::PointerButton { .. }) {
            shared.cancel_pointer = true;
            shared.cancel_gestures = true;
        } else {
            shared.cleanup.push(event);
        }
    }
}

/// Synthetic input is bounded like screenshots: a local authenticated client must not be able to
/// queue unbounded batches (one frame each) and hold the control channel's memory for ever.
const MAX_QUEUED_BATCHES: usize = 512;
/// Finished requests remembered for their replies; a reply comes within the 5 s deadline, long
/// before this many more requests can finish.
const MAX_FINISHED: usize = 1024;

/// The egui plugin half of the control channel.
pub struct ControlPlugin {
    pub(super) shared: Arc<Mutex<Shared>>,
}

impl egui::Plugin for ControlPlugin {
    fn debug_name(&self) -> &'static str {
        "pdfcraft-control"
    }

    /// Inject admitted control batches into the current pass, dropping stale requests, applying cancellations
    /// and scheduling repaints.
    fn input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        let Ok(mut s) = self.shared.lock() else { return };
        expire_input(&mut s, std::time::Instant::now());
        if std::mem::take(&mut s.cancel_pointer) {
            // input_hook precedes Context::begin_pass. stop_dragging sets the OLD snapshot's
            // drag_stopped; begin_pass replaces that snapshot without a release/click/drop.
            ctx.input_mut(|i| i.pointer = Default::default());
            ctx.stop_dragging();
            egui::DragAndDrop::clear_payload(ctx);
        }
        input.events.append(&mut s.cleanup);
        s.in_pass = true;
        let epoch = s.epoch;
        let frame = ctx.cumulative_frame_nr();
        if s.last_batch_frame == Some(frame) {
            // A repeated pass of the frame that already got a batch: the next waits for the
            // next frame.
            if !s.inject.is_empty() {
                ctx.request_repaint();
            }
            return;
        }
        let Some(front) = s.inject.front_mut() else { return };
        if !front.started {
            if front.epoch != epoch {
                // The document, dialog or focus changed after this request was admitted, before
                // any of its input landed. Drop only this request; later requests are unrelated.
                let request = front.request;
                s.inject.pop_front();
                s.dropped.push(request);
                if !s.inject.is_empty() {
                    ctx.request_repaint();
                }
                return;
            }
            front.started = true;
        } else if front.cancel_on_retarget && front.epoch != epoch {
            // Its own input cannot have changed the target, so something else did; the rest of
            // it would land on another document. Its held modifiers are released next frame.
            let Some(mut request) = s.inject.pop_front() else { return };
            let cut = cut_off(&mut request, true);
            release_cut(&mut s, cut);
            ctx.request_repaint();
            return;
        }
        // A non-expired request's own earlier batch may have changed focus or opened a dialog.
        // Let it finish normally; expiry above cancels held pointer state instead of completing
        // an abandoned click/drop.
        let events = front.batches.pop_front();
        front.applied += usize::from(events.is_some());
        if let Some(events) = &events {
            // Remember the inverse of what this request presses as it is applied, so a timeout
            // after this batch can still release exactly those inputs.
            note_pressed(&mut front.release, events);
        }
        let done = front.batches.is_empty();
        let request = front.request;
        if done {
            s.inject.pop_front();
            let at = s.passes;
            s.finished.push_back((request, at));
            while s.finished.len() > MAX_FINISHED {
                s.finished.pop_front();
            }
        }
        if let Some(events) = events {
            input.events.extend(events);
            s.last_batch_frame = Some(frame);
        }
        if !s.inject.is_empty() {
            ctx.request_repaint();
        }
    }

    /// Record presented passes and the accesskit tree and focus after a pass, so control replies observe only
    /// drawn frames.
    fn output_hook(&mut self, ctx: &egui::Context, output: &mut egui::FullOutput) {
        let Ok(mut s) = self.shared.lock() else { return };
        s.in_pass = false;
        // A discarded pass is layout work, not a frame the agent can observe. Only count passes
        // whose output is actually presented, so a request cannot be answered early. The last
        // pass of a frame is presented even when its own discard request was refused because
        // `max_passes` is reached; egui still reports that request in the output.
        let max_passes = ctx.options(|o| o.max_passes.get());
        let final_pass = output.platform_output.num_completed_passes >= max_passes;
        if output.platform_output.request_discard_reasons.is_empty() || final_pass {
            s.passes += 1;
        }
        let Some(update) = &output.platform_output.accesskit_update else { return };
        s.nodes = update.nodes.iter().cloned().collect();
        s.root = update.tree.as_ref().map(|t| t.root);
        s.focus = Some(update.focus);
    }
}

impl Control {
    /// [`Control::inject_request`] for a request that finishes whatever the target does.
    #[cfg(test)]
    pub(super) fn inject(&self, batches: Vec<Vec<egui::Event>>, since: std::time::Instant) -> Result<Vec<u64>, String> {
        self.inject_request(batches, since, false)
    }

    /// Queue one request's event batches (one per UI pass) and return its request id.
    ///
    /// The request is stamped once, at admission: all of its batches share the input-target
    /// generation and the caller's single arrival deadline (`since`), so a deferred startup wait
    /// is not restarted here. A poisoned mutex or a full queue is an error, never a silently empty
    /// queue that would let the caller answer `Ok` for input that never happened. With
    /// `cancel_on_retarget`, a change of the input target after the first batch cancels the rest
    /// (see `RequestBatches::cancel_on_retarget`).
    fn inject_request(&self, batches: Vec<Vec<egui::Event>>, since: std::time::Instant, cancel_on_retarget: bool) -> Result<Vec<u64>, String> {
        let mut s = self.shared.lock().map_err(|_| "control state poisoned".to_string())?;
        let queued: usize = s.inject.iter().map(|request| request.batches.len()).sum();
        if queued.saturating_add(batches.len()) > MAX_QUEUED_BATCHES {
            return Err(format!("too many synthetic input batches are already queued (limit {MAX_QUEUED_BATCHES})"));
        }
        s.next_batch += 1;
        let id = s.next_batch;
        let epoch = s.epoch;
        s.inject.push_back(RequestBatches {
            request: id,
            epoch,
            started: false,
            applied: 0,
            since,
            release: Vec::new(),
            cancel_on_retarget,
            batches: batches.into(),
        });
        Ok(vec![id])
    }

    /// Queue synthetic input batches and reply only after the requested number of frames has been presented.
    pub(super) fn after_input(&self, batches: Vec<Vec<egui::Event>>, value: Value, since: std::time::Instant) -> Result<Handled, String> {
        self.after_input_request(batches, value, since, false)
    }

    /// [`Control::after_input`] for a request whose own input never changes the input target, so
    /// a change after its first batch cancels the rest.
    pub(super) fn after_input_until_retarget(
        &self,
        batches: Vec<Vec<egui::Event>>,
        value: Value,
        since: std::time::Instant,
    ) -> Result<Handled, String> {
        self.after_input_request(batches, value, since, true)
    }

    fn after_input_request(
        &self,
        batches: Vec<Vec<egui::Event>>,
        value: Value,
        since: std::time::Instant,
        cancel_on_retarget: bool,
    ) -> Result<Handled, String> {
        let frames = batches.len() as u32;
        let batches = self.inject_request(batches, since, cancel_on_retarget)?;
        Ok(Handled::AfterInput { batches, frames, value })
    }
}
