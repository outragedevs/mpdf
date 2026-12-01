//! Page templates through the session (#1429): a button's script shows a template or adds a page
//! from one as one undo step with its other changes; a field's own scripts may not.

use std::sync::Arc;

use pdfcraft_engine::{DocId, Edit, FieldValue, Session};

/// One visible page with a text field `Name` (whose validate script tries to show the template),
/// and a hidden template `More` holding the text field `Extra`.
fn form() -> Vec<u8> {
    let bodies = [
        "<< /Type /Catalog /Pages 2 0 R /Names << /Templates 6 0 R >> /AcroForm << /Fields [7 0 R 10 0 R] /DA (/Helv 0 Tf 0 g) >> >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Font << /F1 9 0 R >> >> /Annots [10 0 R] >>",
        "<< /Length 40 >>\nstream\nBT /F1 12 Tf 20 20 Td (Visible) Tj ET\nendstream",
        "<< /Type /Template /Contents 8 0 R /Resources << /Font << /F1 9 0 R >> >> /Annots [7 0 R] >>",
        "<< /Names [(More) 5 0 R] >>",
        "<< /FT /Tx /T (Extra) /Subtype /Widget /Rect [20 100 180 120] /P 5 0 R >>",
        "<< /Length 41 >>\nstream\nBT /F1 12 Tf 20 20 Td (Template) Tj ET\nendstream",
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        "<< /FT /Tx /T (Name) /Subtype /Widget /Rect [20 200 180 220] /P 3 0 R /AA << /V << /S /JavaScript /JS (getTemplate('More').hidden = false;) >> >> >>",
    ];
    pdf(&bodies)
}

/// [`form`] with two more fields that share the name `Twin`: a text field and a push button,
/// each a field object of its own.
fn twins() -> Vec<u8> {
    let bodies = [
        "<< /Type /Catalog /Pages 2 0 R /Names << /Templates 6 0 R >> /AcroForm << /Fields [7 0 R 10 0 R 11 0 R 12 0 R] /DA (/Helv 0 Tf 0 g) >> >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Font << /F1 9 0 R >> >> /Annots [10 0 R 11 0 R 12 0 R] >>",
        "<< /Length 40 >>\nstream\nBT /F1 12 Tf 20 20 Td (Visible) Tj ET\nendstream",
        "<< /Type /Template /Contents 8 0 R /Resources << /Font << /F1 9 0 R >> >> /Annots [7 0 R] >>",
        "<< /Names [(More) 5 0 R] >>",
        "<< /FT /Tx /T (Extra) /Subtype /Widget /Rect [20 100 180 120] /P 5 0 R >>",
        "<< /Length 41 >>\nstream\nBT /F1 12 Tf 20 20 Td (Template) Tj ET\nendstream",
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        "<< /FT /Tx /T (Name) /Subtype /Widget /Rect [20 200 180 220] /P 3 0 R >>",
        "<< /FT /Btn /Ff 65536 /T (Twin) /Subtype /Widget /Rect [20 240 90 260] /P 3 0 R >>",
        "<< /FT /Tx /T (Twin) /Subtype /Widget /Rect [100 240 180 260] /P 3 0 R >>",
    ];
    pdf(&bodies)
}

fn pdf(bodies: &[&str]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, b) in bodies.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{b}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", bodies.len() + 1).as_bytes());
    for o in offsets {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", bodies.len() + 1).as_bytes());
    out
}

fn open() -> (Session, DocId) {
    let mut s = Session::new();
    let id = s.open("form.pdf", None, Arc::new(form()), None).expect("opens");
    (s, id)
}

fn pages(s: &Session, id: DocId) -> usize {
    s.get(id).unwrap().info.pages.len()
}

fn fields(s: &Session, id: DocId) -> Vec<String> {
    let mut names: Vec<String> = s.get(id).unwrap().form.iter().map(|f| f.name.clone()).collect();
    names.sort();
    names
}

#[test]
fn a_script_shows_a_template_as_one_undo_step() {
    let (mut s, id) = open();
    let names: Vec<(String, bool)> = s.get(id).unwrap().templates().into_iter().map(|t| (t.name, t.hidden)).collect();
    assert_eq!(names, [("More".to_string(), true)]);
    let o = s.run_javascript(id, "console.println(this.templates.length); getTemplate('More').hidden = false;", None).unwrap();
    assert_eq!((o.error, o.console), (None, vec!["1".to_string()]));
    assert_eq!(pages(&s, id), 2, "the template's page is shown");
    assert!(!s.get(id).unwrap().templates()[0].hidden);
    assert_eq!(s.get(id).unwrap().can_undo(), Some("Run JavaScript"));
    s.undo(id).unwrap();
    assert_eq!(pages(&s, id), 1, "one undo takes it out again");
}

