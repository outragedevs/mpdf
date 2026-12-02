//! Page labels (ISO 32000-2 §12.4.2): "i, ii, iii, 1, 2, A-1…", execution plan M4.4.
//!
//! Labels are a number tree of ranges: from page `start` on, use a numbering `style`, a
//! `prefix` and a first number. [`number_pages`] is Acrobat's "Number pages": relabel pages
//! `from..=to`, and keep every later page showing the label it had before, with ranges that
//! merely continue the previous one merged.
//!
//! A tree the document has is written where it stands (`pdfcraft_model::number_tree`): its
//! nodes stay the objects they were, with every key they have, each holding the ranges of the
//! pages it held, and a range that is not changed keeps its value as written. Only a document
//! with no tree, or one no reader takes, gets a new one: one flat `/Nums` array.

use std::collections::{HashMap, HashSet};

use pdfcraft_cos::page_labels::{MAX_LABEL_BYTES, MAX_LABEL_TREE_DEPTH, MAX_LABEL_TREE_WORK, MAX_PREFIX_BYTES, MAX_PREFIX_TOTAL_BYTES, alpha, roman};
use pdfcraft_cos::{Dict, Document, ObjRef, Object, PdfString};
use pdfcraft_model::number_tree::{self, Bounds, Bytes, Look, NumberTreeError, TooLarge, Value, Work};

use crate::{OrganizeError, page_count, pages_root};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelStyle {
    /// 1, 2, 3
    Decimal,
    /// I, II, III
    UpperRoman,
    /// i, ii, iii
    LowerRoman,
    /// A … Z, AA … ZZ
    UpperAlpha,
    /// a … z, aa … zz
    LowerAlpha,
    /// Prefix only (no number).
    None,
}

impl LabelStyle {
    fn from_name(n: &[u8]) -> Self {
        match n {
            b"D" => Self::Decimal,
            b"R" => Self::UpperRoman,
            b"r" => Self::LowerRoman,
            b"A" => Self::UpperAlpha,
            b"a" => Self::LowerAlpha,
            _ => Self::None,
        }
    }

    fn name(self) -> Option<&'static str> {
        match self {
            Self::Decimal => Some("D"),
            Self::UpperRoman => Some("R"),
            Self::LowerRoman => Some("r"),
            Self::UpperAlpha => Some("A"),
            Self::LowerAlpha => Some("a"),
            Self::None => None,
        }
    }

    /// Format `n` (≥ 1) in this style for previews.
    /// A numeral exceeding 1024 bytes falls back to decimal; editing and document label
    /// queries use the checked formatter and return an error instead of storing a fallback.
    pub fn format(self, n: u32) -> String {
        self.format_checked(n, MAX_LABEL_BYTES).unwrap_or_else(|_| n.to_string())
    }

    fn format_checked(self, n: u32, max_bytes: usize) -> Result<String, OrganizeError> {
        let mut out = match self {
            Self::Decimal => Some(n.to_string()),
            Self::UpperRoman | Self::LowerRoman => roman(u64::from(n), max_bytes),
            Self::UpperAlpha | Self::LowerAlpha => alpha(u64::from(n), max_bytes),
            Self::None => Some(String::new()),
        }
        .ok_or_else(|| invalid_label("a label exceeds 1024 UTF-8 bytes"))?;
        if out.len() > max_bytes {
            return Err(invalid_label("a label exceeds 1024 UTF-8 bytes"));
        }
        if matches!(self, Self::UpperRoman | Self::UpperAlpha) {
            out.make_ascii_uppercase();
        }
        Ok(out)
    }
}

/// One labelling range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabelRange {
    /// First page (0-based) of the range.
    pub start: usize,
    pub style: LabelStyle,
    pub prefix: String,
    /// The number of the range's first page (`/St`, at least 1).
    pub first: u32,
}

impl LabelRange {
    fn number(&self, page: usize) -> Result<u32, OrganizeError> {
        if self.style == LabelStyle::None {
            return Ok(self.first); // /St is ignored when the range has no numbering style.
        }
        let offset = page.checked_sub(self.start).and_then(|n| u32::try_from(n).ok()).ok_or_else(|| invalid_label("a page number is too large"))?;
        self.first.checked_add(offset).ok_or_else(|| invalid_label("a page number overflows"))
    }

    fn label(&self, page: usize) -> Result<String, OrganizeError> {
        let remaining = MAX_LABEL_BYTES.checked_sub(self.prefix.len()).ok_or_else(|| invalid_label("a prefix exceeds 1024 UTF-8 bytes"))?;
        let number = self.style.format_checked(self.number(page)?, remaining)?;
        let mut label = self.prefix.clone();
        label.push_str(&number);
        Ok(label)
    }
}

/// At most this much of what a label tree holds besides its structure (the values of its
/// pairs, the nodes and arrays that are written again) is copied by one edit: 64 MiB. A tree
/// of [`MAX_LABEL_TREE_WORK`] ranges, each a dictionary of its own with a prefix, stays far
/// below it.
///
/// Guard: the count of a tree's entries does not bound what they hold. A file can give one
/// array of pairs to many nodes, or one dictionary to many ranges, and an edit that copies
/// what each of them holds would copy it as often as the file names it. Every copy is counted
/// against this before it is made, and an edit that would pass it is refused.
const MAX_LABEL_COPY_BYTES: usize = 64 << 20;

fn invalid_label(reason: &str) -> OrganizeError {
    OrganizeError::Invalid(format!("Page labels could not be processed: {reason}"))
}

fn default_range() -> LabelRange {
    LabelRange { start: 0, style: LabelStyle::Decimal, prefix: String::new(), first: 1 }
}

/// The document's label ranges, sorted by start page (empty when it has no `/PageLabels`).
/// This compatibility query returns an empty list for a tree exceeding resource limits.
/// Label display and edits use the checked reader and return an error instead.
pub fn page_label_ranges(doc: &Document) -> Vec<LabelRange> {
    checked_ranges(doc).unwrap_or_default()
}

/// `object`, or what it leads to through at most [`MAX_LABEL_TREE_DEPTH`] references, with
/// the last of those references. Borrowed or shared, never copied: a direct object is the one
/// written where it is, and what a reference leads to is the document's own.
fn label_look<'a>(doc: &Document, object: &'a Object) -> Result<(Look<'a>, Option<ObjRef>), OrganizeError> {
    let Object::Ref(r) = object else { return Ok((Look::Direct(object), None)) };
    let mut last = *r;
    let mut seen = HashSet::from([last]);
    let mut object = doc.get(last);
    while let Object::Ref(r) = object.as_ref() {
        if seen.len() >= MAX_LABEL_TREE_DEPTH || !seen.insert(*r) {
            return Err(invalid_label("a number tree reference is cyclic or too deeply nested"));
        }
        last = *r;
        object = doc.get(last);
    }
    Ok((Look::Shared(object), Some(last)))
}

// Borrow direct objects instead of cloning complete untrusted dictionaries or arrays.
fn with_label_object<T>(doc: &Document, object: &Object, f: impl FnOnce(&Object) -> Result<T, OrganizeError>) -> Result<T, OrganizeError> {
    let (object, _) = label_look(doc, object)?;
    f(&object)
}

/// A tree that costs more than a reader does ([`Work`]) is one it refuses.
fn too_many_entries(_: TooLarge) -> OrganizeError {
    invalid_label("the number tree has too many entries")
}

