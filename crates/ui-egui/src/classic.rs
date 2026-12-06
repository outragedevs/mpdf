//! Klassisch: the window arranged as office staff knew it from older desktop PDF editors — a menu
//! bar, one fixed toolbar row, a tool row with Close while a tool is open, page navigation on the
//! left and a strip of tools on the right (`docs/superpowers/specs/2026-12-06-classic-layout-design.md`).
//!
//! The other arrangement, Modern, is the one drawn by `chrome.rs` and `side_panels.rs`. Both use
//! the same panels, tools, commands and menus; Klassisch only places them differently, so every
//! command stays reachable whichever is chosen (`tests::every_modern_command_is_reachable_in_classic`).

use serde::{Deserialize, Serialize};

use crate::{LeftPanel, PdfCraftApp, QuickTool};

pub(crate) mod look;
pub(crate) mod panes;
pub(crate) mod tool_row;
pub(crate) mod toolbar;

/// Preferences ▸ Layout: how the window is arranged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiLayout {
    /// Menu bar, fixed toolbar, tool row, navigation left, tools right. What an installation gets
    /// unless its settings say otherwise.
    #[default]
    Classic,
    /// The mode bar, the Tools pane, the rail and the floating quick-action bar.
    Modern,
}

impl UiLayout {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "classic" => Some(Self::Classic),
            "modern" => Some(Self::Modern),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::Modern => "modern",
        }
    }

    /// The name shown in Preferences and the View menu, in the interface language.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Classic => tl!("Classic"),
            Self::Modern => tl!("Modern"),
        }
    }
}

/// The right tool pane's default entries, in order: [`pdfcraft_engine::catalog::ToolGroup::id`]s.
pub(crate) const PANE_TOOLS: &[&str] = &["create", "combine", "edit", "export", "organize", "comment", "fill_sign", "scan", "protect", "stamp"];

impl PdfCraftApp {
    /// The app as the desktop program starts it, before its saved settings are read: Klassisch,
    /// unless [`Self::restore`] finds another choice stored. [`Self::new`] keeps Modern, the
    /// arrangement the library's own tests drive.
    pub fn installed() -> Self {
        let mut app = Self::new();
        app.ui_layout = UiLayout::Classic;
        app
    }

    /// Whether the window is arranged as Klassisch.
    pub fn classic(&self) -> bool {
        self.ui_layout == UiLayout::Classic
    }

    /// Klassisch's menu row shows: the in-window menus (not the native macOS menu bar), unless F9
    /// or the document in the active tab hides them.
    pub(crate) fn classic_menu_shown(&self) -> bool {
        self.native_menu.is_none() && !self.classic_menu_hidden && !self.hidden_interface().menubar
    }

    /// Whether tool `panel` is open and at work. Modern: while its panel shows in the Tools pane.
    /// Klassisch: while [`Self::classic_tools_at_work`], the pane expanded or collapsed. The one test for every "is this tool in use" question.
    pub fn tool_in_use(&self, panel: LeftPanel) -> bool {
        self.left == panel && if self.classic() { self.classic_tools_at_work() } else { self.left_open }
    }

    /// The tool whose row shows under the toolbar: an open tool's catalog group, or Organize pages
    /// while the page grid shows however it was opened (View ▸ Organize pages too).
    pub(crate) fn classic_open_tool(&self) -> Option<&'static pdfcraft_engine::catalog::ToolGroup> {
        if self.active.and_then(|i| self.views.get(i)).is_some_and(|v| v.organize) {
            return pdfcraft_engine::catalog::group("organize");
        }
        match self.left {
            LeftPanel::Tool(id) => pdfcraft_engine::catalog::group(id),
            LeftPanel::CalculationOrder => pdfcraft_engine::catalog::group("form"),
            LeftPanel::AllTools => None,
        }
    }

    /// The tool row's Close (and Esc on the page): the tool closes and the plain view returns —
    /// the page grid of Organize pages closes, an editing tool applies what is open and puts
    /// itself down, and Select is the tool again.
    pub(crate) fn close_classic_tool(&mut self) {
        self.put_down_classic_tool();
        self.left = LeftPanel::AllTools;
        self.enter_mode(crate::Mode::AllTools);
    }

    /// Put down what the open tool left in hand: the page grid, the form preview and its pointer
    /// tool (Hand stays, it isn't any tool's). Space held for the hand gives back Select when let
    /// go, not the tool put down.
    pub(crate) fn put_down_classic_tool(&mut self) {
        if self.space_hand.is_some() {
            self.space_hand = Some(QuickTool::Select);
        }
        if let Some(view) = self.active.and_then(|i| self.views.get_mut(i)) {
            view.organize = false;
        }
        self.form_preview = false;
        if matches!(self.quick_tool, QuickTool::EditText | QuickTool::AddText) {
            self.put_down_edit_text();
        } else if self.quick_tool != QuickTool::Hand {
            self.quick_tool = QuickTool::Select;
        }
    }

    /// `ui-layout` on the control channel and Preferences ▸ Layout. Switching keeps every pane's
    /// state; only the arrangement changes.
    pub(crate) fn set_ui_layout(&mut self, layout: UiLayout) {
        if self.ui_layout == layout {
            return;
        }
        self.ui_layout = layout;
        // The floating bar's tools window belongs to the arrangement it was opened in.
        self.hotbar.close_picker();
    }
}

