use super::{Color32, CornerRadius, DocInfo, DocView, PdfCraftApp, Pos2, Rect, Sense, SnapshotKind, Stroke, Tokens, icons, vec2};

/// Whether `p` lies in the bottom-left quadrant of `area`, where the page size shows (#1855).
pub(super) fn in_size_hint_zone(area: Rect, p: Pos2) -> bool {
    p.x >= area.min.x && p.x < area.center().x && p.y > area.center().y && p.y <= area.max.y
}

/// The current page's size, floating at the bottom-left of the document area while the pointer is
/// in that quadrant, as Acrobat does. Same formatter and unit as Document Properties.
pub(super) fn page_size_hint(
    view: &DocView,
    info: &DocInfo,
    units: crate::units::Unit,
    area: Rect,
    unobstructed: bool,
    ui: &mut egui::Ui,
    t: &Tokens,
) {
    let Some(page) = info.pages.get(view.current) else { return };
    let inside = unobstructed && ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| in_size_hint_zone(area, p));
    if !inside {
        return;
    }
    let text = units.size(f64::from(page.width), f64::from(page.height));
    egui::Area::new(egui::Id::unique("page-size-hint"))
        .order(egui::Order::Foreground)
        .interactable(false)
        .pivot(egui::Align2::LEFT_BOTTOM)
        .fixed_pos(area.left_bottom() + vec2(14.0, -14.0))
        .show(ui.ctx(), |ui| {
            egui::Frame::NONE
                .fill(t.card)
                .stroke(Stroke::new(1.0, t.border))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.add(egui::Label::new(egui::RichText::new(text).color(t.text)).selectable(false));
                });
        });
}

/// What the notice bar's buttons ask for.
pub(super) enum Notice {
    /// Reload the file that changed on disk, dropping unsaved changes.
    Reload,
    Security,
    Signatures,
    Repairs,
    /// Highlight fields was turned on or off.
    FieldHighlights(bool),
    /// Unlock… (enter the permissions password).
    Unlock,
    /// Close this historical snapshot tab (View signed version / View revision).
    Close,
    /// Stop showing the secured-document notice, in every document (#4035).
    HideSecured,
    /// Lock the placed signatures into the page (#2149).
    LockSignatures,
}

