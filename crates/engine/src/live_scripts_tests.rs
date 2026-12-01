use std::sync::Arc;

use super::screen_config;
use crate::{DocId, Session};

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

/// A form XObject filling 100 × 100 with colour `rgb`.
fn fill(rgb: &str) -> String {
    let body = format!("{rgb} rg 0 0 100 100 re f");
    format!("<< /Type /XObject /Subtype /Form /BBox [0 0 100 100] /Length {} >>\nstream\n{body}\nendstream", body.len())
}

/// A push button widget on page 3 0 R at [50 100 150 200].
fn widget(name: &str, flags: u32, extra: &str) -> String {
    format!("<< /Type /Annot /Subtype /Widget /FT /Btn /Ff 65536 /T ({name}) /F {flags} /Rect [50 100 150 200] /P 3 0 R {extra} >>")
}

/// Two pages; on the first, an animation as the LaTeX `animate` package builds one: three
/// frames as push buttons over one another (red showing, green and blue hidden), and a widget
/// whose page-open action defines the player and starts an interval and whose page-close
/// action stops it.
fn animation_pdf() -> Vec<u8> {
    pdf(&animation_objects())
}

/// The objects of [`animation_pdf`], the catalog first.
fn animation_objects() -> Vec<String> {
    let open = "if (typeof on == 'undefined') { var on = 0; var t = null; } \
                function show(i) { getField('f' + on).display = display.hidden; on = i; getField('f' + on).display = display.visible; } \
                function step() { show((on + 1) % 3); } t = app.setInterval('step()', 100);";
    vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R 6 0 R 7 0 R] >> >>".into(), // 1
        "<< /Type /Pages /Kids [3 0 R 12 0 R] /Count 2 /MediaBox [0 0 200 300] >>".into(),            // 2
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 5 0 R 6 0 R 7 0 R] >>".into(),                   // 3
        widget("f0", 4, "/AP << /N 8 0 R >>"),                                                        // 4
        widget("f1", 6, "/AP << /N 9 0 R >>"),                                                        // 5
        widget("f2", 6, "/AP << /N 10 0 R >>"),                                                       // 6
        widget("anim", 4, "/AA << /PO << /S /JavaScript /JS 11 0 R >> /PC << /S /JavaScript /JS (app.clearInterval\\(t\\);) >> >>"), // 7
        fill("1 0 0"),                                                                                // 8
        fill("0 1 0"),                                                                                // 9
        fill("0 0 1"),                                                                                // 10
        format!("<< /Length {} >>\nstream\n{open}\nendstream", open.len()),                           // 11
        "<< /Type /Page /Parent 2 0 R >>".into(),                                                     // 12
    ]
}

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

/// RGBA at PDF point (x, y) on `page` as the viewer draws it (1 px/pt, page height 300).
fn shown(s: &Session, id: DocId, page: usize, x: u32, y: u32) -> [u8; 4] {
    let doc = s.get(id).unwrap();
    let mut r = pdfcraft_render::PageRenderer::new(doc.display.clone(), screen_config(doc));
    let out = r.render(pdfcraft_render::RenderRequest { page, scale: 1.0, ..Default::default() });
    assert!(out.error.is_none(), "{:?}", out.error);
    let i = (((300 - y) * out.width + x) * 4) as usize;
    out.rgba[i..i + 4].try_into().unwrap()
}

/// RGBA at (x, y) on `page` as it prints or exports: the document itself.
fn printed(s: &Session, id: DocId, page: usize, x: u32, y: u32) -> [u8; 4] {
    let doc = s.get(id).unwrap();
    let mut r = pdfcraft_render::PageRenderer::new(doc.bytes.clone(), doc.config.clone());
    let out = r.render(pdfcraft_render::RenderRequest { page, scale: 1.0, ..Default::default() });
    let i = (((300 - y) * out.width + x) * 4) as usize;
    out.rgba[i..i + 4].try_into().unwrap()
}

#[test]
fn page_actions_start_timers_that_turn_an_animations_frames_without_changing_the_document() {
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("animation.pdf", None, Arc::new(animation_pdf()), None).unwrap();
    let bytes = s.get(id).unwrap().bytes.clone();
    assert_eq!(shown(&s, id, 0, 100, 150), RED);
    assert_eq!(s.next_timer(id), None);
    let run = s.show_page(id, 0, 1000.0);
    assert!(run.output.errors.is_empty(), "{run:?}");
    assert_eq!(s.next_timer(id), Some(1100.0));
    assert!(s.show_page(id, 0, 1010.0).is_empty(), "the same page again runs nothing");
    assert!(s.run_timers(id, 1050.0).is_empty(), "not due yet");
    let run = s.run_timers(id, 1100.0);
    assert_eq!((run.pages.as_slice(), run.edited, run.ran), ([0].as_slice(), false, 1), "{run:?}");
    assert_eq!(shown(&s, id, 0, 100, 150), GREEN);
    assert_eq!(printed(&s, id, 0, 100, 150), RED, "printing and export draw the document");
    assert_eq!(s.next_timer(id), Some(1200.0));
    let doc = s.get(id).unwrap();
    assert!(Arc::ptr_eq(&doc.bytes, &bytes) && !doc.dirty && doc.undo_depth() == 0, "the frames turn in the view, not in the document");
    // An interval that fell behind runs once and counts on from now.
    assert_eq!(s.run_timers(id, 1450.0).ran, 1);
    assert_eq!(shown(&s, id, 0, 100, 150), BLUE);
    assert_eq!(s.next_timer(id), Some(1550.0));
    // A button runs in the same realm: the page action's functions and state are there.
    let o = s.run_javascript(id, "step();", Some("f0")).unwrap();
    assert_eq!(o.error, None);
    let o = s.run_javascript(id, "on", None).unwrap();
    assert_eq!(o.result.as_deref(), Some("0"));
    // Leaving the page runs its close action, which clears the interval.
    s.show_page(id, 1, 1500.0);
    assert_eq!(s.next_timer(id), None);
    // With JavaScript off, page actions don't run.
    s.set_javascript(false);
    assert!(s.show_page(id, 0, 1600.0).is_empty());
    assert_eq!(s.next_timer(id), None);
}

#[test]
fn a_button_that_shows_a_frame_changes_the_document_and_the_views_frame_gives_way() {
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("animation.pdf", None, Arc::new(animation_pdf()), None).unwrap();
    s.show_page(id, 0, 0.0);
    s.run_timers(id, 100.0);
    assert_eq!(shown(&s, id, 0, 100, 150), GREEN);
    s.run_javascript(id, "step();", Some("f0")).unwrap();
    assert_eq!(shown(&s, id, 0, 100, 150), BLUE);
    assert!(s.get(id).unwrap().dirty, "a button's change is the document's");
    assert_eq!(printed(&s, id, 0, 100, 150), BLUE);
    s.run_timers(id, 200.0);
    assert_eq!(shown(&s, id, 0, 100, 150), RED);
}

#[test]
fn a_timer_runs_unasked_so_its_alerts_and_requests_go_to_the_console() {
    let open = "app.setTimeOut('app.alert(\"hi\"); this.print(); app.launchURL(\"https://example.com\");', 50);";
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("t.pdf", None, Arc::new(timer_pdf(open)), None).unwrap();
    assert!(s.show_page(id, 0, 0.0).output.errors.is_empty());
    let run = s.run_timers(id, 50.0);
    assert_eq!(run.ran, 1);
    assert!(run.output.alerts.is_empty() && run.output.requests.is_empty(), "{run:?}");
    assert!(run.output.console.iter().any(|l| l.contains("hi")), "{run:?}");
    assert_eq!(s.next_timer(id), None, "a time-out runs once");
}

#[test]
fn a_fresh_realm_has_no_timers_and_a_timer_writing_a_value_is_one_undoable_edit() {
    let open = "app.setInterval('getField(\"f0\").value = \"x\";', 10);";
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("t.pdf", None, Arc::new(timer_pdf(open)), None).unwrap();
    s.show_page(id, 0, 0.0);
    let run = s.run_timers(id, 10.0);
    assert!(run.edited && run.output.errors.is_empty(), "{run:?}");
    assert_eq!(s.get(id).unwrap().undo_depth(), 1);
    assert!(s.next_timer(id).is_some());
    s.invalidate_javascript(id);
    assert_eq!(s.next_timer(id), None, "the timers went with the realm");
}

/// One page with a text field f0 whose page-open action is `open`.
fn timer_pdf(open: &str) -> Vec<u8> {
    pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R] /AA << /O 5 0 R >> >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (f0) /Rect [50 100 150 200] /P 3 0 R >>".into(),
        "<< /S /JavaScript /JS 6 0 R >>".into(),
        format!("<< /Length {} >>\nstream\n{open}\nendstream", open.len()),
    ])
}

/// An animation as `animate` builds one by default (method=icon): hidden frames are buttons
/// holding the icons, and the player gives the one showing button a frame's icon.
#[test]
fn a_timer_giving_a_button_another_icon_draws_that_icon_in_its_place() {
    let open = "if (typeof on == 'undefined') { var on = 0; var fr = [getField('f0').buttonGetIcon(), getField('f1').buttonGetIcon()]; } \
                app.setInterval('on = 1 - on; getField(\"anim\").buttonSetIcon(fr[on]);', 100);";
    let out = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R 6 0 R] >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 5 0 R 6 0 R] >>".into(),
        widget("anim", 4, "/AP << /N 7 0 R >> /MK << /I 7 0 R >> /AA << /PO << /S /JavaScript /JS 9 0 R >> >>"),
        widget("f0", 6, "/AP << /N 7 0 R >> /MK << /I 7 0 R >>"),
        widget("f1", 6, "/AP << /N 8 0 R >> /MK << /I 8 0 R >>"),
        fill("1 0 0"),
        fill("0 1 0"),
        format!("<< /Length {} >>\nstream\n{open}\nendstream", open.len()),
    ]);
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("icons.pdf", None, Arc::new(out), None).unwrap();
    assert_eq!(shown(&s, id, 0, 100, 150), RED);
    assert!(s.show_page(id, 0, 0.0).output.errors.is_empty());
    let run = s.run_timers(id, 100.0);
    assert_eq!((run.pages.as_slice(), run.output.errors.len()), ([0].as_slice(), 0), "{run:?}");
    assert_eq!(shown(&s, id, 0, 100, 150), GREEN);
    assert_eq!(printed(&s, id, 0, 100, 150), RED);
    s.run_timers(id, 200.0);
    assert_eq!(shown(&s, id, 0, 100, 150), RED, "its own icon again");
    assert!(!s.get(id).unwrap().dirty);
}