fn read_label_node(
    doc: &Document,
    node: &Object,
    depth: usize,
    left: &mut Work,
    seen: &mut HashSet<ObjRef>,
    entries: &mut Vec<LabelRange>,
    prefix_left: &mut usize,
) -> Result<(), OrganizeError> {
    if depth > MAX_LABEL_TREE_DEPTH {
        return Err(invalid_label("the number tree is too deep"));
    }
    // Only indirect nodes can be reached twice; key them by reference, not by the address of
    // a resolved object (a missing reference resolves to a fresh, short-lived `Null`).
    if let Object::Ref(r) = node
        && !seen.insert(*r)
    {
        return Err(invalid_label("the number tree repeats a node or contains a cycle"));
    }
    with_label_object(doc, node, |node| {
        let Some(d) = node.as_dict() else { return Ok(()) };
        left.node().map_err(too_many_entries)?;
        if let Some(nums) = d.get(b"Nums") {
            with_label_object(doc, nums, |nums| {
                let Some(nums) = nums.as_array() else { return Ok(()) };
                left.pairs(nums.len()).map_err(too_many_entries)?;
                for pair in nums.as_chunks::<2>().0 {
                    let Some(start) = pair[0].as_int().and_then(|n| usize::try_from(n).ok()) else { continue };
                    with_label_object(doc, &pair[1], |spec| {
                        let Some(spec) = spec.as_dict() else { return Ok(()) };
                        let prefix = match spec.get(b"P") {
                            Some(prefix) => with_label_object(doc, prefix, |p| match p.as_string() {
                                Some(p) if p.bytes.len() > MAX_PREFIX_BYTES => Err(invalid_label("a raw prefix exceeds 2050 bytes")),
                                Some(p) => Ok(p.to_text()),
                                None => Ok(String::new()),
                            })?,
                            None => String::new(),
                        };
                        if prefix.len() > MAX_LABEL_BYTES {
                            return Err(invalid_label("a decoded prefix exceeds 1024 UTF-8 bytes"));
                        }
                        // A prefix object shared by many ranges is copied into each: count every copy.
                        *prefix_left =
                            prefix_left.checked_sub(prefix.len()).ok_or_else(|| invalid_label("decoded prefixes exceed 4 MiB in total"))?;
                        let style = spec.name(b"S").map_or(LabelStyle::None, LabelStyle::from_name);
                        let first = spec.int(b"St").unwrap_or(1).max(1);
                        let first = if style == LabelStyle::None {
                            // /St has no effect without /S; keep the existing compatibility clamp.
                            first.min(i64::from(u32::MAX)) as u32
                        } else {
                            u32::try_from(first).map_err(|_| invalid_label("a first number exceeds the supported integer range"))?
                        };
                        entries.push(LabelRange { start, style, prefix, first });
                        Ok(())
                    })?;
                }
                Ok(())
            })?;
        }
        if let Some(kids) = d.get(b"Kids") {
            with_label_object(doc, kids, |kids| {
                let Some(kids) = kids.as_array() else { return Ok(()) };
                left.kids(kids.len()).map_err(too_many_entries)?;
                if !kids.is_empty() && depth == MAX_LABEL_TREE_DEPTH {
                    return Err(invalid_label("the number tree is too deep"));
                }
                // Recursion is bounded before descending, and arrays are borrowed throughout.
                for kid in kids {
                    read_label_node(doc, kid, depth + 1, left, seen, entries, prefix_left)?;
                }
                Ok(())
            })?;
        }
        Ok(())
    })
}

fn checked_ranges(doc: &Document) -> Result<Vec<LabelRange>, OrganizeError> {
    let Some(root) = doc.root() else { return Ok(Vec::new()) };
    let catalog = doc.get(root);
    let Some(tree) = catalog.as_dict().and_then(|c| c.get(b"PageLabels")) else { return Ok(Vec::new()) };
    let mut entries = Vec::new();
    let (mut left, mut prefix_left) = (Work::new(MAX_LABEL_TREE_WORK), MAX_PREFIX_TOTAL_BYTES);
    read_label_node(doc, tree, 0, &mut left, &mut HashSet::new(), &mut entries, &mut prefix_left)?;
    // A start page given twice keeps its later range, as readers that overwrite do (the sort is
    // stable, so the later one is last among equals).
    entries.sort_by_key(|r| r.start);
    let mut unique: Vec<LabelRange> = Vec::with_capacity(entries.len());
    for r in entries {
        match unique.last_mut() {
            Some(last) if last.start == r.start => *last = r,
            _ => unique.push(r),
        }
    }
    Ok(unique)
}

/// A view of every page's label: the sorted ranges and the page count, with no string kept per
/// page. [`PageLabels::label`] builds one label; [`PageLabels::iter`] builds them one at a time, so
/// memory follows the ranges, not the pages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageLabels {
    ranges: Vec<LabelRange>,
    pages: usize,
}

impl PageLabels {
    /// Reads the document's `/PageLabels` and page count. A tree that is cyclic, too deep or too
    /// large is an error.
    pub fn new(doc: &Document) -> Result<Self, OrganizeError> {
        Ok(Self { ranges: checked_ranges(doc)?, pages: page_count(doc)? })
    }

    /// The number of pages the labels cover.
    pub fn pages(&self) -> usize {
        self.pages
    }

    /// The label of page `page` (0-based), as a viewer shows it: a page with no range, or with an
    /// empty range label, shows its physical number. Errors when the range's label cannot be
    /// formatted (over 1,024 UTF-8 bytes, or a number past 32 bits).
    pub fn label(&self, page: usize) -> Result<String, OrganizeError> {
        if page >= self.pages {
            return Err(OrganizeError::NoSuchPage(page));
        }
        let covering = self.ranges.partition_point(|r| r.start <= page);
        let label = match covering.checked_sub(1).and_then(|i| self.ranges.get(i)) {
            Some(range) => range.label(page)?,
            None => String::new(),
        };
        Ok(if label.is_empty() { (page + 1).to_string() } else { label })
    }

    /// Every page's label, in page order, one at a time. Reading is lenient: a label that cannot
    /// be formatted shows its physical page number, and the other ranges keep their labels.
    pub fn iter(&self) -> impl Iterator<Item = String> + '_ {
        (0..self.pages).map(|page| self.label(page).unwrap_or_else(|_| (page + 1).to_string()))
    }
}

/// Every page's label, as a viewer shows it. This builds one string per page; for large
/// documents, read single labels or stream them through [`PageLabels`].
pub fn page_labels(doc: &Document) -> Result<Vec<String>, OrganizeError> {
    Ok(PageLabels::new(doc)?.iter().collect())
}

/// Strict check for an edit: every label that the sorted, unique `ranges` produce over `pages`
/// pages must fit. A range is checked from its largest number, so the work follows the ranges
/// (and at most a thousand numbers at each end of a Roman range), not the pages.
fn check_spans(ranges: &[LabelRange], pages: usize) -> Result<(), OrganizeError> {
    let Some(last_page) = pages.checked_sub(1) else { return Ok(()) };
    for (i, r) in ranges.iter().enumerate() {
        // Prefix-only labels have no number to check; a range past the last page is never shown.
        if r.start > last_page || r.style == LabelStyle::None {
            continue;
        }
        let end = ranges.get(i + 1).map_or(last_page, |next| next.start.saturating_sub(1).min(last_page));
        let lo = u64::from(r.first);
        let hi = lo.saturating_add(u64::try_from(end.saturating_sub(r.start)).unwrap_or(u64::MAX));
        let prefix = u64::try_from(r.prefix.len()).unwrap_or(u64::MAX);
        let remaining = (MAX_LABEL_BYTES as u64).checked_sub(prefix).ok_or_else(|| invalid_label("a prefix exceeds 1024 UTF-8 bytes"))?;
        // Numbers past u32::MAX are never formatted, so a label that is too long comes first.
        if longest_numeral(r.style, lo, hi.min(u64::from(u32::MAX))) > remaining {
            return Err(invalid_label("a label exceeds 1024 UTF-8 bytes"));
        }
        if hi > u64::from(u32::MAX) {
            return Err(invalid_label("a page number overflows"));
        }
    }
    Ok(())
}

/// The longest numeral `style` writes for the numbers `lo..=hi` (`1 <= lo <= hi`), in bytes.
fn longest_numeral(style: LabelStyle, lo: u64, hi: u64) -> u64 {
    match style {
        // Decimal and alphabetic numerals only grow with the number, so the last one is longest.
        LabelStyle::Decimal => u64::from(hi.checked_ilog10().unwrap_or(0)) + 1,
        LabelStyle::UpperAlpha | LabelStyle::LowerAlpha => hi.saturating_sub(1) / 26 + 1,
        LabelStyle::UpperRoman | LabelStyle::LowerRoman => longest_roman(lo, hi),
        LabelStyle::None => 0,
    }
}

/// The byte length of [`roman`]'s numeral for `n`: `n / 1000` copies of `m`, then the hundreds,
/// tens and units, each a table lookup.
fn roman_len(n: u64) -> u64 {
    // Lengths of i, ii, iii, iv, v, vi, vii, viii, ix (and the same pattern for tens and hundreds).
    const UNITS: [u64; 10] = [0, 1, 2, 3, 2, 1, 2, 3, 4, 2];
    let digit = |place: u64| UNITS.get(usize::try_from(place % 10).unwrap_or_default()).copied().unwrap_or_default();
    n / 1000 + digit(n / 100) + digit(n / 10) + digit(n)
}

