//! The scripts of a document that run because of what the reader does to a field (#269, ported
//! from #344), and those it would run by itself, which never run (`why/live-scripts-off.md`).

use std::sync::Arc;

use crate::{DocId, Session};

/// A PDF of `objs`, numbered from 1, with a cross-reference table.
fn pdf_of(objs: &[String]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for o in offsets {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

fn log(s: &Session, id: DocId) -> String {
    s.get(id).unwrap().form.iter().find(|f| f.name == "log").unwrap().value.join(",")
}

/// A form with a text field `log` and a text field `hot` whose widget has JavaScript for every
/// pointer and focus trigger, each appending `event.name` to `log`.
fn triggers_form() -> Vec<u8> {
    let add =
        || "<< /S /JavaScript /JS (var l = getField\\('log'\\); l.value = l.value + event.name + ':' + event.target.name + ';';) >>".to_string();
    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 6 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 6 0 R] >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (log) /V () /Rect [20 250 180 270] /P 3 0 R /F 4 >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        format!(
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (hot) /V () /Rect [20 200 180 220] /P 3 0 R /F 4 /AA << /E {} /X {} /D {} /U {} /Fo {} /Bl {} >> >>",
            add(),
            add(),
            "<< /S /JavaScript /JS (getField\\('log'\\).value += 'D;'; this.print\\(\\);) >>",
            add(),
            add(),
            "<< /S /JavaScript /JS (getField\\('log'\\).value += 'Bl;'; this.print\\(\\);) >>",
        ),
    ];
    pdf_of(&objs)
}

/// A press, a release and the focus run the widget's JavaScript with the event names Acrobat uses,
/// each as one undoable edit; a field without such a script runs nothing.
#[test]
fn pointer_and_focus_triggers_run_the_widget_scripts() {
    use crate::js::FieldFocus;
    use pdfcraft_forms::Trigger;
    let mut s = Session::new();
    let id = s.open("hot.pdf", None, Arc::new(triggers_form()), None).unwrap();
    assert!(s.field_trigger(id, "hot", 0, Trigger::MouseDown).unwrap());
    assert!(s.field_focus(id, "hot", 0, FieldFocus::Enter).unwrap());
    assert!(s.field_trigger(id, "hot", 0, Trigger::MouseUp).unwrap());
    assert!(s.field_focus(id, "hot", 0, FieldFocus::Exit).unwrap());
    assert_eq!(log(&s, id), "D;Focus:hot;Mouse Up:hot;Bl;");
    assert_eq!(s.get(id).unwrap().can_undo(), Some("Run JavaScript"));
    assert!(!s.field_trigger(id, "log", 0, Trigger::MouseUp).unwrap(), "no script: nothing runs");
    assert!(!s.field_trigger(id, "hot", 5, Trigger::MouseUp).unwrap(), "no such widget: nothing runs");
    assert!(s.field_trigger(id, "missing", 0, Trigger::MouseUp).is_err());
    s.set_javascript(false);
    assert!(!s.field_trigger(id, "hot", 0, Trigger::MouseUp).unwrap(), "JavaScript off");
}

/// The pointer passing over a widget runs nothing: its Mouse Enter and Mouse Exit scripts are
/// refused, with a reason, and leave the document as it was.
#[test]
fn hover_scripts_are_refused() {
    use pdfcraft_forms::Trigger;
    let mut s = Session::new();
    let id = s.open("hot.pdf", None, Arc::new(triggers_form()), None).unwrap();
    for trigger in [Trigger::MouseEnter, Trigger::MouseExit] {
        let refused = s.field_trigger(id, "hot", 0, trigger).unwrap_err().to_string();
        assert!(refused.contains("don't run"), "{refused}");
    }
    assert_eq!(log(&s, id), "");
    assert!(s.take_js_output(id).is_empty() && !s.get(id).unwrap().dirty);
}

