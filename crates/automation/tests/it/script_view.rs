//! What scripts read of the viewer and turn in it, through the tool table: the page being read
//! (`this.pageNum`) and the layers (`ocg.state`).

use pdfcraft_automation::{Automation, Content};
use serde_json::{Value, json};

fn tool(a: &mut Automation, name: &str, args: Value) -> Value {
    match a.call(name, &args).unwrap().remove(0) {
        Content::Json(value) => value,
        other => panic!("expected JSON: {other:?}"),
    }
}

/// One page whose red fill is in a layer.
const LAYER: &[u8] = b"%PDF-1.7
1 0 obj << /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [5 0 R] /D << /Order [5 0 R] >> >> >> endobj
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >> endobj
3 0 obj << /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Properties << /L1 5 0 R >> >> >> endobj
4 0 obj << /Length 41 >>
stream
/OC /L1 BDC 1 0 0 rg 0 0 200 300 re f EMC
endstream
endobj
5 0 obj << /Type /OCG /Name (Red) >> endobj
trailer << /Root 1 0 R >>
%%EOF";

/// `page_render` draws the page as its view settings are now: a script that only turns a layer
/// off changes no byte of the document, and the page must still be drawn again without it.
#[test]
fn page_render_draws_a_layer_a_script_turned_off() {
    let dir = std::env::temp_dir().join(format!("pdfcraft-js-layer-render-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("layer.pdf"), LAYER).unwrap();
    let mut a = Automation::new().with_root(&dir).unwrap();
    let id = tool(&mut a, "doc_open", json!({ "path": "layer.pdf" }))["doc"].as_u64().unwrap();
    let centre = |a: &mut Automation| {
        let (w, h, px) = a.render_pixels(id, 1, 1.0).unwrap();
        let i = ((h / 2 * w + w / 2) * 4) as usize;
        px[i..i + 3].to_vec()
    };
    assert_eq!(centre(&mut a), [255, 0, 0]);
    let out = tool(&mut a, "js_run", json!({ "doc": id, "script": "this.getOCGs()[0].state = false;" }));
    assert_eq!(out["error"], Value::Null, "{out}");
    assert_eq!(centre(&mut a), [255, 255, 255], "the layer the script turned off is not drawn");
    let out = tool(&mut a, "js_run", json!({ "doc": id, "script": "this.getOCGs()[0].state = true;" }));
    assert_eq!(out["error"], Value::Null, "{out}");
    assert_eq!(centre(&mut a), [255, 0, 0], "and is drawn again once a script turns it on");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Three pages and every way a script runs: a button's Mouse Up script (`note`), a calculation
/// an edit sets off (`sum`), and the console.
fn every_script_pdf() -> String {
    let page = |extra: &str| format!("<< /Type /Page /Parent 2 0 R {extra} >>");
    let text = |name: &str, extra: &str| {
        format!("<< /Type /Annot /Subtype /Widget /FT /Tx /T ({name}) /F 4 /Rect [10 10 90 30] /P 3 0 R /DA (/Helv 10 Tf 0 g) {extra} >>")
    };
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [6 0 R 7 0 R 8 0 R 9 0 R] /CO [8 0 R] >> >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 /MediaBox [0 0 200 300] >>".into(),
        page("/Annots [6 0 R 7 0 R 8 0 R 9 0 R]"),
        page(""),
        page(""),
        text("a", ""),
        text("note", ""),
        text("sum", "/AA << /C << /S /JavaScript /JS (event.value = 'c' + this.pageNum;) >> >>"),
        "<< /Type /Annot /Subtype /Widget /FT /Btn /Ff 65536 /T (b) /F 4 /Rect [10 40 90 60] /P 3 0 R \
         /A << /S /JavaScript /JS (getField\\('note'\\).value = 'p' + this.pageNum;) >> >>"
            .into(),
    ];
    let mut out = "%PDF-1.7\n".to_string();
    for (i, o) in objs.iter().enumerate() {
        out.push_str(&format!("{} 0 obj\n{o}\nendobj\n", i + 1));
    }
    out.push_str("trailer << /Root 1 0 R >>\n%%EOF");
    out
}

/// Every script reads one page as `this.pageNum`: the page a script went to last. A page that has
/// gone is the last one left.
#[test]
fn every_script_reads_the_page_a_script_went_to() {
    let dir = std::env::temp_dir().join(format!("pdfcraft-one-script-page-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("pages.pdf"), every_script_pdf()).unwrap();
    let mut a = Automation::new().with_root(&dir).unwrap();
    let id = tool(&mut a, "doc_open", json!({ "path": "pages.pdf" }))["doc"].as_u64().unwrap();
    let run = |a: &mut Automation, script: &str| tool(a, "js_run", json!({ "doc": id, "script": script }))["result"].clone();
    let mut fill = 0;
    // What the console, the button and the calculation each read.
    let mut read = |a: &mut Automation| {
        let console = run(a, "this.pageNum");
        tool(a, "js_event", json!({ "doc": id, "field": "b", "event": "mouse_up" }));
        fill += 1;
        tool(a, "form_fill", json!({ "doc": id, "values": { "a": fill.to_string() } }));
        let rest = run(a, "[getField('note').value, getField('sum').value].join(' ')");
        format!("{} {}", console.as_str().unwrap(), rest.as_str().unwrap())
    };
    assert_eq!(read(&mut a), "0 p0 c0");
    // A script goes to another page: the request is reported, and the next scripts read it.
    let out = tool(&mut a, "js_run", json!({ "doc": id, "script": "this.pageNum = 2" }));
    assert_eq!(out["requests"], json!([{ "page": 3 }]), "{out}");
    assert_eq!(read(&mut a), "2 p2 c2", "the page a script went to");
    tool(&mut a, "page_delete", json!({ "doc": id, "pages": [2] }));
    assert_eq!(run(&mut a, "this.pageNum + ' of ' + this.numPages"), json!("1 of 2"));
    let _ = std::fs::remove_dir_all(&dir);
}
