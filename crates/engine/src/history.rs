//! Undo/redo: the editing state of a document, its snapshots and their labels.

use std::collections::HashSet;
use std::sync::Arc;

use crate::{AppearanceCache, Edit, EditError, Shape};

/// Undo/redo depth. Snapshots share unchanged data, so this is memory-cheap.
pub(crate) const MAX_UNDO: usize = 100;

/// Upper bound on extra bytes retained by undo/redo snapshots beyond the live document's own
/// backing buffer and overlay (`MAX_UNDO` still caps total steps). Bounds RAM across repeated
/// `Ctrl+S` saves (each creating a new backing `Arc<Vec<u8>>`) and heavy stream-replacing edits
/// such as `EnhanceScan`, while always keeping at least the most recent undo and redo steps.
pub(crate) const MAX_UNDO_EXTRA_BYTES: usize = 128 * 1024 * 1024;

/// The passwords that go with one state of a document (protection can change them).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Keys {
    /// What the renderer and inspector open the working file with (the user password).
    pub(crate) render: Option<String>,
    /// What the editor re-opens a saved file with: the strongest password known (owner if any).
    pub(crate) reopen: Option<String>,
}

/// What an edit can change, and so what the view data must be rebuilt from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    /// Anything: re-inspect the whole document.
    Full,
    /// Document-information entries; page content and appearances are unchanged.
    Metadata,
    /// Only comments: re-read the comment list from the object graph.
    Comments,
    /// Only form field values (and their widget appearances).
    Form,
    /// Link annotations; the full inspection is refreshed, but page-content indexes stay valid.
    Links,
    /// Only page content streams, resources and added content/marks: the page tree,
    /// annotations, form fields, links, outline and fonts are unchanged, so the full
    /// re-inspection is skipped (seconds on very large files).
    Content,
}

/// Edits during which field scripts run.
pub(crate) fn uses_scripts(edit: &Edit) -> bool {
    match edit {
        Edit::SetFieldValue { .. }
        | Edit::ResetForm { .. }
        | Edit::ApplyScriptChanges { .. }
        | Edit::SetFieldScript { .. }
        | Edit::SetCalculationOrder { .. } => true,
        Edit::Batch { edits, .. } => edits.iter().any(uses_scripts),
        _ => false,
    }
}

pub(crate) fn scope_of(edit: &Edit) -> Scope {
    match edit {
        Edit::SetInfo { .. } => Scope::Metadata,
        // The Attachments list is read from the whole document.
        Edit::AddAttachment { .. } | Edit::DeleteAttachment { .. } | Edit::EditAttachmentDescription { .. } => Scope::Full,
        // A file attachment also changes the Attachments list.
        Edit::AddAnnotation(a) if matches!(a.shape, Shape::Attachment { .. }) => Scope::Full,
        Edit::AddAnnotation(_)
        | Edit::PasteComments { .. }
        | Edit::AddCustomStamp { .. }
        | Edit::DeleteAnnotation { .. }
        | Edit::SetAnnotationContents { .. }
        | Edit::ReplyToAnnotation { .. }
        | Edit::SetAnnotationStatus { .. }
        | Edit::MarkAnnotation { .. }
        | Edit::LockAnnotation { .. }
        | Edit::ReplaceText { .. }
        | Edit::EraseInk { .. }
        | Edit::MoveAnnotation { .. }
        | Edit::ReshapeAnnotation { .. }
        | Edit::SetAnnotationPopup { .. }
        | Edit::ResizeAnnotation { .. }
        | Edit::StyleAnnotation { .. }
        | Edit::FillAnnotation { .. }
        | Edit::PartOpacity { .. }
        | Edit::FontSizeAnnotation { .. }
        | Edit::BorderColorAnnotation { .. }
        | Edit::BorderShapeAnnotation { .. }
        | Edit::CombPitchAnnotation { .. }
        | Edit::SetAnnotationInfo { .. } => Scope::Comments,
        Edit::AddLink { .. } | Edit::SetLink { .. } | Edit::DeleteLink { .. } | Edit::RemoveLinks { .. } | Edit::AddLinks { .. } => Scope::Links,
        Edit::SetFieldValue { .. }
        | Edit::ResetForm { .. }
        | Edit::SetFieldImage { .. }
        | Edit::SetFieldImageTarget { .. }
        | Edit::ApplyScriptChanges { .. } => Scope::Form,
        // Page content, resources and added content/marks only: the page tree, annotations,
        // fields, links and document metadata are untouched (see `refresh_content`).
        Edit::MoveObjects { .. }
        | Edit::DeleteObjects { .. }
        | Edit::EditTextLine { .. }
        | Edit::EditTextBlock { .. }
        | Edit::PrepareText { .. }
        | Edit::EditPageImage { .. }
        | Edit::EnhanceScan { .. }
        | Edit::AddText { .. }
        | Edit::AddImage { .. }
        | Edit::UpdateContent { .. }
        | Edit::DeleteContent { .. }
        | Edit::ReplaceImage { .. }
        | Edit::PasteContent { .. }
        | Edit::PasteObjects { .. }
        | Edit::AddHeaderFooter { .. }
        | Edit::AddWatermark { .. }
        | Edit::AddBackground { .. }
        | Edit::RemoveMarks { .. }
        // Recognized text is an invisible text layer stamped on its page, with its font in the
        // page's resources (#6310): a full re-inspection made applying one word cost seconds on
        // a large file.
        | Edit::AddOcrText { .. } => Scope::Content,
        Edit::Batch { edits, .. } => {
            let mut scopes = edits.iter().map(scope_of);
            let first = scopes.next().unwrap_or(Scope::Full);
            if scopes.all(|s| s == first) { first } else { Scope::Full }
        }
        _ => Scope::Full,
    }
}