/// The longest Roman numeral among `lo..=hi`, in bytes. Within one thousand the longest numeral is
/// the one ending in 888, and every whole thousand between the ends contains it, so only the
/// partial thousands at either end are read.
fn longest_roman(lo: u64, hi: u64) -> u64 {
    let (first, last) = (lo / 1000, hi / 1000);
    if first == last {
        return (lo..=hi).map(roman_len).max().unwrap_or_default();
    }
    let head = (lo..=first.saturating_mul(1000).saturating_add(999)).map(roman_len).max().unwrap_or_default();
    let tail = (last.saturating_mul(1000)..=hi).map(roman_len).max().unwrap_or_default();
    // Each whole thousand between the ends peaks at its thousand plus 12 (for 888); the last is largest.
    let middle = if last.saturating_sub(first) >= 2 { last.saturating_sub(1).saturating_add(12) } else { 0 };
    head.max(tail).max(middle)
}

/// Replace all label ranges. An empty list removes `/PageLabels`, unless its tree holds pairs
/// that label nothing: those stay in it.
pub fn set_page_label_ranges(doc: &mut Document, ranges: &[LabelRange]) -> Result<(), OrganizeError> {
    pages_root(doc)?;
    let root = doc.root().ok_or(OrganizeError::NoPageTree)?;
    if ranges.is_empty() {
        // What the tree holds besides its ranges is not a label to remove: it stays, in a tree
        // that then labels nothing.
        if let Some(LabelTree { tree, pairs, other, .. }) = label_tree(doc)? {
            let kept: Vec<(i64, Value)> =
                pairs.into_iter().filter(|(key, value)| !is_range(doc, *key, value)).map(|(key, value)| (key, Value::Written(value))).collect();
            if (other || !kept.is_empty()) && write_label_tree(doc, root, &tree, kept, &|key| key, &too_much_to_edit)? {
                return Ok(());
            }
        }
        doc.update_dict(root, |c| {
            c.remove(b"PageLabels");
        })?;
        return Ok(());
    }
    if ranges.len() >= MAX_LABEL_TREE_WORK {
        return Err(invalid_label("the number tree has too many entries"));
    }
    // Validate every range and all effective labels before changing any document object.
    let mut prefix_left = MAX_PREFIX_TOTAL_BYTES;
    for r in ranges {
        if r.first == 0 || i64::try_from(r.start).is_err() {
            return Err(invalid_label("range starts and first numbers must be valid positive PDF integers"));
        }
        r.label(r.start)?;
        prefix_left = prefix_left.checked_sub(r.prefix.len()).ok_or_else(|| invalid_label("decoded prefixes exceed 4 MiB in total"))?;
    }
    let mut sorted = ranges.to_vec();
    sorted.sort_by_key(|r| r.start);
    if sorted.windows(2).any(|pair| pair.first().zip(pair.get(1)).is_some_and(|(a, b)| a.start == b.start)) {
        return Err(invalid_label("range start pages must be unique"));
    }
    check_spans(&sorted, page_count(doc)?)?;
    // The tree the document has, and what its ranges say now: a range that is asked for as it
    // is keeps its value as written, with every key that has.
    let had = label_tree(doc)?;
    let said = if had.is_some() { checked_ranges(doc).unwrap_or_default() } else { Vec::new() };
    let spec = |r: &LabelRange| {
        let mut spec = Dict::new();
        if let Some(s) = r.style.name() {
            spec.set(b"S".to_vec(), Object::name(s));
        }
        if !r.prefix.is_empty() {
            spec.set(b"P".to_vec(), Object::String(PdfString::text(&r.prefix)));
        }
        if r.first != 1 {
            spec.set(b"St".to_vec(), Object::Int(i64::from(r.first)));
        }
        spec
    };
    let key =
        |r: &LabelRange| i64::try_from(r.start).map_err(|_| invalid_label("range starts and first numbers must be valid positive PDF integers"));
    if let Some(LabelTree { tree, pairs: had, .. }) = had {
        // The pairs that label nothing stay; every range the tree had gives way to the new.
        // Of two ranges on one page the later one stands, as for readers.
        let mut written: HashMap<i64, Object> = HashMap::new();
        let mut pairs: Vec<(i64, Value)> = Vec::new();
        for (key, value) in had {
            if is_range(doc, key, &value) {
                written.insert(key, value);
            } else {
                pairs.push((key, Value::Written(value)));
            }
        }
        for r in &sorted {
            let start = key(r)?;
            let as_written = said.binary_search_by_key(&r.start, |range| range.start).ok().and_then(|at| said.get(at)).filter(|range| *range == r);
            // A new range is a dictionary of its own: indirect, as Acrobat writes them. A
            // direct one is valid too, but some readers (pdfannots2json, through unipdf) skip
            // it and show physical page numbers (#1763).
            let value = as_written.and_then(|_| written.remove(&start)).map_or_else(|| Value::New(spec(r)), Value::Written);
            pairs.push((start, value));
        }
        let settled = settle(doc, pairs, usize::MAX).into_iter().map(|(key, value, _)| (key, value)).collect();
        if write_label_tree(doc, root, &tree, settled, &|key| key, &too_much_to_edit)? {
            return Ok(());
        }
    }
    // One flat list of the ranges, each a dictionary of its own: a root and a pair for each,
    // which is within what a reader takes (the count of the ranges was checked above).
    let mut nums: Vec<Object> = Vec::with_capacity(sorted.len().saturating_mul(2));
    for r in &sorted {
        nums.push(Object::Int(key(r)?));
        nums.push(Object::Ref(doc.add(Object::Dict(spec(r)))));
    }
    let mut tree = Dict::new();
    tree.set(b"Nums".to_vec(), Object::Array(nums));
    let tree = doc.add(Object::Dict(tree));
    doc.update_dict(root, |c| c.set(b"PageLabels".to_vec(), Object::Ref(tree)))?;
    Ok(())
}

/// What an edit of the label tree would pass ([`write_label_tree`]), for an edit that is not
/// a reorder: said so that the user knows what is too much.
fn too_much_to_edit(over: TooLarge) -> OrganizeError {
    match over {
        TooLarge::Work => invalid_label("the number tree has too many entries"),
        TooLarge::Bytes => too_much_to_copy(),
    }
}

fn too_much_to_copy() -> OrganizeError {
    invalid_label(
        "the page label list holds more than 64 MiB of data besides its labels, which is more than an edit carries over; remove the page labels (or the entries other software added to them) and repeat this",
    )
}

/// How an edit changed how many pages there are, for [`follow_pages`]. Pages that only trade
/// places (a move, a reversal) go through [`keep_labels`].
#[derive(Clone, Copy, Debug)]
pub(crate) enum PageChange<'a> {
    /// `count` pages went in, the first of them as page `at` (0-based).
    Inserted { at: usize, count: usize },
    /// The pages at these places (0-based, as numbered before) left.
    Removed(&'a [usize]),
}

/// [`PageChange`] as what it does to a range's first page.
struct Shift {
    /// The places that left, sorted, each once.
    removed: Vec<usize>,
    /// Where pages went in, and how many.
    inserted: Option<(usize, usize)>,
}

impl Shift {
    fn new(change: PageChange) -> Self {
        match change {
            PageChange::Inserted { at, count } => Self { removed: Vec::new(), inserted: Some((at, count)) },
            PageChange::Removed(pages) => {
                let mut removed = pages.to_vec();
                removed.sort_unstable();
                removed.dedup();
                Self { removed, inserted: None }
            }
        }
    }

    /// How many pages there were before the change, for a document of `now` pages.
    fn pages_before(&self, now: usize) -> usize {
        now.saturating_add(self.removed.len()).saturating_sub(self.inserted.map_or(0, |(_, count)| count))
    }

    /// Where a range that started at page `start` starts now. Never decreasing in `start`, so
    /// ranges keep their order.
    fn start(&self, start: usize) -> usize {
        let start = start.saturating_sub(self.removed.partition_point(|gone| *gone < start));
        match self.inserted {
            // The range at page 0 stays there: pages put before the first page join it (the
            // tree shall have a range for page 0, ISO 32000-2 §12.4.2).
            Some((at, count)) if start >= at && start > 0 => start.saturating_add(count),
            _ => start,
        }
    }
}

