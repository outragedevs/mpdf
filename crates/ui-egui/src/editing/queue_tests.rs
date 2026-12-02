//! What waits in the queue is made for what it was made for, or not at all: the field and widget
//! it was typed in or clicked on, the option picked, the comment, the page. Whatever came between
//! (another pane, Undo, a full save, a reload, the edit before it and its scripts).

use pdfcraft_engine::{DocId, Edit, FieldChange, FieldProps, FieldValue, FormField, NewField, Secret};

use crate::PdfCraftApp;

const NOTICE: &str = crate::canvas::NOT_DONE;

/// Two pages. On the first: a text field `a` whose validation runs `script`, a password field
/// `pin`, a list `list`, a list of several `many`, a drop-down `drop`, a check box `box`, a radio
/// group `group`, a push button `go` and two notes. On the second: a note and the text field
/// `far`.
fn form(script: &str) -> Vec<u8> {
    let widget = |page: usize, y: i32| format!("/Type /Annot /Subtype /Widget /Rect [20 {y} 200 {}] /P {page} 0 R /F 4", y + 20);
    let note = |page: usize, text: &str, y: i32| {
        format!("<< /Type /Annot /Subtype /Text /Rect [250 {y} 270 {}] /P {page} 0 R /Contents ({text}) >>", y + 20)
    };
    let options = "/Opt [[(x) (One)] [(x) (Two)] [(y) (Three)] [(z) (Four)]]";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R 6 0 R 7 0 R 8 0 R 9 0 R 10 0 R 11 0 R 14 0 R 15 0 R] /DA (/Helv 10 Tf 0 g) /DR << /Font << /Helv 16 0 R >> >> >> >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 300 400] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [5 0 R 6 0 R 7 0 R 8 0 R 9 0 R 10 0 R 12 0 R 13 0 R 14 0 R 17 0 R 18 0 R] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [15 0 R 19 0 R] >>".into(),
        format!("<< {} /FT /Tx /T (a) /AA << /V << /S /JavaScript /JS ({script}) >> >> >>", widget(3, 370)),
        format!("<< {} /FT /Tx /Ff 8192 /T (pin) >>", widget(3, 340)),
        format!("<< {} /FT /Ch /T (list) {options} >>", widget(3, 310)),
        format!("<< {} /FT /Ch /Ff 2097152 /T (many) {options} >>", widget(3, 280)),
        format!("<< {} /FT /Ch /Ff 131072 /T (drop) {options} >>", widget(3, 250)),
        format!("<< {} /FT /Btn /T (box) /AP << /N << /On 20 0 R /Off 20 0 R >> >> /AS /Off >>", widget(3, 220)),
        "<< /FT /Btn /Ff 32768 /T (group) /Kids [12 0 R 13 0 R] >>".into(),
        format!("<< {} /Parent 11 0 R /AP << /N << /A 20 0 R /Off 20 0 R >> >> /AS /Off >>", widget(3, 190)),
        format!("<< {} /Parent 11 0 R /AP << /N << /B 20 0 R /Off 20 0 R >> >> /AS /Off >>", widget(3, 160)),
        format!("<< {} /FT /Btn /Ff 65536 /T (go) /A << /S /JavaScript /JS (this.getField\\('far'\\).value = 'ran';) >> >>", widget(3, 130)),
        format!("<< {} /FT /Tx /T (far) >>", widget(4, 370)),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        note(3, "note 1", 300),
        note(3, "note 2", 200),
        note(4, "note 3", 300),
        "<< /Type /XObject /Subtype /Form /BBox [0 0 10 10] /Length 0 >> stream\n\nendstream".into(),
    ];
    let mut pdf = b"%PDF-1.7\n".to_vec();
    for (i, o) in objects.iter().enumerate() {
        pdf.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    pdf.extend_from_slice(b"trailer << /Root 1 0 R >>\n%%EOF");
    pdf
}

fn open(script: &str) -> (PdfCraftApp, DocId) {
    let mut app = PdfCraftApp::new();
    app.open_bytes("queue.pdf", None, form(script)).unwrap();
    let id = app.views[0].id;
    (app, id)
}

fn field<'a>(app: &'a PdfCraftApp, id: DocId, name: &str) -> &'a FormField {
    app.session.get(id).unwrap().form.iter().find(|f| f.name == name).unwrap()
}

fn value(app: &PdfCraftApp, id: DocId, name: &str) -> String {
    field(app, id, name).value.join(",")
}

/// The labels picked in `name`.
fn picked(app: &PdfCraftApp, id: DocId, name: &str) -> Vec<String> {
    let f = field(app, id, name);
    f.picked_in_order().into_iter().map(|i| f.options[i].1.clone()).collect()
}

fn set_aside(app: &PdfCraftApp) -> Vec<&str> {
    app.views[0].stranded.iter().map(|s| s.text.as_str()).collect()
}

/// Opens the editor of `name` with `text` typed, and closes it as a click elsewhere does.
fn type_into(app: &mut PdfCraftApp, id: DocId, name: &str, text: &str, close: bool) {
    let mut focus = crate::forms_ui::open_focus(field(app, id, name), 0);
    focus.text = text.into();
    app.views[0].forms.focus = Some(focus);
    if close {
        let form = app.session.get(id).unwrap().form.clone();
        crate::forms_ui::commit(&mut app.views[0], &form);
    }
}

