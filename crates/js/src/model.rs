/// The kinds of field, as `field.type` names them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldType {
    Text,
    CheckBox,
    RadioButton,
    ComboBox,
    ListBox,
    Button,
    Signature,
}

impl FieldType {
    pub fn name(self) -> &'static str {
        match self {
            FieldType::Text => "text",
            FieldType::CheckBox => "checkbox",
            FieldType::RadioButton => "radiobutton",
            FieldType::ComboBox => "combobox",
            FieldType::ListBox => "listbox",
            FieldType::Button => "button",
            FieldType::Signature => "signature",
        }
    }
}

/// `display.*`: visible, hidden, noPrint, noView.
pub const DISPLAY_VISIBLE: i32 = 0;

pub const DISPLAY_HIDDEN: i32 = 1;

pub const DISPLAY_NO_PRINT: i32 = 2;

pub const DISPLAY_NO_VIEW: i32 = 3;

/// A field as scripts see it.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldState {
    pub name: String,
    /// Stable PDF object identity, absent for synthetic name-only callers.
    pub object_id: Option<u64>,
    /// Runtime instance token; retired field references cannot alias reused PDF numbers.
    pub instance_id: u64,
    pub kind: FieldType,
    /// Text: the text. Check box / radio: the selected export value (empty when off). Choice:
    /// the selected export values.
    pub value: Vec<String>,
    pub default: Vec<String>,
    /// False when a PDF default stream was not decoded; reset must preserve the live value.
    pub default_known: bool,
    pub readonly: bool,
    pub required: bool,
    pub display: i32,
    /// Choice options (export value, display text); check boxes and radios: their export
    /// values, one per widget.
    pub options: Vec<(String, String)>,
    pub char_limit: Option<usize>,
    /// `textColor` / `fillColor` as Acrobat colour arrays (`["RGB", r, g, b]` etc.), when set.
    pub text_color: Option<std::sync::Arc<[String]>>,
    pub fill_color: Option<std::sync::Arc<[String]>>,
    /// Normal push-button caption, when this is a button.
    pub caption: Option<String>,
    /// A setter ran, even if its text equals widget 0: other widgets may differ.
    pub caption_written: bool,
    pub rect: Option<[f64; 4]>,
    pub page_rotation: i64,
    pub page_crop: [f64; 4],
    pub stroke_color: Option<std::sync::Arc<[String]>>,
    pub text_size: f64,
    pub line_width: f64,
    pub border_style: String,
    pub user_name: String,
    pub icon: Option<u64>,
    pub caption_mixed: bool,
    pub icon_mixed: bool,
    pub icon_written: bool,
    /// JavaScript actions a script installed with `setAction` during this run, by trigger
    /// (`MouseUp`, `MouseDown`, `MouseEnter`, `MouseExit`, `OnFocus`, `OnBlur`, `Keystroke`,
    /// `Validate`, `Calculate`, `Format`), the last one for each trigger. Empty in a snapshot:
    /// the host reads the document's own actions from the PDF.
    pub actions: Vec<(String, String)>,
}

impl FieldState {
    /// Construct a field snapshot with explicit defaults for optional appearance and interaction state.
    pub fn new(name: impl Into<String>, kind: FieldType, value: Vec<String>) -> FieldState {
        FieldState {
            name: name.into(),
            object_id: None,
            instance_id: 0,
            kind,
            value,
            default: Vec::new(),
            default_known: true,
            readonly: false,
            required: false,
            display: DISPLAY_VISIBLE,
            options: Vec::new(),
            char_limit: None,
            text_color: None,
            fill_color: None,
            caption: None,
            caption_written: false,
            rect: None,
            page_rotation: 0,
            page_crop: [0.0; 4],
            stroke_color: None,
            text_size: 0.0,
            line_width: 1.0,
            border_style: "solid".into(),
            user_name: String::new(),
            icon: None,
            caption_mixed: false,
            icon_mixed: false,
            icon_written: false,
            actions: Vec::new(),
        }
    }