#[test]
fn a_script_adds_pages_from_a_template_renamed_or_shared() {
    let (mut s, id) = open();
    let o = s.run_javascript(id, "this.spawnPageFromTemplate('More', 1, false, false); getTemplate('More').spawn(2, true, false);", None).unwrap();
    assert_eq!(o.error, None);
    assert_eq!(pages(&s, id), 3);
    assert_eq!(fields(&s, id), ["Extra", "Name", "P2.More.Extra"], "the renamed copy has a field of its own; the other shares Extra");
    // Saved and opened again, the pages and fields are still there.
    let bytes = s.save_bytes(id).unwrap();
    let mut again = Session::new();
    let reopened = again.open("again.pdf", None, bytes, None).unwrap();
    assert_eq!(pages(&again, reopened), 3);
    assert_eq!(fields(&again, reopened), ["Extra", "Name", "P2.More.Extra"]);
}

/// A script that shows a template or adds a page from one sees the pages it will leave behind
/// for the rest of its run: the page count, the new page's boxes, and `pageNum`, which reaches
/// the new page. It used to see the old pages until it ended, so going to the page it had just
/// added went to the last old one. What it sees is what the document then has.
#[test]
fn a_script_sees_the_pages_it_asked_for_before_it_ends() {
    let (mut s, id) = open();
    let script = "var t = getTemplate('More'); var seen = [this.numPages]; \
        t.hidden = false; seen.push(this.numPages, this.getPageBox('Media', 1).join(' ')); \
        this.pageNum = 1; seen.push(this.pageNum); \
        t.spawn(0, true, false); seen.push(this.numPages); \
        t.spawn(); seen.push(this.numPages); \
        t.hidden = true; seen.push(this.numPages, this.pageNum); \
        this.pageNum = 5; seen.push(this.pageNum); console.println(seen.join('|'));";
    let o = s.run_javascript(id, script, None).unwrap();
    assert_eq!(o.error, None);
    // One page; two with the template shown, the second its size; three with a copy; an
    // overlay adds none; two with the template hidden again, where page 1 is the last.
    assert_eq!(o.console.first().map(String::as_str), Some("1|2|0 300 200 0|1|3|3|2|1|1"), "{:?}", o.console);
    assert_eq!(pages(&s, id), 2, "the pages the script saw are the pages there are");
    assert_eq!(o.requests.last(), Some(&pdfcraft_engine::js::Request::GoToPage(1)), "{:?}", o.requests);
    // A script that may not change the pages keeps seeing the ones there are.
    let (mut s, id) = open();
    let script = "getTemplate('More').hidden = false; this.spawnPageFromTemplate('More', 1, false, false); this.pageNum = 1; \
        console.println(this.numPages + '|' + this.pageNum);";
    let o = s.run_javascript(id, script, Some("Name")).unwrap();
    assert_eq!(o.console.first().map(String::as_str), Some("1|0"), "{:?}", o.console);
    assert_eq!(pages(&s, id), 1);
}

/// Laying a template over a page isn't done yet: the script is told on the console, and the
/// pages stay as they were.
#[test]
fn an_overlaid_spawn_is_noted_and_changes_nothing() {
    let (mut s, id) = open();
    let o = s.run_javascript(id, "getTemplate('More').spawn();", None).unwrap();
    assert_eq!(pages(&s, id), 1);
    assert!(o.console.iter().any(|l| l.contains("More") && l.contains("bOverlay")), "{:?}", o.console);
    assert!(o.requests.is_empty(), "nothing is left for the viewer: {:?}", o.requests);
}

/// A field's own scripts run unasked, so they may not change the pages; they are told so.
#[test]
fn a_field_script_may_not_change_the_pages() {
    let (mut s, id) = open();
    s.apply(id, Edit::SetFieldValue { name: "Name".into(), value: FieldValue::Text("Ada".into()) }).unwrap();
    assert_eq!(pages(&s, id), 1);
    let out = s.take_js_output(id);
    assert!(out.console.iter().any(|l| l.contains("only a button may change the pages")), "{:?}", out.console);
}

