//! Tools and tool arguments mPDF removed with their features (why/removed-features.md). A call
//! to a removed tool, or one that asks for a removed argument, is refused by name before anything
//! runs, rather than run without it or called unknown; an argument that asks for what mPDF still
//! does anyway is accepted and left out.

use serde_json::{Map, Value};

use crate::ToolError;

/// A test of a call's arguments.
type Condition = fn(&Map<String, Value>) -> bool;

/// A removed argument of a tool: its name, the values that still mean what mPDF does (accepted
/// and left out; empty when no value is), and why it went. `still` is exactly the string values
/// the tool's parser before the removal read as what mPDF still does, compared as that parser
/// compared them (`exact`, or trimmed in any case); any other value or JSON type is refused.
struct Retired {
    tools: &'static [&'static str],
    arg: &'static str,
    still: &'static [&'static str],
    /// The old parser compared the value as written, not trimmed and lowercased.
    exact: bool,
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

const OCR_TOOLS: &[&str] = &["ocr_recognize", "ocr_recognize_files"];

const RETIRED: &[Retired] = &[
    Retired {
        tools: OCR_TOOLS,
        arg: "engine",
        still: &["ocrs"],
        exact: false,
        when: None,
        why: "the Tesseract engine was removed from mPDF, and with it Automatic (auto), which used Tesseract to check text the built-in engine read poorly; text is recognized with the built-in engine alone: pass engine \"ocrs\" or leave engine out",
    },
    Retired {
        tools: OCR_TOOLS,
        arg: "strategy",
        // The first engine alone, the default with the built-in engine, under each name the old
        // parser took for it (trimmed, any case).
        still: &["primary", "primary-only", "primary_only"],
        exact: false,
        when: None,
        why: "combining OCR engines was removed from mPDF with the Tesseract engine; pass strategy \"primary\" or leave strategy out",
    },
    Retired {
        tools: &["doc_print"],
        arg: "color_management",
        // The old parser matched "printer" as written.
        still: &["printer"],
        exact: true,
        when: None,
        why: "app-managed print colour was removed from mPDF; the printer manages colour, so leave color_management out",
    },
    Retired {
        tools: &["doc_print"],
        arg: "color_profile",
        still: &[],
        exact: false,
        when: None,
        why: "app-managed print colour was removed from mPDF; leave color_profile out",
    },
    Retired {
        tools: &["doc_print"],
        arg: "rendering_intent",
        // Refused with the printer managing colour already ("needs color_management app").
        still: &[],
        exact: false,
        when: None,
        why: "app-managed print colour was removed from mPDF; leave rendering_intent out",
    },
    Retired {
        tools: &["doc_print"],
        arg: "black_point_compensation",
        // Refused with the printer managing colour already ("needs color_management app").
        still: &[],
        exact: false,
        when: None,
        why: "app-managed print colour was removed from mPDF; leave black_point_compensation out",
    },
    Retired {
        tools: &["doc_print"],
        arg: "driver_color_off",
        // Refused with the printer managing colour already ("needs color_management app").
        still: &[],
        exact: false,
        when: None,
        why: "app-managed print colour was removed from mPDF; leave driver_color_off out",
    },
    Retired {
        tools: &["doc_export_office"],
        arg: "html_mode",
        // The old default, which Word and RTF exports ignored; matched as written.
        still: &["rich"],
        exact: true,
        when: Some(not_html),
        why: "export to HTML was removed from mPDF; export to a .docx or .rtf file, with html_mode \"rich\" or left out",
    },
];

/// Tools mPDF removed, by name, with why and what to use instead.
const REMOVED_TOOLS: &[(&str, &str)] = &[
    ("doc_bates_multi", "Bates numbering was removed from mPDF; doc_header_footer adds page numbers such as <<1>> or <<Page 1 of n>>"),
    ("ocr_words", OCR_REVIEW_REMOVED),
    ("ocr_review_apply", OCR_REVIEW_REMOVED),
    ("ocr_dictionary", OCR_REVIEW_REMOVED),
    ("doc_audit_space", "the space audit was removed from mPDF with the PDF Optimizer window; doc_optimize and doc_batch still optimize"),
];

/// Why the OCR review tools are gone.
const OCR_REVIEW_REMOVED: &str =
    "reviewing and correcting recognized words (OCR Verify) was removed from mPDF; ocr_recognize recognizes text, searchable or editable (out)";

/// Why `tool` is gone, if mPDF removed it.
pub(crate) fn removed_tool(tool: &str) -> Option<&'static str> {
    REMOVED_TOOLS.iter().find(|(name, _)| *name == tool).map(|(_, why)| *why)
}

/// The error for a tool name no tool has: the removal named for one mPDF removed, else unknown.
pub(crate) fn unknown_tool(tool: &str) -> ToolError {
    match removed_tool(tool) {
        Some(why) => ToolError::Failed(format!("{tool} is not available: {why}")),
        None => ToolError::UnknownTool(tool.into()),
    }
}

