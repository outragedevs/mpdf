//! A link's JavaScript action (ported from #2081): it runs in the document's script realm as
//! event "Link"/"Mouse Up" with the document as its target, on the link's page; a failed one
//! commits nothing; field scripts may not open another document.

use std::sync::Arc;

use crate::{DocId, Edit, Session, js};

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

/// Two pages; page 2 has a text field `log` (4) and, as its second annotation, a link (7) whose
/// action runs `script`; the document script defines `note(s)`.
fn linked(script: &str) -> Vec<u8> {
    linked_with(script, Extra::default())
}

/// Entries added to [`linked`]'s objects, and objects added from 9 on.
#[derive(Default)]
struct Extra<'a> {
    catalog: &'a str,
    names: &'a str,
    form: &'a str,
    field: &'a str,
    objects: &'a [&'a str],
}

/// [`linked`], with `extra` added.
fn linked_with(script: &str, extra: Extra) -> Vec<u8> {
    let Extra { catalog, names, form, field, objects } = extra;
    let mut objs = vec![
        format!(
            "<< /Type /Catalog /Pages 2 0 R {catalog} /Names << /JavaScript << /Names [(init) 8 0 R] >> {names} >> \
             /AcroForm << /Fields [4 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> {form} >> >>"
        ),
        "<< /Type /Pages /Kids [6 0 R 3 0 R] /Count 2 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 7 0 R] >>".into(),
        format!("<< /Type /Annot /Subtype /Widget /FT /Tx /T (log) /V () /Rect [20 250 180 270] /P 3 0 R /F 4 {field} >>"),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        "<< /Type /Page /Parent 2 0 R >>".into(),
        format!("<< /Type /Annot /Subtype /Link /Rect [20 20 180 60] /Border [0 0 0] /A << /S /JavaScript /JS ({script}) >> >>"),
        "<< /S /JavaScript /JS (function note\\(s\\) { getField\\('log'\\).value += s; }) >>".into(),
    ];
    objs.extend(objects.iter().map(|o| (*o).to_string()));
    pdf_of(&objs)
}

fn log(s: &Session, id: DocId) -> String {
    s.get(id).unwrap().form.iter().find(|f| f.name == "log").unwrap().value.join(",")
}

fn open(script: &str) -> (Session, DocId) {
    open_pdf(linked(script))
}

fn open_pdf(pdf: Vec<u8>) -> (Session, DocId) {
    let mut s = Session::new();
    let id = s.open("link.pdf", None, Arc::new(pdf), None).unwrap();
    s.take_js_output(id);
    (s, id)
}

/// The link reads as a JavaScript link, and its action runs as "Link"/"Mouse Up" on its page
/// with the document as target and the document scripts defined; its change is one Undo step.
#[test]
fn a_link_runs_its_javascript_in_the_document_realm() {
    let script = "note\\(event.type + ':' + event.name + ':' + \\(event.target === this\\) + ':' + this.pageNum\\); this.pageNum = 0;";
    let (mut s, id) = open(script);
    let link = s.get(id).unwrap().info.links.iter().find(|l| matches!(l.target, pdfcraft_render::LinkTarget::JavaScript(_))).cloned().unwrap();
    assert_eq!((link.page, link.index), (1, 1));
    let o = s.run_link_javascript(id, 1, 1, &[]).unwrap();
    assert_eq!(o.error, None);
    assert_eq!(log(&s, id), "Link:Mouse Up:true:1");
    assert_eq!(o.requests, [js::Request::GoToPage(0)]);
    s.undo(id).unwrap();
    assert_eq!(log(&s, id), "");
    assert!(s.run_link_javascript(id, 1, 0, &[]).is_err(), "the field is no link");
    s.set_javascript(false);
    assert!(s.run_link_javascript(id, 1, 1, &[]).is_err());
}

/// A link script that fails commits nothing: neither its field change nor its requests.
#[test]
fn a_failed_link_script_commits_nothing() {
    let (mut s, id) = open("note\\('x'\\); this.pageNum = 0; app.openDoc\\('b.pdf'\\); console.println\\('said'\\); missing\\(\\);");
    let o = s.run_link_javascript(id, 1, 1, &[]).unwrap();
    assert!(o.error.is_some());
    assert_eq!(log(&s, id), "");
    assert!(o.requests.is_empty(), "{:?}", o.requests);
    assert_eq!(o.console, ["said"], "what it said is kept");
    assert!(!s.get(id).unwrap().dirty);
}