/// A script looping over `spawn` adds at most 100 pages in one run, says so once, and doesn't
/// hold the app: each page copies the document.
#[test]
fn a_spawning_loop_stops_at_its_page_budget() {
    let (mut s, id) = open();
    let o = s
        .run_javascript(id, "for (var i = 0; i < 150; i++) getTemplate('More').spawn(this.numPages, false, false); for (var j = 0; j < 50; j++) getTemplate('More').spawn();", None)
        .unwrap();
    assert_eq!(pages(&s, id), 101, "the visible page and 100 copies");
    let budget = o.console.iter().filter(|l| l.contains("at most 100 pages")).count();
    let overlays = o.console.iter().filter(|l| l.contains("bOverlay")).count();
    assert_eq!((budget, overlays), (1, 0), "said once; the overlays came after the budget was spent: {:?}", o.console);
    assert_eq!(fields(&s, id), ["Extra", "Name"], "every unrenamed copy shares Extra");
}

/// Run as another field's script (`js_run`'s `field`), a script may not change the pages
/// either: only a push button may (CodeRabbit on #5332). A name no field has is no button.
#[test]
fn a_script_run_for_a_field_that_is_no_button_may_not_change_the_pages() {
    let (mut s, id) = open();
    for target in ["Name", "Nope"] {
        let o =
            s.run_javascript(id, "getTemplate('More').hidden = false; this.spawnPageFromTemplate('More', 1, false, false);", Some(target)).unwrap();
        assert_eq!(pages(&s, id), 1, "{target}");
        let said = o.console.iter().filter(|l| l.contains("only a button may change the pages")).count();
        assert_eq!(said, 1, "{target}: said once: {:?}", o.console);
        assert!(o.requests.is_empty(), "{target}: nothing is left for the viewer: {:?}", o.requests);
    }
    assert_eq!(s.get(id).unwrap().can_undo(), None, "nothing was changed");
}

/// The right to change the pages is the right of the field the script runs for, by its object:
/// a text field that shares its name with a push button does not borrow the button's, whether
/// the script is run at once or started and finished later.
#[test]
fn a_text_field_sharing_a_buttons_name_may_not_change_the_pages() {
    let mut s = Session::new();
    let id = s.open("twins.pdf", None, Arc::new(twins()), None).expect("opens");
    let object = |s: &Session, kind| {
        let doc = s.get(id).unwrap();
        let f = doc.form.iter().find(|f| f.name == "Twin" && f.kind == kind).expect("the field");
        pdfcraft_engine::js::field_object_id(f.obj)
    };
    let (button, text) = (object(&s, pdfcraft_engine::FormFieldKind::PushButton), object(&s, pdfcraft_engine::FormFieldKind::Text));
    let script = "getTemplate('More').hidden = false;";

    let o = s.run_javascript_target(id, script, Some("Twin"), Some(text)).unwrap();
    assert_eq!(pages(&s, id), 1, "the text field's script shows no page");
    assert!(o.console.iter().any(|l| l.contains("only a button may change the pages")), "{:?}", o.console);

    // Started and finished apart, as the viewer runs a click.
    let pending = s.start_javascript_target(id, script, Some("Twin"), Some(text)).unwrap();
    let outcome = match pending.receiver.recv().expect("the script ends") {
        pdfcraft_engine::js::InteractiveEvent::Complete(o) => o,
        pdfcraft_engine::js::InteractiveEvent::Prompt(..) => panic!("the script asks nothing"),
    };
    let o = s.finish_javascript(pending, outcome).unwrap();
    assert_eq!(pages(&s, id), 1, "nor when it is finished later");
    assert!(o.console.iter().any(|l| l.contains("only a button may change the pages")), "{:?}", o.console);

    // The button of that name may.
    let o = s.run_javascript_target(id, script, Some("Twin"), Some(button)).unwrap();
    assert_eq!(o.error, None);
    assert_eq!(pages(&s, id), 2, "the button's script shows the template's page");
}