/// Deduplicated `(ptr, len)` list of heap-allocated overlay streams (not borrowing the document's
/// backing file buffer) cached once per snapshot so `trim_history_to_budget` never rescans older
/// snapshots' modified objects.
pub(crate) type OverlayStreams = Arc<Vec<(usize, usize)>>;

/// One undo/redo step: its label, the document state, its passwords, what it changed, which
/// pages its object numbers mean, and its cached unborrowed overlay streams.
pub(crate) type Snapshot = (Label, pdfcraft_cos::Document, Keys, Scope, crate::page_record::PageIds, OverlayStreams);

/// Editing state of a document (absent when the document cannot be edited yet, e.g. encrypted).
#[derive(Clone)]
pub(crate) struct Editor {
    pub(crate) cos: pdfcraft_cos::Document,
    /// The file as last opened or saved. Incremental saves append to it, and Revert opens it.
    /// Undo may restore a snapshot whose own base is an earlier revision; this does not follow it.
    pub(crate) saved: Arc<Vec<u8>>,
    /// Passwords that open [`Self::saved`].
    pub(crate) saved_keys: Keys,
    /// [`Self::saved`] was never written where the document belongs: a new document (combine,
    /// extract, create) or one restored from recovery. It stays unsaved until a save, whatever
    /// undo brings back, or closing it would lose the whole document without asking.
    pub(crate) unsaved_file: bool,
    /// [`Self::saved`] is an intermediate handed-off snapshot rather than the document's last
    /// saved file on disk: `File ▸ Revert` must stay disabled until a save establishes a real
    /// saved baseline in this window.
    pub(crate) no_revert_base: bool,
    pub(crate) undo: Vec<Snapshot>,
    pub(crate) redo: Vec<Snapshot>,
    pub(crate) keys: Keys,
    /// Display appearances built for annotations without any, reused while no annotation edit
    /// runs (content edits leave every annotation dictionary alone). Cleared on any refresh
    /// that may change annotations; see [`AppearanceCache`].
    pub(crate) appearances: AppearanceCache,
    /// Display appearances drawn for form fields the file leaves to the viewer (#3470), reused
    /// for each widget while the objects it was drawn from are unchanged; see
    /// [`pdfcraft_forms::FieldAppearanceCache`].
    pub(crate) field_appearances: pdfcraft_forms::FieldAppearanceCache,
    /// The text blocks last computed for one page, reused while the document is unchanged.
    pub(crate) text_blocks: TextBlocksCache,
    /// Cached unborrowed overlay streams for `self.cos` at its current `ReadState`.
    pub(crate) live_streams: Option<(pdfcraft_cos::ReadState, OverlayStreams)>,
}