#[test]
fn get_ocgs_turns_a_layer_in_the_view() {
    let open = "this.getOCGs()[0].state = false;";
    let out = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [5 0 R] /D << /Order [5 0 R] >> >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Properties << /L1 5 0 R >> >> /AA << /O << /S /JavaScript /JS 6 0 R >> >> >>"
            .into(),
        "<< /Length 41 >>\nstream\n/OC /L1 BDC 1 0 0 rg 0 0 200 300 re f EMC\nendstream".into(),
        "<< /Type /OCG /Name (Red) >>".into(),
        format!("<< /Length {} >>\nstream\n{open}\nendstream", open.len()),
    ]);
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("layers.pdf", None, Arc::new(out), None).unwrap();
    assert_eq!(shown(&s, id, 0, 100, 150), RED);
    let run = s.show_page(id, 0, 0.0);
    assert!(run.layers && run.output.errors.is_empty(), "{run:?}");
    assert!(!s.get(id).unwrap().info.layers[0].visible);
    assert_eq!(shown(&s, id, 0, 100, 150), [255, 255, 255, 255]);
    assert!(!s.get(id).unwrap().dirty);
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

/// With automatic scripts on, the document-level scripts are the opening scripts: a layer
/// they turn is turned, as one a page's open action turns is. They run inside the realm's
/// first script, and what they turned used to be left behind there.
#[test]
fn a_document_script_turns_a_layer_on_opening() {
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("layers.pdf", None, Arc::new(layer_turned_by_a_document_script()), None).unwrap();
    assert!(s.take_js_output(id).errors.is_empty());
    assert!(!s.get(id).unwrap().info.layers[0].visible, "the opening script turned the layer off");
    assert_eq!(shown(&s, id, 0, 100, 150), [255, 255, 255, 255]);
    assert!(!s.get(id).unwrap().dirty, "how the document is shown, not the document");
    assert_eq!(s.run_javascript(id, "this.getOCGs()[0].state", None).unwrap().result.as_deref(), Some("false"));
}

/// With automatic scripts off they run inside the first script the reader asks for, and may
/// change the form alone (`why/live-scripts-off.md`): the layer stays, for the viewer and for
/// that script.
#[test]
fn a_document_script_turns_no_layer_while_automatic_scripts_are_off() {
    let mut s = Session::new();
    let id = s.open("layers.pdf", None, Arc::new(layer_turned_by_a_document_script()), None).unwrap();
    let o = s.run_javascript(id, "seven() + ' ' + this.getOCGs()[0].state", None).unwrap();
    assert_eq!((o.error.clone(), o.result.as_deref()), (None, Some("7 true")));
    assert!(o.layers.is_empty(), "{:?}", o.layers);
    assert!(s.get(id).unwrap().info.layers[0].visible);
    assert_eq!(shown(&s, id, 0, 100, 150), RED);
    // Asked for, it is turned.
    s.run_javascript(id, "this.getOCGs()[0].state = false", None).unwrap();
    assert!(!s.get(id).unwrap().info.layers[0].visible);
}

/// A script the reader asked for starts with the setting of that moment and may wait on a
/// dialog. Automatic scripts turned off while it waits hold for the document-level scripts
/// that ran inside it: the layer they turned was turned all the same when the run finished.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_document_script_turns_no_layer_once_automatic_scripts_went_off_while_it_ran() {
    use crate::js::InteractiveEvent;
    let wait = std::time::Duration::from_secs(5);
    let finish = |turn_off: bool, on_again: bool| {
        let mut s = Session::new().with_automatic_scripts(true);
        let id = s.open("layers.pdf", None, Arc::new(layer_turned_by_a_document_script()), None).unwrap();
        // The layer back on and a new realm: the next script runs the document scripts first.
        s.run_javascript(id, "this.getOCGs()[0].state = true", None).unwrap();
        s.invalidate_javascript(id);
        assert!(s.get(id).unwrap().info.layers[0].visible);
        let pending = s.start_javascript(id, "var answer = app.response('wait');", None).unwrap();
        let InteractiveEvent::Prompt(_, reply) = pending.receiver.recv_timeout(wait).unwrap() else { panic!("expected the prompt") };
        if turn_off {
            s.set_automatic_scripts(false);
            s.set_automatic_scripts(on_again);
        }
        reply.send(Some("done".into())).unwrap();
        let InteractiveEvent::Complete(out) = pending.receiver.recv_timeout(wait).unwrap() else { panic!("expected completion") };
        let out = s.finish_javascript(pending, out).unwrap();
        (s.get(id).unwrap().info.layers[0].visible, out.console.iter().any(|c| c.contains("turned off while it ran")))
    };
    assert_eq!(finish(true, false), (true, true), "the layer stays, and the console says why");
    assert_eq!(finish(true, true), (true, true), "also when they are on again by then");
    assert_eq!(finish(false, true), (false, false), "left on, the opening script turns it as before");
}

/// A page action whose document edit is refused (here: past the reset limit) shows nothing it
/// did either. The frame it showed stays hidden.
#[test]
fn a_page_action_whose_edit_is_refused_shows_nothing() {
    let open = "getField('f1').display = display.visible; for (var i = 0; i < 70; i++) this.resetForm();";
    let out = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R] >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 5 0 R] /AA << /O << /S /JavaScript /JS 8 0 R >> >> >>".into(),
        widget("f0", 4, "/AP << /N 6 0 R >>"),
        widget("f1", 6, "/AP << /N 7 0 R >>"),
        fill("1 0 0"),
        fill("0 1 0"),
        format!("<< /Length {} >>\nstream\n{open}\nendstream", open.len()),
    ]);
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("refused.pdf", None, Arc::new(out), None).unwrap();
    let run = s.show_page(id, 0, 0.0);
    assert!(!run.output.errors.is_empty(), "the edit was refused: {run:?}");
    assert!(run.pages.is_empty(), "{run:?}");
    assert_eq!(shown(&s, id, 0, 100, 150), RED, "the frame it showed stays hidden");
}

/// A field's calculation reads the document's layers (`getOCGs`), as page actions and buttons do.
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
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("calc.pdf", None, Arc::new(out), None).unwrap();
    s.apply(id, crate::Edit::SetFieldValue { name: "a".into(), value: crate::FieldValue::Text("1".into()) }).unwrap();
    let n = s.get(id).unwrap().form.iter().find(|f| f.name == "n").unwrap().value.clone();
    assert_eq!(n, ["1"], "the calculation saw the document's one layer");
}

/// Whether the scripts show the (first) field named `name`, as the viewer's hit test asks.
fn by_scripts(s: &Session, id: DocId, name: &str) -> Option<bool> {
    let doc = s.get(id).unwrap();
    doc.shown_by_scripts(doc.form.iter().find(|f| f.name == name).unwrap())
}

/// The viewer's hit test asks which fields the scripts show (`shown_by_scripts`): a frame they
/// showed, and one they hid.
#[test]
fn the_view_says_which_fields_the_scripts_show() {
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("animation.pdf", None, Arc::new(animation_pdf()), None).unwrap();
    assert_eq!(by_scripts(&s, id, "f1"), None);
    s.show_page(id, 0, 0.0);
    s.run_timers(id, 100.0);
    assert_eq!((by_scripts(&s, id, "f0"), by_scripts(&s, id, "f1"), by_scripts(&s, id, "anim")), (Some(false), Some(true), None));
}

/// With a cap of none, timers due only move the clock on; they run at the next call.
#[test]
fn a_cap_of_no_timer_runs_only_moves_the_clock() {
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("animation.pdf", None, Arc::new(animation_pdf()), None).unwrap();
    s.show_page(id, 0, 0.0);
    let run = s.run_timers_at_most(id, 100.0, 0);
    assert_eq!(run.ran, 0);
    assert_eq!((s.script_clock(id), s.next_timer(id)), (Some(100.0), Some(100.0)));
    assert_eq!(s.run_timers_at_most(id, 100.0, 1).ran, 1);
}

/// A script refused before it runs (too long) leaves the page's timers running.
#[test]
fn a_script_refused_before_it_runs_keeps_the_pages_timers() {
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("t.pdf", None, Arc::new(timer_pdf("app.setInterval('1', 10);")), None).unwrap();
    s.show_page(id, 0, 0.0);
    assert_eq!(s.next_timer(id), Some(10.0));
    let refused = s.run_javascript(id, &"1;".repeat(256 * 1024), None).expect("runs");
    assert!(refused.error.is_some(), "the script is refused");
    assert_eq!(s.next_timer(id), Some(10.0), "and the interval still runs");
}

/// RGBA at PDF point (x, y) on `page` from the viewer's own renderer, the one the pages on
/// screen come from (`shown` asks a renderer made for the test).
fn drawn(s: &Session, id: DocId, page: usize, x: u32, y: u32) -> [u8; 4] {
    let doc = s.get(id).unwrap();
    doc.renderer.set_queue(vec![pdfcraft_render::RenderRequest {
        page,
        kind: pdfcraft_render::RequestKind::Pixels,
        scale: 1.0,
        ..Default::default()
    }]);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let out = loop {
        if let Some(out) = doc.renderer.try_recv() {
            break out;
        }
        assert!(std::time::Instant::now() < deadline, "page render did not finish");
        std::thread::yield_now();
    };
    assert!(out.error.is_none(), "{:?}", out.error);
    let i = (((300 - y) * out.width + x) * 4) as usize;
    out.rgba[i..i + 4].try_into().unwrap()
}

/// Whatever makes the viewer a new renderer (hiding the comments, reading colours, an edit, its
/// undo) draws the fields as the scripts left them, which is what the hit test goes by.
#[test]
fn a_new_viewer_renderer_keeps_what_the_scripts_show() {
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("animation.pdf", None, Arc::new(animation_pdf()), None).unwrap();
    assert_eq!(drawn(&s, id, 0, 100, 150), RED);
    s.show_page(id, 0, 0.0);
    s.run_timers(id, 100.0);
    assert_eq!(drawn(&s, id, 0, 100, 150), GREEN, "the timer's frame");
    let agrees = |s: &Session, what: &str| {
        assert_eq!((by_scripts(s, id, "f0"), by_scripts(s, id, "f1")), (Some(false), Some(true)), "{what}: the hit test's frame");
        assert_eq!(drawn(s, id, 0, 100, 150), GREEN, "{what}: the frame drawn is the one presses go to");
    };

    assert!(s.set_hide_comments(id, true));
    agrees(&s, "comments hidden");
    assert!(s.set_hide_comments(id, false));
    agrees(&s, "comments shown again");

    // Reading colours repaint the frame, so it is compared with the screen's own configuration.
    assert!(s.set_reading_colors(id, pdfcraft_render::ReadingColors::WHITE_ON_BLACK));
    assert_eq!(drawn(&s, id, 0, 100, 150), shown(&s, id, 0, 100, 150), "reading colours: the scripts' frame, recoloured");
    assert_ne!(drawn(&s, id, 0, 100, 150), printed(&s, id, 0, 100, 150));
    assert!(s.set_reading_colors(id, pdfcraft_render::ReadingColors::default()));
    agrees(&s, "reading colours off again");

    // An edit of the page and its undo rebuild the renderer too.
    s.apply(id, crate::Edit::RotatePages { pages: vec![1], degrees: 90 }).unwrap();
    agrees(&s, "after an edit");
    s.undo(id).unwrap();
    agrees(&s, "after its undo");

    assert_eq!(printed(&s, id, 0, 100, 150), RED, "printing and export still draw the document");
}

