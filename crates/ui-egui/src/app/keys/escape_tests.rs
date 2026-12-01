//! Esc in full screen ends one thing at a time: whatever the pages hold that Escape cancels,
//! closes or deselects goes first and full screen stays; the Esc that finds nothing leaves.

use egui_kittest::Harness;

use crate::comments::{CommentTool, Gesture};
use crate::{PdfCraftApp, QuickTool};

/// The document a case needs: the form, or a page that is one picture.
#[derive(Clone, Copy, PartialEq)]
enum Doc {
    Form,
    Picture,
    /// A line of text, and a note with its pop-up open.
    Note,
}

const NOTE: &str = "%PDF-1.7
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj
3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Annots [4 0 R 5 0 R] /Contents 6 0 R /Resources << /Font << /F1 7 0 R >> >> >> endobj
4 0 obj << /Type /Annot /Subtype /Text /Rect [20 160 40 180] /T (Alpha) /Contents (First) /Popup 5 0 R /Open true >> endobj
5 0 obj << /Type /Annot /Subtype /Popup /Rect [60 10 280 150] /Parent 4 0 R /Open true >> endobj
6 0 obj << /Length 37 >> stream
BT /F1 12 Tf 100 175 Td (Hello) Tj ET
endstream endobj
7 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj
trailer << /Root 1 0 R >>
%%EOF";

fn harness() -> Harness<'static, PdfCraftApp> {
    harness_on(Doc::Form)
}

fn harness_on(doc: Doc) -> Harness<'static, PdfCraftApp> {
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        match doc {
            Doc::Form => app.open_bytes("form.pdf", None, include_bytes!("../../../tests/data/form.pdf").to_vec()).unwrap(),
            Doc::Note => app.open_bytes("note.pdf", None, NOTE.as_bytes().to_vec()).unwrap(),
            Doc::Picture => {
                let mut png = Vec::new();
                let picture = image::RgbImage::from_pixel(80, 40, image::Rgb([200, 40, 40]));
                picture.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
                app.open_bytes("picture.png", None, png).unwrap()
            }
        };
        app.set_option("left", "closed").unwrap();
        app.set_option("panel", "none").unwrap();
        app
    });
    h.run_steps(8);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::L);
    h.run_steps(6);
    assert!(h.state().full_screen, "the harness is in full screen");
    page_comes_in(&mut h);
    h
}

