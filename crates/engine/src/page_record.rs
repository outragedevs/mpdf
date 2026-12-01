//! Where the pages a caller knew are now.
//!
//! A page index names another page once a page before it is inserted, deleted or moved, so a
//! caller that holds a place on a page across changes follows the page by its object
//! ([`PageRecord`]). An object's number says which page it is only while the graph numbers its
//! objects the same way: a full save (or undo, redo or Revert across one) numbers them anew, a
//! reload opens another file, and undo of an insertion gives the number free for the next page
//! that is inserted. [`Document::page_places`] knows of all three, and names no place for a page
//! it cannot tell is still the one that was meant.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use pdfcraft_cos::ObjRef;

use crate::Document;

/// A number no other numbering of any document has.
fn fresh() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// How a document's working graph numbers its objects, as far as its pages go.
pub(crate) struct Numbering {
    /// Tells this numbering from every other one.
    id: u64,
    /// The numbering a full save rewrote into this one, and what each of its pages is called now
    /// (the save keeps the pages and their order). `None` when this one came about otherwise:
    /// no page can then be told from the numbers before.
    from: Option<(u64, HashMap<ObjRef, ObjRef>)>,
    /// Pages that undo, redo or Revert took away, with the generation from which on they were
    /// gone: their numbers may be given to other pages since.
    gone: HashMap<ObjRef, u64>,
}

impl Default for Numbering {
    fn default() -> Self {
        Self { id: fresh(), from: None, gone: HashMap::new() }
    }
}

/// The pages of a document as they were at one moment ([`Document::page_record`]).
#[derive(Clone, Debug)]
pub struct PageRecord {
    numbering: u64,
    generation: u64,
    /// How many pages the document showed.
    count: usize,
    /// The page objects, in page order.
    pages: Arc<[ObjRef]>,
}