    pub(crate) fn single(&self) -> String {
        self.value.first().cloned().unwrap_or_default()
    }
}

/// The event a script runs for.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    /// `Keystroke`, `Validate`, `Calculate`, `Format`, `Mouse Up`, `Open`, …
    pub name: String,
    /// `Field`, `Doc`, `Page`, …
    pub kind: String,
    /// The field the event is for.
    pub target: Option<String>,
    /// Identity for an unambiguous event.target, even with duplicate field names.
    pub target_id: Option<u64>,
    pub value: String,
    pub change: String,
    pub will_commit: bool,
}

impl Event {
    /// A field event (`event.type` = "Field").
    pub fn field(name: &str, target: &str, value: &str) -> Event {
        Event {
            name: name.into(),
            kind: "Field".into(),
            target: Some(target.into()),
            target_id: None,
            value: value.into(),
            change: String::new(),
            will_commit: true,
        }
    }

    /// A document event (`event.type` = "Doc"), e.g. Open.
    pub fn doc(name: &str) -> Event {
        Event {
            name: name.into(),
            kind: "Doc".into(),
            target: None,
            target_id: None,
            value: String::new(),
            change: String::new(),
            will_commit: false,
        }
    }
}

/// About the document, for `this.numPages`, `this.info` and the like.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DocInfo {
    /// Changes when history can replace an icon object under the same PDF reference.
    pub icon_epoch: u64,
    /// Revisions of referenced icons that can change independently across history.
    pub icon_versions: std::sync::Arc<std::collections::BTreeMap<u64, u64>>,
    pub file_name: String,
    pub num_pages: usize,
    /// The current page, 0-based.
    pub page: usize,
    /// Document information (`this.info.title` etc.): lower-case key, value.
    pub info: Vec<(String, String)>,
    /// Effective page boxes in PDF user space, ordered media, crop, bleed, trim, art.
    pub page_boxes: Vec<[[f64; 4]; 5]>,
    /// Clockwise page rotations, normalized to 0, 90, 180 or 270 degrees.
    pub page_rotations: Vec<i64>,
    /// The document has an XFA form, so scripts see `xfa_installed`.
    pub xfa: bool,
    /// The page templates, with whether each is hidden (`this.templates`, #1429).
    pub templates: Vec<(String, bool)>,
    /// The page of each of `templates`, in the same order (`None`: it has none), for the pages
    /// the script sees once it has shown, hidden or copied one ([`DocInfo::template_request`]).
    pub template_pages: Vec<Option<TemplatePage>>,
    /// How many requests to show, hide or copy a template's page the document will carry out
    /// for this run: none for a script that may not change the pages, whose pages then stay as
    /// they are.
    pub template_edits: usize,
    pub zoom: f64,
    pub runtime_highlight: bool,
    /// The document's layers (optional content groups), for `getOCGs`, in the viewer's order.
    pub layers: Vec<crate::Layer>,
}

/// The page of a page template (#1429), as the document has it when the script starts, and
/// after that as the script's requests leave it ([`DocInfo::template_request`]).
#[derive(Clone, Debug, PartialEq)]
pub struct TemplatePage {
    /// The page object ([`FieldState::object_id`] names fields the same way). Two names with
    /// the same object are names of one page, which is shown and hidden under all of them.
    pub page: u64,
    /// The page's 0-based place among the document's pages, when it is one of them.
    pub at: Option<usize>,
    /// The boxes it has of its own, or inherits where it stands: media, crop, bleed, trim, art.
    pub written: [Option<[f64; 4]>; 5],
    /// Its clockwise rotation: 0, 90, 180 or 270.
    pub rotation: i64,
}

