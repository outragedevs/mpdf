//! Add Header and Footer, Add Watermark and Add Background dialogs (Acrobat: Edit a PDF ▸ …;
//! dialog snapshots d13, d14, d12d). Each has the shared Page Range Options and a preview of a
//! page the range selects, with the marks laid out on it. "Update" opens the same dialog in
//! replace mode.

use std::collections::{HashMap, HashSet};

use egui::{Align, Color32, CornerRadius, Layout, Rect, Stroke, pos2, vec2};
use pdfcraft_engine::{Backdrop, Background, DocId, Edit, FontFamily, HeaderFooter, MarkKind, Watermark};

use crate::theme::{self, Tokens};
use crate::{PdfCraftApp, icons, widgets};

/// How far a watermark may be moved from the page centre, in points.
const MAX_OFFSET: f64 = 20_000.0;

/// The preview page's longer side, in points.
const PREVIEW_SIDE: f32 = 190.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subset {
    All,
    Even,
    Odd,
}

/// Page Range Options (shared by the three dialogs). Pages are 1-based.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageRange {
    pub all: bool,
    pub from: usize,
    pub to: usize,
    pub subset: Subset,
}

impl Default for PageRange {
    /// From the first page to the last: `to` starts past any page count, and the range field
    /// shows (and clamps it to) the document's last page.
    fn default() -> Self {
        Self { all: true, from: 1, to: usize::MAX, subset: Subset::All }
    }
}

impl PageRange {
    /// The pages (0-based) the range selects in a document of `count` pages.
    pub fn pages(&self, count: usize) -> Vec<usize> {
        let (a, b) = if self.all { (1, count) } else { (self.from.max(1), self.to.min(count)) };
        (a..=b)
            .filter(|p| match self.subset {
                Subset::All => true,
                Subset::Even => p % 2 == 0,
                Subset::Odd => p % 2 == 1,
            })
            .map(|p| p - 1)
            .collect()
    }

    pub(crate) fn ui(&mut self, ui: &mut egui::Ui, count: usize) {
        ui.horizontal(|ui| {
            widgets::radio_value(ui, &mut self.all, true, tl!("All pages"));
            widgets::radio_value(ui, &mut self.all, false, tl!("Pages from"));
            ui.add_enabled(!self.all, egui::DragValue::new(&mut self.from).range(1..=count.max(1)));
            ui.label(tl!("to"));
            ui.add_enabled(!self.all, egui::DragValue::new(&mut self.to).range(1..=count.max(1)));
            ui.label(tl!("Subset"));
            let label = match self.subset {
                Subset::All => tl!("All pages in range"),
                Subset::Even => tl!("Even pages only"),
                Subset::Odd => tl!("Odd pages only"),
            };
            craft_ui::ComboBox::from_id_salt("mark-subset").selected_text(label).show_ui(ui, |ui| {
                ui.selectable_value(&mut self.subset, Subset::All, tl!("All pages in range"));
                ui.selectable_value(&mut self.subset, Subset::Even, tl!("Even pages only"));
                ui.selectable_value(&mut self.subset, Subset::Odd, tl!("Odd pages only"));
            });
        });
    }
}

/// How many pages a frame the Background dialog checks for a backdrop of their own, so a long
/// document never stalls the dialog.
const BACKDROP_PAGES_PER_FRAME: usize = 24;

/// Which pages paint their own backdrop (it hides a background), for the document and edit
/// generation they were checked in. Filled a few pages a frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BackdropCheck {
    key: Option<(DocId, u64)>,
    /// Per page: `None` until checked.
    pages: Vec<Option<Option<Backdrop>>>,
}

/// What the check found among the pages a background goes on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackdropCount {
    /// Pages (0-based, ascending) with a white backdrop that can be replaced.
    pub fills: Vec<usize>,
    /// Pages (0-based, ascending) covered by a picture (scans): the background stays hidden there.
    pub images: Vec<usize>,
    /// Pages not checked yet.
    pub pending: usize,
}

impl BackdropCheck {
    /// Check up to [`BACKDROP_PAGES_PER_FRAME`] more of `pages` (0-based) and sort them.
    pub fn update(&mut self, doc: &pdfcraft_engine::Document, pages: &[usize]) -> BackdropCount {
        let key = (doc.id, doc.edit_generation());
        let count = doc.info.pages.len();
        if self.key != Some(key) || self.pages.len() != count {
            self.key = Some(key);
            self.pages = vec![None; count];
        }
        // One batch a frame: finding a page walks the page tree, so the batch shares one walk.
        let mut batch = Vec::with_capacity(BACKDROP_PAGES_PER_FRAME);
        for &p in pages {
            if batch.len() >= BACKDROP_PAGES_PER_FRAME {
                break;
            }
            if matches!(self.pages.get(p), Some(None)) && !batch.contains(&p) {
                batch.push(p);
            }
        }
        if !batch.is_empty() {
            for (p, found) in batch.iter().zip(doc.page_backdrops(&batch)) {
                if let Some(slot) = self.pages.get_mut(*p) {
                    *slot = Some(found);
                }
            }
        }
        let mut n = BackdropCount::default();
        for &p in pages {
            let Some(slot) = self.pages.get(p) else { continue };
            match slot {
                None => n.pending += 1,
                Some(Some(Backdrop::Fill)) => n.fills.push(p),
                Some(Some(Backdrop::Image)) => n.images.push(p),
                Some(None) => {}
            }
        }
        for list in [&mut n.fills, &mut n.images] {
            list.sort_unstable();
            list.dedup();
        }
        n
    }

    /// What the check found on `page` (0-based) of this version of `doc`: `None` until it has
    /// looked, `Some(None)` for a page with no backdrop of its own.
    pub fn found(&self, doc: &pdfcraft_engine::Document, page: usize) -> Option<Option<Backdrop>> {
        if self.key != Some((doc.id, doc.edit_generation())) {
            return None;
        }
        self.pages.get(page).copied().flatten()
    }
}

impl MarksDraft {
    /// The dialog for `kind` is opening. Other settings carry over from last time, but replacing
    /// a page's own backdrop starts on: Update restores backdrops before it re-applies, so a
    /// page whose backdrop was replaced shows none and the checkbox stays hidden, and a choice
    /// left off from an earlier dialog would hide the background again unseen.
    pub fn opened(&mut self, kind: MarkKind) {
        // A check left unfinished by an earlier dialog says nothing in this one; its file is
        // checked again when a dialog shows it as the source. A finished check is kept.
        self.forget_check();
        if kind == MarkKind::Background {
            self.bg.replace_backdrop = true;
        }
    }
}

/// How many runs of pages a message lists before it stops with "…".
const LISTED_PAGE_RUNS: usize = 8;

/// After Remove background: the pages (0-based, ascending) whose own white backdrop stays off,
/// because they changed after the background was added (`pdfcraft_engine::EditNotice`).
pub(crate) fn backdrops_left_off_message(pages: &[usize]) -> String {
    pages_phrase(
        pages,
        tl!("Page {pages} changed after the background was added, so its own white backdrop stays off. It looks the same on white paper."),
        tl!("Pages {pages} changed after the background was added, so their own white backdrops stay off. They look the same on white paper."),
    )
}

/// The same after deleting an image behind the page text, or bringing it to the top.
pub(crate) fn image_backdrops_left_off_message(pages: &[usize]) -> String {
    pages_phrase(
        pages,
        tl!("Page {pages} changed after an image was put behind its text, so its own white backdrop stays off. It looks the same on white paper."),
        tl!(
            "Pages {pages} changed after an image was put behind their text, so their own white backdrops stay off. They look the same on white paper."
        ),
    )
}

/// `one` or `many` with `{pages}` replaced by `pages` (0-based, ascending) as 1-based runs
/// ("1-3, 6"), so the message says which pages it means.
fn pages_phrase(pages: &[usize], one: &str, many: &str) -> String {
    // `count` 0 never matches a list that isn't empty, so the list is always written out.
    let runs = crate::combine_ui::range_of(pages, 0);
    let mut parts: Vec<&str> = runs.split(", ").take(LISTED_PAGE_RUNS + 1).collect();
    if parts.len() > LISTED_PAGE_RUNS {
        parts.truncate(LISTED_PAGE_RUNS);
        parts.push("…");
    }
    let template = if pages.len() == 1 { one } else { many };
    crate::i18n::fmt(template, &[("pages", &parts.join(", "))])
}

#[derive(Clone, Debug, PartialEq)]
pub struct MarksDraft {
    pub hf: HeaderFooter,
    pub wm: Watermark,
    pub bg: Background,
    pub range: PageRange,
    /// Replace existing marks of this kind (Update).
    pub replace: bool,
    /// Which header/footer box Insert Page Number / Insert Date type into.
    pub focused_box: usize,
    pub page_format: usize,
    pub date_format: usize,
    /// Watermark: size the text to the page.
    pub fit: bool,
    /// Source ▸ File (watermark or background): the file picked, and the page of a PDF (1-based).
    pub use_file: bool,
    pub file: Option<(String, std::sync::Arc<Vec<u8>>)>,
    pub file_page: usize,
    /// Background: pages that paint their own backdrop.
    pub backdrops: BackdropCheck,
    /// The page (0-based) the preview was stepped to; `None` previews the current page. Reset
    /// each time the dialog opens.
    pub preview: Option<usize>,
    /// Which header and footer boxes hold a Bates number token, kept with the text it was found
    /// in, so the dialog looks again only when a box's text changes, not every frame.
    pub(crate) bates: BatesSeen,
    /// Whether [`Self::file`] is read as a PDF page (a page to choose) rather than an image,
    /// worked out once per file, as placing the mark reads it ([`pdfcraft_engine::reads_as_pdf`]).
    pub(crate) file_pdf: FilePdf,
}

/// [`MarksDraft::file_pdf`]: the worker that checks chosen files, and what checking the chosen
/// one found. Not part of what the draft is.
#[derive(Debug)]
pub(crate) struct FilePdf {
    /// Started for the first file, and kept for the dialog's later ones.
    checker: Option<Checker>,
    /// What the worker runs on a file (tests hold it back).
    check: fn(&std::sync::Arc<Vec<u8>>) -> Checked,
    /// The number of the latest file given to the worker; its answers carry it.
    generation: u64,
    /// The chosen file's bytes, the number it was given and what is known of it.
    current: Option<(std::sync::Arc<Vec<u8>>, u64, Check)>,
}

impl Default for FilePdf {
    fn default() -> Self {
        FilePdf { checker: None, check: check_file, generation: 0, current: None }
    }
}

/// Checking a chosen file: whether a file that starts like a removed image is read as a PDF can
/// take the PDF reader's whole probe, and a PDF's page tree takes a while to walk on a large file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Check {
    /// With the worker; its answer comes with the file's number.
    Running,
    Done(Checked),
}

/// What checking a chosen file found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Checked {
    /// A GIF, PCX or JPEG 2000 image, which mPDF removed: the file is let go.
    Refused,
    /// An image the marks use as a picture.
    Image,
    /// A PDF, with its page count (`None` when it can't be read without a password).
    Pdf(Option<usize>),
}

/// What the start of a frame has to say ([`MarksDraft::begin_frame`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FileNotice {
    /// The named file is a removed image, and was let go.
    Refused(String),
    /// The file couldn't be checked (no worker could run), and was let go.
    Unchecked,
}

/// The notice for a file that couldn't be checked, in the interface language.
pub(crate) fn unchecked_notice() -> &'static str {
    tl!("The file couldn't be checked in the background. Please choose it again.")
}