/// The pairs of a `/PageLabels` number tree as they are written, in the tree's order: each
/// integer key and its value untouched (a reference stays one, a dictionary keeps every key it
/// has). As the label reader reads the tree: a node that is no dictionary, or a `/Nums` or
/// `/Kids` that is no array, holds nothing, and a pair whose key is no integer labels nothing.
/// A tree that is cyclic, too deep or too large is [`NoPairs::Unread`], as it is an error for
/// the reader. Each value is counted against `bytes` before it is copied out of the tree:
/// more than that is [`NoPairs::TooMuch`].
fn raw_label_pairs(
    doc: &Document,
    node: &Object,
    depth: usize,
    left: &mut Work,
    bytes: &mut Bytes,
    seen: &mut HashSet<ObjRef>,
    out: &mut RawPairs,
) -> Result<(), NoPairs> {
    if depth > MAX_LABEL_TREE_DEPTH {
        return Err(NoPairs::Unread);
    }
    if let Object::Ref(r) = node
        && !seen.insert(*r)
    {
        return Err(NoPairs::Unread);
    }
    let (node, _) = label_look(doc, node).map_err(|_| NoPairs::Unread)?;
    let unread = |_: TooLarge| NoPairs::Unread;
    let Some(d) = node.as_dict() else { return Ok(()) };
    left.node().map_err(unread)?;
    if let Some(nums) = d.get(b"Nums") {
        let (nums, _) = label_look(doc, nums).map_err(|_| NoPairs::Unread)?;
        if let Some(nums) = nums.as_array() {
            left.pairs(nums.len()).map_err(unread)?;
            let (written, left_over) = nums.as_chunks::<2>();
            out.other |= !left_over.is_empty();
            for [key, value] in written {
                let Some(key) = key.as_int() else {
                    out.other = true;
                    continue;
                };
                bytes.object(value).map_err(|_| NoPairs::TooMuch)?;
                out.pairs.push((key, value.clone()));
            }
        }
    }
    if let Some(kids) = d.get(b"Kids") {
        let (kids, _) = label_look(doc, kids).map_err(|_| NoPairs::Unread)?;
        if let Some(kids) = kids.as_array() {
            left.kids(kids.len()).map_err(unread)?;
            if !kids.is_empty() && depth == MAX_LABEL_TREE_DEPTH {
                return Err(NoPairs::Unread);
            }
            for kid in kids {
                raw_label_pairs(doc, kid, depth + 1, left, bytes, seen, out)?;
            }
        }
    }
    Ok(())
}

/// Why [`raw_label_pairs`] has no pairs to give.
enum NoPairs {
    /// The tree is one the label reader refuses: it labels no page.
    Unread,
    /// The values of its pairs are more than an edit may copy ([`MAX_LABEL_COPY_BYTES`]).
    TooMuch,
}

/// What [`raw_label_pairs`] found.
#[derive(Default)]
struct RawPairs {
    pairs: Pairs,
    /// Whether a `/Nums` holds anything else: a pair whose key is no integer, or an entry left
    /// over at its end.
    other: bool,
}

/// The pairs of a label tree: each integer key with its value as written.
type Pairs = Vec<(i64, Object)>;

/// The catalog's `/PageLabels` as an edit takes it.
struct LabelTree {
    /// What the catalog has for it: a reference, or the root node itself.
    tree: Object,
    /// The pairs it holds, in the tree's order with equal keys as the tree has them.
    pairs: Pairs,
    /// Whether it holds entries that are no such pairs ([`RawPairs::other`]).
    other: bool,
    /// What a reader that reads up to [`MAX_LABEL_TREE_WORK`] has left after reading it.
    left: usize,
}

/// The document's catalog and its label tree. No tree when the document has none, or one that
/// can't be read (cyclic, too deep, too large): such a tree labels no page for any reader,
/// and is left as it is. A tree that readers take and that holds more than an edit may copy
/// ([`MAX_LABEL_COPY_BYTES`]) is an error: the viewer shows its labels, so an edit that left
/// it behind would hand pages the labels of others.
fn label_tree(doc: &Document) -> Result<Option<LabelTree>, OrganizeError> {
    let Some(root) = doc.root() else { return Ok(None) };
    let catalog = doc.get(root);
    let Some(tree) = catalog.as_dict().and_then(|c| c.get(b"PageLabels")) else { return Ok(None) };
    let mut found = RawPairs::default();
    let mut left = Work::new(MAX_LABEL_TREE_WORK);
    let mut bytes = Bytes::new(MAX_LABEL_COPY_BYTES);
    match raw_label_pairs(doc, tree, 0, &mut left, &mut bytes, &mut HashSet::new(), &mut found) {
        Ok(()) => {}
        Err(NoPairs::Unread) => return Ok(None),
        Err(NoPairs::TooMuch) => return Err(too_much_to_copy()),
    }
    // A root written in the catalog is copied once, to stand for the tree while the catalog
    // changes: it was counted with the values it holds, and is counted here for the rest.
    bytes.object(tree).map_err(|_| too_much_to_copy())?;
    Ok(Some(LabelTree { tree: tree.clone(), pairs: found.pairs, other: found.other, left: left.left() }))
}

/// Whether a pair of the tree is a label range, as the label reader takes it: its key is a
/// page index and its value a dictionary. Any other pair labels nothing.
fn is_range(doc: &Document, key: i64, value: &Object) -> bool {
    key >= 0 && with_label_object(doc, value, |value| Ok(value.as_dict().is_some())).unwrap_or(false)
}

/// Whether `key` is a page index with no page: at or past the page count.
fn past_the_pages(key: i64, pages: usize) -> bool {
    key >= 0 && usize::try_from(key).is_ok_and(|key| key >= pages)
}

/// The pairs a tree holds once its keys are final, for a document of `pages` pages: in key
/// order (among equal keys in the order given), one pair to a page index, and no label range
/// for a page that isn't there. Of two ranges on one page the later one stands, as for
/// readers, and the other has no page left. Each pair comes with whether it is a range.
///
/// A pair that labels nothing (its value is no label dictionary, or its key is negative) is
/// other software's, or malformed: all of them stay, whatever their key ([`place`]).
fn settle(doc: &Document, pairs: Vec<(i64, Value)>, pages: usize) -> Vec<(i64, Value, bool)> {
    let told = pairs.into_iter().map(|(key, value)| {
        let range = match &value {
            Value::Written(value) => is_range(doc, key, value),
            // A dictionary to be added: a range wherever it has a page.
            Value::New(_) => key >= 0,
        };
        (key, value, range)
    });
    place(told.filter(|(key, _, range)| !(*range && past_the_pages(*key, pages))).collect())
}

/// `pairs`, each with whether it is a label range, in key order and one to a page index. Where
/// a label range and a pair that labels nothing are on one key, the range has it: it says what
/// the page shows, and a reader that came upon the other one there would show no label. The
/// other pair, and the later of two that label nothing, goes to the next key nothing has, so
/// that none is dropped, they stay in the order they had, and none stands where a label does.
/// Pairs with a negative key stay where they are, equal keys too.
fn place(mut pairs: Vec<(i64, Value, bool)>) -> Vec<(i64, Value, bool)> {
    pairs.sort_by_key(|(key, _, _)| *key);
    let (ranges, others): (Vec<_>, Vec<_>) = pairs.into_iter().partition(|(_, _, range)| *range);
    let mut placed: Vec<(i64, Value, bool)> = Vec::with_capacity(ranges.len().saturating_add(others.len()));
    for pair in ranges {
        match placed.last_mut() {
            Some(last) if last.0 == pair.0 => *last = pair,
            _ => placed.push(pair),
        }
    }
    let count = placed.len();
    // Both lists ascend, so neither the next free key nor the range looked at ever goes back.
    let (mut free, mut at) = (0_i64, 0_usize);
    for (key, value, range) in others {
        if key < 0 {
            placed.push((key, value, range));
            continue;
        }
        let mut key = key.max(free);
        while let Some((taken, _, _)) = placed.get(at).filter(|_| at < count) {
            if *taken > key {
                break;
            }
            if *taken == key {
                key = key.saturating_add(1);
            }
            at = at.saturating_add(1);
        }
        free = key.saturating_add(1);
        placed.push((key, value, range));
    }
    placed.sort_by_key(|(key, _, _)| *key);
    placed
}