fn queue(app: &mut PdfCraftApp, edit: Edit) {
    crate::canvas::queue(&mut app.views[0].pending_edit, edit);
}

fn set(name: &str, value: FieldValue) -> Edit {
    Edit::SetFieldValue { name: name.into(), value }
}

/// Another field in the place of `name`, with its name and kind.
fn replace(app: &mut PdfCraftApp, id: DocId, name: &str) {
    let f = field(app, id, name).clone();
    let labels = || f.options.iter().map(|(_, label)| label.clone()).collect::<Vec<_>>();
    use pdfcraft_engine::FormFieldKind as K;
    let kinds = match f.kind {
        K::Text => vec![NewField::Text { multiline: false }],
        K::CheckBox => vec![NewField::CheckBox],
        K::List => vec![NewField::List { options: labels(), multi: f.has(pdfcraft_engine::field_flags::MULTI_SELECT) }],
        K::Combo => vec![NewField::Combo { options: labels(), editable: false }],
        K::Radio => ["A", "B"].map(|export| NewField::Radio { group: Some(name.into()), export: export.into() }).to_vec(),
        _ => vec![NewField::Button { caption: "Go".into() }],
    };
    app.session.apply(id, Edit::DeleteField { name: name.into() }).unwrap();
    for (i, kind) in kinds.into_iter().enumerate() {
        let y = 20.0 + 30.0 * i as f64;
        app.session.apply(id, Edit::AddField { page: 1, rect: [20.0, y, 100.0, y + 20.0], kind, name: Some(name.into()) }).unwrap();
    }
    if f.has(pdfcraft_engine::field_flags::PASSWORD) {
        let props = FieldProps { flags: vec![(pdfcraft_engine::field_flags::PASSWORD, true)], ..Default::default() };
        app.session.apply(id, Edit::SetFieldProps { name: name.into(), props: Box::new(props) }).unwrap();
    }
}

fn save_full(app: &mut PdfCraftApp, id: DocId) {
    let bytes = app.session.save_full_bytes(id).unwrap();
    app.session.mark_saved(id, bytes, None).unwrap();
}

/// How a view comes to look at what it has waiting.
type Look = fn(&mut PdfCraftApp, DocId);
const LOOKS: [(&str, Look); 4] = [
    ("applied", |app, _| {
        app.process_pending_edits();
    }),
    ("the other view changed", |app, id| {
        let doc = app.session.get(id).unwrap();
        app.views[0].follow_document(doc);
        app.process_pending_edits();
    }),
    ("told of the change", |app, id| {
        let doc = app.session.get(id).unwrap();
        app.views[0].adopt(doc);
        app.process_pending_edits();
    }),
    ("saved", |app, id| {
        app.commit_typing_in(id);
    }),
];

/// Typing whose field was replaced by another of its name and kind is set aside, queued or still
/// in its editor; a password is discarded. The new field stays empty.
#[test]
fn typing_is_not_written_into_another_field_of_the_name() {
    for (how, look) in LOOKS {
        for queued in [true, false] {
            for saved in [false, true] {
                for (name, text) in [("a", "Ann"), ("pin", "secret")] {
                    let what = format!("{name}, {how}, queued {queued}, saved {saved}");
                    let (mut app, id) = open("");
                    type_into(&mut app, id, name, text, queued);
                    if saved {
                        save_full(&mut app, id);
                    }
                    replace(&mut app, id, name);
                    look(&mut app, id);
                    // An editor is closed at the latest when the document is saved.
                    app.commit_typing_in(id);
                    assert_eq!(value(&app, id, name), "", "{what}");
                    let view = &app.views[0];
                    assert!(view.pending_edit.is_none() && view.forms.focus.is_none() && view.forms.committed.is_none(), "{what}");
                    let expected = if name == "a" { vec!["Ann"] } else { vec![] };
                    assert_eq!((set_aside(&app), view.password_discarded), (expected, name == "pin"), "{what}");
                }
            }
        }
    }
}

/// The same field by another number (a full save) or at another version is the same field, and
/// takes what was typed.
#[test]
fn typing_stays_with_its_field() {
    type Change = fn(&mut PdfCraftApp, DocId);
    let changes: [(&str, Change); 7] = [
        ("nothing", |_, _| {}),
        ("a full save", save_full),
        ("another field filled in", |app, id| app.session.apply(id, set("far", FieldValue::Text("other".into()))).unwrap()),
        ("undo across a full save", |app, id| {
            app.session.apply(id, set("far", FieldValue::Text("other".into()))).unwrap();
            let doc = app.session.get(id).unwrap();
            app.views[0].adopt(doc);
            save_full(app, id);
            app.session.undo(id).unwrap();
        }),
        ("a second widget", |app, id| {
            for name in ["a", "pin"] {
                app.session.apply(id, Edit::DuplicateField { name: name.into(), pages: vec![1] }).unwrap();
            }
        }),
        ("a copy of its page", |app, id| app.session.apply(id, Edit::DuplicatePages { pages: vec![0], at: None }).unwrap()),
        ("a page before it", |app, id| app.session.apply(id, Edit::InsertBlankPage { at: 0, width: 300.0, height: 400.0 }).unwrap()),
    ];
    for (change, make) in changes {
        for (how, look) in LOOKS {
            for (name, text) in [("a", "Ann"), ("pin", "secret")] {
                let what = format!("{name}, {change}, {how}");
                let (mut app, id) = open("");
                // Objects that a rewrite leaves out, so that the others get other numbers.
                app.session.apply(id, Edit::DeleteField { name: "drop".into() }).unwrap();
                let doc = app.session.get(id).unwrap();
                app.views[0].adopt(doc);
                type_into(&mut app, id, name, text, true);
                make(&mut app, id);
                look(&mut app, id);
                assert_eq!(value(&app, id, name), text, "{what}");
                assert!(set_aside(&app).is_empty() && !app.views[0].password_discarded, "{what}");
            }
        }
    }
}