/// The scripts a document would run by itself: at opening, as a page is turned to and left, as
/// the pointer passes over a field, around saving and printing, and on timers. None of them runs,
/// whatever is done to the document short of asking for one; they stay in the file as they were;
/// and the document-level scripts still define what the field scripts call.
#[test]
fn a_document_runs_none_of_its_scripts_by_itself_and_keeps_them() {
    let js = |what: &str| {
        format!(
            "<< /S /JavaScript /JS (getField\\('log'\\).value += '{what};'; app.alert\\('{what}'\\); app.setInterval\\(\"getField('log').value += 'tick;'\", 10\\);) >>"
        )
    };
    let objs = vec![
        format!(
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 6 0 R 7 0 R] /CO [7 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> /OpenAction {} /Names << /JavaScript << /Names [(init) 8 0 R] >> >> /AA << /WC {} /WS {} /DS {} /WP {} /DP {} >> >>",
            js("open"),
            js("willclose"),
            js("willsave"),
            js("didsave"),
            js("willprint"),
            js("didprint")
        ),
        "<< /Type /Pages /Kids [3 0 R 9 0 R] /Count 2 /MediaBox [0 0 200 300] >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /Annots [4 0 R 6 0 R 7 0 R] /AA << /O {} /C {} >> >>", js("pageopen"), js("pageclose")),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (log) /V () /Rect [20 250 180 270] /P 3 0 R /F 4 >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        format!(
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (qty) /Rect [20 200 180 220] /P 3 0 R /F 4 /AA << /PO {} /PC {} /PV {} /PI {} /E {} /X {} >> >>",
            js("po"),
            js("pc"),
            js("pv"),
            js("pi"),
            js("enter"),
            js("exit")
        ),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (total) /Rect [20 150 180 170] /P 3 0 R /F 4 /AA << /C << /S /JavaScript /JS (event.value = twice\\(getField\\('qty'\\).value\\);) >> >> >>".into(),
        "<< /S /JavaScript /JS (function twice\\(n\\) { return 2 * n; } app.setTimeOut\\(\"getField('log').value += 'tick;'\", 10\\); app.alert\\('init'\\);) >>".into(),
        "<< /Type /Page /Parent 2 0 R >>".into(),
    ];
    let kept = |bytes: &[u8]| {
        let cos = pdfcraft_cos::Document::open(Arc::new(bytes.to_vec())).unwrap();
        let text = String::from_utf8_lossy(
            &pdfcraft_cos::write_full(&cos, &pdfcraft_cos::SaveOptions { object_streams: false, ..Default::default() }).unwrap(),
        )
        .into_owned();
        [
            "open;",
            "willclose;",
            "willsave;",
            "didsave;",
            "willprint;",
            "didprint;",
            "pageopen;",
            "pageclose;",
            "po;",
            "pc;",
            "pv;",
            "pi;",
            "enter;",
            "exit;",
        ]
        .iter()
        .all(|what| text.contains(what))
    };
    let mut s = Session::new();
    let id = s.open("full.pdf", None, Arc::new(pdf_of(&objs)), None).unwrap();
    let untouched = |s: &mut Session| {
        assert_eq!(log(s, id), "");
        assert!(!s.get(id).unwrap().dirty);
        assert!(s.take_js_output(id).is_empty());
    };
    untouched(&mut s);
    // The reader turns to the second page and back, and saves.
    for page in [1, 0] {
        s.set_javascript_view(id, 100.0, false, page);
        untouched(&mut s);
    }
    let saved = s.save_bytes(id).unwrap();
    assert!(kept(&saved), "the scripts stay in the file");
    s.mark_saved(id, saved, Some("full.pdf".into())).unwrap();
    s.revert(id).unwrap();
    untouched(&mut s);
    // A field filled in: its calculation runs, with the function the document script defines,
    // and nothing the document scripts did beside that is shown or done.
    s.apply(id, crate::Edit::SetFieldValue { name: "qty".into(), value: crate::FieldValue::Text("21".into()) }).unwrap();
    let total = s.get(id).unwrap().form.iter().find(|f| f.name == "total").unwrap().value.clone();
    assert_eq!(total, ["42"]);
    let out = s.take_js_output(id);
    assert!(out.alerts.is_empty() && out.requests.is_empty() && out.errors.is_empty(), "{out:?}");
    assert_eq!(log(&s, id), "");
    assert_eq!(s.run_javascript(id, "twice(4)", None).unwrap().result.as_deref(), Some("8"), "the console has it too");
    assert!(kept(&s.save_bytes(id).unwrap()) && kept(&s.save_full_bytes(id).unwrap()));
    s.close(id);
    assert!(s.get(id).is_none());
}

/// A click's Mouse Down may ask to print; losing the focus, which happens unasked, may not.
#[test]
fn only_a_click_trigger_may_print() {
    use crate::js::{FieldFocus, Request};
    use pdfcraft_forms::Trigger;
    let mut s = Session::new();
    let id = s.open("hot.pdf", None, Arc::new(triggers_form()), None).unwrap();
    s.field_trigger(id, "hot", 0, Trigger::MouseDown).unwrap();
    assert_eq!(s.take_js_output(id).requests, [Request::Print]);
    s.field_focus(id, "hot", 0, FieldFocus::Exit).unwrap();
    let out = s.take_js_output(id);
    assert!(out.requests.is_empty(), "{out:?}");
    assert_eq!(log(&s, id), "D;Bl;");
}