/// The notice bar above the pages: a file changed on disk first, then what a historical
/// snapshot is, then pages cut at the renderer's limits, then the offer to lock a signature just
/// placed, then the signature status bar, a form's scripts having been turned off, security,
/// forms and warnings. None in full screen.
#[allow(clippy::too_many_arguments)]
pub(super) fn notices(
    view: &mut DocView,
    doc: &pdfcraft_engine::Document,
    secured: bool,
    repaired: bool,
    lock_offer: bool,
    signed: Option<(&str, Color32, &str, String)>,
    ui: &mut egui::Ui,
    t: &Tokens,
) -> Option<Notice> {
    // Full screen shows the page and nothing else (#1459), so the notice bar above the pages waits
    // until it is left; filling the screen, a bar would push the page past its bottom (#576).
    if view.presentation.is_some() {
        return None;
    }
    let info = &doc.info;
    // The file changed on disk while this document has unsaved changes (#431): ask before
    // replacing it, ahead of every other notice.
    if view.disk_changed {
        let mut reload = false;
        egui::Frame::NONE.fill(t.accent_soft).inner_margin(egui::Margin::symmetric(14, 7)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add(icons::image("rotate-cw", 16.0, t.accent_text));
                ui.label(
                    egui::RichText::new(tl!(
                        "This file changed on disk. Reload shows the new version and drops your unsaved changes; Save replaces it with this version."
                    ))
                    .color(t.text),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if icons::button(ui, "x", 22.0, false, tl!("Dismiss")).clicked() {
                        view.disk_changed = false;
                    }
                    reload = crate::widgets::pill_button(ui, tl!("Reload"), false).clicked();
                });
            });
        });
        // An XFA form still says it is one while the file's question waits.
        xfa_beside(view, doc, ui, t);
        return reload.then_some(Notice::Reload);
    }
    // A historical snapshot (View signed version / View revision): what it is, above the
    // signature and security bars, so the tab is never mistaken for the live document.
    if let Some(snap) = view.snapshot.as_ref() {
        let mut close = false;
        let text = if snap.kind == SnapshotKind::SignedVersion {
            crate::i18n::fmt(
                tl!("You are viewing the signed version of “{from}” (revision {rev}). It is a snapshot: changes here won't affect the original."),
                &[("from", &snap.from), ("rev", &snap.revision.to_string())],
            )
        } else {
            crate::i18n::fmt(
                tl!("You are viewing revision {rev} of “{from}”. It is a snapshot: changes here won't affect the original."),
                &[("rev", &snap.revision.to_string()), ("from", &snap.from)],
            )
        };
        notice_bar(ui, t, "clock", t.accent_text, text, |ui| {
            if crate::widgets::pill_button(ui, tl!("Close"), true).clicked() {
                close = true;
            }
        });
        if close {
            return Some(Notice::Close);
        }
    }
    // Content cut at the renderer's limits (#623): what is missing is not visible, so the page
    // is named in a bar of its own, which the signature, form and security bars below can't
    // replace and dismissing them doesn't hide. Dismissing it covers the pages cut so far: a
    // page found cut later shows it again.
    if view.cut_pages.iter().any(|p| !view.cut_notice_dismissed.contains(p)) {
        cut_pages_bar(view, ui, t);
    }
    // Typing that lost its place to a change made through the other view: shown until the
    // person has copied or dismissed it, ahead of the bars that return below.
    if !view.stranded.is_empty() {
        stranded_bar(view, ui, t);
    }
    if view.password_discarded {
        let text =
            tl!("What was typed in a password field was discarded, as the field was removed, closed or locked, or could no longer be identified.");
        notice_bar(ui, t, "triangle-alert", t.accent_text, text.to_string(), |ui| {
            if icons::button(ui, "x", 22.0, false, tl!("Dismiss")).clicked() {
                view.password_discarded = false;
            }
        });
    }
    // A signature just placed with Fill & Sign is a comment others can move (#2149): offer to
    // lock it into the page now. `lock_offer` is false for a digitally signed document.
    if lock_offer && !view.lock_offer_dismissed {
        let mut lock = false;
        notice_bar(ui, t, "lock", t.accent_text, tl!("Signature added. Others can move it until it's locked.").to_string(), |ui| {
            if icons::button(ui, "x", 22.0, false, tl!("Dismiss")).clicked() {
                view.lock_offer_dismissed = true;
            }
            if crate::widgets::pill_button(ui, tl!("Lock now"), true).clicked() {
                lock = true;
            }
        });
        if lock {
            return Some(Notice::LockSignatures);
        }
    }
    if let Some((icon, color, template, arg)) = signed {
        // A signed XFA form still says it is one: filling it changes only its AcroForm.
        xfa_beside(view, doc, ui, t);
        let mut open = false;
        notice_bar(ui, t, icon, color, crate::i18n::fmt(tl!(template), &[("by", &arg)]), |ui| {
            if crate::widgets::pill_button(ui, tl!("Signature panel"), false).clicked() {
                open = true;
            }
        });
        return open.then_some(Notice::Signatures);
    }
    if view.notice_dismissed {
        return None;
    }
    let mut open_security = false;
    let mut unlock = false;
    let mut hide_secured = false;
    let mut open_repairs = false;
    let mut toggled = None;
    let form = xfa_bar(doc);
    let form = if form.is_some() {
        form
    } else if info.fields.iter().any(|f| f.kind != pdfcraft_render::FieldKind::PushButton) {
        // Push buttons alone (LaTeX `animate` frames, navigation buttons) leave nothing to fill in.
        Some((
            "text-cursor-input",
            crate::i18n::fmt(tl!("This document contains {n} interactive form fields."), &[("n", &info.fields.len().to_string())]),
            true,
        ))
    } else {
        None
    };
    let msg = if secured {
        // A secured form still says what it is, and keeps Highlight fields: the security
        // sentence follows the form's.
        let security = tl!("This document is secured. Some changes are restricted by its security settings.");
        Some(match form {
            Some((icon, text, fields)) => (icon, format!("{text} {security}"), fields),
            None => ("lock", security.to_string(), false),
        })
    } else if form.is_some() {
        form
    } else if repaired {
        Some(("bandage", tl!("This file was damaged and has been repaired. Saving keeps the repaired version.").to_string(), false))
    } else if !info.warnings.is_empty() {
        Some(("triangle-alert", info.warnings[0].clone(), false))
    } else {
        None
    };
    let (icon, text, fields) = msg?;
    notice_bar(ui, t, icon, t.accent_text, text, |ui| {
        if icons::button(ui, "x", 22.0, false, tl!("Dismiss")).clicked() {
            view.notice_dismissed = true;
        }
        if fields {
            let label = if view.highlight_fields { tl!("Hide field highlights") } else { tl!("Highlight fields") };
            if crate::widgets::pill_button(ui, label, view.highlight_fields).clicked() {
                view.highlight_fields = !view.highlight_fields;
                toggled = Some(Notice::FieldHighlights(view.highlight_fields));
            }
        }
        if secured && crate::widgets::pill_button(ui, tl!("Security settings"), false).clicked() {
            open_security = true;
        }
        if secured && doc.can_unlock() && crate::widgets::pill_button(ui, tl!("Unlock…"), true).clicked() {
            unlock = true;
        }
        if secured && crate::widgets::pill_button(ui, tl!("Don't show again"), false).clicked() {
            hide_secured = true;
        }
        if repaired && !secured && info.fields.is_empty() && crate::widgets::pill_button(ui, tl!("Details"), false).clicked() {
            open_repairs = true;
        }
    });
    if open_repairs {
        return Some(Notice::Repairs);
    }
    if unlock {
        return Some(Notice::Unlock);
    }
    if hide_secured {
        return Some(Notice::HideSecured);
    }
    open_security.then_some(Notice::Security).or(toggled)
}

