//! A form's pointer and focus scripts through the tool table (#269, ported from #344): js_event
//! runs a widget's, in the document's realm. The scripts a document would run by itself (on
//! doc_open, doc_save and doc_print, on timers, as the pointer passes over a field) never run.

use pdfcraft_automation::{Automation, Content};
use serde_json::{Value, json};

fn tool(a: &mut Automation, name: &str, args: Value) -> Value {
    match a.call(name, &args).unwrap().remove(0) {
        Content::Json(value) => value,
        other => panic!("expected JSON: {other:?}"),
    }
}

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

/// `log` records what ran; `hot` has Mouse Enter, Mouse Up and On Blur scripts. The document has
/// an open action, page actions, and Will Save and Will Print actions, which would write to it.
fn form() -> Vec<u8> {
    pdf_of(&[
        "<< /Type /Catalog /Pages 2 0 R /OpenAction 6 0 R /AA << /WS 7 0 R /WP 8 0 R >> /AcroForm << /Fields [4 0 R 9 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 9 0 R] /AA << /O 6 0 R /C 6 0 R >> >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (log) /V () /Rect [20 250 180 270] /P 3 0 R /F 4 >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        "<< /S /JavaScript /JS (var n = 1; getField\\('log'\\).value = 'open' + n;) >>".into(),
        "<< /S /JavaScript /JS (n++; getField\\('log'\\).value += ' save' + n; console.println\\('saving'\\);) >>".into(),
        "<< /S /JavaScript /JS (n++; getField\\('log'\\).value += ' print' + n;) >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (hot) /V () /Rect [20 200 180 220] /P 3 0 R /F 4 /AA << /E 6 0 R /U << /S /JavaScript /JS (getField\\('log'\\).value += ' ' + event.name + typeof n; app.setInterval\\('n++', 10\\);) >> /Bl << /S /JavaScript /JS (this.print\\(\\); getField\\('log'\\).value += ' ' + event.name;) >> >> >>".into(),
    ])
}

fn log(a: &mut Automation, doc: u64) -> Value {
    let f = tool(a, "form_fields", json!({ "doc": doc }));
    f["fields"].as_array().unwrap().iter().find(|f| f["name"] == "log").map(|f| f["value"].clone()).unwrap()
}