/// A time-out the document sets as it opens (its `/OpenAction`) waits its delay from when the
/// viewer first looks, on the viewer's clock: that clock has been running since the app
/// started, and the time-out must not count from its zero and fall due at once.
#[test]
fn a_timer_set_while_opening_counts_from_the_viewers_first_look() {
    let out = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] >> \
         /OpenAction << /S /JavaScript /JS (app.setTimeOut\\('getField\\(\"f0\"\\).value = \"late\";', 500\\);) >> >>"
            .into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R] >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (f0) /Rect [50 100 150 200] /P 3 0 R >>".into(),
    ]);
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("opening.pdf", None, Arc::new(out), None).unwrap();
    assert_eq!(s.next_timer(id), Some(500.0), "set while opening, before any viewer looked");
    // The app has been running for a minute when the document's first frame is drawn.
    s.show_page(id, 0, 60_000.0);
    assert_eq!(s.next_timer(id), Some(60_500.0));
    assert_eq!(s.run_timers(id, 60_000.0).ran, 0, "not at the first look");
    assert_eq!(s.run_timers(id, 60_499.0).ran, 0);
    assert_eq!(s.run_timers(id, 60_500.0).ran, 1, "after its delay");
    // A timer set once the viewer looks counts from the clock as before, and is not moved again.
    s.run_javascript(id, "app.setTimeOut('1', 100);", None).unwrap();
    assert_eq!(s.next_timer(id), Some(60_600.0));
    s.show_page(id, 0, 60_550.0);
    assert_eq!(s.next_timer(id), Some(60_600.0));
}

/// Two field objects under one name are two fields: what a page action or a timer does to the
/// one it reached (hiding it, giving it another icon) shows on that one only, in the drawing
/// and in the hit test, and the other stays as the document has it.
#[test]
fn what_scripts_show_on_one_field_stays_off_another_of_the_same_name() {
    let open = "var f = getField('dup'); f.display = display.hidden; \
                app.setTimeOut('var b = getField(\"twin\"); b.buttonSetIcon(getField(\"src\").buttonGetIcon());', 100);";
    let button = |name: &str, flags: u32, rect: &str, look: u32| {
        format!(
            "<< /Type /Annot /Subtype /Widget /FT /Btn /Ff 65536 /T ({name}) /F {flags} /Rect [{rect}] /P 3 0 R /AP << /N {look} 0 R >> /MK << /I {look} 0 R >> >>"
        )
    };
    let out = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R 6 0 R 7 0 R 8 0 R] >> >>".into(), // 1
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),                         // 2
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 5 0 R 6 0 R 7 0 R 8 0 R] /AA << /O 12 0 R >> >>".into(), // 3
        button("dup", 4, "0 200 100 300", 9),                                                               // 4
        button("dup", 4, "100 200 200 300", 9),                                                             // 5
        button("twin", 4, "0 100 100 200", 9),                                                              // 6
        button("twin", 4, "100 100 200 200", 9),                                                            // 7
        button("src", 6, "0 0 100 100", 10),                                                                // 8
        fill("1 0 0"),                                                                                      // 9
        fill("0 1 0"),                                                                                      // 10
        format!("<< /Length {} >>\nstream\n{open}\nendstream", open.len()),                                 // 11
        "<< /S /JavaScript /JS 11 0 R >>".into(),                                                           // 12
    ]);
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("twins.pdf", None, Arc::new(out), None).unwrap();
    let fields = |s: &Session, name: &str| s.get(id).unwrap().form.iter().filter(|f| f.name == name).cloned().collect::<Vec<_>>();
    assert_eq!((fields(&s, "dup").len(), fields(&s, "twin").len()), (2, 2), "two field objects under each name");
    assert_eq!((shown(&s, id, 0, 50, 250), shown(&s, id, 0, 150, 250)), (RED, RED));

    let run = s.show_page(id, 0, 0.0);
    assert!(run.output.errors.is_empty(), "{run:?}");
    const PAPER: [u8; 4] = [255, 255, 255, 255];
    assert_eq!(shown(&s, id, 0, 50, 250), PAPER, "the field the script reached is hidden");
    assert_eq!(shown(&s, id, 0, 150, 250), RED, "the other one of its name is not");
    let doc = s.get(id).unwrap();
    let dup = fields(&s, "dup");
    assert_eq!((doc.shown_by_scripts(&dup[0]), doc.shown_by_scripts(&dup[1])), (Some(false), None), "nor in the hit test");

    let run = s.run_timers(id, 100.0);
    assert!(run.output.errors.is_empty(), "{run:?}");
    assert_eq!(shown(&s, id, 0, 50, 150), GREEN, "the button the timer reached has the icon");
    assert_eq!(shown(&s, id, 0, 150, 150), RED, "the other one of its name keeps its own");
    assert!(!s.get(id).unwrap().dirty, "and the document is as it was");
}

/// What a page action showed of a field stays until a script writes that very thing into the
/// document: an icon written to a button the page action hid leaves it hidden, and a `display`
/// written to a button it gave another icon leaves it that icon.
#[test]
fn a_script_writing_one_thing_keeps_what_the_view_shows_of_the_other() {
    let open = "getField('hid').display = display.hidden; getField('anim').buttonSetIcon(getField('src').buttonGetIcon());";
    let button = |name: &str, flags: u32, rect: &str, look: u32| {
        format!(
            "<< /Type /Annot /Subtype /Widget /FT /Btn /Ff 65536 /T ({name}) /F {flags} /Rect [{rect}] /P 3 0 R /AP << /N {look} 0 R >> /MK << /I {look} 0 R >> >>"
        )
    };
    let out = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R 6 0 R 11 0 R] >> >>".into(), // 1
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),                    // 2
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 5 0 R 6 0 R 11 0 R] /AA << /O 10 0 R >> >>".into(), // 3
        button("hid", 4, "0 200 100 300", 7),                                                          // 4
        button("anim", 4, "0 100 100 200", 7),                                                         // 5
        button("src", 6, "0 0 100 100", 8),                                                            // 6
        fill("1 0 0"),                                                                                 // 7
        fill("0 1 0"),                                                                                 // 8
        format!("<< /Length {} >>\nstream\n{open}\nendstream", open.len()),                            // 9
        "<< /S /JavaScript /JS 9 0 R >>".into(),                                                       // 10
        button("other", 6, "100 0 200 100", 12),                                                       // 11
        fill("0 0 1"),                                                                                 // 12
    ]);
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("both.pdf", None, Arc::new(out), None).unwrap();
    const PAPER: [u8; 4] = [255, 255, 255, 255];
    assert_eq!((shown(&s, id, 0, 50, 250), shown(&s, id, 0, 50, 150)), (RED, RED));
    let run = s.show_page(id, 0, 0.0);
    assert!(run.output.errors.is_empty(), "{run:?}");
    assert_eq!((shown(&s, id, 0, 50, 250), shown(&s, id, 0, 50, 150)), (PAPER, GREEN));
    assert!(!s.get(id).unwrap().dirty);

    // A button's script gives the hidden button another icon and changes how the other one
    // prints: both go into the document, and neither is what the page action showed.
    s.run_javascript(id, "getField('hid').buttonSetIcon(getField('src').buttonGetIcon()); getField('anim').display = display.noPrint;", Some("src"))
        .unwrap();
    assert!(s.get(id).unwrap().dirty, "a button's change is the document's");
    assert_eq!(shown(&s, id, 0, 50, 250), PAPER, "the button the page action hid is still hidden");
    assert_eq!(shown(&s, id, 0, 50, 150), GREEN, "the button it gave an icon still has it");
    let field = |s: &Session, name: &str| s.get(id).unwrap().form.iter().find(|f| f.name == name).cloned().unwrap();
    assert_eq!(s.get(id).unwrap().shown_by_scripts(&field(&s, "hid")), Some(false));

    // Writing the very thing the page action showed lets the document win, as before.
    s.run_javascript(
        id,
        "getField('hid').display = display.noPrint; getField('anim').buttonSetIcon(getField('other').buttonGetIcon());",
        Some("src"),
    )
    .unwrap();
    assert_eq!(s.get(id).unwrap().shown_by_scripts(&field(&s, "hid")), None);
    assert_eq!(shown(&s, id, 0, 50, 250), GREEN, "shown again, with the icon written before");
    assert_eq!(shown(&s, id, 0, 50, 150), BLUE, "and the icon written now");
    assert!(nothing_shown_by_scripts(&s, id));
}

/// [`animation_pdf`] with an object nothing refers to as its second: a full save leaves it out,
/// and every object after it gets another number.
fn animation_with_an_unused_object() -> Vec<u8> {
    let mut objects: Vec<String> = animation_objects()
        .iter()
        .map(|o| {
            // Each `n 0 R` names the object one further on.
            let mut parts: Vec<String> = o.split(" 0 R").map(str::to_string).collect();
            let last = parts.len() - 1;
            for part in &mut parts[..last] {
                let digits = part.len() - part.trim_end_matches(|c: char| c.is_ascii_digit()).len();
                let n: usize = part[part.len() - digits..].parse().unwrap();
                part.replace_range(part.len() - digits.., &(n + 1).to_string());
            }
            parts.join(" 0 R")
        })
        .collect();
    objects.insert(1, "<< /Unused true >>".into());
    pdf(&objects)
}

/// The fields' names and objects, in the form's order.
fn field_objects(s: &Session, id: DocId) -> Vec<(String, u64)> {
    s.get(id).unwrap().form.iter().map(|f| (f.name.clone(), crate::js::field_object_id(f.obj))).collect()
}

/// Whether nothing page actions and timers showed is kept for document `id`.
fn nothing_shown_by_scripts(s: &Session, id: DocId) -> bool {
    let doc = s.get(id).unwrap();
    doc.live.shown.is_empty() && doc.live.icons.is_empty()
}