/// [`form`] with a push button `Go` whose every action shows the template (press, release,
/// pointer in and out, focus gained and lost), and a catalog that does so too on opening and
/// before a save.
fn pushy() -> Vec<u8> {
    let show = "<< /S /JavaScript /JS (getTemplate('More').hidden = false;) >>";
    let catalog = format!(
        "<< /Type /Catalog /Pages 2 0 R /Names << /Templates 6 0 R >> /AcroForm << /Fields [7 0 R 10 0 R 11 0 R] /DA (/Helv 0 Tf 0 g) >> /OpenAction {show} /AA << /WS {show} >> >>"
    );
    let button = format!(
        "<< /FT /Btn /Ff 65536 /T (Go) /Subtype /Widget /Rect [20 240 90 260] /P 3 0 R /AA << /U {show} /D {show} /E {show} /X {show} /Fo {show} /Bl {show} >> >>"
    );
    let bodies = [
        catalog.as_str(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Font << /F1 9 0 R >> >> /Annots [10 0 R 11 0 R] >>",
        "<< /Length 40 >>\nstream\nBT /F1 12 Tf 20 20 Td (Visible) Tj ET\nendstream",
        "<< /Type /Template /Contents 8 0 R /Resources << /Font << /F1 9 0 R >> >> /Annots [7 0 R] >>",
        "<< /Names [(More) 5 0 R] >>",
        "<< /FT /Tx /T (Extra) /Subtype /Widget /Rect [20 100 180 120] /P 5 0 R >>",
        "<< /Length 41 >>\nstream\nBT /F1 12 Tf 20 20 Td (Template) Tj ET\nendstream",
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        "<< /FT /Tx /T (Name) /Subtype /Widget /Rect [20 200 180 220] /P 3 0 R >>",
        button.as_str(),
    ];
    pdf(&bodies)
}

/// Whether a script may change the pages is decided by how it came to run, not by the field it
/// runs for: a push button's Focus action runs when the reader tabs to it, and its press, its
/// Blur and the pointer passing over it are no more a request for a page than that. Only the
/// release that activates the button is, with automatic scripts on or off.
#[test]
fn only_a_buttons_release_may_change_the_pages_not_its_other_actions() {
    use pdfcraft_engine::FieldTrigger as T;
    for automatic in [false, true] {
        for trigger in [T::OnFocus, T::OnBlur, T::MouseDown, T::MouseEnter, T::MouseExit] {
            let mut s = Session::new();
            s.set_automatic_scripts(automatic);
            let id = s.open("pushy.pdf", None, Arc::new(pushy()), None).expect("opens");
            s.take_js_output(id);
            let changed = s.field_trigger(id, "Go", 0, trigger).unwrap();
            assert_eq!(pages(&s, id), 1, "{trigger:?} (automatic scripts {automatic}) added a page");
            assert!(!changed && s.get(id).unwrap().templates()[0].hidden, "{trigger:?}: the template stays hidden");
            // The pointer's passing runs nothing at all while automatic scripts are off.
            let ran = automatic || !matches!(trigger, T::MouseEnter | T::MouseExit);
            let told = s.take_js_output(id).console.iter().any(|l| l.contains("nobody asked for") && l.contains("may change the pages"));
            assert_eq!(told, ran, "{trigger:?} (automatic scripts {automatic}): the script is told why");
        }
        let mut s = Session::new();
        s.set_automatic_scripts(automatic);
        let id = s.open("pushy.pdf", None, Arc::new(pushy()), None).expect("opens");
        assert!(s.field_trigger(id, "Go", 0, T::MouseUp).unwrap());
        assert_eq!(pages(&s, id), 2, "releasing the button shows the template (automatic scripts {automatic})");
    }
}

/// The catalog's own actions (on opening, before a save) run with automatic scripts on, and
/// nobody asked for them either: they have no field, which used to pass for the console's right.
#[test]
fn a_documents_own_actions_may_not_change_the_pages() {
    let mut s = Session::new();
    s.set_automatic_scripts(true);
    let id = s.open("pushy.pdf", None, Arc::new(pushy()), None).expect("opens");
    assert_eq!(pages(&s, id), 1, "the opening action added a page");
    let told = |out: &pdfcraft_engine::js::JsOutput| out.console.iter().any(|l| l.contains("nobody asked for") && l.contains("may change the pages"));
    assert!(told(&s.take_js_output(id)), "the opening action is told why");
    let out = s.run_document_actions(id, pdfcraft_engine::js::DocumentScriptEvent::WillSave);
    assert_eq!(pages(&s, id), 1, "the action before a save added a page");
    assert!(told(&out), "{:?}", out.console);
    assert!(s.get(id).unwrap().templates()[0].hidden);
    // Asked for from the console, the same script does show the page.
    s.run_javascript(id, "getTemplate('More').hidden = false;", None).unwrap();
    assert_eq!(pages(&s, id), 2);
}

/// [`form`] without the field script, and with a document-level script that defines a function
/// and then acts by itself: it shows the template, shows a message, zooms, asks to print and to
/// open a web page, and fills in `Name`.
fn self_starting() -> Vec<u8> {
    let bodies = [
        "<< /Type /Catalog /Pages 2 0 R /Names << /Templates 6 0 R /JavaScript 11 0 R >> /AcroForm << /Fields [7 0 R 10 0 R] /DA (/Helv 0 Tf 0 g) >> >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Font << /F1 9 0 R >> >> /Annots [10 0 R] >>",
        "<< /Length 40 >>\nstream\nBT /F1 12 Tf 20 20 Td (Visible) Tj ET\nendstream",
        "<< /Type /Template /Contents 8 0 R /Resources << /Font << /F1 9 0 R >> >> /Annots [7 0 R] >>",
        "<< /Names [(More) 5 0 R] >>",
        "<< /FT /Tx /T (Extra) /Subtype /Widget /Rect [20 100 180 120] /P 5 0 R >>",
        "<< /Length 41 >>\nstream\nBT /F1 12 Tf 20 20 Td (Template) Tj ET\nendstream",
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        "<< /FT /Tx /T (Name) /Subtype /Widget /Rect [20 200 180 220] /P 3 0 R >>",
        "<< /Names [(init) 12 0 R] >>",
        "<< /S /JavaScript /JS (function seven\\(\\) { return 7; } getTemplate\\('More'\\).hidden = false; app.alert\\('Hello'\\); this.zoom = 200; this.print\\(\\); app.launchURL\\('https://example.invalid/'\\); getField\\('Name'\\).value = 'set';) >>",
    ];
    pdf(&bodies)
}

/// A document's realm starts with the first script that runs in it, and the document-level
/// scripts run then, inside that script's run. With automatic scripts off that is the first
/// script the reader asks for, and what the document scripts ask for used to be done with that
/// script's rights: `1+1` in the console showed a hidden template page. Nobody asked for them:
/// they keep what they define and may change the form, and that is all.
#[test]
fn the_document_scripts_get_none_of_the_rights_of_the_script_that_started_them() {
    let mut s = Session::new();
    assert!(!s.automatic_scripts());
    let id = s.open("self.pdf", None, Arc::new(self_starting()), None).expect("opens");
    assert!(s.take_js_output(id).is_empty(), "nothing runs on opening");
    let o = s.run_javascript(id, "1+1", None).unwrap();
    assert_eq!((o.error.clone(), o.result.as_deref()), (None, Some("2")));
    assert_eq!(pages(&s, id), 1, "the document script showed a template page");
    assert!(s.get(id).unwrap().templates()[0].hidden);
    assert!(o.alerts.is_empty(), "its message is not shown: {:?}", o.alerts);
    assert!(o.requests.is_empty(), "the viewer does nothing for it: {:?}", o.requests);
    let said = |what: &str| o.console.iter().any(|l| l.contains("opening scripts") && l.contains(what));
    assert!(said("may change the pages") && said("Hello") && said("Zoom") && said("Print") && said("LaunchUrl"), "{:?}", o.console);
    // The form alone: the value it set is there, and what it defined is there for a button.
    assert_eq!(s.get(id).unwrap().form.iter().find(|f| f.name == "Name").map(|f| f.value.clone()), Some(vec!["set".to_string()]));
    assert_eq!(s.run_javascript(id, "seven()", None).unwrap().result.as_deref(), Some("7"));
    // Asked for, the page is shown, and the realm's second script has no document scripts in it.
    let o = s.run_javascript(id, "getTemplate('More').hidden = false; this.zoom = 150;", None).unwrap();
    assert_eq!(pages(&s, id), 2);
    assert_eq!(o.requests, [pdfcraft_engine::js::Request::Zoom(150.0)]);

    // With automatic scripts on they run on opening, with what an opening script may have: the
    // message, the zoom, the form. No page, no printing, no web page.
    let mut s = Session::new();
    s.set_automatic_scripts(true);
    let id = s.open("self.pdf", None, Arc::new(self_starting()), None).expect("opens");
    let out = s.take_js_output(id);
    assert_eq!(pages(&s, id), 1);
    assert_eq!(out.alerts.iter().map(|a| a.text.as_str()).collect::<Vec<_>>(), ["Hello"]);
    assert_eq!(out.requests, [pdfcraft_engine::js::Request::Zoom(200.0)]);
}

/// Three pages, the first turned and cropped: the first named `Alpha`, the second `Cover`,
/// `Front` and (in UTF-16) `Title`. Hidden: `More` and `Less`, one page without any box, and
/// `Own`, a page with its own media and crop box. `Twice` names the third page in both lists,
/// `Taken` a hidden page in one and the first page in the other, and `Taking` the same hidden page.
fn aliases() -> Vec<u8> {
    pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /Names << /Pages 6 0 R /Templates 7 0 R >> >>",
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 /MediaBox [0 0 200 300] >>",
        "<< /Type /Page /Parent 2 0 R /Rotate 90 /CropBox [10 10 110 210] >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 500] >>",
        "<< /Names [(Alpha) 3 0 R (Cover) 4 0 R (Front) 4 0 R (Taken) 3 0 R <FEFF005400690074006C0065> 4 0 R (Twice) 5 0 R] >>",
        "<< /Names [(Less) 8 0 R (More) 8 0 R (Own) 9 0 R (Taken) 10 0 R (Taking) 10 0 R (Twice) 5 0 R] >>",
        "<< /Type /Template >>",
        "<< /Type /Template /MediaBox [0 0 50 60] /CropBox [5 5 70 40] >>",
        "<< /Type /Template /MediaBox [0 0 80 90] >>",
    ])
}

