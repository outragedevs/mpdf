//! Starting the app again when its window can no longer be shown.
//!
//! The software painter gives up when presenting fails even after the window's surface is made
//! anew. It then asks for a restart ([`request`]); the app answers in its next `logic` pass:
//! every document with unsaved changes is autosaved, the recovery folder is let go without
//! deleting the snapshots, and the window closes without asking about unsaved changes. The
//! answer ([`ready`]) names the saved documents to open again, in tab order. The process that
//! starts next offers the unsaved ones through the usual recovery question.

use std::path::PathBuf;

/// What the app hands over once it is ready to be started again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Restart {
    /// The documents saved on disk, in tab order, to open in the new process. Documents with
    /// unsaved changes are not here: they wait in the recovery folder.
    pub paths: Vec<PathBuf>,
}

/// Where a restart stands, kept in the context's memory so the presenter, which holds only the
/// context, can ask and read the answer.
#[derive(Clone, Debug)]
enum State {
    Requested(String),
    Ready(Restart),
}

fn id() -> egui::Id {
    egui::Id::unique("pdfcraft-restart")
}

fn state(ctx: &egui::Context) -> Option<State> {
    ctx.data(|d| d.get_temp::<State>(id()))
}

/// Ask the app to get ready for a restart, for `reason` (logged). A second request while one
/// stands, or after the app answered, changes nothing.
pub fn request(ctx: &egui::Context, reason: &str) {
    if state(ctx).is_some() {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(id(), State::Requested(reason.to_owned())));
    ctx.request_repaint();
}

/// The app's answer to [`request`], once it has saved what it can and closed its window.
pub fn ready(ctx: &egui::Context) -> Option<Restart> {
    match state(ctx) {
        Some(State::Ready(restart)) => Some(restart),
        _ => None,
    }
}

/// The reason of a request the app has not answered yet.
pub(crate) fn pending(ctx: &egui::Context) -> Option<String> {
    match state(ctx) {
        Some(State::Requested(reason)) => Some(reason),
        _ => None,
    }
}

/// Record the app's answer; [`ready`] returns it from now on.
pub(crate) fn answer(ctx: &egui::Context, restart: Restart) {
    ctx.data_mut(|d| d.insert_temp(id(), State::Ready(restart)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_ready_before_the_app_answers() {
        let ctx = egui::Context::default();
        assert_eq!(ready(&ctx), None);
        assert_eq!(pending(&ctx), None);
        request(&ctx, "lost");
        assert_eq!(pending(&ctx).as_deref(), Some("lost"));
        assert_eq!(ready(&ctx), None, "asked, not answered");
    }

    #[test]
    fn the_answer_stays_and_later_requests_change_nothing() {
        let ctx = egui::Context::default();
        request(&ctx, "first");
        request(&ctx, "second");
        assert_eq!(pending(&ctx).as_deref(), Some("first"), "the first reason stands");
        let restart = Restart { paths: vec![PathBuf::from("a.pdf")] };
        answer(&ctx, restart.clone());
        request(&ctx, "third");
        assert_eq!(pending(&ctx), None);
        assert_eq!(ready(&ctx), Some(restart));
    }
}
