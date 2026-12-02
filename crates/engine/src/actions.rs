//! Action Wizard: named sequences of steps run over files (Acrobat's guided actions), the
//! built-in actions, and running an action over many files (batch processing).

use std::sync::Arc;

use crate::{DocId, Edit, EditError, Session};

/// One step of an action.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// Scan & OCR ▸ Recognize text (pages without text).
    RecognizeText,
    /// Reduce file size.
    ReduceFileSize,
    /// Remove hidden information (every category).
    RemoveHiddenInformation,
    /// Sanitize document.
    Sanitize,
    FlattenComments,
    FlattenFields,
    /// Add a text watermark (diagonal, 50% opaque).
    AddWatermark(String),
    /// Add a footer with this centre text (tokens such as `<<Page 1 of n>>` work).
    AddFooter(String),
    /// Add a header with this centre text.
    AddHeader(String),
    /// Set the document title.
    SetTitle(String),
    /// Prepare a form: detect fields.
    DetectFormFields,
    /// Run a JavaScript (console context).
    RunJavaScript(String),
}

impl Step {
    /// Every step, with an empty argument where it takes one (for the step picker).
    pub fn all() -> Vec<Step> {
        vec![
            Step::RecognizeText,
            Step::ReduceFileSize,
            Step::RemoveHiddenInformation,
            Step::Sanitize,
            Step::FlattenComments,
            Step::FlattenFields,
            Step::AddWatermark(String::new()),
            Step::AddHeader(String::new()),
            Step::AddFooter(String::new()),
            Step::SetTitle(String::new()),
            Step::DetectFormFields,
            Step::RunJavaScript(String::new()),
        ]
    }

    /// A stable id (agents, saved actions).
    pub fn id(&self) -> &'static str {
        match self {
            Step::RecognizeText => "recognize_text",
            Step::ReduceFileSize => "reduce_file_size",
            Step::RemoveHiddenInformation => "remove_hidden_information",
            Step::Sanitize => "sanitize",
            Step::FlattenComments => "flatten_comments",
            Step::FlattenFields => "flatten_fields",
            Step::AddWatermark(_) => "add_watermark",
            Step::AddHeader(_) => "add_header",
            Step::AddFooter(_) => "add_footer",
            Step::SetTitle(_) => "set_title",
            Step::DetectFormFields => "detect_form_fields",
            Step::RunJavaScript(_) => "run_javascript",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Step::RecognizeText => "Recognize text",
            Step::ReduceFileSize => "Reduce file size",
            Step::RemoveHiddenInformation => "Remove hidden information",
            Step::Sanitize => "Sanitize document",
            Step::FlattenComments => "Flatten comments",
            Step::FlattenFields => "Flatten form fields",
            Step::AddWatermark(_) => "Add watermark",
            Step::AddHeader(_) => "Add header",
            Step::AddFooter(_) => "Add footer",
            Step::SetTitle(_) => "Set document title",
            Step::DetectFormFields => "Detect form fields",
            Step::RunJavaScript(_) => "Run a JavaScript",
        }
    }

    /// The step's text argument, if it takes one.
    pub fn arg(&self) -> Option<&str> {
        match self {
            Step::AddWatermark(s) | Step::AddHeader(s) | Step::AddFooter(s) | Step::SetTitle(s) | Step::RunJavaScript(s) => Some(s),
            _ => None,
        }
    }

    pub fn arg_mut(&mut self) -> Option<&mut String> {
        match self {
            Step::AddWatermark(s) | Step::AddHeader(s) | Step::AddFooter(s) | Step::SetTitle(s) | Step::RunJavaScript(s) => Some(s),
            _ => None,
        }
    }

    /// Build a step from its id and argument.
    pub fn from_id(id: &str, arg: &str) -> Option<Step> {
        let mut s = Step::all().into_iter().find(|s| s.id() == id)?;
        if let Some(a) = s.arg_mut() {
            *a = arg.to_string();
        }
        Some(s)
    }
}

/// A named action.
#[derive(Clone, Debug, PartialEq)]
pub struct Action {
    pub name: String,
    pub description: String,
    pub steps: Vec<Step>,
    /// One of PdfCraft's own actions (can't be edited or deleted).
    pub builtin: bool,
}

/// The built-in actions.
pub fn builtin() -> Vec<Action> {
    let a = |name: &str, description: &str, steps: Vec<Step>| Action { name: name.into(), description: description.into(), steps, builtin: true };
    vec![
        a(
            "Prepare for Distribution",
            "Remove hidden information and flatten comments and form fields, so recipients see only the pages.",
            vec![Step::RemoveHiddenInformation, Step::FlattenComments, Step::FlattenFields],
        ),
        a("Optimize Scanned Documents", "Make scans searchable, then make them smaller.", vec![Step::RecognizeText, Step::ReduceFileSize]),
        a("Add Page Numbers", "Number every page in the footer.", vec![Step::AddFooter("Page <<1>> of <<n>>".into())]),
        a("Mark as Confidential", "A diagonal CONFIDENTIAL watermark on every page.", vec![Step::AddWatermark("CONFIDENTIAL".into())]),
        a("Sanitize Documents", "Remove hidden information, metadata, scripts and embedded content, and rewrite the files.", vec![Step::Sanitize]),
    ]
}