/// What a script reads of the pages and templates after it asked for changes is what the
/// document has once they are made: for a page under each of its names, for pages that move
/// through others' requests, and for what the document leaves as it is. It used to change only
/// the one name that was asked for.
#[test]
fn what_a_script_reads_after_its_requests_is_what_the_document_then_has() {
    let see = "var w = []; for (var i = 0; i < numPages; i++) w.push(getPageBox('Media', i) + '/' + getPageBox('Crop', i)); \
        var h = []; ['Alpha', 'Cover', 'Front', 'Title', 'More', 'Less', 'Own', 'Taken', 'Taking', 'Twice'].forEach(function (n) { \
        var t = getTemplate(n); h.push(n + '=' + (t === null ? null : t.hidden)); }); \
        console.println(numPages + ' | ' + w.join(' ') + ' | ' + h.join(' '));";
    let hide = |name: &str| format!("getTemplate('{name}').hidden = true;");
    let show = |name: &str| format!("getTemplate('{name}').hidden = false;");
    let spawn = |name: &str, at: usize| format!("getTemplate('{name}').spawn({at}, true, false);");
    let runs: Vec<Vec<String>> = vec![
        vec![hide("Cover")],
        vec![hide("Front")],
        vec![hide("Title"), hide("Cover")],
        // Hidden by one name and shown again by another: last, and not turned or cropped.
        vec![hide("Cover"), show("Title")],
        vec![hide("Cover"), show("Front"), hide("Title")],
        vec![show("More")],
        vec![show("Less"), hide("More"), show("More")],
        // A page without a box takes the first page's as it is then.
        vec![spawn("Own", 0), show("More"), spawn("Less", 0)],
        vec![hide("Twice"), show("Twice")],
        vec![hide("Twice"), hide("Cover"), spawn("Front", 1), spawn("Twice", 9)],
        // Where the pages stand follows the copies and the pages that left before them.
        vec![spawn("More", 0), hide("Cover"), spawn("Own", 1), show("Own"), hide("Own")],
        // Refused alone by nothing: shown already, hidden already.
        vec![show("Cover"), hide("More")],
    ];
    for steps in runs {
        let mut s = Session::new();
        let id = s.open("aliases.pdf", None, Arc::new(aliases()), None).expect("opens");
        let steps = steps.concat();
        let o = s.run_javascript(id, &format!("{steps} {see}"), None).unwrap_or_else(|e| panic!("{steps}: {e}"));
        assert_eq!(o.error, None, "{steps}");
        let after = s.run_javascript(id, see, None).unwrap();
        assert_eq!(o.console, after.console, "{steps}");
    }
    // A name of the page that the other list has for another page: the document refuses it.
    let mut s = Session::new();
    let id = s.open("aliases.pdf", None, Arc::new(aliases()), None).expect("opens");
    let before = s.run_javascript(id, see, None).unwrap().console;
    for refused in [hide("Alpha"), show("Taking")] {
        let said = s.run_javascript(id, &refused, None);
        assert!(said.is_err_and(|e| e.to_string().contains("Taken")), "{refused}");
        assert_eq!(s.run_javascript(id, see, None).unwrap().console, before, "{refused}");
    }
}