/// Undo of a field added frees its number, and a field added next of the same name has it.
#[test]
fn typing_is_not_written_into_a_field_with_the_number_of_one_undone() {
    let add = |app: &mut PdfCraftApp, id: DocId| {
        let kind = NewField::Text { multiline: false };
        app.session.apply(id, Edit::AddField { page: 1, rect: [20.0, 20.0, 100.0, 40.0], kind, name: Some("new".into()) }).unwrap();
        field(app, id, "new").obj
    };
    for (how, look) in LOOKS {
        for queued in [true, false] {
            let (mut app, id) = open("");
            let number = add(&mut app, id);
            let doc = app.session.get(id).unwrap();
            app.views[0].adopt(doc);
            type_into(&mut app, id, "new", "Ann", queued);
            app.session.undo(id).unwrap();
            assert_eq!(add(&mut app, id), number, "the two have one number");
            look(&mut app, id);
            app.commit_typing_in(id);
            assert_eq!((value(&app, id, "new").as_str(), set_aside(&app)), ("", vec!["Ann"]), "{how}, queued {queued}");
        }
    }
}

/// A click on a field that was replaced is not done on the one that has its name by then, and is
/// said not to be: whichever kind of field and whatever the click does.
#[test]
fn a_click_is_not_done_on_another_field_of_the_name() {
    let props = || Box::new(FieldProps { tooltip: Some("new".into()), ..Default::default() });
    let hide = || FieldChange { name: "box".into(), display: Some(1), ..Default::default() };
    let image = || std::sync::Arc::new(Vec::new());
    let clicks: Vec<(&str, Edit)> = vec![
        ("box", set("box", FieldValue::Check(true))),
        ("box", set("box", FieldValue::Text("On".into()))),
        ("box", set("box", FieldValue::Widget(0))),
        ("group", set("group", FieldValue::Widget(1))),
        ("group", set("group", FieldValue::Radio(None))),
        ("list", set("list", FieldValue::ChoiceIndices(vec![2]))),
        ("list", set("list", FieldValue::Choice(vec!["y".into()]))),
        ("many", set("many", FieldValue::ChoiceIndices(vec![2, 3]))),
        ("drop", set("drop", FieldValue::ChoiceIndices(vec![2]))),
        ("box", Edit::ResetForm { names: Some(vec!["a".into(), "box".into()]) }),
        ("box", Edit::Batch { label: "Hide a field".into(), edits: vec![Edit::ApplyScriptChanges { changes: vec![hide()] }] }),
        ("box", Edit::DeleteField { name: "box".into() }),
        ("group", Edit::DeleteWidget { name: "group".into(), widget: 1 }),
        ("box", Edit::SetFieldProps { name: "box".into(), props: props() }),
        ("box", Edit::DuplicateField { name: "box".into(), pages: vec![1] }),
        ("go", Edit::SetFieldImage { name: "go".into(), image: image() }),
        (
            "group",
            Edit::AddField {
                page: 0,
                rect: [20.0, 20.0, 40.0, 40.0],
                kind: NewField::Radio { group: Some("group".into()), export: "C".into() },
                name: None,
            },
        ),
    ];
    for (name, edit) in clicks {
        for (how, look) in LOOKS {
            let what = format!("{edit:?}, {how}");
            let (mut app, id) = open("");
            let field_of = field(&app, id, name);
            let trigger = (name.to_owned(), pdfcraft_engine::js::field_object_id(field_of.obj), 0);
            app.views[0].forms.triggers.push((trigger, pdfcraft_engine::FieldTrigger::MouseUp));
            queue(&mut app, edit.clone());
            replace(&mut app, id, name);
            let before = app.session.get(id).unwrap().form.clone();
            look(&mut app, id);
            let doc = app.session.get(id).unwrap();
            assert_eq!(*doc.form, *before, "{what}");
            let view = &app.views[0];
            assert!(view.pending_edit.is_none() && set_aside(&app).is_empty(), "{what}");
            assert_eq!(view.comments.notice, Some(NOTICE), "{what}");
            assert!(view.forms.triggers.is_empty(), "{what}");
        }
        // On the same field, whatever else changed, it is done.
        let (mut app, id) = open("");
        queue(&mut app, edit.clone());
        app.session.apply(id, set("far", FieldValue::Text("other".into()))).unwrap();
        save_full(&mut app, id);
        app.process_pending_edits();
        assert!(app.views[0].pending_edit.is_none() && app.views[0].comments.notice.is_none(), "{edit:?}");
    }
}

/// What is picked in `name` after a script gave it `items`, and nothing was clicked.
fn without(items: &str, name: &str) -> Vec<String> {
    let (mut app, id) = open(&format!("this.getField\\('{name}'\\).setItems\\([{items}]\\);"));
    type_into(&mut app, id, "a", "Ann", true);
    assert!(app.process_pending_edits());
    picked(&app, id, name)
}