/// A failing link that started the realm commits none of its own changes, but the document
/// scripts that ran first are not its own: their change to the form is kept, once.
#[test]
fn a_failed_link_keeps_what_the_document_scripts_changed() {
    let mut cos = pdfcraft_cos::Document::open(Arc::new(linked("note\\('x'\\); missing\\(\\);"))).unwrap();
    pdfcraft_forms::set_document_script(
        &mut cos,
        "init",
        Some("function note(s) { getField('log').value += s; } note('i'); resetForm(['nothing']);"),
    )
    .unwrap();
    let (mut s, id) = open_pdf(pdfcraft_cos::write_full(&cos, &Default::default()).unwrap());
    let o = s.run_link_javascript(id, 1, 1, &[]).unwrap();
    assert!(o.error.is_some());
    assert_eq!(log(&s, id), "i");
    let o = s.run_link_javascript(id, 1, 1, &[]).unwrap();
    assert!(o.error.is_some());
    assert_eq!(log(&s, id), "i", "made once");
}

/// A link's popup menu waits for its answer, and openDoc comes back as a request only.
#[test]
fn a_link_menu_is_answered_and_open_doc_is_only_requested() {
    let (mut s, id) = open("note\\(app.popUpMenuEx\\({cName:'A', cReturn:'a'}, {cName:'B', cReturn:'b'}\\)\\); app.openDoc\\('other.pdf'\\);");
    let o = s.run_link_javascript(id, 1, 1, &[Some("b".into())]).unwrap();
    assert_eq!(o.error, None);
    assert_eq!(log(&s, id), "b");
    assert_eq!(o.requests, [js::Request::OpenDoc("other.pdf".into())]);
}

/// The interactive start commits through `finish_javascript` with the same failure policy, and
/// a result for a document that changed meanwhile is refused.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_started_link_script_finishes_like_a_run_one() {
    let wait = |p: &js::PendingScript| loop {
        match p.receiver.recv_timeout(std::time::Duration::from_secs(10)).unwrap() {
            js::InteractiveEvent::Prompt(_, reply) => reply.send(Some("a".into())).unwrap(),
            js::InteractiveEvent::Complete(o) => break o,
        }
    };
    let (mut s, id) = open("note\\(app.popUpMenuEx\\({cName:'A', cReturn:'a'}\\)\\);");
    let p = s.start_link_javascript(id, 1, 1).unwrap();
    let o = wait(&p);
    s.finish_javascript(p, o).unwrap();
    assert_eq!(log(&s, id), "a");
    let p = s.start_link_javascript(id, 1, 1).unwrap();
    let mut o = wait(&p);
    o.error = Some("failed".into());
    s.finish_javascript(p, o).unwrap();
    assert_eq!(log(&s, id), "a", "a failed link commits nothing");
    let p = s.start_link_javascript(id, 1, 1).unwrap();
    let o = wait(&p);
    s.apply(id, Edit::RotatePages { pages: vec![0], degrees: 90 }).unwrap();
    assert!(s.finish_javascript(p, o).is_err(), "the document changed meanwhile");
}

/// A read-only document's link still runs: requests apply, a field change fails to commit.
#[test]
fn a_read_only_documents_link_runs() {
    let (mut s, id) = open("this.pageNum = 0;");
    s.docs.iter_mut().find(|d| d.id == id).unwrap().editor = None;
    let o = s.run_link_javascript(id, 1, 1, &[]).unwrap();
    assert_eq!((o.error, o.requests), (None, vec![js::Request::GoToPage(0)]));
}

