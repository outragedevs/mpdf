//! What the desktop says about a document's XFA form, in the interface's language: the engine
//! gives its notes typed ([`XfaNote`], [`XfaEdit`]) and they are put into words here. Text the
//! document itself supplies (packet names, what an earlier layout recorded it left out) is passed
//! on as it is.

use pdfcraft_engine::{KeptWhy, XfaEdit, XfaForm, XfaNote, XfaStep};

/// The notice that mPDF does not support an XFA form of kind `form`.
pub(crate) fn notice(form: XfaForm) -> &'static str {
    match form {
        XfaForm::Placeholder => tl!("This is a dynamic XFA form. mPDF does not support XFA forms, so what you see is the file's placeholder page."),
        XfaForm::Dynamic => tl!(
            "This is a dynamic XFA form. mPDF does not support XFA forms, so what you see is the file's fallback form: pages and fields only its XFA template holds are missing."
        ),
        XfaForm::Static => tl!(
            "This form also holds XFA data, which mPDF does not support. Its fields work as an ordinary form; other viewers may show the XFA data instead of what you fill in."
        ),
    }
}

/// What an earlier layout of the form recorded it left out (`list`, as the file has it).
pub(crate) fn layout_left_out(list: &str) -> String {
    crate::i18n::fmt(tl!("An earlier layout of this form left out: {list}"), &[("list", list)])
}

/// One of the document's XFA notes (Document Properties).
pub(crate) fn note(n: &XfaNote) -> String {
    match n {
        XfaNote::Notice(form) => notice(*form).to_string(),
        XfaNote::LayoutLeftOut(w) => layout_left_out(w),
        XfaNote::Edit(e) => edit(e),
    }
}

/// What one action step did to a file's XFA form: the step's name, then the note.
pub(crate) fn step(s: &XfaStep) -> String {
    format!("{}: {}", tl!(s.step), edit(&s.note))
}

/// What an edit did to the document's XFA form.
pub(crate) fn edit(e: &XfaEdit) -> String {
    let n = |v: &usize| v.to_string();
    match e {
        XfaEdit::TakenOut { packets, more } if packets.is_empty() && *more == 0 => {
            tl!("The XFA was taken out of the form: its packets are gone from the saved file").to_string()
        }
        XfaEdit::TakenOut { packets, more } => {
            let mut names = packets.join(", ");
            if *more > 0 {
                names = crate::i18n::fmt(tl!("{names} and {n} more"), &[("names", &names), ("n", &n(more))]);
            }
            crate::i18n::fmt(tl!("The XFA was taken out of the form: its {names} packet(s) are gone from the saved file"), &[("names", &names)])
        }
        XfaEdit::DataGone => tl!("The form's XFA data is gone with them: any values in it that differed from the visible fields are lost").to_string(),
        XfaEdit::ScriptButtons { buttons, images } => crate::i18n::fmt(
            tl!("{buttons} button(s) that ran XFA scripts and {images} image field(s) do nothing now"),
            &[("buttons", &n(buttons)), ("images", &n(images))],
        ),
        XfaEdit::KeptAsLaidOut(w) => crate::i18n::fmt(tl!("Kept as laid out: {item}"), &[("item", w)]),
        XfaEdit::UsageRights => tl!("Adobe Reader extended features were removed (changing the form voids them)").to_string(),
        XfaEdit::RedactionTookOut => tl!(
            "Applying redactions took the XFA out of the form: its packets and the form's XFA data are gone, and any values in that data that differed from the visible fields are lost"
        )
        .to_string(),
        XfaEdit::FormFieldsTookOut => tl!(
            "Removing the form fields took the XFA out of the form: the form's XFA data is gone, and any values in it that differed from the visible fields are lost"
        )
        .to_string(),
        XfaEdit::FlattenSkipped => tl!(
            "skipped: this is an XFA form, and flattening its fields would remove its XFA data and lose any values in it that differ from the visible fields (Flatten form fields on the open document asks first)"
        )
        .to_string(),
        XfaEdit::Kept { own_drawn, fallback_drawn, removed, left, why } => {
            let mut parts = Vec::new();
            if *own_drawn > 0 {
                parts.push(crate::i18n::fmt(tl!("{n} of the form's own field widget(s) were drawn into the pages"), &[("n", &n(own_drawn))]));
            }
            if *fallback_drawn > 0 {
                parts.push(crate::i18n::fmt(tl!("{n} fallback field widget(s) were drawn into the pages"), &[("n", &n(fallback_drawn))]));
            }
            if *removed > 0 {
                parts.push(crate::i18n::fmt(
                    tl!("{n} empty field widget(s) without an appearance were removed, with nothing to draw"),
                    &[("n", &n(removed))],
                ));
            }
            if *left > 0 {
                parts.push(crate::i18n::fmt(
                    tl!("{n} field widget(s) could not be drawn (a value but no usable appearance) and are still fields"),
                    &[("n", &n(left))],
                ));
            }
            if parts.is_empty() {
                parts.push(tl!("no field was flattened").to_string());
            }
            let why = match why {
                KeptWhy::OwnFieldsLeft => tl!("some of the form's own fields are still there, and other viewers show its XFA data for them"),
                KeptWhy::TemplateOnly => {
                    tl!("the fields only its XFA template holds were not baked in, and a viewer that reads XFA still lays them out")
                }
                KeptWhy::NoOwnFields => tl!("the form has no fields of its own in its AcroForm whose flattening could stand in for its XFA"),
                KeptWhy::NoneDrawn => tl!("none of the form's own fields was drawn into the pages"),
            };
            crate::i18n::fmt(tl!("The XFA was kept: {parts}; {why}"), &[("parts", &parts.join("; ")), ("why", why)])
        }
    }
}