/// What a script of the edit before does to the options of a list or drop-down: the pick is of
/// the option that was clicked, wherever it is by then, and no other.
#[test]
fn a_pick_is_of_the_option_clicked() {
    let same = "['One','x'],['Two','x'],['Three','y'],['Four','z']";
    let cases = [
        (same, 2, Some("Three")),
        ("['Four','z'],['Three','y'],['Two','x'],['One','x']", 2, Some("Three")),
        ("['Four','z'],['Three','y'],['Two','x'],['One','x']", 1, Some("Two")),
        ("['Four','z'],['Three','y'],['Two','x'],['One','x']", 0, Some("One")),
        ("['Zero','0'],['One','x'],['Two','x'],['Three','y'],['Four','z']", 2, Some("Three")),
        // Gone, or another export value or label in its place.
        ("['One','x'],['Two','x'],['Four','z']", 2, None),
        ("['One','x'],['Two','x'],['Three','other'],['Four','z']", 2, None),
        ("['One','x'],['Two','x'],['Other','y'],['Four','z']", 2, None),
        // Two of them by now.
        ("['One','x'],['Two','x'],['Three','y'],['Three','y']", 2, None),
    ];
    for name in ["list", "drop", "many"] {
        for (items, at, expected) in cases {
            let what = format!("{name}: {items}, {at}");
            let (mut app, id) = open(&format!("this.getField\\('{name}'\\).setItems\\([{items}]\\);"));
            type_into(&mut app, id, "a", "Ann", true);
            queue(&mut app, set(name, FieldValue::ChoiceIndices(vec![at])));
            let field_of = field(&app, id, name);
            let trigger = (name.to_owned(), pdfcraft_engine::js::field_object_id(field_of.obj), 0);
            app.views[0].forms.triggers.push((trigger, pdfcraft_engine::FieldTrigger::MouseUp));
            app.views[0].forms.list_anchor = Some((name.into(), 1));
            assert!(app.process_pending_edits(), "{what}: the typing was taken");
            assert_eq!(value(&app, id, "a"), "Ann", "{what}");
            assert_eq!(picked(&app, id, name), expected.map_or_else(|| without(items, name), |o| vec![o.to_owned()]), "{what}");
            let view = &app.views[0];
            assert_eq!(view.comments.notice, expected.is_none().then_some(NOTICE), "{what}");
            assert_eq!(view.forms.list_anchor.is_some(), items == same, "{what}");
        }
    }
    // Two options alike in both: the one that came as many-eth.
    let items = "['Last','Last'],['Same','Same'],['Same','Same']";
    let (mut app, id) = open(&format!("this.getField\\('list'\\).setItems\\([{items}]\\);"));
    let options: Vec<String> = ["Same", "Same", "Last"].map(str::to_owned).to_vec();
    app.session
        .apply(id, Edit::SetFieldProps { name: "list".into(), props: Box::new(FieldProps { options: Some(options), ..Default::default() }) })
        .unwrap();
    let doc = app.session.get(id).unwrap();
    app.views[0].adopt(doc);
    type_into(&mut app, id, "a", "Ann", true);
    queue(&mut app, set("list", FieldValue::ChoiceIndices(vec![1])));
    assert!(app.process_pending_edits());
    assert_eq!(field(&app, id, "list").selected, [2]);
}

/// The release of a click that did nothing does nothing: the trigger that waits goes with it.
#[test]
fn the_release_of_a_click_not_done_runs_nothing() {
    for (options, kept) in [(["One", "Two"], false), (["Two", "Three"], true)] {
        let (mut app, id) = open("");
        let set_options = |app: &mut PdfCraftApp, options: [&str; 2]| {
            let options = Some(options.map(str::to_owned).to_vec());
            app.session
                .apply(id, Edit::SetFieldProps { name: "list".into(), props: Box::new(FieldProps { options, ..Default::default() }) })
                .unwrap();
            let doc = app.session.get(id).unwrap();
            app.views[0].catch_up(doc);
        };
        set_options(&mut app, ["Three", "Four"]);
        let trigger = ("list".to_owned(), pdfcraft_engine::js::field_object_id(field(&app, id, "list").obj), 0);
        app.views[0].forms.triggers.push((trigger.clone(), pdfcraft_engine::FieldTrigger::MouseUp));
        app.views[0].forms.triggers.push((trigger, pdfcraft_engine::FieldTrigger::MouseExit));
        queue(&mut app, set("list", FieldValue::ChoiceIndices(vec![0])));
        set_options(&mut app, options);
        let view = &app.views[0];
        assert_eq!((view.pending_edit.is_some(), view.forms.triggers.len()), (kept, if kept { 2 } else { 1 }));
    }
}

/// A pick that goes by an export value (a same-name twin without the option) is of the same option.
#[test]
fn a_pick_by_value_is_of_the_option_that_had_it() {
    for (items, expected) in [("['Four','z'],['Three','y'],['One','x']", Some("Three")), ("['Other','y'],['Four','z']", None), ("['Four','z']", None)]
    {
        let (mut app, id) = open(&format!("this.getField\\('list'\\).setItems\\([{items}]\\);"));
        type_into(&mut app, id, "a", "Ann", true);
        queue(&mut app, set("list", FieldValue::Choice(vec!["y".into()])));
        assert!(app.process_pending_edits());
        assert_eq!(picked(&app, id, "list"), expected.map_or_else(|| without(items, "list"), |o| vec![o.to_owned()]), "{items}");
        assert_eq!(app.views[0].comments.notice, expected.is_none().then_some(NOTICE), "{items}");
    }
}