impl TemplatePage {
    /// Its effective boxes as a page of a document whose first page has the media box `first`:
    /// a page without one takes that. Ordered as [`DocInfo::page_boxes`], and worked out as the
    /// document does (`pdfcraft_organize::page_boxes`): the crop box is the media box unless it
    /// has one, the others the crop box, and none reaches out of the media box.
    fn boxes(&self, first: [f64; 4]) -> [[f64; 4]; 5] {
        let [media, crop, bleed, trim, art] = self.written;
        let media = media.unwrap_or(first);
        let within = |b: Option<[f64; 4]>| {
            let b = b?;
            let r = [b[0].max(media[0]), b[1].max(media[1]), b[2].min(media[2]), b[3].min(media[3])];
            (r[2] > r[0] && r[3] > r[1]).then_some(r)
        };
        let crop = within(crop).unwrap_or(media);
        [media, crop, within(bleed).unwrap_or(crop), within(trim).unwrap_or(crop), within(art).unwrap_or(crop)]
    }
}

/// The media box of a page that has none, and no first page to take one from.
const DEFAULT_MEDIA: [f64; 4] = [0.0, 0.0, 612.0, 792.0];

impl DocInfo {
    /// Make the pages what they will be once the document has carried out `request`, a
    /// request to show, hide or copy a template's page: the script that asked sees the page
    /// count, the page boxes and the bounds of `pageNum` it will leave behind, where it used to
    /// see the old ones until it ended and could not go to the page it had just added.
    ///
    /// Only what the document will do is followed. A run that may not change the pages has no
    /// `template_edits`, nor has one past its limit; laying a template over a page is not
    /// supported and adds none; showing what is shown, hiding what is hidden and hiding the last
    /// page change nothing. The current page keeps its number, held to the last page.
    ///
    /// A page is shown or hidden under every name it has, as in the document: the names move
    /// with the page, found by its object. `Template.hidden` follows the same way: it reads what
    /// the script set only where the document will show or hide the page, and stays as it was
    /// for a request that is refused (a name of the page that the other list has for another
    /// page), past the limit, or for a page the document cannot show or hide.
    pub(crate) fn template_request(&mut self, request: &Request) {
        if !matches!(request, Request::SpawnTemplate { overlay: false, .. } | Request::SetTemplateHidden { .. }) {
            return;
        }
        // Every such request counts against the limit, whether or not it changes anything.
        let Some(left) = self.template_edits.checked_sub(1) else { return };
        self.template_edits = left;
        match request {
            Request::SpawnTemplate { name, page, .. } => {
                // A hidden template of the name before a visible page of it, as they are listed.
                let Some(Some(template)) = self.templates.iter().position(|(n, _)| n == name).and_then(|i| self.template_pages.get(i)).cloned()
                else {
                    return;
                };
                self.add_page((*page).min(self.num_pages), &template);
            }
            Request::SetTemplateHidden { name, hidden } => self.show_template(name, *hidden),
            _ => {}
        }
    }

    /// Whether the page lists run alongside the count (a document read without them has none).
    fn pages_listed(&self) -> bool {
        self.page_boxes.len() == self.num_pages && self.page_rotations.len() == self.num_pages
    }

    /// A page like `template`'s stands at `at` (at most the page count) from here on.
    fn add_page(&mut self, at: usize, template: &TemplatePage) {
        if self.pages_listed() {
            let first = self.page_boxes.first().map_or(DEFAULT_MEDIA, |boxes| boxes[0]);
            self.page_boxes.insert(at, template.boxes(first));
            self.page_rotations.insert(at, template.rotation);
        }
        self.num_pages = self.num_pages.saturating_add(1);
        for other in self.template_pages.iter_mut().flatten() {
            other.at = other.at.map(|p| if p >= at { p.saturating_add(1) } else { p });
        }
    }

