use std::sync::Arc;

use crate::{DocId, Session};

const RED: [u8; 4] = [255, 0, 0, 255];

/// A PDF of `objs` (object 1 the catalog), with its cross-reference table.
fn pdf(objs: &[String]) -> Vec<u8> {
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

/// RGBA at PDF point (x, y) on `page` as the viewer draws it (1 px/pt, page height 300).
fn shown(s: &Session, id: DocId, page: usize, x: u32, y: u32) -> [u8; 4] {
    let doc = s.get(id).unwrap();
    let mut r = pdfcraft_render::PageRenderer::new(doc.display.clone(), crate::display_config(&doc.config));
    let out = r.render(pdfcraft_render::RenderRequest { page, scale: 1.0, ..Default::default() });
    assert!(out.error.is_none(), "{:?}", out.error);
    let i = (((300 - y) * out.width + x) * 4) as usize;
    out.rgba[i..i + 4].try_into().unwrap()
}

/// A document with a red layer that a document-level script turns off.
fn layer_turned_by_a_document_script() -> Vec<u8> {
    pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [5 0 R] /D << /Order [5 0 R] >> >> /Names << /JavaScript 6 0 R >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Properties << /L1 5 0 R >> >> >>".into(),
        "<< /Length 41 >>\nstream\n/OC /L1 BDC 1 0 0 rg 0 0 200 300 re f EMC\nendstream".into(),
        "<< /Type /OCG /Name (Red) >>".into(),
        "<< /Names [(init) 7 0 R] >>".into(),
        "<< /S /JavaScript /JS (function seven\\(\\) { return 7; } this.getOCGs\\(\\)[0].state = false;) >>".into(),
    ])
}

/// The document-level scripts run inside the first script the reader asks for, and may
/// change the form alone (`why/live-scripts-off.md`): the layer stays, for the viewer and for
/// that script.
#[test]
fn a_document_script_turns_no_layer() {
    let mut s = Session::new();
    let id = s.open("layers.pdf", None, Arc::new(layer_turned_by_a_document_script()), None).unwrap();
    let o = s.run_javascript(id, "seven() + ' ' + this.getOCGs()[0].state", None).unwrap();
    assert_eq!((o.error.clone(), o.result.as_deref()), (None, Some("7 true")));
    assert!(o.layers.is_empty(), "{:?}", o.layers);
    assert!(s.get(id).unwrap().info.layers[0].visible);
    assert_eq!(shown(&s, id, 0, 100, 150), RED);
    // Asked for, it is turned: how the document is shown, not the document.
    s.run_javascript(id, "this.getOCGs()[0].state = false", None).unwrap();
    assert!(!s.get(id).unwrap().info.layers[0].visible);
    assert_eq!(shown(&s, id, 0, 100, 150), [255, 255, 255, 255]);
    assert!(!s.get(id).unwrap().dirty);
}

/// A field's calculation reads the document's layers (`getOCGs`), as buttons do.
#[test]
fn field_calculations_read_the_documents_layers() {
    let calc = "var l = this.getOCGs(); event.value = l ? String(l.length) : 'none';";
    let out = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R] /CO [5 0 R] >> /OCProperties << /OCGs [6 0 R] /D << /Order [6 0 R] >> >> >>"
            .into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 5 0 R] >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (a) /Rect [10 10 90 30] /P 3 0 R >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (n) /Rect [10 40 90 60] /P 3 0 R /AA << /C << /S /JavaScript /JS 7 0 R >> >> >>".into(),
        "<< /Type /OCG /Name (Red) >>".into(),
        format!("<< /Length {} >>\nstream\n{calc}\nendstream", calc.len()),
    ]);
    let mut s = Session::new();
    let id = s.open("calc.pdf", None, Arc::new(out), None).unwrap();
    s.apply(id, crate::Edit::SetFieldValue { name: "a".into(), value: crate::FieldValue::Text("1".into()) }).unwrap();
    let n = s.get(id).unwrap().form.iter().find(|f| f.name == "n").unwrap().value.clone();
    assert_eq!(n, ["1"], "the calculation saw the document's one layer");
}

/// A layer, the field `a` with `scripts` for its triggers (`/K`, `/V`, `/F` and so on), and `n`,
/// whose calculation shows how it finds the layer and then runs `calculate`.
fn layer_turned_by_field_scripts(scripts: &[(&str, &str)], calculate: &str) -> Arc<Vec<u8>> {
    let escaped = |js: &str| js.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)");
    let actions: String = scripts.iter().map(|(on, js)| format!("/{on} << /S /JavaScript /JS ({}) >> ", escaped(js))).collect();
    let calculate = escaped(&format!("event.value = String(this.getOCGs()[0].state); {calculate}"));
    Arc::new(pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R] /CO [5 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 8 0 R >> >> >> /OCProperties << /OCGs [6 0 R] /D << /Order [6 0 R] >> >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 5 0 R] /Contents 7 0 R /Resources << /Properties << /L1 6 0 R >> >> >>".into(),
        format!("<< /Type /Annot /Subtype /Widget /FT /Tx /T (a) /Rect [10 10 90 30] /P 3 0 R /F 4 /AA << {actions} >> >>"),
        format!("<< /Type /Annot /Subtype /Widget /FT /Tx /T (n) /Rect [10 40 90 60] /P 3 0 R /F 4 /AA << /C << /S /JavaScript /JS ({calculate}) >> >> >>"),
        "<< /Type /OCG /Name (Red) >>".into(),
        "<< /Length 41 >>\nstream\n/OC /L1 BDC 1 0 0 rg 0 0 200 300 re f EMC\nendstream".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
    ]))
}

