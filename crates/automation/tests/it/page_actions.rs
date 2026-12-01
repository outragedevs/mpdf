//! Page actions and timers through the tool table (#169): `js_page` reads a page as the viewer
//! does, `js_advance` moves the script clock on, and `page_render` draws what they show.

use pdfcraft_automation::{Automation, Content};
use serde_json::{Value, json};

fn tool(a: &mut Automation, name: &str, args: Value) -> Value {
    match a.call(name, &args).unwrap().remove(0) {
        Content::Json(value) => value,
        other => panic!("expected JSON: {other:?}"),
    }
}

/// Two pages; on the first, two frames over one another (red showing, green hidden) and a
/// page-open action flipping them every 100 ms, with a page-close action stopping it.
fn animation_pdf() -> Vec<u8> {
    let fill = |rgb: &str| {
        let body = format!("{rgb} rg 0 0 100 100 re f");
        format!("<< /Type /XObject /Subtype /Form /BBox [0 0 100 100] /Length {} >>\nstream\n{body}\nendstream", body.len())
    };
    let open = "var on = 0; function flip() { getField('f' + on).display = display.hidden; on = 1 - on; getField('f' + on).display = display.visible; } \
                var t = app.setInterval('flip()', 100);";
    let objs: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R] >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R 10 0 R] /Count 2 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 5 0 R] /AA << /O << /S /JavaScript /JS 8 0 R >> /C << /S /JavaScript /JS 9 0 R >> >> >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Btn /Ff 65536 /T (f0) /F 4 /Rect [0 0 200 300] /P 3 0 R /AP << /N 6 0 R >> >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Btn /Ff 65536 /T (f1) /F 6 /Rect [0 0 200 300] /P 3 0 R /AP << /N 7 0 R >> >>".into(),
        fill("1 0 0"),
        fill("0 1 0"),
        format!("<< /Length {} >>\nstream\n{open}\nendstream", open.len()),
        "<< /Length 20 >>\nstream\napp.clearInterval(t)\nendstream".into(),
        "<< /Type /Page /Parent 2 0 R >>".into(),
    ];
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
fn js_page_and_js_advance_run_an_animation_that_page_render_draws() {
    let dir = std::env::temp_dir().join(format!("pdfcraft-page-actions-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("anim.pdf"), animation_pdf()).unwrap();
    let mut a = Automation::new().with_root(&dir).unwrap();
    let id = tool(&mut a, "doc_open", json!({ "path": "anim.pdf" }))["doc"].as_u64().unwrap();
    let centre = |a: &mut Automation| {
        let (w, h, px) = a.render_pixels(id, 1, 1.0).unwrap();
        let i = ((h / 2 * w + w / 2) * 4) as usize;
        px[i..i + 3].to_vec()
    };
    assert_eq!(centre(&mut a), [255, 0, 0]);
    let out = tool(&mut a, "js_page", json!({ "doc": id, "page": 1 }));
    assert_eq!((out["errors"].clone(), out["next_timer_in_ms"].clone()), (json!([]), json!(100.0)), "{out}");
    let out = tool(&mut a, "js_advance", json!({ "doc": id, "ms": 150 }));
    assert_eq!((out["ran"].clone(), out["pages"].clone(), out["edited"].clone()), (json!(1), json!([1]), json!(false)), "{out}");
    assert_eq!(out["next_timer_in_ms"], json!(50.0));
    assert_eq!(centre(&mut a), [0, 255, 0], "page_render draws the frame the timer showed");
    let out = tool(&mut a, "js_advance", json!({ "doc": id, "ms": 1000 }));
    assert_eq!(out["ran"], json!(10), "{out}");
    assert_eq!(centre(&mut a), [0, 255, 0]);
    assert!(a.call("js_advance", &json!({ "doc": id, "ms": 3_600_001 })).is_err());
    let out = tool(&mut a, "js_page", json!({ "doc": id, "page": 2 }));
    assert_eq!(out["next_timer_in_ms"], Value::Null, "the page's close action cleared the interval: {out}");
    let doc = a.session().get(pdfcraft_engine::DocId(id)).unwrap();
    assert!(!doc.dirty && doc.undo_depth() == 0, "the frames turned in the view only");
}

/// A page whose open action starts a 10 ms interval.
const INTERVAL: &[u8] = b"%PDF-1.7
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >> endobj
3 0 obj << /Type /Page /Parent 2 0 R /AA << /O << /S /JavaScript /JS (var n = 0; app.setInterval\\('n++', 10\\);) >> >> >> endobj
trailer << /Root 1 0 R >>
%%EOF";

/// `js_advance` runs at most 6,000 timers, even with one still due where the clock ends: that
/// one runs at the next call.
#[test]
fn js_advance_runs_no_more_timers_than_its_cap() {
    let dir = std::env::temp_dir().join(format!("pdfcraft-js-advance-cap-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("interval.pdf"), INTERVAL).unwrap();
    let mut a = Automation::new().with_root(&dir).unwrap();
    let id = tool(&mut a, "doc_open", json!({ "path": "interval.pdf" }))["doc"].as_u64().unwrap();
    tool(&mut a, "js_page", json!({ "doc": id, "page": 1 }));
    let out = tool(&mut a, "js_advance", json!({ "doc": id, "ms": 60_010 }));
    assert_eq!((out["ran"].clone(), out["stopped_early"].clone()), (json!(6000), json!(true)), "{out:?}");
    let out = tool(&mut a, "js_advance", json!({ "doc": id, "ms": 0 }));
    assert_eq!(out["ran"], json!(1), "{out:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// One page with a text field, and no scripts of its own.
const PLAIN: &[u8] = b"%PDF-1.7
1 0 obj << /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] >> >> endobj
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >> endobj
3 0 obj << /Type /Page /Parent 2 0 R /Annots [4 0 R] >> endobj
4 0 obj << /Type /Annot /Subtype /Widget /FT /Tx /T (f0) /Rect [50 100 150 200] /P 3 0 R >> endobj
trailer << /Root 1 0 R >>
%%EOF";

/// A time-out set before any tool read the script clock falls due after its delay on that
/// clock: the first `js_advance` starts the clock where it stands and must not count the
/// delay a second time from the timer's own due time.
#[test]
fn js_advance_fires_a_time_out_set_before_the_clock_was_first_read() {
    let dir = std::env::temp_dir().join(format!("pdfcraft-js-advance-first-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("plain.pdf"), PLAIN).unwrap();
    let mut a = Automation::new().with_root(&dir).unwrap();
    let id = tool(&mut a, "doc_open", json!({ "path": "plain.pdf" }))["doc"].as_u64().unwrap();
    let out = tool(&mut a, "js_run", json!({ "doc": id, "script": "app.setTimeOut('console.println(\"fired\")', 50);" }));
    assert_eq!(out["error"], Value::Null, "{out}");
    let out = tool(&mut a, "js_advance", json!({ "doc": id, "ms": 49 }));
    assert_eq!((out["ran"].clone(), out["next_timer_in_ms"].clone()), (json!(0), json!(1.0)), "{out}");
    let out = tool(&mut a, "js_advance", json!({ "doc": id, "ms": 1 }));
    assert_eq!((out["ran"].clone(), out["console"].clone(), out["next_timer_in_ms"].clone()), (json!(1), json!(["fired"]), Value::Null), "{out}");
    assert_eq!(out["clock_ms"], json!(50.0));
    let _ = std::fs::remove_dir_all(&dir);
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

/// `js_page` runs every action of the page before it returns, however many the page carries
/// (the viewer runs a share of them each frame), and says that none is left waiting.
#[test]
fn js_page_runs_every_action_of_a_page_with_many() {
    let annots: String = (0..40).map(|i| format!("{} 0 R ", 4 + i)).collect();
    let mut pdf = format!(
        "%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >> endobj\n\
         3 0 obj << /Type /Page /Parent 2 0 R /Annots [{annots}] /AA << /O << /S /JavaScript /JS (var n = 0;) >> >> >> endobj\n"
    );
    for i in 0..40 {
        pdf.push_str(&format!(
            "{} 0 obj << /Type /Annot /Subtype /Screen /Rect [0 0 1 1] /AA << /PO << /S /JavaScript /JS (n++;) >> >> >> endobj\n",
            4 + i
        ));
    }
    pdf.push_str("trailer << /Root 1 0 R >>\n%%EOF");
    let dir = std::env::temp_dir().join(format!("pdfcraft-js-page-many-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("many.pdf"), pdf).unwrap();
    let mut a = Automation::new().with_root(&dir).unwrap();
    let id = tool(&mut a, "doc_open", json!({ "path": "many.pdf" }))["doc"].as_u64().unwrap();
    let out = tool(&mut a, "js_page", json!({ "doc": id, "page": 1 }));
    assert_eq!((out["page_actions_waiting"].clone(), out["errors"].clone()), (json!(0), json!([])), "{out}");
    let out = tool(&mut a, "js_run", json!({ "doc": id, "script": "n" }));
    assert_eq!(out["result"], json!("40"), "{out}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Scripts a document runs on its own are off by default: `doc_open` runs no open action. The
/// tools that ask for page actions and timers by name still run them, and `js_enabled`'s
/// `automatic` turns the rest on for documents opened after it.
#[test]
fn doc_open_runs_no_open_action_unless_automatic_scripts_are_turned_on() {
    let pdf = "%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R /OpenAction << /S /JavaScript /JS (var opened = 1;) >> >> endobj\n\
               2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >> endobj\n\
               3 0 obj << /Type /Page /Parent 2 0 R /AA << /O << /S /JavaScript /JS (var paged = 1; app.setTimeOut\\('var timed = 1;', 10\\);) >> >> >> endobj\n\
               trailer << /Root 1 0 R >>\n%%EOF";
    let dir = std::env::temp_dir().join(format!("pdfcraft-automatic-scripts-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("auto.pdf"), pdf).unwrap();
    let mut a = Automation::new().with_root(&dir).unwrap();
    assert_eq!(tool(&mut a, "js_enabled", json!({})), json!({ "enabled": true, "automatic": false }));
    let seen = |a: &mut Automation, id: u64| {
        tool(a, "js_run", json!({ "doc": id, "script": "[typeof opened, typeof paged, typeof timed].join(' ')" }))["result"].clone()
    };
    let id = tool(&mut a, "doc_open", json!({ "path": "auto.pdf" }))["doc"].as_u64().unwrap();
    assert_eq!(seen(&mut a, id), json!("undefined undefined undefined"));
    // Asked for by name, the page's actions and the timer they set run.
    let out = tool(&mut a, "js_page", json!({ "doc": id, "page": 1 }));
    assert_eq!(out["next_timer_in_ms"], json!(10.0), "{out}");
    assert_eq!(tool(&mut a, "js_advance", json!({ "doc": id, "ms": 10 }))["ran"], json!(1));
    assert_eq!(seen(&mut a, id), json!("undefined number number"));

    assert_eq!(tool(&mut a, "js_enabled", json!({ "automatic": true }))["automatic"], json!(true));
    let id = tool(&mut a, "doc_open", json!({ "path": "auto.pdf" }))["doc"].as_u64().unwrap();
    assert_eq!(seen(&mut a, id), json!("number undefined undefined"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `js_enabled` reads both of its arguments before it sets either. A call whose `automatic` is
/// no boolean is refused with JavaScript still on and the open document's script state (a
/// global, here) as it was: `enabled: false` was applied first, which replaced the runtime of
/// every open document before the error was returned.
#[test]
fn js_enabled_refused_for_one_argument_changes_nothing() {
    let pdf = "%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
               2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >> endobj\n\
               3 0 obj << /Type /Page /Parent 2 0 R >> endobj\n\
               trailer << /Root 1 0 R >>\n%%EOF";
    let dir = std::env::temp_dir().join(format!("pdfcraft-js-enabled-args-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("plain.pdf"), pdf).unwrap();
    let mut a = Automation::new().with_root(&dir).unwrap();
    let id = tool(&mut a, "doc_open", json!({ "path": "plain.pdf" }))["doc"].as_u64().unwrap();
    tool(&mut a, "js_run", json!({ "doc": id, "script": "var kept = 7;" }));
    assert!(a.call("js_enabled", &json!({ "enabled": false, "automatic": "yes" })).is_err());
    assert!(a.call("js_enabled", &json!({ "enabled": "no", "automatic": true })).is_err());
    assert_eq!(tool(&mut a, "js_enabled", json!({})), json!({ "enabled": true, "automatic": false }));
    assert_eq!(tool(&mut a, "js_run", json!({ "doc": id, "script": "typeof kept" }))["result"], json!("number"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `js_enabled` given the setting it already has changes nothing. With `automatic: true` while
/// it was on, the page every open document is at was forgotten, so the next `js_page` for the
/// same page ran its open actions again.
#[test]
fn js_enabled_with_the_setting_it_has_runs_no_page_action_again() {
    let pdf = "%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
               2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >> endobj\n\
               3 0 obj << /Type /Page /Parent 2 0 R /AA << /O << /S /JavaScript /JS (if \\(typeof n == 'undefined'\\) var n = 0; n++;) >> >> >> endobj\n\
               trailer << /Root 1 0 R >>\n%%EOF";
    let dir = std::env::temp_dir().join(format!("pdfcraft-js-enabled-same-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("count.pdf"), pdf).unwrap();
    let mut a = Automation::new().with_root(&dir).unwrap();
    let id = tool(&mut a, "doc_open", json!({ "path": "count.pdf" }))["doc"].as_u64().unwrap();
    let opened = |a: &mut Automation| tool(a, "js_run", json!({ "doc": id, "script": "n" }))["result"].clone();
    assert_eq!(tool(&mut a, "js_enabled", json!({ "automatic": true })), json!({ "enabled": true, "automatic": true }));
    tool(&mut a, "js_page", json!({ "doc": id, "page": 1 }));
    assert_eq!(opened(&mut a), json!("1"));
    for same in [json!({ "automatic": true }), json!({ "enabled": true }), json!({ "enabled": true, "automatic": true }), json!({})] {
        assert_eq!(tool(&mut a, "js_enabled", same.clone()), json!({ "enabled": true, "automatic": true }));
        tool(&mut a, "js_page", json!({ "doc": id, "page": 1 }));
        assert_eq!(opened(&mut a), json!("1"), "{same}: the page was open, and is not opened again");
    }
    // Turned off and on, the setting did change: the page counts as not read, as documented.
    tool(&mut a, "js_enabled", json!({ "automatic": false }));
    tool(&mut a, "js_enabled", json!({ "automatic": true }));
    tool(&mut a, "js_page", json!({ "doc": id, "page": 1 }));
    assert_eq!(opened(&mut a), json!("2"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Three pages and every way a script runs: a timer page 1's open action sets (`seen`), a
/// button's Mouse Up script (`note`), a calculation an edit sets off (`sum`), and the console.
fn every_script_pdf() -> String {
    let page = |extra: &str| format!("<< /Type /Page /Parent 2 0 R {extra} >>");
    let text = |name: &str, extra: &str| {
        format!("<< /Type /Annot /Subtype /Widget /FT /Tx /T ({name}) /F 4 /Rect [10 10 90 30] /P 3 0 R /DA (/Helv 10 Tf 0 g) {extra} >>")
    };
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [6 0 R 7 0 R 8 0 R 9 0 R] /CO [8 0 R] >> >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 /MediaBox [0 0 200 300] >>".into(),
        page(
            "/Annots [6 0 R 7 0 R 8 0 R 9 0 R] /AA << /O << /S /JavaScript /JS (var seen = -1; app.setInterval\\('seen = this.pageNum', 100\\);) >> >>",
        ),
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

/// Every script reads one page as `this.pageNum`: the page `js_page` last read, or the page a
/// script went to since. `js_page` used to tell page actions and timers alone, so after it had
/// read page 3 the console, a button and a calculation still read page 1, and the page a
/// script set was read by nothing.
#[test]
fn every_script_reads_the_page_js_page_read_or_a_script_went_to() {
    let dir = std::env::temp_dir().join(format!("pdfcraft-one-script-page-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("pages.pdf"), every_script_pdf()).unwrap();
    let mut a = Automation::new().with_root(&dir).unwrap();
    let id = tool(&mut a, "doc_open", json!({ "path": "pages.pdf" }))["doc"].as_u64().unwrap();
    let run = |a: &mut Automation, script: &str| tool(a, "js_run", json!({ "doc": id, "script": script }))["result"].clone();
    let mut fill = 0;
    // What the console, the timer, the button and the calculation each read.
    let mut read = |a: &mut Automation| {
        let console = run(a, "this.pageNum");
        tool(a, "js_advance", json!({ "doc": id, "ms": 100 }));
        tool(a, "js_event", json!({ "doc": id, "field": "b", "event": "mouse_up" }));
        fill += 1;
        tool(a, "form_fill", json!({ "doc": id, "values": { "a": fill.to_string() } }));
        let rest = run(a, "[seen, getField('note').value, getField('sum').value].join(' ')");
        format!("{} {}", console.as_str().unwrap(), rest.as_str().unwrap())
    };
    tool(&mut a, "js_page", json!({ "doc": id, "page": 1 }));
    assert_eq!(read(&mut a), "0 0 p0 c0");
    tool(&mut a, "js_page", json!({ "doc": id, "page": 3 }));
    assert_eq!(read(&mut a), "2 2 p2 c2", "the page js_page read");
    // A script goes to another page: the request is reported, and the next scripts read it.
    let out = tool(&mut a, "js_run", json!({ "doc": id, "script": "this.pageNum = 1" }));
    assert_eq!(out["requests"], json!([{ "page": 2 }]), "{out}");
    assert_eq!(read(&mut a), "1 1 p1 c1", "the page a script went to");
    // Read again at the page it was read at last: no page change, and that page all the same.
    tool(&mut a, "js_page", json!({ "doc": id, "page": 3 }));
    assert_eq!(read(&mut a), "2 2 p2 c2");
    // The page read moves with its page when the pages before it change, and a page that has
    // gone is the last one left.
    tool(&mut a, "page_delete", json!({ "doc": id, "pages": [2] }));
    assert_eq!(run(&mut a, "this.pageNum + ' of ' + this.numPages"), json!("1 of 2"));
    tool(&mut a, "page_delete", json!({ "doc": id, "pages": [2] }));
    assert_eq!(run(&mut a, "this.pageNum + ' of ' + this.numPages"), json!("0 of 1"));
    let _ = std::fs::remove_dir_all(&dir);
}
