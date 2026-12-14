//! Custom stamps (Add a stamp ▸ Custom stamps ▸ Create): a PDF page or an image saved in the
//! user's stamp library under a category and a name, then placed like any stamp.

use std::sync::Arc;

use egui::{Align, Layout};
use serde::{Deserialize, Serialize};

use crate::canvas::{DocView, PageToolContext};
use crate::page_cursor::Layer;
use crate::theme::{self, Tokens};
use crate::{Dialog, PdfCraftApp, QuickTool, widgets};

/// Stamp files larger than this aren't kept in the library (it lives in the app's settings).
pub const MAX_STAMP_BYTES: usize = 4 << 20;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CustomStamp {
    pub category: String,
    pub name: String,
    /// The source file's name (its extension tells images from PDFs).
    pub file: String,
    /// The page of a PDF (0-based).
    #[serde(default)]
    pub page: usize,
    #[serde(with = "b64")]
    pub data: Arc<Vec<u8>>,
    /// A line under the picture, filled in when the stamp is placed (#1741): `{name}`,
    /// `{date}` and `{time}` become the author and now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    /// Whether `data` is a removed image format, worked out once when the stamp is loaded or
    /// created ([`CustomStamp::classify`]), for the bytes it was worked out for: telling such an
    /// image from a PDF may open the bytes as a PDF, which the palette must not do every frame.
    #[serde(skip)]
    checked: Checked,
}

/// [`CustomStamp`]'s cached format check: the buffer it was made for, and its answer. Not part of
/// what a stamp is, so two stamps compare equal whatever either has cached.
#[derive(Clone, Debug, Default)]
struct Checked(Option<(Arc<Vec<u8>>, bool)>);

impl PartialEq for Checked {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// Why a saved custom stamp can't be placed: it holds an image of a format mPDF no longer reads.
pub const UNAVAILABLE_STAMP: &str =
    "This stamp is a GIF, PCX or JPEG 2000 image, which mPDF no longer reads. Create it again from a PNG, JPEG, TIFF or BMP image, or delete it.";

impl CustomStamp {
    /// Whether the stamp holds an image of a format mPDF removed (a GIF, PCX or JPEG 2000 file
    /// saved by an earlier version): it is listed, greyed, and can be deleted, but not placed.
    /// Its bytes are kept as they are.
    /// The answer is the one cached for these bytes; bytes changed without a new
    /// [`classify`](Self::classify) are checked afresh, never answered for the old ones.
    pub fn unavailable(&self) -> bool {
        match &self.checked.0 {
            Some((data, removed)) if Arc::ptr_eq(data, &self.data) => *removed,
            _ => pdfcraft_engine::removed_image(&self.data),
        }
    }

    /// Work out [`unavailable`](Self::unavailable) for the stamp's bytes now and keep it: called
    /// when a stamp is loaded or created, so drawing the library reads the answer.
    pub fn classify(&mut self) {
        let removed = pdfcraft_engine::removed_image(&self.data);
        self.checked = Checked(Some((self.data.clone(), removed)));
    }

    /// Whether the cached answer is for the stamp's current bytes.
    #[cfg(test)]
    fn is_classified(&self) -> bool {
        self.checked.0.as_ref().is_some_and(|(data, _)| Arc::ptr_eq(data, &self.data))
    }
}

/// The line a new dynamic custom stamp offers: what the built-in dynamic stamps write.
pub const DEFAULT_LINE: &str = "By {name} at {time}, {date}";

mod b64 {
    use std::sync::Arc;

    use base64::Engine as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Arc<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(v.as_slice()))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Arc<Vec<u8>>, D::Error> {
        let s = String::deserialize(d)?;
        base64::engine::general_purpose::STANDARD.decode(s).map(Arc::new).map_err(serde::de::Error::custom)
    }
}