    /// Show or hide the page of the template `name`, if the document will.
    fn show_template(&mut self, name: &str, hidden: bool) {
        if self.templates.len() != self.template_pages.len() {
            return;
        }
        // Looked for where the document looks: among the names it would move from. A name in
        // the other list only is shown (or hidden) already.
        let asked = self.templates.iter().position(|(n, was)| *was != hidden && n == name);
        let Some(Some(template)) = asked.and_then(|i| self.template_pages.get(i)).cloned() else { return };
        if hidden != template.at.is_some() || (hidden && self.num_pages <= 1) {
            return;
        }
        // All of the page's names move, or none: one the other list has for another page is
        // not taken over.
        let same = |page: &Option<TemplatePage>| page.as_ref().is_some_and(|p| p.page == template.page);
        let mut moving = std::collections::HashSet::new();
        let mut there = std::collections::HashSet::new();
        let listed = || self.templates.iter().zip(&self.template_pages);
        for ((alias, was), page) in listed() {
            if *was != hidden && same(page) {
                moving.insert(alias.as_str());
            }
        }
        for ((alias, was), page) in listed() {
            if *was == hidden && moving.contains(alias.as_str()) {
                if !same(page) {
                    return;
                }
                there.insert(alias.clone());
            }
        }
        // The names as they will be listed: the hidden ones first, and each once.
        let (mut first, mut last) = (Vec::new(), Vec::new());
        for ((alias, was), page) in std::mem::take(&mut self.templates).into_iter().zip(std::mem::take(&mut self.template_pages)) {
            let moves = was != hidden && same(&page);
            if moves && !there.insert(alias.clone()) {
                continue;
            }
            let now = if moves { hidden } else { was };
            if now { &mut first } else { &mut last }.push(((alias, now), page));
        }
        (self.templates, self.template_pages) = first.into_iter().chain(last).unzip();
        let gone = template.at.filter(|at| *at < self.num_pages);
        let shown = if let (true, Some(at)) = (hidden, gone) {
            if self.pages_listed() {
                self.page_boxes.remove(at);
                self.page_rotations.remove(at);
            }
            self.num_pages = self.num_pages.saturating_sub(1);
            for other in self.template_pages.iter_mut().flatten() {
                other.at = other.at.map(|p| if p > at { p.saturating_sub(1) } else { p });
            }
            self.page = self.page.min(self.num_pages.saturating_sub(1));
            None
        } else {
            let at = self.num_pages;
            // It keeps the media box it takes now when it is hidden again.
            let first = self.pages_listed().then(|| self.page_boxes.first()).flatten().map(|boxes| boxes[0]);
            self.add_page(at, &template);
            for page in self.template_pages.iter_mut().flatten().filter(|p| p.page == template.page) {
                page.written[0] = page.written[0].or(first);
            }
            Some(at)
        };
        for page in self.template_pages.iter_mut().flatten().filter(|p| p.page == template.page) {
            page.at = shown;
        }
    }
}

/// The icon a script's message shows: `app.alert`'s `nIcon` and `xfa.host.messageBox`'s
/// icon, numbered 0 to 3 in the JavaScript for Acrobat API Reference and the XFA
/// specification alike.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MessageIcon {
    /// 0, the default.
    #[default]
    Error,
    /// 1.
    Warning,
    /// 2.
    Question,
    /// 3.
    Status,
}

impl MessageIcon {
    /// The icon numbered `code`; a missing, fractional or out-of-range number is the default.
    pub fn from_code(code: Option<f64>) -> MessageIcon {
        match whole_code(code) {
            Some(1) => MessageIcon::Warning,
            Some(2) => MessageIcon::Question,
            Some(3) => MessageIcon::Status,
            _ => MessageIcon::Error,
        }
    }

    /// A stable name for tools and logs: `error`, `warning`, `question` or `status`.
    pub fn name(self) -> &'static str {
        match self {
            MessageIcon::Error => "error",
            MessageIcon::Warning => "warning",
            MessageIcon::Question => "question",
            MessageIcon::Status => "status",
        }
    }
}