/// A full save numbers the objects anew, and what page actions and timers showed is kept by
/// object number: it is forgotten with the save (and the console says so), rather than applied
/// to whichever objects have those numbers now. An incremental save keeps the numbers and it.
#[test]
fn a_full_save_forgets_what_scripts_showed_by_the_old_object_numbers() {
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("animation.pdf", None, Arc::new(animation_with_an_unused_object()), None).unwrap();
    s.show_page(id, 0, 0.0);
    assert_eq!(s.run_timers(id, 100.0).ran, 1);
    assert_eq!(shown(&s, id, 0, 100, 150), GREEN);
    // An edit, so that there is something to save incrementally.
    s.apply(id, crate::Edit::SetDocumentScript { name: "note".into(), script: Some("var noted = 1;".into()) }).unwrap();
    let before = field_objects(&s, id);
    let bytes = s.save_bytes(id).unwrap();
    s.mark_saved(id, bytes, None).unwrap();
    assert_eq!(field_objects(&s, id), before, "an incremental save keeps the numbers");
    assert_eq!((by_scripts(&s, id, "f0"), by_scripts(&s, id, "f1")), (Some(false), Some(true)), "and what the scripts showed");
    assert_eq!(drawn(&s, id, 0, 100, 150), GREEN);
    s.take_js_output(id);

    let bytes = s.save_full_bytes(id).unwrap();
    s.mark_saved(id, bytes, None).unwrap();
    assert_ne!(field_objects(&s, id), before, "the rewrite numbered the fields anew");
    assert!(nothing_shown_by_scripts(&s, id), "nothing is kept under the old numbers");
    for name in ["f0", "f1", "f2", "anim"] {
        assert_eq!(by_scripts(&s, id, name), None, "{name}");
    }
    assert_eq!((shown(&s, id, 0, 100, 150), drawn(&s, id, 0, 100, 150)), (RED, RED), "the frames show as the document has them");
    assert!(s.take_js_output(id).console.iter().any(|l| l == super::VIEW_RESET_NOTE), "and the console says so");
}

/// Undo keeps its history across a full save, so it can bring back a graph with the numbers
/// from before the rewrite: what scripts showed since, and the realm that knows the fields by
/// number, do not carry over to it.
#[test]
fn undo_across_a_full_save_forgets_what_scripts_showed_since() {
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("animation.pdf", None, Arc::new(animation_with_an_unused_object()), None).unwrap();
    s.apply(id, crate::Edit::SetDocumentScript { name: "note".into(), script: Some("var noted = 1;".into()) }).unwrap();
    let before = field_objects(&s, id);
    let bytes = s.save_full_bytes(id).unwrap();
    s.mark_saved(id, bytes, None).unwrap();
    assert_ne!(field_objects(&s, id), before, "the rewrite numbered the fields anew");
    // The animation runs against the new numbers.
    s.show_page(id, 0, 0.0);
    assert_eq!(s.run_timers(id, 100.0).ran, 1);
    assert_eq!(shown(&s, id, 0, 100, 150), GREEN);
    assert!(s.next_timer(id).is_some());
    s.take_js_output(id);

    s.undo(id).unwrap();
    assert_eq!(field_objects(&s, id), before, "undo brought the old numbers back");
    assert!(nothing_shown_by_scripts(&s, id));
    assert_eq!((shown(&s, id, 0, 100, 150), drawn(&s, id, 0, 100, 150)), (RED, RED));
    assert_eq!(s.next_timer(id), None, "the realm that knew the fields by the new numbers is gone");
    assert!(s.take_js_output(id).console.iter().any(|l| l == super::VIEW_RESET_NOTE));
    // Undo and redo on one side of the save keep what the scripts show.
    s.show_page(id, 1, 200.0);
    s.show_page(id, 0, 200.0);
    assert_eq!(s.run_timers(id, 300.0).ran, 1);
    s.apply(id, crate::Edit::SetDocumentScript { name: "other".into(), script: Some("var other = 1;".into()) }).unwrap();
    s.undo(id).unwrap();
    assert_eq!(shown(&s, id, 0, 100, 150), GREEN);
    assert!(!nothing_shown_by_scripts(&s, id));
}

/// Two pages. The first has `annotations` screen annotations, each with a page-open action
/// (stream `open(i)` gives the script of annotation `i`), an open action of its own (`own`) and
/// a close action pushing "c" to `order`; the second has an open action pushing "o2".
fn many_actions_pdf(annotations: usize, own: &str, open: impl Fn(usize) -> String) -> Vec<u8> {
    let stream = |js: &str| format!("<< /Length {} >>\nstream\n{js}\nendstream", js.len());
    let first = 8;
    let annots: String = (0..annotations).map(|i| format!("{} 0 R ", first + 2 * i)).collect();
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),                                  // 1
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 300] >>".into(), // 2
        format!("<< /Type /Page /Parent 2 0 R /Annots [{annots}] /AA << /O << /S /JavaScript /JS 5 0 R >> /C << /S /JavaScript /JS 6 0 R >> >> >>"), // 3
        "<< /Type /Page /Parent 2 0 R /AA << /O << /S /JavaScript /JS 7 0 R >> >> >>".into(), // 4
        stream(own),                                                                          // 5
        stream("order.push('c');"),                                                           // 6
        stream("order.push('o2');"),                                                          // 7
    ];
    for i in 0..annotations {
        objs.push(format!("<< /Type /Annot /Subtype /Screen /Rect [0 0 1 1] /AA << /PO << /S /JavaScript /JS {} 0 R >> >> >>", first + 2 * i + 1));
        objs.push(stream(&open(i)));
    }
    pdf(&objs)
}

/// A viewer runs a frame's share of a page's actions, not all of them at once: a page can carry
/// thousands, each run on the thread that draws. The rest wait in order and run at the next
/// frames, before any timer and before the next page change is taken; none is lost or run twice.
#[test]
fn a_frame_runs_a_share_of_the_page_actions_and_the_rest_wait_in_order() {
    let own = "var order = []; app.setTimeOut('order.push(\"t\")', 0);";
    let bytes = many_actions_pdf(40, own, |i| format!("order.push({i});"));
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("many.pdf", None, Arc::new(bytes), None).unwrap();
    let order = |s: &mut Session| s.run_javascript(id, "order.join(' ')", None).unwrap().result.unwrap_or_default();

    let run = s.show_page_frame(id, 0, 0.0);
    assert!((1..=super::MAX_PAGE_ACTION_RUNS).contains(&run.actions), "a frame's share: {}", run.actions);
    assert_eq!(run.actions + run.waiting, 41, "the page's own action and its annotations' 40, each once");
    assert_eq!(s.page_actions_waiting(id), run.waiting);
    // The time-out the page's own action set is due, and waits for the actions before it.
    let timers = s.run_timers(id, 10.0);
    assert_eq!((timers.ran, timers.waiting), (0, run.waiting));
    // The reader moves on to the second page meanwhile: the first page's actions still run,
    // and only then is the change taken (its close action, then the second page's open action).
    let (mut ran, mut frames) = (run.actions, 1);
    while s.page_actions_waiting(id) > 0 {
        let run = s.show_page_frame(id, 1, 10.0);
        assert!((1..=super::MAX_PAGE_ACTION_RUNS).contains(&run.actions) && run.output.errors.is_empty(), "{run:?}");
        ran += run.actions;
        frames += 1;
        assert!(frames < 100);
    }
    assert_eq!(ran, 41);
    assert!(frames >= 3, "41 actions take more than two frames of {} at most", super::MAX_PAGE_ACTION_RUNS);
    let expected: Vec<String> = (0..40).map(|i| i.to_string()).collect();
    assert_eq!(order(&mut s), expected.join(" "), "in the page's order, each once");
    // The reader is at the second page by now, and its change is still to be taken: the
    // time-out waits for that too, so it does not run as if the first page were still shown.
    let timers = s.run_timers(id, 10.0);
    assert_eq!((timers.ran, timers.page_waits), (0, true), "{timers:?}");
    let run = s.show_page_frame(id, 1, 10.0);
    assert_eq!((run.actions, run.waiting, run.page_waits), (2, 0, false));
    assert_eq!(s.run_timers(id, 10.0).ran, 1, "the time-out runs once nothing waits");
    assert_eq!(order(&mut s), format!("{} c o2 t", expected.join(" ")));
    assert_eq!(s.show_page_frame(id, 1, 10.0).actions, 0, "nothing runs twice");
}

/// The two bounds of a frame's share, each without the wall clock: with no time bound a frame
/// runs exactly [`super::MAX_PAGE_ACTION_RUNS`] actions, and with no time at all exactly one
/// (the first always runs). Either way each action runs once, in the page's order.
#[test]
fn a_frames_share_ends_at_its_count_or_at_its_time() {
    let bytes = many_actions_pdf(40, "var order = [];", |i| format!("order.push({i});"));
    for (time, each) in [(None, super::MAX_PAGE_ACTION_RUNS), (Some(std::time::Duration::ZERO), 1)] {
        let mut s = Session::new().with_automatic_scripts(true);
        let id = s.open("many.pdf", None, Arc::new(bytes.clone()), None).unwrap();
        let mut left = 41;
        while left > 0 {
            let mut share = super::PageShare::lasting(time);
            let mut ran = 0;
            while share.left() {
                let run = s.show_page_step(id, 0, 0.0, &mut share);
                assert!(run.actions <= 1 && run.output.errors.is_empty(), "{run:?}");
                ran += run.actions;
                if run.actions == 0 {
                    break;
                }
            }
            assert_eq!(ran, each.min(left), "{time:?}: with {left} left");
            left -= ran;
            assert_eq!(s.page_actions_waiting(id), left, "{time:?}");
        }
        let order = s.run_javascript(id, "order.join(' ')", None).unwrap().result.unwrap_or_default();
        assert_eq!(order, (0..40).map(|i| i.to_string()).collect::<Vec<_>>().join(" "), "{time:?}");
    }
}