/// The Stamp tool on one page: a click that nobody holds (`free`) places stamp `kind` centred on
/// it, upright as the page is shown. `true` once one is placed.
pub(crate) fn place(cx: PageToolContext<'_>, kind: pdfcraft_engine::StampKind, by_line: &str, author: &str, free: bool, view: &mut DocView) -> bool {
    let PageToolContext { resp, xf, ptr, page, info, .. } = cx;
    let (Some(p), Some(page_info)) = (ptr.within(xf.rect), info.pages.get(page)) else { return false };
    view.cursor.claim(Layer::ToolArea, egui::CursorIcon::Crosshair);
    if !(free && resp.clicked()) {
        return false;
    }
    let (vx, vy) = xf.screen_to_view(p);
    let (w, h) = kind.size();
    let a = page_info.view_to_user((f64::from(vx) - w / 2.0) as f32, (f64::from(vy) - h / 2.0) as f32);
    let b = page_info.view_to_user((f64::from(vx) + w / 2.0) as f32, (f64::from(vy) + h / 2.0) as f32);
    let rect = [f64::from(a[0].min(b[0])), f64::from(a[1].min(b[1])), f64::from(a[0].max(b[0])), f64::from(a[1].max(b[1]))];
    let by = (kind.group() == pdfcraft_engine::StampGroup::Dynamic).then(|| by_line.to_owned());
    let shape = pdfcraft_engine::Shape::Stamp { rect, stamp: kind, by };
    crate::canvas::queue(
        &mut view.pending_edit,
        pdfcraft_engine::Edit::AddAnnotation(pdfcraft_engine::NewAnnotation {
            page,
            style: pdfcraft_engine::Style::default_for(&shape),
            shape,
            contents: String::new(),
            author: author.to_owned(),
        }),
    );
    true
}

/// A custom stamp on one page: a click that nobody holds (`free`) places `stamp` centred on it, at
/// its natural size (the engine sizes it), with its `line` filled in now (#1741). `true` once one
/// is placed.
pub(crate) fn place_custom(
    cx: PageToolContext<'_>,
    stamp: &CustomStamp,
    line: &Option<String>,
    author: &str,
    free: bool,
    view: &mut DocView,
) -> bool {
    let PageToolContext { resp, xf, ptr, page, info, .. } = cx;
    let (Some(p), Some(page_info)) = (ptr.within(xf.rect), info.pages.get(page)) else { return false };
    view.cursor.claim(Layer::ToolArea, egui::CursorIcon::Crosshair);
    if !(free && resp.clicked()) {
        return false;
    }
    let (vx, vy) = xf.screen_to_view(p);
    let u = page_info.view_to_user(vx, vy);
    let (x, y) = (f64::from(u[0]), f64::from(u[1]));
    crate::canvas::queue(
        &mut view.pending_edit,
        pdfcraft_engine::Edit::AddCustomStamp {
            page,
            rect: [x, y, x, y],
            name: stamp.name.clone(),
            file: pdfcraft_engine::MarkFile { name: stamp.file.clone(), bytes: stamp.data.clone(), page: stamp.page },
            author: author.to_owned(),
            line: line.clone(),
        },
    );
    true
}

/// The Create Custom Stamp dialog: the chosen file, its category and name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StampDraft {
    pub file: String,
    pub data: Arc<Vec<u8>>,
    pub category: String,
    pub name: String,
    /// Add a line filled in when the stamp is placed, and its template.
    pub dynamic: bool,
    pub line: String,
}

pub(crate) fn create_body(ui: &mut egui::Ui, app: &mut PdfCraftApp, t: &Tokens) -> (bool, bool) {
    let categories: Vec<String> = {
        let mut c: Vec<String> = app.custom_stamps.iter().map(|s| s.category.clone()).collect();
        c.sort();
        c.dedup();
        c
    };
    let d = &mut app.stamp_draft;
    ui.label(egui::RichText::new(tl!("Create Custom Stamp")).font(theme::semibold(18.0)));
    ui.add_space(8.0);
    ui.label(egui::RichText::new(crate::i18n::fmt(tl!("From {file}"), &[("file", &d.file)])).color(t.text_muted));
    ui.add_space(8.0);
    egui::Grid::new("stamp-create").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
        let l = ui.label(tl!("Category:"));
        ui.horizontal(|ui| {
            ui.add(crate::widgets::line(&mut d.category).desired_width(200.0).hint_text(tl!("e.g. My stamps"))).labelled_by(l.id);
            if !categories.is_empty() {
                craft_ui::ComboBox::from_id_salt("stamp-categories").selected_text("").width(24.0).show_ui(ui, |ui| {
                    for c in &categories {
                        if ui.selectable_label(d.category == *c, c).clicked() {
                            d.category = c.clone();
                        }
                    }
                });
            }
        });
        ui.end_row();
        let l = ui.label(tl!("Name:"));
        ui.add(crate::widgets::line(&mut d.name).desired_width(200.0)).labelled_by(l.id);
        ui.end_row();
    });
    ui.add_space(8.0);
    // A dynamic stamp (#1741): a line under the picture, filled in when it is placed.
    ui.add(widgets::checkbox(&mut d.dynamic, tl!("Add a line filled in when the stamp is placed")));
    if d.dynamic {
        ui.add(crate::widgets::line(&mut d.line).desired_width(320.0).char_limit(pdfcraft_engine::MAX_STAMP_LINE));
        ui.label(egui::RichText::new(tl!("{name}, {date} and {time} become your name, the date and the time.")).small().color(t.text_muted));
    }
    ui.add_space(12.0);
    let ok = !d.category.trim().is_empty() && !d.name.trim().is_empty() && (!d.dynamic || !d.line.trim().is_empty());
    let (mut save, mut cancel) = (false, false);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if ui.add_enabled_ui(ok, |ui| widgets::pill_button(ui, tl!("OK"), true)).inner.clicked() {
            save = true;
        }
        if widgets::pill_button(ui, tl!("Cancel"), false).clicked() {
            cancel = true;
        }
    });
    (save, cancel)
}