/// One page's text blocks ([`pdfcraft_edit::text_blocks`]) and the document state they were read
/// from. Opening a paragraph and applying its edit both need them, and grouping a long page is not
/// cheap. The state ([`pdfcraft_cos::ReadState`]) changes with every edit and save and returns
/// with undo, so a stale entry never matches, also after the document has been edited.
#[derive(Default)]
pub(crate) struct TextBlocksCache(std::sync::Mutex<Option<CachedTextBlocks>>);

/// The document state, the page (0-based) and its text blocks.
type CachedTextBlocks = (pdfcraft_cos::ReadState, usize, Arc<Vec<pdfcraft_edit::TextBlock>>);

impl Clone for TextBlocksCache {
    fn clone(&self) -> Self {
        // A poisoned cache only loses the cached blocks.
        Self(std::sync::Mutex::new(self.0.lock().ok().and_then(|c| c.clone())))
    }
}

impl Editor {
    /// The text blocks on `page` (0-based), from the cache when the document hasn't changed.
    pub(crate) fn text_blocks(&self, page: usize) -> Result<Arc<Vec<pdfcraft_edit::TextBlock>>, EditError> {
        if let Ok(cache) = self.text_blocks.0.lock()
            && let Some((state, p, blocks)) = cache.as_ref()
            && *p == page
            && state.matches(&self.cos)
        {
            return Ok(blocks.clone());
        }
        let blocks = Arc::new(pdfcraft_edit::text_blocks(&self.cos, page)?);
        if let Ok(mut cache) = self.text_blocks.0.lock() {
            *cache = Some((self.cos.read_state(), page, blocks.clone()));
        }
        Ok(blocks)
    }

    /// Cached unborrowed overlay streams for `self.cos`, recomputed only when `self.cos`'s
    /// `ReadState` changed since the last query.
    pub(crate) fn current_streams(&mut self) -> OverlayStreams {
        if let Some((state, streams)) = &self.live_streams
            && state.matches(&self.cos)
        {
            return streams.clone();
        }
        let streams = collect_overlay_streams(&self.cos);
        self.live_streams = Some((self.cos.read_state(), streams.clone()));
        streams
    }

    /// Enforce [`MAX_UNDO`] and a byte budget (`max_extra_bytes`) on extra backing buffers and
    /// unshared overlay streams pinned by `undo` and `redo` beyond `self.cos` and `self.saved`.
    /// Always retains at least the most recent undo step (when `undo` is non-empty) and the most
    /// recent redo step (when `redo` is non-empty) so single-step Undo→Redo never loses a heavy
    /// edit even on PDFs larger than `max_extra_bytes`. Returns `true` when older steps were
    /// dropped to stay within `max_extra_bytes`.
    pub(crate) fn trim_history_to_budget(&mut self, max_extra_bytes: usize) -> bool {
        if self.undo.len() > MAX_UNDO {
            let excess = self.undo.len() - MAX_UNDO;
            self.undo.drain(..excess);
        }
        let mut dropped_for_budget = false;
        let live_streams = self.current_streams();
        let (mut seen_bases, mut seen_streams) = self.seed_live_buffers(&live_streams);
        let mut used = 0usize;
        // Account for both mandatory newest steps (latest undo and latest redo) first so neither
        // stack can admit older entries that crowd out the other mandatory step's memory budget.
        if let Some(newest_undo) = self.undo.last() {
            let delta = snapshot_delta(&newest_undo.1, &newest_undo.5, &seen_bases, &seen_streams);
            used = used.saturating_add(delta.bytes);
            delta.commit(&mut seen_bases, &mut seen_streams);
        }
        if let Some(newest_redo) = self.redo.last() {
            let delta = snapshot_delta(&newest_redo.1, &newest_redo.5, &seen_bases, &seen_streams);
            used = used.saturating_add(delta.bytes);
            delta.commit(&mut seen_bases, &mut seen_streams);
        }
        if self.undo.len() > 1 {
            for i in (0..self.undo.len() - 1).rev() {
                let delta = snapshot_delta(&self.undo[i].1, &self.undo[i].5, &seen_bases, &seen_streams);
                let next = used.saturating_add(delta.bytes);
                // Never drop a zero-cost step (e.g. light edits sharing a retained base):
                // dropping it would free 0 bytes.
                if delta.bytes > 0 && next > max_extra_bytes {
                    self.undo.drain(..=i);
                    dropped_for_budget = true;
                    break;
                }
                used = next;
                delta.commit(&mut seen_bases, &mut seen_streams);
            }
        }
        if self.redo.len() > 1 {
            for i in (0..self.redo.len() - 1).rev() {
                let delta = snapshot_delta(&self.redo[i].1, &self.redo[i].5, &seen_bases, &seen_streams);
                let next = used.saturating_add(delta.bytes);
                if delta.bytes > 0 && next > max_extra_bytes {
                    self.redo.drain(..=i);
                    dropped_for_budget = true;
                    break;
                }
                used = next;
                delta.commit(&mut seen_bases, &mut seen_streams);
            }
        }
        dropped_for_budget
    }

