//! Tool arguments mPDF removed with their features (why/removed-features.md). A call that asks
//! for one is refused by name before anything runs, rather than run without it; an argument
//! that asks for what mPDF still does anyway is accepted and left out.

use serde_json::{Map, Value};

use crate::ToolError;

/// A test of a call's arguments.
type Condition = fn(&Map<String, Value>) -> bool;

/// A removed argument of a tool: its name, the values that still mean what mPDF does (accepted
/// and left out; empty when no value is), and why it went. `still` holds strings as written
/// (compared trimmed, in any case) and `true`/`false` for a boolean.
struct Retired {
    tools: &'static [&'static str],
    arg: &'static str,
    still: &'static [&'static str],
    /// Whether the call's other arguments let a `still` value pass (`None`: always).
    when: Option<Condition>,
    why: &'static str,
}

/// An export that still exists: `html_mode` was ignored for Word and RTF files.
fn not_html(args: &Map<String, Value>) -> bool {
    let path = args.get("path").and_then(Value::as_str).unwrap_or_default();
    let ext = std::path::Path::new(path.trim()).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    !matches!(ext.as_str(), "html" | "htm" | "xhtml")
}

const OCR_TOOLS: &[&str] = &["ocr_recognize", "ocr_recognize_files", "ocr_words"];

const RETIRED: &[Retired] = &[
    Retired {
        tools: OCR_TOOLS,
        arg: "engine",
        still: &["ocrs"],
        when: None,
        why: "the Tesseract engine was removed from mPDF, and with it Automatic (auto), which used Tesseract to check text the built-in engine read poorly; text is recognized with the built-in engine alone: pass engine \"ocrs\" or leave engine out",
    },
    Retired {
        tools: OCR_TOOLS,
        arg: "strategy",
        // The first engine alone, the default with the built-in engine.
        still: &["primary"],
        when: None,
        why: "combining OCR engines was removed from mPDF with the Tesseract engine; pass strategy \"primary\" or leave strategy out",
    },
    Retired {
        tools: &["doc_print"],
        arg: "color_management",
        still: &["printer"],
        when: None,
        why: "app-managed print colour was removed from mPDF; the printer manages colour, so leave color_management out",
    },
    Retired {
        tools: &["doc_print"],
        arg: "color_profile",
        still: &[],
        when: None,
        why: "app-managed print colour was removed from mPDF; leave color_profile out",
    },
    Retired {
        tools: &["doc_print"],
        arg: "rendering_intent",
        // The old default, which applied only to app-managed colour.
        still: &["relative"],
        when: None,
        why: "app-managed print colour was removed from mPDF; leave rendering_intent out",
    },
    Retired {
        tools: &["doc_print"],
        arg: "black_point_compensation",
        // The old default, which applied only to app-managed colour.
        still: &["true"],
        when: None,
        why: "app-managed print colour was removed from mPDF; leave black_point_compensation out",
    },
    Retired {
        tools: &["doc_print"],
        arg: "driver_color_off",
        // Unset meant false; it mattered only with app-managed colour.
        still: &["false"],
        when: None,
        why: "app-managed print colour was removed from mPDF; leave driver_color_off out",
    },
    Retired {
        tools: &["doc_export_office"],
        arg: "html_mode",
        // The old default, which Word and RTF exports ignored.
        still: &["rich"],
        when: Some(not_html),
        why: "export to HTML was removed from mPDF; export to a .docx or .rtf file, with html_mode \"rich\" or left out",
    },
];

/// Refuse a removed argument of `tool` in `args`, naming it; remove the ones whose value asks
/// for what mPDF still does. `true` when something was removed.
pub(crate) fn check(tool: &str, args: &mut Map<String, Value>) -> Result<bool, ToolError> {
    let mut removed = false;
    for r in RETIRED.iter().filter(|r| r.tools.contains(&tool)) {
        let Some(value) = args.get(r.arg) else { continue };
        // Read as the tools read it before the removal: spaces around it trimmed, any case
        // (" OCRS "); a boolean as `true` or `false`.
        let text = match value {
            Value::String(v) => Some(v.trim()),
            Value::Bool(true) => Some("true"),
            Value::Bool(false) => Some("false"),
            _ => None,
        };
        if text.is_some_and(|v| r.still.iter().any(|s| v.eq_ignore_ascii_case(s))) && r.when.is_none_or(|when| when(args)) {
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
        let mut args = json!({"strategy": "confidence"}).as_object().cloned().unwrap_or_default();
        assert!(check("ocr_words", &mut args).is_err(), "combining is refused");
        let mut args = json!({"strategy": "rover"}).as_object().cloned().unwrap_or_default();
        assert!(check("ocr_words", &mut args).is_err(), "combining is refused");
        let mut args = json!({"strategy": " Primary "}).as_object().cloned().unwrap_or_default();
        assert!(matches!(check("ocr_words", &mut args), Ok(true)), "the first engine alone is what mPDF does");
        let mut args = json!({"engine": "tesseract", "doc": 1}).as_object().cloned().unwrap_or_default();
        assert!(matches!(check("page_render", &mut args), Ok(false)), "another tool's arguments are its own business");
        assert_eq!(args.len(), 2);
    }

    /// The old defaults of removed arguments still mean what mPDF does: accepted and left out,
    /// written any way the tools read them; every other value is refused.
    #[test]
    fn old_defaults_of_removed_arguments_are_accepted() {
        for (tool, args, accepted) in [
            ("doc_export_office", json!({"path": "out.docx", "html_mode": "rich"}), true),
            ("doc_export_office", json!({"path": "out.RTF", "html_mode": " RICH "}), true),
            ("doc_export_office", json!({"path": "out.docx", "html_mode": "simple"}), false),
            ("doc_export_office", json!({"path": "out.html", "html_mode": "rich"}), false),
            ("doc_export_office", json!({"path": "out.HTM", "html_mode": "rich"}), false),
            ("doc_print", json!({"rendering_intent": "Relative"}), true),
            ("doc_print", json!({"rendering_intent": "perceptual"}), false),
            ("doc_print", json!({"black_point_compensation": true}), true),
            ("doc_print", json!({"black_point_compensation": false}), false),
            ("doc_print", json!({"driver_color_off": false}), true),
            ("doc_print", json!({"driver_color_off": true}), false),
            ("doc_print", json!({"color_management": " Printer "}), true),
            ("doc_print", json!({"color_management": "app"}), false),
            ("doc_print", json!({"color_profile": "sRGB"}), false),
        ] {
            let mut map = args.as_object().cloned().unwrap_or_default();
            let result = check(tool, &mut map);
            assert_eq!(result.is_ok(), accepted, "{tool} {args}: {result:?}");
            if accepted {
                assert!(map.keys().all(|k| k == "path"), "{tool} {args}: left out, {map:?}");
            }
        }
    }
}