/// The Custom stamps section of the stamps palette.
pub(crate) fn palette_section(app: &mut PdfCraftApp, ui: &mut egui::Ui, t: &Tokens) {
    widgets::section_title(ui, tl!("Custom"));
    let mut remove = None;
    let mut notice = false;
    let mut categories: Vec<String> = app.custom_stamps.iter().map(|s| s.category.clone()).collect();
    categories.sort();
    categories.dedup();
    for c in categories {
        ui.label(egui::RichText::new(&c).small().color(t.text_muted));
        for (i, s) in app.custom_stamps.iter().enumerate().filter(|(_, s)| s.category == c) {
            let active = app.quick_tool == QuickTool::CustomStamp(i);
            let unavailable = s.unavailable();
            // An unavailable stamp stays clickable, so its menu can still delete it.
            let label = if unavailable { egui::RichText::new(s.name.as_str()).color(t.text_muted) } else { egui::RichText::new(s.name.as_str()) };
            let mut resp = ui.add(egui::Button::selectable(active && !unavailable, label).min_size(egui::vec2(ui.available_width(), 28.0)));
            if unavailable {
                resp = resp.on_hover_text(tl!(UNAVAILABLE_STAMP));
            }
            if resp.clicked() {
                if unavailable {
                    notice = true;
                } else {
                    app.quick_tool = QuickTool::CustomStamp(i);
                }
            }
            resp.context_menu(|ui| {
                let delete = ui
                    .add_enabled(!app.read_only_settings, egui::Button::new(tl!("Delete stamp")))
                    .on_disabled_hover_text(tl!("Custom stamps can only be changed in the primary PdfCraft window."));
                if delete.clicked() {
                    remove = Some(i);
                    ui.close();
                }
            });
        }
    }
    if notice {
        app.notify_tr(UNAVAILABLE_STAMP);
    }
    if let Some(i) = remove
        && !app.read_only_settings
    {
        app.custom_stamps.remove(i);
        app.quick_tool = QuickTool::Select;
    }
    ui.add_space(4.0);
    let create = ui.add_enabled_ui(!app.read_only_settings, |ui| widgets::pill_button(ui, tl!("Create custom stamp…"), false)).inner;
    if create
        .on_hover_text(tl!("From a PDF page or an image"))
        .on_disabled_hover_text(tl!("Custom stamps can only be changed in the primary PdfCraft window."))
        .clicked()
    {
        app.pick_stamp_file();
    }
}