/// The buttons a script's message offers: `app.alert`'s `nType` and `xfa.host.messageBox`'s
/// buttons, numbered 0 to 3 in both references.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MessageButtons {
    /// 0, the default.
    #[default]
    Ok,
    /// 1.
    OkCancel,
    /// 2.
    YesNo,
    /// 3.
    YesNoCancel,
}

impl MessageButtons {
    /// The buttons numbered `code`; a missing, fractional or out-of-range number is the default.
    pub fn from_code(code: Option<f64>) -> MessageButtons {
        match whole_code(code) {
            Some(1) => MessageButtons::OkCancel,
            Some(2) => MessageButtons::YesNo,
            Some(3) => MessageButtons::YesNoCancel,
            _ => MessageButtons::Ok,
        }
    }

    /// A stable name for tools and logs: `ok`, `ok_cancel`, `yes_no` or `yes_no_cancel`.
    pub fn name(self) -> &'static str {
        match self {
            MessageButtons::Ok => "ok",
            MessageButtons::OkCancel => "ok_cancel",
            MessageButtons::YesNo => "yes_no",
            MessageButtons::YesNoCancel => "yes_no_cancel",
        }
    }
}

/// `code` as one of the numbers 0 to 3 the references define, when it is exactly one.
fn whole_code(code: Option<f64>) -> Option<u8> {
    let c = code.filter(|c| c.is_finite() && c.fract() == 0.0 && (0.0..=3.0).contains(c))?;
    // In 0..=3 and whole, so the cast is exact.
    Some(c as u8)
}

/// A message a script showed (`app.alert`, `xfa.host.messageBox`), with the title, icon and
/// buttons it asked for. Its text and title are cut to a message's length.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Message {
    pub text: String,
    /// The dialog's title, when the script gave one.
    pub title: Option<String>,
    pub icon: MessageIcon,
    pub buttons: MessageButtons,
}

impl Message {
    /// A message with only text: no title, the default icon and an OK button.
    pub fn plain(text: impl Into<String>) -> Message {
        Message { text: text.into(), ..Default::default() }
    }

    /// Bytes of text the message holds, charged to a run's budget.
    pub(crate) fn bytes(&self) -> usize {
        self.text.len().saturating_add(self.title.as_ref().map_or(0, String::len))
    }
}

/// Something a script asked the viewer to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// `this.resetForm([names])` (empty: every field).
    Reset(Vec<String>),
    Print,
    /// `this.pageNum = n` (0-based).
    GoToPage(usize),
    LaunchUrl(String),
    /// `this.submitForm(url)`: never sent on PdfCraft's own.
    Submit(String),
    /// `field.setFocus()`.
    Focus(String),
    /// Focus a specific AcroForm field when several fields share its name.
    FocusField {
        name: String,
        object_id: u64,
    },
    Beep,
    Zoom(f64),
    Highlight(bool),
    /// `app.execMenuItem("SaveAs")` (XFA forms' Save buttons).
    SaveAs,
    /// `app.openDoc(cPath)`: the path as the script gave it (relative to this document's
    /// folder). A request only: the viewer asks the user before opening any file.
    OpenDoc(String),
    /// `this.exportDataObject(cName, …, nLaunch)`: the attached file `name`, to open (`nLaunch`
    /// 1 or 2) or to save (0).
    OpenAttachment {
        name: String,
        open: bool,
    },
    /// `app.execMenuItem("ShowHide…")`: show the side panel, or hide it when it is showing.
    ShowPanel(Panel),
    /// `template.spawn(nPage, bRename, bOverlay)` or `this.spawnPageFromTemplate(…)`: a page from
    /// template `name` at `page` (0-based), with its fields renamed or not, or laid over `page`.
    SpawnTemplate {
        name: String,
        page: usize,
        rename: bool,
        overlay: bool,
    },
    /// `template.hidden = hidden`.
    SetTemplateHidden {
        name: String,
        hidden: bool,
    },
}

