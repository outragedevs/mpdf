//! Where the pages a caller knew are now.
//!
//! A page index names another page once a page before it is inserted, deleted or moved, so a
//! caller that holds a place on a page across changes follows the page itself ([`PageRecord`]).
//! An object's number alone does not say which page it is: a full save numbers the objects anew,
//! undo goes back to the numbers before one, a reload opens another file, and undo of an insertion
//! gives the number free for the next page that is inserted. So every state of the graph says what
//! its numbers mean ([`PageIds`]), the states undo, redo and Revert bring back included, and a page
//! keeps one identity through all of them. [`Document::page_places`] names a place only for a page
//! of the same identity.
//!
//! The form's fields and widgets keep theirs the same way, for an edit that was made for one of
//! them ([`crate::edit_follow`]).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use pdfcraft_cos::ObjRef;

use crate::Document;

/// A number no other state of any document has.
fn fresh() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Which page, field or widget it is: the object it was when it was first known, and the line of
/// states (no undo and no save in between, so that no number was given away twice) it was known in.
type PageId = (u64, ObjRef);

/// What the object numbers of one state of a document's working graph mean, as far as its pages
/// and its form go. Kept with each undo and redo step, as the numbers are those of its own graph.
#[derive(Clone, Debug)]
pub(crate) struct PageIds {
    /// The numbering of the objects: another one after a full save.
    numbering: u64,
    /// The line of states the objects not in `known` came to be in.
    line: u64,
    /// The pages, fields and widgets that came from another line.
    known: Arc<HashMap<ObjRef, PageId>>,
}

impl Default for PageIds {
    fn default() -> Self {
        Self { numbering: fresh(), line: fresh(), known: Arc::default() }
    }
}

impl PageIds {
    /// Which page, field or widget the object is.
    pub(crate) fn of(&self, object: ObjRef) -> PageId {
        self.known.get(&object).copied().unwrap_or((self.line, object))
    }

    /// Whether both number the same objects by the same numbers.
    pub(crate) fn same_numbering(&self, other: &Self) -> bool {
        self.numbering == other.numbering
    }

    /// The state goes on from here by other numbers: its objects `now` are `ids`, and whatever else
    /// becomes one later is none that was known.
    fn going_on(&self, now: Vec<ObjRef>, ids: impl Iterator<Item = PageId>, numbering: u64) -> Self {
        let known: HashMap<ObjRef, PageId> = now.into_iter().zip(ids).collect();
        // Undoing many steps that left the pages alone keeps one map.
        let known = if known == *self.known { self.known.clone() } else { Arc::new(known) };
        Self { numbering, line: fresh(), known }
    }
}

/// The objects of `doc` that keep an identity: its pages, in page order, and its form's fields,
/// each with its widgets.
fn objects(doc: &pdfcraft_cos::Document) -> (Vec<ObjRef>, Vec<ObjRef>) {
    let fields = pdfcraft_forms::fields(doc);
    let form = fields.iter().flat_map(|f| std::iter::once(f.obj).chain(f.widgets.iter().map(|w| w.obj)));
    (pdfcraft_forms::page_objects(doc), form.collect())
}

/// What a rewrite keeps of a form's fields: their order, and these.
fn form_shape(doc: &pdfcraft_cos::Document) -> Vec<(String, pdfcraft_forms::FieldKind, usize)> {
    pdfcraft_forms::fields(doc).into_iter().map(|f| (f.name, f.kind, f.widgets.len())).collect()
}

/// What the object numbers mean in the working graph, and in the file as last opened or saved.
#[derive(Default)]
pub(crate) struct Numbering {
    pub(crate) now: PageIds,
    saved: Option<PageIds>,
}

impl Numbering {
    /// A full save rewrote the graph `before` as `now`: the file has the same pages in the same
    /// order, by other numbers.
    pub(crate) fn rewritten(&mut self, before: &pdfcraft_cos::Document, now: &pdfcraft_cos::Document) {
        let same_form = form_shape(before) == form_shape(now);
        let ((before, before_form), (now, now_form)) = (objects(before), objects(now));
        // Each is the one in its place, when there are as many: no number says which it is.
        let mut pairs: Vec<(ObjRef, ObjRef)> = Vec::new();
        if now.len() == before.len() {
            pairs.extend(before.into_iter().zip(now));
        }
        if same_form {
            pairs.extend(before_form.into_iter().zip(now_form));
        }
        let ids: Vec<PageId> = pairs.iter().map(|(was, _)| self.now.of(*was)).collect();
        self.now = self.now.going_on(pairs.into_iter().map(|(_, now)| now).collect(), ids.into_iter(), fresh());
    }