impl Clone for FilePdf {
    /// A copy has no worker of its own: a file it still waits for is checked again when needed.
    fn clone(&self) -> Self {
        let current = self.current.as_ref().and_then(|(bytes, generation, check)| match check {
            Check::Done(found) => Some((bytes.clone(), *generation, Check::Done(*found))),
            Check::Running => None,
        });
        FilePdf { checker: None, check: self.check, generation: self.generation, current }
    }
}

impl PartialEq for FilePdf {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// What `bytes` are to a mark, as placing it reads them ([`pdfcraft_engine::reads_as_pdf`]).
fn check_file(bytes: &std::sync::Arc<Vec<u8>>) -> Checked {
    if pdfcraft_engine::reads_as_pdf(bytes) {
        Checked::Pdf(pdfcraft_engine::source_page_count(bytes, None))
    } else if pdfcraft_engine::starts_like_removed_image(bytes) {
        Checked::Refused
    } else {
        Checked::Image
    }
}

/// The one worker thread that checks a dialog's chosen files: one file at a time, and of the files
/// chosen meanwhile only the latest waits, so at most two files' bytes are held for checking
/// however often the choice changes. It ends once the dialog's draft lets it go.
#[derive(Debug)]
struct Checker {
    queue: std::sync::Arc<CheckQueue>,
    answers: std::sync::mpsc::Receiver<(u64, Checked)>,
}

#[derive(Debug, Default)]
struct CheckQueue {
    slot: std::sync::Mutex<CheckSlot>,
    wake: std::sync::Condvar,
}

#[derive(Debug, Default)]
struct CheckSlot {
    /// The latest file chosen while another was checked, with its number.
    waiting: Option<(u64, std::sync::Arc<Vec<u8>>)>,
    /// The draft let the worker go: it stops after the file it is on.
    closed: bool,
}

impl Checker {
    /// Start the worker; `None` when no thread can be started.
    fn start(check: fn(&std::sync::Arc<Vec<u8>>) -> Checked) -> Option<Checker> {
        #[cfg(test)]
        tests::WORKERS_STARTED.with(|n| n.set(n.get() + 1));
        let queue = std::sync::Arc::new(CheckQueue::default());
        let (tx, answers) = std::sync::mpsc::channel();
        let theirs = queue.clone();
        std::thread::Builder::new()
            .name("mark-source-check".into())
            .spawn(move || {
                while let Some((generation, bytes)) = theirs.next() {
                    let found = check(&bytes);
                    // The file's bytes are let go before the answer is sent.
                    drop(bytes);
                    if tx.send((generation, found)).is_err() {
                        return;
                    }
                }
            })
            .ok()?;
        Some(Checker { queue, answers })
    }

    /// Give the worker `bytes`, numbered `generation`, in place of any file still waiting.
    fn submit(&self, generation: u64, bytes: std::sync::Arc<Vec<u8>>) {
        let mut slot = self.queue.slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        slot.waiting = Some((generation, bytes));
        self.queue.wake.notify_one();
    }
}

impl Checker {
    /// Let go of the file waiting for the worker, if any.
    fn forget_waiting(&self) {
        self.queue.slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).waiting = None;
    }
}