/// `pairs` (from [`settle`]) with a range for page 0 when they have ranges and none for it
/// (ISO 32000-2 §12.4.2 asks for one): plain decimal numbers, which is what pages before the
/// first range show anyway. Only where there is `room` for one more pair in what a reader
/// accepts. A pair at page 0 that labels nothing makes way ([`place`]).
fn with_page_zero(mut pairs: Vec<(i64, Value, bool)>, room: bool) -> Vec<(i64, Value)> {
    if room && pairs.iter().any(|(_, _, range)| *range) && !pairs.iter().any(|(key, _, range)| *key == 0 && *range) {
        let mut plain = Dict::new();
        plain.set(b"S".to_vec(), Object::name("D"));
        pairs.push((0, Value::New(plain), true));
        pairs = place(pairs);
    }
    pairs.into_iter().map(|(key, value, _)| (key, value)).collect()
}

/// Make the tree the catalog `root` has as `tree` hold `pairs`, where it stands
/// ([`number_tree::rewrite`]): every node stays the object it was and keeps the keys it has,
/// each holding the pairs of the pages it held (`now`: where a key of the tree is among the
/// new ones), with its `/Limits` corrected. A tree that is one flat `/Nums` array stays one.
///
/// A node left without a pair leaves the tree: a node states the `/Limits` of what it holds
/// (§7.9.7), and one that holds nothing has none to state. When it had keys of its own, they
/// go with it and the loss is noted in the document's repair log.
///
/// False, with nothing changed, when the tree is not one that can be written node by node;
/// the label reader refuses such a tree as well, so callers that read it first do not see this.
///
/// The whole tree as it would stand is counted before anything is written, as the label
/// reader and the viewer count it ([`Work`]), and so is what writing it copies
/// ([`MAX_LABEL_COPY_BYTES`]). A tree that would be more than either is refused with what
/// `over` says of it, and nothing is changed: not a node, and no dictionary is added.
///
/// Guard: the count is of the tree with the nodes it keeps, not of the pairs alone. An edit
/// may make many ranges of a few (a reversal does), and a tree of many nodes that was just
/// within what a reader takes would then be written past it: the edit would succeed and the
/// viewer would show no label at all.
fn write_label_tree(
    doc: &mut Document,
    root: ObjRef,
    tree: &Object,
    pairs: Vec<(i64, Value)>,
    now: &dyn Fn(i64) -> i64,
    over: &dyn Fn(TooLarge) -> OrganizeError,
) -> Result<bool, OrganizeError> {
    let bounds = Bounds { depth: MAX_LABEL_TREE_DEPTH, work: MAX_LABEL_TREE_WORK, bytes: MAX_LABEL_COPY_BYTES };
    let written = match number_tree::rewrite(doc, tree, pairs, now, bounds) {
        Ok(written) => written,
        Err(NumberTreeError::Shape(_)) => return Ok(false),
        Err(NumberTreeError::TooLarge(too_large)) => return Err(over(too_large)),
        Err(NumberTreeError::Cos(e)) => return Err(e.into()),
    };
    if let Some(node) = written.root {
        doc.update_dict(root, |c| c.set(b"PageLabels".to_vec(), node))?;
    }
    for keys in written.dropped.iter().filter(|keys| !keys.is_empty()) {
        let keys: Vec<String> = keys.iter().map(|key| format!("/{}", String::from_utf8_lossy(key))).collect();
        doc.note_repair(format!(
            "a part of the page label list was left without pages and removed, with the entries it had besides its labels ({})",
            keys.join(", ")
        ));
    }
    Ok(true)
}

/// Bring `/PageLabels` up to date after pages went in or left (`change`), called once the page
/// tree has changed. The ranges are keyed by the index of their first page, so a page added or
/// taken out before a range would otherwise hand every later page the label of its neighbour.
///
/// How the labels follow an edit of the page tree, here and in [`keep_labels`]:
/// - **Moved and reversed** pages keep the labels they show, each of them, and so does every
///   other page ([`keep_labels`]).
/// - **Removed** pages (deleted, or a template hidden): a range starts as many pages earlier as
///   left before it and keeps its first number, so numbering continues over the gap, as in
///   Acrobat. A range whose first page went starts on the next page left.
/// - **Inserted** pages (blank, duplicated, imported, spawned, a template shown) join the range
///   they land in: they continue its numbering, and the pages after them in that range count on
///   from there. Pages put where a range starts go at the end of the range before it, so that
///   range's pages keep their labels; before page 0 they join the first range, which stays at
///   page 0.
/// - After any of these **no range is left without pages**: one whose pages all went, or whose
///   start is at or past the page count, is dropped, and of two ranges on one page the later
///   stands.
/// - **Nothing else changes**: a range keeps its value as written (the same indirect object, or
///   the same dictionary with every key it has), and pairs that label nothing stay: one at a
///   page's key goes with that page, one past the pages keeps its key unless pages come to it,
///   and one whose key a label takes goes to the next free one ([`place`]). A tree that
///   changes is written where it stands ([`write_label_tree`]), with a range for page 0: every
///   node keeps the keys it has and the ranges of its pages, and only one left without a range
///   goes. One that needs no change is not touched.
///
/// A tree that can't be read (cyclic, too deep, too large) is left as it is: the edit still
/// goes ahead. One that readers take and that holds more than an edit copies
/// ([`MAX_LABEL_COPY_BYTES`]) is an error.
pub(crate) fn follow_pages(doc: &mut Document, change: PageChange) -> Result<(), OrganizeError> {
    let Some(root) = doc.root() else { return Ok(()) };
    let Some(LabelTree { tree, mut pairs, left, .. }) = label_tree(doc)? else { return Ok(()) };
    let pages = page_count(doc)?;
    let shift = Shift::new(change);
    let before = shift.pages_before(pages);
    let moved = |key: i64| match usize::try_from(key) {
        Ok(start) if start < before => i64::try_from(shift.start(start)).unwrap_or(i64::MAX),
        // It named no page, and names none now. Never decreasing: the pages' keys are below.
        Ok(start) => i64::try_from(start.max(pages)).unwrap_or(i64::MAX),
        // A negative key labels no page: it stays as it is.
        Err(_) => key,
    };
    if pairs.iter().all(|(key, value)| moved(*key) == *key && !(past_the_pages(*key, pages) && is_range(doc, *key, value))) {
        return Ok(());
    }
    // By the keys they had, so that of two ranges now on one page the one that started later,
    // which still has pages, comes last and stands (both sorts are stable).
    pairs.sort_by_key(|(key, _)| *key);
    let pairs: Vec<(i64, Value)> = pairs.into_iter().map(|(key, value)| (moved(key), Value::Written(value))).collect();
    let settled = settle(doc, pairs, pages);
    // No pair is added here but the one for page 0, and none is copied: the tree costs a
    // reader no more than it did, and that one pair goes in only where the reader had one left.
    let settled = with_page_zero(settled, left >= 1);
    write_label_tree(doc, root, &tree, settled, &moved, &too_much_to_edit)?;
    Ok(())
}

/// A label range as the tree has it, read for [`keep_labels`]. It holds no copy of what the
/// tree has: many ranges may name one dictionary, and each looks at that one.
struct Source<'a> {
    /// Its first page (0-based).
    start: usize,
    /// Its value as written: a reference, or the dictionary itself.
    value: &'a Object,
    /// What that value leads to: a dictionary.
    spec: Look<'a>,
    /// Ranges of one class label alike: a page of one may count on in a range of the other.
    class: u32,
    style: LabelStyle,
    /// The number of its first page (`/St`, at least 1).
    first: u64,
    /// The decoded prefix, in UTF-8 bytes.
    prefix: usize,
}

/// What a page shows, as much of it as is needed to make it show the same anywhere.
#[derive(Clone, Copy)]
struct Shown {
    class: u32,
    /// The range it is labelled by; `None` for a page that shows its physical number.
    source: Option<usize>,
    /// Its number; `None` for a label that is only a prefix.
    number: Option<u64>,
}

/// The class of plain decimal numbers without a prefix: what a page with no range shows.
const PLAIN_DECIMAL: u32 = 0;

fn cannot_keep(reason: &str) -> OrganizeError {
    OrganizeError::Invalid(format!(
        "The pages can't keep their page labels in the new order: {reason}. Number the pages again first (Number Pages), then repeat this"
    ))
}