/// `setItems` and `setAction` are written to the document: the combo box gets its new items
/// (pairs where text and export value differ), the installed scripts run on their triggers, and
/// both survive a save (#269, from #344).
#[test]
fn set_items_and_set_action_are_written_to_the_document() {
    use pdfcraft_forms::Trigger;
    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 6 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 6 0 R] >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (log) /V () /Rect [20 250 180 270] /P 3 0 R /F 4 >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Ch /Ff 131072 /T (size) /Opt [(Small) (Large)] /V (Large) /Rect [20 200 180 220] /P 3 0 R /F 4 >>"
            .into(),
    ];
    let mut s = Session::new();
    let id = s.open("items.pdf", None, Arc::new(pdf_of(&objs)), None).unwrap();
    let out = s
        .run_javascript(
            id,
            "var f = getField('size'); f.setItems([['Medium', 'm'], 'Large']); \
             f.setAction('MouseUp', \"getField('log').value = 'released ' + event.target.value;\");",
            None,
        )
        .unwrap();
    assert_eq!(out.error, None, "{out:?}");
    let size = s.get(id).unwrap().form.iter().find(|f| f.name == "size").unwrap().clone();
    assert_eq!(size.options, [("m".to_string(), "Medium".to_string()), ("Large".into(), "Large".into())]);
    assert_eq!(size.value, ["Large"], "the value is still an item: it stays");
    assert!(s.field_trigger(id, "size", 0, Trigger::MouseUp).unwrap());
    assert_eq!(log(&s, id), "released Large");
    s.undo(id).unwrap();
    s.undo(id).unwrap();
    assert_eq!(s.get(id).unwrap().form.iter().find(|f| f.name == "size").unwrap().options[0].1, "Small", "undone");
    s.redo(id).unwrap();
    let saved = s.save_bytes(id).unwrap();
    let mut again = Session::new();
    let reopened = again.open("saved.pdf", None, saved, None).unwrap();
    let size = again.get(reopened).unwrap().form.iter().find(|f| f.name == "size").unwrap().clone();
    assert_eq!(size.options[0], ("m".to_string(), "Medium".to_string()));
    assert!(again.field_trigger(reopened, "size", 0, Trigger::MouseUp).unwrap(), "the installed script is in the file");
}

/// A check box's Mouse Up, run after the click stored the new value, reads that value and can
/// show or hide another field by it (#247).
#[test]
fn a_check_box_mouse_up_reads_the_value_its_click_stored() {
    use crate::{Edit, FieldValue};
    use pdfcraft_forms::Trigger;
    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 6 0 R 7 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 6 0 R 7 0 R] >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (log) /V () /Rect [20 250 180 270] /P 3 0 R /F 4 >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Btn /T (strike) /V /Off /AS /Off /Rect [20 150 50 180] /P 3 0 R /F 4 /MK << /CA (4) >> /AP << /N << /Yes 8 0 R /Off 8 0 R >> >> /A << /S /JavaScript /JS (getField\\('note'\\).display = event.target.value == 'Off' ? display.hidden : display.visible; getField\\('log'\\).value += 'up:' + event.target.value + ';';) >> >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (note) /V (struck) /Rect [60 150 180 180] /P 3 0 R /F 6 >>".into(),
        "<< /Type /XObject /Subtype /Form /BBox [0 0 30 30] /Length 0 >>\nstream\n\nendstream".into(),
    ];
    let mut s = Session::new();
    let id = s.open("strike.pdf", None, Arc::new(pdf_of(&objs)), None).unwrap();
    s.apply(id, Edit::SetFieldValue { name: "strike".into(), value: FieldValue::Text("Yes".into()) }).unwrap();
    let ran = s.field_trigger(id, "strike", 0, Trigger::MouseUp);
    let out = s.take_js_output(id);
    assert!(ran.unwrap(), "{out:?}");
    assert_eq!(log(&s, id), "up:Yes;");
    let note = |s: &Session| s.get(id).unwrap().form.iter().find(|f| f.name == "note").unwrap().widgets[0].hidden;
    assert!(!note(&s), "shown by the script");
    s.apply(id, Edit::SetFieldValue { name: "strike".into(), value: FieldValue::Check(false) }).unwrap();
    assert!(s.field_trigger(id, "strike", 0, Trigger::MouseUp).unwrap());
    assert_eq!(log(&s, id), "up:Yes;up:Off;");
    assert!(note(&s), "hidden again");
}