impl CheckQueue {
    /// The next file to check, waiting for one; `None` once the worker is let go.
    fn next(&self) -> Option<(u64, std::sync::Arc<Vec<u8>>)> {
        let mut slot = self.slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if slot.closed {
                return None;
            }
            if let Some(job) = slot.waiting.take() {
                return Some(job);
            }
            slot = self.wake.wait(slot).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

impl Drop for Checker {
    fn drop(&mut self) {
        let mut slot = self.queue.slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        slot.closed = true;
        slot.waiting = None;
        self.queue.wake.notify_one();
    }
}

impl MarksDraft {
    /// Take the file Browse… read (`None`: it couldn't be read). Its name shows at once, and the
    /// dialog's worker checks it ([`Checker`]): whether it is read as a PDF page decides both
    /// whether a file with a removed image's signature is that image, and whether a page is
    /// offered. OK waits for the check. A file that can't be read leaves no file chosen, so the
    /// previous one is not applied by mistake (OK waits for a file), and nothing of it is kept;
    /// so does a refused one, once [`Self::begin_frame`] hears of it. `false` when no worker could
    /// run: the file is not kept ([`unchecked_notice`]).
    pub(crate) fn choose_file(&mut self, file: Option<(String, std::sync::Arc<Vec<u8>>)>) -> bool {
        self.file = None;
        self.file_pdf.current = None;
        let Some((name, bytes)) = file else {
            // A file still waiting for the worker is no longer wanted; one it is on finishes.
            if let Some(checker) = &self.file_pdf.checker {
                checker.forget_waiting();
            }
            return true;
        };
        if !self.submit(&bytes) {
            return false;
        }
        self.file = Some((name, bytes));
        true
    }

    /// The dialog closed (any way it closes, `dialogs::finish_close`): the file waiting for the
    /// worker goes, and an answer still to come is for an earlier number, so it is ignored and
    /// nothing of it is said in another dialog. The worker stays, so a file it is on is never
    /// checked by a second one alongside; the chosen file stays too, checked again when a dialog
    /// with a file source shows it.
    pub(crate) fn forget_check(&mut self) {
        let f = &mut self.file_pdf;
        if let Some(checker) = &f.checker {
            checker.forget_waiting();
        }
        f.generation = f.generation.wrapping_add(1);
        // A finished check stays with its file: the same bytes need no check again.
        if matches!(f.current, Some((_, _, Check::Running))) {
            f.current = None;
        }
    }

    /// Give `bytes` to the worker, starting it if need be; `false` when it can't start.
    fn submit(&mut self, bytes: &std::sync::Arc<Vec<u8>>) -> bool {
        let f = &mut self.file_pdf;
        if f.checker.is_none() {
            f.checker = Checker::start(f.check);
        }
        let Some(checker) = &f.checker else { return false };
        f.generation = f.generation.wrapping_add(1);
        checker.submit(f.generation, bytes.clone());
        f.current = Some((bytes.clone(), f.generation, Check::Running));
        true
    }

    /// The start of a frame of the dialog, the one place a check's answer is taken in: a refused
    /// file, or one that couldn't be checked, is let go, and said. The rest of the frame reads
    /// what is known now, so an answer arriving meanwhile waits for the next frame, which is
    /// asked for while a check runs.
    pub(crate) fn begin_frame(&mut self, ctx: &egui::Context) -> Option<FileNotice> {
        let notice = self.poll_file();
        if self.check_in_flight() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        notice
    }

    /// Whether the worker has the chosen file while File is the source: an answer is on its way,
    /// so frames are asked for until it comes. A file kept while text or a colour is the source,
    /// or an answer held for it, asks for none.
    fn check_in_flight(&self) -> bool {
        let Some((_, bytes)) = self.file.as_ref().filter(|_| self.use_file) else { return false };
        matches!(&self.file_pdf.current, Some((seen, _, Check::Running)) if std::sync::Arc::ptr_eq(seen, bytes))
    }

    /// Take in the worker's answers (see [`Self::begin_frame`]), giving it a file set without a
    /// check (a test, a copied draft, a file kept from an earlier dialog) while File is the
    /// source. With text or a colour chosen instead, a file kept in the draft is not checked:
    /// it waits until File is chosen again, so the worker stays free for a new choice.
    pub(crate) fn poll_file(&mut self) -> Option<FileNotice> {
        let Some((_, bytes)) = &self.file else {
            // No file: nothing of an earlier one is kept.
            self.file_pdf.current = None;
            return None;
        };
        let unchecked = !matches!(&self.file_pdf.current, Some((seen, ..)) if std::sync::Arc::ptr_eq(seen, bytes));
        if unchecked && !self.use_file {
            return None;
        }
        if unchecked {
            let bytes = bytes.clone();
            if !self.submit(&bytes) {
                self.file = None;
                self.file_pdf.current = None;
                return Some(FileNotice::Unchecked);
            }
        }
        let f = &mut self.file_pdf;
        let mut stopped = false;
        if let Some(checker) = &f.checker {
            loop {
                match checker.answers.try_recv() {
                    Ok((generation, found)) => {
                        // Only the chosen file's answer counts; an earlier file's goes nowhere.
                        if let Some((_, current, check)) = f.current.as_mut()
                            && *current == generation
                        {
                            *check = Check::Done(found);
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        stopped = true;
                        break;
                    }
                }
            }
        }
        let check = f.current.as_ref().map(|(_, _, check)| *check);
        if stopped && check == Some(Check::Running) {
            // The worker ended without an answer: the next check gets a new worker. With File the
            // source, the file is let go and that is said; otherwise it is kept, unchecked, until
            // File is chosen again.
            f.checker = None;
            f.current = None;
            if !self.use_file {
                return None;
            }
            self.file = None;
            return Some(FileNotice::Unchecked);
        }
        // A refusal is said, and the file let go, once File is the source.
        if check != Some(Check::Done(Checked::Refused)) || !self.use_file {
            return None;
        }
        f.current = None;
        self.file.take().map(|(name, _)| FileNotice::Refused(name))
    }

    /// Whether the chosen file is read as a PDF page, as far as is known.
    pub(crate) fn file_is_pdf(&self) -> bool {
        matches!(self.checked(), Some(Some(Checked::Pdf(_))))
    }

    /// The page count of the chosen PDF, when it is one, has been checked and can be read.
    pub(crate) fn file_pages(&self) -> Option<usize> {
        match self.checked() {
            Some(Some(Checked::Pdf(pages))) => pages,
            _ => None,
        }
    }

    /// Whether the chosen file is not yet known to be usable: being checked, not checked yet (kept
    /// while another source was chosen), or refused and not yet let go. With File the source, OK
    /// waits for it, and the next frame takes it further.
    pub(crate) fn checking_file(&self) -> bool {
        matches!(self.checked(), Some(None | Some(Checked::Refused)))
    }

    /// A page of the chosen PDF it doesn't have, or a PDF without pages, said in the interface
    /// language: OK waits until the page is one it has, and the dialog stays open with what was
    /// set.
    pub(crate) fn file_page_problem(&self) -> Option<String> {
        let pages = self.file_pages().filter(|_| self.use_file)?;
        if pages == 0 {
            return Some(tl!("This PDF has no pages to use: choose another file.").to_owned());
        }
        (!(1..=pages).contains(&self.file_page))
            .then(|| crate::i18n::fmt(tl!("This PDF has pages 1 to {count}: choose one of them."), &[("count", &pages.to_string())]))
    }

    /// What is known of the chosen file, as the last [`Self::poll_file`] left it: `None` without
    /// a file, `Some(None)` while it is being checked (or not checked yet).
    fn checked(&self) -> Option<Option<Checked>> {
        let (_, bytes) = self.file.as_ref()?;
        Some(match &self.file_pdf.current {
            Some((seen, _, Check::Done(found))) if std::sync::Arc::ptr_eq(seen, bytes) => Some(*found),
            _ => None,
        })
    }
}

/// [`MarksDraft::bates`]: for each of the six boxes, the text last looked at and whether it held
/// a Bates number token. Not part of what the draft is, so two drafts compare equal whatever
/// either has seen.
#[derive(Clone, Debug, Default)]
pub(crate) struct BatesSeen {
    boxes: [Option<(String, bool)>; 6],
    /// How many times a text was scanned, for tests.
    #[cfg(test)]
    scans: usize,
}

impl PartialEq for BatesSeen {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl BatesSeen {
    /// Whether `text`, box `k`'s, holds a Bates number token: looked up once per text.
    fn holds(&mut self, k: usize, text: &str) -> bool {
        if let Some(Some((was, holds))) = self.boxes.get(k)
            && was == text
        {
            return *holds;
        }
        #[cfg(test)]
        {
            self.scans += 1;
        }
        let holds = pdfcraft_engine::has_bates_token(text);
        if let Some(seen) = self.boxes.get_mut(k) {
            *seen = Some((text.to_string(), holds));
        }
        holds
    }

    /// Whether any of the boxes holds one.
    fn any(&mut self, texts: &[String]) -> bool {
        texts.iter().enumerate().fold(false, |any, (k, t)| self.holds(k, t) || any)
    }
}

impl Default for MarksDraft {
    fn default() -> Self {
        Self {
            hf: HeaderFooter::default(),
            wm: Watermark::default(),
            bg: Background::default(),
            range: PageRange::default(),
            replace: false,
            focused_box: 1,
            page_format: 0,
            date_format: 0,
            fit: true,
            use_file: false,
            file: None,
            file_page: 1,
            backdrops: BackdropCheck::default(),
            preview: None,
            bates: BatesSeen::default(),
            file_pdf: FilePdf::default(),
        }
    }
}

const PAGE_FORMATS: [&str; 5] = ["<<1>>", "<<1 of n>>", "<<1/n>>", "<<Page 1>>", "<<Page 1 of n>>"];
// New formats go last: `date_format` is an index into this list.
const DATE_FORMATS: [&str; 11] = [
    "<<m/d/yyyy>>",
    "<<mm/dd/yyyy>>",
    "<<d/m/yyyy>>",
    "<<yyyy-mm-dd>>",
    "<<m/d/yy>>",
    "<<mmmm d, yyyy>>",
    "<<yyyy/mm/dd>>",
    "<<yyyy/m/d>>",
    "<<dd.mm.yyyy>>",
    "<<d.m.yyyy>>",
    "<<dd.mm.yy>>",
];
const BOX_NAMES: [&str; 6] =
    ["Left Header Text", "Center Header Text", "Right Header Text", "Left Footer Text", "Center Footer Text", "Right Footer Text"];

/// The mark's colour is sRGB (written to the PDF as DeviceRGB), so it is edited as sRGB, not as
/// linear light.
fn color_button(ui: &mut egui::Ui, c: &mut [f64; 3]) {
    let mut srgb = rgb32(*c);
    if egui::color_picker::color_edit_button_srgba(ui, &mut srgb, egui::color_picker::Alpha::Opaque).changed() {
        *c = [srgb.r(), srgb.g(), srgb.b()].map(|v| f64::from(v) / 255.0);
    }
}

/// The page (displayed size `size`) with the marks laid out on it. `picture` is its thumbnail,
/// rendered off the UI thread like the pages panel's; until it arrives the page is a blank sheet.
/// `tint` multiplies the page, which is how a background behind its content looks.
fn preview(
    ui: &mut egui::Ui,
    t: &Tokens,
    size: (f64, f64),
    picture: Option<egui::TextureId>,
    tint: Color32,
    draw: impl FnOnce(&egui::Painter, Rect, f32),
) {
    let (w, h) = (size.0.max(1.0), size.1.max(1.0));
    let s = (f64::from(PREVIEW_SIDE) / w.max(h)) as f32;
    let (r, _) = ui.allocate_exact_size(vec2(210.0, 210.0), egui::Sense::hover());
    let page = Rect::from_center_size(r.center(), vec2(w as f32 * s, h as f32 * s));
    let painter = ui.painter_at(r);
    match picture {
        Some(tex) => {
            painter.image(tex, page, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), tint);
        }
        None => {
            painter.rect_filled(page, CornerRadius::ZERO, tint);
        }
    }
    painter.rect_stroke(page, CornerRadius::ZERO, Stroke::new(1.0, t.border), egui::StrokeKind::Outside);
    draw(&painter, page, s);
}

/// How the preview writes a header or footer box: its tokens without their brackets, as a page
/// shows them, except in a box OK refuses (a Bates number token), which is written as typed, so
/// it doesn't look as if it would be applied.
fn preview_text(text: &str, refused: bool) -> String {
    if refused { text.to_owned() } else { text.replace("<<", "").replace(">>", "") }
}

fn rgb32(c: [f64; 3]) -> Color32 {
    let b = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgb(b(c[0]), b(c[1]), b(c[2]))
}

/// The tint of a page over a background of `color` at `opacity`: the colour shows where the page
/// is white and the content stays on top. A non-finite opacity is opaque, as the engine has it.
fn behind(color: [f64; 3], opacity: f64) -> Color32 {
    let a = if opacity.is_finite() { opacity.clamp(0.0, 1.0) } else { 1.0 };
    rgb32(color.map(|c| 1.0 - a * (1.0 - c)))
}

/// The preview's tint for a background colour on a page whose own backdrop is `found` (`None`
/// when it has none, or the check hasn't reached it): no colour where the page will still hide
/// the background after OK, because a picture covers it (a scan) or it keeps its white backdrop
/// with Replace unticked.
fn background_tint(d: &MarksDraft, found: Option<Backdrop>) -> Color32 {
    let hidden = match found {
        Some(Backdrop::Image) => true,
        Some(Backdrop::Fill) => !d.bg.replace_backdrop,
        None => false,
    };
    if hidden { Color32::WHITE } else { behind(d.bg.color, d.bg.opacity) }
}

/// In Update, the pages previewed without the marks the dialog replaces. Their thumbnails still
/// have them, so the new marks would be drawn over the old ones, and a new background colour
/// would tint the old one. The document without them is made once per dialog (it costs about a
/// save). The page shown is drawn from it straight away, at the preview's small size, so neither
/// a blank sheet nor the old marks show while it renders; the pages a step goes to next render
/// ahead, off the UI thread, so stepping rarely
/// waits.
#[derive(Default)]
pub(crate) struct UnmarkedPage {
    /// The document, its edit generation and the kind of mark taken away.
    key: Option<(pdfcraft_engine::DocId, u64, MarkKind)>,
    pages: Option<pdfcraft_engine::UnmarkedPages>,
    /// Renders the pages next to the one shown, ahead.
    renderer: Option<pdfcraft_render::RenderPool>,
    /// The pages rendered, with the scale (×1000) they were rendered at: the page shown and the
    /// pages next to it.
    textures: HashMap<usize, (u64, egui::TextureHandle)>,
    /// Pages that failed to render when shown, so they aren't tried every frame: their
    /// thumbnails show instead, the other pages still don't.
    failed: HashSet<usize>,
    /// The pages asked of the renderer ahead, and not back yet. Nothing waits for them: a step
    /// is a frame, which takes what has come back first and draws the rest itself.
    ahead: Vec<(usize, u64)>,
    /// Pages (at a scale) that came back from rendering ahead with an error, not asked ahead
    /// again: the error needn't be the page's, so drawing it when shown still decides.
    not_ahead: HashSet<(usize, u64)>,
}

impl UnmarkedPage {
    /// The picture to preview `page` on in place of its thumbnail, or `None` for the thumbnail:
    /// not Update, no marks of `kind` in the document, the pages can't be prepared, or `page`
    /// fails to render and was never drawn (a picture of it at another scale is shown rather than
    /// the old marks). `near` are the pages a step goes to from it, rendered ahead.
    fn picture(
        &mut self,
        ctx: &egui::Context,
        (doc, id): (&pdfcraft_engine::Document, pdfcraft_engine::DocId),
        page: usize,
        near: &[usize],
        kind: MarkKind,
        replace: bool,
    ) -> Option<egui::TextureId> {
        let key = replace.then(|| (id, doc.edit_generation(), kind));
        if self.key != key {
            *self = Self { key, ..Default::default() };
            if replace {
                self.pages = doc.without_marks(kind).ok().flatten();
                self.renderer = self.pages.as_ref().map(|p| p.renderer());
            }
        }
        self.pages.as_ref()?;
        let near = if self.renderer.is_some() { near } else { &[][..] };
        // At the preview's size in pixels.
        let scale = |page: usize| {
            let p = doc.info.pages.get(page)?;
            let s = PREVIEW_SIDE * ctx.pixels_per_point() / p.width.max(p.height).max(1.0);
            Some((s, (s * 1000.0) as u64))
        };
        let load = |ctx: &egui::Context, out: pdfcraft_render::RenderedPage| {
            let image = crate::canvas::texture_image([out.width as usize, out.height as usize], out.rgba);
            ctx.load_texture("marks-preview-unmarked", image, egui::TextureOptions::LINEAR)
        };
        while let Some(out) = self.renderer.as_ref().and_then(|r| r.try_recv()) {
            let at = (out.request.page, out.request.tag);
            self.ahead.retain(|a| *a != at);
            // An error rendering ahead needn't be the page's (the pool retires its parser, a
            // request is cancelled): the page is drawn here when it is shown, and that decides.
            // It isn't asked ahead again, so a page that always fails isn't rendered every frame.
            if out.error.is_none() {
                self.textures.insert(at.0, (at.1, load(ctx, out)));
            } else {
                self.not_ahead.insert(at);
            }
        }
        let (s, tag) = scale(page)?;
        if !self.failed.contains(&page)
            && self.textures.get(&page).is_none_or(|(t, _)| *t != tag)
            && let Some(pages) = self.pages.as_mut()
        {
            match pages.render_page(page, s) {
                Ok(out) => {
                    self.textures.insert(page, (tag, load(ctx, out)));
                }
                Err(_) => {
                    self.failed.insert(page);
                }
            }
        }
        // Ahead: the pages a step goes to, not rendered yet at their scale.
        let wanted: Vec<(usize, u64)> = near
            .iter()
            .filter(|p| !self.failed.contains(p))
            .filter_map(|&p| scale(p).map(|(_, t)| (p, t)))
            .filter(|at| !self.not_ahead.contains(at))
            .filter(|(p, t)| self.textures.get(p).is_none_or(|(have, _)| have != t))
            .collect();
        if let Some(renderer) = self.renderer.as_ref()
            && !wanted.is_empty()
            && wanted != self.ahead
        {
            let requests = wanted
                .iter()
                .filter_map(|&(p, _)| scale(p).map(|(s, tag)| pdfcraft_render::RenderRequest { page: p, scale: s, tag, ..Default::default() }));
            renderer.set_queue(requests.collect());
            self.ahead = wanted;
        }
        self.textures.retain(|p, _| *p == page || near.contains(p));
        // A picture rendered at another scale beats the thumbnail with the old marks.
        self.textures.get(&page).map(|(_, t)| t.id())
    }
}

/// The page (0-based) the preview shows: the current one when the range selects it, otherwise the
/// first page the range selects (the current one again when it selects none).
fn preview_page(range: &PageRange, current: usize, count: usize) -> usize {
    let pages = range.pages(count);
    if pages.contains(&current) { current } else { pages.first().copied().unwrap_or(current) }
}

/// [`preview_page`] for the page stepped to (`stepped`), or the current page if none. A page
/// stepped to that the range leaves out is replaced by the page shown, so widening the range again
/// keeps that page rather than jumping back.
fn shown_preview(range: &PageRange, stepped: &mut Option<usize>, current: usize, count: usize) -> usize {
    let shown = preview_page(range, stepped.unwrap_or(current), count);
    if stepped.is_some() {
        *stepped = Some(shown);
    }
    shown
}

/// The page the preview steps to from `shown`: the range's next page after it (`forward`) or the
/// last one before it, or `None` at either end.
fn step_preview(range: &PageRange, shown: usize, count: usize, forward: bool) -> Option<usize> {
    let pages = range.pages(count);
    if forward { pages.into_iter().find(|&p| p > shown) } else { pages.into_iter().rev().find(|&p| p < shown) }
}

/// The dialog for `kind`; returns (apply, cancel).
pub(crate) fn body(ui: &mut egui::Ui, app: &mut PdfCraftApp, t: &Tokens, kind: MarkKind) -> (bool, bool) {
    // A chosen file whose check found a removed image, or that couldn't be checked, is let go,
    // saying so. Header and footer have no file source: nothing about a file is said there.
    let notice = if kind == MarkKind::HeaderFooter { None } else { app.marks_draft.begin_frame(ui.ctx()) };
    match notice {
        Some(FileNotice::Refused(name)) => app.notify_removed_mark_source(&name),
        Some(FileNotice::Unchecked) => app.notify(unchecked_notice().to_owned()),
        None => {}
    }
    let Some((i, id)) = app.active_ids() else { return (false, true) };
    let current = app.views[i].current;
    let Some(doc) = app.session.get(id) else { return (false, true) };
    let count = doc.info.pages.len();
    let units = app.units;
    let d = &mut app.marks_draft;
    let mut browse = false;
    let verb = if d.replace { tl!("Update") } else { tl!("Add") };
    let title = match kind {
        MarkKind::HeaderFooter => crate::i18n::fmt(tl!("{verb} Header and Footer"), &[("verb", verb)]),
        MarkKind::Watermark => crate::i18n::fmt(tl!("{verb} Watermark"), &[("verb", verb)]),
        MarkKind::Background => crate::i18n::fmt(tl!("{verb} Background"), &[("verb", verb)]),
        // Printer marks have a dialog of their own (printer_marks_ui); this one is never opened for them.
    };
    ui.label(egui::RichText::new(title).font(theme::semibold(18.0)));
    ui.add_space(8.0);
    match kind {
        MarkKind::HeaderFooter => {
            ui.horizontal(|ui| {
                // The standard faces a header can be drawn in (#3754).
                ui.label(tl!("Font:"));
                craft_ui::ComboBox::from_id_salt("hf-font").selected_text(d.hf.font.label()).width(100.0).show_ui(ui, |ui| {
                    for f in [FontFamily::Helvetica, FontFamily::Times, FontFamily::Courier] {
                        ui.selectable_value(&mut d.hf.font, f, f.label());
                    }
                });
                ui.label(tl!("Size"));
                ui.add(egui::DragValue::new(&mut d.hf.font_size).range(4.0..=72.0).speed(0.5));
                ui.add(widgets::checkbox(&mut d.hf.underline, tl!("Underline")));
                color_button(ui, &mut d.hf.color);
                ui.add_space(16.0);
                ui.label(format!("{} ({})", tl!("Margins"), units.label()));
                let per = units.per_point();
                for (label, k) in [(tl!("Top"), 0), (tl!("Bottom"), 1), (tl!("Left"), 2), (tl!("Right"), 3)] {
                    ui.label(label);
                    let mut v = d.hf.margins[k] * per;
                    // Up to 10 inches, whatever the unit.
                    let max = 720.0 * per;
                    if ui.add(egui::DragValue::new(&mut v).range(0.0..=max).speed(units.speed()).max_decimals(units.decimals())).changed() {
                        d.hf.margins[k] = v / per;
                    }
                }
            });
            ui.add_space(8.0);
            egui::Grid::new("hf-boxes").num_columns(3).spacing([10.0, 4.0]).show(ui, |ui| {
                for row in 0..2 {
                    for col in 0..3 {
                        ui.label(egui::RichText::new(tl!(BOX_NAMES[row * 3 + col])).small());
                    }
                    ui.end_row();
                    for col in 0..3 {
                        let k = row * 3 + col;
                        let r = ui.add_sized([220.0, 40.0], crate::widgets::block(&mut d.hf.text[k]).desired_rows(2).id_salt(("hf-box", k)));
                        if r.gained_focus() || r.has_focus() {
                            d.focused_box = k;
                        }
                    }
                    ui.end_row();
                    // A Bates number token, which applying refuses (mPDF removed Bates numbering),
                    // is refused here, under its own box, and OK waits until it is gone.
                    let bates: Vec<bool> = (0..3).map(|col| d.bates.holds(row * 3 + col, &d.hf.text[row * 3 + col])).collect();
                    if bates.contains(&true) {
                        for has in bates {
                            if has {
                                ui.scope(|ui| {
                                    ui.set_max_width(220.0);
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(tl!(pdfcraft_engine::BATES_REMOVED)).small().color(crate::content_ui::UNDRAWABLE),
                                        )
                                        .wrap(),
                                    );
                                });
                            } else {
                                ui.label("");
                            }
                        }
                        ui.end_row();
                    }
                }
            });
            ui.horizontal(|ui| {
                craft_ui::ComboBox::from_id_salt("hf-page-format").selected_text(PAGE_FORMATS[d.page_format].trim_matches(['<', '>'])).show_ui(
                    ui,
                    |ui| {
                        for (k, f) in PAGE_FORMATS.iter().enumerate() {
                            ui.selectable_value(&mut d.page_format, k, f.trim_matches(['<', '>']));
                        }
                    },
                );
                if ui.button(tl!("Insert Page Number")).clicked() {
                    d.hf.text[d.focused_box].push_str(PAGE_FORMATS[d.page_format]);
                }
                ui.add_space(12.0);
                craft_ui::ComboBox::from_id_salt("hf-date-format").selected_text(DATE_FORMATS[d.date_format].trim_matches(['<', '>'])).show_ui(
                    ui,
                    |ui| {
                        for (k, f) in DATE_FORMATS.iter().enumerate() {
                            ui.selectable_value(&mut d.date_format, k, f.trim_matches(['<', '>']));
                        }
                    },
                );
                if ui.button(tl!("Insert Date")).clicked() {
                    d.hf.text[d.focused_box].push_str(DATE_FORMATS[d.date_format]);
                }
                ui.add_space(12.0);
                ui.label(tl!("Start page number"));
                ui.add(egui::DragValue::new(&mut d.hf.start_number).range(1..=999_999));
            });
            ui.add(widgets::checkbox(&mut d.hf.shrink, tl!("Shrink the page content to make room for the header and footer")));
        }
        MarkKind::Watermark => {
            ui.horizontal(|ui| {
                ui.label(tl!("Source"));
                widgets::radio_value(ui, &mut d.use_file, false, tl!("Text"));
                widgets::radio_value(ui, &mut d.use_file, true, tl!("File"));
            });
            if d.use_file {
                browse |= file_source(ui, d, MarkKind::Watermark);
            }
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.add_enabled_ui(!d.use_file, |ui| {
                        ui.label(tl!("Text"));
                        ui.add(
                            crate::widgets::block(&mut d.wm.text)
                                .desired_rows(2)
                                .desired_width(320.0)
                                .hint_text(tl!("CONFIDENTIAL"))
                                .id_salt("wm-text"),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(!d.use_file, |ui| ui.add(widgets::checkbox(&mut d.fit, tl!("Fit to page"))));
                        ui.add_enabled_ui(!d.fit, |ui| {
                            ui.label(tl!("Size"));
                            if d.wm.font_size == 0.0 {
                                d.wm.font_size = 72.0;
                            }
                            ui.add(egui::DragValue::new(&mut d.wm.font_size).range(6.0..=300.0));
                        });
                        color_button(ui, &mut d.wm.color);
                    });
                    ui.horizontal(|ui| {
                        ui.label(tl!("Rotation"));
                        for r in [-45.0, 0.0, 45.0] {
                            widgets::radio_value(ui, &mut d.wm.rotation, r, if r == 0.0 { tl!("None").to_string() } else { format!("{r}°") });
                        }
                        ui.add(egui::DragValue::new(&mut d.wm.rotation).range(-180.0..=180.0).suffix("°"));
                    });
                    ui.horizontal(|ui| {
                        ui.label(tl!("Opacity"));
                        let mut pct = d.wm.opacity * 100.0;
                        if ui.add(egui::Slider::new(&mut pct, 0.0..=100.0).suffix("%")).changed() {
                            d.wm.opacity = pct / 100.0;
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(tl!("Location"));
                        widgets::radio_value(ui, &mut d.wm.behind, true, tl!("Appear behind page"));
                        widgets::radio_value(ui, &mut d.wm.behind, false, tl!("Appear on top of page"));
                    });
                    ui.horizontal(|ui| {
                        ui.label(tl!("Offset from centre"));
                        ui.label(tl!("Horizontal"));
                        ui.add(egui::DragValue::new(&mut d.wm.offset[0]).range(-MAX_OFFSET..=MAX_OFFSET).suffix(" pt"));
                        ui.label(tl!("Vertical"));
                        ui.add(egui::DragValue::new(&mut d.wm.offset[1]).range(-MAX_OFFSET..=MAX_OFFSET).suffix(" pt"));
                    });
                });
            });
        }
        MarkKind::Background => {
            ui.horizontal(|ui| {
                widgets::radio_value(ui, &mut d.use_file, false, tl!("From colour"));
                ui.add_enabled_ui(!d.use_file, |ui| color_button(ui, &mut d.bg.color));
                ui.add_space(12.0);
                widgets::radio_value(ui, &mut d.use_file, true, tl!("File"));
            });
            if d.use_file {
                browse |= file_source(ui, d, MarkKind::Background);
            }
            ui.horizontal(|ui| {
                ui.label(tl!("Opacity"));
                let mut pct = d.bg.opacity * 100.0;
                if ui.add(egui::Slider::new(&mut pct, 0.0..=100.0).suffix("%")).changed() {
                    d.bg.opacity = pct / 100.0;
                }
            });
            if let Some(doc) = app.session.get(id) {
                backdrop_options(ui, t, d, doc, count);
            }
        }
    }
    ui.add_space(8.0);
    ui.label(egui::RichText::new(tl!("Page Range Options")).font(theme::semibold(12.5)));
    d.range.ui(ui, count);
    ui.add_space(8.0);
    // The preview: the current page (or the page stepped to), or the first one the range selects
    // if it leaves that out, drawn from its thumbnail at its displayed size (after /Rotate), the
    // frame the engine lays the marks out in. Update draws it without the marks it replaces.
    let target = shown_preview(&d.range, &mut d.preview, current, count);
    let page = doc.info.pages.get(target).map(|p| (p.width as f64, p.height as f64)).unwrap_or((612.0, 792.0));
    let near: Vec<usize> = [false, true].into_iter().filter_map(|forward| step_preview(&d.range, target, count, forward)).collect();
    let unmarked = app.unmarked_page.picture(ui.ctx(), (doc, id), target, &near, kind, d.replace);
    let picture = unmarked.or_else(|| {
        app.views.get_mut(i).and_then(|view| {
            view.need_thumbnail(target, true);
            view.thumb_id(target)
        })
    });
    let tint =
        if kind == MarkKind::Background && !d.use_file { background_tint(d, d.backdrops.found(doc, target).flatten()) } else { Color32::WHITE };
    let hf = d.hf.clone();
    let refused: [bool; 6] = std::array::from_fn(|k| d.hf.text.get(k).is_some_and(|text| d.bates.holds(k, text)));
    let size_h = page.1.max(1.0);
    let (wm, fit) = (d.wm.clone(), d.fit);
    let file_name = d.use_file.then(|| d.file.as_ref().map(|f| f.0.clone())).flatten();
    ui.horizontal(|ui| {
        preview(ui, t, page, picture, tint, |p, r, s| match kind {
            MarkKind::HeaderFooter => {
                if hf.shrink {
                    // The band the page content shrinks into, centred across.
                    let (top, bottom) = hf.bands();
                    let k = ((size_h - top - bottom) / size_h).clamp(0.0, 1.0) as f32;
                    let band = Rect::from_min_max(pos2(r.left(), r.top() + top as f32 * s), pos2(r.right(), r.bottom() - bottom as f32 * s));
                    let content = Rect::from_center_size(band.center(), vec2(r.width() * k, band.height().max(0.0)));
                    p.rect_filled(content, CornerRadius::ZERO, Color32::from_gray(232));
                }
                for (k, text) in hf.text.iter().enumerate() {
                    if text.trim().is_empty() {
                        continue;
                    }
                    let shown = preview_text(text, refused.get(k).copied().unwrap_or(false));
                    let y = if k < 3 { r.top() + hf.margins[0] as f32 * s } else { r.bottom() - hf.margins[1] as f32 * s };
                    let (x, align) = match k % 3 {
                        0 => (r.left() + hf.margins[2] as f32 * s, egui::Align2::LEFT_CENTER),
                        1 => (r.center().x, egui::Align2::CENTER_CENTER),
                        _ => (r.right() - hf.margins[3] as f32 * s, egui::Align2::RIGHT_CENTER),
                    };
                    // Courier previews in the monospaced UI face, the others proportional.
                    let size = (hf.font_size as f32 * s).max(5.0);
                    let font = if hf.font == FontFamily::Courier { egui::FontId::monospace(size) } else { egui::FontId::proportional(size) };
                    p.text(pos2(x, y), align, shown, font, rgb32(hf.color));
                }
            }
            MarkKind::Watermark if file_name.is_some() => {
                let side = r.width().min(r.height()) * wm.scale as f32;
                let centre = r.center() + vec2(wm.offset[0] as f32 * s, -wm.offset[1] as f32 * s);
                p.rect_stroke(
                    Rect::from_center_size(centre, vec2(side, side)),
                    CornerRadius::ZERO,
                    egui::Stroke::new(1.0, Color32::GRAY),
                    egui::StrokeKind::Inside,
                );
                p.text(centre, egui::Align2::CENTER_CENTER, file_name.clone().unwrap_or_default(), egui::FontId::proportional(10.0), Color32::GRAY);
            }
            MarkKind::Watermark => {
                let text = if wm.text.trim().is_empty() { tl!("CONFIDENTIAL") } else { wm.text.trim() };
                let size = if fit {
                    (r.width().hypot(r.height()) * 0.5 / (text.len().max(1) as f32 * 0.55)).clamp(6.0, 80.0)
                } else {
                    (wm.font_size as f32 * s).max(5.0)
                };
                let galley = p.layout_no_wrap(text.to_string(), egui::FontId::proportional(size), rgb32(wm.color).gamma_multiply(wm.opacity as f32));
                let angle = -(wm.rotation as f32).to_radians();
                let half = galley.size() / 2.0;
                let (sn, cs) = angle.sin_cos();
                let offset = vec2(half.x * cs - half.y * sn, half.x * sn + half.y * cs);
                let centre = r.center() + vec2(wm.offset[0] as f32 * s, -wm.offset[1] as f32 * s);
                p.add(egui::epaint::TextShape::new(centre - offset, galley, Color32::BLACK).with_angle(angle));
            }
            MarkKind::Background if file_name.is_some() => {
                p.rect_stroke(r.shrink(6.0), CornerRadius::ZERO, egui::Stroke::new(1.0, Color32::GRAY), egui::StrokeKind::Inside);
                p.text(
                    r.center(),
                    egui::Align2::CENTER_CENTER,
                    file_name.clone().unwrap_or_default(),
                    egui::FontId::proportional(10.0),
                    Color32::GRAY,
                );
            }
            // A colour is the page's tint.
            MarkKind::Background => {}
        });
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                // Steps through the pages the range selects.
                let (back, next) = (step_preview(&d.range, target, count, false), step_preview(&d.range, target, count, true));
                if ui.add_enabled_ui(back.is_some(), |ui| icons::button(ui, "chevron-left", 22.0, false, tl!("Previous page"))).inner.clicked() {
                    d.preview = back.or(d.preview);
                }
                ui.label(
                    egui::RichText::new(crate::i18n::fmt(
                        tl!("Preview: page {p} of {n}"),
                        &[("p", &(target + 1).to_string()), ("n", &count.to_string())],
                    ))
                    .small()
                    .color(t.text_faint),
                );
                if ui.add_enabled_ui(next.is_some(), |ui| icons::button(ui, "chevron-right", 22.0, false, tl!("Next page"))).inner.clicked() {
                    d.preview = next.or(d.preview);
                }
            });
            let n = d.range.pages(count).len();
            let applies =
                if n == 1 { tl!("Applies to 1 page").to_string() } else { crate::i18n::fmt(tl!("Applies to {n} pages"), &[("n", &n.to_string())]) };
            ui.label(egui::RichText::new(applies).small().color(t.text_faint));
            if d.replace {
                ui.label(egui::RichText::new(tl!("Replaces the existing one on those pages.")).small().color(t.text_faint));
            }
        });
    });
    // Text the standard fonts can't draw is refused on apply (#125), so it's refused here, with the
    // preview (drawn in the interface font, which can draw it) no longer the only answer (#2013).
    let undrawable = undrawable(kind, d);
    // A file source is checked off the UI thread, and a PDF's page once its pages are counted; OK
    // waits until then.
    let page_problem = kind != MarkKind::HeaderFooter && d.use_file && (d.checking_file() || d.file_page_problem().is_some());
    if let Some(c) = undrawable {
        ui.add_space(6.0);
        ui.label(egui::RichText::new(crate::content_ui::undrawable_message(c)).small().color(crate::content_ui::UNDRAWABLE));
    }
    ui.add_space(10.0);
    let (mut apply, mut cancel) = (false, false);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        let ready = undrawable.is_none()
            && !page_problem
            && (kind != MarkKind::HeaderFooter || !d.bates.any(&d.hf.text))
            && match kind {
                MarkKind::HeaderFooter => d.hf.text.iter().any(|x| !x.trim().is_empty()),
                MarkKind::Watermark => {
                    if d.use_file {
                        d.file.is_some()
                    } else {
                        !d.wm.text.trim().is_empty()
                    }
                }
                MarkKind::Background => !d.use_file || d.file.is_some(),
            }
            && !d.range.pages(count).is_empty();
        if ui.add_enabled_ui(ready, |ui| widgets::pill_button(ui, tl!("OK"), true)).inner.clicked() {
            apply = true;
        }
        if widgets::pill_button(ui, tl!("Cancel"), false).clicked() {
            cancel = true;
        }
    });
    // Browse…: the picker answers on a later frame, into the draft.
    if browse {
        let dialog = rfd::AsyncFileDialog::new().add_filter(tl!("PDF or image"), &["pdf", "png", "jpg", "jpeg", "tif", "tiff", "bmp"]);
        let epoch = app.dialog_epoch();
        app.ask_one(crate::pickers::Ask::File(dialog), None, move |app, p| {
            // Only into the dialog that asked: not one closed meanwhile, or opened again since.
            if app.dialog_epoch() != epoch {
                return;
            }
            let file =
                std::fs::read(&p).ok().map(|b| (p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), std::sync::Arc::new(b)));
            if !app.marks_draft.choose_file(file) {
                app.notify(unchecked_notice().to_owned());
            }
        });
    }
    (apply, cancel)
}