/// A viewer runs a page's actions one at a time and tells the pane's page before each. When the
/// first goes to another page, the ones still waiting read that page as `this.pageNum`, not the
/// page whose opening queued them. A caller that tells no view (a tool) goes nowhere itself, and
/// its scripts read the same: the page it asked to have read until a script goes to another,
/// then that one, as every script run after them does (this said the page asked for, while the
/// console and field scripts read a page of their own).
#[test]
fn a_waiting_page_action_reads_the_page_the_pane_shows_now() {
    let bytes = many_actions_pdf(2, "var seen = []; this.pageNum = 1;", |_| "seen.push(this.pageNum);".into());
    let seen = |s: &mut Session, id| s.run_javascript(id, "seen.join(' ')", None).unwrap().result.unwrap_or_default();
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("many.pdf", None, Arc::new(bytes.clone()), None).unwrap();
    let mut share = super::PageShare::default();
    s.set_javascript_view(id, 100.0, false, 0);
    let run = s.show_page_step(id, 0, 0.0, &mut share);
    assert_eq!((run.actions, run.waiting), (1, 2));
    assert!(run.output.requests.iter().any(|r| matches!(r, crate::js::Request::GoToPage(1))), "{:?}", run.output.requests);
    // The viewer went there, and says so before the next action; the frame's page is unchanged.
    s.set_javascript_view(id, 100.0, false, 1);
    assert_eq!(s.show_page_step(id, 0, 0.0, &mut share).actions, 1);
    s.set_javascript_view(id, 100.0, false, 1);
    assert_eq!(s.show_page_step(id, 0, 0.0, &mut share).waiting, 0);
    assert_eq!(seen(&mut s, id), "1 1", "the page the first action went to");

    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("many.pdf", None, Arc::new(bytes), None).unwrap();
    let run = s.show_page(id, 0, 0.0);
    assert_eq!(run.actions, 3);
    assert!(run.output.requests.iter().any(|r| matches!(r, crate::js::Request::GoToPage(1))), "the caller is told");
    assert_eq!(seen(&mut s, id), "1 1", "no viewer: the page the first action went to, as with one");
    assert_eq!(s.run_javascript(id, "this.pageNum", None).unwrap().result.as_deref(), Some("1"), "and for the next script");
    // Read again where it was read (no page change), the page is the one asked for.
    assert_eq!(s.show_page(id, 0, 0.0).actions, 0);
    assert_eq!(s.run_javascript(id, "this.pageNum", None).unwrap().result.as_deref(), Some("0"));
}

/// A caller that draws no frames gets every action run before the call returns.
#[test]
fn show_page_runs_every_page_action_before_it_returns() {
    let bytes = many_actions_pdf(40, "var order = [];", |i| format!("order.push({i});"));
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("many.pdf", None, Arc::new(bytes), None).unwrap();
    let run = s.show_page(id, 0, 0.0);
    assert_eq!((run.actions, run.waiting, run.held), (41, 0, false));
    assert_eq!(s.run_javascript(id, "order.length", None).unwrap().result.as_deref(), Some("40"));
}

/// The scripts of one page change are bounded together, and what does not fit is said: here
/// five annotations name one script of a megabyte, the file holding it once.
#[test]
fn page_actions_over_the_script_budget_are_left_out_and_named() {
    let long = format!("/*{}*/", "a".repeat((1 << 20) - 4));
    let stream = |js: &str| format!("<< /Length {} >>\nstream\n{js}\nendstream", js.len());
    let annot = "<< /Type /Annot /Subtype /Screen /Rect [0 0 1 1] /AA << /PO << /S /JavaScript /JS 9 0 R >> >> >>".to_string();
    let bytes = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 5 0 R 6 0 R 7 0 R 8 0 R] >>".into(),
        annot.clone(),
        annot.clone(),
        annot.clone(),
        annot.clone(),
        annot,
        stream(&long),
    ]);
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("long.pdf", None, Arc::new(bytes), None).unwrap();
    let run = s.show_page(id, 0, 0.0);
    assert_eq!(run.actions, 4, "four megabytes of scripts are read");
    assert!(run.output.errors.iter().any(|e| e.starts_with("1 page actions were not run")), "{:?}", run.output.errors);
}

/// A page change while another script of the document is running (a button's, here waiting for
/// an answer) is not taken yet: the script worker would refuse the page's actions, and with the
/// page already recorded as read they would never run. It is taken, close actions first, once
/// the worker is free. A time-out that falls due meanwhile is kept as well.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_page_change_and_due_timers_wait_while_another_script_runs() {
    use crate::js::InteractiveEvent;
    let wait = std::time::Duration::from_secs(5);
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("animation.pdf", None, Arc::new(animation_pdf()), None).unwrap();
    s.show_page(id, 0, 0.0);
    s.run_javascript(id, "var fired = 0; app.setTimeOut('fired++', 10);", None).unwrap();
    assert_eq!(s.next_timer(id), Some(10.0), "the time-out, before the animation's interval");

    let pending = s.start_javascript(id, "var answer = app.response('wait');", None).unwrap();
    let InteractiveEvent::Prompt(_, reply) = pending.receiver.recv_timeout(wait).unwrap() else { panic!("expected the prompt") };
    // The reader turns the page, and the time-out falls due, while the button's script waits.
    for _ in 0..2 {
        let run = s.show_page_frame(id, 1, 20.0);
        assert!(run.held && run.actions == 0 && run.output.errors.is_empty(), "{run:?}");
        let run = s.run_timers(id, 20.0);
        assert!(run.held && run.ran == 0 && run.output.errors.is_empty(), "{run:?}");
    }
    assert_eq!(s.next_timer(id), Some(10.0), "the time-out is still due");
    reply.send(Some("done".into())).unwrap();
    let InteractiveEvent::Complete(out) = pending.receiver.recv_timeout(wait).unwrap() else { panic!("expected completion") };
    s.finish_javascript(pending, out).unwrap();

    let run = s.show_page_frame(id, 1, 20.0);
    assert!(!run.held && run.actions == 1 && run.output.errors.is_empty(), "the first page's close action runs now: {run:?}");
    let run = s.run_timers(id, 20.0);
    assert_eq!((run.ran, run.held), (1, false), "the time-out runs once; the close action cleared the interval");
    assert_eq!(s.next_timer(id), None);
    assert_eq!(s.run_javascript(id, "fired + ' ' + answer", None).unwrap().result.as_deref(), Some("1 done"));
}

/// A full save and Revert start the script realm afresh, and the timers and variables the
/// page's open actions set go with the old one: the page is read again, so its open actions run
/// in the new realm and the animation goes on instead of stopping at the save.
#[test]
fn the_pages_open_actions_run_again_after_the_realm_starts_afresh() {
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("animation.pdf", None, Arc::new(animation_with_an_unused_object()), None).unwrap();
    s.show_page(id, 0, 0.0);
    assert_eq!(s.run_timers(id, 100.0).ran, 1);
    assert_eq!(shown(&s, id, 0, 100, 150), GREEN);

    let bytes = s.save_full_bytes(id).unwrap();
    s.mark_saved(id, bytes, None).unwrap();
    assert_eq!(s.next_timer(id), None, "the timers went with the realm");
    assert_eq!(s.show_page(id, 0, 200.0).actions, 1, "the page is read again");
    assert_eq!(s.next_timer(id), Some(300.0));
    assert_eq!(s.run_timers(id, 300.0).ran, 1);
    assert_eq!(shown(&s, id, 0, 100, 150), GREEN, "and the animation goes on");

    s.apply(id, crate::Edit::SetDocumentScript { name: "note".into(), script: Some("var noted = 1;".into()) }).unwrap();
    s.revert(id).unwrap();
    assert!(nothing_shown_by_scripts(&s, id), "the saved file is read as on opening it");
    assert_eq!(shown(&s, id, 0, 100, 150), RED);
    assert_eq!(s.show_page(id, 0, 400.0).actions, 1);
    assert_eq!(s.run_timers(id, 500.0).ran, 1);
    assert_eq!(shown(&s, id, 0, 100, 150), GREEN);
}

/// Turning JavaScript off discards each document's realm, and the timers and variables its
/// page's open actions set with it. Turned on again, the page the reader never left is read
/// again, so the animation goes on; with the document's own scripts off it stays unread.
#[test]
fn the_pages_open_actions_run_again_after_javascript_is_turned_off_and_on() {
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("animation.pdf", None, Arc::new(animation_pdf()), None).unwrap();
    assert_eq!(s.show_page_frame(id, 0, 0.0).actions, 1);
    assert_eq!(s.next_timer(id), Some(100.0));

    s.set_javascript(false);
    let off = s.show_page_frame(id, 0, 50.0);
    assert_eq!((off.actions, off.waiting, s.next_timer(id)), (0, 0, None), "nothing runs while it is off");
    s.set_javascript(true);
    assert_eq!(s.next_timer(id), None, "the timers went with the realm");
    assert_eq!(s.show_page_frame(id, 0, 200.0).actions, 1, "the page is read again without leaving it");
    assert_eq!(s.next_timer(id), Some(300.0));
    assert_eq!(s.run_timers(id, 300.0).ran, 1);
    assert_eq!(shown(&s, id, 0, 100, 150), GREEN, "and the animation goes on");

    // The same with the document's own scripts off: nothing runs, and the document says so.
    s.set_automatic_scripts(false);
    s.set_javascript(false);
    s.set_javascript(true);
    let kept = s.show_page_frame(id, 0, 400.0);
    assert_eq!((kept.actions, kept.waiting, s.next_timer(id)), (0, 0, None));
    assert!(s.get(id).unwrap().automatic_scripts_kept_off());
}

/// Setting the scripts to what they already are changes nothing: the page stays read and the
/// actions still waiting stay queued. Turning the automatic scripts on while they were on
/// dropped the queue and forgot the page, so the next look ran the page's open actions again
/// (a form edit repeated, an animation started twice); turning them off while they were off
/// dropped actions a tool had asked for by name.
#[test]
fn setting_scripts_to_what_they_are_keeps_the_page_and_its_waiting_actions() {
    let bytes = many_actions_pdf(40, "var order = [];", |i| format!("order.push({i});"));
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("many.pdf", None, Arc::new(bytes.clone()), None).unwrap();
    let order = |s: &mut Session, id: DocId| s.run_javascript(id, "order.join(' ')", None).unwrap().result.unwrap_or_default();
    let expected = (0..40).map(|i| i.to_string()).collect::<Vec<_>>().join(" ");

    let first = s.show_page_frame(id, 0, 0.0);
    assert!(first.waiting > 0, "{first:?}");
    s.set_automatic_scripts(true);
    s.set_javascript(true);
    assert_eq!(s.page_actions_waiting(id), first.waiting, "the waiting actions are kept");
    let mut frames = 0;
    while s.page_actions_waiting(id) > 0 {
        s.set_automatic_scripts(true);
        s.show_page_frame(id, 0, 0.0);
        frames += 1;
        assert!(frames < 100);
    }
    assert_eq!(order(&mut s, id), expected, "each once");
    s.set_automatic_scripts(true);
    s.set_javascript(true);
    assert_eq!(s.show_page_frame(id, 0, 0.0).actions, 0, "the page is not read again");
    assert_eq!(order(&mut s, id), expected);

    // Off and set to off: what a caller asked for by name still waits.
    let mut s = Session::new();
    let id = s.open("many.pdf", None, Arc::new(bytes), None).unwrap();
    let asked = s.asking_for_automatic_scripts(|s| s.show_page_frame(id, 0, 0.0));
    assert!(asked.actions > 0 && asked.waiting > 0, "{asked:?}");
    s.set_automatic_scripts(false);
    assert_eq!(s.page_actions_waiting(id), asked.waiting);
    // JavaScript off and set to off again, then on: the page is read once more, as after any
    // turn of that switch, and not twice.
    s.set_javascript(false);
    s.set_javascript(false);
    s.set_javascript(true);
    s.set_javascript(true);
    assert_eq!(s.page_actions_waiting(id), 0, "the realm, and what waited for it, went with the switch");
    let again = s.asking_for_automatic_scripts(|s| s.show_page(id, 0, 0.0));
    assert_eq!((again.actions, order(&mut s, id)), (41, expected));
}