impl PdfCraftApp {
    /// Create ▸ choose a PDF or an image for a new custom stamp.
    pub(crate) fn pick_stamp_file(&mut self) {
        if self.read_only_settings {
            self.notify_tr("Custom stamps can only be changed in the primary PdfCraft window.");
            return;
        }
        let read = |app: &mut Self, path: std::path::PathBuf| match std::fs::read(&path) {
            Ok(bytes) => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                app.start_custom_stamp(name, bytes);
            }
            Err(e) => app.notify_fmt("Couldn't read {name}: {e}", &[("name", &path.display().to_string()), ("e", &e.to_string())]),
        };
        match self.save_override.clone() {
            Some(p) if [".png", ".jpg", ".pdf"].iter().any(|e| p.ends_with(e)) => read(self, p.into()),
            Some(_) => {}
            None => {
                let dialog = rfd::AsyncFileDialog::new()
                    .add_filter(tl!("PDF or image"), &["pdf", "png", "jpg", "jpeg", "tif", "tiff", "bmp"])
                    .set_title(tl!("Select a file for the stamp"));
                self.ask_one(crate::pickers::Ask::File(dialog), None, read);
            }
        }
    }

    /// Open the Create Custom Stamp dialog for a file.
    pub fn start_custom_stamp(&mut self, file: String, bytes: Vec<u8>) {
        if self.read_only_settings {
            self.notify_tr("Custom stamps can only be changed in the primary PdfCraft window.");
            return;
        }
        if bytes.len() > MAX_STAMP_BYTES {
            self.notify_fmt("{file} is too large for a stamp (at most {n} MB)", &[("file", &file), ("n", &(MAX_STAMP_BYTES >> 20).to_string())]);
            return;
        }
        let bytes = Arc::new(bytes);
        if self.refuse_removed_image(&file, &bytes) {
            return;
        }
        let name = file.rsplit_once('.').map_or(file.as_str(), |(s, _)| s).to_string();
        let category = self.custom_stamps.last().map(|s| s.category.clone()).unwrap_or_else(|| tl!("My stamps").into());
        self.stamp_draft = crate::stamps_ui::StampDraft { file, data: bytes, category, name, dynamic: false, line: DEFAULT_LINE.into() };
        self.dialog = Some(Dialog::CreateStamp);
    }

    /// Save the dialog's stamp in the library and choose it.
    pub(crate) fn save_custom_stamp(&mut self) {
        if self.read_only_settings {
            self.stamp_draft = Default::default();
            self.notify_tr("Custom stamps can only be changed in the primary PdfCraft window.");
            return;
        }
        let d = std::mem::take(&mut self.stamp_draft);
        let line = d.dynamic.then(|| d.line.trim().to_string()).filter(|l| !l.is_empty());
        let mut stamp = CustomStamp {
            category: d.category.trim().into(),
            name: d.name.trim().into(),
            file: d.file,
            page: 0,
            data: d.data,
            line,
            checked: Checked::default(),
        };
        stamp.classify();
        self.custom_stamps.push(stamp);
        self.quick_tool = QuickTool::CustomStamp(self.custom_stamps.len() - 1);
    }
}

/// The custom stamps for `persist` (kept small: base64 of each file).
pub(crate) fn encode(stamps: &[CustomStamp]) -> serde_json::Value {
    serde_json::to_value(stamps).unwrap_or_default()
}

/// Read stamps back; malformed entries are dropped. Each stamp's format is checked here, once.
pub(crate) fn decode(v: &serde_json::Value) -> Vec<CustomStamp> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| serde_json::from_value::<CustomStamp>(x.clone()).ok())
                .filter(|s| s.data.len() <= MAX_STAMP_BYTES)
                .map(|mut s| {
                    s.classify();
                    s
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Loaded and created stamps carry their format check, so the library reads it instead of
    /// opening the bytes each frame; bytes swapped without a new check are checked afresh.
    #[test]
    fn stamps_are_classified_once_when_loaded_or_created() {
        let gif = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;".to_vec();
        let mut stamp = CustomStamp {
            category: "Old".into(),
            name: "seal".into(),
            file: "seal.gif".into(),
            page: 0,
            data: Arc::new(gif),
            line: None,
            checked: Checked::default(),
        };
        let loaded = decode(&encode(std::slice::from_ref(&stamp)));
        assert!(loaded[0].is_classified() && loaded[0].unavailable());
        assert_eq!(loaded[0], stamp, "the cache is no part of the stamp");
        stamp.classify();
        assert!(stamp.unavailable());
        stamp.data = Arc::new(b"%PDF-1.7".to_vec());
        assert!(!stamp.is_classified() && !stamp.unavailable(), "new bytes are checked, not answered from the old");

        let mut app = crate::PdfCraftApp::new();
        app.stamp_draft = StampDraft { file: "a.png".into(), data: Arc::new(b"\x89PNG\r\n\x1a\n".to_vec()), ..StampDraft::default() };
        app.save_custom_stamp();
        assert!(app.custom_stamps[0].is_classified() && !app.custom_stamps[0].unavailable());

        // Read-only secondary windows block adding custom stamps and inform the user instead of
        // silently discarding them on exit.
        app.read_only_settings = true;
        app.start_custom_stamp("b.png".into(), b"\x89PNG\r\n\x1a\n".to_vec());
        assert!(app.dialog.is_none());
        assert_eq!(app.custom_stamps.len(), 1);
        assert!(app.toast.is_some());
    }
}