/// The first character of the dialog's text that applying would refuse (the standard fonts can't
/// draw it), as the engine decides it. Pictures draw no text.
fn undrawable(kind: MarkKind, d: &MarksDraft) -> Option<char> {
    match kind {
        MarkKind::HeaderFooter => d.hf.first_undrawable(),
        MarkKind::Watermark if !d.use_file => d.wm.first_undrawable(),
        MarkKind::Watermark | MarkKind::Background => None,
    }
}

fn mark_file(d: &MarksDraft) -> Option<pdfcraft_engine::MarkFile> {
    let (name, bytes) = d.file.clone().filter(|_| d.use_file)?;
    Some(pdfcraft_engine::MarkFile { name, bytes, page: d.file_page.max(1) - 1 })
}

/// Source ▸ File: Browse…, the page of a PDF, and the size relative to the page. Returns true
/// when Browse… was clicked (the caller shows the picker once it no longer borrows the draft).
fn file_source(ui: &mut egui::Ui, d: &mut MarksDraft, kind: MarkKind) -> bool {
    let mut browse = false;
    ui.horizontal(|ui| {
        if ui.button(tl!("Browse…")).clicked() {
            browse = true;
        }
        ui.label(d.file.as_ref().map(|f| f.0.clone()).unwrap_or_else(|| tl!("No file chosen").to_string()));
        if d.checking_file() {
            ui.label(egui::RichText::new(tl!("Checking…")).small());
            // File may have been chosen as the source only in this frame: the next one checks a
            // file kept unchecked, or says a refusal held for it.
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
        }
        // A PDF without pages has none to choose: that is said below.
        if d.file_is_pdf() && d.file_pages() != Some(0) {
            // The pages the PDF has, when it can be read; a page it lacks is said below.
            let pages = d.file_pages();
            ui.label(tl!("Page number"));
            ui.add(egui::DragValue::new(&mut d.file_page).range(1..=pages.unwrap_or(9999).max(1)).clamp_existing_to_range(false));
            if let Some(pages) = pages {
                ui.label(crate::i18n::fmt(tl!("of {count}"), &[("count", &pages.to_string())]));
            }
        }
    });
    if let Some(problem) = d.file_page_problem() {
        ui.label(egui::RichText::new(problem).small().color(crate::content_ui::UNDRAWABLE));
    }
    ui.horizontal(|ui| {
        ui.label(tl!("Scale relative to target page"));
        let scale = if kind == MarkKind::Background { &mut d.bg.scale } else { &mut d.wm.scale };
        let mut pct = *scale * 100.0;
        if ui.add(egui::Slider::new(&mut pct, 5.0..=100.0).suffix("%")).changed() {
            *scale = pct / 100.0;
        }
    });
    browse
}