/// A click that adds to what is picked is not done on another selection.
#[test]
fn a_pick_that_adds_is_not_made_on_another_selection() {
    for (script, done) in [("this.getField\\('many'\\).value = 'z';", false), ("", true)] {
        let (mut app, id) = open(script);
        type_into(&mut app, id, "a", "Ann", true);
        queue(&mut app, set("many", FieldValue::ChoiceIndices(vec![1, 2])));
        assert!(app.process_pending_edits());
        let expected = if done { vec!["Two", "Three"] } else { vec!["Four"] };
        assert_eq!(picked(&app, id, "many"), expected);
        assert_eq!(app.views[0].comments.notice, (!done).then_some(NOTICE));
    }
}

fn annotation(app: &PdfCraftApp, id: DocId, text: &str) -> Option<(usize, usize)> {
    let doc = app.session.get(id).unwrap();
    doc.info.annotations.iter().find(|a| a.contents.as_deref() == Some(text)).map(|a| (a.page, a.index))
}

/// An edit of a comment is of that comment, wherever it is in the page's list by then, and is
/// not made when it is gone; text typed for it is set aside.
#[test]
fn an_edit_of_a_comment_is_of_that_comment() {
    let notes = |app: &PdfCraftApp, id: DocId| -> Vec<bool> { ["note 1", "note 2", "note 3"].map(|n| annotation(app, id, n).is_some()).to_vec() };
    for (how, look) in LOOKS {
        let (mut app, id) = open("");
        let [(page, first), (_, second)] = ["note 1", "note 2"].map(|n| annotation(&app, id, n).unwrap());
        assert_eq!(second, first + 1);
        queue(&mut app, Edit::DeleteAnnotation { page, index: second });
        app.session.apply(id, Edit::DeleteAnnotation { page, index: first }).unwrap();
        look(&mut app, id);
        assert_eq!(notes(&app, id), [false, false, true], "{how}");
        // Gone.
        let (mut app, id) = open("");
        queue(&mut app, Edit::SetAnnotationContents { page, index: first, text: "typed".into() });
        app.session.apply(id, Edit::DeleteAnnotation { page, index: first }).unwrap();
        look(&mut app, id);
        assert_eq!((notes(&app, id), set_aside(&app)), (vec![false, true, true], vec!["typed"]), "{how}");
    }
    // Two in one frame.
    let (mut app, id) = open("");
    let [(page, first), (_, second)] = ["note 1", "note 2"].map(|n| annotation(&app, id, n).unwrap());
    queue(&mut app, Edit::DeleteAnnotation { page, index: first });
    queue(&mut app, Edit::DeleteAnnotation { page, index: second });
    queue(&mut app, Edit::DeleteAnnotation { page, index: first });
    app.process_pending_edits();
    assert_eq!(notes(&app, id), [false, false, true]);
    assert_eq!(app.views[0].comments.notice, Some(NOTICE), "the first is gone by the third");
}

/// An edit of a page's content goes by places in it, and is made only while the content is as it
/// was; one that puts something on a page is made on its page.
#[test]
fn an_edit_of_the_content_is_not_made_on_other_content() {
    let text = |text: &str, y: f64| pdfcraft_engine::AddedText { rect: [40.0, y, 140.0, y + 15.0], text: text.into(), ..Default::default() };
    let texts = |app: &PdfCraftApp, id: DocId| -> Vec<(usize, String)> {
        let doc = app.session.get(id).unwrap();
        doc.added()
            .iter()
            .filter_map(|a| match &a.content {
                pdfcraft_engine::AddedContent::Text(t) => Some((a.page, t.text.clone())),
                _ => None,
            })
            .collect()
    };
    let setup = || {
        let (mut app, id) = open("");
        for (page, t) in [(0, "one"), (0, "two"), (1, "three")] {
            assert!(app.apply_edit(Edit::AddText { page, text: text(t, 20.0) }));
        }
        (app, id)
    };
    for (how, look) in LOOKS {
        // The page's content is another: nothing is deleted.
        let (mut app, id) = setup();
        queue(&mut app, Edit::DeleteContent { page: 0, index: 1 });
        app.session.apply(id, Edit::DeleteContent { page: 0, index: 0 }).unwrap();
        look(&mut app, id);
        assert_eq!(texts(&app, id), [(0, "two".into()), (1, "three".into())], "{how}");
        assert_eq!(app.views[0].comments.notice, Some(NOTICE), "{how}");
        // Another page's is: the edit is made, on its page.
        let (mut app, id) = setup();
        queue(&mut app, Edit::DeleteContent { page: 1, index: 0 });
        queue(&mut app, Edit::AddText { page: 1, text: text("four", 60.0) });
        app.session.apply(id, Edit::DeleteContent { page: 0, index: 0 }).unwrap();
        app.session.apply(id, Edit::InsertBlankPage { at: 0, width: 300.0, height: 400.0 }).unwrap();
        look(&mut app, id);
        assert_eq!(texts(&app, id), [(1, "two".into()), (2, "four".into())], "{how}");
        // What was typed for content that is another is set aside.
        let (mut app, id) = setup();
        let typed = pdfcraft_engine::AddedContent::Text(text("typed", 20.0));
        queue(&mut app, Edit::UpdateContent { page: 0, index: 1, content: typed });
        app.session.apply(id, Edit::DeleteContent { page: 0, index: 0 }).unwrap();
        look(&mut app, id);
        assert_eq!((texts(&app, id).len(), set_aside(&app)), (2, vec!["typed"]), "{how}");
    }
}