/// A widget action's `/Next` chain runs too, each JavaScript action in order (depth first), past
/// an action of another type at its head.
#[test]
fn a_widget_actions_next_chain_runs_each_script_in_order() {
    use pdfcraft_forms::Trigger;
    let js = |text: &str, next: &str| format!("<< /S /JavaScript /JS (getField\\('log'\\).value += '{text}';) {next} >>");
    let chain = format!("<< /S /URI /URI (https://example.com/) /Next [{} {}] >>", js("a;", &format!("/Next {}", js("b;", ""))), js("c;", ""));
    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 6 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 6 0 R] >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (log) /V () /Rect [20 250 180 270] /P 3 0 R /F 4 >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        format!("<< /Type /Annot /Subtype /Widget /FT /Tx /T (hot) /V () /Rect [20 200 180 220] /P 3 0 R /F 4 /AA << /U {chain} >> >>"),
    ];
    let mut s = Session::new();
    let id = s.open("chain.pdf", None, Arc::new(pdf_of(&objs)), None).unwrap();
    assert!(s.field_trigger(id, "hot", 0, Trigger::MouseUp).unwrap());
    assert_eq!(log(&s, id), "a;b;c;");
}

/// `setAction` on a field that shares its name with another installs the script on that field,
/// the one the script's object stands for, not the first of the name.
#[test]
fn set_action_installs_on_the_field_the_object_stands_for() {
    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 6 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 6 0 R] >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (dup) /V () /Rect [20 250 180 270] /P 3 0 R /F 4 >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (dup) /V () /Rect [20 200 180 220] /P 3 0 R /F 4 >>".into(),
    ];
    let mut s = Session::new();
    let id = s.open("dup.pdf", None, Arc::new(pdf_of(&objs)), None).unwrap();
    let second = crate::js::field_object_id(pdfcraft_cos::ObjRef::new(6, 0));
    let out =
        s.run_javascript_answers_target(id, "event.target.setAction('Format', \"event.value = 'x';\");", Some("dup"), Some(second), &[]).unwrap();
    assert_eq!(out.error, None, "{out:?}");
    let cos = s.get(id).unwrap().editor.as_ref().unwrap().cos.clone();
    let formats: Vec<(u32, bool)> = pdfcraft_forms::fields(&cos).iter().map(|f| (f.obj.num, f.actions.scripts.format.is_some())).collect();
    assert_eq!(formats, [(4, false), (6, true)]);
}

/// Of two fields sharing a name, the one that was clicked runs its own widget script.
#[test]
fn a_trigger_on_a_field_sharing_a_name_runs_that_fields_script() {
    use pdfcraft_forms::Trigger;
    let release = |text: &str| format!("/AA << /U << /S /JavaScript /JS (getField\\('log'\\).value += '{text}';) >> >>");
    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 6 0 R 7 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> >>"
            .to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 6 0 R 7 0 R] >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (log) /V () /Rect [20 250 180 270] /P 3 0 R /F 4 >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        format!("<< /Type /Annot /Subtype /Widget /FT /Tx /T (dup) /V () /Rect [20 200 180 220] /P 3 0 R /F 4 {} >>", release("first;")),
        format!("<< /Type /Annot /Subtype /Widget /FT /Tx /T (dup) /V () /Rect [20 150 180 170] /P 3 0 R /F 4 {} >>", release("second;")),
    ];
    let mut s = Session::new();
    let id = s.open("dup.pdf", None, Arc::new(pdf_of(&objs)), None).unwrap();
    let second = crate::js::field_object_id(pdfcraft_cos::ObjRef::new(7, 0));
    assert!(s.field_trigger_target(id, "dup", Some(second), 0, Trigger::MouseUp).unwrap());
    assert_eq!(log(&s, id), "second;");
    assert!(s.field_trigger(id, "dup", 0, Trigger::MouseUp).unwrap(), "by name alone, the first");
    assert_eq!(log(&s, id), "second;first;");
}

/// Focus too: of two fields sharing a name, the one that gained focus runs its On Focus script.
#[test]
fn focus_on_a_field_sharing_a_name_runs_that_fields_script() {
    use crate::js::FieldFocus;
    let focus = |text: &str| format!("/AA << /Fo << /S /JavaScript /JS (getField\\('log'\\).value += '{text}';) >> >>");
    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 6 0 R 7 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> >>"
            .to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 6 0 R 7 0 R] >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (log) /V () /Rect [20 250 180 270] /P 3 0 R /F 4 >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        format!("<< /Type /Annot /Subtype /Widget /FT /Tx /T (dup) /V () /Rect [20 200 180 220] /P 3 0 R /F 4 {} >>", focus("first;")),
        format!("<< /Type /Annot /Subtype /Widget /FT /Tx /T (dup) /V () /Rect [20 150 180 170] /P 3 0 R /F 4 {} >>", focus("second;")),
    ];
    let mut s = Session::new();
    let id = s.open("dup.pdf", None, Arc::new(pdf_of(&objs)), None).unwrap();
    let second = crate::js::field_object_id(pdfcraft_cos::ObjRef::new(7, 0));
    assert!(s.field_focus_target(id, "dup", Some(second), 0, FieldFocus::Enter).unwrap());
    assert_eq!(log(&s, id), "second;");
}