/// Pages that paint their own backdrop would hide the background: offer to replace a white one,
/// and say where a picture (a scan) will still hide it.
fn backdrop_options(ui: &mut egui::Ui, t: &Tokens, d: &mut MarksDraft, doc: &pdfcraft_engine::Document, count: usize) {
    let n = d.backdrops.update(doc, &d.range.pages(count));
    if n.pending > 0 {
        ui.label(egui::RichText::new(tl!("Checking pages…")).small().color(t.text_faint));
        ui.ctx().request_repaint();
    }
    if !n.fills.is_empty() {
        ui.add_space(4.0);
        let label = pages_phrase(
            &n.fills,
            tl!("Page {pages} paints its own white backdrop, which would hide the background. Replace it"),
            tl!("Pages {pages} paint their own white backdrop, which would hide the background. Replace it"),
        );
        ui.add(widgets::checkbox(&mut d.bg.replace_backdrop, &label));
        ui.label(egui::RichText::new(tl!("Removing the background puts the page's own backdrop back.")).small().color(t.text_faint));
    }
    if !n.images.is_empty() {
        ui.add_space(4.0);
        let text = pages_phrase(
            &n.images,
            tl!("A picture covers page {pages} (a scan?), so the background won't show there."),
            tl!("Pictures cover pages {pages} (scans?), so the background won't show there."),
        );
        ui.label(egui::RichText::new(text).small().color(crate::content_ui::UNDRAWABLE));
    }
}

