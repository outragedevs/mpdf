//! Starting the app again when its window can no longer be shown.
//!
//! The software painter gives up when presenting fails even after the window's surface is made
//! anew. It then asks for a restart ([`request`]); the app answers in its next `logic` pass:
//! every document with unsaved changes is snapshotted into the recovery folder, the saved
//! documents' paths are written there for the next start to open, the recovery folder is let go
//! without deleting the snapshots, and the window closes without asking about unsaved changes.
//! The process that starts next opens those paths as it opens any file and offers the unsaved
//! documents through its usual recovery question.
//!
//! Unsaved changes are never left behind: when one of them can't be kept, the app refuses
//! ([`refused`]), keeps its window and documents, and the caller may ask again later.

/// Where a restart stands, kept in the context's memory so the presenter, which holds only the
/// context, can ask and read the answer.
#[derive(Clone, Debug)]
enum State {
    Requested(String),
    /// The name of the list of saved documents to open (when one was written) and the live
    /// JavaScript switch so the relaunched process never re-enables disabled scripts.
    Ready {
        list: Option<String>,
        javascript: bool,
    },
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
    if matches!(state(ctx), Some(State::Requested(_) | State::Ready { .. })) {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(id(), State::Requested(reason.to_owned())));
    ctx.request_repaint();
}

/// Whether the app answered [`request`]: it kept its unsaved work for the next process and
/// closed its window.
pub fn ready(ctx: &egui::Context) -> bool {
    matches!(state(ctx), Some(State::Ready { .. }))
}

/// Once [`ready`], the name of the list of saved documents the next process is to open
/// (`RecoveryStore::take_restart_files`); `None` when there were none, or it couldn't be written.
pub fn files_to_open(ctx: &egui::Context) -> Option<String> {
    match state(ctx) {
        Some(State::Ready { list, .. }) => list,
        _ => None,
    }
}

/// Once [`ready`], the session's live JavaScript switch at the moment of restart.
pub fn javascript(ctx: &egui::Context) -> Option<bool> {
    match state(ctx) {
        Some(State::Ready { javascript, .. }) => Some(javascript),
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

/// Record the app's answer, with the name of the list of saved documents to open and the live
/// JavaScript switch; [`ready`] says so from now on.
pub(crate) fn answer(ctx: &egui::Context, list: Option<String>, javascript: bool) {
    ctx.data_mut(|d| d.insert_temp(id(), State::Ready { list, javascript }));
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
        assert!(!ready(&ctx));
        assert_eq!(pending(&ctx), None);
        request(&ctx, "lost");
        assert_eq!(pending(&ctx).as_deref(), Some("lost"));
        assert!(!ready(&ctx), "asked, not answered");
    }

    #[test]
    fn the_answer_stays_and_later_requests_change_nothing() {
        let ctx = egui::Context::default();
        request(&ctx, "first");
        request(&ctx, "second");
        assert_eq!(pending(&ctx).as_deref(), Some("first"), "the first reason stands");
        assert_eq!(files_to_open(&ctx), None, "not answered");
        answer(&ctx, Some("list".into()), false);
        request(&ctx, "third");
        assert_eq!(pending(&ctx), None);
        assert!(ready(&ctx));
        assert_eq!(files_to_open(&ctx).as_deref(), Some("list"));
        assert_eq!(javascript(&ctx), Some(false));
    }

    #[test]
    fn a_refusal_is_seen_and_a_new_request_replaces_it() {
        let ctx = egui::Context::default();
        request(&ctx, "first");
        refuse(&ctx, "disk full".into());
        assert_eq!(refused(&ctx).as_deref(), Some("disk full"));
        assert!(!ready(&ctx));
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
        assert!(!ready(&ctx));
        assert_eq!(refused(&ctx), None);
        request(&ctx, "second");
        answer(&ctx, None, true);
        assert!(!withdraw(&ctx), "an answer stays");
        assert!(ready(&ctx));
    }
}