    /// Extra backing-file and overlay-stream bytes currently pinned by `undo` and `redo` beyond
    /// the live document (`self.cos` and `self.saved`).
    #[cfg(test)]
    pub(crate) fn extra_history_bytes(&mut self) -> usize {
        let live_streams = self.current_streams();
        let (mut seen_bases, mut seen_streams) = self.seed_live_buffers(&live_streams);
        let mut total = 0usize;
        for snap in self.undo.iter().rev().chain(self.redo.iter().rev()) {
            let delta = snapshot_delta(&snap.1, &snap.5, &seen_bases, &seen_streams);
            total = total.saturating_add(delta.bytes);
            delta.commit(&mut seen_bases, &mut seen_streams);
        }
        total
    }

    fn seed_live_buffers(&self, live_streams: &[(usize, usize)]) -> (HashSet<usize>, HashSet<(usize, usize)>) {
        let mut seen_bases = HashSet::new();
        seen_bases.insert(Arc::as_ptr(self.cos.bytes()) as usize);
        seen_bases.insert(Arc::as_ptr(&self.saved) as usize);
        let seen_streams: HashSet<(usize, usize)> = live_streams.iter().copied().collect();
        (seen_bases, seen_streams)
    }
}

/// Collect deduplicated `(ptr, len)` keys for heap-allocated streams in `cos`'s overlay that do
/// not borrow from `cos.bytes()`.
pub(crate) fn collect_overlay_streams(cos: &pdfcraft_cos::Document) -> OverlayStreams {
    if !cos.is_modified() {
        return Arc::new(Vec::new());
    }
    let base = cos.bytes();
    let mut seen_objs = HashSet::new();
    let mut seen_streams = HashSet::new();
    let mut streams = Vec::new();
    for num in cos.modified_objects() {
        let obj = cos.get(pdfcraft_cos::ObjRef::new(num, cos.generation(num)));
        if !seen_objs.insert(Arc::as_ptr(&obj) as usize) {
            continue;
        }
        if let pdfcraft_cos::Object::Stream(s) = obj.as_ref()
            && !borrows_base(s.raw.as_ptr(), s.raw.len(), base)
        {
            let key = (s.raw.as_ptr() as usize, s.raw.len());
            if seen_streams.insert(key) {
                streams.push(key);
            }
        }
    }
    Arc::new(streams)
}

struct SnapshotDelta {
    bytes: usize,
    new_base: Option<usize>,
    new_streams: Vec<(usize, usize)>,
}