/// The file was reloaded: nothing waiting for the old one is done in the new one. What was typed
/// in a field is what the reload was confirmed to discard; any other click is said not to be done.
#[test]
fn nothing_waiting_is_done_in_a_reloaded_file() {
    for (edit, said) in [
        (set("box", FieldValue::Check(true)), false),
        (Edit::DeleteAnnotation { page: 0, index: 9 }, true),
        (Edit::RotatePages { pages: vec![0], degrees: 90 }, true),
        (Edit::SetInfo { key: "Title".into(), value: "t".into() }, true),
    ] {
        let (mut app, id) = open("");
        queue(&mut app, edit.clone());
        app.session.reload(id, std::sync::Arc::new(form(""))).unwrap();
        let doc = app.session.get(id).unwrap();
        app.views[0].reloaded(doc);
        assert!(app.views[0].pending_edit.is_none(), "{edit:?}");
        assert_eq!(app.views[0].comments.notice, said.then_some(NOTICE), "{edit:?}");
    }
}

/// A button's script is the clicked button's, not that of one that has its name once the typing
/// before it was taken.
#[test]
fn a_buttons_script_is_not_run_for_another_button() {
    for replaced in [false, true] {
        let (mut app, id) = open("");
        app.split_tab(0, false);
        app.settle_panes();
        app.active = Some(0);
        let identity = Some(pdfcraft_engine::js::field_object_id(field(&app, id, "go").obj));
        if replaced {
            let rect = [20.0, 20.0, 100.0, 40.0];
            let edits = vec![
                Edit::DeleteField { name: "go".into() },
                Edit::AddField { page: 1, rect, kind: NewField::Button { caption: "Go".into() }, name: Some("go".into()) },
            ];
            app.views[1].pending_edit = Some(Edit::Batch { label: "Replace".into(), edits });
        }
        app.run_button_script_target(id, "go", identity, "this.getField('far').value = 'ran';");
        assert_eq!(app.script_pending.is_some(), !replaced);
        assert_eq!(app.toast.as_ref().is_some_and(|t| t.0.contains("changed before this could be done")), replaced);
    }
}

/// And so is a link's: not run for another link in its place, and run where the link is now.
#[test]
fn a_links_script_is_not_run_for_what_is_in_its_place() {
    // The link clicked, the one deleted, and whether the script runs.
    for (clicked, gone, runs) in [(1, 0, true), (0, 1, true), (0, 0, false), (1, 1, false)] {
        let mut pdf = String::from_utf8(form("")).unwrap();
        for (note, y, page) in [("note 1", 300, 1), ("note 2", 200, 0)] {
            let old = format!("/Subtype /Text /Rect [250 {y} 270 {}] /P 3 0 R /Contents ({note})", y + 20);
            let new = format!("/Subtype /Link /Rect [250 {y} 270 {}] /P 3 0 R /A << /S /JavaScript /JS (this.pageNum = {page};) >>", y + 20);
            assert!(pdf.contains(&old));
            pdf = pdf.replace(&old, &new);
        }
        let mut app = PdfCraftApp::new();
        app.open_bytes("link.pdf", None, pdf.into_bytes()).unwrap();
        let id = app.views[0].id;
        app.split_tab(0, false);
        app.settle_panes();
        app.active = Some(0);
        let links: Vec<usize> = app.session.get(id).unwrap().info.links.iter().map(|l| l.index).collect();
        assert_eq!(links.len(), 2);
        app.views[1].pending_edit = Some(Edit::DeleteLink { page: 0, index: links[gone] });
        app.run_link_script(id, 0, links[clicked]);
        let what = format!("{clicked} clicked, {gone} gone: {:?}", app.toast.as_ref().map(|t| t.0.clone()));
        assert_eq!(app.script_pending.is_some(), runs, "{what}");
    }
}

/// A copy of the field on a page copied from its page shares the value, and takes the text; the
/// editor's field is not found again by its name alone.
#[test]
fn typing_is_shared_with_a_copy_of_its_field() {
    for (how, look) in LOOKS {
        for queued in [true, false] {
            let (mut app, id) = open("");
            type_into(&mut app, id, "a", "Ann", queued);
            app.session.apply(id, Edit::DuplicatePages { pages: vec![0], at: None }).unwrap();
            look(&mut app, id);
            app.commit_typing_in(id);
            let values: Vec<String> = app.session.get(id).unwrap().form.iter().filter(|f| f.name == "a").map(|f| f.value.join("")).collect();
            assert_eq!((values, set_aside(&app)), (vec!["Ann".to_owned(); 2], vec![]), "{how}, queued {queued}");
        }
    }
    let (mut app, id) = open("");
    let focus = crate::forms_ui::open_focus(field(&app, id, "a"), 0);
    assert!(crate::forms_ui::focused_field(&focus, &app.session.get(id).unwrap().form).is_some());
    replace(&mut app, id, "a");
    assert!(crate::forms_ui::focused_field(&focus, &app.session.get(id).unwrap().form).is_none());
}