/// A field's own script (here a format script) may not open another document: it is noted on
/// the console and dropped; a button's may.
#[test]
fn only_an_explicit_action_may_open_a_document() {
    let (mut s, id) = open("");
    s.apply(id, Edit::SetFieldScript { name: "log".into(), event: "format".into(), script: Some("app.openDoc('other.pdf');".into()) }).unwrap();
    s.take_js_output(id);
    s.apply(id, Edit::SetFieldValue { name: "log".into(), value: crate::FieldValue::Text("4".into()) }).unwrap();
    let out = s.take_js_output(id);
    assert!(out.requests.iter().all(|r| !matches!(r, js::Request::OpenDoc(_))), "{out:?}");
    assert!(out.console.iter().any(|c| c.contains("open the document other.pdf")), "{out:?}");
}

/// A link that fails before it is done turns no layer (review on #7144).
#[test]
fn a_failed_link_turns_no_layer() {
    let pdf = linked_with(
        "this.getOCGs\\(\\)[0].state = false; missing\\(\\);",
        Extra {
            catalog: "/OCProperties << /OCGs [9 0 R] /D << /Order [9 0 R] >> >>",
            objects: &["<< /Type /OCG /Name (Red) >>"],
            ..Extra::default()
        },
    );
    let (mut s, id) = open_pdf(pdf);
    assert!(s.get(id).unwrap().info.layers[0].visible);
    let o = s.run_link_javascript(id, 1, 1, &[]).unwrap();
    assert!(o.error.is_some());
    assert!(o.layers.is_empty(), "{:?}", o.layers);
    assert!(s.get(id).unwrap().info.layers[0].visible);
}

/// In a read-only document a link's request still applies when its field change can't, and
/// the outcome says why the change wasn't made (review on #7144).
#[test]
fn a_read_only_documents_link_goes_to_its_page_after_a_field_change() {
    let (mut s, id) = open("note\\('x'\\); this.pageNum = 0;");
    s.docs.iter_mut().find(|d| d.id == id).unwrap().editor = None;
    let o = s.run_link_javascript(id, 1, 1, &[]).unwrap();
    assert_eq!(o.requests, [js::Request::GoToPage(0)]);
    let read_only = crate::EditError::ReadOnly(String::new()).to_string();
    assert_eq!(o.error.as_deref(), Some(read_only.as_str()));
    assert_eq!(log(&s, id), "");
}

/// A field's calculation that a link sets off (`calculateNow`) may not open another document,
/// as when it runs on its own; the link itself still may (review on #7144).
#[test]
fn a_calculation_a_link_runs_may_not_open_a_document() {
    let pdf = linked_with(
        "this.calculateNow\\(\\); app.openDoc\\('own.pdf'\\);",
        Extra { form: "/CO [4 0 R]", field: "/AA << /C << /S /JavaScript /JS (app.openDoc\\('calc.pdf'\\);) >> >>", ..Extra::default() },
    );
    let (mut s, id) = open_pdf(pdf);
    let o = s.run_link_javascript(id, 1, 1, &[]).unwrap();
    assert_eq!(o.error, None);
    assert_eq!(o.requests, [js::Request::OpenDoc("own.pdf".into())]);
    assert!(o.console.iter().any(|c| c.contains("open the document calc.pdf")), "{:?}", o.console);
}

/// Without a viewer the reader is where the link they ran is, or where its script went: the
/// next script, run any way, reads that page. With a viewer the page its pane shows stands
/// until the viewer tells another: it is the viewer that goes where a script asks.
#[test]
fn the_page_a_link_ran_on_or_went_to_is_the_page_the_next_script_reads() {
    let page = |s: &mut Session, id| s.run_javascript(id, "this.pageNum", None).unwrap().result;
    let (mut s, id) = open("note\\('' + this.pageNum\\)");
    assert_eq!(page(&mut s, id).as_deref(), Some("0"));
    s.run_link_javascript(id, 1, 1, &[]).unwrap();
    assert_eq!(page(&mut s, id).as_deref(), Some("1"), "the link's page");
    let (mut s, id) = open("this.pageNum = 0");
    s.run_javascript(id, "this.pageNum = 1", None).unwrap();
    assert_eq!(page(&mut s, id).as_deref(), Some("1"));
    s.run_link_javascript(id, 1, 1, &[]).unwrap();
    assert_eq!(page(&mut s, id).as_deref(), Some("0"), "the page the link's script went to");
    // A viewer's pane: what it told stands, whatever was read or asked for meanwhile.
    s.set_javascript_view(id, 100.0, false, 1);
    s.run_link_javascript(id, 1, 1, &[]).unwrap();
    s.run_javascript(id, "this.pageNum = 0", None).unwrap();
    assert_eq!(page(&mut s, id).as_deref(), Some("1"));
}