/// Refuse a removed argument of `tool` in `args`, naming it; remove the ones whose value asks
/// for what mPDF still does. `true` when something was removed.
pub(crate) fn check(tool: &str, args: &mut Map<String, Value>) -> Result<bool, ToolError> {
    let mut removed = false;
    for r in RETIRED.iter().filter(|r| r.tools.contains(&tool)) {
        let Some(value) = args.get(r.arg) else { continue };
        // `null` is no value: the tools read it as left out (`Args::get`), so it is dropped.
        if value.is_null() {
            args.remove(r.arg);
            removed = true;
            continue;
        }
        // Read as the tool read it before the removal: as written, or trimmed in any case
        // (" OCRS "). Only a string can pass: the old parsers took no other type.
        let still = value.as_str().is_some_and(|v| r.still.iter().any(|s| if r.exact { v == *s } else { v.trim().eq_ignore_ascii_case(s) }));
        if still && r.when.is_none_or(|when| when(args)) {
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

    /// A removed tool is refused naming its removal; any other unknown name stays unknown.
    #[test]
    fn removed_tools_are_named_as_removed() {
        for (tool, _) in super::REMOVED_TOOLS {
            assert!(crate::tools::find(tool).is_none(), "{tool} is removed, so no tool has its name");
            assert!(matches!(super::unknown_tool(tool), crate::ToolError::Failed(m) if m.contains("removed from mPDF")), "{tool}");
        }
        assert!(matches!(super::unknown_tool("nope"), crate::ToolError::UnknownTool(t) if t == "nope"));
    }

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
        assert!(check("ocr_recognize_files", &mut args).is_err(), "combining is refused");
        let mut args = json!({"strategy": "rover"}).as_object().cloned().unwrap_or_default();
        assert!(check("ocr_recognize_files", &mut args).is_err(), "combining is refused");
        let mut args = json!({"strategy": " Primary "}).as_object().cloned().unwrap_or_default();
        assert!(matches!(check("ocr_recognize_files", &mut args), Ok(true)), "the first engine alone is what mPDF does");
        let mut args = json!({"engine": "tesseract", "doc": 1}).as_object().cloned().unwrap_or_default();
        assert!(matches!(check("page_render", &mut args), Ok(false)), "another tool's arguments are its own business");
        assert_eq!(args.len(), 2);
    }

    /// Exactly the values the parsers before the removals read as what mPDF still does are
    /// accepted and left out, compared as those parsers compared them (OCR: trimmed, any case;
    /// colour management and the HTML mode: as written); every other value or JSON type is
    /// refused, including the print-colour options the old parser refused without app colour.
    #[test]
    fn the_old_parsers_accepted_values_are_accepted_and_nothing_else() {
        for (tool, args, accepted) in [
            ("ocr_recognize", json!({"engine": "ocrs"}), true),
            ("ocr_recognize", json!({"engine": " OcRs\t"}), true),
            ("ocr_recognize", json!({"engine": "automatic"}), false),
            ("ocr_recognize", json!({"engine": "ensemble"}), false),
            ("ocr_recognize", json!({"engine": true}), false),
            ("ocr_recognize_files", json!({"strategy": "primary"}), true),
            ("ocr_recognize_files", json!({"strategy": " Primary-Only "}), true),
            ("ocr_recognize_files", json!({"strategy": "PRIMARY_ONLY"}), true),
            ("ocr_recognize_files", json!({"strategy": "primary only"}), false),
            ("ocr_recognize_files", json!({"strategy": "confidence-weighted"}), false),
            ("ocr_recognize_files", json!({"strategy": "vote"}), false),
            ("ocr_recognize_files", json!({"strategy": 1}), false),
            ("doc_print", json!({"color_management": "printer"}), true),
            ("doc_print", json!({"color_management": " printer"}), false),
            ("doc_print", json!({"color_management": "Printer"}), false),
            ("doc_print", json!({"color_management": "app"}), false),
            ("doc_print", json!({"color_profile": "sRGB"}), false),
            ("doc_print", json!({"rendering_intent": "relative"}), false),
            ("doc_print", json!({"black_point_compensation": true}), false),
            ("doc_print", json!({"black_point_compensation": "true"}), false),
            ("doc_print", json!({"driver_color_off": false}), false),
            ("doc_print", json!({"driver_color_off": "false"}), false),
            ("doc_export_office", json!({"path": "out.docx", "html_mode": "rich"}), true),
            ("doc_export_office", json!({"path": "out.RTF", "html_mode": "rich"}), true),
            ("doc_export_office", json!({"path": "out.docx", "html_mode": " rich"}), false),
            ("doc_export_office", json!({"path": "out.docx", "html_mode": "Rich"}), false),
            ("doc_export_office", json!({"path": "out.docx", "html_mode": "simple"}), false),
            ("doc_export_office", json!({"path": "out.html", "html_mode": "rich"}), false),
            ("doc_export_office", json!({"path": "out.HTM", "html_mode": "rich"}), false),
            // `null` is left out, as every tool reads it.
            ("ocr_recognize", json!({"engine": null}), true),
            ("ocr_recognize_files", json!({"strategy": null}), true),
            ("doc_print", json!({"color_management": null, "color_profile": null}), true),
            ("doc_print", json!({"rendering_intent": null, "black_point_compensation": null, "driver_color_off": null}), true),
            ("doc_export_office", json!({"path": "out.html", "html_mode": null}), true),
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
