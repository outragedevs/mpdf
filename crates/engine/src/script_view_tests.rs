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