/// The XFA form's notice in a bar of its own, beside a bar that takes the notice bar's place (the
/// signature status, a file changed on disk): what mPDF does not support is said whatever else
/// is. Dismissing it is dismissing the document's notice.
fn xfa_beside(view: &mut DocView, doc: &pdfcraft_engine::Document, ui: &mut egui::Ui, t: &Tokens) {
    if view.notice_dismissed {
        return;
    }
    let Some((icon, text, _)) = xfa_bar(doc) else { return };
    notice_bar(ui, t, icon, t.accent_text, text, |ui| {
        if icons::button(ui, "x", 22.0, false, tl!("Dismiss")).clicked() {
            view.notice_dismissed = true;
        }
    });
}

/// What the notice bar says of the document's XFA form, if it has one: an icon, the sentence
/// (with the first few things an earlier layout left out) and whether the form has fields to
/// highlight. Shown whatever else the bar shows (a signature's status too).
fn xfa_bar(doc: &pdfcraft_engine::Document) -> Option<(&'static str, String, bool)> {
    // What the document is as a form, if it is one: what the bar says first, secured or not. An
    // XFA form is not supported: a dynamic one shows the file's placeholder page or its fallback
    // AcroForm, a static one fills as an ordinary form while its XFA data stays as it was.
    let form = doc.xfa_form().map(|form| {
        let icon = if form == pdfcraft_engine::XfaForm::Static { "text-cursor-input" } else { "triangle-alert" };
        // A placeholder page has no fields; a static form whose pages alone are the form has
        // none to highlight either.
        let fields = form != pdfcraft_engine::XfaForm::Placeholder && !doc.info.fields.is_empty();
        (icon, crate::xfa_text::notice(form).to_string(), fields)
    });
    // What an earlier PdfCraft layout of the form recorded it left out: the first few, after the
    // notice (Document Properties lists them all).
    form.map(|(icon, text, fields)| {
        let left_out: Vec<&str> = doc.xfa_layout_warnings().collect();
        if left_out.is_empty() {
            return (icon, text, fields);
        }
        let mut list = left_out.iter().take(3).copied().collect::<Vec<_>>().join("; ");
        if left_out.len() > 3 {
            list.push_str("; …");
        }
        (icon, format!("{text} {}", crate::xfa_text::layout_left_out(&list)), fields)
    })
}

/// The bar naming the pages whose content was cut at the renderer's limits (#623).
fn cut_pages_bar(view: &mut DocView, ui: &mut egui::Ui, t: &Tokens) {
    let Some(&first) = view.cut_pages.iter().next() else { return };
    let page = first.saturating_add(1).to_string();
    let n = view.cut_pages.len();
    let text = if n == 1 {
        crate::i18n::fmt(
            tl!("Page {page} holds more content than PdfCraft can read: part of it isn't drawn, and only part of its text can be found or copied."),
            &[("page", &page)],
        )
    } else {
        crate::i18n::fmt(
            tl!(
                "{n} pages hold more content than PdfCraft can read, page {page} first: parts of them aren't drawn, and only part of their text can be found or copied."
            ),
            &[("n", &n.to_string()), ("page", &page)],
        )
    };
    let mut dismiss = false;
    notice_bar(ui, t, "triangle-alert", t.accent_text, text, |ui| {
        dismiss = icons::button(ui, "x", 22.0, false, tl!("Dismiss")).clicked();
    });
    if dismiss {
        view.cut_notice_dismissed.extend(view.cut_pages.iter().copied());
    }
}