/// A script that changes everything a script can, turns a layer, and goes to a page.
const CHANGES_ALL: &str = "note\\('x'\\); getField\\('log'\\).fillColor = color.red; getField\\('log'\\).setAction\\('Calculate', 'event.value = 1;'\\); \
     this.resetForm\\(['log']\\); calculateNow\\(\\); app.runtimeHighlight = true; var t = this.getTemplate\\('T'\\); t.spawn\\(numPages, true, false\\); t.hidden = true; \
     this.getOCGs\\(\\)[0].state = false; console.println\\('pages:' + numPages\\); this.pageNum = 0;";

/// [`linked`] with `script`, a layer, a template page `T` and a push button `go`.
fn with_template(script: &str) -> Vec<u8> {
    linked_with(
        script,
        Extra {
            catalog: "/OCProperties << /OCGs [9 0 R] /D << /Order [9 0 R] >> >>",
            names: "/Templates << /Names [(T) 6 0 R] >>",
            field: "/V (as it was)",
            objects: &["<< /Type /OCG /Name (Red) >>"],
            ..Extra::default()
        },
    )
}

/// `pdf`, opened without its owner password, allowing what `permissions` says.
fn locked(pdf: Vec<u8>, permissions: i32) -> Vec<u8> {
    let mut plain = pdfcraft_cos::Document::open(Arc::new(pdf)).unwrap();
    plain
        .set_encryption_legacy(&pdfcraft_cos::NewEncryption {
            algorithm: pdfcraft_cos::Algorithm::Aes256,
            user_password: "",
            owner_password: "owner",
            permissions,
            encrypt_metadata: true,
            seed: [7; 32],
        })
        .unwrap();
    pdfcraft_cos::write_full(&plain, &Default::default()).unwrap()
}

/// A script as the reader's action runs it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    Link,
    Console,
    #[cfg(not(target_arch = "wasm32"))]
    StartedLink,
    #[cfg(not(target_arch = "wasm32"))]
    StartedConsole,
}

