//! Where a document's pages went when it changed.
//!
//! What a view holds unfinished (text being typed on a page, a note on a comment) names its
//! page by index. The index names another page once a page before it is deleted or inserted, or
//! the page is moved, so what is kept across such a change is followed by the page instead:
//! [`PageMoves`] says where each page the view knew is now, and a draft whose page is
//! gone, or can't be told from the others, is neither applied elsewhere nor dropped but set
//! aside as [`Stranded`], which the view shows until the person has copied or dismissed it.

/// For each page of the version a view showed, its index in the version it shows now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PageMoves {
    /// Old index → new index; `None`: the page is gone, or it isn't known which one it is.
    to: Vec<Option<usize>>,
    /// The document's objects have other numbers than in the version before.
    renumbered: bool,
}

impl From<pdfcraft_engine::PagePlaces> for PageMoves {
    fn from(places: pdfcraft_engine::PagePlaces) -> Self {
        Self { to: places.places, renumbered: places.renumbered }
    }
}

impl PageMoves {
    /// The `count` pages are where they were.
    pub(crate) fn still(count: usize) -> Self {
        Self { to: (0..count).map(Some).collect(), renumbered: false }
    }

    /// Where page `old` is now; `None` when it was deleted (or was never a page), or when it
    /// can't be told.
    pub(crate) fn of(&self, old: usize) -> Option<usize> {
        self.to.get(old).copied().flatten()
    }

    /// Whether a page is at another index, or anything else that was kept may name something
    /// else (the objects' numbers).
    pub(crate) fn moved(&self) -> bool {
        self.renumbered || self.to.iter().enumerate().any(|(i, to)| *to != Some(i))
    }

    /// Whether the objects have other numbers: those kept from before say nothing.
    pub(crate) fn renumbered(&self) -> bool {
        self.renumbered
    }
}

/// Text a person typed that could not stay where it was typed, because the page, field or
/// comment it was for was removed, or can't be told from others any more. It was not applied.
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

    /// Where the pages are is the engine's to say (`page_record`): here, what that means.
    #[test]
    fn a_page_that_is_gone_or_elsewhere_has_moved() {
        let moves = |to: &[Option<usize>], renumbered| PageMoves::from(pdfcraft_engine::PagePlaces { places: to.to_vec(), renumbered });
        assert!(!PageMoves::still(3).moved() && PageMoves::still(0) == PageMoves::default());
        assert_eq!([PageMoves::still(2).of(1), PageMoves::still(2).of(2)], [Some(1), None]);
        assert!(!moves(&[Some(0), Some(1)], false).moved());
        for to in [&[Some(1), Some(0)][..], &[None, Some(0)], &[Some(0), None]] {
            assert!(moves(to, false).moved(), "{to:?}");
        }
        assert_eq!([moves(&[None, Some(0)], false).of(0), moves(&[None, Some(0)], false).of(1)], [None, Some(0)]);
        // The pages are where they were, by other numbers.
        assert!(moves(&[Some(0)], true).moved() && moves(&[Some(0)], true).renumbered());
    }
}