    /// An incremental save kept the numbers of the working graph, which is `now` the file. What
    /// was added and removed again before it is not in the file, and its number may be free.
    pub(crate) fn kept(&mut self, now: &pdfcraft_cos::Document) {
        let (mut kept, form) = objects(now);
        kept.extend(form);
        let ids: Vec<PageId> = kept.iter().map(|object| self.now.of(*object)).collect();
        self.now = self.now.going_on(kept, ids.into_iter(), self.now.numbering);
    }

    /// The working graph is the file that Revert goes back to.
    pub(crate) fn saved(&mut self) {
        self.saved = Some(self.now.clone());
    }

    /// What the numbers of that file mean.
    pub(crate) fn of_saved(&mut self) -> PageIds {
        // Nothing was saved or stepped yet, so `now` is still what the file's numbers meant as it
        // was opened.
        self.saved.get_or_insert_with(|| self.now.clone()).clone()
    }

    /// Undo, redo or Revert brought back the graph `now`, whose numbers meant `ids`. Returns
    /// what those of the graph left behind mean. The numbers that are free in `now` may have been
    /// given to pages since, and will be given to others.
    pub(crate) fn stepped(&mut self, now: &pdfcraft_cos::Document, ids: PageIds) -> PageIds {
        // Before `now` is another line than the one that began with the file.
        self.of_saved();
        let (mut objects, form) = objects(now);
        objects.extend(form);
        let known: Vec<PageId> = objects.iter().map(|object| ids.of(*object)).collect();
        let restored = self.now.going_on(objects, known.into_iter(), ids.numbering);
        std::mem::replace(&mut self.now, restored)
    }
}

/// The pages and the form of a document as they were at one moment ([`Document::page_record`]).
#[derive(Clone)]
pub struct PageRecord {
    numbering: u64,
    generation: u64,
    /// How many pages the document showed.
    count: usize,
    /// Which pages, in page order.
    pages: Arc<[PageId]>,
    /// What the objects of the graph are.
    pub(crate) ids: PageIds,
    pub(crate) form: Arc<Vec<pdfcraft_forms::Field>>,
    /// The graph, for what is on the pages; `None` for a document that can't be edited.
    pub(crate) graph: Option<pdfcraft_cos::Document>,
    /// Whether the document was laid out from its XFA template.
    pub(crate) xfa: bool,
}

/// The form's values are not shown: one may be a password.
impl std::fmt::Debug for PageRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageRecord")
            .field("numbering", &self.numbering)
            .field("generation", &self.generation)
            .field("pages", &self.pages)
            .finish_non_exhaustive()
    }
}

impl PageRecord {
    /// Whether page `i` of the record is its `i`th object. A page tree that lists a page twice,
    /// or one the graph can't be walked for, shows other pages than there are objects.
    fn lists_every_page(&self) -> bool {
        self.pages.len() == self.count
    }

    /// The object of page `i`; `None` when the objects don't tell which page it is.
    pub(crate) fn page_object(&self, i: usize) -> Option<ObjRef> {
        let graph = self.graph.as_ref().filter(|_| self.lists_every_page())?;
        pdfcraft_forms::page_objects(graph).get(i).copied()
    }
}

/// Where the pages of a [`PageRecord`] are now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PagePlaces {
    /// Each page's index now; `None` when the page is gone or can't be told any more.
    pub places: Vec<Option<usize>>,
    /// The objects have other numbers than when the record was made: no other number kept since
    /// then (a field's, a widget's) says anything.
    pub renumbered: bool,
}

/// The page objects of the working graph of `doc`, in page order.
fn pages_of(doc: &Document) -> Vec<ObjRef> {
    doc.editor.as_ref().map(|e| pdfcraft_forms::page_objects(&e.cos)).unwrap_or_default()
}