#[test]
fn a_document_runs_nothing_by_itself_and_a_fields_events_run_in_its_realm() {
    let dir = std::env::temp_dir().join(format!("pdfcraft-document-actions-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("form.pdf"), form()).unwrap();
    let mut a = Automation::new().with_root(&dir).unwrap().with_clock(|| 1_700_000_000);
    let doc = tool(&mut a, "doc_open", json!({ "path": "form.pdf" }))["doc"].as_u64().unwrap();
    assert_eq!(log(&mut a, doc), Value::Null, "nothing runs on opening");

    let released = tool(&mut a, "js_event", json!({ "doc": doc, "field": "hot", "event": "mouse_up" }));
    assert_eq!(released["changed"], true, "{released}");
    assert_eq!(log(&mut a, doc), " Mouse Upundefined", "the open action never set its variable");
    // Losing the focus happens unasked: its print request is dropped and noted.
    let blurred = tool(&mut a, "js_event", json!({ "doc": doc, "field": "hot", "event": "on_blur" }));
    assert_eq!(blurred["requests"], json!([]), "{blurred}");
    assert_eq!(log(&mut a, doc), " Mouse Upundefined Blur");
    let none = tool(&mut a, "js_event", json!({ "doc": doc, "field": "log", "event": "mouse_down" }));
    assert_eq!(none["changed"], false, "no script: {none}");
    assert!(a.call("js_event", &json!({ "doc": doc, "field": "hot", "event": "keystroke" })).is_err());
    assert!(a.call("js_event", &json!({ "doc": doc, "field": "hot", "event": "mouse_up", "widget": 2 })).is_err());
    // Hovering runs nothing, and asking for it says so.
    for event in ["mouse_enter", "mouse_exit"] {
        let refused = a.call("js_event", &json!({ "doc": doc, "field": "hot", "event": event })).unwrap_err().to_string();
        assert!(refused.contains("don't run") && refused.contains("mouse_down"), "{refused}");
    }
    // The tools that ran page actions and timers, and the setting, are gone.
    assert!(a.call("js_page", &json!({ "doc": doc, "page": 1 })).is_err());
    assert!(a.call("js_advance", &json!({ "doc": doc, "ms": 10 })).is_err());
    assert!(a.call("js_enabled", &json!({ "automatic": true })).is_err());
    assert_eq!(tool(&mut a, "js_enabled", json!({})), json!({ "enabled": true }));

    let saved = tool(&mut a, "doc_save", json!({ "doc": doc }));
    assert!(saved.get("will_save").is_none(), "{saved}");
    let printed = tool(&mut a, "doc_print", json!({ "doc": doc, "path": "printed.pdf" }));
    assert!(printed.get("will_print").is_none(), "{printed}");
    assert_eq!(log(&mut a, doc), " Mouse Upundefined Blur");
    // The scripts stay in the saved file.
    let file = std::fs::read(dir.join("form.pdf")).unwrap();
    for kept in ["/OpenAction", "/WS", "/WP", "/E 6 0 R", "/C 6 0 R"] {
        assert!(file.windows(kept.len()).any(|w| w == kept.as_bytes()), "{kept}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Of two fields sharing a name, `field_id` (from form_fields) picks the one js_event runs; by
/// name alone it is the first.
#[test]
fn js_event_runs_the_field_its_field_id_names() {
    let release = |text: &str| format!("/AA << /U << /S /JavaScript /JS (getField\\('log'\\).value += '{text}';) >> >>");
    let pdf = pdf_of(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 6 0 R 7 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 6 0 R 7 0 R] >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (log) /V () /Rect [20 250 180 270] /P 3 0 R /F 4 >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        format!("<< /Type /Annot /Subtype /Widget /FT /Tx /T (dup) /V () /Rect [20 200 180 220] /P 3 0 R /F 4 {} >>", release("first;")),
        format!("<< /Type /Annot /Subtype /Widget /FT /Tx /T (dup) /V () /Rect [20 150 180 170] /P 3 0 R /F 4 {} >>", release("second;")),
    ]);
    let dir = std::env::temp_dir().join(format!("pdfcraft-js-event-dup-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("dup.pdf"), pdf).unwrap();
    let mut a = Automation::new().with_root(&dir).unwrap();
    let doc = tool(&mut a, "doc_open", json!({ "path": "dup.pdf" }))["doc"].as_u64().unwrap();
    let fields = tool(&mut a, "form_fields", json!({ "doc": doc }));
    let ids: Vec<u64> = fields["fields"].as_array().unwrap().iter().filter(|f| f["name"] == "dup").map(|f| f["field_id"].as_u64().unwrap()).collect();
    assert_eq!(ids.len(), 2, "{fields}");
    tool(&mut a, "js_event", json!({ "doc": doc, "field": "dup", "field_id": ids[1], "event": "mouse_up" }));
    assert_eq!(log(&mut a, doc), "second;");
    tool(&mut a, "js_event", json!({ "doc": doc, "field": "dup", "event": "mouse_up" }));
    assert_eq!(log(&mut a, doc), "second;first;");
    assert!(
        a.call("js_event", &json!({ "doc": doc, "field": "log", "field_id": ids[1], "event": "mouse_up" })).is_err(),
        "the id is another field's"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A tool that asks for an event's script asks for that script alone. When it is the first script
/// of the document it starts the realm, and the document-level scripts run with it: nobody
/// asked for those, so their message is noted on the console and not shown among the alerts of
/// the script asked for.
#[test]
fn asking_for_an_event_does_not_ask_for_the_opening_scripts() {
    let pdf = pdf_of(&[
        "<< /Type /Catalog /Pages 2 0 R /Names << /JavaScript << /Names [(init) 6 0 R] >> >> /AcroForm << /Fields [4 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R] /AA << /O << /S /JavaScript /JS (app.alert\\('page'\\);) >> >> >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (hot) /V () /Rect [20 200 180 220] /P 3 0 R /F 4 /AA << /U << /S /JavaScript /JS (app.alert\\('click'\\);) >> >> >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        "<< /S /JavaScript /JS (app.alert\\('opening'\\);) >>".into(),
    ]);
    let dir = std::env::temp_dir().join(format!("pdfcraft-asked-event-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("init.pdf"), pdf).unwrap();
    let messages = |out: &Value| out["alerts"].as_array().unwrap().iter().map(|a| a["message"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let noted =
        |out: &Value| out["console"].as_array().unwrap().iter().any(|l| l.as_str().is_some_and(|l| l.contains("opening") && l.contains("not shown")));
    let mut a = Automation::new().with_root(&dir).unwrap();
    let doc = tool(&mut a, "doc_open", json!({ "path": "init.pdf" }))["doc"].as_u64().unwrap();
    let out = tool(&mut a, "js_event", json!({ "doc": doc, "field": "hot", "event": "mouse_up" }));
    assert_eq!(messages(&out), ["click"], "{out}");
    assert!(noted(&out), "{out}");
    let _ = std::fs::remove_dir_all(&dir);
}