/// The edit the dialog's OK makes.
pub fn edit(d: &MarksDraft, kind: MarkKind, count: usize) -> Edit {
    let pages = d.range.pages(count);
    match kind {
        MarkKind::HeaderFooter => Edit::AddHeaderFooter { pages, settings: d.hf.clone(), replace: d.replace },
        MarkKind::Watermark => {
            let mut wm = d.wm.clone();
            if d.fit {
                wm.font_size = 0.0;
            }
            Edit::AddWatermark { pages, settings: wm, replace: d.replace, file: mark_file(d) }
        }
        MarkKind::Background => Edit::AddBackground { pages, settings: d.bg.clone(), replace: d.replace, file: mark_file(d) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #5213: a mark's colour is sRGB (written as DeviceRGB), so the button shows it as is and
    /// an untouched button leaves it alone.
    #[test]
    fn colour_button_shows_the_colour_it_applies() {
        let ctx = egui::Context::default();
        let mut c = [0.5, 0.5, 0.5];
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| color_button(ui, &mut c));
        out.textures_delta.clear();
        fn fills(s: &egui::Shape, out: &mut Vec<Color32>) {
            match s {
                egui::Shape::Rect(r) => out.push(r.fill),
                egui::Shape::Vec(v) => v.iter().for_each(|s| fills(s, out)),
                _ => {}
            }
        }
        let mut painted = Vec::new();
        out.shapes.iter().for_each(|s| fills(&s.shape, &mut painted));
        let fills = painted;
        let grey = Color32::from_rgb(188, 188, 188);
        assert!(!fills.contains(&grey), "swatch painted as if the colour were linear: {fills:?}");
        assert!(fills.contains(&rgb32(c)), "swatch {:?} not among {fills:?}", rgb32(c));
        assert_eq!(c, [0.5, 0.5, 0.5]);
    }

    #[test]
    fn text_applying_would_refuse_is_caught_in_the_dialog() {
        let mut d = MarksDraft::default();
        d.hf.text[5] = "Страница <<1>> из <<n>> / Page <<1>> of <<n>>".into();
        assert_eq!(undrawable(MarkKind::HeaderFooter, &d), Some('С'), "#2013: refused before OK, not after");
        d.hf.text[5] = "Page <<1>> of <<n>> — café".into();
        assert_eq!(undrawable(MarkKind::HeaderFooter, &d), None);
        d.wm.text = "ΑΠΟΡΡΗΤΟ".into();
        assert_eq!(undrawable(MarkKind::Watermark, &d), Some('Α'));
        d.use_file = true;
        assert_eq!(undrawable(MarkKind::Watermark, &d), None, "a picture watermark draws no text");
        assert_eq!(undrawable(MarkKind::Background, &d), None);
    }

    /// Browse… keeps nothing of the file it replaces when the new one can't be read or is a
    /// removed image: no file, and no buffer held for the old one's check. A refused file shows
    /// its name while it is checked, and is let go, named for the notice, once the check is in.
    #[test]
    fn a_refused_or_unreadable_file_keeps_nothing_of_the_previous_one() {
        let pdf = pdfcraft_engine::Session::new().create_blank(200.0, 100.0, 2).unwrap();
        let gif = std::sync::Arc::new(b"GIF89a\x01\x00\x01\x00".to_vec());
        for replacement in [None, Some(("logo.gif".to_string(), gif))] {
            let mut d = MarksDraft { use_file: true, ..MarksDraft::default() };
            assert!(d.choose_file(Some(("letterhead.pdf".into(), pdf.clone()))));
            assert_eq!(checked(&mut d), None);
            assert!(d.file_is_pdf() && d.file_pdf.current.is_some());
            let refused = replacement.as_ref().map(|r| r.0.clone());
            d.choose_file(replacement);
            if refused.is_some() {
                assert_eq!(d.file.as_ref().map(|f| f.0.clone()), refused, "named at once, while it is checked");
            }
            assert_eq!(checked(&mut d), refused);
            assert!(d.file.is_none() && d.file_pdf.current.is_none(), "nothing of the letterhead is kept");
            assert_eq!(std::sync::Arc::strong_count(&pdf), 1, "its buffer is let go");
        }
    }

    /// Steps the draft as frames of the dialog would until its file is checked, and returns the
    /// name of a file the check refused.
    fn checked(d: &mut MarksDraft) -> Option<String> {
        for _ in 0..1000 {
            match d.poll_file() {
                Some(FileNotice::Refused(name)) => return Some(name),
                Some(FileNotice::Unchecked) => panic!("the file couldn't be checked"),
                None => {}
            }
            if !d.checking_file() {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the file was never checked");
    }

    /// The check runs off the UI thread and belongs to the file it was asked for: a file chosen
    /// while the one before is still checked gets its own answer, never the older one's, and
    /// until it is in, no page is offered or refused and OK waits.
    #[test]
    fn a_check_for_an_earlier_file_is_not_used() {
        let blank = |n| pdfcraft_engine::Session::new().create_blank(200.0, 100.0, n).unwrap();
        let mut d = MarksDraft { use_file: true, file_page: 4, ..MarksDraft::default() };
        d.choose_file(Some(("three.pdf".into(), blank(3))));
        d.choose_file(Some(("five.pdf".into(), blank(5))));
        if d.checking_file() {
            assert!(!d.file_is_pdf() && d.file_pages().is_none(), "nothing is known until the check is in");
            assert_eq!(d.file_page_problem(), None, "nothing is refused before the count is known");
        }
        assert_eq!(checked(&mut d), None);
        // Give the first file's answer time to arrive too: it goes nowhere.
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(d.file_pages(), Some(5));
        assert_eq!(d.file_page_problem(), None, "page 4 is one of five.pdf's");
        // A file refused after a PDF was chosen: the PDF's answer can't stand in for it.
        let mut gif = MarksDraft { use_file: true, ..MarksDraft::default() };
        gif.choose_file(Some(("three.pdf".into(), blank(3))));
        gif.choose_file(Some(("logo.gif".into(), std::sync::Arc::new(b"GIF89a\x01\x00\x01\x00".to_vec()))));
        assert_eq!(checked(&mut gif).as_deref(), Some("logo.gif"));
        // A copy of a draft still checking checks again rather than sharing the answer.
        let mut copy = d.clone();
        assert_eq!(checked(&mut copy), None);
        assert_eq!(copy.file_pages(), Some(5));
    }

    /// A check's answer is taken in only at the start of a frame: one arriving later in the
    /// frame changes nothing the frame draws (a refused file never lets OK through, even for a
    /// moment), the next frame is asked for while a check runs, and it shows the answer: the
    /// refusal, or a PDF's page chooser, with nothing else done.
    #[test]
    fn a_check_answered_mid_frame_waits_for_the_next_frame() {
        // A worker that answers when the test says: its answers are sent here, by hand.
        let pending = |name: &str, bytes: &[u8]| {
            let bytes = std::sync::Arc::new(bytes.to_vec());
            let (tx, answers) = std::sync::mpsc::channel();
            let checker = Checker { queue: std::sync::Arc::new(CheckQueue::default()), answers };
            let file_pdf = FilePdf { checker: Some(checker), generation: 1, current: Some((bytes.clone(), 1, Check::Running)), ..FilePdf::default() };
            let d = MarksDraft { use_file: true, file: Some((name.into(), bytes)), file_pdf, ..MarksDraft::default() };
            (d, tx)
        };
        let ctx = egui::Context::default();
        let frame = |d: &mut MarksDraft, answer: Option<(&std::sync::mpsc::Sender<(u64, Checked)>, Checked)>| {
            let mut seen = (None, false, false, false);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let refused = d.begin_frame(ui.ctx());
                if let Some((tx, found)) = answer {
                    tx.send((1, found)).unwrap();
                }
                seen = (refused, d.checking_file(), d.file_is_pdf(), ui.ctx().has_requested_repaint());
            });
            out.textures_delta.clear();
            seen
        };
        let (mut gif, tx) = pending("logo.gif", b"GIF89a");
        let (refused, waiting, _, repaint) = frame(&mut gif, Some((&tx, Checked::Refused)));
        assert_eq!(refused, None);
        assert!(waiting && repaint, "the answer that came mid-frame is for the next one, which is asked for");
        let (refused, waiting, ..) = frame(&mut gif, None);
        assert_eq!(refused, Some(FileNotice::Refused("logo.gif".into())));
        assert!(!waiting && gif.file.is_none(), "let go, so OK waits for a file");

        let (mut pdf, tx) = pending("source.pdf", b"%PDF-1.7");
        let (_, waiting, is_pdf, repaint) = frame(&mut pdf, Some((&tx, Checked::Pdf(Some(3)))));
        assert!(waiting && !is_pdf && repaint);
        let (refused, waiting, is_pdf, _) = frame(&mut pdf, None);
        assert_eq!(refused, None);
        assert!(!waiting && is_pdf, "the page chooser shows on the next frame");
        assert_eq!(pdf.file_pages(), Some(3));
    }

    thread_local! {
        /// Workers started on this thread ([`Checker::start`]).
        pub(super) static WORKERS_STARTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// Holds a worker's checks back until a test opens it, and records what it was given: the
    /// sizes of the files, in order, and the most checks running at once.
    struct Gate {
        /// What every check it holds back finds.
        answer: Checked,
        open: std::sync::Mutex<bool>,
        opened: std::sync::Condvar,
        ran: std::sync::Mutex<Vec<usize>>,
        running: std::sync::atomic::AtomicUsize,
        most: std::sync::atomic::AtomicUsize,
    }

    impl Gate {
        const fn new(answer: Checked) -> Gate {
            Gate {
                answer,
                open: std::sync::Mutex::new(false),
                opened: std::sync::Condvar::new(),
                ran: std::sync::Mutex::new(Vec::new()),
                running: std::sync::atomic::AtomicUsize::new(0),
                most: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn hold(&self, bytes: &std::sync::Arc<Vec<u8>>) -> Checked {
            use std::sync::atomic::Ordering::SeqCst;
            let now = self.running.fetch_add(1, SeqCst) + 1;
            self.most.fetch_max(now, SeqCst);
            self.ran.lock().unwrap().push(bytes.len());
            let mut open = self.open.lock().unwrap();
            while !*open {
                open = self.opened.wait(open).unwrap();
            }
            drop(open);
            self.running.fetch_sub(1, SeqCst);
            self.answer
        }

        fn release(&self) {
            *self.open.lock().unwrap() = true;
            self.opened.notify_all();
        }

        /// Waits until the worker has been given `n` files.
        fn wait_for(&self, n: usize) {
            for _ in 0..1000 {
                if self.ran.lock().unwrap().len() >= n {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("the worker was never given file {n}");
        }

        fn ran(&self) -> Vec<usize> {
            self.ran.lock().unwrap().clone()
        }
    }

    static QUICK: Gate = Gate::new(Checked::Image);
    static HIDDEN: Gate = Gate::new(Checked::Image);
    static KEPT: Gate = Gate::new(Checked::Image);
    static REOPENED: Gate = Gate::new(Checked::Image);
    static ESCAPED: Gate = Gate::new(Checked::Image);
    static LEFT: Gate = Gate::new(Checked::Refused);

    fn held_back(bytes: &std::sync::Arc<Vec<u8>>) -> Checked {
        QUICK.hold(bytes)
    }

    /// One worker checks a dialog's files, one at a time: of the files chosen while it is busy only
    /// the latest waits, so a quick run of choices holds at most the file being checked and the
    /// latest, an earlier waiting one is let go unchecked, and only the latest answer counts.
    #[test]
    fn a_quick_run_of_choices_holds_at_most_two_files() {
        let (a, b, c) = (std::sync::Arc::new(vec![0; 1]), std::sync::Arc::new(vec![0; 2]), std::sync::Arc::new(vec![0; 3]));
        let mut d = MarksDraft { use_file: true, file_pdf: FilePdf { check: held_back, ..FilePdf::default() }, ..MarksDraft::default() };
        assert!(d.choose_file(Some(("a.png".into(), a.clone()))));
        QUICK.wait_for(1);
        assert_eq!(QUICK.ran(), vec![1], "the worker is on a.png");
        assert!(d.choose_file(Some(("b.png".into(), b.clone()))));
        assert!(d.choose_file(Some(("c.png".into(), c.clone()))));
        assert_eq!(std::sync::Arc::strong_count(&b), 1, "b.png, which waited, is let go unchecked");
        assert_eq!(std::sync::Arc::strong_count(&a), 2, "a.png is held only by the worker checking it");
        QUICK.release();
        assert_eq!(checked(&mut d), None);
        assert_eq!(d.file.as_ref().map(|f| f.0.as_str()), Some("c.png"));
        assert_eq!(d.checked(), Some(Some(Checked::Image)), "c.png's answer, not a.png's");
        assert_eq!(QUICK.ran(), vec![1, 3], "b.png was never checked");
        drop(d);
        assert_eq!(std::sync::Arc::strong_count(&a), 1);
    }

    /// A file that can't be read, chosen while another waits for the worker, lets the waiting
    /// one go too, so the worker doesn't check a file nobody wants any more.
    #[test]
    fn an_unreadable_choice_lets_the_waiting_file_go() {
        // A worker that never takes a file: what waits for it stays in its slot.
        let (_tx, answers) = std::sync::mpsc::channel();
        let checker = Checker { queue: std::sync::Arc::new(CheckQueue::default()), answers };
        let mut d = MarksDraft { use_file: true, file_pdf: FilePdf { checker: Some(checker), ..FilePdf::default() }, ..MarksDraft::default() };
        let waiting = std::sync::Arc::new(b"%PDF-1.7".to_vec());
        assert!(d.choose_file(Some(("second.pdf".into(), waiting.clone()))));
        assert!(d.file_pdf.checker.as_ref().is_some_and(|c| c.queue.slot.lock().unwrap().waiting.is_some()));
        assert!(d.choose_file(None));
        assert!(d.file.is_none());
        assert!(d.file_pdf.checker.as_ref().is_some_and(|c| c.queue.slot.lock().unwrap().waiting.is_none()), "nothing waits");
        assert_eq!(std::sync::Arc::strong_count(&waiting), 1, "its bytes are let go");
    }

    /// Closing and opening the dialog again while a slow check runs keeps the one worker: the
    /// file is checked again after it, never by a second worker alongside, and only the answer
    /// for the latest opening counts.
    #[test]
    fn reopening_the_dialog_during_a_check_keeps_one_worker() {
        fn held(bytes: &std::sync::Arc<Vec<u8>>) -> Checked {
            REOPENED.hold(bytes)
        }
        WORKERS_STARTED.with(|n| n.set(0));
        let big = std::sync::Arc::new(vec![0; 7]);
        let mut d = MarksDraft { use_file: true, file_pdf: FilePdf { check: held, ..FilePdf::default() }, ..MarksDraft::default() };
        assert!(d.choose_file(Some(("big.png".into(), big.clone()))));
        REOPENED.wait_for(1);
        for _ in 0..3 {
            d.forget_check();
            d.opened(MarkKind::Watermark);
            // The reopened dialog's first frame asks for the file again.
            assert_eq!(d.poll_file(), None);
        }
        assert_eq!(WORKERS_STARTED.with(|n| n.get()), 1, "one worker for the draft");
        assert_eq!(std::sync::Arc::strong_count(&big), 5, "the test, the draft twice, the running check and one waiting copy");
        REOPENED.release();
        assert_eq!(checked(&mut d), None);
        assert_eq!(d.checked(), Some(Some(Checked::Image)));
        assert_eq!(REOPENED.ran(), vec![7, 7], "checked once more after the running check, not once per opening");
        assert_eq!(REOPENED.most.load(std::sync::atomic::Ordering::SeqCst), 1, "never two checks at once");
    }

    /// An answer held for a file while text or a colour is the source asks for no frames, and
    /// says nothing; File asks for frames while the worker has the file. A worker that ends
    /// without an answer meanwhile lets nothing be said either: the file is kept, unchecked.
    #[test]
    fn a_file_that_is_not_the_source_asks_for_no_frames() {
        let pending = |use_file: bool| {
            let bytes = std::sync::Arc::new(b"GIF89a".to_vec());
            let (tx, answers) = std::sync::mpsc::channel();
            let checker = Checker { queue: std::sync::Arc::new(CheckQueue::default()), answers };
            let file_pdf = FilePdf { checker: Some(checker), generation: 1, current: Some((bytes.clone(), 1, Check::Running)), ..FilePdf::default() };
            (MarksDraft { use_file, file: Some(("logo.gif".into(), bytes)), file_pdf, ..MarksDraft::default() }, tx)
        };
        let ctx = egui::Context::default();
        let frame = |d: &mut MarksDraft| {
            let mut seen = (None, false);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let notice = d.begin_frame(ui.ctx());
                seen = (notice, ui.ctx().has_requested_repaint());
            });
            out.textures_delta.clear();
            seen
        };
        // A first frame of the context asks for the next one anyway.
        let (mut warm, _tx) = pending(false);
        frame(&mut warm);

        let (mut d, tx) = pending(true);
        assert_eq!(frame(&mut d), (None, true), "File: frames until the answer comes");

        let (mut d, tx2) = pending(false);
        tx2.send((1, Checked::Refused)).unwrap();
        assert_eq!(frame(&mut d), (None, false), "Text: the refusal is held, and no frames are asked for");
        assert_eq!(frame(&mut d), (None, false));
        assert!(d.checking_file() && d.file.is_some(), "kept for when File is chosen again");
        d.use_file = true;
        assert_eq!(frame(&mut d).0, Some(FileNotice::Refused("logo.gif".into())), "said once File is the source");

        let (mut d, tx3) = pending(false);
        drop(tx3);
        assert_eq!(frame(&mut d), (None, false), "a stopped worker says nothing while Text is the source");
        assert!(d.file.is_some() && d.file_pdf.checker.is_none(), "the file is kept for a new worker");
        drop(tx);
    }

    /// A file kept in the draft while text or a colour is the source isn't checked: only once
    /// File is chosen again.
    #[test]
    fn a_kept_file_is_checked_only_when_file_is_the_source() {
        fn held(bytes: &std::sync::Arc<Vec<u8>>) -> Checked {
            HIDDEN.hold(bytes)
        }
        HIDDEN.release();
        let bytes = std::sync::Arc::new(vec![0; 9]);
        let mut d = MarksDraft {
            use_file: false,
            file: Some(("kept.png".into(), bytes)),
            file_pdf: FilePdf { check: held, ..FilePdf::default() },
            ..MarksDraft::default()
        };
        d.opened(MarkKind::Watermark);
        for _ in 0..3 {
            assert_eq!(d.poll_file(), None);
        }
        assert!(d.file_pdf.checker.is_none() && HIDDEN.ran().is_empty(), "nothing is checked while Text is the source");
        d.use_file = true;
        assert_eq!(checked(&mut d), None);
        assert_eq!(HIDDEN.ran(), vec![9], "checked once File is chosen");
        assert_eq!(d.checked(), Some(Some(Checked::Image)));
    }

    /// A finished check stays with its file when the dialog closes and opens again: the same
    /// bytes are not checked again.
    #[test]
    fn a_finished_check_is_kept_across_closing_the_dialog() {
        fn held(bytes: &std::sync::Arc<Vec<u8>>) -> Checked {
            KEPT.hold(bytes)
        }
        KEPT.release();
        let mut d = MarksDraft { use_file: true, file_pdf: FilePdf { check: held, ..FilePdf::default() }, ..MarksDraft::default() };
        assert!(d.choose_file(Some(("logo.png".into(), std::sync::Arc::new(vec![0; 4])))));
        assert_eq!(checked(&mut d), None);
        for _ in 0..3 {
            d.forget_check();
            d.opened(MarkKind::Background);
            assert_eq!(d.checked(), Some(Some(Checked::Image)), "known at once");
            assert_eq!(d.poll_file(), None);
        }
        assert_eq!(KEPT.ran(), vec![4], "checked once");
    }

    /// A watermark file still being checked when its dialog closes says nothing in the Header
    /// and Footer dialog opened next, which has no file source: the worker is held until the
    /// watermark dialog has gone, and its refusal comes while Header and Footer shows.
    #[test]
    fn a_file_check_left_by_a_closed_dialog_says_nothing_in_another() {
        fn held(bytes: &std::sync::Arc<Vec<u8>>) -> Checked {
            LEFT.hold(bytes)
        }
        let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(|_cc| {
            let mut app = PdfCraftApp::new();
            app.set_option("language", "en").unwrap();
            app.open_bytes("form.pdf", None, include_bytes!("../../tests/data/form.pdf").to_vec()).unwrap();
            app
        });
        h.run_steps(2);
        assert!(h.state_mut().execute("edit.watermark"));
        h.run_steps(2);
        let d = &mut h.state_mut().marks_draft;
        d.use_file = true;
        d.file_pdf.check = held;
        assert!(d.choose_file(Some(("logo.gif".into(), std::sync::Arc::new(b"GIF89a".to_vec())))));
        LEFT.wait_for(1);
        h.run_steps(1);
        egui_kittest::kittest::Queryable::get_by_label(&h, "Cancel").click();
        h.run_steps(2);
        assert_eq!(h.state().dialog, None);
        assert!(h.state_mut().execute("edit.header_footer"));
        h.run_steps(1);
        assert!(h.state().toast.is_none(), "{:?}", h.state().toast);
        LEFT.release();
        // The held check answers now; a notice would show in one of the frames after it has.
        let mut after = 0;
        for _ in 0..1000 {
            h.run_steps(1);
            assert!(h.state().toast.is_none(), "{:?}", h.state().toast);
            if LEFT.running.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                after += 1;
                if after >= 10 {
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(after >= 10, "the held check finished");
        assert_eq!(h.state().dialog, Some(crate::Dialog::Marks(MarkKind::HeaderFooter)));
    }

    /// Esc closes the dialog through the same path as every other way: the file waiting for the
    /// worker goes, the worker stays, and nothing is said about the file afterwards.
    #[test]
    fn escape_drops_the_waiting_file() {
        fn held(bytes: &std::sync::Arc<Vec<u8>>) -> Checked {
            ESCAPED.hold(bytes)
        }
        let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(|_cc| {
            let mut app = PdfCraftApp::new();
            app.set_option("language", "en").unwrap();
            app.open_bytes("form.pdf", None, include_bytes!("../../tests/data/form.pdf").to_vec()).unwrap();
            app
        });
        h.run_steps(2);
        assert!(h.state_mut().execute("edit.watermark"));
        h.run_steps(2);
        let (running, waiting) = (std::sync::Arc::new(vec![0; 5]), std::sync::Arc::new(vec![0; 6]));
        let d = &mut h.state_mut().marks_draft;
        d.use_file = true;
        d.file_pdf.check = held;
        assert!(d.choose_file(Some(("first.png".into(), running.clone()))));
        ESCAPED.wait_for(1);
        assert!(h.state_mut().marks_draft.choose_file(Some(("second.png".into(), waiting.clone()))));
        h.run_steps(1);
        h.key_press(egui::Key::Escape);
        h.run_steps(2);
        assert_eq!(h.state().dialog, None, "Esc closed the dialog");
        let d = &h.state().marks_draft;
        assert!(d.file_pdf.checker.as_ref().is_some_and(|c| c.queue.slot.lock().unwrap().waiting.is_none()), "nothing waits");
        assert!(d.file_pdf.current.is_none(), "an answer still to come is ignored");
        ESCAPED.release();
        for _ in 0..20 {
            h.run_steps(1);
            assert!(h.state().toast.is_none(), "{:?}", h.state().toast);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(ESCAPED.ran(), vec![5], "second.png was never checked");
    }

    /// A PDF without pages has none to choose from: OK waits, and the dialog says to choose
    /// another file rather than a page from 1 to 0.
    #[test]
    fn a_pdf_without_pages_asks_for_another_file() {
        crate::i18n::set_current(crate::i18n::Lang::EN);
        let bytes = std::sync::Arc::new(b"%PDF-1.7".to_vec());
        let mut d = MarksDraft {
            use_file: true,
            file: Some(("empty.pdf".into(), bytes.clone())),
            file_pdf: FilePdf { current: Some((bytes, 1, Check::Done(Checked::Pdf(Some(0))))), ..FilePdf::default() },
            ..MarksDraft::default()
        };
        assert_eq!(d.poll_file(), None);
        assert!(!d.checking_file() && d.file_is_pdf());
        assert_eq!(d.file_page_problem().as_deref(), Some("This PDF has no pages to use: choose another file."));
    }

    /// A PDF chosen as the mark's source says how many pages it has, and a page it lacks keeps
    /// OK waiting with a message instead of failing after the dialog closed.
    #[test]
    fn a_page_the_source_pdf_lacks_is_refused_in_the_dialog() {
        crate::i18n::set_current(crate::i18n::Lang::EN);
        let pdf = pdfcraft_engine::Session::new().create_blank(200.0, 100.0, 3).unwrap();
        let mut d = MarksDraft { use_file: true, ..MarksDraft::default() };
        d.choose_file(Some(("source.pdf".into(), pdf)));
        assert_eq!(checked(&mut d), None);
        assert_eq!(d.file_pages(), Some(3));
        d.file_page = 10;
        assert_eq!(d.file_page_problem().as_deref(), Some("This PDF has pages 1 to 3: choose one of them."));
        d.file_page = 3;
        assert_eq!(d.file_page_problem(), None);
        d.file_page = 10;
        d.use_file = false;
        assert_eq!(d.file_page_problem(), None, "text marks use no file");
        // Only how the file is classified matters here: a PNG signature is not a PDF.
        let png = std::sync::Arc::new(b"\x89PNG\r\n\x1a\n".to_vec());
        d.use_file = true;
        d.choose_file(Some(("logo.png".into(), png)));
        assert_eq!(checked(&mut d), None);
        assert_eq!((d.file_pages(), d.file_page_problem()), (None, None), "an image has no pages to choose");
    }

    /// The preview writes a box OK refuses as typed, not as a page would show it.
    #[test]
    fn a_refused_bates_token_previews_as_typed() {
        assert_eq!(preview_text("Page <<1>> of <<n>>", false), "Page 1 of n");
        assert_eq!(preview_text("<<Bates Number>>", true), "<<Bates Number>>");
    }

    /// The dialog scans a box's text for a Bates token once per text, however many frames ask:
    /// a frame with nothing changed scans nothing, and a changed box is scanned again.
    #[test]
    fn a_box_is_scanned_for_a_bates_token_once_per_text() {
        let mut d = MarksDraft::default();
        d.hf.text[4] = "<<Bates Number#6#1##>>".into();
        assert!(d.bates.any(&d.hf.text));
        let after_first = d.bates.scans;
        assert_eq!(after_first, 6, "each box once");
        for _ in 0..100 {
            assert!(d.bates.any(&d.hf.text) && d.bates.holds(4, &d.hf.text[4]));
        }
        assert_eq!(d.bates.scans, after_first, "unchanged text is not scanned again");
        d.hf.text[4] = "<<Bates Number".into();
        assert!(!d.bates.any(&d.hf.text), "an unclosed token is text");
        assert_eq!(d.bates.scans, after_first + 1, "only the changed box");
    }

    #[test]
    fn backdrop_messages_name_their_pages() {
        let phrase = |pages: &[usize]| pages_phrase(pages, "Page {pages}", "Pages {pages}");
        assert_eq!(phrase(&[2]), "Page 3");
        assert_eq!(phrase(&[0, 1, 2, 5]), "Pages 1-3, 6");
        assert_eq!(phrase(&[0, 1]), "Pages 1-2", "a whole document is still listed");
        let every_other: Vec<usize> = (0..40).step_by(2).collect();
        assert_eq!(phrase(&every_other), "Pages 1, 3, 5, 7, 9, 11, 13, 15, …", "a long list stops");
        let runs: Vec<usize> = (0..LISTED_PAGE_RUNS * 2).step_by(2).collect();
        assert_eq!(phrase(&runs), "Pages 1, 3, 5, 7, 9, 11, 13, 15", "exactly the limit: no …");
    }

    #[test]
    fn page_ranges_with_subsets() {
        let r = PageRange::default();
        assert_eq!(r.pages(4), [0, 1, 2, 3]);
        let r = PageRange { all: false, from: 2, to: 9, subset: Subset::Even };
        assert_eq!(r.pages(6), [1, 3, 5]);
        let r = PageRange { all: true, subset: Subset::Odd, ..PageRange::default() };
        assert_eq!(r.pages(5), [0, 2, 4]);
        // Not all pages: by default up to the last one; a single page is a range too.
        let r = PageRange { all: false, ..PageRange::default() };
        assert_eq!(r.pages(4), [0, 1, 2, 3]);
        let r = PageRange { all: false, from: 1, to: 1, subset: Subset::All };
        assert_eq!(r.pages(38), [0]);
    }

    #[test]
    fn the_preview_shows_a_page_the_range_selects() {
        let all = PageRange::default();
        assert_eq!(preview_page(&all, 2, 5), 2, "the current page when the range selects it");
        let even = PageRange { all: true, subset: Subset::Even, ..PageRange::default() };
        assert_eq!(preview_page(&even, 0, 5), 1, "otherwise the first page the range selects");
        let later = PageRange { all: false, from: 3, to: 4, subset: Subset::All };
        assert_eq!(preview_page(&later, 0, 5), 2);
        let none = PageRange { all: false, from: 4, to: 2, subset: Subset::All };
        assert_eq!(preview_page(&none, 1, 5), 1, "the current page when the range selects none");
        assert_eq!(preview_page(&all, 0, 0), 0, "no pages at all");
    }

    #[test]
    fn the_preview_steps_through_the_pages_the_range_selects() {
        let odd = PageRange { all: true, subset: Subset::Odd, ..PageRange::default() };
        // Pages 1, 3 and 5 (0-based 0, 2, 4) of 5.
        assert_eq!(step_preview(&odd, 0, 5, true), Some(2));
        assert_eq!(step_preview(&odd, 2, 5, true), Some(4));
        assert_eq!(step_preview(&odd, 4, 5, true), None, "the last page has no next");
        assert_eq!(step_preview(&odd, 4, 5, false), Some(2));
        assert_eq!(step_preview(&odd, 0, 5, false), None, "the first page has no previous");
        // From a page the range leaves out, to the nearest one it selects on that side.
        assert_eq!(step_preview(&odd, 1, 5, true), Some(2));
        assert_eq!(step_preview(&odd, 1, 5, false), Some(0));
        assert_eq!(step_preview(&odd, 0, 0, true), None, "no pages at all");
        // A page stepped to is previewed while the range selects it, and the range's first page
        // once a new range leaves it out.
        assert_eq!(preview_page(&odd, 2, 5), 2);
        let later = PageRange { all: false, from: 4, to: 5, subset: Subset::All };
        assert_eq!(preview_page(&later, 2, 5), 3);
        // Narrowing the range past the page stepped to keeps the page shown instead, also once
        // the range is widened again.
        let mut stepped = Some(4);
        let first_two = PageRange { all: false, from: 1, to: 2, subset: Subset::All };
        assert_eq!(shown_preview(&first_two, &mut stepped, 1, 5), 0);
        assert_eq!(stepped, Some(0));
        assert_eq!(shown_preview(&PageRange::default(), &mut stepped, 1, 5), 0);
        // A page stepped to inside the range stays; with none stepped to, the current page shows.
        let mut stepped = Some(2);
        assert_eq!(shown_preview(&odd, &mut stepped, 0, 5), 2);
        assert_eq!(stepped, Some(2));
        let mut stepped = None;
        assert_eq!(shown_preview(&odd, &mut stepped, 4, 5), 4);
        assert_eq!(stepped, None);
    }

    #[test]
    fn a_background_tints_the_page_it_is_behind() {
        assert_eq!(behind([1.0, 0.0, 0.0], 1.0), Color32::from_rgb(255, 0, 0));
        assert_eq!(behind([1.0, 0.0, 0.0], 0.0), Color32::WHITE);
        assert_eq!(behind([0.0, 0.0, 0.0], 0.5), Color32::from_rgb(128, 128, 128));
        assert_eq!(behind([0.2, 0.4, 0.6], f64::NAN), behind([0.2, 0.4, 0.6], 1.0), "opaque, as the engine has it");
    }

    #[test]
    fn the_preview_shows_a_background_only_where_ok_lets_it_show() {
        let mut d = MarksDraft::default();
        let colour = behind(d.bg.color, d.bg.opacity);
        assert_ne!(colour, Color32::WHITE);
        assert_eq!(background_tint(&d, None), colour, "no backdrop of its own");
        assert_eq!(background_tint(&d, Some(Backdrop::Fill)), colour, "its white backdrop is replaced");
        assert_eq!(background_tint(&d, Some(Backdrop::Image)), Color32::WHITE, "a picture covers it");
        d.bg.replace_backdrop = false;
        assert_eq!(background_tint(&d, Some(Backdrop::Fill)), Color32::WHITE, "its white backdrop stays and hides it");
        assert_eq!(background_tint(&d, None), colour, "unticked changes nothing without a backdrop");
    }

    #[test]
    fn the_watermark_edit_carries_the_offset() {
        let mut d = MarksDraft::default();
        d.wm.text = "DRAFT".into();
        d.wm.offset = [-72.0, 36.0];
        match edit(&d, MarkKind::Watermark, 3) {
            Edit::AddWatermark { settings, .. } => assert_eq!(settings.offset, [-72.0, 36.0]),
            other => panic!("expected AddWatermark, got {other:?}"),
        }
    }
}