impl Document {
    /// The document's pages as they are now, to be found again later with
    /// [`Document::page_places`]. Walks the page tree.
    pub fn page_record(&self) -> PageRecord {
        let ids = &self.numbering.now;
        let pages = pages_of(self).into_iter().map(|page| ids.of(page)).collect();
        PageRecord {
            numbering: ids.numbering,
            generation: self.generation,
            count: self.info.pages.len(),
            pages,
            ids: ids.clone(),
            form: self.form.clone(),
            graph: self.editor.as_ref().map(|e| e.cos.clone()),
            xfa: self.xfa.is_some(),
        }
    }

    /// Whether the pages can't have changed since `record` was made.
    pub fn is_recorded(&self, record: &PageRecord) -> bool {
        record.generation == self.generation && record.numbering == self.numbering.now.numbering
    }

    /// Where the pages of `before` are in `now` (a record just made of this document). A page
    /// is named a place only when it is known to be the same page.
    pub fn page_places(&self, before: &PageRecord, now: &PageRecord) -> PagePlaces {
        let unchanged = before.count == now.count && before.pages == now.pages && (!before.pages.is_empty() || before.numbering == now.numbering);
        let places = if unchanged {
            (0..before.count).map(Some).collect()
        } else if before.lists_every_page() && now.lists_every_page() {
            let at: HashMap<PageId, usize> = now.pages.iter().enumerate().map(|(i, page)| (*page, i)).collect();
            before.pages.iter().map(|page| at.get(page).copied()).collect()
        } else {
            vec![None; before.count]
        };
        PagePlaces { places, renumbered: before.numbering != now.numbering }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use crate::{DocId, Edit, PageRecord, Session};

    /// Pages of widths 101, 102 and 103, with unused objects before the pages: a full rewrite
    /// drops those, and gives their numbers to other objects.
    fn three_pages() -> Vec<u8> {
        let mut objs =
            vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string(), "<< /Type /Pages /Kids [5 0 R 4 0 R 6 0 R] /Count 3 >>".into(), "(unused)".into()];
        objs.extend([102, 101, 103].map(|w| format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} 300] >>")));
        let mut pdf = b"%PDF-1.7\n".to_vec();
        for (i, o) in objs.iter().enumerate() {
            pdf.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        pdf.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\n%%EOF\n", objs.len() + 1).as_bytes());
        pdf
    }

    fn open() -> (Session, DocId) {
        let mut s = Session::new();
        let id = s.open("three.pdf", None, three_pages().into(), None).unwrap();
        (s, id)
    }

    fn widths(s: &Session, id: DocId) -> Vec<f32> {
        s.get(id).unwrap().info.pages.iter().map(|p| p.width).collect()
    }

    /// Where the pages of `record` are now; every page that has a place has the width it had.
    fn places(s: &Session, id: DocId, record: &PageRecord, were: &[f32]) -> Vec<Option<usize>> {
        let doc = s.get(id).unwrap();
        let places = doc.page_places(record, &doc.page_record()).places;
        let now = widths(s, id);
        assert_eq!(places.len(), were.len());
        for (i, p) in places.iter().enumerate() {
            assert!(p.is_none_or(|p| now[p] == were[i]), "page {i} is said to be at {p:?}, which is another page");
        }
        places
    }

    fn renumbered(s: &Session, id: DocId, record: &PageRecord) -> bool {
        let doc = s.get(id).unwrap();
        doc.page_places(record, &doc.page_record()).renumbered
    }

    fn save_full(s: &mut Session, id: DocId) {
        let bytes = s.save_full_bytes(id).unwrap();
        s.mark_saved(id, bytes, None).unwrap();
    }

    fn blank(at: usize) -> Edit {
        Edit::InsertBlankPage { at, width: 200.0, height: 300.0 }
    }

    #[test]
    fn pages_are_followed_by_their_objects() {
        let changes: [(Edit, [Option<usize>; 3]); 4] = [
            (Edit::DeletePages { pages: vec![0] }, [None, Some(0), Some(1)]),
            (blank(0), [Some(1), Some(2), Some(3)]),
            (Edit::MovePages { pages: vec![2], to: 0 }, [Some(1), Some(2), Some(0)]),
            (Edit::ReversePages { pages: vec![0, 1, 2] }, [Some(2), Some(1), Some(0)]),
        ];
        for (edit, expected) in changes {
            let (mut s, id) = open();
            let (record, were) = (s.get(id).unwrap().page_record(), widths(&s, id));
            assert!(s.get(id).unwrap().is_recorded(&record));
            s.apply(id, edit).unwrap();
            assert!(!s.get(id).unwrap().is_recorded(&record));
            assert_eq!(places(&s, id, &record, &were), expected);
        }
    }

    /// A full save gives the pages' numbers to other objects. The pages are followed across the
    /// save itself, also after pages were moved before it and deleted after it.
    #[test]
    fn pages_are_followed_across_a_full_save() {
        let (mut s, id) = open();
        let (record, were) = (s.get(id).unwrap().page_record(), widths(&s, id));
        s.apply(id, Edit::MovePages { pages: vec![2], to: 0 }).unwrap();
        save_full(&mut s, id);
        assert_eq!(places(&s, id, &record, &were), [Some(1), Some(2), Some(0)]);
        s.apply(id, Edit::DeletePages { pages: vec![1] }).unwrap();
        assert_eq!(places(&s, id, &record, &were), [None, Some(1), Some(0)]);
    }

    /// Undo across a full save brings back a graph with the numbers from before it, where a
    /// page's number is another page's. The pages are followed as what they are, and the numbers
    /// count as others.
    #[test]
    fn numbers_are_not_compared_across_a_renumbering() {
        let (mut s, id) = open();
        s.apply(id, Edit::DeletePages { pages: vec![0] }).unwrap();
        save_full(&mut s, id);
        let (record, were) = (s.get(id).unwrap().page_record(), widths(&s, id));
        let numbers = s.get(id).unwrap().page_objects();
        s.undo(id).unwrap();
        let reused = s.get(id).unwrap().page_objects();
        assert!(numbers.iter().any(|p| reused.contains(p)), "the two graphs use one number for two pages");
        assert_eq!(places(&s, id, &record, &were), [Some(1), Some(2)]);
        assert!(renumbered(&s, id, &record));
        // Redo is across it once more.
        let (record, were) = (s.get(id).unwrap().page_record(), widths(&s, id));
        s.redo(id).unwrap();
        assert_eq!(places(&s, id, &record, &were), [None, Some(0), Some(1)]);
        assert!(renumbered(&s, id, &record));
        // And so is Revert (from the other side of the save).
        s.undo(id).unwrap();
        let (record, were) = (s.get(id).unwrap().page_record(), widths(&s, id));
        s.revert(id).unwrap();
        assert_eq!(places(&s, id, &record, &were), [None, Some(0), Some(1)]);
        assert!(renumbered(&s, id, &record));
        // A reload opens another file.
        let (record, were) = (s.get(id).unwrap().page_record(), widths(&s, id));
        s.reload(id, three_pages().into()).unwrap();
        assert_eq!(places(&s, id, &record, &were), [None; 2]);
        assert!(renumbered(&s, id, &record));
    }

    /// Saved on from before a full save, the file still continues that save's bytes: the numbers
    /// in it are the earlier ones all the same.
    #[test]
    fn a_file_saved_from_before_a_renumbering_has_the_earlier_numbers() {
        let (mut s, id) = open();
        s.apply(id, Edit::MovePages { pages: vec![2], to: 0 }).unwrap();
        save_full(&mut s, id);
        let (record, were) = (s.get(id).unwrap().page_record(), widths(&s, id));
        s.undo(id).unwrap();
        let bytes = s.save_bytes(id).unwrap();
        s.mark_saved(id, bytes, None).unwrap();
        assert_eq!(places(&s, id, &record, &were), [Some(2), Some(0), Some(1)]);
        let (record, were) = (s.get(id).unwrap().page_record(), widths(&s, id));
        s.redo(id).unwrap();
        assert_eq!(places(&s, id, &record, &were), [Some(1), Some(2), Some(0)]);
        assert!(renumbered(&s, id, &record));
    }

    /// Two saves since the record.
    #[test]
    fn pages_are_followed_across_two_renumberings() {
        let (mut s, id) = open();
        let (record, were) = (s.get(id).unwrap().page_record(), widths(&s, id));
        save_full(&mut s, id);
        s.apply(id, blank(0)).unwrap();
        save_full(&mut s, id);
        assert_eq!(places(&s, id, &record, &were), [Some(1), Some(2), Some(3)]);
    }

    /// Undo of an insertion frees the page's number, and the next page inserted takes it.
    #[test]
    fn a_number_given_to_another_page_is_not_that_page() {
        let (mut s, id) = open();
        s.apply(id, Edit::InsertBlankPage { at: 1, width: 150.0, height: 300.0 }).unwrap();
        let (record, were) = (s.get(id).unwrap().page_record(), widths(&s, id));
        s.undo(id).unwrap();
        s.apply(id, blank(0)).unwrap();
        assert!(s.get(id).unwrap().page_objects().contains(&record.pages[1].1), "the new page has the number");
        assert_eq!(places(&s, id, &record, &were), [Some(1), None, Some(2), Some(3)]);
        // A record made since knows the page that has the number now, across a save too.
        let (record, were) = (s.get(id).unwrap().page_record(), widths(&s, id));
        s.apply(id, Edit::MovePages { pages: vec![0], to: 4 }).unwrap();
        assert_eq!(places(&s, id, &record, &were), [Some(3), Some(0), Some(1), Some(2)]);
    }

    /// A number the page has that took it from an undone one: a record of either is followed
    /// across a full save as the page it means.
    #[test]
    fn a_reused_number_is_carried_for_the_page_that_has_it() {
        let (mut s, id) = open();
        s.apply(id, Edit::InsertBlankPage { at: 1, width: 150.0, height: 300.0 }).unwrap();
        let earlier = (s.get(id).unwrap().page_record(), widths(&s, id));
        s.undo(id).unwrap();
        s.apply(id, blank(0)).unwrap();
        let later = (s.get(id).unwrap().page_record(), widths(&s, id));
        assert!(later.0.pages.iter().any(|(_, page)| *page == earlier.0.pages[1].1), "the number is given twice");
        save_full(&mut s, id);
        assert_eq!(places(&s, id, &later.0, &later.1), [Some(0), Some(1), Some(2), Some(3)]);
        assert_eq!(places(&s, id, &earlier.0, &earlier.1), [Some(1), None, Some(2), Some(3)]);
    }

    /// Any order of changes, saves, undo, redo and Revert, against what is true: every page has a
    /// width no other page ever has. A record made at any time names each page's place, and none
    /// for a page that is not there.
    #[test]
    fn every_record_says_where_its_pages_are() {
        let mut steps = [0_usize; 10];
        for seed in 1..=120_u64 {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut random = |below: usize| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 33) as usize % below.max(1)
            };
            let (mut s, id) = open();
            let mut records: Vec<(PageRecord, Vec<f32>)> = Vec::new();
            let mut width = 110.0;
            let mut history = Vec::new();
            for _ in 0..30 {
                let count = s.get(id).unwrap().info.pages.len();
                let step = random(10);
                match step {
                    0 | 1 => {
                        width += 1.0;
                        s.apply(id, Edit::InsertBlankPage { at: random(count + 1), width, height: 300.0 }).unwrap();
                    }
                    2 if count > 1 => s.apply(id, Edit::DeletePages { pages: vec![random(count)] }).unwrap(),
                    3 => s.apply(id, Edit::MovePages { pages: vec![random(count)], to: random(count + 1) }).unwrap_or_default(),
                    4 | 5 if s.get(id).unwrap().can_undo().is_some() => drop(s.undo(id).unwrap()),
                    6 if s.get(id).unwrap().can_redo().is_some() => drop(s.redo(id).unwrap()),
                    7 => save_full(&mut s, id),
                    8 => {
                        let bytes = s.save_bytes(id).unwrap();
                        s.mark_saved(id, bytes, None).unwrap();
                    }
                    9 if random(3) == 0 => s.revert(id).unwrap(),
                    _ => continue,
                }
                steps[step] += 1;
                history.push(step);
                let now = widths(&s, id);
                for (record, were) in &records {
                    let expected: Vec<Option<usize>> = were.iter().map(|w| now.iter().position(|n| n == w)).collect();
                    let doc = s.get(id).unwrap();
                    let got = doc.page_places(record, &doc.page_record()).places;
                    assert_eq!(got, expected, "seed {seed}, steps {history:?}: {were:?} -> {now:?}");
                }
                if random(2) == 0 {
                    records.push((s.get(id).unwrap().page_record(), now));
                }
            }
        }
        assert!(steps.iter().all(|n| *n > 20), "{steps:?}");
    }
}