/// An edit that also names another page, or pages of its own, by their place is not made once
/// pages moved.
#[test]
fn an_edit_that_names_other_pages_is_not_made_when_pages_moved() {
    use pdfcraft_engine::{LinkAction, LinkStyle, LinkZoom};
    let go = || LinkAction::Page { page: 1, zoom: LinkZoom::FitPage };
    let rect = [20.0, 20.0, 60.0, 40.0];
    let added = |app: &mut PdfCraftApp, id: DocId| {
        app.session
            .apply(id, Edit::AddLink { page: 0, rect, action: LinkAction::Uri("https://example.com/".into()), style: LinkStyle::default() })
            .unwrap();
        let doc = app.session.get(id).unwrap();
        app.views[0].adopt(doc);
        doc.info.links[0].index
    };
    for moved in [false, true] {
        for edit in [
            Edit::AddLink { page: 0, rect, action: go(), style: LinkStyle::default() },
            Edit::SetLink { page: 0, index: usize::MAX, rect: None, action: Some(go()), style: None },
            Edit::DuplicateField { name: "a".into(), pages: vec![1] },
        ] {
            let (mut app, id) = open("");
            let index = added(&mut app, id);
            let edit = match edit {
                Edit::SetLink { page, rect, action, style, .. } => Edit::SetLink { page, index, rect, action, style },
                edit => edit,
            };
            queue(&mut app, edit.clone());
            if moved {
                app.session.apply(id, Edit::InsertBlankPage { at: 1, width: 300.0, height: 400.0 }).unwrap();
            }
            let before = app.session.get(id).unwrap().edit_generation();
            app.process_pending_edits();
            assert_eq!(app.session.get(id).unwrap().edit_generation() == before, moved, "{edit:?}");
            assert_eq!(app.views[0].comments.notice, moved.then_some(NOTICE), "{edit:?}");
        }
    }
    // A link to somewhere else goes with its page.
    let (mut app, id) = open("");
    let index = added(&mut app, id);
    let action = || LinkAction::Uri("https://example.com/other".into());
    queue(&mut app, Edit::AddLink { page: 0, rect, action: action(), style: LinkStyle::default() });
    queue(&mut app, Edit::SetLink { page: 0, index, rect: None, action: Some(action()), style: None });
    app.session.apply(id, Edit::InsertBlankPage { at: 0, width: 300.0, height: 400.0 }).unwrap();
    app.process_pending_edits();
    let links = &app.session.get(id).unwrap().info.links;
    assert!(links.len() == 2 && links.iter().all(|l| l.page == 1 && format!("{:?}", l.target).contains("other")), "{links:?}");
}

/// Every edit for a view goes through the queue: one set in the place of what waits took the
/// place of what was typed in a field the same click left.
#[test]
fn nothing_takes_the_place_of_what_waits() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    // The queue's own keeping.
    let own = ["canvas/follow.rs"];
    let mut found = Vec::new();
    let mut dirs = vec![src.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            let name = path.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
            if !name.ends_with(".rs") || name.ends_with("tests.rs") || own.contains(&name.as_str()) {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let lines: Vec<&str> = text.lines().collect();
            for (n, line) in lines.iter().enumerate() {
                // Tests in the file come last.
                let is_tests = |l: &&str| l.starts_with("mod ") && l.ends_with('{');
                if line.starts_with("#[cfg(") && line.contains("test") && lines.iter().skip(n + 1).take(3).any(is_tests) {
                    break;
                }
                if line.contains("pending_edit = ") || line.contains("*pending = Some(") {
                    found.push(format!("{name}:{}: {}", n + 1, line.trim()));
                }
            }
        }
    }
    assert!(found.is_empty(), "queue it (`canvas::queue`): {found:#?}");
}

/// Text waiting as a password stays one, and an edit that isn't typed text but has none to lose
/// is said not to be done.
#[test]
fn an_emptied_field_that_is_gone_is_said() {
    let (mut app, id) = open("");
    app.session.apply(id, set("pin", FieldValue::Secret(Secret::new("old")))).unwrap();
    let doc = app.session.get(id).unwrap();
    app.views[0].adopt(doc);
    type_into(&mut app, id, "pin", "", true);
    assert!(app.views[0].pending_edit.is_some());
    replace(&mut app, id, "pin");
    app.process_pending_edits();
    let view = &app.views[0];
    assert!(view.stranded.is_empty() && !view.password_discarded);
    assert_eq!(view.comments.notice, Some(NOTICE));
}

/// A field that lost a widget: the places of those after it are others, so a click on one is not
/// done; what was typed in a widget that is gone is set aside, and in one that is there is kept.
#[test]
fn a_click_or_typing_is_of_its_widget() {
    for (how, look) in LOOKS {
        let (mut app, id) = open("");
        queue(&mut app, set("group", FieldValue::Widget(0)));
        app.session.apply(id, Edit::DeleteWidget { name: "group".into(), widget: 0 }).unwrap();
        look(&mut app, id);
        assert_eq!((value(&app, id, "group").as_str(), app.views[0].comments.notice), ("", Some(NOTICE)), "{how}");
        for queued in [true, false] {
            for gone in [0, 1] {
                let (mut app, id) = open("");
                app.session.apply(id, Edit::DuplicateField { name: "a".into(), pages: vec![1] }).unwrap();
                let doc = app.session.get(id).unwrap();
                app.views[0].adopt(doc);
                let mut focus = crate::forms_ui::open_focus(field(&app, id, "a"), 1);
                focus.text = "Ann".into();
                app.views[0].forms.focus = Some(focus);
                if queued {
                    let form = app.session.get(id).unwrap().form.clone();
                    crate::forms_ui::commit(&mut app.views[0], &form);
                }
                app.session.apply(id, Edit::DeleteWidget { name: "a".into(), widget: gone }).unwrap();
                look(&mut app, id);
                app.commit_typing_in(id);
                let expected = if gone == 0 { ("Ann", vec![]) } else { ("", vec!["Ann"]) };
                assert_eq!((value(&app, id, "a").as_str(), set_aside(&app)), expected, "{how}, queued {queued}, widget {gone} gone");
            }
        }
    }
}