/// What was typed in this view and could not stay where it was typed (`DocView::stranded`):
/// the oldest first, with its text, which Copy text puts on the clipboard. It is in no
/// document, so the bar stays until it is dismissed, and Dismiss asks first when it was not
/// copied.
fn stranded_bar(view: &mut DocView, ui: &mut egui::Ui, t: &Tokens) {
    /// As much of the text as the bar quotes; Copy text takes all of it.
    const SHOWN: usize = 120;
    let waiting = view.stranded.len();
    let plenty = crate::page_moves::is_plenty(&view.stranded);
    let Some(first) = view.stranded.first_mut() else { return };
    let mut shown: String = first.text.chars().take(SHOWN).collect();
    if shown.len() < first.text.len() {
        shown.push('…');
    }
    let mut text = crate::i18n::fmt(
        tl!(
            "What you were typing on was removed, closed or locked, or could no longer be identified, so your text was not added to the document: “{text}”"
        ),
        &[("text", &shown)],
    );
    if waiting > 1 {
        text.push(' ');
        text.push_str(&crate::i18n::fmt(tl!("(1 of {n})"), &[("n", &waiting.to_string())]));
    }
    if plenty {
        text.push(' ');
        text.push_str(crate::i18n::t(crate::editing::loose::TOO_MUCH));
    }
    let (mut copy, mut dismiss) = (false, false);
    if first.discard_asked {
        let mut keep = false;
        notice_bar(ui, t, "triangle-alert", t.accent_text, text, |ui| {
            dismiss = crate::widgets::pill_button(ui, tl!("Discard text"), false).clicked();
            keep = crate::widgets::pill_button(ui, tl!("Keep"), false).clicked();
        });
        if keep {
            first.discard_asked = false;
        }
        if dismiss {
            view.stranded.remove(0);
        }
        return;
    }
    notice_bar(ui, t, "triangle-alert", t.accent_text, text, |ui| {
        dismiss = icons::button(ui, "x", 22.0, false, tl!("Dismiss")).clicked();
        copy = crate::widgets::pill_button(ui, tl!("Copy text"), false).clicked();
    });
    if copy {
        ui.ctx().copy_text(first.text.clone());
        first.copied = true;
    }
    if dismiss {
        if first.copied {
            view.stranded.remove(0);
        } else {
            first.discard_asked = true;
        }
    }
}

/// One notice bar: an icon and a message on the left, `buttons` (added right to left) on the
/// right. The buttons are laid out first, so the message only gets the width they leave: it
/// wraps there (or, when very little is left, is cut short with the full text on hover) instead
/// of running under the buttons and past the document area into the side panel (#785). The
/// buttons are centred on a row of button height, and the message's first line is centred on
/// the same row; a wrapped message grows the bar downwards.
fn notice_bar(ui: &mut egui::Ui, t: &Tokens, icon: &str, icon_color: Color32, text: String, buttons: impl FnOnce(&mut egui::Ui)) {
    const ROW: f32 = 28.0;
    const ICON: f32 = 16.0;
    /// Content width below which the buttons stack under the message.
    const STACK_BELOW: f32 = 200.0;
    /// Content width under which stacking is not tried: the message would wrap to a column of a
    /// few characters, thousands of points tall, and push the hotbar off the screen. Such a width
    /// is below the smallest supported window, so the single row stays as it was.
    const STACK_ABOVE: f32 = 100.0;
    egui::Frame::NONE.fill(t.accent_soft).inner_margin(egui::Margin::symmetric(14, 7)).show(ui, |ui| {
        let width = ui.available_width();
        if (STACK_ABOVE..STACK_BELOW).contains(&width) {
            // A narrow document area (a half-width window): the message takes the full width and
            // the buttons sit on a row of their own below it, rather than squeezing it to nothing.
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
                let (slot, _) = ui.allocate_exact_size(vec2(ICON, ICON), Sense::hover());
                icons::paint(ui, Rect::from_center_size(slot.center(), vec2(ICON, ICON)), icon, ICON, icon_color);
                ui.add(egui::Label::new(egui::RichText::new(text).color(t.text)).wrap());
            });
            // The buttons wrap onto further rows when even the full width is too narrow for them all.
            ui.allocate_ui_with_layout(vec2(width, ROW), egui::Layout::right_to_left(egui::Align::Center).with_main_wrap(true), |ui| {
                ui.set_min_height(ROW);
                buttons(ui);
            });
            return;
        }
        ui.allocate_ui_with_layout(vec2(width, ROW), egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.set_min_height(ROW);
            buttons(ui);
            let rest = ui.available_width().max(0.0);
            ui.allocate_ui_with_layout(vec2(rest, ROW), egui::Layout::top_down(egui::Align::Min), |ui| {
                let font = egui::TextStyle::Body.resolve(ui.style());
                let line = ui.fonts_mut(|f| f.row_height(&font)).max(ICON);
                ui.add_space(((ROW - line) / 2.0).max(0.0));
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
                    let (slot, _) = ui.allocate_exact_size(vec2(ICON, line), Sense::hover());
                    icons::paint(ui, Rect::from_center_size(slot.center(), vec2(ICON, ICON)), icon, ICON, icon_color);
                    let label = egui::Label::new(egui::RichText::new(text).color(t.text));
                    // Wrapping into a sliver would stack the message a few letters per line.
                    ui.add(if ui.available_width() >= 120.0 { label.wrap() } else { label.truncate() });
                });
            });
        });
    });
}