/// A side panel a script can show or hide (`app.execMenuItem("ShowHideFileAttachment")`, …).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    /// The document's bookmarks (outline).
    Bookmarks,
    /// Page thumbnails.
    Pages,
    /// The files attached to the document.
    Attachments,
    /// The document's signatures and their validity.
    Signatures,
    /// The document's layers (optional content).
    Layers,
}

impl Panel {
    /// The panel's name in automation output, fixed whatever the variant is called.
    pub fn id(self) -> &'static str {
        match self {
            Panel::Bookmarks => "bookmarks",
            Panel::Pages => "pages",
            Panel::Attachments => "attachments",
            Panel::Signatures => "signatures",
            Panel::Layers => "layers",
        }
    }
}

/// What the document-level scripts showed and asked the viewer for when a run had to run them
/// first (a retained realm runs them inside the first script after it starts). Nobody asked
/// for those scripts, whatever script the run was for, so this is kept apart from
/// [`Outcome::alerts`] and [`Outcome::requests`]: the caller decides what an unasked script may
/// have of it, and must not give it the rights of the script that was asked for. The fields
/// they changed are kept apart too, because what becomes of the script's own changes (a Format
/// script's are not applied, a failing script's are dropped) must not become of theirs. Their
/// console lines are in [`Outcome::console`]; the layers they turned are not turned and so are
/// nowhere.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Initial {
    /// The messages they showed, in order.
    pub alerts: Vec<Message>,
    pub requests: Vec<Request>,
    /// Fields whose value or properties they changed, as they left them (the script that
    /// followed started from these, and its own [`Outcome::changed`] shows a field it changed
    /// again as it left it).
    pub changed: Vec<FieldState>,
    /// Of those, the ones their calculations filled in, which their Format scripts redraw.
    pub formatted: std::collections::BTreeSet<String>,
}

impl Initial {
    /// Whether they did nothing a caller must decide about.
    pub fn is_empty(&self) -> bool {
        self.alerts.is_empty() && self.requests.is_empty() && self.changed.is_empty() && self.formatted.is_empty()
    }
}

/// What running a script did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outcome {
    /// The runtime could not execute the callback safely.
    pub execution_refused: bool,
    /// Execution was refused before invoking any code in the retained realm.
    pub realm_untouched: bool,
    /// Sticky admission failure: callers must not commit a partial run, even if JS caught the error.
    pub reset_limit_exceeded: bool,
    /// Calculation exhaustion rejects script writeback even if the script catches the error.
    pub calculation_limit_exceeded: bool,
    /// `event.rc`: `false` rejects the keystroke or value.
    pub rc: bool,
    /// `event.value` after the script.
    pub value: String,
    /// Whether the script assigned `event.value`, even the value it already had.
    pub value_set: bool,
    pub change: String,
    /// Fields whose value or properties the script changed, as they are now.
    pub changed: Vec<FieldState>,
    /// Fields updated by Calculate scripts; their Format script must redraw the appearance.
    pub formatted: std::collections::BTreeSet<String>,
    /// The messages the script showed, in order.
    pub alerts: Vec<Message>,
    pub console: Vec<String>,
    pub requests: Vec<Request>,
    /// What the document-level scripts showed and asked for when this run had to run them
    /// first, if anything ([`Initial`]).
    pub initial: Option<Box<Initial>>,
    /// The script's error (syntax error, exception, or a limit reached), if it failed.
    pub error: Option<String>,
    /// Errors in the document-level scripts that ran first. Each is a script of its own: one
    /// that throws stops where it failed, and the others and the script itself still run (#3940).
    pub doc_errors: Vec<String>,
    /// The script's completion value (what the console prints), unless undefined.
    pub result: Option<String>,
    /// Layers the script turned on or off (`ocg.state`), as they are now: their places in
    /// [`DocInfo::layers`], and whether each is on.
    pub layers: Vec<(usize, bool)>,
}

/// Bounds that keep a script from hanging the viewer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    pub loop_iterations: u64,
    pub recursion: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { loop_iterations: 1_000_000, recursion: 256 }
    }
}
