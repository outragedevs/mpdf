//! Where a document's pages went when another view of it changed it.
//!
//! What a view holds unfinished (text being typed on a page, a note on a comment) names its
//! page by index. The index names another page once a page before it is deleted or inserted, or
//! the page is moved, so a draft kept across such a change is followed by the page's object
//! instead: [`PageMoves`] says where each page the view knew is now, and a draft whose page is
//! gone is neither applied elsewhere nor dropped but set aside as [`Stranded`], which the view
//! shows until the person has copied or dismissed it.

use pdfcraft_cos::ObjRef;

/// For each page of the version a view showed, its index in the version it shows now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PageMoves {
    /// Old index → new index; `None`: the page is gone.
    to: Vec<Option<usize>>,
}

impl PageMoves {
    /// From the page objects `before` the change to those `now`. Without `before` (the first
    /// change seen for a document) the pages are taken to be where they were, as far as there
    /// still are pages.
    pub(crate) fn between(before: Option<&[ObjRef]>, now: &[ObjRef]) -> Self {
        let Some(before) = before else { return Self { to: (0..now.len()).map(Some).collect() } };
        let mut first = std::collections::HashMap::with_capacity(now.len());
        for (i, obj) in now.iter().enumerate() {
            first.entry(*obj).or_insert(i);
        }
        // A page tree can list one object twice: such a page stays at its index while the
        // object is still there, and is otherwise found at the object's first place.
        let to = before.iter().enumerate().map(|(i, obj)| if now.get(i) == Some(obj) { Some(i) } else { first.get(obj).copied() }).collect();
        Self { to }
    }

    /// Where page `old` is now; `None` when it was deleted (or was never a page).
    pub(crate) fn of(&self, old: usize) -> Option<usize> {
        self.to.get(old).copied().flatten()
    }
}

/// Text a person typed that could not stay where it was typed, because the page, field or
/// comment it was for was removed through another view of the document. It was not applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stranded {
    pub text: String,
}

/// Sets `text` aside in `out`, when there is any.
pub(crate) fn strand(out: &mut Vec<Stranded>, text: &str) {
    /// As many as are kept: further ones would not be shown before these are dismissed, and the
    /// list must not grow without end under a script that keeps deleting pages.
    const MOST: usize = 16;
    if !text.trim().is_empty() && out.len() < MOST && !out.iter().any(|s| s.text == text) {
        out.push(Stranded { text: text.to_owned() });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(n: u32) -> ObjRef {
        ObjRef { num: n, generation: 0 }
    }

    #[test]
    fn pages_are_followed_by_their_objects() {
        let before = [obj(3), obj(4), obj(5)];
        let moves = |now: &[ObjRef]| PageMoves::between(Some(&before), now);
        let places = |m: &PageMoves| [m.of(0), m.of(1), m.of(2), m.of(3)];
        assert_eq!(places(&moves(&[obj(4), obj(5)])), [None, Some(0), Some(1), None], "the first page deleted");
        assert_eq!(places(&moves(&[obj(9), obj(3), obj(4), obj(5)])), [Some(1), Some(2), Some(3), None], "a page inserted in front");
        assert_eq!(places(&moves(&[obj(5), obj(3), obj(4)])), [Some(1), Some(2), Some(0), None], "the last page moved to the front");
        // One object listed twice: the page that kept its place stays there.
        let twice = [obj(3), obj(3)];
        assert_eq!(PageMoves::between(Some(&twice), &twice).of(1), Some(1));
        // Nothing known of the version before: the indexes stand, within the pages there are.
        let unknown = PageMoves::between(None, &[obj(1), obj(2)]);
        assert_eq!([unknown.of(1), unknown.of(2)], [Some(1), None]);
    }
}
