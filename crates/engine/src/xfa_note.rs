//! What the app says about a document's XFA form, typed: the interface renders each note in its
//! own language from the kind and its parameters (`xfa_text` in the desktop app), and the tools
//! and the command line read the English [`Display`](std::fmt::Display) form. Text a document
//! supplies (what an earlier layout recorded it left out, packet names) is a parameter and is
//! never translated.

use crate::XfaForm;

/// One note on a document's XFA form ([`crate::Document::xfa_warnings`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum XfaNote {
    /// The notice that mPDF does not support the form, for its kind.
    Notice(XfaForm),
    /// What an earlier PdfCraft layout recorded it left out, as the file stores it.
    LayoutLeftOut(String),
    /// What the last edit did to the form.
    Edit(XfaEdit),
}

/// What an edit (or an action step) did to a document's XFA form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum XfaEdit {
    /// The XFA was taken out: its named packets (bounded), and how many more there were.
    TakenOut { packets: Vec<String>, more: usize },
    /// The form's XFA data went with the packets, and any value in it that differed from the
    /// visible fields.
    DataGone,
    /// Buttons that ran XFA scripts and image fields an earlier layout made do nothing now.
    ScriptButtons { buttons: usize, images: usize },
    /// What an earlier layout left out is now left out for good (as the file stores it).
    KeptAsLaidOut(String),
    /// Reader usage rights were removed.
    UsageRights,
    /// Applying redactions took the XFA out (its data mirrors the redacted values).
    RedactionTookOut,
    /// Removing the form fields (as hidden information, or sanitizing) took the XFA out.
    FormFieldsTookOut,
    /// A batch's Flatten form fields step left the form alone: nobody was there to confirm the
    /// data loss.
    FlattenSkipped,
    /// Flattening kept the XFA: widgets drawn (the form's own, fallback ones) and left as fields,
    /// and why it stayed.
    Kept { own_drawn: usize, fallback_drawn: usize, left: usize, why: KeptWhy },
}

/// What one action step did to a file's XFA form: the step's label (English, as
/// [`crate::actions::Step::label`] gives it) and the note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XfaStep {
    pub step: &'static str,
    pub note: XfaEdit,
}

impl std::fmt::Display for XfaStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.step, self.note)
    }
}

/// Why flattening kept a form's XFA ([`XfaEdit::Kept`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeptWhy {
    /// Some of the form's own fields are still there.
    OwnFieldsLeft,
    /// The form is dynamic: its template's fields were not baked in.
    TemplateOnly,
    /// The form has no fields of its own whose flattening could stand in for its XFA.
    NoOwnFields,
    /// None of the form's own fields was drawn.
    NoneDrawn,
}

/// How the English of a note on an edit that took the XFA out starts in the document's warnings.
pub(crate) const XFA_REMOVED_PREFIX: &str = "XFA removed: ";

/// How the English of a note on an edit that kept the XFA starts.
pub(crate) const XFA_EDIT_PREFIX: &str = "XFA form, last edit: ";

/// How the English of a stored layout warning starts.
pub(crate) const XFA_LAYOUT_PREFIX: &str = "An earlier layout of this XFA form left out: ";

impl std::fmt::Display for XfaNote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            XfaNote::Notice(form) => f.write_str(crate::xfa_form::xfa_notice(*form)),
            XfaNote::LayoutLeftOut(w) => write!(f, "{XFA_LAYOUT_PREFIX}{w}"),
            XfaNote::Edit(e @ (XfaEdit::Kept { .. } | XfaEdit::FlattenSkipped)) => write!(f, "{XFA_EDIT_PREFIX}{e}"),
            XfaNote::Edit(e) => write!(f, "{XFA_REMOVED_PREFIX}{e}"),
        }
    }
}

impl std::fmt::Display for XfaEdit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            XfaEdit::TakenOut { packets, more } if packets.is_empty() && *more == 0 => {
                f.write_str("The XFA was taken out of the form: its packets are gone from the saved file")
            }
            XfaEdit::TakenOut { packets, more } => {
                let more = if *more > 0 { format!(" and {more} more") } else { String::new() };
                write!(f, "The XFA was taken out of the form: its {}{more} packet(s) are gone from the saved file", packets.join(", "))
            }
            XfaEdit::DataGone => f.write_str(pdfcraft_forms::xfa::XFA_DATA_GONE),
            XfaEdit::ScriptButtons { buttons, images } => write!(f, "{buttons} button(s) that ran XFA scripts and {images} image field(s) do nothing now"),
            XfaEdit::KeptAsLaidOut(w) => write!(f, "Kept as laid out: {w}"),
            XfaEdit::UsageRights => f.write_str("Adobe Reader extended features were removed (changing the form voids them)"),
            XfaEdit::RedactionTookOut => f.write_str(
                "Applying redactions took the XFA out of the form: its packets and the form's XFA data are gone, and any values in that data that differed from the visible fields are lost",
            ),
            XfaEdit::FormFieldsTookOut => f.write_str(
                "Removing the form fields took the XFA out of the form: the form's XFA data is gone, and any values in it that differed from the visible fields are lost",
            ),
            XfaEdit::FlattenSkipped => f.write_str(crate::actions::XFA_FLATTEN_SKIPPED),
            XfaEdit::Kept { own_drawn, fallback_drawn, left, why } => {
                let mut parts = Vec::new();
                if *own_drawn > 0 {
                    parts.push(format!("{own_drawn} of the form's own field widget(s) were drawn into the pages"));
                }
                if *fallback_drawn > 0 {
                    parts.push(format!("{fallback_drawn} fallback field widget(s) were drawn into the pages"));
                }
                if *left > 0 {
                    parts.push(format!("{left} field widget(s) could not be drawn (no usable appearance) and are still fields"));
                }
                if parts.is_empty() {
                    parts.push("no field was flattened".into());
                }
                let why = match why {
                    KeptWhy::OwnFieldsLeft => "some of the form's own fields are still there, and other viewers show its XFA data for them",
                    KeptWhy::TemplateOnly => "the fields only its XFA template holds were not baked in, and a viewer that reads XFA still lays them out",
                    KeptWhy::NoOwnFields => "the form has no fields of its own in its AcroForm whose flattening could stand in for its XFA",
                    KeptWhy::NoneDrawn => "none of the form's own fields was drawn into the pages",
                };
                write!(f, "The XFA was kept: {}; {why}", parts.join("; "))
            }
        }
    }
}

impl XfaEdit {
    /// The notes for what a strip took out.
    pub(crate) fn of_strip(r: &pdfcraft_forms::xfa::Stripped) -> Vec<XfaEdit> {
        let mut out = Vec::new();
        if r.xfa_removed {
            out.push(XfaEdit::TakenOut { packets: r.packets.clone(), more: r.more_packets });
            out.push(XfaEdit::DataGone);
        }
        if r.script_buttons + r.image_fields > 0 {
            out.push(XfaEdit::ScriptButtons { buttons: r.script_buttons, images: r.image_fields });
        }
        out.extend(r.layout_warnings.iter().cloned().map(XfaEdit::KeptAsLaidOut));
        if r.usage_rights {
            out.push(XfaEdit::UsageRights);
        }
        out
    }

    /// Whether the edit took the XFA out (and its data with it).
    pub fn took_xfa_out(&self) -> bool {
        matches!(self, XfaEdit::TakenOut { .. } | XfaEdit::DataGone | XfaEdit::RedactionTookOut | XfaEdit::FormFieldsTookOut)
    }
}
