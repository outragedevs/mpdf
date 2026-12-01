//! Esc in full screen ends one thing at a time: whatever the pages hold that Escape cancels,
//! closes or deselects goes first and full screen stays; the Esc that finds nothing leaves.

use egui_kittest::Harness;

use crate::comments::{CommentTool, Gesture};
use crate::{PdfCraftApp, QuickTool};

fn harness() -> Harness<'static, PdfCraftApp> {
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.open_bytes("form.pdf", None, include_bytes!("../../../tests/data/form.pdf").to_vec()).unwrap();
        app.set_option("left", "closed").unwrap();
        app.set_option("panel", "none").unwrap();
        app
    });
    h.run_steps(8);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::L);
    h.run_steps(6);
    assert!(h.state().full_screen, "the harness is in full screen");
    h
}

/// What the pages hold, and whether they still hold it.
struct Case {
    name: &'static str,
    set: fn(&mut Harness<'static, PdfCraftApp>),
    held: fn(&PdfCraftApp) -> bool,
}

fn copied_comments() -> Gesture {
    Gesture::Place { xfdf: String::new(), bounds: [0.0, 0.0, 20.0, 20.0], count: 1, outlines: Vec::new() }
}

/// Every page gesture and mode the check names that can be set up without a pointer session of
/// its own. One row each: a new one in `PdfCraftApp::pages_take_escape` gets its row here.
const CASES: &[Case] = &[
    Case {
        name: "copied comments on the pointer",
        set: |h| h.state_mut().views[0].comments.gesture = Some(copied_comments()),
        held: |app| app.views[0].comments.gesture.is_some(),
    },
    Case {
        name: "a polygon being drawn",
        set: |h| {
            let app = h.state_mut();
            app.quick_tool = QuickTool::Comment(CommentTool::Polygon);
            app.views[0].comments.gesture = Some(Gesture::Draw { page: 0, tool: CommentTool::Polygon, points: vec![[100.0, 100.0], [150.0, 120.0]] });
        },
        held: |app| app.views[0].comments.gesture.is_some(),
    },
    Case {
        name: "a comment tool",
        set: |h| h.state_mut().quick_tool = QuickTool::Comment(CommentTool::Note),
        held: |app| app.quick_tool != QuickTool::Select,
    },
    Case {
        name: "a Fill & Sign tool",
        set: |h| h.state_mut().quick_tool = QuickTool::Fill(crate::fill_sign::FillTool::Check),
        held: |app| app.quick_tool != QuickTool::Select,
    },
    Case {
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
        name: "a press held on the page",
        set: |h| {
            let at = h.state().views[0].viewport_rect().center();
            h.event(egui::Event::PointerMoved(at));
            h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
        },
        held: |app| !app.views[0].press_cancelled,
    },
    Case {
        name: "pages selected in the page grid",
        set: |h| {
            let view = &mut h.state_mut().views[0];
            view.organize = true;
            view.selected.insert(0);
        },
        held: |app| !app.views[0].selected.is_empty(),
    },
    Case { name: "selected text", set: |h| h.state_mut().views[0].all_text = true, held: |app| app.views[0].all_text },
    Case { name: "the find bar", set: |h| h.state_mut().views[0].open_find(), held: |app| app.views[0].find.is_some() },
];

/// The first Esc ends what the pages hold and full screen stays; Esc leaves full screen once
/// nothing is left (a tool that was in use takes one more Esc: one step back per press). The Esc
/// that was to let copied comments go left full screen instead, with the comments still on the
/// pointer; so it did with a tool, a measurement, a press, a selection.
#[test]
fn esc_in_full_screen_ends_what_the_pages_hold_first() {
    let mut wrong = Vec::new();
    for case in CASES {
        let mut h = harness();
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

/// With nothing on the pages, the first Esc leaves full screen, whatever tool that Escape does
/// not drop is in use.
#[test]
fn esc_in_full_screen_leaves_when_the_pages_hold_nothing() {
    for tool in [QuickTool::Select, QuickTool::Hand, QuickTool::Redact, QuickTool::Link, QuickTool::EditText, QuickTool::Crop] {
        let mut h = harness();
        h.state_mut().quick_tool = tool;
        h.run_steps(2);
        assert!(!h.state().pages_take_escape(&h.ctx), "{tool:?}");
        h.key_press(egui::Key::Escape);
        h.run_steps(3);
        assert!(!h.state().full_screen, "{tool:?}: the first Esc leaves full screen");
    }
}