/// One page; the document has an open action, a will-save action and a document-level script,
/// and the page an open action that sets a time-out.
fn automatic_pdf() -> Vec<u8> {
    let stream = |js: &str| format!("<< /Length {} >>\nstream\n{js}\nendstream", js.len());
    pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /OpenAction << /S /JavaScript /JS 4 0 R >> /AA << /WS << /S /JavaScript /JS 6 0 R >> >> \
         /Names << /JavaScript << /Names [(lib) << /S /JavaScript /JS 7 0 R >>] >> >> >>"
            .into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /AA << /O << /S /JavaScript /JS 5 0 R >> >> >>".into(),
        stream("var opened = 1;"),
        stream("var paged = 1; app.setTimeOut('var timed = 1;', 10);"),
        stream("var saved = 1;"),
        stream("var lib = 1;"),
    ])
}

/// What of `automatic_pdf`'s scripts ran, as the console sees it.
fn ran(s: &mut Session, id: DocId) -> String {
    let script = "[typeof lib, typeof opened, typeof paged, typeof timed, typeof saved].map(function (t) { return t == 'number' ? 1 : 0; }).join('')";
    s.run_javascript(id, script, None).unwrap().result.unwrap_or_default()
}

/// In this fork the scripts a document runs on its own are off unless the setting turns them
/// on: opening it, turning to a page, saving it and waiting run nothing, and the document is
/// marked, so the viewer can say that it has such scripts. A script the reader asks for still
/// runs, with the document-level scripts before it.
#[test]
fn a_documents_own_scripts_do_not_run_unless_the_setting_turns_them_on() {
    assert!(!Session::new().automatic_scripts(), "off by default");
    let mut s = Session::new();
    let id = s.open("automatic.pdf", None, Arc::new(automatic_pdf()), None).unwrap();
    assert!(s.get(id).unwrap().automatic_scripts_kept_off(), "its open action was kept from running");
    assert!(s.take_js_output(id).is_empty());
    for now in [0.0, 100.0] {
        let run = s.show_page_frame(id, 0, now);
        assert!(run.is_empty() && run.actions == 0 && run.waiting == 0, "{run:?}");
        assert_eq!((s.run_timers(id, now).ran, s.next_timer(id)), (0, None));
    }
    assert!(s.run_document_actions(id, crate::js::DocumentScriptEvent::WillSave).is_empty());
    assert_eq!(ran(&mut s, id), "10000", "only the document-level script, before the console's own");
    // A timer a script the reader asked for sets is the document's own from then on.
    s.run_javascript(id, "app.setTimeOut('var timed = 1;', 10);", None).unwrap();
    assert_eq!((s.run_timers(id, 500.0).ran, s.next_timer(id)), (0, None));
    assert_eq!(ran(&mut s, id), "10000");

    // A caller that asks for them by name gets them, whatever the setting.
    assert_eq!(s.asking_for_automatic_scripts(|s| s.run_timers(id, 500.0)).ran, 1);
    assert_eq!(ran(&mut s, id), "10010");
    assert!(!s.automatic_scripts());

    // Turned on, the page the document is at is read at the next look.
    s.set_automatic_scripts(true);
    assert!(!s.get(id).unwrap().automatic_scripts_kept_off());
    assert_eq!(s.show_page_frame(id, 0, 600.0).actions, 1);
    assert_eq!(s.next_timer(id), Some(610.0));
    assert_eq!(ran(&mut s, id), "10110");
}

/// With the setting on, the same document runs all of them.
#[test]
fn a_documents_own_scripts_run_with_the_setting_on() {
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("automatic.pdf", None, Arc::new(automatic_pdf()), None).unwrap();
    assert!(!s.get(id).unwrap().automatic_scripts_kept_off());
    assert_eq!(ran(&mut s, id), "11000", "the open action ran as the document opened");
    assert_eq!(s.show_page_frame(id, 0, 0.0).actions, 1);
    assert_eq!(ran(&mut s, id), "11100");
    assert_eq!(s.run_timers(id, 10.0).ran, 1);
    assert_eq!(ran(&mut s, id), "11110");
    assert!(s.run_document_actions(id, crate::js::DocumentScriptEvent::WillSave).errors.is_empty());
    assert_eq!(ran(&mut s, id), "11111");
}

/// Three pages A, B and C, each saying in the console when it opens and when it closes.
fn lettered_pdf() -> Vec<u8> {
    let page = |name: &str| {
        format!(
            "<< /Type /Page /Parent 2 0 R /AA << /O << /S /JavaScript /JS (console.println\\('open {name}'\\);) >> \
             /C << /S /JavaScript /JS (console.println\\('close {name}'\\);) >> >> >>"
        )
    };
    pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 /MediaBox [0 0 200 300] >>".into(),
        page("A"),
        page("B"),
        page("C"),
    ])
}

/// The page whose actions ran is followed by its object, not its index: after a page is
/// inserted before it, deleted or moved, the page at the old index is another page (its open
/// actions run, and the right page's close actions), and the same page at a new index is not.
#[test]
fn the_scripted_page_is_followed_by_its_object_as_pages_are_inserted_deleted_and_moved() {
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("pages.pdf", None, Arc::new(lettered_pdf()), None).unwrap();
    let mut clock = 0.0;
    let mut look = |s: &mut Session, page: usize| {
        clock += 10.0;
        let run = s.show_page(id, page, clock);
        assert!(run.output.errors.is_empty(), "{run:?}");
        run.output.console
    };
    assert_eq!(look(&mut s, 1), ["open B"]);

    // A page inserted before B: the viewer still shows index 1, which is A now.
    s.apply(id, crate::Edit::InsertBlankPage { at: 0, width: 200.0, height: 300.0 }).unwrap();
    assert_eq!(look(&mut s, 1), ["close B", "open A"], "another page stands at the index");
    assert_eq!(look(&mut s, 2), ["close A", "open B"], "and the page left is A, not the blank one");

    // B deleted while it is read: C stands at its index. Nothing closes (B is gone), C opens.
    s.apply(id, crate::Edit::DeletePages { pages: vec![2] }).unwrap();
    assert_eq!(look(&mut s, 2), ["open C"]);

    // C moved to the front and the viewer goes with it: the same page, so nothing runs.
    s.apply(id, crate::Edit::MovePages { pages: vec![2], to: 0 }).unwrap();
    assert!(look(&mut s, 0).is_empty(), "the page read is the same page at another index");
    assert_eq!(look(&mut s, 2), ["close C", "open A"]);

    // Undo brings the pages back where they were; A is followed there too.
    s.undo(id).unwrap();
    assert!(look(&mut s, 1).is_empty(), "A is at index 1 again");
}

/// The reader moves from B on to C while B's open action still waits. The look that runs it
/// does not take the change to C (one change's actions at a time), so for a moment nothing
/// waits in the queue: a timer due then still waits, until B has closed and C has opened. It
/// would otherwise run between B's opening and its closing, as if B were still on screen.
#[test]
fn due_timers_wait_for_the_change_to_the_page_being_shown() {
    let page = |name: &str, open: &str| {
        format!(
            "<< /Type /Page /Parent 2 0 R /AA << /O << /S /JavaScript /JS (console.println\\('open {name}'\\);{open}) >> \
             /C << /S /JavaScript /JS (console.println\\('close {name}'\\);) >> >> >>"
        )
    };
    let bytes = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 /MediaBox [0 0 200 300] >>".into(),
        page("A", ""),
        page("B", " app.setTimeOut\\(\"console.println\\('timer'\\)\", 0\\);"),
        page("C", ""),
    ]);
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("pages.pdf", None, Arc::new(bytes), None).unwrap();
    // The change to B is taken, and its open action waits.
    let run = s.show_page_within(id, 1, 0.0, 0, false);
    assert_eq!((run.actions, run.waiting, run.page_waits), (0, 1, false), "{run:?}");
    // The reader is at C at the next frame: B's open action runs, and sets the time-out.
    let run = s.show_page_frame(id, 2, 10.0);
    assert_eq!((run.output.console.as_slice(), run.waiting, run.page_waits), (["open B".to_string()].as_slice(), 0, true), "{run:?}");
    // It is due, nothing waits in the queue, and still it does not run: C has not opened.
    let run = s.run_timers(id, 20.0);
    assert_eq!((run.ran, run.page_waits, run.output.console.len()), (0, true, 0), "{run:?}");
    assert!(s.next_timer(id).is_some_and(|at| at <= 20.0), "the time-out stays due");
    let run = s.show_page_frame(id, 2, 20.0);
    assert_eq!((run.output.console.as_slice(), run.page_waits), (["close B".to_string(), "open C".to_string()].as_slice(), false), "{run:?}");
    let run = s.run_timers(id, 20.0);
    assert_eq!((run.ran, run.output.console.as_slice()), (1, ["timer".to_string()].as_slice()), "{run:?}");
}

/// Page actions still waiting when their page leaves the document are not run.
#[test]
fn waiting_actions_of_a_deleted_page_are_dropped() {
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("pages.pdf", None, Arc::new(lettered_pdf()), None).unwrap();
    assert_eq!(s.show_page(id, 0, 0.0).output.console, ["open A"]);
    // The change to B is taken and none of its actions run yet.
    let run = s.show_page_within(id, 1, 10.0, 0, false);
    assert_eq!((run.actions, run.waiting), (0, 2), "{run:?}");
    s.apply(id, crate::Edit::DeletePages { pages: vec![1] }).unwrap();
    // A's close action still runs; B's open action went with B, and C opens in its place.
    assert_eq!(s.show_page(id, 1, 20.0).output.console, ["close A"]);
    assert_eq!(s.show_page(id, 1, 30.0).output.console, ["open C"]);
}

