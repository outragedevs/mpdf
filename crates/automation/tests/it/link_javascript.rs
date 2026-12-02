//! A link's JavaScript action through the tool table (#2081, ported): link_list shows the
//! script, link_run_javascript runs it with ordered answers and reports requests, never
//! carrying them out.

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

#[test]
fn link_run_javascript_answers_menus_and_reports_requests() {
    let script = "var c = app.popUpMenuEx\\({cName:'Red', cReturn:'r'}, {cName:'Blue', cReturn:'b'}\\); getField\\('log'\\).value = c + ':' + event.type; app.openDoc\\('other.pdf'\\);";
    let pdf = pdf_of(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 6 0 R 7 0 R] >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (log) /V () /Rect [20 250 180 270] /P 3 0 R /F 4 >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        format!("<< /Type /Annot /Subtype /Link /Rect [20 20 180 60] /Border [0 0 0] /A << /S /JavaScript /JS ({script}) >> >>"),
        "<< /Type /Annot /Subtype /Link /Rect [20 80 180 120] /Border [0 0 0] /A << /S /JavaScript /JS (missing\\(\\);) >> >>".into(),
    ]);
    let dir = std::env::temp_dir().join(format!("pdfcraft-link-js-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("link.pdf"), pdf).unwrap();
    let mut a = Automation::new().with_root(&dir).unwrap();
    let doc = tool(&mut a, "doc_open", json!({ "path": "link.pdf" }))["doc"].as_u64().unwrap();
    let info = tool(&mut a, "doc_info", json!({ "doc": doc }));
    assert!(info.to_string().contains("\"javascript\""), "links show their script: {info}");
    let log = |a: &mut Automation| {
        let f = tool(a, "form_fields", json!({ "doc": doc }));
        f["fields"].as_array().unwrap().iter().find(|f| f["name"] == "log").map(|f| f["value"].clone()).unwrap()
    };

    let out = tool(&mut a, "link_run_javascript", json!({ "doc": doc, "page": 1, "index": 2, "answers": ["b"] }));
    assert_eq!(out["error"], Value::Null, "{out}");
    assert_eq!(out["requests"], json!([{ "open_doc": "other.pdf" }]), "{out}");
    assert_eq!(log(&mut a), "b:Link");

    let failed = tool(&mut a, "link_run_javascript", json!({ "doc": doc, "page": 1, "index": 3 }));
    assert!(failed["error"].is_string(), "{failed}");
    assert!(a.call("link_run_javascript", &json!({ "doc": doc, "page": 1, "index": 1 })).is_err(), "a widget is no JavaScript link");
    assert!(a.call("link_run_javascript", &json!({ "doc": doc, "page": 0, "index": 2 })).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// What is said about the document-level scripts that failed first is reported for a link as for
/// js_run, and what a recalculation showed and asked for with form_set_script.
#[test]
fn nothing_the_scripts_of_a_run_said_is_left_out() {
    let pdf = pdf_of(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> /Names << /JavaScript << /Names [(bad) << /S /JavaScript /JS (nothere\\(\\);) >>] >> >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 6 0 R] >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (log) /V () /Rect [20 250 180 270] /P 3 0 R /F 4 >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        "<< /Type /Annot /Subtype /Link /Rect [20 20 180 60] /Border [0 0 0] /A << /S /JavaScript /JS (1;) >> >>".into(),
    ]);
    let dir = std::env::temp_dir().join(format!("pdfcraft-link-js-said-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("link.pdf"), pdf).unwrap();
    let mut a = Automation::new().with_root(&dir).unwrap();
    let doc = tool(&mut a, "doc_open", json!({ "path": "link.pdf" }))["doc"].as_u64().unwrap();
    let out = tool(&mut a, "link_run_javascript", json!({ "doc": doc, "page": 1, "index": 2 }));
    assert!(out["document_errors"][0].as_str().is_some_and(|e| e.contains("nothere")), "{out}");
    let script = "app.alert('hello'); this.zoom = 125; event.value = '1';";
    let out = tool(&mut a, "form_set_script", json!({ "doc": doc, "field": "log", "event": "calculate", "script": script }));
    assert_eq!((&out["field"], &out["event"], &out["alerts"][0]["message"]), (&json!("log"), &json!("calculate"), &json!("hello")), "{out}");
    assert!(out["requests"].to_string().contains("125"), "{out}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the document's security settings refuse of a script is said; what else it did and asked
/// for is reported as ever, for a link, the console and a button.
#[test]
fn what_a_document_refuses_of_a_script_takes_nothing_else_of_it() {
    let script = "getField\\('log'\\).value = 'x'; this.getTemplate\\('T'\\).hidden = true; console.println\\('said'\\); this.pageNum = 1;";
    let pdf = pdf_of(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 8 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> /Names << /Templates << /Names [(T) 7 0 R] >> >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R 7 0 R] /Count 2 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 6 0 R 8 0 R] >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (log) /V () /Rect [20 250 180 270] /P 3 0 R /F 4 >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        format!("<< /Type /Annot /Subtype /Link /Rect [20 20 180 60] /Border [0 0 0] /A << /S /JavaScript /JS ({script}) >> >>"),
        "<< /Type /Page /Parent 2 0 R >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Btn /Ff 65536 /T (go) /Rect [20 100 180 120] /P 3 0 R /F 4 >>".into(),
    ]);
    let dir = std::env::temp_dir().join(format!("pdfcraft-link-js-refused-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("plain.pdf"), pdf).unwrap();
    let mut a = Automation::new().with_root(&dir).unwrap();
    let doc = tool(&mut a, "doc_open", json!({ "path": "plain.pdf" }))["doc"].as_u64().unwrap();
    tool(&mut a, "doc_protect", json!({ "doc": doc, "permissions_password": "owner", "changes": "none" }));
    tool(&mut a, "doc_save", json!({ "doc": doc, "path": "locked.pdf" }));
    let doc = tool(&mut a, "doc_open", json!({ "path": "locked.pdf" }))["doc"].as_u64().unwrap();
    let plain = script.replace("\\(", "(").replace("\\)", ")");
    for (name, args) in [
        ("link_run_javascript", json!({ "doc": doc, "page": 1, "index": 2 })),
        ("js_run", json!({ "doc": doc, "script": plain })),
        ("js_run", json!({ "doc": doc, "script": plain, "field": "go" })),
    ] {
        let out = tool(&mut a, name, args.clone());
        // Each refusal is said, one as the error and the other in the console.
        let said = format!("{} {}", out["error"], out["console"]);
        assert!(out["error"].is_string() && out["console"].to_string().contains("said"), "{args}: {out}");
        assert!(said.contains("filling in form fields") && said.contains("page changes"), "{args}: {out}");
        assert!(out["requests"].to_string().contains("page"), "{args}: {out}");
        let info = tool(&mut a, "doc_info", json!({ "doc": doc }));
        // Nothing of it was made.
        assert_eq!((info["document"]["pages"].as_u64(), info["document"]["dirty"].as_bool()), (Some(2), Some(false)), "{args}: {info}");
    }
    // Nothing but a refused change is an error of the tool, as before.
    assert!(a.call("js_run", &json!({ "doc": doc, "script": "getField('log').value = 'x';" })).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}