/// Waits until full screen shows its page, which the render workers may be slow with: before
/// that the page takes no pointer, so no press can be set up on it.
fn page_comes_in(h: &mut Harness<'static, PdfCraftApp>) {
    let shown = |app: &PdfCraftApp| app.views[0].presenter.settled_on(app.views[0].current);
    for _ in 0..2000 {
        if shown(h.state()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        h.step();
    }
    assert!(shown(h.state()), "the page never came in");
}

/// What the pages hold, and whether they still hold it.
struct Case {
    name: &'static str,
    doc: Doc,
    set: fn(&mut Harness<'static, PdfCraftApp>),
    held: fn(&PdfCraftApp) -> bool,
}

fn copied_comments() -> Gesture {
    Gesture::Place { xfdf: String::new(), bounds: [0.0, 0.0, 20.0, 20.0], count: 1, outlines: Vec::new() }
}

/// The middle of the first page, in user space.
fn page_middle(app: &PdfCraftApp) -> [f64; 2] {
    let page = &app.session.get(app.views[0].id).unwrap().info.pages[0];
    [f64::from(page.width) / 2.0, f64::from(page.height) / 2.0]
}

/// A note or text box being written in the middle of the page, with the keyboard (`focus`) or
/// after a click elsewhere took it.
fn open_composer(h: &mut Harness<'static, PdfCraftApp>, kind: crate::comments::ComposerKind, focus: bool) {
    let at = page_middle(h.state());
    h.state_mut().views[0].comments.composer = Some(crate::comments::Composer { page: 0, at, kind, text: "typed".into(), focus });
}

fn added_text(app: &mut PdfCraftApp) {
    let text = pdfcraft_engine::AddedText { rect: [40.0, 195.0, 140.0, 210.0], text: "Added".into(), ..Default::default() };
    assert!(app.apply_edit(pdfcraft_engine::Edit::AddText { page: 0, text }));
}

fn text_draft() -> crate::content_ui::TextDraft {
    crate::content_ui::TextDraft {
        page: 0,
        index: None,
        rect: [40.0, 195.0, 140.0, 210.0],
        text: "typed".into(),
        style: crate::content_ui::default_style(),
        focus: true,
        selection: None,
        typing_from: None,
    }
}

/// Edit text, with the first paragraph open in its text box.
fn rewrite_paragraph(app: &mut PdfCraftApp) {
    app.quick_tool = QuickTool::EditText;
    let doc = app.session.get(app.views[0].id).unwrap();
    let mut editor = crate::edit_text_ui::LineEditor::typing_on(doc, 0, 0, "typed").expect("the page has a paragraph");
    editor.focus = true;
    app.views[0].line_editor = Some(editor);
}

/// The picture of [`Doc::Picture`], as the engine lists it.
fn picture(app: &PdfCraftApp) -> pdfcraft_engine::PageImage {
    app.session.get(app.views[0].id).unwrap().page_images(0)[0].clone()
}

/// Every page gesture and mode the check names that can be set up without a pointer session of
/// its own. One row each: a new one in `PdfCraftApp::pages_take_escape` gets its row here.
const CASES: &[Case] = &[
    Case {
        doc: Doc::Form,
        name: "copied comments on the pointer",
        set: |h| h.state_mut().views[0].comments.gesture = Some(copied_comments()),
        held: |app| app.views[0].comments.gesture.is_some(),
    },
    Case {
        doc: Doc::Form,
        name: "a polygon being drawn",
        set: |h| {
            let app = h.state_mut();
            app.quick_tool = QuickTool::Comment(CommentTool::Polygon);
            app.views[0].comments.gesture = Some(Gesture::Draw { page: 0, tool: CommentTool::Polygon, points: vec![[100.0, 100.0], [150.0, 120.0]] });
        },
        held: |app| app.views[0].comments.gesture.is_some(),
    },
    Case {
        doc: Doc::Form,
        name: "a comment tool",
        set: |h| h.state_mut().quick_tool = QuickTool::Comment(CommentTool::Note),
        held: |app| app.quick_tool != QuickTool::Select,
    },
    Case {
        doc: Doc::Form,
        name: "a Fill & Sign tool",
        set: |h| h.state_mut().quick_tool = QuickTool::Fill(crate::fill_sign::FillTool::Check),
        held: |app| app.quick_tool != QuickTool::Select,
    },
    Case {
        doc: Doc::Form,
        name: "the signature tool",
        set: |h| h.state_mut().quick_tool = QuickTool::Fill(crate::fill_sign::FillTool::Signature),
        held: |app| app.quick_tool != QuickTool::Select,
    },
    Case {
        doc: Doc::Form,
        name: "Fill & Sign text being typed",
        set: |h| {
            h.state_mut().views[0].fill_text = Some(crate::fill_sign::TypeBox {
                page: 0,
                at: [100.0, 500.0],
                text: "typed".into(),
                size: 12.0,
                color: [0.0, 0.0, 0.0],
                border: crate::fill_sign::TextBorder::NONE,
                focus: true,
            });
        },
        held: |app| app.views[0].fill_text.is_some(),
    },
    Case {
        doc: Doc::Form,
        name: "fields selected in Prepare a form",
        set: |h| {
            let app = h.state_mut();
            let name = app.session.get(app.views[0].id).and_then(|d| d.form.first().map(|f| f.name.clone())).expect("the form has a field");
            app.quick_tool = QuickTool::Field(crate::prepare::FieldTool::Text);
            app.views[0].prepare.selected = Some((name, 0));
        },
        held: |app| app.views[0].prepare.selected.is_some(),
    },
    Case {
        doc: Doc::Form,
        name: "a measurement begun",
        set: |h| {
            let app = h.state_mut();
            app.quick_tool = QuickTool::Measure(crate::measure_ui::Tool::Distance);
            let measure = &mut app.views[0].measure;
            measure.tool = Some(crate::measure_ui::Tool::Distance);
            measure.page = Some(0);
            measure.points = vec![[100.0, 100.0]];
        },
        held: |app| !app.views[0].measure.points.is_empty(),
    },
    Case {
        doc: Doc::Form,
        name: "a press held on the page",
        // The Hand tool's, which selects nothing for Esc to drop instead.
        set: |h| {
            h.state_mut().quick_tool = QuickTool::Hand;
            h.run_steps(1);
            let at = h.state().views[0].viewport_rect().center();
            h.event(egui::Event::PointerMoved(at));
            h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
        },
        held: |app| !app.views[0].press_cancelled,
    },
    Case {
        doc: Doc::Form,
        name: "pages selected in the page grid",
        set: |h| {
            let view = &mut h.state_mut().views[0];
            view.organize = true;
            view.selected.insert(0);
        },
        held: |app| !app.views[0].selected.is_empty(),
    },
    Case {
        doc: Doc::Form,
        name: "a note being written",
        set: |h| open_composer(h, crate::comments::ComposerKind::Note, true),
        held: |app| app.views[0].comments.composer.is_some(),
    },
    Case {
        doc: Doc::Form,
        name: "a text box being written, without the keyboard",
        set: |h| open_composer(h, crate::comments::ComposerKind::TextBox { size: None }, false),
        held: |app| app.views[0].comments.composer.is_some(),
    },
    Case {
        doc: Doc::Form,
        name: "a selected comment",
        set: |h| {
            let app = h.state_mut();
            let shape = pdfcraft_engine::Shape::Rectangle { rect: [10.0, 10.0, 50.0, 50.0] };
            let style = pdfcraft_engine::Style::default_for(&shape);
            let new = pdfcraft_engine::NewAnnotation { page: 0, shape, style, contents: String::new(), author: String::new() };
            assert!(app.apply_edit(pdfcraft_engine::Edit::AddAnnotation(new)));
            let doc = app.session.get(app.views[0].id).unwrap();
            let index = doc.info.annotations.iter().rfind(|a| a.page == 0 && a.subtype == "Square").expect("the comment is there").index;
            app.views[0].comments.select_only((0, index));
        },
        held: |app| app.views[0].comments.selected.is_some(),
    },
    Case {
        doc: Doc::Form,
        name: "a selected link",
        set: |h| {
            let app = h.state_mut();
            let (action, style) = (pdfcraft_engine::LinkAction::Uri("https://example.org".into()), pdfcraft_engine::LinkStyle::default());
            assert!(app.apply_edit(pdfcraft_engine::Edit::AddLink { page: 0, rect: [10.0, 10.0, 80.0, 30.0], action, style }));
            let index = app.session.get(app.views[0].id).unwrap().links().last().expect("the link is there").index;
            app.quick_tool = QuickTool::Link;
            app.views[0].links.selected = Some((0, index));
        },
        held: |app| app.views[0].links.selected.is_some(),
    },
    Case {
        doc: Doc::Form,
        name: "selected added text",
        set: |h| {
            let app = h.state_mut();
            added_text(app);
            app.quick_tool = QuickTool::AddText;
            app.views[0].content.selected = Some((0, 0));
        },
        held: |app| app.views[0].content.selected.is_some(),
    },
    Case {
        doc: Doc::Form,
        name: "added text being typed",
        set: |h| {
            let app = h.state_mut();
            app.quick_tool = QuickTool::AddText;
            app.views[0].content.draft = Some(text_draft());
        },
        held: |app| app.views[0].content.draft.is_some(),
    },
    Case {
        doc: Doc::Note,
        name: "a paragraph selected with Edit text",
        // As Esc leaves it selected on closing its text box.
        set: |h| {
            rewrite_paragraph(h.state_mut());
            h.run_steps(2);
            h.key_press(egui::Key::Escape);
            h.run_steps(1);
        },
        held: |app| app.views[0].objects.selection().is_some(),
    },
    Case {
        doc: Doc::Note,
        name: "a paragraph being rewritten",
        set: |h| rewrite_paragraph(h.state_mut()),
        held: |app| app.views[0].line_editor.is_some(),
    },
    Case {
        doc: Doc::Picture,
        name: "a picture being cropped",
        set: |h| {
            let app = h.state_mut();
            let image = picture(app);
            app.quick_tool = QuickTool::EditText;
            let crop = Some(crate::edit_text_ui::CropMode::new(image.visible_rect.unwrap_or(image.rect)));
            app.views[0].image_selection = Some(crate::edit_text_ui::ImageSelection { crop, ..crate::edit_text_ui::ImageSelection::at(0, 0) });
        },
        held: |app| app.views[0].image_selection.as_ref().is_some_and(|s| s.crop.is_some()),
    },
    Case {
        doc: Doc::Picture,
        name: "a picture picked to copy",
        set: |h| {
            let app = h.state_mut();
            let image = picture(app);
            let generation = app.session.get(app.views[0].id).unwrap().edit_generation();
            let rect = crate::canvas::image_selectable_bounds(&image);
            app.views[0].picked_image = Some(crate::image_pick::PickedImage { page: 0, index: 0, rect, generation });
        },
        held: |app| app.views[0].picked_image.is_some(),
    },
    Case {
        doc: Doc::Form,
        name: "an area selection in Prepare a form",
        set: |h| {
            let app = h.state_mut();
            app.left = crate::LeftPanel::Tool("form");
            app.left_open = true;
            h.run_steps(2);
            page_comes_in(h);
            // The page's corner, where no field is.
            let from = h.state().views[0].page_screen_rect(0).expect("on screen").left_top() + egui::vec2(6.0, 6.0);
            h.event(egui::Event::PointerMoved(from));
            h.event(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
            h.run_steps(1);
            h.event(egui::Event::PointerMoved(from + egui::vec2(30.0, 30.0)));
        },
        held: |app| app.views[0].prepare.escape_work().0,
    },
    Case { doc: Doc::Form, name: "selected text", set: |h| h.state_mut().views[0].all_text = true, held: |app| app.views[0].all_text },
    Case { doc: Doc::Form, name: "the find bar", set: |h| h.state_mut().views[0].open_find(), held: |app| app.views[0].find.is_some() },
];

/// The first Esc ends what the pages hold and full screen stays; Esc leaves full screen once
/// nothing is left (a tool that was in use takes one more Esc: one step back per press). The Esc
/// that was to let copied comments go left full screen instead, with the comments still on the
/// pointer; so it did with a tool, a measurement, a press, a selection.
#[test]
fn esc_in_full_screen_ends_what_the_pages_hold_first() {
    let mut wrong = Vec::new();
    for case in CASES {
        let mut h = harness_on(case.doc);
        (case.set)(&mut h);
        h.run_steps(2);
        if !(case.held)(h.state()) {
            wrong.push(format!("{}: could not be set up", case.name));
            continue;
        }
        if !h.state().pages_take_escape(&h.ctx) {
            wrong.push(format!("{}: the check does not name it", case.name));
        }
        h.key_press(egui::Key::Escape);
        h.run_steps(3);
        if (case.held)(h.state()) {
            wrong.push(format!("{}: the first Esc did not end it", case.name));
        }
        if !h.state().full_screen {
            wrong.push(format!("{}: the first Esc left full screen", case.name));
        }
        // Then Esc leaves: at once, or after the steps back that are left (the tool).
        let mut presses = 0;
        while h.state().full_screen && presses < 3 {
            h.key_press(egui::Key::Escape);
            h.run_steps(3);
            presses += 1;
        }
        if h.state().full_screen {
            wrong.push(format!("{}: Esc never left full screen", case.name));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The same while full screen has its page still coming in (a page turned to, or one the renderer
/// is slow with): the page takes no pointer then, and Esc still ends what the pages hold. A
/// measurement and a picture's crop stayed, and full screen left instead.
#[test]
fn esc_in_full_screen_ends_what_the_pages_hold_while_the_page_comes_in() {
    let mut wrong = Vec::new();
    for case in CASES {
        let mut h = harness_on(case.doc);
        (case.set)(&mut h);
        h.run_steps(2);
        if !(case.held)(h.state()) {
            wrong.push(format!("{}: could not be set up", case.name));
            continue;
        }
        h.state_mut().views[0].presenter = Default::default();
        h.key_press(egui::Key::Escape);
        h.run_steps(1);
        if (case.held)(h.state()) {
            wrong.push(format!("{}: the first Esc did not end it", case.name));
        }
        h.run_steps(2);
        if !h.state().full_screen {
            wrong.push(format!("{}: the first Esc left full screen", case.name));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A press begun in the frame of the Esc, right after the release of one that Esc cancelled
/// before: the new press is the pages', the Esc cancels it, and full screen stays.
#[test]
fn esc_with_a_fresh_press_after_a_cancelled_one_cancels_the_press() {
    let mut h = harness();
    h.state_mut().quick_tool = QuickTool::Hand;
    h.run_steps(1);
    let at = h.state().views[0].viewport_rect().center();
    let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    let escape = egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
    let frame = |h: &mut Harness<'static, PdfCraftApp>, events: Vec<egui::Event>| {
        h.input_mut().events.extend(events);
        h.step();
    };
    frame(&mut h, vec![egui::Event::PointerMoved(at), button(true)]);
    frame(&mut h, vec![escape.clone()]);
    assert!(h.state().views[0].press_cancelled && h.state().full_screen);
    assert_eq!(h.state().views[0].presses_cancelled, 1);
    frame(&mut h, vec![button(false), button(true), escape.clone()]);
    assert_eq!(h.state().views[0].presses_cancelled, 2, "the fresh press was cancelled");
    assert!(h.state().full_screen, "and the Esc did nothing else");
    frame(&mut h, vec![escape]);
    assert!(!h.state().full_screen, "nothing is left to cancel");
}

/// Whatever the pages hold, however it was put there, Esc never does nothing: either something on
/// the pages ends, or full screen is left. A state the check named that no Escape handling ended
/// kept full screen for good, the one key that leaves it doing nothing at all.
#[test]
fn an_esc_that_ends_nothing_leaves_full_screen() {
    struct Stuck {
        name: &'static str,
        set: fn(&mut PdfCraftApp),
    }
    // Named by the check, with nothing drawn to end it; and two that are not the document's.
    let stuck = [
        Stuck {
            name: "a note whose card is scrolled out of the window",
            set: |app| {
                let kind = crate::comments::ComposerKind::Note;
                app.views[0].comments.composer =
                    Some(crate::comments::Composer { page: 0, at: [-4000.0, -4000.0], kind, text: "typed".into(), focus: true });
            },
        },
        Stuck { name: "a comment that is not there", set: |app| app.views[0].comments.select_only((0, 9999)) },
        Stuck { name: "a picked picture that is not there", set: |app| app.views[0].pending_pick = Some((7, [0.0, 0.0], 0)) },
    ];
    let mut wrong = Vec::new();
    for case in stuck {
        let mut h = harness();
        (case.set)(h.state_mut());
        // No frame in between: the state is as the Esc finds it.
        let mut presses = 0;
        while h.state().full_screen && presses < 4 {
            let before = h.state().escape_work(&h.ctx, None);
            h.key_press(egui::Key::Escape);
            h.run_steps(3);
            presses += 1;
            if h.state().full_screen && h.state().escape_work(&h.ctx, None) == before {
                wrong.push(format!("{}: Esc ended nothing and left full screen on", case.name));
                break;
            }
        }
        if h.state().full_screen {
            wrong.push(format!("{}: {presses} Esc did not leave full screen", case.name));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A text field that has the keyboard takes Esc first, as it does outside full screen: a pop-up
/// note's text, which nothing on the pages names, gives the keyboard up and full screen stays;
/// the next Esc leaves. The one Esc used to do both.
#[test]
fn esc_in_full_screen_goes_to_the_field_with_the_keyboard_first() {
    let mut h = harness_on(Doc::Note);
    use egui_kittest::kittest::Queryable as _;
    h.get_by_label("Add a comment").focus();
    h.run_steps(3);
    assert!(h.ctx.text_edit_focused(), "the pop-up's text has the keyboard");
    assert!(h.state().full_screen, "the click in the pop-up leaves full screen on");
    assert!(h.state().pages_take_escape(&h.ctx), "the field takes Esc");
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert!(!h.ctx.egui_wants_keyboard_input(), "Esc took the keyboard from the field");
    assert!(h.state().full_screen, "and full screen stays");
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert!(!h.state().full_screen, "the next Esc leaves full screen");
}

/// With nothing on the pages, the first Esc leaves full screen, whatever tool that Escape does
/// not drop is in use: a stamp, a field or a signature's area among them, which Escape leaves in
/// hand outside full screen too.
#[test]
fn esc_in_full_screen_leaves_when_the_pages_hold_nothing() {
    let tools = [
        QuickTool::Select,
        QuickTool::Hand,
        QuickTool::Redact,
        QuickTool::Link,
        QuickTool::EditText,
        QuickTool::Crop,
        QuickTool::Stamp(pdfcraft_engine::StampKind::Approved),
        QuickTool::Field(crate::prepare::FieldTool::Text),
        QuickTool::SignArea { certify: false },
    ];
    for tool in tools {
        let mut h = harness();
        h.state_mut().quick_tool = tool;
        h.run_steps(2);
        assert!(!h.state().pages_take_escape(&h.ctx), "{tool:?}");
        h.key_press(egui::Key::Escape);
        h.run_steps(3);
        assert!(!h.state().full_screen, "{tool:?}: the first Esc leaves full screen");
    }
}