fn run(s: &mut Session, id: DocId, way: Way, script: &str) -> Result<js::Outcome, crate::EditError> {
    let script = script.replace("\\(", "(").replace("\\)", ")");
    #[cfg(not(target_arch = "wasm32"))]
    let wait = |s: &mut Session, p: js::PendingScript| {
        let o = match p.receiver.recv_timeout(std::time::Duration::from_secs(10)).unwrap() {
            js::InteractiveEvent::Complete(o) => o,
            js::InteractiveEvent::Prompt(..) => panic!("the script asks nothing"),
        };
        s.finish_javascript(p, o)
    };
    match way {
        Way::Link => s.run_link_javascript(id, 1, 1, &[]),
        Way::Console => s.run_javascript(id, &script, None),
        #[cfg(not(target_arch = "wasm32"))]
        Way::StartedLink => {
            let p = s.start_link_javascript(id, 1, 1)?;
            wait(s, p)
        }
        #[cfg(not(target_arch = "wasm32"))]
        Way::StartedConsole => {
            let p = s.start_javascript(id, &script, None)?;
            wait(s, p)
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
const WAYS: [Way; 4] = [Way::Link, Way::Console, Way::StartedLink, Way::StartedConsole];
#[cfg(target_arch = "wasm32")]
const WAYS: [Way; 2] = [Way::Link, Way::Console];

/// What asking for a change does not take from a script: where it goes, what it says, what it
/// asks of the viewer, the layers it turns.
fn rest_is_delivered(s: &Session, id: DocId, o: &js::Outcome, what: &str) {
    assert!(o.requests.contains(&js::Request::GoToPage(0)), "{what}: {:?}", o.requests);
    assert!(o.requests.contains(&js::Request::Highlight(true)), "{what}: {:?}", o.requests);
    assert!(s.field_highlight, "{what}: the next script reads the highlight");
    assert!(o.console.contains(&"pages:2".into()), "{what}: no page was promised to the script: {:?}", o.console);
    assert!(!s.get(id).unwrap().info.layers[0].visible, "{what}: the layer is turned");
}

/// Every kind of change a link of a read-only document asks for is refused and said to be; the
/// rest is delivered.
#[test]
fn a_read_only_documents_link_delivers_all_but_its_changes() {
    for way in WAYS.into_iter().filter(|w| !format!("{w:?}").contains("Console")) {
        let (mut s, id) = open_pdf(with_template(CHANGES_ALL));
        s.docs.iter_mut().find(|d| d.id == id).unwrap().editor = None;
        let o = run(&mut s, id, way, CHANGES_ALL).unwrap();
        assert_eq!(o.error, Some(crate::EditError::ReadOnly(String::new()).to_string()), "{way:?}");
        rest_is_delivered(&s, id, &o, &format!("{way:?}"));
        assert_eq!((log(&s, id).as_str(), s.get(id).unwrap().info.pages.len()), ("as it was", 2), "{way:?}");
    }
}

/// The finding itself: a template asked for and nothing else changed.
#[test]
fn a_read_only_documents_link_goes_to_its_page_after_a_template() {
    for script in [
        "this.getTemplate\\('T'\\).spawn\\(numPages, true, false\\); this.pageNum = 0;",
        "this.getTemplate\\('T'\\).hidden = true; this.pageNum = 0;",
    ] {
        let (mut s, id) = open_pdf(with_template(script));
        s.docs.iter_mut().find(|d| d.id == id).unwrap().editor = None;
        let o = run(&mut s, id, Way::Link, script).unwrap();
        assert_eq!(o.requests, [js::Request::GoToPage(0)], "{script}");
        assert!(o.error.is_some(), "{script}");
    }
}

/// As [`a_read_only_documents_link_delivers_all_but_its_changes`], where the document's security
/// settings refuse the changes: for a link, a button and the console, run and started.
#[test]
fn what_the_security_settings_refuse_takes_nothing_else_of_a_script() {
    for way in WAYS {
        let (mut s, id) = open_pdf(locked(with_template(CHANGES_ALL), 0));
        let o = run(&mut s, id, way, CHANGES_ALL).unwrap();
        let error = o.error.clone().unwrap_or_default();
        assert_eq!(error, crate::EditError::NotPermitted("filling in form fields").to_string(), "{way:?}");
        assert!(o.console.contains(&crate::EditError::NotPermitted("page changes").to_string()), "{way:?}: {:?}", o.console);
        rest_is_delivered(&s, id, &o, &format!("{way:?}"));
        let doc = s.get(id).unwrap();
        assert_eq!((log(&s, id).as_str(), doc.info.pages.len(), doc.dirty), ("as it was", 2, false), "{way:?}");
    }
}

/// And where the document is signed and its file can't be appended to, so that any change would
/// rewrite it.
#[test]
fn what_a_signed_rebuilt_file_refuses_takes_nothing_else_of_a_script() {
    let p12 = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../sign/tests/data/ec-p256.p12")).unwrap();
    let digital_id = crate::sign::pkcs12::open(&p12, "test").unwrap();
    for way in WAYS {
        let (mut s, id) = open_pdf(with_template(CHANGES_ALL));
        let options = crate::sign::SignOptions { page: 0, rect: Some([20.0, 20.0, 180.0, 60.0]), ..Default::default() };
        let signed = s.sign(id, &digital_id, options).unwrap();
        s.mark_signed(id, signed, None).unwrap();
        let mut bytes = s.get(id).unwrap().bytes.as_ref().clone();
        let start = bytes.windows(10).rposition(|w| w == b"startxref\n").unwrap() + 10;
        let end = start + bytes[start..].iter().position(|b| !b.is_ascii_digit()).unwrap();
        bytes.splice(start..end, b"1".iter().copied());
        let (mut s, id) = open_pdf(bytes);
        assert!(s.get(id).unwrap().is_signed());
        let o = run(&mut s, id, way, CHANGES_ALL).unwrap();
        assert!(o.error.as_ref().is_some_and(|e| e.contains("signed document")), "{way:?}: {:?}", o.error);
        rest_is_delivered(&s, id, &o, &format!("{way:?}"));
        let doc = s.get(id).unwrap();
        assert_eq!((log(&s, id).as_str(), doc.info.pages.len(), doc.dirty), ("as it was", 2, false), "{way:?}");
    }
}

/// Where the settings allow filling in and not page changes, the fields change and the pages
/// don't; and the other way round.
#[test]
fn each_kind_of_change_is_refused_on_its_own() {
    let script = "getField\\('log'\\).value = 'x'; this.getTemplate\\('T'\\).spawn\\(numPages, true, false\\); this.pageNum = 0;";
    for (permissions, filled, pages) in [(0x100, "x", 2), (0x400, "as it was", 3)] {
        for way in WAYS {
            let (mut s, id) = open_pdf(locked(with_template(script), permissions));
            let doc = s.get(id).unwrap();
            assert_eq!((doc.allows_form_filling(), doc.allows_assembly()), (pages == 2, pages == 3), "{permissions:#x}");
            let o = run(&mut s, id, way, script).unwrap();
            let refused = if pages == 2 { "page changes" } else { "filling in form fields" };
            assert_eq!(o.error, Some(crate::EditError::NotPermitted(refused).to_string()), "{way:?}");
            assert_eq!(o.requests, [js::Request::GoToPage(0)], "{way:?}");
            assert_eq!((log(&s, id).as_str(), s.get(id).unwrap().info.pages.len()), (filled, pages), "{way:?}");
        }
    }
}

/// A refused script that leaves nothing else says so as an error of the run, as before; a step
/// of an action fails on any refusal, so no file is passed on without it.
#[test]
fn a_run_that_only_asked_for_refused_changes_fails() {
    let script = "getField\\('log'\\).value = 'x';";
    let refused = crate::EditError::NotPermitted("filling in form fields");
    let (mut s, id) = open_pdf(locked(with_template(script), 0));
    assert_eq!(run(&mut s, id, Way::Console, script).unwrap_err(), refused);
    let (mut s, id) = open_pdf(locked(with_template(CHANGES_ALL), 0));
    assert_eq!(s.run_javascript_whole(id, "getField('log').value = 'x'; this.pageNum = 0;").unwrap_err(), refused);
}

/// What a script whose change was refused left in its realm is no later script's to read.
#[test]
fn a_refused_run_leaves_no_realm_behind() {
    let (mut s, id) = open_pdf(locked(with_template(CHANGES_ALL), 0));
    s.run_javascript(id, "var kept = 1; getField('log').value = 'x'; this.pageNum = 0;", None).unwrap();
    assert_eq!(s.run_javascript(id, "typeof kept", None).unwrap().result.as_deref(), Some("undefined"));
}

/// Whether document `id` is as it was: not unsaved, nothing to undo, and Redo still holding
/// `redo`.
fn untouched(s: &Session, id: DocId, redo: Option<&str>, what: &str) {
    let doc = s.get(id).unwrap();
    assert_eq!((doc.dirty, doc.can_undo(), doc.can_redo()), (false, None, redo), "{what}");
}

/// A script that asks for what already is (a template hidden that is hidden, a field given its
/// own value or properties, a layer turned the way it is, the page it is on) changes nothing: the
/// document is not unsaved, gains no undo step and keeps what Redo would redo. For a link, a
/// button and the console, run and started.
#[test]
fn a_script_asking_for_what_already_is_changes_nothing() {
    for script in [
        "this.getTemplate\\('T'\\).hidden = true;",
        "this.getTemplate\\('T'\\).hidden = true; this.getTemplate\\('T'\\).hidden = true;",
        "getField\\('log'\\).value = 'as it was';",
        "getField\\('log'\\).readonly = false; getField\\('log'\\).display = display.visible;",
        "this.getOCGs\\(\\)[0].state = true;",
        "this.pageNum = this.pageNum;",
        "this.resetForm\\(['log']\\);",
    ] {
        for way in WAYS {
            let pdf = linked_with(
                script,
                Extra {
                    catalog: "/OCProperties << /OCGs [9 0 R] /D << /Order [9 0 R] >> >>",
                    names: "/Templates << /Names [(T) 6 0 R] >>",
                    field: "/V (as it was) /DV (as it was)",
                    objects: &["<< /Type /OCG /Name (Red) >>"],
                    ..Extra::default()
                },
            );
            let (mut s, id) = open_pdf(pdf);
            // Something to redo, which a change would clear.
            s.apply(id, Edit::SetFieldValue { name: "log".into(), value: crate::FieldValue::Text("typed".into()) }).unwrap();
            s.undo(id).unwrap();
            s.doc_mut(id).unwrap().dirty = false;
            let redo = s.get(id).unwrap().can_redo().map(str::to_string);
            assert!(redo.is_some());
            let o = run(&mut s, id, way, script).unwrap();
            assert_eq!(o.error, None, "{way:?} {script}");
            untouched(&s, id, redo.as_deref(), &format!("{way:?} {script}"));
            assert_eq!(log(&s, id), "as it was");
        }
    }
}

/// A script that asks for what already is and changes something else makes one undo step of
/// the change alone.
#[test]
fn a_script_asking_for_what_already_is_and_more_records_the_change_alone() {
    let script = "this.getTemplate\\('T'\\).hidden = true; getField\\('log'\\).value = 'x';";
    for way in WAYS {
        let (mut s, id) = open_pdf(with_template(script));
        let pages = s.get(id).unwrap().info.pages.len();
        run(&mut s, id, way, script).unwrap();
        assert_eq!(log(&s, id), "x", "{way:?}");
        assert!(s.get(id).unwrap().dirty, "{way:?}");
        s.undo(id).unwrap();
        assert_eq!(log(&s, id), "as it was", "{way:?}");
        assert_eq!(s.get(id).unwrap().info.pages.len(), pages, "{way:?}");
        assert_eq!(s.get(id).unwrap().can_undo(), None, "{way:?}: one step");
    }
}

/// Any edit that leaves the document as it was, a batch of them too, is no edit: hiding a
/// hidden template asked for directly.
#[test]
fn an_edit_that_changes_nothing_leaves_history_and_the_unsaved_mark_alone() {
    let (mut s, id) = open_pdf(with_template(""));
    s.apply(id, Edit::SetFieldValue { name: "log".into(), value: crate::FieldValue::Text("typed".into()) }).unwrap();
    s.undo(id).unwrap();
    s.doc_mut(id).unwrap().dirty = false;
    let hide = || Edit::SetTemplateHidden { name: "T".into(), hidden: true };
    s.apply(id, hide()).unwrap();
    untouched(&s, id, Some("Fill in log"), "one edit");
    s.apply(id, Edit::Batch { label: "Both".into(), edits: vec![hide(), hide()] }).unwrap();
    untouched(&s, id, Some("Fill in log"), "a batch");
}

/// An edit that leaves every object as it was still says what it left out: an import whose one
/// accepted value is the box's own and whose other value the form refuses makes no undo step and
/// leaves the document unsaved as it was, and its refusal is in the repair log.
#[test]
fn an_edit_that_changes_nothing_keeps_what_it_reports() {
    let ap = "<< /Length 0 >>\nstream\n\nendstream";
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 8 0 R >> >> >> >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 5 0 R] >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Btn /T (box) /V /Yes /AS /Yes /Rect [20 250 40 270] /P 3 0 R /F 4 /AP << /N << /Yes 6 0 R /Off 7 0 R >> >> >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (m) /MaxLen 2 /Rect [20 200 180 220] /P 3 0 R /F 4 >>".into(),
        ap.into(),
        ap.into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
    ];
    let (mut s, id) = open_pdf(pdf_of(&objs));
    let before = s.get(id).unwrap().repair_log().len();
    s.apply(id, Edit::ImportData { name: "data.csv".into(), bytes: Arc::new(b"box,m\nYes,toolong\n".to_vec()) }).unwrap();
    let doc = s.get(id).unwrap();
    assert_eq!((doc.dirty, doc.can_undo()), (false, None), "nothing changed");
    let said = doc.repair_log().into_iter().skip(before).collect::<Vec<_>>();
    assert!(said.iter().any(|l| l.contains("refused") && l.contains('m')), "{said:?}");
}