/// The bar's narrowest form: one 32 pt button, 6 pt margins and a 1 pt border each side.
pub(crate) const QUICK_BAR_WIDTH: f32 = 46.0;
pub(crate) const QUICK_BAR_EDGE: f32 = 14.0;

/// How far from the side panel the quick-action bar stands, given the width of the margin between
/// the panel and the page and the bar's own width: centred in the margin when it holds the bar,
/// else 14 pt in (a page filling the width). With no page on screen the caller passes a margin of 0,
/// which is 14 pt too.
pub(crate) fn quick_bar_offset(margin: f32, width: f32) -> f32 {
    // shortcut: centred in at most 100 pt of margin, so a wide margin keeps the bar by the panel.
    // `f32::min` returns the other operand for NaN, which would pass the fit check below.
    let margin = if margin.is_nan() { 0.0 } else { margin.min(100.0) };
    if margin >= width + 2.0 * 8.0 { (margin - width) / 2.0 } else { QUICK_BAR_EDGE }
}

/// The unified quick-action bar and hotbar in the margin or docked to an edge.
pub(super) fn quick_bar(app: &mut PdfCraftApp, area: Rect, page_left: Option<f32>, ui: &mut egui::Ui) {
    crate::hotbar::show(app, area, page_left, ui);
}

#[cfg(test)]
mod tests {
    use super::quick_bar_offset;

    #[test]
    fn the_quick_bar_centres_in_the_margin_that_holds_it() {
        assert_eq!(quick_bar_offset(72.0, 46.0), 13.0);
        assert_eq!(quick_bar_offset(62.0, 46.0), 8.0);
        // A wide margin centres in its first 100 pt, not all of it.
        assert_eq!(quick_bar_offset(400.0, 46.0), 27.0);
    }

    #[test]
    fn the_margin_that_just_holds_the_bar_centres_and_a_point_less_does_not() {
        // 46 pt of bar and 8 pt to spare each side: 62 pt.
        assert_eq!(quick_bar_offset(62.0, 46.0), 8.0);
        assert_eq!(quick_bar_offset(61.0, 46.0), 14.0);
        assert_eq!(quick_bar_offset(1000.0, 46.0), 27.0);
    }

    #[test]
    fn a_wider_quick_bar_centres_by_its_own_width_and_needs_a_wider_margin() {
        // A 70 pt bar centres by that, and 72 pt no longer holds it.
        assert_eq!(quick_bar_offset(120.0, 70.0), 15.0);
        assert_eq!(quick_bar_offset(72.0, 70.0), 14.0);
    }

    #[test]
    fn the_quick_bar_keeps_14_pt_in_when_the_margin_cannot_hold_it() {
        for margin in [61.9, 30.0, 0.0, -50.0, f32::NEG_INFINITY, f32::NAN] {
            assert_eq!(quick_bar_offset(margin, 46.0), 14.0, "{margin}");
        }
    }
}