impl PageRecord {
    /// Whether page `i` of the record is its `i`th object. A page tree that lists a page twice,
    /// or one the graph can't be walked for, shows other pages than there are objects.
    fn lists_every_page(&self) -> bool {
        self.pages.len() == self.count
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

impl Numbering {
    /// A full save rewrote the graph `before` as `now`: the file has the same pages in the same
    /// order, by other numbers.
    pub(crate) fn rewritten(&mut self, before: &pdfcraft_cos::Document, now: &pdfcraft_cos::Document) {
        let (before, now) = (pdfcraft_forms::page_objects(before), pdfcraft_forms::page_objects(now));
        let old = std::mem::take(self);
        if now.len() == before.len() {
            // A number that was given to another page is not carried: a record may mean the
            // earlier one.
            let names = before.into_iter().zip(now).filter(|(page, _)| !old.gone.contains_key(page)).collect();
            self.from = Some((old.id, names));
        }
    }

    /// Undo, redo or Revert brought back the graph `now` in place of `before`, in `generation`.
    /// It numbers its objects anew (`renumbered`, and nothing says what its pages were called
    /// before), or the pages it does not have are gone from the next generation on.
    pub(crate) fn stepped(&mut self, before: &pdfcraft_cos::Document, now: &pdfcraft_cos::Document, renumbered: bool, generation: u64) {
        if renumbered {
            *self = Self::default();
            return;
        }
        let now: HashSet<ObjRef> = pdfcraft_forms::page_objects(now).into_iter().collect();
        for page in pdfcraft_forms::page_objects(before) {
            if !now.contains(&page) {
                self.gone.insert(page, generation.saturating_add(1));
            }
        }
    }
}

impl Document {
    /// The document's pages as they are now, to be found again later with
    /// [`Document::page_places`]. Walks the page tree.
    pub fn page_record(&self) -> PageRecord {
        PageRecord { numbering: self.numbering.id, generation: self.generation, count: self.info.pages.len(), pages: pages_of(self).into() }
    }

    /// Whether the pages can't have changed since `record` was made.
    pub fn is_recorded(&self, record: &PageRecord) -> bool {
        record.generation == self.generation && record.numbering == self.numbering.id
    }

    /// Where the pages of `before` are in `now` (a record just made of this document). A page
    /// is named a place only when it is known to be the same page.
    pub fn page_places(&self, before: &PageRecord, now: &PageRecord) -> PagePlaces {
        let renumbered = before.numbering != now.numbering;
        let carried = match &self.numbering.from {
            Some((id, names)) if renumbered && *id == before.numbering => Some(names),
            _ => None,
        };
        if renumbered && carried.is_none() {
            return PagePlaces { places: vec![None; before.count], renumbered };
        }
        // What the pages of the record are called now.
        let names: Vec<Option<ObjRef>> = before
            .pages
            .iter()
            .map(|page| match carried {
                Some(names) => names.get(page).copied(),
                None => self.numbering.gone.get(page).is_none_or(|gone| *gone <= before.generation).then_some(*page),
            })
            .collect();
        let unchanged = before.count == now.count && names.iter().copied().eq(now.pages.iter().copied().map(Some));
        let places = if unchanged {
            (0..before.count).map(Some).collect()
        } else if before.lists_every_page() && now.lists_every_page() {
            let at: HashMap<ObjRef, usize> = now.pages.iter().enumerate().map(|(i, page)| (*page, i)).collect();
            names.iter().map(|page| page.and_then(|page| at.get(&page).copied())).collect()
        } else {
            vec![None; before.count]
        };
        PagePlaces { places, renumbered }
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
    /// page's number is another page's. No page is named a place from the numbers alone.
    #[test]
    fn numbers_are_not_compared_across_a_renumbering() {
        let (mut s, id) = open();
        s.apply(id, Edit::DeletePages { pages: vec![0] }).unwrap();
        save_full(&mut s, id);
        let (record, were) = (s.get(id).unwrap().page_record(), widths(&s, id));
        s.undo(id).unwrap();
        let reused = s.get(id).unwrap().page_objects();
        assert!(record.pages.iter().any(|p| reused.contains(p)), "the two graphs use one number for two pages");
        assert_eq!(places(&s, id, &record, &were), [None, None]);
        assert!(s.get(id).unwrap().page_places(&record, &s.get(id).unwrap().page_record()).renumbered);
        // Redo is across it once more.
        let (record, were) = (s.get(id).unwrap().page_record(), widths(&s, id));
        s.redo(id).unwrap();
        assert_eq!(places(&s, id, &record, &were), [None; 3]);
        // And so are Revert (from the other side of the save) and a reload.
        s.undo(id).unwrap();
        let (record, were) = (s.get(id).unwrap().page_record(), widths(&s, id));
        s.revert(id).unwrap();
        assert_eq!(places(&s, id, &record, &were), [None; 3]);
        let (record, were) = (s.get(id).unwrap().page_record(), widths(&s, id));
        s.reload(id, three_pages().into()).unwrap();
        assert_eq!(places(&s, id, &record, &were), [None; 2]);
    }

    /// Two saves since the record: what the first one called the pages is not known any more.
    #[test]
    fn pages_are_not_followed_across_two_renumberings() {
        let (mut s, id) = open();
        let (record, were) = (s.get(id).unwrap().page_record(), widths(&s, id));
        save_full(&mut s, id);
        s.apply(id, blank(0)).unwrap();
        save_full(&mut s, id);
        assert_eq!(places(&s, id, &record, &were), [None; 3]);
    }

    /// Undo of an insertion frees the page's number, and the next page inserted takes it.
    #[test]
    fn a_number_given_to_another_page_is_not_that_page() {
        let (mut s, id) = open();
        s.apply(id, Edit::InsertBlankPage { at: 1, width: 150.0, height: 300.0 }).unwrap();
        let (record, were) = (s.get(id).unwrap().page_record(), widths(&s, id));
        s.undo(id).unwrap();
        s.apply(id, blank(0)).unwrap();
        assert!(s.get(id).unwrap().page_objects().contains(&record.pages[1]), "the new page has the number");
        assert_eq!(places(&s, id, &record, &were), [Some(1), None, Some(2), Some(3)]);
        // A record made since knows the page that has the number now, across a save too.
        let (record, were) = (s.get(id).unwrap().page_record(), widths(&s, id));
        s.apply(id, Edit::MovePages { pages: vec![0], to: 4 }).unwrap();
        assert_eq!(places(&s, id, &record, &were), [Some(3), Some(0), Some(1), Some(2)]);
    }
}
