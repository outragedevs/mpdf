//! Tool arguments mPDF removed with their features (why/removed-features.md). A call that asks
//! for one is refused by name before anything runs, rather than run without it; an argument
//! that asks for what mPDF still does anyway is accepted and left out.

use serde_json::{Map, Value};

use crate::ToolError;

/// A removed argument of a tool: its name, the values that still mean what mPDF does (accepted
/// and left out; empty when no value is), and why it went.
struct Retired {
    tools: &'static [&'static str],
    arg: &'static str,
    still: &'static [&'static str],
    why: &'static str,
}

const OCR_TOOLS: &[&str] = &["ocr_recognize", "ocr_recognize_files", "ocr_words"];

const RETIRED: &[Retired] = &[
    Retired {
        tools: OCR_TOOLS,
        arg: "engine",
        still: &["ocrs"],
        why: "the Tesseract engine was removed from mPDF, and with it Automatic (auto), which used Tesseract to check text the built-in engine read poorly; text is recognized with the built-in engine alone: pass engine \"ocrs\" or leave engine out",
    },
    Retired {
        tools: OCR_TOOLS,
        arg: "strategy",
        still: &[],
        why: "combining OCR engines was removed from mPDF with the Tesseract engine; leave strategy out",
    },
    Retired {
        tools: &["doc_print"],
        arg: "color_management",
        still: &["printer"],
        why: "app-managed print colour was removed from mPDF; the printer manages colour, so leave color_management out",
    },
    Retired {
        tools: &["doc_print"],
        arg: "color_profile",
        still: &[],
        why: "app-managed print colour was removed from mPDF; leave color_profile out",
    },
    Retired {
        tools: &["doc_print"],
        arg: "rendering_intent",
        still: &[],
        why: "app-managed print colour was removed from mPDF; leave rendering_intent out",
    },
    Retired {
        tools: &["doc_print"],
        arg: "black_point_compensation",
        still: &[],
        why: "app-managed print colour was removed from mPDF; leave black_point_compensation out",
    },
    Retired {
        tools: &["doc_print"],
        arg: "driver_color_off",
        still: &[],
        why: "app-managed print colour was removed from mPDF; leave driver_color_off out",
    },
    Retired { tools: &["doc_export_office"], arg: "html_mode", still: &[], why: "export to HTML was removed from mPDF; leave html_mode out" },
];

/// Refuse a removed argument of `tool` in `args`, naming it; remove the ones whose value asks
/// for what mPDF still does. `true` when something was removed.
pub(crate) fn check(tool: &str, args: &mut Map<String, Value>) -> Result<bool, ToolError> {
    let mut removed = false;
    for r in RETIRED.iter().filter(|r| r.tools.contains(&tool)) {
        let Some(value) = args.get(r.arg) else { continue };
        // Read as the tools read it before the removal: spaces around it trimmed, any case
        // (" OCRS ").
        if value.as_str().is_some_and(|v| r.still.iter().any(|s| v.trim().eq_ignore_ascii_case(s))) {
            args.remove(r.arg);
            removed = true;
            continue;
        }
        return Err(ToolError::InvalidArgs(format!("{tool}: {} {value} is not available: {}", r.arg, r.why)));
    }
    Ok(removed)
}

/// [`check`] for a direct call: `args` without the removed arguments that were accepted, or
/// `None` when it has none to leave out (so a call isn't copied for nothing).
pub(crate) fn cleaned(tool: &str, args: &Value) -> Result<Option<Value>, ToolError> {
    let Some(object) = args.as_object().filter(|_| RETIRED.iter().any(|r| r.tools.contains(&tool))) else { return Ok(None) };
    let mut object = object.clone();
    Ok(check(tool, &mut object)?.then_some(Value::Object(object)))
}

#[cfg(test)]
mod tests {
    use super::check;
    use serde_json::json;

    /// The built-in engine's own values pass and are left out; anything else of a removed
    /// argument is refused; other tools and arguments are untouched.
    #[test]
    fn removed_arguments_are_refused_unless_they_ask_for_what_stays() {
        for engine in ["ocrs", "OCRS", "Ocrs", " OCRS ", "\tocrs\n"] {
            let mut args = json!({"doc": 1, "engine": engine}).as_object().cloned().unwrap_or_default();
            assert!(matches!(check("ocr_recognize", &mut args), Ok(true)));
            assert!(!args.contains_key("engine"));
        }
        // Automatic used Tesseract as a checker: refused, saying so.
        let mut args = json!({"engine": " Auto "}).as_object().cloned().unwrap_or_default();
        assert!(matches!(check("ocr_recognize", &mut args), Err(crate::ToolError::InvalidArgs(m)) if m.contains("Automatic")));
        let mut args = json!({"engine": "tesseract"}).as_object().cloned().unwrap_or_default();
        assert!(check("ocr_recognize_files", &mut args).is_err());
        let mut args = json!({"strategy": "primary"}).as_object().cloned().unwrap_or_default();
        assert!(check("ocr_words", &mut args).is_err(), "no strategy value is left");
        let mut args = json!({"engine": "tesseract", "doc": 1}).as_object().cloned().unwrap_or_default();
        assert!(matches!(check("page_render", &mut args), Ok(false)), "another tool's arguments are its own business");
        assert_eq!(args.len(), 2);
    }
}
