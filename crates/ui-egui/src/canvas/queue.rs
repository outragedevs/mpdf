//! The edits a view has queued (`DocView::pending_edit`) until the frame applies them. More than
//! one can come in a frame: a click that takes the focus from a field commits what was typed in
//! it, and does what the click is for. Each is applied on its own, in order, and followed on its
//! own when pages move; none takes another's place.

use pdfcraft_engine::Edit;

/// The label of a batch that is a queue. It is never applied as a batch, so it is never shown.
pub(crate) const QUEUED: &str = "Queued edits";

/// Puts `edit`, if there is one, after what is in `queue`. Whatever makes an edit for a view puts
/// it here: set in the place of what waits, it took the place of what was typed in a field the
/// same click left.
pub(crate) fn queue(queue: &mut Option<Edit>, edit: impl Into<Option<Edit>>) {
    let Some(edit) = edit.into() else { return };
    let waiting = queue.take().map(all_queued).unwrap_or_default();
    *queue = queue_of(waiting.into_iter().chain(all_queued(edit)));
}

/// The edits of a queue, in order.
pub(crate) fn all_queued(queue: Edit) -> Vec<Edit> {
    match queue {
        Edit::Batch { label, edits } if label == QUEUED => edits,
        edit => vec![edit],
    }
}

/// `edits` as a queue.
pub(crate) fn queue_of(edits: impl IntoIterator<Item = Edit>) -> Option<Edit> {
    let mut edits: Vec<Edit> = edits.into_iter().collect();
    if edits.len() > 1 { Some(Edit::Batch { label: QUEUED.into(), edits }) } else { edits.pop() }
}

/// The edits waiting in `queue`, in order.
pub(crate) fn waiting(queue: &Option<Edit>) -> &[Edit] {
    match queue {
        Some(Edit::Batch { label, edits }) if label == QUEUED => edits,
        Some(edit) => std::slice::from_ref(edit),
        None => &[],
    }
}

/// Takes the first edit out of `queue`.
pub(crate) fn take_queued(queue: &mut Option<Edit>) -> Option<Edit> {
    let mut edits = queue.take().map(all_queued).unwrap_or_default().into_iter();
    let first = edits.next();
    *queue = queue_of(edits);
    first
}

/// The edits `edit` is made of: itself, or those of a batch (and of batches in it).
pub(crate) fn single_edits(edit: &Edit) -> Vec<&Edit> {
    let (mut single, mut left) = (Vec::new(), vec![edit]);
    while let Some(edit) = left.pop() {
        match edit {
            Edit::Batch { edits, .. } => left.extend(edits.iter().rev()),
            edit => single.push(edit),
        }
    }
    single
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rotate(degrees: i32) -> Edit {
        Edit::RotatePages { pages: vec![0], degrees: degrees.into() }
    }

    #[test]
    fn edits_wait_in_order_and_none_takes_anothers_place() {
        let mut waiting = None;
        queue(&mut waiting, None);
        assert_eq!(waiting, None);
        queue(&mut waiting, rotate(90));
        assert_eq!(waiting, Some(rotate(90)), "one edit is itself");
        // A step of several stays one.
        let step = Edit::Batch { label: "Step".into(), edits: vec![rotate(180), rotate(270)] };
        queue(&mut waiting, step.clone());
        queue(&mut waiting, rotate(-90));
        assert_eq!(super::waiting(&waiting).len(), 3);
        assert_eq!(waiting.as_ref().map(single_edits).unwrap_or_default().len(), 4);
        assert_eq!(take_queued(&mut waiting), Some(rotate(90)));
        assert_eq!(take_queued(&mut waiting), Some(step));
        assert_eq!((take_queued(&mut waiting), take_queued(&mut waiting)), (Some(rotate(-90)), None));
        assert_eq!(waiting, None);
    }
}