/// A layer a field's script turns while a value is filled in is turned for the viewer and for
/// the scripts that run after it, whichever trigger it is, and only when the value is taken.
#[test]
fn a_layer_a_field_script_turns_is_turned_when_the_edit_is_made() {
    const OFF: &str = "this.getOCGs()[0].state = false;";
    let set = |s: &mut Session, id: DocId, text: &str| {
        s.apply(id, crate::Edit::SetFieldValue { name: "a".into(), value: crate::FieldValue::Text(text.into()) })
    };
    let value = |s: &Session, id: DocId, name: &str| s.get(id).unwrap().form.iter().find(|f| f.name == name).unwrap().value.join("");
    let on = |s: &Session, id: DocId| s.get(id).unwrap().info.layers[0].visible;
    for trigger in ["K", "V", "F"] {
        let mut s = Session::new();
        let id = s.open("layers.pdf", None, layer_turned_by_field_scripts(&[(trigger, OFF)], ""), None).unwrap();
        let generation = s.get(id).unwrap().layers_generation();
        set(&mut s, id, "x").unwrap();
        assert!(!on(&s, id), "{trigger}: the viewer has it");
        assert_ne!(shown(&s, id, 0, 150, 150), RED, "{trigger}: and draws it");
        assert_ne!(s.get(id).unwrap().layers_generation(), generation, "{trigger}: and is told");
        assert_eq!(value(&s, id, "n"), "false", "{trigger}: a later script of the edit reads it");
        // How the document is shown, not the document: Undo leaves it.
        s.undo(id).unwrap();
        assert!(!on(&s, id), "{trigger}");
    }
    // A refused value turns nothing, whichever script ran before the one that refused it, and a
    // script that fails turns nothing.
    for (scripts, taken) in [
        (vec![("V", "this.getOCGs()[0].state = false; event.rc = false;")], false),
        (vec![("K", OFF), ("V", "event.rc = event.value != 'bad';")], false),
        (vec![("V", "this.getOCGs()[0].state = false; throw new Error('no');")], true),
    ] {
        let mut s = Session::new();
        let id = s.open("layers.pdf", None, layer_turned_by_field_scripts(&scripts, ""), None).unwrap();
        assert_eq!(set(&mut s, id, "bad").is_ok(), taken, "{scripts:?}");
        assert!(on(&s, id), "{scripts:?}");
        if scripts.len() == 2 {
            set(&mut s, id, "good").unwrap();
            assert!(!on(&s, id), "{scripts:?}: this one was taken");
        }
    }
    // In a batch, the edits after it read it, and it is turned once the whole batch is made.
    let mut s = Session::new();
    let id = s.open("layers.pdf", None, layer_turned_by_field_scripts(&[("V", OFF)], ""), None).unwrap();
    let edit = |name: &str| crate::Edit::SetFieldValue { name: name.into(), value: crate::FieldValue::Text("x".into()) };
    s.apply(id, crate::Edit::Batch { label: "Two".into(), edits: vec![edit("a"), edit("missing")] }).unwrap_err();
    assert!(on(&s, id), "a refused batch turns nothing");
    let blank = crate::Edit::InsertBlankPage { at: 0, width: 200.0, height: 300.0 };
    s.apply(id, crate::Edit::Batch { label: "Two".into(), edits: vec![edit("a"), blank] }).unwrap();
    assert!(!on(&s, id));
}

/// What a button's script turns is what the calculations its changes set off read, and what they
/// turn after it stands.
#[test]
fn calculations_read_and_turn_the_layers_after_the_script_that_set_them_off() {
    let script = "this.getOCGs()[0].state = false; getField('a').value = '2';";
    for (calculate, stays) in [("", false), ("this.getOCGs()[0].state = true;", true)] {
        let mut s = Session::new();
        let id = s.open("layers.pdf", None, layer_turned_by_field_scripts(&[], calculate), None).unwrap();
        s.run_javascript(id, script, None).unwrap();
        let doc = s.get(id).unwrap();
        assert_eq!(doc.form.iter().find(|f| f.name == "n").unwrap().value, ["false"], "{calculate:?}");
        assert_eq!(doc.info.layers[0].visible, stays, "{calculate:?}");
    }
    // A script whose changes are refused turns nothing.
    let mut s = Session::new();
    let id = s.open("layers.pdf", None, layer_turned_by_field_scripts(&[], "while (true) {}"), None).unwrap();
    assert!(s.run_javascript(id, script, None).is_err());
    assert!(s.get(id).unwrap().info.layers[0].visible);
}

/// The field highlight a field's script sets is what the next script reads, as a button's is.
#[test]
fn the_highlight_a_field_script_sets_is_read_by_the_next_script() {
    let mut s = Session::new();
    let id = s.open("layers.pdf", None, layer_turned_by_field_scripts(&[("V", "app.runtimeHighlight = true;")], ""), None).unwrap();
    s.apply(id, crate::Edit::SetFieldValue { name: "a".into(), value: crate::FieldValue::Text("x".into()) }).unwrap();
    assert_eq!(s.run_javascript(id, "app.runtimeHighlight", None).unwrap().result.as_deref(), Some("true"));
}