/// A click on a check box waits for the text it committed; with its field replaced by then it is
/// not done, and said not to be.
#[test]
fn a_toggle_is_not_made_on_another_field() {
    for (how, look) in LOOKS {
        let (mut app, id) = open("");
        app.views[0].forms.focus = Some(crate::forms_ui::open_focus(field(&app, id, "box"), 0));
        app.views[0].forms.toggle = true;
        replace(&mut app, id, "box");
        look(&mut app, id);
        let view = &app.views[0];
        assert!(view.forms.focus.is_none() && !view.forms.toggle, "{how}");
        assert_eq!((view.comments.notice, value(&app, id, "box").as_str()), (Some(NOTICE), ""), "{how}");
    }
}

/// On screen: the option chosen from a drop-down's list, of two that share an export value.
#[test]
fn a_drop_down_takes_the_option_chosen() {
    let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(|_| {
        let (mut app, id) = open("");
        app.set_option("language", "en").unwrap();
        app.views[0].forms.focus = Some(crate::forms_ui::open_focus(field(&app, id, "drop"), 0));
        app
    });
    h.run_steps(6);
    for _ in 0..2 {
        h.key_press(egui::Key::ArrowDown);
        h.run_steps(2);
    }
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    let id = h.state().views[0].id;
    assert_eq!(picked(h.state(), id, "drop"), ["Two"]);
}

/// On screen: a click in a list that leaves a text field, whose script turns the list round.
#[test]
fn a_click_in_a_list_picks_the_row_clicked() {
    let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(|_| {
        let (mut app, id) = open("this.getField\\('list'\\).setItems\\([['Four','z'],['Three','y'],['Two','x'],['One','x']]\\);");
        app.set_option("language", "en").unwrap();
        let props = FieldProps { rect: Some((0, [20.0, 280.0, 200.0, 360.0])), ..Default::default() };
        app.session.apply(id, Edit::SetFieldProps { name: "list".into(), props: Box::new(props) }).unwrap();
        let doc = app.session.get(id).unwrap();
        app.views[0].adopt(doc);
        type_into(&mut app, id, "a", "Ann", false);
        app
    });
    h.run_steps(8);
    let view = &h.state().views[0];
    let page = view.page_screen_rect(0).unwrap();
    let scale = page.width() / 300.0;
    let rows = field(h.state(), view.id, "list").widgets[0].list.unwrap();
    // The middle of the third row.
    let y = 360.0 - rows.inset - rows.row * 2.5;
    let at = egui::pos2(page.left() + 60.0 * scale, page.top() + (400.0 - y as f32) * scale);
    for pressed in [true, false] {
        h.event(egui::Event::PointerMoved(at));
        h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
        h.run_steps(1);
    }
    h.run_steps(3);
    let id = h.state().views[0].id;
    assert_eq!((value(h.state(), id, "a").as_str(), picked(h.state(), id, "list")), ("Ann", vec!["Three".to_owned()]));
}

fn note_on(page: usize, text: &str) -> Edit {
    note_at(page, text, 20.0)
}

fn note_at(page: usize, text: &str, x: f64) -> Edit {
    use pdfcraft_engine::{NewAnnotation, Shape, Style};
    let shape = Shape::Typewriter { rect: [x, 20.0, x + 100.0, 40.0], font_size: 12.0 };
    Edit::AddAnnotation(NewAnnotation { page, style: Style::default_for(&shape), shape, contents: text.into(), author: String::new() })
}

/// A signature placed behind another edit that waits is followed up when it is made, and not by
/// that other edit: one that is refused places none.
#[test]
fn a_signature_is_followed_up_by_its_own_edit() {
    for refused in [false, true] {
        let (mut app, id) = open("");
        let (page, first) = annotation(&app, id, "note 3").unwrap();
        queue(&mut app, Edit::SetAnnotationContents { page, index: first, text: "typed".into() });
        queue(&mut app, note_at(0, "Signed", if refused { f64::NAN } else { 20.0 }));
        app.views[0].fill_signature_page = Some(0);
        app.process_pending_edits();
        assert!(annotation(&app, id, "typed").is_some());
        assert_eq!(annotation(&app, id, "Signed").is_some(), !refused);
        assert_eq!(app.placed_signatures.contains(&id), !refused);
    }
}

/// Markup on a selection across pages, made behind text that waits, is still followed up as one
/// markup: its comment on the page the selection ends is selected.
#[test]
fn markup_across_pages_is_followed_up_behind_what_waits() {
    let (mut app, id) = open("");
    type_into(&mut app, id, "a", "Ann", true);
    queue(&mut app, Edit::Batch { label: "Highlight".into(), edits: vec![note_on(0, "one"), note_on(1, "two")] });
    app.views[0].marks_across_pages = Some(0);
    app.process_pending_edits();
    assert_eq!(value(&app, id, "a"), "Ann");
    assert_eq!(app.views[0].comments.selected, annotation(&app, id, "one"));
}
