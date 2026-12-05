//! Starting the app again when its window can no longer be shown.
//!
//! The software painter gives up when presenting fails even after the window's surface is made
//! anew. It then asks for a restart ([`request`]); the app answers in its next `logic` pass:
//! every document with unsaved changes is autosaved, the recovery folder is let go without
//! deleting the snapshots, and the window closes without asking about unsaved changes. The
//! answer ([`ready`]) names the saved documents to open again, in tab order. The process that
//! starts next offers the unsaved ones through the usual recovery question.
//!
//! Unsaved changes are never left behind: when one of them can't be written to the recovery
//! folder, the app refuses ([`refused`]), keeps its window and documents, and the caller may ask
//! again later.

use std::path::PathBuf;

/// What the app hands over once it is ready to be started again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Restart {
    /// The documents saved on disk, in tab order, then the files asked for that weren't open
    /// yet, to open in the new process. Documents with unsaved changes are not here: they wait
    /// in the recovery folder.
    pub paths: Vec<PathBuf>,
}

/// Where a restart stands, kept in the context's memory so the presenter, which holds only the
/// context, can ask and read the answer.
#[derive(Clone, Debug)]
enum State {
    Requested(String),
    Ready(Restart),
    Refused(String),
}

fn id() -> egui::Id {
    egui::Id::unique("pdfcraft-restart")
}

fn state(ctx: &egui::Context) -> Option<State> {
    ctx.data(|d| d.get_temp::<State>(id()))
}

/// Ask the app to get ready for a restart, for `reason` (logged). A second request while one
/// stands, or after the app got ready, changes nothing; after a refusal it asks again.
pub fn request(ctx: &egui::Context, reason: &str) {
    if matches!(state(ctx), Some(State::Requested(_) | State::Ready(_))) {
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

/// Why the app refused the last request: unsaved changes could not be kept for the next
/// process. The app goes on running with its documents.
pub fn refused(ctx: &egui::Context) -> Option<String> {
    match state(ctx) {
        Some(State::Refused(why)) => Some(why),
        _ => None,
    }
}

/// Take back a request the app has not answered yet, so it never answers it later: the caller
/// stopped waiting and keeps the window. Whether a request was taken back; an answer already
/// given stays.
pub fn withdraw(ctx: &egui::Context) -> bool {
    if pending(ctx).is_none() {
        return false;
    }
    ctx.data_mut(|d| d.remove::<State>(id()));
    true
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

/// Refuse the request: [`refused`] says why until the next request.
pub(crate) fn refuse(ctx: &egui::Context, why: String) {
    ctx.data_mut(|d| d.insert_temp(id(), State::Refused(why)));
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

    #[test]
    fn a_refusal_is_seen_and_a_new_request_replaces_it() {
        let ctx = egui::Context::default();
        request(&ctx, "first");
        refuse(&ctx, "disk full".into());
        assert_eq!(refused(&ctx).as_deref(), Some("disk full"));
        assert_eq!(ready(&ctx), None);
        request(&ctx, "again");
        assert_eq!(refused(&ctx), None);
        assert_eq!(pending(&ctx).as_deref(), Some("again"));
    }

    #[test]
    fn only_an_unanswered_request_is_withdrawn() {
        let ctx = egui::Context::default();
        assert!(!withdraw(&ctx), "nothing to take back");
        request(&ctx, "first");
        assert!(withdraw(&ctx));
        assert_eq!(pending(&ctx), None);
        assert_eq!(ready(&ctx), None);
        assert_eq!(refused(&ctx), None);
        request(&ctx, "second");
        let restart = Restart { paths: vec![PathBuf::from("a.pdf")] };
        answer(&ctx, restart.clone());
        assert!(!withdraw(&ctx), "an answer stays");
        assert_eq!(ready(&ctx), Some(restart));
    }
}