/// A label dictionary that says nothing but a style, a prefix written as a string and `/Type`
/// (and `/St`): those three, the prefix `None` when empty.
type Plain = (Option<Vec<u8>>, Option<&'static str>, Option<Vec<u8>>);

/// The shape of a label dictionary: its style, and how many keys it has besides `/St`.
type Shape = (Option<&'static str>, usize);

/// At most this many dictionaries of one shape are compared with a new one of that shape.
const MAX_ALIKE: usize = 16;

/// Gives each label dictionary its class: dictionaries that say the same but for `/St` share
/// one, so a page of one range may count on in a range of the other and nothing either holds
/// is lost. A [`Plain`] one is looked up; any other is the class of the object it is, or of one
/// of the first [`MAX_ALIKE`] dictionaries of its shape that it equals key for key, and else a
/// class of its own. The work so follows the size of the dictionaries, not their number squared.
struct Classes<'a> {
    next: u32,
    plain: HashMap<Plain, u32>,
    /// By the object a range's value leads to, however many references lie between: ranges
    /// that come to one dictionary by ways of their own are compared with nothing.
    objects: HashMap<ObjRef, u32>,
    /// The dictionaries themselves, looked at where they are (none is copied).
    alike: HashMap<Shape, Vec<(Look<'a>, u32)>>,
}

impl<'a> Classes<'a> {
    fn new() -> Self {
        Self {
            next: PLAIN_DECIMAL,
            plain: HashMap::from([((None, LabelStyle::Decimal.name(), None), PLAIN_DECIMAL)]),
            objects: HashMap::new(),
            alike: HashMap::new(),
        }
    }

    /// The class of the label dictionary `look` (which is `spec`), the object `object` when
    /// it is one of its own.
    fn of(&mut self, object: Option<ObjRef>, look: &Look<'a>, spec: &Dict, style: LabelStyle) -> u32 {
        self.next = self.next.saturating_add(1);
        let next = self.next;
        if let Some(plain) = plain_label(spec) {
            return *self.plain.entry(plain).or_insert(next);
        }
        if let Some(class) = object.and_then(|object| self.objects.get(&object)) {
            return *class;
        }
        let without_start = |spec: &Dict| spec.len().saturating_sub(usize::from(spec.contains(b"St")));
        let alike = self.alike.entry((style.name(), without_start(spec))).or_default();
        let equal = |other: &Dict| spec.iter().all(|(key, value)| key.as_slice() == b"St" || other.get(key) == Some(value));
        let class = match alike.iter().find(|(other, _)| other.as_dict().is_some_and(equal)) {
            Some((_, class)) => *class,
            None => {
                if alike.len() < MAX_ALIKE {
                    alike.push((look.clone(), next));
                }
                next
            }
        };
        if let Some(object) = object {
            self.objects.insert(object, class);
        }
        class
    }
}

/// `spec` as a [`Plain`] label dictionary, when it is one.
fn plain_label(spec: &Dict) -> Option<Plain> {
    let mut plain: Plain = (None, None, None);
    for (key, value) in spec.iter() {
        match (key.as_slice(), value) {
            (b"Type", Object::Name(kind)) => plain.0 = Some(kind.clone()),
            (b"S", Object::Name(name)) if LabelStyle::from_name(name) != LabelStyle::None => plain.1 = LabelStyle::from_name(name).name(),
            (b"P", Object::String(p)) => plain.2 = Some(p.bytes.clone()).filter(|bytes| !bytes.is_empty()),
            (b"St", Object::Int(_)) => {}
            _ => return None,
        }
    }
    Some(plain)
}

/// The ranges of `pairs` that label pages of a document of `pages` pages, by first page, each
/// with its class ([`Classes`]). Nothing the tree holds is copied: each range looks at its
/// dictionary where it is.
fn label_sources<'a>(doc: &Document, pairs: &'a [(i64, Object)], pages: usize) -> Vec<Source<'a>> {
    let mut ranges: Vec<(usize, &Object)> = pairs
        .iter()
        .filter(|(key, value)| is_range(doc, *key, value))
        .filter_map(|(key, value)| Some((usize::try_from(*key).ok().filter(|start| *start < pages)?, value)))
        .collect();
    ranges.sort_by_key(|(start, _)| *start);
    let mut classes = Classes::new();
    let mut sources: Vec<Source> = Vec::with_capacity(ranges.len());
    for (start, value) in ranges {
        let Ok((look, object)) = label_look(doc, value) else { continue };
        let Some(spec) = look.as_dict() else { continue };
        let entry = |key: &[u8]| spec.get(key).map(|entry| number_tree::look(doc, entry));
        let style = entry(b"S").and_then(|s| s.as_name().map(LabelStyle::from_name)).unwrap_or(LabelStyle::None);
        let first = entry(b"St").and_then(|n| n.as_int()).unwrap_or(1).max(1).unsigned_abs();
        // As the viewer decodes it: text, or a name, without NULs at either end.
        let prefix = match entry(b"P").as_deref() {
            Some(Object::String(p)) => p.to_text().trim_matches('\0').len(),
            Some(Object::Name(p)) => String::from_utf8_lossy(p).trim_matches('\0').len(),
            _ => 0,
        };
        let class = classes.of(object, &look, spec, style);
        let source = Source { start, value, spec: look, class, style, first, prefix };
        match sources.last_mut() {
            // Of two ranges on one page the later one stands, as for readers.
            Some(last) if last.start == start => *last = source,
            _ => sources.push(source),
        }
    }
    sources
}

/// What page `page` (0-based) shows under `sources`, as the viewer and [`PageLabels`] give it:
/// its range's prefix and number, or its physical number when it has no range, when its label
/// would be empty, or when that label is too long to show.
fn shown(sources: &[Source], page: usize) -> Result<Shown, OrganizeError> {
    let physical = Shown { class: PLAIN_DECIMAL, source: None, number: Some(u64::try_from(page).unwrap_or(u64::MAX).saturating_add(1)) };
    let index = sources.partition_point(|source| source.start <= page).checked_sub(1);
    let Some((index, source)) = index.and_then(|index| Some((index, sources.get(index)?))) else { return Ok(physical) };
    if source.style == LabelStyle::None {
        return Ok(if source.prefix == 0 { physical } else { Shown { class: source.class, source: Some(index), number: None } });
    }
    let offset = u64::try_from(page.saturating_sub(source.start)).unwrap_or(u64::MAX);
    let number = source.first.saturating_add(offset);
    // A number past 32 bits is one the label reader and the viewer do not agree on.
    if number > u64::from(u32::MAX) {
        return Err(cannot_keep("a page number is larger than a label can hold"));
    }
    let length = longest_numeral(source.style, number, number).saturating_add(u64::try_from(source.prefix).unwrap_or(u64::MAX));
    Ok(if length > MAX_LABEL_BYTES as u64 { physical } else { Shown { class: source.class, source: Some(index), number: Some(number) } })
}