/// What running an action on one file did.
#[derive(Clone, Debug, PartialEq)]
pub struct FileResult {
    pub name: String,
    pub bytes: Arc<Vec<u8>>,
    /// One line per step.
    pub log: Vec<String>,
    /// What the run did to the file's XFA form, one line each as the log has it: a Flatten form
    /// fields step that left it alone ([`XFA_FLATTEN_SKIPPED`]), a step that took it out (its
    /// data with it), a flatten that kept it (fallback fields baked, the template's left).
    pub xfa: Vec<crate::XfaStep>,
}

/// What an action's log says of the images a Reduce File Size step left, if there are any.
fn images_refused_note(images: usize) -> Option<String> {
    (images > 0).then(|| format!("Reduce file size: {images} image(s) stayed as they were, past what one run may decode"))
}

/// What the report says of a Flatten form fields step that left a static XFA form alone.
pub const XFA_FLATTEN_SKIPPED: &str = "skipped: this is an XFA form, and flattening its fields would remove its XFA data and lose any values in it that differ from the visible fields (Flatten form fields on the open document asks first)";

/// Apply one action step to document `id`, adding what it did to `log`; returns the new
/// document when the step replaced it.
fn apply_step(s: &mut Session, id: DocId, step: &Step, log: &mut Vec<String>, xfa: &mut Vec<crate::XfaStep>) -> Result<Option<DocId>, EditError> {
    let pages = s.get(id).map_or(0, |d| d.info.pages.len());
    let all: Vec<usize> = (0..pages).collect();
    let edit = match step {
        Step::RecognizeText => {
            let found = s.recognize_text(id, &[], crate::ocr::OcrSettings::default()).map_err(EditError::Invalid)?;
            log.push(format!("Recognize text: {} words", found.iter().map(|p| p.words.len()).sum::<usize>()));
            return Ok(None);
        }
        Step::ReduceFileSize => {
            let (bytes, report) = s.optimized_bytes(id, &crate::optimize::Settings::default(), &[])?;
            let before = s.get(id).map_or(0, |d| d.bytes.len());
            log.push(format!("Reduce file size: {} → {} bytes", before, bytes.len()));
            log.extend(images_refused_note(report.optimize.images_refused));
            let name = s.get(id).map(|d| d.name.clone()).unwrap_or_default();
            s.close(id);
            let new = s.open(name, None, bytes, None).map_err(|e| EditError::Reopen(e.to_string()))?;
            return Ok(Some(new));
        }
        Step::RemoveHiddenInformation => Edit::RemoveHidden { which: crate::HIDDEN.to_vec() },
        Step::Sanitize => Edit::Sanitize,
        Step::FlattenComments => Edit::Flatten { comments: true, fields: false },
        Step::FlattenFields => {
            // Flattening a static XFA form's fields takes its XFA data out, and with it any value
            // that differs from the visible fields. A batch has no one to ask, so the step skips
            // such a file and says why; Flatten form fields on the open document asks first.
            if s.get(id).and_then(crate::Document::xfa_flatten) == Some(crate::XfaFlatten::TakesXfaOut) {
                let note = crate::XfaStep { step: step.label(), note: crate::XfaEdit::FlattenSkipped };
                log.push(note.to_string());
                xfa.push(note);
                return Ok(None);
            }
            Edit::Flatten { comments: false, fields: true }
        }
        Step::AddWatermark(t) => {
            Edit::AddWatermark { pages: all, settings: crate::Watermark { text: t.clone(), ..Default::default() }, replace: false, file: None }
        }
        Step::AddHeader(t) | Step::AddFooter(t) => {
            let mut settings = crate::HeaderFooter::default();
            settings.text[if matches!(step, Step::AddHeader(_)) { 1 } else { 4 }] = t.clone();
            Edit::AddHeaderFooter { pages: all, settings, replace: false }
        }
        Step::SetTitle(t) => Edit::SetInfo { key: "Title".into(), value: t.clone() },
        Step::DetectFormFields => {
            let n = s.auto_detect_fields(id, &[])?.len();
            log.push(format!("Detect form fields: {n}"));
            return Ok(None);
        }
        Step::RunJavaScript(js) => {
            // A change the document refuses fails the file, as any other step's would (below).
            let o = s.run_javascript_whole(id, js)?;
            log.push(match o.error {
                Some(e) => format!("Run a JavaScript: {e}"),
                None => "Run a JavaScript".into(),
            });
            return Ok(None);
        }
    };
    // A step that finds nothing to do is not a failure. Any other error fails the file, so nothing is
    // published for it: the file would otherwise be passed on without the step it was asked to apply.
    let removes = matches!(step, Step::RemoveHiddenInformation | Step::Sanitize);
    match s.apply(id, edit) {
        Ok(()) => {
            log.push(step.label().to_string());
            // What the step did to an XFA form (taken out with the form fields, or kept with
            // fallback fields baked in) is said in the file's report too.
            let notes = s.get(id).map(|d| {
                d.edit_notices
                    .iter()
                    .filter_map(|n| match n {
                        crate::EditNotice::Xfa(e) => Some(e.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            });
            for note in notes.unwrap_or_default() {
                let note = crate::XfaStep { step: step.label(), note };
                log.push(note.to_string());
                xfa.push(note);
            }
        }
        Err(EditError::Redact(pdfcraft_redact::RedactError::NothingToApply)) if removes => log.push(format!("{}: nothing to remove", step.label())),
        Err(EditError::Redact(pdfcraft_redact::RedactError::NothingToApply)) => log.push(format!("{}: nothing to do", step.label())),
        Err(e) => return Err(e),
    }
    Ok(None)
}

/// Run `action` on one file. `javascript` is the caller's [`Session::javascript`] preference:
/// when off, neither open-time scripts nor "Run a JavaScript" steps run. `progress(step, steps)`
/// is called before each step.
pub fn run_on(
    action: &Action,
    name: &str,
    bytes: Arc<Vec<u8>>,
    javascript: bool,
    mut progress: impl FnMut(usize, usize),
) -> Result<FileResult, String> {
    let mut s = Session::new();
    // Before the open, where the session reads it.
    s.set_javascript(javascript);
    let mut id = s.open(name, None, bytes, None).map_err(|e| e.to_string())?;
    if let Some(why) = s.get(id).and_then(|d| d.read_only_reason.clone()) {
        return Err(why);
    }
    let (mut log, mut xfa) = (Vec::new(), Vec::new());
    for (i, step) in action.steps.iter().enumerate() {
        progress(i, action.steps.len());
        if let Some(new) = apply_step(&mut s, id, step, &mut log, &mut xfa).map_err(|e| format!("{}: {e}", step.label()))? {
            id = new;
        }
    }
    let d = s.get(id).ok_or("the document was lost")?;
    // A signed file keeps its signatures: incremental. Otherwise a clean full rewrite.
    let bytes = if d.is_signed() { s.save_bytes(id) } else { s.save_full_bytes(id) }.map_err(|e| e.to_string())?;
    Ok(FileResult { name: name.to_string(), bytes, log, xfa })
}

#[cfg(test)]
mod tests {
    use super::images_refused_note;

    /// A log line only for images that stayed, saying how many.
    #[test]
    fn the_log_says_when_images_stayed_as_they_were() {
        assert_eq!(images_refused_note(0), None);
        assert!(images_refused_note(1).is_some_and(|note| note.contains("1 image(s)")));
        assert!(images_refused_note(3).is_some_and(|note| note.contains("3 image(s)")));
    }

    /// A Flatten form fields step leaves a static XFA form alone and says why in the file's
    /// report: no one is there to confirm that its XFA data is lost. An ordinary form flattens.
    #[test]
    fn flattening_fields_in_a_batch_skips_a_static_xfa_form_and_says_why() {
        use std::sync::Arc;
        let action = super::Action { name: "Flatten".into(), description: String::new(), steps: vec![super::Step::FlattenFields], builtin: false };
        let xfa = Arc::new(pdfcraft_testkit::xfa::static_form("<form1><page1><name>Ada</name></page1></form1>"));
        let r = super::run_on(&action, "xfa.pdf", xfa, false, |_, _| {}).unwrap();
        assert!(r.xfa.iter().any(|l| l.to_string().contains(super::XFA_FLATTEN_SKIPPED)), "{:?}", r.log);
        let mut s = crate::Session::new();
        let id = s.open("out.pdf", None, r.bytes, None).unwrap();
        assert_eq!(s.get(id).unwrap().xfa_form(), Some(crate::XfaForm::Static), "the XFA is kept");
        assert!(!s.get(id).unwrap().form.is_empty(), "nothing flattened");
        // A dynamic form keeps its XFA anyway: its fallback fields are baked in, and the report says so.
        let dynamic = Arc::new(pdfcraft_testkit::xfa::dynamic_form_with_fallback(""));
        let r = super::run_on(&action, "dynamic.pdf", dynamic, false, |_, _| {}).unwrap();
        assert!(r.log.iter().any(|l| l.contains("The XFA was kept")), "{:?}", r.log);
        assert!(
            r.xfa.iter().any(|l| l.to_string().contains("The XFA was kept"))
                && !r.xfa.iter().any(|l| l.to_string().contains(super::XFA_FLATTEN_SKIPPED)),
            "the template kept is in the file's XFA lines: {:?}",
            r.xfa
        );
        // Sanitizing takes the XFA out with the form fields: the file's result says so.
        let sanitize = super::Action { name: "Sanitize".into(), description: String::new(), steps: vec![super::Step::Sanitize], builtin: false };
        let r = super::run_on(&sanitize, "xfa.pdf", Arc::new(pdfcraft_testkit::xfa::static_form("")), false, |_, _| {}).unwrap();
        assert!(r.xfa.iter().any(|l| l.to_string().contains("took the XFA out")), "{:?}", r.xfa);
        assert!(r.log.iter().any(|l| l.contains("took the XFA out")), "{:?}", r.log);
    }
}