impl SnapshotDelta {
    fn commit(self, seen_bases: &mut HashSet<usize>, seen_streams: &mut HashSet<(usize, usize)>) {
        if let Some(b) = self.new_base {
            seen_bases.insert(b);
        }
        seen_streams.extend(self.new_streams);
    }
}

/// Whether `ptr..ptr+len` is a slice view into `base` (already counted via `seen_bases`).
fn borrows_base(ptr: *const u8, len: usize, base: &[u8]) -> bool {
    let start = base.as_ptr() as usize;
    let end = start.saturating_add(base.len());
    let p = ptr as usize;
    p >= start && p.saturating_add(len) <= end
}

fn snapshot_delta(
    cos: &pdfcraft_cos::Document,
    streams: &[(usize, usize)],
    seen_bases: &HashSet<usize>,
    seen_streams: &HashSet<(usize, usize)>,
) -> SnapshotDelta {
    let mut bytes = 0usize;
    let base_buf = cos.bytes();
    let base_ptr = Arc::as_ptr(base_buf) as usize;
    let new_base = if seen_bases.contains(&base_ptr) {
        None
    } else {
        bytes = bytes.saturating_add(base_buf.len());
        Some(base_ptr)
    };
    let mut new_streams = Vec::new();
    for &(ptr, len) in streams {
        let key = (ptr, len);
        if !seen_streams.contains(&key) {
            bytes = bytes.saturating_add(len);
            new_streams.push(key);
        }
    }
    SnapshotDelta { bytes, new_base, new_streams }
}

/// What an edit is called in the Edit menu and in the history ("Undo Rotate pages"), in two parts:
/// a whole English wording, and the one value the document itself supplies for the wording's hole
/// (a file name, a field name). An interface in another language looks the wording up and says the
/// label with [`said`](Self::said); [`as_str`](Self::as_str) is the English, said the same way, so
/// the two cannot drift apart.
#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    /// The wording, with one named hole (`{name}`) where `value` goes. Listed in [`EDIT_LABELS`](crate::EDIT_LABELS).
    pub wording: &'static str,
    /// What the document supplies, when the wording has a hole for it.
    pub value: Option<String>,
    text: String,
}

impl Label {
    /// A wording with nothing to fill in.
    pub fn of(wording: &'static str) -> Self {
        Self { wording, value: None, text: wording.to_string() }
    }

    /// A wording whose hole the document fills in.
    pub fn with(wording: &'static str, value: impl Into<String>) -> Self {
        let mut label = Self { wording, value: Some(value.into()), text: String::new() };
        label.text = label.said(wording);
        label
    }

    /// The label read with this wording: the interface's translation of [`wording`](Self::wording),
    /// or the English wording itself. What the document supplies goes in as it stands and is not
    /// read again, so a name with braces in it stays whole.
    pub fn said(&self, wording: &str) -> String {
        let Some(value) = &self.value else { return wording.to_owned() };
        // `{` and `}` are ASCII, so these are char boundaries.
        match (wording.find('{'), wording.find('}')) {
            (Some(open), Some(close)) if open < close => {
                let mut said = String::with_capacity(wording.len() + value.len());
                said.push_str(&wording[..open]);
                said.push_str(value);
                said.push_str(&wording[close + 1..]);
                said
            }
            // A translation that lost its hole is said as it stands rather than losing the value.
            _ => wording.to_owned(),
        }
    }

    /// The label as English reads it.
    pub fn as_str(&self) -> &str {
        &self.text
    }
}