/// Make every page show the label it shows now once the pages stand in `order`: `order[i]` is
/// the place (0-based) that the page to be page `i` holds now, each place once. Called before
/// the page tree changes, by a move and by a reversal, which only reorder the pages.
///
/// Each page's label is read as the tree gives it (the range it is in and its number there, or
/// its physical number where it shows that), the pages are put in their new order, and the
/// fewest ranges that give those labels are written: pages that follow one another count on in
/// one range when they are labelled by one dictionary, or by dictionaries that say the same,
/// and their numbers follow. A range whose pages stay together keeps its value as written, and
/// one that is split is copied, every key it has, with the `/St` its part starts at.
///
/// An order that changes nothing, and one after which the tree would be the same, leave the
/// tree untouched. A tree that can't be read is left as it is, as in [`follow_pages`]. The
/// work follows the pages and the ranges (each page once, a binary search among the ranges),
/// and the tree written holds no more than a reader accepts: when the new order needs more
/// ranges than that (counted with the nodes the tree keeps, [`write_label_tree`]), more prefix
/// text than that, or a number past 32 bits, the edit is refused with the reason, before
/// anything changes.
///
/// A range's dictionary is copied only for a run that needs a `/St` of its own, and each copy
/// is counted before it is made ([`MAX_LABEL_COPY_BYTES`]): many ranges that name one
/// dictionary share it while the new ranges are worked out, and an order that would copy more
/// than that is refused as well, with nothing changed.
pub(crate) fn keep_labels(doc: &mut Document, order: &[usize]) -> Result<(), OrganizeError> {
    if order.iter().enumerate().all(|(now, was)| now == *was) {
        return Ok(());
    }
    let Some(root) = doc.root() else { return Ok(()) };
    let Some(LabelTree { tree, pairs, .. }) = label_tree(doc)? else { return Ok(()) };
    // As the label reader takes the tree: what it refuses (a prefix too long, a first number
    // past 32 bits) labels no page.
    if checked_ranges(doc).is_err() {
        return Ok(());
    }
    let pages = order.len();
    // The pairs that label nothing stay where they are.
    let (ranges, kept): (Pairs, Pairs) = pairs.into_iter().partition(|(key, value)| is_range(doc, *key, value));
    let sources = label_sources(doc, &ranges, pages);
    if sources.is_empty() {
        return Ok(());
    }
    // A lower bound, to end the pass over the pages early: every range costs a reader one.
    // The tree as a whole is counted when it is written.
    let most = MAX_LABEL_TREE_WORK.saturating_sub(1).saturating_sub(kept.len());
    let mut prefix_left = MAX_PREFIX_TOTAL_BYTES;
    let mut copies = Bytes::new(MAX_LABEL_COPY_BYTES);
    let too_much = |_| cannot_keep("the entries of the label ranges would be copied more often than an edit carries over (64 MiB)");
    // Whether a run is a range of the tree, with that range's own first number.
    let as_written = |page: &Shown, source: &Source| page.number.is_none_or(|number| number == source.first);
    // Each run of pages one range labels: its first page, and what that page shows.
    let mut runs: Vec<(usize, Shown)> = Vec::new();
    for (at, was) in order.iter().enumerate() {
        let page = shown(&sources, *was)?;
        let continues = runs.last().is_some_and(|(start, first)| {
            first.class == page.class
                && match (first.number, page.number) {
                    (Some(a), Some(b)) => a.checked_add(u64::try_from(at.saturating_sub(*start)).unwrap_or(u64::MAX)) == Some(b),
                    (None, None) => true,
                    _ => false,
                }
        });
        if continues {
            continue;
        }
        if runs.len() >= most {
            return Err(cannot_keep("that takes more label ranges than a document can hold"));
        }
        let source = page.source.and_then(|source| sources.get(source));
        prefix_left = prefix_left
            .checked_sub(source.map_or(0, |source| source.prefix))
            .ok_or_else(|| cannot_keep("that repeats the label prefixes more often than a document can hold"))?;
        // What the run's value will be is counted now, before any of them is made: the value
        // as written (a range may be split into many runs that all show it), or a copy of
        // its dictionary with a first number of its own.
        match source {
            Some(source) if as_written(&page, source) => copies.object(source.value).map_err(too_much)?,
            Some(source) => source.spec.as_dict().map_or(Ok(()), |spec| copies.dict(spec)).map_err(too_much)?,
            None => {}
        }
        runs.push((at, page));
    }
    let same = runs.len() == sources.len()
        && runs
            .iter()
            .zip(&sources)
            .enumerate()
            .all(|(index, ((at, page), source))| *at == source.start && page.source == Some(index) && as_written(page, source));
    if same {
        return Ok(());
    }
    let mut new: Vec<(i64, Value)> = Vec::with_capacity(runs.len());
    for (at, page) in runs {
        let number = |spec: &mut Dict| match page.number.and_then(|number| i64::try_from(number).ok()) {
            Some(1) | None => {
                spec.remove(b"St");
            }
            Some(number) => spec.set(b"St".to_vec(), Object::Int(number)),
        };
        let source = page.source.and_then(|source| sources.get(source));
        let value = match source {
            Some(source) if as_written(&page, source) => Value::Written(source.value.clone()),
            // A dictionary of its own (indirect, as `set_page_label_ranges` writes them),
            // added once the tree is known to take every range.
            _ => {
                #[cfg(test)]
                crate::work(1);
                let mut spec = match source.and_then(|source| source.spec.as_dict()) {
                    Some(spec) => spec.clone(),
                    None => {
                        let mut spec = Dict::new();
                        spec.set(b"S".to_vec(), Object::name("D"));
                        spec
                    }
                };
                number(&mut spec);
                Value::New(spec)
            }
        };
        new.push((i64::try_from(at).unwrap_or(i64::MAX), value));
    }
    drop(sources);
    let mut pairs: Vec<(i64, Value)> = kept.into_iter().map(|(key, value)| (key, Value::Written(value))).collect();
    pairs.append(&mut new);
    let settled = settle(doc, pairs, pages);
    let settled = with_page_zero(settled, true);
    let over = |over| match over {
        TooLarge::Work => cannot_keep("that takes more label ranges than a document can hold"),
        TooLarge::Bytes => too_much(over),
    };
    write_label_tree(doc, root, &tree, settled, &|key| key, &over)?;
    Ok(())
}

/// Acrobat's "Number pages": label pages `from..=to` (0-based) with `style`, `prefix` and
/// starting number `first`; pages after `to` keep the labels they had.
pub fn number_pages(doc: &mut Document, from: usize, to: usize, style: LabelStyle, prefix: &str, first: u32) -> Result<(), OrganizeError> {
    if prefix.len() > MAX_LABEL_BYTES {
        return Err(invalid_label("a prefix exceeds 1024 UTF-8 bytes"));
    }
    let n = page_count(doc)?;
    if to >= n {
        return Err(OrganizeError::NoSuchPage(to));
    }
    if from > to {
        return Err(OrganizeError::NoSuchPage(from));
    }
    let mut old = checked_ranges(doc)?;
    if old.first().is_none_or(|r| r.start > 0) {
        old.insert(0, default_range());
    }
    // `old` starts at page 0, so a range is always found.
    let at = |p: usize| old.iter().rev().find(|r| r.start <= p).cloned().unwrap_or_else(default_range);
    let mut ranges: Vec<LabelRange> = old.iter().filter(|r| r.start < from).cloned().collect();
    ranges.push(LabelRange { start: from, style, prefix: prefix.to_string(), first: first.max(1) });
    if to + 1 < n {
        let r = at(to + 1);
        let first = r.number(to + 1)?;
        ranges.push(LabelRange { start: to + 1, first, ..r });
        ranges.extend(old.iter().filter(|r| r.start > to + 1).cloned());
    }
    // Drop ranges that only continue the previous one.
    let mut merged: Vec<LabelRange> = Vec::new();
    let mut prefix_left = MAX_PREFIX_TOTAL_BYTES;
    for r in ranges {
        push_merged_range(&mut merged, &mut prefix_left, r)?;
    }
    // Plain 1, 2, 3 everywhere is what a document without labels shows: remove them.
    if merged.len() == 1 && merged[0] == default_range() {
        merged.clear();
    }
    set_page_label_ranges(doc, &merged)
}

fn push_merged_range(merged: &mut Vec<LabelRange>, prefix_left: &mut usize, r: LabelRange) -> Result<(), OrganizeError> {
    let continues = merged.last().is_some_and(|p| {
        p.style == r.style
            && p.prefix == r.prefix
            && match r.style {
                LabelStyle::None => p.first == r.first,
                _ => r.start.checked_sub(p.start).and_then(|n| u32::try_from(n).ok()).and_then(|n| p.first.checked_add(n)) == Some(r.first),
            }
    });
    if !continues {
        if merged.len() + 1 >= MAX_LABEL_TREE_WORK {
            return Err(invalid_label("the number tree has too many entries"));
        }
        *prefix_left = prefix_left.checked_sub(r.prefix.len()).ok_or_else(|| invalid_label("decoded prefixes exceed 4 MiB in total"))?;
        merged.push(r);
    }
    Ok(())
}

/// Decimal numbering that shows the source page's physical number (`src_page` is 0-based).
fn source_physical_range(dst_start: usize, src_page: usize) -> LabelRange {
    LabelRange { start: dst_start, style: LabelStyle::Decimal, prefix: String::new(), first: u32::try_from(src_page.saturating_add(1)).unwrap_or(1) }
}

/// Whether `set_page_label_ranges` can store `r` while it covers `r.start..end` (`end` exclusive).
/// Entry-count and aggregate-prefix limits stay hard errors in [`push_merged_range`].
fn range_writable(r: &LabelRange, end: usize) -> bool {
    r.label(r.start).is_ok() && check_spans(std::slice::from_ref(r), end).is_ok()
}