/// A page action on a widget runs for the field that widget belongs to, also when another
/// field object has the same name: `event.target` is the widget's own field, not the first of
/// the name.
#[test]
fn a_widgets_page_action_targets_its_own_field_among_fields_of_one_name() {
    let button = |rect: &str, extra: &str| {
        format!("<< /Type /Annot /Subtype /Widget /FT /Btn /Ff 65536 /T (dup) /F 4 /Rect [{rect}] /P 3 0 R /AP << /N 6 0 R >> {extra} >>")
    };
    let out = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R] >> >>".into(), // 1
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),       // 2
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 5 0 R] >>".into(),                   // 3
        button("0 200 100 300", ""),                                                      // 4
        button("100 200 200 300", "/AA << /PO << /S /JavaScript /JS (event.target.display = display.hidden;) >> >>"), // 5
        fill("1 0 0"),                                                                    // 6
    ]);
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("twins.pdf", None, Arc::new(out), None).unwrap();
    let dup: Vec<_> = s.get(id).unwrap().form.iter().filter(|f| f.name == "dup").cloned().collect();
    assert_eq!(dup.len(), 2, "two field objects under one name");
    let run = s.show_page(id, 0, 0.0);
    assert!(run.output.errors.is_empty() && run.actions == 1, "{run:?}");
    const PAPER: [u8; 4] = [255, 255, 255, 255];
    assert_eq!(shown(&s, id, 0, 150, 250), PAPER, "the field whose widget carries the action is hidden");
    assert_eq!(shown(&s, id, 0, 50, 250), RED, "the first field of the name is not");
    let doc = s.get(id).unwrap();
    assert_eq!((doc.shown_by_scripts(&dup[0]), doc.shown_by_scripts(&dup[1])), (None, Some(false)));
}

/// A field's own scripts (validate, calculate, format, keystroke) run while an edit is applied,
/// and may set or clear a timer like any other script. The realm has that timer from then on,
/// so the session must know of it when the edit is kept: the edit used to take only what those
/// scripts showed, and the timer never ran. A script whose own edits run such a field script
/// keeps the later report, not its own from before them.
#[test]
fn a_timer_a_field_script_sets_during_an_edit_is_kept() {
    use crate::{Edit, FieldValue};
    let validate = "if (event.value == 'stop') app.clearTimeOut(t); else if (event.value == 'bad') { app.setTimeOut('1', 70); event.rc = false; } \
                    else t = app.setTimeOut('getField(\"log\").value = \"late\";', 100);";
    let out = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R 7 0 R] /CO [7 0 R] >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 5 0 R 7 0 R] >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (in) /DV (reset) /Rect [50 100 150 120] /P 3 0 R /AA << /V << /S /JavaScript /JS 6 0 R >> >> >>"
            .into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (log) /Rect [50 200 150 220] /P 3 0 R >>".into(),
        format!("<< /Length {} >>\nstream\n{validate}\nendstream", validate.len()),
        // A calculation that sets a time-out once the form was reset.
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (sum) /Rect [50 150 150 170] /P 3 0 R \
         /AA << /C << /S /JavaScript /JS (if \\(getField\\('in'\\).value == 'reset'\\) app.setTimeOut\\('1', 100\\);) >> >> >>"
            .into(),
    ]);
    let set = |s: &mut Session, id, value: &str| s.apply(id, Edit::SetFieldValue { name: "in".into(), value: FieldValue::Text(value.into()) });
    let log = |s: &Session, id: DocId| s.get(id).unwrap().form.iter().find(|f| f.name == "log").unwrap().value.clone();
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("field-timer.pdf", None, Arc::new(out), None).unwrap();
    s.show_page(id, 0, 1000.0);
    assert_eq!(s.next_timer(id), None);
    // The validate script sets a time-out as the value is committed.
    set(&mut s, id, "go").unwrap();
    assert_eq!(s.next_timer(id), Some(1100.0), "the timer the validate script set");
    assert_eq!(s.run_timers(id, 1100.0).ran, 1);
    assert_eq!(log(&s, id), ["late"]);
    assert_eq!(s.next_timer(id), None);
    // It clears one too.
    set(&mut s, id, "again").unwrap();
    assert_eq!(s.next_timer(id), Some(1200.0));
    set(&mut s, id, "stop").unwrap();
    assert_eq!(s.next_timer(id), None, "cleared by the validate script");
    // A script that sets a timer and resets the form: the calculation its edit runs reports
    // after it, and both timers are the realm's.
    s.run_javascript(id, "app.setTimeOut('1', 30); this.resetForm();", None).unwrap();
    assert_eq!(s.next_timer(id), Some(1130.0));
    assert_eq!(s.run_timers(id, 1130.0).ran, 1);
    assert_eq!(s.next_timer(id), Some(1200.0), "the calculation's, set during the console script's edit");
    assert_eq!(s.run_timers(id, 1200.0).ran, 1);
    assert_eq!(s.next_timer(id), None);
    // A script with no edits still keeps its own.
    s.run_javascript(id, "app.setTimeOut('1', 40);", None).unwrap();
    assert_eq!(s.next_timer(id), Some(1240.0));
    assert_eq!(s.run_timers(id, 1240.0).ran, 1);
}

/// Looks at `id` as a viewer's frames do (its page actions, then its timers) until no page
/// action or timer is running or waiting, and returns everything the looks reported. The
/// script worker is another thread: the looks wait for it, not for a time.
fn frames_until_idle(s: &mut Session, id: DocId, page: usize, now_ms: f64) -> super::ScriptRun {
    let mut all = super::ScriptRun::default();
    for _ in 0..100_000 {
        let mut run = s.show_page_frame(id, page, now_ms);
        std::mem::swap(&mut all, &mut run);
        all.after(run);
        if !s.live_script_pending(id) && s.page_actions_waiting(id) == 0 {
            return all;
        }
        std::thread::sleep(std::time::Duration::from_micros(200));
    }
    panic!("the page's actions never came to an end: {all:?}");
}

/// One test at a time starts scripts that outlive a call: each holds script workers a moment
/// longer than its documents, and the workers of a process are capped for every test in it.
fn one_viewer_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A viewer's session that waits `wait` for its scripts, with `bytes` open after `before` was
/// done to it, and its first frame at page 0 and time `now_ms`.
///
/// The script workers of a process are capped, for every test running beside this one too, and
/// a worker lives a moment longer than its document. A first frame that found no worker free
/// says nothing about what is tested here: it is taken again with a new session.
fn viewer(bytes: &[u8], wait: std::time::Duration, now_ms: f64, before: impl Fn(&mut Session, DocId)) -> (Session, DocId, super::ScriptRun) {
    for _ in 0..10_000 {
        let mut s = Session::new().with_automatic_scripts(true);
        let id = s.open("viewed.pdf", None, Arc::new(bytes.to_vec()), None).unwrap();
        before(&mut s, id);
        s.set_live_script_wait(Some(wait));
        let run = s.show_page_frame(id, 0, now_ms);
        if !run.output.errors.iter().any(|e| e.contains("worker limit reached")) {
            return (s, id, run);
        }
        drop(s);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    panic!("no script worker came free");
}

/// A viewer that does not wait for its scripts gets its frame back while a page action still
/// runs: here one that waits at a prompt, which only a later look answers, so it cannot be done
/// by the look that started it. Nothing overtakes it (no page action, no timer), each action's
/// result is applied before the next is started, and none runs twice.
#[test]
fn a_viewers_frame_returns_while_a_page_action_still_runs() {
    let _one = one_viewer_at_a_time();
    let own = "var order = []; app.setTimeOut('order.push(\"t\")', 0); app.response('wait'); order.push('own');";
    let bytes = many_actions_pdf(3, own, |i| format!("order.push({i}); if ({i} == 1) app.response('again');"));
    let (mut s, id, run) = viewer(&bytes, std::time::Duration::ZERO, 0.0, |_, _| {});
    assert_eq!((run.actions, run.waiting, run.held), (0, 3, true), "started, and the frame is back: {run:?}");
    assert!(s.live_script_pending(id));
    // The time-out it set is not known yet, and no timer runs past a script still running.
    let timers = s.run_timers(id, 50.0);
    assert_eq!((timers.ran, timers.held), (0, true), "{timers:?}");
    let all = frames_until_idle(&mut s, id, 0, 50.0);
    assert!(all.output.errors.is_empty(), "{all:?}");
    assert_eq!(all.actions, 4, "each counted once, by the look that found it done");
    // The time-out waits for the page's actions, then runs (a timer's shortest delay later).
    let mut ran = 0;
    for _ in 0..100_000 {
        ran += s.run_timers(id, 100.0).ran;
        if ran > 0 && !s.live_script_pending(id) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_micros(200));
    }
    assert_eq!(ran, 1);
    assert_eq!(s.run_timers(id, 100.0).ran, 0);
    let order = s.run_javascript(id, "order.join(' ')", None).unwrap().result.unwrap_or_default();
    assert_eq!(order, "own 0 1 2 t", "in the page's order, each once, the timer last");
}

/// A caller that sets no wait (a tool, the command line) has every action done when the call
/// returns, as before: the same document as above, with nothing left running.
#[test]
fn a_caller_that_sets_no_wait_gets_its_page_actions_done() {
    let own = "var order = []; app.response('wait'); order.push('own');";
    let bytes = many_actions_pdf(3, own, |i| format!("order.push({i});"));
    let mut s = Session::new().with_automatic_scripts(true);
    let id = s.open("slow.pdf", None, Arc::new(bytes), None).unwrap();
    let run = s.show_page(id, 0, 0.0);
    assert_eq!((run.actions, run.waiting, run.held), (4, 0, false), "{run:?}");
    assert!(!s.live_script_pending(id));
    assert_eq!(s.run_javascript(id, "order.join(' ')", None).unwrap().result.as_deref(), Some("own 0 1 2"));
}