impl std::fmt::Display for Label {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

/// The passwords after `edit`, if it changes them.
pub(crate) fn keys_after(edit: &Edit) -> Option<Keys> {
    match edit {
        Edit::Protect(p) => {
            Some(Keys { render: p.open_password.clone(), reopen: p.permissions_password.clone().or_else(|| p.open_password.clone()) })
        }
        Edit::RemoveProtection => Some(Keys::default()),
        Edit::Batch { edits, .. } => edits.iter().rev().find_map(keys_after),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn padded_pdf(pad_bytes: usize) -> Arc<Vec<u8>> {
        let mut d = pdfcraft_cos::Document::new_empty();
        let filler = d.add(pdfcraft_cos::Object::Stream(pdfcraft_cos::Stream::from_raw(pdfcraft_cos::Dict::new(), vec![b'A'; pad_bytes])));
        let root = d.root().unwrap();
        let pages_ref = d.get(root).as_dict().unwrap().get(b"Pages").and_then(pdfcraft_cos::Object::as_ref).unwrap();
        let mut page = pdfcraft_cos::Dict::new();
        page.set(b"Type".to_vec(), pdfcraft_cos::Object::Name(b"Page".to_vec()));
        page.set(b"Parent".to_vec(), pdfcraft_cos::Object::Ref(pages_ref));
        page.set(b"MediaBox".to_vec(), pdfcraft_cos::Object::Array(vec![0.into(), 0.into(), 200.into(), 200.into()]));
        page.set(b"Contents".to_vec(), pdfcraft_cos::Object::Ref(filler));
        let page_ref = d.add(pdfcraft_cos::Object::Dict(page));
        d.update_dict(pages_ref, |pd| {
            pd.set(b"Kids".to_vec(), pdfcraft_cos::Object::Array(vec![pdfcraft_cos::Object::Ref(page_ref)]));
            pd.set(b"Count".to_vec(), 1i64);
        })
        .unwrap();
        Arc::new(pdfcraft_cos::write_full(&d, &pdfcraft_cos::SaveOptions::default()).unwrap())
    }

    fn make_editor(bytes: Arc<Vec<u8>>) -> Editor {
        let cos = pdfcraft_cos::Document::open(bytes.clone()).unwrap();
        Editor {
            cos,
            saved: bytes,
            saved_keys: Keys::default(),
            unsaved_file: false,
            no_revert_base: false,
            undo: Vec::new(),
            redo: Vec::new(),
            keys: Keys::default(),
            appearances: AppearanceCache::default(),
            field_appearances: pdfcraft_forms::FieldAppearanceCache::default(),
            text_blocks: TextBlocksCache::default(),
            live_streams: None,
        }
    }

    fn snap(name: &'static str, cos: pdfcraft_cos::Document) -> Snapshot {
        let streams = collect_overlay_streams(&cos);
        (Label::of(name), cos, Keys::default(), Scope::Full, crate::page_record::PageIds::default(), streams)
    }

    #[test]
    fn trim_history_bounds_distinct_saved_bases_and_keeps_at_least_one_undo() {
        let base_bytes = padded_pdf(64 * 1024);
        let one_len = base_bytes.len();
        let mut editor = make_editor(padded_pdf(64 * 1024));
        // Push 6 distinct saved revisions (~64 KiB each = ~384 KiB total).
        for _ in 0..6 {
            let b = padded_pdf(64 * 1024);
            let cos = pdfcraft_cos::Document::open(b).unwrap();
            editor.undo.push(snap("Save", cos));
        }
        // Budget fits 2 distinct bases (~128 KiB), dropping the oldest 4.
        let budget = one_len * 2 + 1024;
        assert!(editor.trim_history_to_budget(budget));
        assert_eq!(editor.undo.len(), 2, "only the 2 newest saved bases fit within budget");
        assert!(editor.extra_history_bytes() <= budget);

        // Even when budget is smaller than a single revision, the newest undo step survives —
        // and earlier zero-cost steps sharing that exact same base survive alongside it.
        let shared_old = editor.undo[1].1.clone();
        editor.undo.insert(1, snap("SameBase", shared_old));
        assert!(editor.trim_history_to_budget(1024));
        assert_eq!(editor.undo.len(), 2, "newest undo step plus zero-cost steps sharing its base survive");
    }

    #[test]
    fn trim_history_keeps_newest_redo_over_budget_and_drops_older_redo() {
        let mut editor = make_editor(padded_pdf(16 * 1024));
        let older_redo = pdfcraft_cos::Document::open(padded_pdf(32 * 1024)).unwrap();
        let newest_redo = pdfcraft_cos::Document::open(padded_pdf(32 * 1024)).unwrap();
        editor.redo.push(snap("OlderRedo", older_redo));
        editor.redo.push(snap("NewestRedo", newest_redo));

        // Even when the newest redo alone exceeds the budget, Undo→Redo must keep it while
        // older redo entries beyond budget are discarded.
        assert!(editor.trim_history_to_budget(4 * 1024));
        assert_eq!(editor.redo.len(), 1);
        assert_eq!(editor.redo[0].0.as_str(), "NewestRedo");

        // Re-running trim when only the mandatory newest redo remains reports no drop.
        assert!(!editor.trim_history_to_budget(4 * 1024));
        assert_eq!(editor.redo.len(), 1);

        // Mandatory newest undo (40 KiB) + mandatory newest redo (80 KiB) fit in 128 KiB, so an
        // older undo (48 KiB) must be dropped rather than letting total exceed 128 KiB.
        let mut ed2 = make_editor(padded_pdf(4 * 1024));
        ed2.undo.push(snap("OlderUndo", pdfcraft_cos::Document::open(padded_pdf(48 * 1024)).unwrap()));
        ed2.undo.push(snap("NewestUndo", pdfcraft_cos::Document::open(padded_pdf(40 * 1024)).unwrap()));
        ed2.redo.push(snap("NewestRedo", pdfcraft_cos::Document::open(padded_pdf(80 * 1024)).unwrap()));
        assert!(ed2.trim_history_to_budget(128 * 1024));
        assert_eq!(ed2.undo.len(), 1);
        assert_eq!(ed2.undo[0].0.as_str(), "NewestUndo");
        assert_eq!(ed2.redo.len(), 1);
        assert!(ed2.extra_history_bytes() <= 128 * 1024);
    }

    #[test]
    fn trim_history_counts_shared_base_once_and_evicts_heavy_overlay_streams() {
        let base = padded_pdf(32 * 1024);
        let mut editor = make_editor(base.clone());
        // 15 light edits sharing the live base cost 0 extra bytes and all survive a tiny budget.
        for _ in 0..15 {
            let mut c = editor.cos.clone();
            c.add(pdfcraft_cos::Object::Int(42));
            editor.undo.push(snap("Light", c));
        }
        assert!(!editor.trim_history_to_budget(4 * 1024));
        assert_eq!(editor.undo.len(), 15, "shared-base light edits cost 0 extra bytes");
        assert_eq!(editor.extra_history_bytes(), 0);

        // Now add 5 heavy overlay streams (16 KiB each) on the same base.
        editor.undo.clear();
        for i in 0..5u8 {
            let mut c = editor.cos.clone();
            c.add(pdfcraft_cos::Object::Stream(pdfcraft_cos::Stream::from_raw(pdfcraft_cos::Dict::new(), vec![i; 16 * 1024])));
            editor.undo.push(snap("Heavy", c));
        }
        // Budget of 36 KiB fits 2 heavy overlays (32 KiB) and drops the oldest 3.
        assert!(editor.trim_history_to_budget(36 * 1024));
        assert_eq!(editor.undo.len(), 2);
        assert!(editor.extra_history_bytes() <= 36 * 1024);

        // An older redo sharing a base that was ONLY in a dropped undo snapshot is still counted
        // properly and dropped, while the newest redo survives.
        let orphan_base = padded_pdf(20 * 1024);
        let orphan_cos = pdfcraft_cos::Document::open(orphan_base).unwrap();
        let newest_redo_cos = editor.cos.clone();
        editor.undo.insert(0, snap("DroppedUndo", orphan_cos.clone()));
        editor.redo.push(snap("OlderRedoOnOrphan", orphan_cos));
        editor.redo.push(snap("NewestLightRedo", newest_redo_cos));
        assert!(editor.trim_history_to_budget(36 * 1024));
        assert_eq!(editor.redo.len(), 1);
        assert_eq!(editor.redo[0].0.as_str(), "NewestLightRedo");
        assert!(editor.extra_history_bytes() <= 36 * 1024, "older redo referencing dropped undo base must not bypass budget");
    }
}