/// The menu row's height.
pub(crate) const MENU_ROW: f32 = 28.0;

/// Klassisch's menu bar: a row of its own above the tabs (below them when the tab strip is the
/// window's title bar).
pub(crate) fn menu_row(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    let look = look::Look::of(&crate::theme::Tokens::get(ui.ctx()));
    egui::Panel::top("classic_menu_row")
        .exact_size(MENU_ROW)
        .frame(egui::Frame::NONE.fill(look.menu).inner_margin(egui::Margin::symmetric(6, 0)))
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| app.menu_bar_ui(ui));
        });
}

/// Draw Klassisch's bars above the page: the menus, the tabs, and for a document the toolbar and
/// the open tool's row. Returns nothing; the side areas follow in `side_panels::show`.
pub(crate) fn top_bars(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    // With an own title bar (GNOME's header bar, the integrated macOS title bar) the tab strip is
    // the window's top edge, as in Modern; otherwise the menus come first, as in classic editors.
    let title_first = app.draws_window_frame() || (cfg!(target_os = "macos") && app.integrated_titlebar);
    // The grid closed another way closes its tool, whether or not the pane that does so in Modern
    // is drawn (it may be collapsed to its strip).
    app.close_organize_with_its_grid();
    let before = app.active;
    if title_first {
        crate::chrome::tab_strip(app, ui);
    }
    if app.classic_menu_shown() {
        menu_row(app, ui);
    }
    if !title_first {
        crate::chrome::tab_strip(app, ui);
    }
    // Another document came to the front: its own hidden bars (Table 147) apply from the next
    // frame, which the menu row above the tabs couldn't see yet.
    if app.active != before {
        ui.ctx().request_repaint();
    }
    if app.classic_document_shown() && !app.hidden_interface().toolbar {
        toolbar::show(app, ui);
        // Read mode puts every tool down: no tool row then, though the tool stays chosen.
        if app.classic_tools_at_work() {
            tool_row::show(app, ui);
        }
    }
}

impl PdfCraftApp {
    /// Klassisch's open tool is at work while something of it shows: its document shows (not
    /// under the Werkzeuge tab), neither Read mode nor full screen has put the tools away, and its
    /// row (unless F8 or the document hides the toolbars) or its expanded panel (unless they hide
    /// the panels) is on screen. The one condition for Esc closing the tool and
    /// [`Self::tool_in_use`]; the row draws under it.
    pub(crate) fn classic_tools_at_work(&self) -> bool {
        let hidden = self.hidden_interface();
        let seen = !hidden.toolbar || (self.left_open && !hidden.window_ui);
        self.classic_document_shown() && self.mode != crate::Mode::Read && !self.full_screen && seen
    }

    /// A document's pages show (not Home, Combine files or the Werkzeuge tab): the toolbar, the
    /// tool row and the side areas belong to them.
    pub(crate) fn classic_document_shown(&self) -> bool {
        self.active.is_some() && !(self.mode == crate::Mode::AllTools && self.all_tools_full)
    }

    /// The tool pane shows (expanded or as its strip): beside a document, and on Home or the
    /// Combine files tab while a tool chosen on the Werkzeuge tab is open, whose panel asks for
    /// the file it works on.
    pub(crate) fn classic_tool_pane_shown(&self) -> bool {
        self.classic_document_shown() || self.active.is_none() && !self.all_tools_full && self.left != LeftPanel::AllTools
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;
