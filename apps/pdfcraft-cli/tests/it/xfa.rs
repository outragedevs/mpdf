//! CLI page commands read a dynamic XFA form as the app does: mPDF does not support XFA forms,
//! so the file's own placeholder page is what `info`, `text` and `render` see, and `info` says why.

use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_mpdf-cli");

fn fixture(test: &str) -> PathBuf {
    fixture_with(test, "")
}

/// The two-page form, with `event` inside its `name` field.
fn fixture_with(test: &str, event: &str) -> PathBuf {
    let xdp = r#"<xdp:xdp xmlns:xdp="http://ns.adobe.com/xdp/">
<template xmlns="http://www.xfa.org/schema/xfa-template/3.3/">
<subform name="form" layout="tb">
 <pageSet><pageArea name="page"><occur max="-1"/>
  <contentArea x="20pt" y="20pt" w="160pt" h="260pt"/>
  <medium short="200pt" long="300pt"/>
 </pageArea></pageSet>
 <draw w="160pt" h="20pt"><value><text>First XFA page</text></value></draw>
 <field name="name" w="160pt" h="20pt"><ui><textEdit/></ui><value><text>Ada</text></value>{event}</field>
 <subform name="last" layout="tb"><breakBefore targetType="pageArea"/>
  <draw w="160pt" h="20pt"><value><text>Second XFA page</text></value></draw>
 </subform>
</subform></template></xdp:xdp>"#
        .replace("{event}", event);
    // One placeholder page, as such files carry for viewers without XFA.
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R /NeedsRendering true /AcroForm << /XFA 5 0 R /Fields [] >> >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>".into(),
        "<< /Length 44 >>\nstream\nBT /F1 12 Tf 72 700 Td (Please wait...) Tj ET\nendstream".into(),
        format!("<< /Length {} >>\nstream\n{xdp}\nendstream", xdp.len()),
    ];
    pdf_file(test, &objects)
}

/// A PDF of `objects` (numbered from 1, the first the catalog) in a folder of its own for `test`.
fn pdf_file(test: &str, objects: &[String]) -> PathBuf {
    let mut bytes = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", i + 1).as_bytes());
    }
    let xref = bytes.len();
    bytes.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for offset in offsets {
        bytes.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    bytes.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());
    let dir = std::env::temp_dir().join(format!("mpdf-cli-xfa-{test}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("form.pdf");
    std::fs::write(&path, bytes).unwrap();
    path
}

fn success(output: &Output) {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

/// `info` reports the file's own placeholder page and says that the XFA form is not supported,
/// leaving the input as it was.
#[test]
fn info_says_a_dynamic_xfa_form_is_not_supported() {
    let path = fixture("info");
    let original = std::fs::read(&path).unwrap();
    let output = Command::new(BIN).arg("info").arg(&path).output().unwrap();
    success(&output);
    let info: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(info["xfa"], "placeholder");
    assert_eq!(info["pages"], 1, "the placeholder page, not a layout: {info}");
    assert_eq!(info["fields"], 0);
    assert_eq!(info["file_size"], original.len());
    let warnings = info["warnings"].as_array().unwrap();
    assert!(warnings.iter().any(|w| w.as_str().is_some_and(|w| w.contains("mPDF does not support XFA forms"))), "{warnings:?}");
    assert_eq!(std::fs::read(path).unwrap(), original, "inspection must not write to the input");
}

/// `info` calls a static form whose pages alone are the form (no AcroForm field, Designer's
/// `dynamicRender` forbidden) static, and says nothing of a dynamic form or a placeholder page.
#[test]
fn info_calls_a_static_form_without_fields_static() {
    let config = r#"<config xmlns="http://www.xfa.org/schema/xci/3.0/"><acrobat><acrobat7><dynamicRender>forbidden</dynamicRender></acrobat7></acrobat></config>"#;
    let page = "BT /F1 12 Tf 72 700 Td (Name:) Tj ET";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /XFA [(config) 5 0 R] /Fields [] >> >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>".into(),
        format!("<< /Length {} >>\nstream\n{page}\nendstream", page.len()),
        format!("<< /Length {} >>\nstream\n{config}\nendstream", config.len()),
    ];
    let path = pdf_file("static", &objects);
    let output = Command::new(BIN).arg("info").arg(&path).output().unwrap();
    success(&output);
    let info: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(info["xfa"], "static", "{info}");
    let warnings = info["warnings"].to_string();
    assert!(warnings.contains("This form also holds XFA data"), "{warnings}");
    assert!(!warnings.contains("dynamic XFA form") && !warnings.contains("placeholder page"), "{warnings}");
}

/// `info` inspects an untrusted file: a form's initialize script does not run, and nothing is
/// said about scripts having changed it.
#[test]
fn info_runs_none_of_the_forms_scripts() {
    let script = r#"<event activity="initialize"><script contentType="application/x-javascript">this.rawValue = "Changed";</script></event>"#;
    let path = fixture_with("info-script", script);
    let output = Command::new(BIN).arg("info").arg(&path).output().unwrap();
    success(&output);
    let info: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let warnings = info["warnings"].as_array().unwrap();
    assert!(!warnings.iter().any(|w| w.as_str().is_some_and(|w| w.contains("scripts changed it"))), "{warnings:?}");
    assert_eq!(info["repairs"], serde_json::json!([]), "{info}");
}

/// `text` reads the placeholder page: the template's pages are never laid out.
#[test]
fn text_reads_the_placeholder_page() {
    let path = fixture("text");
    let output = Command::new(BIN).arg("text").arg(&path).output().unwrap();
    success(&output);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Please wait") && !text.contains("XFA page"), "{text:?}");
}

/// `render` draws the placeholder page, and asking for a page of the template's is refused.
#[test]
fn render_draws_the_placeholder_page_only() {
    let path = fixture("render");
    let original = std::fs::read(&path).unwrap();
    let out = path.with_extension("pam");
    let output = Command::new(BIN).arg("render").arg(&path).args(["--page", "1", "--dpi", "72", "--out"]).arg(&out).output().unwrap();
    success(&output);
    assert!(std::fs::read(&out).unwrap().starts_with(b"P7\nWIDTH 612\nHEIGHT 792\n"));
    let output = Command::new(BIN).arg("render").arg(&path).args(["--page", "2", "--dpi", "72", "--out"]).arg(&out).output().unwrap();
    assert!(!output.status.success(), "there is no second page");
    assert_eq!(std::fs::read(path).unwrap(), original);
}