/// What a page action did is for the document it was started with. When the document was
/// edited, or an edit undone, while it ran, nothing of it is applied and that is said; the
/// reader's own step is whole either way.
#[test]
fn a_page_action_that_outlives_its_document_is_skipped_and_said() {
    let _one = one_viewer_at_a_time();
    let open = "app.response('wait'); getField('f0').value = 'late';";
    let value = |s: &Session, id| s.get(id).unwrap().form.iter().find(|f| f.name == "f0").and_then(|f| f.value.first().cloned());
    let edit = || crate::Edit::SetFieldValue { name: "f0".into(), value: crate::FieldValue::Text("mine".into()) };
    for undo in [false, true] {
        let (mut s, id, run) = viewer(&timer_pdf(open), std::time::Duration::ZERO, 0.0, |s, id| {
            if undo {
                s.apply(id, edit()).unwrap();
            }
        });
        assert!(run.held, "undo {undo}: {run:?}");
        assert!(s.live_script_pending(id));
        if undo {
            s.undo(id).unwrap();
        } else {
            s.apply(id, edit()).unwrap();
        }
        let all = frames_until_idle(&mut s, id, 0, 0.0);
        assert!(all.output.errors.iter().any(|e| e.contains("was skipped") && e.contains("the document changed")), "undo {undo}: {all:?}");
        assert!(!all.edited, "undo {undo}");
        assert_eq!(value(&s, id).as_deref(), if undo { None } else { Some("mine") }, "undo {undo}: only the reader's step");
        assert_eq!(s.get(id).unwrap().undo_depth(), if undo { 0 } else { 1 }, "undo {undo}");
        // The realm it ran in is gone with it, and the worker takes scripts again.
        for _ in 0..100_000 {
            if s.run_javascript(id, "1", None).is_ok_and(|o| o.result.as_deref() == Some("1")) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        assert_eq!(s.run_javascript(id, "1 + 1", None).unwrap().result.as_deref(), Some("2"), "undo {undo}");
    }
}

/// Closing the document, or turning JavaScript or the scripts documents run on their own off,
/// while a page action runs ends it cleanly:
/// nothing of it is applied, and the session goes on.
#[test]
fn a_page_action_still_running_ends_with_its_document_or_with_javascript() {
    let _one = one_viewer_at_a_time();
    let open = "app.response('wait'); getField('f0').value = 'late';";
    let (mut s, closed, run) = viewer(&timer_pdf(open), std::time::Duration::ZERO, 0.0, |_, _| {});
    assert!(run.held && s.live_script_pending(closed), "{run:?}");
    s.close(closed);
    assert!(s.get(closed).is_none() && !s.live_script_pending(closed));
    assert!(s.show_page_frame(closed, 0, 0.0).is_empty(), "a look at a closed document does nothing");
    drop(s);

    let (mut s, off, run) = viewer(&timer_pdf(open), std::time::Duration::ZERO, 0.0, |_, _| {});
    assert!(run.held && s.live_script_pending(off), "{run:?}");
    s.set_javascript(false);
    let run = s.show_page_frame(off, 0, 0.0);
    assert!(!s.live_script_pending(off), "{run:?}");
    assert!(run.output.errors.iter().any(|e| e.contains("was skipped") && e.contains("JavaScript was turned off")), "{run:?}");
    assert!(!run.edited);
    assert_eq!(s.get(off).unwrap().undo_depth(), 0);
    assert!(s.get(off).unwrap().form.iter().all(|f| f.value.is_empty()));
    drop(s);

    // The scripts documents run on their own are turned off while one of them runs.
    let (mut s, kept, run) = viewer(&timer_pdf(open), std::time::Duration::ZERO, 0.0, |_, _| {});
    assert!(run.held && s.live_script_pending(kept), "{run:?}");
    s.set_automatic_scripts(false);
    let run = s.show_page_frame(kept, 0, 0.0);
    assert!(!s.live_script_pending(kept), "{run:?}");
    assert!(run.output.errors.iter().any(|e| e.contains("was skipped") && e.contains("run on their own were turned off")), "{run:?}");
    assert_eq!(s.get(kept).unwrap().undo_depth(), 0);
    assert!(s.get(kept).unwrap().form.iter().all(|f| f.value.is_empty()));
}

/// A page action that does not come to an end in time (here it asks more than the looks before
/// the limit answer) is stopped at the script worker's limit, on the viewer's clock, and reported as one a caller waits for is; the actions behind it are given
/// up. Until then the viewer's frames return.
#[test]
fn a_page_action_that_never_ends_is_stopped_at_the_limit_on_the_viewers_clock() {
    let _one = one_viewer_at_a_time();
    let bytes = many_actions_pdf(2, "for (var i = 0; i < 100000; i++) app.response('more');", |i| format!("order.push({i});"));
    let (mut s, id, run) = viewer(&bytes, std::time::Duration::ZERO, 1_000.0, |_, _| {});
    assert!(run.held, "{run:?}");
    for now in [1_001.0, 6_000.0, 10_999.0] {
        let run = s.show_page_frame(id, 0, now);
        assert!(run.held && run.output.errors.is_empty() && s.live_script_pending(id), "at {now}: {run:?}");
        assert_eq!(s.page_actions_waiting(id), 2);
    }
    let run = s.show_page_frame(id, 0, 11_000.0);
    assert!(!s.live_script_pending(id));
    assert!(run.output.errors.iter().any(|e| e.contains("did not complete within its limit")), "{run:?}");
    assert!(run.output.errors.iter().any(|e| e.contains("2 more page actions were not run")), "{run:?}");
    assert_eq!(s.page_actions_waiting(id), 0);
}

/// Something the reader asks for while a page action runs comes after it: the action is waited
/// for a moment and what it did is applied first, as one step, and shown at the next look.
#[test]
fn what_the_reader_asks_for_comes_after_the_page_action_still_running() {
    let _one = one_viewer_at_a_time();
    let open = "console.println('opened'); getField('f0').value = 'first';";
    // Waited for, but for so short a time that the frame does not depend on it being done.
    let (mut s, id, mut seen) = viewer(&timer_pdf(open), std::time::Duration::from_nanos(1), 0.0, |_, _| {});
    // The console's script reads the field as the page action left it.
    assert_eq!(s.run_javascript(id, "getField('f0').value", None).unwrap().result.as_deref(), Some("first"));
    assert!(!s.live_script_pending(id));
    assert_eq!(s.get(id).unwrap().undo_depth(), 1);
    let mut next = s.show_page_frame(id, 0, 0.0);
    std::mem::swap(&mut seen, &mut next);
    seen.after(next);
    assert!(seen.edited && seen.output.console.iter().any(|l| l == "opened"), "what it did is shown, whichever look found it done: {seen:?}");
    assert!(seen.output.errors.is_empty(), "{seen:?}");
}

/// The result of a page action that was running when its document's scripts were turned off is
/// never applied, also when they are on again by the next look: the setting was asked when the
/// action was done, and said yes. The open actions then run afresh, once.
#[test]
fn a_page_action_turned_off_while_it_runs_is_not_applied_when_they_are_on_again() {
    let _one = one_viewer_at_a_time();
    let open = "app.response('wait'); getField('f0').value += 'x';";
    for javascript in [false, true] {
        let (mut s, id, run) = viewer(&timer_pdf(open), std::time::Duration::ZERO, 0.0, |_, _| {});
        assert!(run.held, "{run:?}");
        for on in [false, true] {
            if javascript {
                s.set_javascript(on);
            } else {
                s.set_automatic_scripts(on);
            }
            assert!(!s.live_script_pending(id), "javascript {javascript}: ended as the switch is turned");
        }
        // The worker may still be letting the ended run go: the look that finds it takes the page.
        let mut all = super::ScriptRun::default();
        for _ in 0..100_000 {
            let mut run = frames_until_idle(&mut s, id, 0, 0.0);
            std::mem::swap(&mut all, &mut run);
            all.after(run);
            if !all.held && s.get(id).unwrap().undo_depth() > 0 {
                break;
            }
        }
        let why = if javascript { "JavaScript was turned off" } else { "run on their own were turned off" };
        assert_eq!(all.output.errors.iter().filter(|e| e.contains("was skipped") && e.contains(why)).count(), 1, "{all:?}");
        let value = |s: &Session| s.get(id).unwrap().form[0].value.join("");
        assert_eq!((value(&s).as_str(), s.get(id).unwrap().undo_depth()), ("x", 1), "javascript {javascript}: run once, afresh");
    }
}

/// What a page action that came to its end outside a look showed and asked for, and what waits in
/// the document's own output, is not handed to the viewer once the scripts are turned off: it
/// goes to the console. What it changed was done before, and stays.
#[test]
fn turning_scripts_off_holds_what_a_settled_page_action_showed() {
    let _one = one_viewer_at_a_time();
    let open = "app.alert('hello'); this.zoom = 250; console.println('printed'); getField('f0').value = 'kept';";
    for (javascript, on_again) in [(false, false), (false, true), (true, false), (true, true)] {
        let (mut s, id, _) = viewer(&timer_pdf(open), std::time::Duration::ZERO, 0.0, |_, _| {});
        for _ in 0..100_000 {
            s.settle_live_script(id);
            if !s.live_script_pending(id) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        assert!(s.page_actions_unfinished(id), "what it did waits for the viewer's look");
        assert!(s.run_timers(id, 0.0).held, "which is the look at its page, not at the timers");
        // And output of another kind that waits (a field script's, say).
        let waiting = pdfcraft_js::Message::plain("waiting");
        s.docs.iter_mut().find(|d| d.id == id).unwrap().js_output.alerts.push(waiting);
        for on in [false, on_again] {
            if javascript {
                s.set_javascript(on);
            } else {
                s.set_automatic_scripts(on);
            }
        }
        let run = s.show_page_frame(id, 0, 0.0);
        assert!(run.output.alerts.is_empty() && run.output.requests.is_empty(), "javascript {javascript}: {run:?}");
        let console = &run.output.console;
        assert!(console.iter().any(|l| l == "printed") && run.edited, "{run:?}");
        assert!(console.iter().any(|l| l.contains("not shown now") && l.contains("hello")), "{run:?}");
        assert!(console.iter().any(|l| l.contains("asked the viewer for 1 thing")), "{run:?}");
        let out = s.take_js_output(id);
        assert!(out.alerts.is_empty() && out.console.iter().any(|l| l.contains("waiting")), "{out:?}");
        assert_eq!(s.get(id).unwrap().form[0].value.join(""), "kept");
    }
}

/// A page action of a document nobody looks at (its tab is behind another) is looked after all
/// the same: what it asks is answered, so that it comes to its end and lets its worker go,
/// and its result waits for the next look, however late. One that never ends is stopped at its
/// limit there too. It used to hang at its question, and was stopped for that when its tab
/// came back.
#[test]
fn a_page_action_nobody_looks_at_is_looked_after() {
    let _one = one_viewer_at_a_time();
    let open = "app.response('wait'); app.response('and again'); getField('f0').value = 'late';";
    let (mut s, id, run) = viewer(&timer_pdf(open), std::time::Duration::ZERO, 0.0, |_, _| {});
    assert!(run.held, "{run:?}");
    for _ in 0..100_000 {
        if !s.tend_live_scripts(5.0) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_micros(200));
    }
    assert!(!s.tend_live_scripts(60_000.0) && s.live_script_pending(id), "done, and nothing applied yet");
    assert_eq!(s.get(id).unwrap().undo_depth(), 0);
    let run = s.show_page_frame(id, 0, 60_000.0);
    assert!(run.edited && run.output.errors.is_empty() && run.actions == 1, "{run:?}");
    drop(s);

    let never = many_actions_pdf(1, "for (var i = 0; i < 2000; i++) app.response('more');", |_| "order.push(1);".into());
    let (mut s, id, run) = viewer(&never, std::time::Duration::ZERO, 0.0, |_, _| {});
    assert!(run.held && s.tend_live_scripts(9_999.0), "{run:?}");
    assert!(!s.tend_live_scripts(10_000.0), "stopped at its limit");
    let run = s.show_page_frame(id, 0, 20_000.0);
    assert!(run.output.errors.iter().any(|e| e.contains("did not complete within its limit")), "{run:?}");
    assert_eq!((run.actions, s.page_actions_waiting(id)), (1, 0));
}