/// Append the label ranges that `pages` (0-based indices in `src`) carry when placed at
/// `dst_start` in an output document. Sets `has_labels` when `src` has `/PageLabels`.
pub(crate) fn collect_page_labels(
    src: &Document,
    pages: &[usize],
    dst_start: usize,
    out: &mut Vec<LabelRange>,
    has_labels: &mut bool,
) -> Result<(), OrganizeError> {
    if pages.is_empty() {
        return Ok(());
    }
    let mut src_ranges = checked_ranges(src).unwrap_or_default();
    if !src_ranges.is_empty() {
        *has_labels = true;
    }
    for r in &mut src_ranges {
        // An empty prefix-only range shows each page's physical number in the source.
        if r.style == LabelStyle::None && r.prefix.is_empty() {
            r.style = LabelStyle::Decimal;
            r.first = u32::try_from(r.start.saturating_add(1)).unwrap_or(1);
        }
    }
    if src_ranges.first().is_none_or(|r| r.start > 0) {
        src_ranges.insert(0, default_range());
    }
    let mut prefix_left = MAX_PREFIX_TOTAL_BYTES.saturating_sub(out.iter().map(|r| r.prefix.len()).sum::<usize>());
    let mut i = 0;
    while i < pages.len() {
        let src_start = pages[i];
        let mut len = 1;
        while i + len < pages.len() && src_start.checked_add(len) == Some(pages[i + len]) {
            len += 1;
        }
        let run_dst = dst_start + i;
        let src_end = src_start.saturating_add(len);
        let run_end = run_dst.saturating_add(len);
        let idx = src_ranges.partition_point(|r| r.start <= src_start).saturating_sub(1);
        let span_end = |following: Option<usize>| {
            following
                .filter(|start| *start > src_start && *start < src_end)
                .and_then(|start| start.checked_sub(src_start).and_then(|delta| run_dst.checked_add(delta)))
                .unwrap_or(run_end)
        };
        if let Some(first_range) = src_ranges.get(idx) {
            let mapped = match first_range.number(src_start) {
                Ok(first) => LabelRange { start: run_dst, style: first_range.style, prefix: first_range.prefix.clone(), first },
                Err(_) => source_physical_range(run_dst, src_start),
            };
            let mapped = if range_writable(&mapped, span_end(src_ranges.get(idx + 1).map(|r| r.start))) {
                mapped
            } else {
                source_physical_range(run_dst, src_start)
            };
            push_merged_range(out, &mut prefix_left, mapped)?;
        }
        let tail = src_ranges.get(idx + 1..).unwrap_or_default();
        for (n, r) in tail.iter().enumerate() {
            if r.start >= src_end {
                break;
            }
            let Some(delta) = r.start.checked_sub(src_start) else { continue };
            let Some(start) = run_dst.checked_add(delta) else { continue };
            let inner = LabelRange { start, style: r.style, prefix: r.prefix.clone(), first: r.first };
            let following = tail.get(n + 1).map(|next| next.start);
            let inner = if range_writable(&inner, span_end(following)) { inner } else { source_physical_range(start, r.start) };
            push_merged_range(out, &mut prefix_left, inner)?;
        }
        i += len;
    }
    Ok(())
}

/// Write collected page label ranges to `dst` when at least one source carried `/PageLabels`.
pub(crate) fn finish_page_labels(dst: &mut Document, ranges: &[LabelRange], has_labels: bool) -> Result<(), OrganizeError> {
    if has_labels && !ranges.is_empty() {
        set_page_label_ranges(dst, ranges)?;
    }
    Ok(())
}

#[cfg(test)]
mod follow_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// No limit on the whole sequence: 4,097 labels of 1,024 bytes (over 4 MiB in total) are all
    /// readable, one at a time or by page.
    #[test]
    fn label_view_has_no_aggregate_limit() {
        let range = LabelRange { start: 0, style: LabelStyle::None, prefix: "x".repeat(MAX_LABEL_BYTES), first: u32::MAX };
        let view = PageLabels { ranges: vec![range], pages: 4_097 };
        assert_eq!(view.iter().map(|label| label.len()).sum::<usize>(), 4_097 * MAX_LABEL_BYTES);
        assert_eq!(view.label(4_096).unwrap(), "x".repeat(MAX_LABEL_BYTES));
    }

    /// The view keeps the ranges, not one label per page: a billion-page document costs no more to
    /// view than a short one, and a late label is built without the labels before it.
    #[test]
    fn label_view_does_not_grow_with_the_page_count() {
        let prefix = "x".repeat(1000);
        let range = LabelRange { start: 0, style: LabelStyle::Decimal, prefix: prefix.clone(), first: 1 };
        let view = PageLabels { ranges: vec![range], pages: 1_000_000_000 };
        assert_eq!(view.label(999_999_999).unwrap(), format!("{prefix}1000000000"));
        assert_eq!(view.iter().take(2).collect::<Vec<_>>(), [format!("{prefix}1"), format!("{prefix}2")]);
        assert_eq!(view.label(1_000_000_000), Err(OrganizeError::NoSuchPage(1_000_000_000)));
    }

    /// The numeral length formula and the bounded Roman search agree with the formatter.
    #[test]
    fn numeral_bounds_match_the_formatters() {
        for n in (1..=3_000u64).chain([9_999, 10_000, 999_999, 1_000_000, 1_012_888, 1_013_888, u64::from(u32::MAX)]) {
            match roman(n, MAX_LABEL_BYTES) {
                Some(numeral) => assert_eq!(roman_len(n), numeral.len() as u64, "{n}"),
                None => assert!(roman_len(n) > MAX_LABEL_BYTES as u64, "{n}"),
            }
        }
        assert_eq!(longest_numeral(LabelStyle::UpperRoman, 888, 888), 12);
        assert_eq!(longest_numeral(LabelStyle::Decimal, 1, 1_000), 4);
        assert_eq!(longest_numeral(LabelStyle::LowerAlpha, 1, 27), 2);
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        for _ in 0..400 {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            let lo = 1 + (seed >> 33) % 3_000_000;
            let hi = lo + (seed >> 40) % 2_500;
            assert_eq!(longest_roman(lo, hi), (lo..=hi).map(roman_len).max().unwrap_or_default(), "{lo}..={hi}");
        }
    }

    /// The edit check accepts exactly the ranges whose every label the per-page check accepts,
    /// including spans that cross a thousand, numbers past 32 bits and long prefixes.
    #[test]
    fn span_check_agrees_with_per_label_checks() {
        let styles = [LabelStyle::None, LabelStyle::Decimal, LabelStyle::UpperRoman, LabelStyle::LowerAlpha];
        let firsts = [1, 3, 990, 999, 1_012_880, 1_013_990, 1_014_000, u32::MAX - 30, u32::MAX];
        let prefixes = [0, 500, 1000, 1010, 1020, 1024];
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |bound: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            usize::try_from((seed >> 33) % bound as u64).unwrap_or_default()
        };
        for _ in 0..3_000 {
            let pages = next(60);
            let count = 1 + next(3);
            let mut starts: Vec<usize> = (0..count).map(|_| next(pages + 3)).collect();
            starts.sort_unstable();
            starts.dedup();
            let mut ranges = Vec::new();
            for start in starts {
                let style = styles[next(styles.len())];
                let prefix = "p".repeat(prefixes[next(prefixes.len())]);
                let first = firsts[next(firsts.len())];
                ranges.push(LabelRange { start, style, prefix, first });
            }
            let per_label = (0..pages).all(|p| ranges.iter().rev().find(|r| r.start <= p).is_none_or(|r| r.label(p).is_ok()));
            assert_eq!(check_spans(&ranges, pages).is_ok(), per_label, "{ranges:?} over {pages} pages");
        }
    }

    #[test]
    fn styles_format_like_the_spec() {
        assert_eq!(LabelStyle::LowerRoman.format(14), "xiv");
        assert_eq!(LabelStyle::UpperRoman.format(1994), "MCMXCIV");
        assert_eq!(LabelStyle::UpperAlpha.format(1), "A");
        assert_eq!(LabelStyle::UpperAlpha.format(27), "AA");
        assert_eq!(LabelStyle::LowerAlpha.format(53), "aaa");
        assert_eq!(LabelStyle::None.format(5), "");
    }
}
