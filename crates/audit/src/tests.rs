//! Tests build their own tiny PDFs in code (contributor-original fixtures): no binary files,
//! no Adobe material, exact xref offsets computed by the builder below.

use std::sync::Arc;

use pdfcraft_cos::Document;

use crate::{AuditFinding, FindingKind, audit_redactions};

/// Minimal PDF assembler: objects are numbered 1..=n in order.
struct Builder {
    objects: Vec<Vec<u8>>,
}

impl Builder {
    fn new() -> Self {
        Builder { objects: Vec::new() }
    }

    fn add(&mut self, body: &str) -> usize {
        self.objects.push(body.as_bytes().to_vec());
        self.objects.len()
    }

    fn add_stream(&mut self, data: &[u8]) -> usize {
        self.add_stream_with(data, "")
    }

    fn add_stream_with(&mut self, data: &[u8], dict_extra: &str) -> usize {
        let mut body = format!("<< /Length {} {dict_extra} >>\nstream\n", data.len()).into_bytes();
        body.extend_from_slice(data);
        body.extend_from_slice(b"\nendstream");
        self.objects.push(body);
        self.objects.len()
    }

    fn build(self) -> Vec<u8> {
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, obj) in self.objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(obj);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref_at = out.len();
        let n = self.objects.len() + 1;
        out.extend_from_slice(format!("xref\n0 {n}\n").as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(b"trailer\n<< ");
        out.extend_from_slice(format!("/Size {n} /Root 1 0 R").as_bytes());
        out.extend_from_slice(b" >>\nstartxref\n");
        out.extend_from_slice(format!("{xref_at}\n").as_bytes());
        out.extend_from_slice(b"%%EOF\n");
        out
    }
}

const FONT: &str = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";

/// One page with `content` as its stream; `page_extra` is appended inside the page dict.
fn one_page(content: &[u8], page_extra: &str) -> Vec<u8> {
    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    let stream_num = 4;
    b.add(&format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {stream_num} 0 R /Resources << /Font << /F1 5 0 R >> >> {page_extra} >>"
    ));
    b.add_stream(content);
    b.add(FONT);
    b.build()
}

/// One page with two content streams (`/Contents [4 0 R 5 0 R]`).
fn two_streams(s1: &[u8], s2: &[u8]) -> Vec<u8> {
    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents [4 0 R 5 0 R] /Resources << /Font << /F1 6 0 R >> >> >>");
    b.add_stream(s1);
    b.add_stream(s2);
    b.add(FONT);
    b.build()
}

/// One page whose content stream claims `/FlateDecode` but holds garbage: decoding must fail.
fn bad_filter_page() -> Vec<u8> {
    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>");
    b.add_stream_with(b"this is not deflated data", "/Filter /FlateDecode");
    b.add(FONT);
    b.build()
}

fn open(bytes: Vec<u8>) -> Document {
    Document::open(Arc::new(bytes)).expect("test pdf must open")
}

#[test]
fn faux_redaction_is_found() {
    let content = b"BT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\n0 g\n100 688 220 32 re f\n";
    let findings = audit_redactions(&open(one_page(content, ""))).expect("audit must run");
    assert_eq!(findings.len(), 1, "{findings:?}");
    let f = &findings[0];
    assert_eq!(f.page, 0);
    assert_eq!(f.kind, FindingKind::CoveredText);
    assert!(f.covered_text.contains("SECRET"), "covered_text was {:?}", f.covered_text);
}

#[test]
fn identity_matrix_between_rectangle_and_fill_still_covers_text() {
    // A no-op `cm` inside the path must not drop the pending rectangle (#1333).
    for cover in [&b"0 g\n100 688 220 32 re 1 0 0 1 0 0 cm f\n"[..], b"0 g\n1 0 0 1 0 0 cm 100 688 220 32 re f\n"] {
        let mut content = b"BT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\n".to_vec();
        content.extend_from_slice(cover);
        let findings = audit_redactions(&open(one_page(&content, ""))).expect("audit must run");
        assert_eq!(findings.len(), 1, "{:?}: {findings:?}", String::from_utf8_lossy(cover));
        assert_eq!(findings[0].kind, FindingKind::CoveredText);
        assert_eq!(findings[0].rect, [100.0, 688.0, 320.0, 720.0]);
        assert_eq!(findings[0].covered_text, "SECRET DATA 123");
    }
}

#[test]
fn clean_document_has_no_findings() {
    let content = b"BT /F1 24 Tf 100 700 Td (nothing hidden here) Tj ET\n";
    let findings = audit_redactions(&open(one_page(content, ""))).expect("audit must run");
    assert!(findings.is_empty(), "{findings:?}");
}

#[test]
fn black_box_without_text_is_not_a_finding() {
    // A filled rectangle with no text under it is decoration, not a faux redaction.
    let content = b"BT /F1 24 Tf 100 100 Td (far away) Tj ET\n0 g\n400 600 100 40 re f\n";
    let findings = audit_redactions(&open(one_page(content, ""))).expect("audit must run");
    assert!(findings.is_empty(), "{findings:?}");
}

#[test]
fn translucent_cover_is_not_flagged() {
    // A rectangle drawn with a translucent ExtGState does not hide the text.
    let content = b"/GS1 gs\nBT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\n0 g\n100 688 220 32 re f\n";
    let page_extra = "/Resources << /Font << /F1 5 0 R >> /ExtGState << /GS1 6 0 R >> >>";
    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.add(&format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R {page_extra} >>"));
    b.add_stream(content);
    b.add(FONT);
    b.add("<< /Type /ExtGState /ca 0.5 >>");
    let findings = audit_redactions(&open(b.build())).expect("audit must run");
    assert!(findings.is_empty(), "{findings:?}");
}

#[test]
fn unapplied_redact_mark_is_found() {
    let content = b"BT /F1 24 Tf 100 700 Td (DO NOT SHARE) Tj ET\n";
    let page_extra = "/Annots [6 0 R]";
    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.add(&format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> {page_extra} >>"));
    b.add_stream(content);
    b.add(FONT);
    b.add("<< /Type /Annot /Subtype /Redact /Rect [95 685 305 725] /C [1 0 0] >>");
    let findings = audit_redactions(&open(b.build())).expect("audit must run");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].kind, FindingKind::UnappliedMark);
    assert!(findings[0].covered_text.contains("DO NOT SHARE"));
}

/// #2662: a box over one number of a long line hides a few percent of the line, and all of the
/// number. Found as a cover, and as an unapplied mark over the same word.
#[test]
fn a_cover_over_one_word_of_a_long_line_is_found() {
    // Helvetica 11: "The contract value is " ends near x 132, "98765" spans about 132-163.
    let line = b"BT /F1 11 Tf 30 100 Td (The contract value is 98765 and the rest of this long line continues here.) Tj ET
";
    let mut content = line.to_vec();
    content.extend_from_slice(
        b"0 g
131 96 33 14 re f
",
    );
    let findings = audit_redactions(&open(one_page(&content, ""))).expect("audit must run");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].kind, FindingKind::CoveredText);
    assert!(findings[0].covered_text.contains("98765"), "{findings:?}");

    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R] >>");
    b.add_stream(line);
    b.add(FONT);
    b.add("<< /Type /Annot /Subtype /Redact /Rect [131 96 164 110] >>");
    let findings = audit_redactions(&open(b.build())).expect("audit must run");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].kind, FindingKind::UnappliedMark);
}

/// A box that only grazes the words beside it (less than half of each) is not a cover.
#[test]
fn a_box_grazing_a_word_is_not_flagged() {
    let content = b"BT /F1 11 Tf 30 100 Td (The contract value is 98765 and the rest of this long line continues here.) Tj ET
0 g
131 96 6 14 re f
";
    let findings = audit_redactions(&open(one_page(content, ""))).expect("audit must run");
    assert!(findings.is_empty(), "{findings:?}");
}

#[test]
fn opaque_filled_square_annotation_over_text_is_found() {
    let content = b"BT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\n";
    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R] >>");
    b.add_stream(content);
    b.add(FONT);
    b.add("<< /Type /Annot /Subtype /Square /Rect [95 685 325 725] /C [0 0 0] /IC [0 0 0] >>");
    let findings = audit_redactions(&open(b.build())).expect("audit must run");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].kind, FindingKind::CoveredText);
    assert_eq!(findings[0].rect, [95.0, 685.0, 325.0, 725.0]);
    assert_eq!(findings[0].covered_text, "SECRET DATA 123");
}

/// A Hidden Square (`/F 2`) is never drawn, so the text under it is not a finding.
#[test]
fn hidden_square_annotation_is_not_a_finding() {
    let content = b"BT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\n";
    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R] >>");
    b.add_stream(content);
    b.add(FONT);
    b.add("<< /Type /Annot /Subtype /Square /Rect [95 685 325 725] /C [0 0 0] /IC [0 0 0] /F 2 >>");
    let findings = audit_redactions(&open(b.build())).expect("audit must run");
    assert!(findings.is_empty(), "{findings:?}");
}

/// A NoView Square (`/F 32`) is never drawn on screen, so the text under it is not a finding.
#[test]
fn no_view_square_annotation_is_not_a_finding() {
    let content = b"BT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\n";
    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R] >>");
    b.add_stream(content);
    b.add(FONT);
    b.add("<< /Type /Annot /Subtype /Square /Rect [95 685 325 725] /C [0 0 0] /IC [0 0 0] /F 32 >>");
    let findings = audit_redactions(&open(b.build())).expect("audit must run");
    assert!(findings.is_empty(), "{findings:?}");
}

/// A Print-only Square (`/F 4`) is still drawn on screen, so the text under it is a finding.
#[test]
fn print_flag_square_annotation_is_still_a_finding() {
    let content = b"BT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\n";
    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R] >>");
    b.add_stream(content);
    b.add(FONT);
    b.add("<< /Type /Annot /Subtype /Square /Rect [95 685 325 725] /C [0 0 0] /IC [0 0 0] /F 4 >>");
    let findings = audit_redactions(&open(b.build())).expect("audit must run");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].kind, FindingKind::CoveredText);
}

/// A white filled Square annotation hides dark text as a white rectangle in the content does:
/// reported as hidden under white, not passed over by the contrast test.
#[test]
fn white_square_annotation_over_text_is_hidden_under_white() {
    let content = b"BT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\n";
    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R] >>");
    b.add_stream(content);
    b.add(FONT);
    b.add("<< /Type /Annot /Subtype /Square /Rect [95 685 325 725] /C [0 0 0] /IC [1 1 1] >>");
    let findings = audit_redactions(&open(b.build())).expect("audit must run");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!((findings[0].kind.clone(), findings[0].rect), (FindingKind::HiddenUnderWhite, [95.0, 685.0, 325.0, 725.0]));
    assert_eq!(findings[0].covered_text, "SECRET DATA 123");
}

/// A Hidden or NoView `/Redact` mark is still an unapplied one: the flag hides the mark, the
/// text is untouched and extractable.
#[test]
fn hidden_redact_mark_is_still_unapplied() {
    for flags in ["/F 2", "/F 32"] {
        let content = b"BT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\n";
        let mut b = Builder::new();
        b.add("<< /Type /Catalog /Pages 2 0 R >>");
        b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
        b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R] >>");
        b.add_stream(content);
        b.add(FONT);
        b.add(&format!("<< /Type /Annot /Subtype /Redact /Rect [95 685 325 725] {flags} >>"));
        let findings = audit_redactions(&open(b.build())).expect("audit must run");
        assert_eq!(findings.len(), 1, "{flags}: {findings:?}");
        assert_eq!(findings[0].kind, FindingKind::UnappliedMark, "{flags}");
        assert_eq!(findings[0].covered_text, "SECRET DATA 123");
    }
}

#[test]
fn background_before_text_is_not_flagged() {
    // An opaque dark rectangle painted *before* the text is a background, not a cover.
    let content = b"0 g\n100 688 220 32 re f\nBT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\n";
    let findings = audit_redactions(&open(one_page(content, ""))).expect("audit must run");
    assert!(findings.is_empty(), "{findings:?}");
}

#[test]
fn light_shading_after_text_is_not_flagged() {
    // Light table-style shading painted after the text leaves it readable: not a cover.
    let content = b"BT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\n0.9 g\n100 688 220 32 re f\n";
    let findings = audit_redactions(&open(one_page(content, ""))).expect("audit must run");
    assert!(findings.is_empty(), "{findings:?}");
}

#[test]
fn graphics_state_carries_across_streams() {
    // The first stream sets a white fill after the text; the second stream's rectangle over
    // the text is therefore white, not the default black: hidden under white, not a dark
    // cover. Without the carry fix the rectangle would default to black and flag as one.
    let s1 = b"BT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\n1 g\n";
    let s2 = b"100 688 220 32 re f\n";
    let findings = audit_redactions(&open(two_streams(s1, s2))).expect("audit must run");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].kind, FindingKind::HiddenUnderWhite, "white, as the first stream set, not the default black");
}

#[test]
fn audit_fails_closed_on_undecodable_stream() {
    // A content stream that cannot be decoded is an audit error, never an empty finding list.
    let err = audit_redactions(&open(bad_filter_page())).expect_err("audit must fail closed");
    let msg = err.to_string();
    assert!(msg.contains("decoded"), "unexpected error: {msg}");
}

/// A form XObject that draws itself nests without end. The walk can't follow it to the bottom, so
/// the audit fails rather than report the page clean with a possible cover left unseen.
#[test]
fn self_drawing_form_fails_the_audit() {
    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 6 0 R >> /XObject << /X 5 0 R >> >> >>");
    b.add_stream(b"BT /F1 24 Tf 100 700 Td (SECRET) Tj ET\n/X Do\n");
    b.add_stream_with(
        b"0 g\n100 688 220 32 re f\n/X Do\n",
        "/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << /XObject << /X 5 0 R >> >>",
    );
    b.add(FONT);
    let result = audit_redactions(&open(b.build()));
    assert!(matches!(result, Err(crate::AuditError::TooDeep)), "{result:?}");
}

/// An applied redaction leaves the words around it and a `TJ` adjustment over the gap where the
/// text was, then the redaction box. At the end of a line, the box covers most of the line's box
/// (which spans the gap) but none of its words: nothing is hidden, so nothing is flagged.
#[test]
fn applied_redaction_at_the_end_of_a_line_is_not_flagged() {
    let content = b"BT /F1 11 Tf 72 742 Td [(Mail the team:) -11354] TJ ET\n0 g\n144.138 739.8 121.814 11 re f\n";
    let findings = audit_redactions(&open(one_page(content, ""))).expect("audit must run");
    assert!(findings.is_empty(), "{findings:?}");
    // The same gap between two words, wider than the words beside it.
    let content = b"BT /F1 11 Tf 72 742 Td [(Card:) -14000 (ok)] TJ ET\n0 g\n101 739.8 150 11 re f\n";
    let findings = audit_redactions(&open(one_page(content, ""))).expect("audit must run");
    assert!(findings.is_empty(), "{findings:?}");
}

/// The control: the same box over text still drawn under it is a faux redaction, at the end of a
/// line as in the middle of a short one.
#[test]
fn faux_redaction_at_the_end_of_a_line_is_found() {
    let content = b"BT /F1 11 Tf 72 742 Td (Mail the team: someone@example.com) Tj ET\n0 g\n144.138 739.8 121.814 11 re f\n";
    let findings = audit_redactions(&open(one_page(content, ""))).expect("audit must run");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].covered_text, "Mail the team: someone@example.com");
    let content = b"BT /F1 11 Tf 72 742 Td [(Card:) -300 (4111111111111111) -300 (ok)] TJ ET\n0 g\n101 739.8 100 11 re f\n";
    let findings = audit_redactions(&open(one_page(content, ""))).expect("audit must run");
    assert_eq!(findings.len(), 1, "{findings:?}");
}

/// A cover over a short value after a long label hides less than 40% of the line's words, but the
/// whole of the words it covers, and most of the line's box: still a faux redaction. The value
/// follows the label in the same `TJ` after a wide gap, or in a second run moved by `Td`.
#[test]
fn faux_redaction_over_a_short_value_after_a_long_label_is_found() {
    let content = b"BT /F1 11 Tf 72 742 Td [(Social insurance number:) -8000 (123 456 789)] TJ ET\n0 g\n200 739.8 150 11 re f\n";
    let findings = audit_redactions(&open(one_page(content, ""))).expect("audit must run");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].covered_text, "Social insurance number: 123 456 789");
    let content = b"BT /F1 11 Tf 72 742 Td (Account:) Tj 70 0 Td (4111) Tj ET\n0 g\n115 739.8 55 11 re f\n";
    let findings = audit_redactions(&open(one_page(content, ""))).expect("audit must run");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert!(findings[0].covered_text.contains("4111"), "{findings:?}");
}

/// Text set with a negative font size in a mirrored text matrix runs its glyphs backwards: a
/// cover over the address it draws is still found.
#[test]
fn faux_redaction_over_mirrored_text_is_found() {
    let content = b"BT /F1 -11 Tf -1 0 0 1 300 742 Tm (Mail the team: someone@example.com) Tj ET\n0 g\n365 733 130 14 re f\n";
    let findings = audit_redactions(&open(one_page(content, ""))).expect("audit must run");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].covered_text, "Mail the team: someone@example.com");
}

/// A cover over less than half a value must retain the historical line-box detection.
#[test]
fn faux_redaction_over_a_partial_value_after_a_long_label_is_found() {
    partial_value_is_found(false);
}

#[test]
fn faux_redaction_over_a_partial_value_after_a_long_label_on_a_rotated_page_is_found() {
    partial_value_is_found(true);
}

fn partial_value_is_found(rotated: bool) {
    let bytes = one_page(
        b"BT /F1 11 Tf 72 742 Td [(Social insurance number:) -8000 (123456789)] TJ ET\n0 g\n193 738 111 16 re f\n",
        if rotated { "/Rotate 90" } else { "" },
    );
    let findings = audit_redactions(&open(bytes)).expect("audit must run");
    assert_eq!(findings.len(), 1, "partial value, rotated={rotated}");
}

/// Keep the historic detections with several covers, lines and text-spacing states.
#[test]
fn faux_redactions_with_multiple_covers_lines_and_spacing_are_found() {
    // The second box of the first case hides most of the number (less than 40% of the line): a
    // finding of its own since covers are also measured per word (#2662).
    let cases: [(&[u8], usize); 4] = [
        (b"BT /F1 11 Tf 72 742 Td (Account: 123456789) Tj ET\n0 g\n72 738 65 16 re f\n140 738 40 16 re f\n", 2),
        (b"BT /F1 11 Tf 72 742 Td (Account: 123456789) Tj 0 -15 Td (Account: 987654321) Tj ET\n0 g\n115 723 100 30 re f\n", 1),
        (b"BT /F1 11 Tf 8 Tc 72 742 Td (Account: 1234) Tj ET\n0 g\n145 738 90 16 re f\n", 1),
        (b"BT /F1 11 Tf 250 Tz 72 742 Td (Account: 1234) Tj ET\n0 g\n100 738 160 16 re f\n", 1),
    ];
    for (content, expected) in cases {
        let findings = audit_redactions(&open(one_page(content, ""))).expect("audit must run");
        assert_eq!(findings.len(), expected, "{}: {findings:?}", String::from_utf8_lossy(content));
    }
}

#[test]
fn rectangle_drawn_as_a_path_covers_text_like_re() {
    // The same cover as `re`, built from `m`/`l` (closed with `h`, a repeated start point, or
    // only by the fill itself), or in a scaled user space: all are faux redactions (#1510).
    // So are `re` with a redundant `h`, and either path painted with `b`/`b*` (#1817).
    let covers: [&[u8]; 10] = [
        b"0 g\n100 688 220 32 re f\n",
        b"0 g\n100 688 220 32 re h f\n",
        b"0 g\n100 688 220 32 re b\n",
        b"0 g\n100 688 220 32 re h b*\n",
        b"0 g\n100 688 m 320 688 l 320 720 l 100 720 l b\n",
        b"0 g\n100 688 m 320 688 l 320 720 l 100 720 l h b*\n",
        b"0 g\n100 688 m 320 688 l 320 720 l 100 720 l h f\n",
        b"0 g\n100 688 m 320 688 l 320 720 l 100 720 l 100 688 l h f\n",
        b"0 g\n100 688 m 100 720 l 320 720 l 320 688 l f\n",
        b"0 g\nq 2 0 0 2 0 0 cm 50 344 m 160 344 l 160 360 l 50 360 l h f Q\n",
    ];
    for cover in covers {
        let mut content = b"BT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\n".to_vec();
        content.extend_from_slice(cover);
        let findings = audit_redactions(&open(one_page(&content, ""))).expect("audit must run");
        assert_eq!(findings.len(), 1, "{:?}: {findings:?}", String::from_utf8_lossy(cover));
        assert_eq!(findings[0].kind, FindingKind::CoveredText);
        assert_eq!(findings[0].rect, [100.0, 688.0, 320.0, 720.0]);
        assert_eq!(findings[0].covered_text, "SECRET DATA 123");
    }
}

#[test]
fn non_rectangular_path_is_not_a_cover() {
    // Each path's bounding box covers the text, but the shape itself does not hide it all.
    let covers: [&[u8]; 6] = [
        // A triangle.
        b"0 g\n100 688 m 320 688 l 320 720 l h f\n",
        // A triangle painted with `b`, and a trapezoid with `b*`.
        b"0 g\n100 688 m 320 688 l 320 720 l b\n",
        b"0 g\n100 688 m 320 688 l 320 720 l 140 720 l b*\n",
        // A triangle, then a line from its start point after `h`: not a fourth corner.
        b"0 g\n100 688 m 320 688 l 320 720 l h 100 720 l f\n",
        // A trapezoid: four corners, one slanted side.
        b"0 g\n100 688 m 320 688 l 320 720 l 140 720 l h f\n",
        // Two subpaths filled together: even-odd leaves the inner one as a hole.
        b"0 g\n90 680 m 330 680 l 330 730 l 90 730 l h 100 688 m 320 688 l 320 720 l 100 720 l h f*\n",
    ];
    for cover in covers {
        let mut content = b"BT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\n".to_vec();
        content.extend_from_slice(cover);
        let findings = audit_redactions(&open(one_page(&content, ""))).expect("audit must run");
        assert!(findings.is_empty(), "{:?}: {findings:?}", String::from_utf8_lossy(cover));
    }
}

#[test]
fn finding_kind_ids_are_stable() {
    // The string IDs are the crate's public vocabulary (CLI output, future machine-readable
    // formats). They must not change; add a variant instead of renaming.
    assert_eq!(FindingKind::CoveredText.id(), "covered-text");
    assert_eq!(FindingKind::UnappliedMark.id(), "unapplied-mark");
    assert_eq!(FindingKind::HiddenUnderWhite.id(), "hidden-under-white");
}

#[test]
fn covered_text_finding_is_fully_determined() {
    // Golden test: the whole finding, not just its presence, is pinned.
    let content = b"BT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\n0 g\n100 688 220 32 re f\n";
    let findings = audit_redactions(&open(one_page(content, ""))).expect("audit must run");
    assert_eq!(
        findings,
        vec![AuditFinding {
            page: 0,
            kind: FindingKind::CoveredText,
            rect: [100.0, 688.0, 320.0, 720.0],
            covered_text: "SECRET DATA 123".to_string(),
        }]
    );
}

#[test]
fn unapplied_mark_finding_is_fully_determined() {
    // Golden test for the second finding class, with its exact mark rectangle.
    let content = b"BT /F1 24 Tf 100 700 Td (DO NOT SHARE) Tj ET\n";
    let page_extra = "/Annots [6 0 R]";
    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.add(&format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> {page_extra} >>"));
    b.add_stream(content);
    b.add(FONT);
    b.add("<< /Type /Annot /Subtype /Redact /Rect [95 685 305 725] /C [1 0 0] >>");
    let findings = audit_redactions(&open(b.build())).expect("audit must run");
    assert_eq!(
        findings,
        vec![AuditFinding { page: 0, kind: FindingKind::UnappliedMark, rect: [95.0, 685.0, 305.0, 725.0], covered_text: "DO NOT SHARE".to_string() }]
    );
}

/// A page whose content draws a chain of `n` nested form XObjects. The innermost form draws
/// nothing, so a successful audit reports no findings.
fn nested_forms(n: usize) -> Vec<u8> {
    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    // Object 3: page; object 4: content; objects 5..5+n: the form chain.
    b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /XObject << /F1 5 0 R >> >> >>");
    b.add_stream(b"/F1 Do");
    for i in 1..=n {
        let obj = 4 + i;
        if i < n {
            let next = obj + 1;
            let name = format!("/F{}", i + 1);
            b.add_stream_with(
                format!("/{name} Do", name = &name[1..]).as_bytes(),
                &format!(
                    "/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << /XObject << /F{i} {next} 0 R >> >>",
                    i = i + 1,
                    next = next
                ),
            );
        } else {
            b.add_stream_with(b"q Q", "/Type /XObject /Subtype /Form /BBox [0 0 612 792]");
        }
        debug_assert_eq!(b.objects.len(), obj);
    }
    b.build()
}

#[test]
fn forms_nested_at_depth_limit_audit_clean() {
    // 32 nested forms is the deepest walk the audit follows: it must succeed and report
    // the page clean rather than fail.
    let findings = audit_redactions(&open(nested_forms(32))).expect("audit must run");
    assert!(findings.is_empty(), "{findings:?}");
}

#[test]
fn forms_nested_past_depth_limit_fail_closed() {
    // The 33rd nesting level cannot be followed: the audit fails rather than report the
    // page clean with a possible cover left unseen.
    let result = audit_redactions(&open(nested_forms(33)));
    assert!(matches!(result, Err(crate::AuditError::TooDeep)), "{result:?}");
}

#[test]
fn comment_across_streams_neither_invents_text_nor_a_cover() {
    let doc = open(two_streams(b"BT /F1 24 Tf 72 700 Td (Visible text) Tj ET % note", b"0 g 70 690 200 40 re f"));
    assert!(audit_redactions(&doc).unwrap().is_empty(), "commented cover must not be reported");
    let doc = open(two_streams(b"BT /F1 24 Tf 72 700 Td (Before comment) Tj ET % note", b"BT /F1 24 Tf 72 650 Td (After comment) Tj ET"));
    let text: String = pdfcraft_edit::text_lines(&doc, 0).unwrap().into_iter().map(|line| line.text).collect();
    assert!(!text.contains("After comment"), "editor exposed phantom text: {text}");
}

#[test]
fn reading_blocks_respect_stream_comments_and_split_operands() {
    let doc = open(two_streams(b"BT /F1 24 Tf 72 700 Td (Before comment) Tj ET % note", b"BT /F1 24 Tf 72 650 Td (After comment) Tj ET"));
    let text: String = pdfcraft_edit::reading_blocks(&doc, 0).unwrap().into_iter().map(|block| block.editor_text).collect();
    assert_eq!(text, "Before comment");
    let doc = open(two_streams(b"BT /F1 24 Tf 72 700 Td (Split operand)", b"Tj ET"));
    let text: String = pdfcraft_edit::reading_blocks(&doc, 0).unwrap().into_iter().map(|block| block.editor_text).collect();
    assert_eq!(text, "Split operand");
    // Marked content opened in one stream applies to text in the next: its /ActualText replaces
    // the glyphs, as when the streams are read joined.
    for (s1, s2) in [
        (b"BT /F1 24 Tf 72 700 Td /Span <</ActualText (Replacement text)".as_slice(), b">> BDC (Glyphs) Tj EMC ET".as_slice()),
        (b"BT /F1 24 Tf 72 700 Td /Span <</ActualText (Replacement text)>> BDC", b"(Glyphs) Tj EMC ET"),
    ] {
        let doc = open(two_streams(s1, s2));
        let text: String = pdfcraft_edit::reading_blocks(&doc, 0).unwrap().into_iter().map(|block| block.editor_text).collect();
        assert_eq!(text, "Replacement text", "{}", String::from_utf8_lossy(s1));
    }
}

/// #2385: a thick black stroke along the text (a "marker" line) paints the same rectangle a
/// filled one would, and a white one whites the text out; a hairline doesn't hide it, a
/// translucent stroke doesn't either, and a stroked rectangle only outlines.
#[test]
fn thick_stroke_over_text_is_a_cover() {
    let text = &b"BT /F1 14 Tf 72 700 Td (IBAN IT60X0542811101000000123456) Tj ET\n"[..];
    let audit = |cover: &[u8]| audit_redactions(&open(one_page(&[text, cover].concat(), ""))).expect("audit must run");
    let findings = audit(b"0 G 20 w 70 705 m 400 705 l S\n");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!((findings[0].kind.clone(), findings[0].rect), (FindingKind::CoveredText, [70.0, 695.0, 400.0, 715.0]));
    assert!(findings[0].covered_text.contains("IBAN"), "{:?}", findings[0].covered_text);
    // Fill and stroke together. A vertical marker over most of the first word hides that word
    // (#2662), as a filled box there would; a narrow one over its first letter does not.
    assert_eq!(audit(b"0 G 20 w 70 705 m 400 705 l B\n").len(), 1);
    assert_eq!(audit(b"0 G 20 w 80 690 m 80 720 l S\n").len(), 1, "a vertical stroke over most of IBAN");
    assert!(audit(b"0 G 6 w 75 690 m 75 720 l S\n").is_empty(), "a vertical stroke hides only the first letter");
    for not_a_cover in [&b"0 G 1 w 70 705 m 400 705 l S\n"[..], b"0 G 20 w 70 695 330 20 re S\n"] {
        assert!(audit(not_a_cover).is_empty(), "{:?}", String::from_utf8_lossy(not_a_cover));
    }
    // A white marker whites the text out, like a white rectangle.
    let findings = audit(b"1 G 20 w 70 705 m 400 705 l S\n");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].kind, FindingKind::HiddenUnderWhite);
    // A translucent stroke (`/CA`) is not a cover; `/ca` does not apply to strokes.
    let content = [&b"BT /F1 14 Tf 72 700 Td (IBAN IT60X0542811101000000123456) Tj ET\n"[..], b"/GS1 gs 0 G 20 w 70 705 m 400 705 l S\n"].concat();
    for (state, found) in [("<< /Type /ExtGState /CA 0.5 >>", 0), ("<< /Type /ExtGState /ca 0.5 >>", 1)] {
        let mut b = Builder::new();
        b.add("<< /Type /Catalog /Pages 2 0 R >>");
        b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
        b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /ExtGState << /GS1 6 0 R >> >> >>");
        b.add_stream(&content);
        b.add(FONT);
        b.add(state);
        assert_eq!(audit_redactions(&open(b.build())).expect("audit must run").len(), found, "{state}");
    }
}

/// #2385: a black, opaque Highlight annotation over the text hides it like a cover; a yellow one
/// or a translucent one doesn't, and a hidden one isn't drawn at all.
#[test]
fn black_highlight_annotation_over_text_is_a_cover() {
    let content = b"BT /F1 14 Tf 72 700 Td (IBAN IT60X0542811101000000123456) Tj ET\n";
    let audit = |extra: &str| {
        let mut b = Builder::new();
        b.add("<< /Type /Catalog /Pages 2 0 R >>");
        b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
        b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R] >>");
        b.add_stream(content);
        b.add(FONT);
        b.add(&format!("<< /Type /Annot /Subtype /Highlight /Rect [70 695 400 715] /F 4 /QuadPoints [70 715 400 715 70 695 400 695] {extra} >>"));
        audit_redactions(&open(b.build())).expect("audit must run")
    };
    let findings = audit("/C [0 0 0]");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!((findings[0].kind.clone(), findings[0].rect), (FindingKind::CoveredText, [70.0, 695.0, 400.0, 715.0]));
    assert!(findings[0].covered_text.contains("IBAN"), "{:?}", findings[0].covered_text);
    assert_eq!(audit("/C [0]").len(), 1, "a gray level");
    for not_a_cover in ["/C [1 1 0]", "/C [0 0 0] /CA 0.5", "/C [0 0 0] /F 2", ""] {
        assert!(audit(not_a_cover).is_empty(), "{not_a_cover}");
    }
}

/// #2385: an opaque white rectangle painted after dark text makes it invisible, the way a form is
/// "whited out"; that is its own kind, apart from the dark covers, so callers can decide. Light
/// shading (`0.9 g`) stays unflagged, as before.
#[test]
fn white_rectangle_over_text_is_reported_as_hidden_under_white() {
    let text = &b"BT /F1 14 Tf 72 700 Td (IBAN IT60X0542811101000000123456) Tj ET\n"[..];
    let audit = |cover: &[u8]| audit_redactions(&open(one_page(&[text, cover].concat(), ""))).expect("audit must run");
    let findings = audit(b"1 g 70 695 330 20 re f\n");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!((findings[0].kind.clone(), findings[0].rect), (FindingKind::HiddenUnderWhite, [70.0, 695.0, 400.0, 715.0]));
    assert_eq!(findings[0].kind.clone().id(), "hidden-under-white");
    assert!(findings[0].covered_text.contains("IBAN"), "{:?}", findings[0].covered_text);
    assert!(audit(b"0.9 g 70 695 330 20 re f\n").is_empty(), "shading");
    assert!(
        audit(b"1 g 70 695 330 20 re f BT /F1 14 Tf 72 700 Td (IBAN IT60X0542811101000000123456) Tj ET\n").len() == 1,
        "the second copy of the text is drawn after the white"
    );
}

/// One page with `content` and `/ExtGState << /GS1 6 0 R /GS2 7 0 R >>` holding `states`.
fn page_with_states(content: &[u8], states: [&str; 2]) -> Vec<u8> {
    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /ExtGState << /GS1 6 0 R /GS2 7 0 R >> >> >>");
    b.add_stream(content);
    b.add(FONT);
    for s in states {
        b.add(s);
    }
    b.build()
}

/// A `gs` sets only the parameters its dictionary names: `/LW` is the line width as `w` is, and
/// an alpha it leaves out keeps the value an earlier `gs` set (ISO 32000-2 §8.4.5).
#[test]
fn ext_gstate_sets_line_width_and_keeps_omitted_alphas() {
    let text = &b"BT /F1 14 Tf 72 700 Td (IBAN IT60X0542811101000000123456) Tj ET\n"[..];
    let audit = |cover: &[u8], states| audit_redactions(&open(page_with_states(&[text, cover].concat(), states))).expect("audit must run");
    let findings = audit(b"/GS1 gs 0 G 70 705 m 400 705 l S\n", ["<< /LW 20 >>", "<< >>"]);
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!((findings[0].kind.clone(), findings[0].rect), (FindingKind::CoveredText, [70.0, 695.0, 400.0, 715.0]));
    assert!(audit(b"/GS1 gs /GS2 gs 0 G 20 w 70 705 m 400 705 l S\n", ["<< /CA 0.5 >>", "<< /ca 0.5 >>"]).is_empty(), "/CA 0.5 still applies");
    assert!(audit(b"/GS1 gs /GS2 gs 0 g 70 695 330 20 re f\n", ["<< /ca 0.5 >>", "<< /LW 20 >>"]).is_empty(), "/ca 0.5 still applies");
}

/// The line width is measured across the stroke after the CTM: under `4 0 0 1 0 0 cm` a
/// horizontal stroke keeps its width and a vertical one is four times as wide.
#[test]
fn stroke_width_follows_a_non_uniform_ctm_across_the_segment() {
    let text = &b"BT /F1 14 Tf 72 700 Td (IBAN IT60X0542811101000000123456) Tj ET\n"[..];
    let audit = |cover: &[u8]| audit_redactions(&open(one_page(&[text, cover].concat(), ""))).expect("audit must run");
    let rects = |cover: &[u8]| audit(cover).into_iter().map(|f| f.rect).collect::<Vec<_>>();
    assert_eq!(rects(b"q 4 0 0 1 0 0 cm 0 G 20 w 17.5 705 m 100 705 l S Q\n"), [[70.0, 695.0, 400.0, 715.0]]);
    assert_eq!(rects(b"q 4 0 0 1 0 0 cm 0 G 5 w 20 690 m 20 720 l S Q\n"), [[70.0, 690.0, 90.0, 720.0]]);
}

/// A projecting square cap (`2 J`, or `/LC` in an ExtGState) paints half the line width past
/// each end of the stroke, so the text under a cap is hidden too; a butt cap (the default, and
/// `0 J` again) paints none. A round cap (`1 J`) paints a half disc, which is not counted: the
/// cover is the body of the stroke (see `a_round_cap_does_not_cover_the_corners_of_its_box`).
/// Under a CTM the cap is the pen's square as the CTM puts it on the page: four times as long
/// under `4 0 0 1 0 0 cm`, a parallelogram under a shear.
#[test]
fn stroke_caps_lengthen_the_cover() {
    let text = &b"BT /F1 14 Tf 72 700 Td (IBAN IT60X0542811101000000123456) Tj ET\n"[..];
    let rects = |cover: &[u8]| {
        audit_redactions(&open(one_page(&[text, cover].concat(), ""))).expect("audit must run").into_iter().map(|f| f.rect).collect::<Vec<_>>()
    };
    assert_eq!(rects(b"0 G 20 w 80 705 m 400 705 l S\n"), [[80.0, 695.0, 400.0, 715.0]], "butt");
    assert_eq!(rects(b"0 G 1 J 20 w 80 705 m 400 705 l S\n"), [[80.0, 695.0, 400.0, 715.0]], "round: the body alone");
    assert_eq!(rects(b"0 G 2 J 20 w 80 705 m 400 705 l S\n"), [[70.0, 695.0, 410.0, 715.0]], "projecting square");
    assert_eq!(rects(b"0 G 1 J 0 J 20 w 80 705 m 400 705 l S\n"), [[80.0, 695.0, 400.0, 715.0]], "butt again");
    assert_eq!(rects(b"0 G 2 J 20 w 80 700 m 80 720 l S\n"), [[70.0, 690.0, 90.0, 730.0]], "vertical");
    assert_eq!(rects(b"q 4 0 0 1 0 0 cm 0 G 2 J 20 w 20 705 m 100 705 l S Q\n"), [[40.0, 695.0, 440.0, 715.0]], "scaled along the stroke");
    let [sheared] = rects(b"q 1 0 1 1 0 0 cm 0 G 2 J 20 w -625 705 m -305 705 l S Q\n")[..] else { panic!("one cover") };
    // The pen's square, sheared with the stroke: the box around the parallelogram it paints.
    let want = [60.0, 695.0, 420.0, 715.0];
    assert!(sheared.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-6), "sheared: {sheared:?} vs {want:?}");
    // The cap is state like the width: `/LC` sets it, a `gs` without it leaves it, `Q` restores it.
    let states = |cover: &[u8], states| {
        audit_redactions(&open(page_with_states(&[text, cover].concat(), states)))
            .expect("audit must run")
            .into_iter()
            .map(|f| f.rect)
            .collect::<Vec<_>>()
    };
    assert_eq!(states(b"/GS1 gs /GS2 gs 0 G 80 705 m 400 705 l S\n", ["<< /LC 2 /LW 20 >>", "<< >>"]), [[70.0, 695.0, 410.0, 715.0]]);
    assert_eq!(rects(b"q 2 J Q 0 G 20 w 80 705 m 400 705 l S\n"), [[80.0, 695.0, 400.0, 715.0]], "restored");
    // The cap alone can hide a word: with butt caps the stroke stops short of IBAN, the square cap reaches it.
    let hidden = |cover: &[u8]| {
        audit_redactions(&open(one_page(&[text, cover].concat(), "")))
            .expect("audit must run")
            .into_iter()
            .map(|f| f.covered_text)
            .collect::<Vec<_>>()
    };
    assert!(hidden(b"0 G 30 w 20 705 m 84 705 l S\n").is_empty(), "butt: under a third of IBAN");
    assert_eq!(hidden(b"0 G 2 J 30 w 20 705 m 84 705 l S\n"), ["IBAN IT60X0542811101000000123456"], "the cap reaches over most of IBAN");
}

/// A white cover is `hidden-under-white` whatever the text's color: white text on a dark page,
/// whited out, is not a dark cover just because text and cover have no contrast.
#[test]
fn white_cover_over_white_text_is_hidden_under_white() {
    let content = b"0 g 0 0 612 792 re f\n1 g BT /F1 14 Tf 72 700 Td (IBAN IT60X0542811101000000123456) Tj ET\n1 g 70 695 330 20 re f\n";
    let findings = audit_redactions(&open(one_page(content, ""))).expect("audit must run");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!((findings[0].kind.clone(), findings[0].rect), (FindingKind::HiddenUnderWhite, [70.0, 695.0, 400.0, 715.0]));
}

/// A highlight paints its `/QuadPoints`, not its `/Rect`: a line inside the rectangle but
/// outside every quadrilateral is not hidden. Without `/QuadPoints` the `/Rect` is used.
#[test]
fn highlight_covers_its_quad_points_not_its_rect() {
    let content = b"BT /F1 14 Tf 72 700 Td (IBAN IT60X0542811101000000123456) Tj 0 -30 Td (Account holder Jane Doe) Tj ET\n";
    let audit = |quads: &str| {
        let mut b = Builder::new();
        b.add("<< /Type /Catalog /Pages 2 0 R >>");
        b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
        b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R] >>");
        b.add_stream(content);
        b.add(FONT);
        b.add(&format!("<< /Type /Annot /Subtype /Highlight /Rect [70 660 400 715] /C [0 0 0] {quads} >>"));
        audit_redactions(&open(b.build())).expect("audit must run")
    };
    let findings = audit("/QuadPoints [70 715 400 715 70 695 400 695]");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].covered_text, "IBAN IT60X0542811101000000123456");
    assert_eq!(audit("")[0].covered_text, "IBAN IT60X0542811101000000123456 Account holder Jane Doe");
}

/// A highlight reports the words under its quadrilaterals, not the words its `/Rect` spans: a
/// `/Rect` over two lines with quads on part of one reports that part (#4164 for marks with
/// several areas).
#[test]
fn highlight_reports_the_words_under_its_quad_points() {
    let audit = |quads: &str| {
        let mut b = Builder::new();
        b.add("<< /Type /Catalog /Pages 2 0 R >>");
        b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
        b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R] >>");
        b.add_stream(
            b"BT /F1 24 Tf 100 700 Td (SECRET) Tj ET
BT /F1 24 Tf 200 700 Td (tail) Tj ET
BT /F1 24 Tf 100 660 Td (Jane) Tj ET
",
        );
        b.add(FONT);
        b.add(&format!("<< /Type /Annot /Subtype /Highlight /Rect [98 650 260 720] /C [0 0 0] /QuadPoints [{quads}] >>"));
        audit_redactions(&open(b.build())).expect("audit must run")
    };
    let secret = "98 720 192 720 98 688 192 688";
    let jane = "98 680 160 680 98 650 160 650";
    for (quads, covered) in [(secret.to_owned(), "SECRET"), (format!("{secret} {jane}"), "SECRET Jane")] {
        let findings = audit(&quads);
        assert_eq!(
            findings.iter().map(|f| (f.rect, f.covered_text.as_str())).collect::<Vec<_>>(),
            [([98.0, 650.0, 260.0, 720.0], covered)],
            "{quads}"
        );
    }
}

/// The current path is not graphics state: a rectangle built before `Q` and filled after it
/// paints the box, so it is a cover.
#[test]
fn rectangle_filled_after_restore_is_a_cover() {
    let content = b"BT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\n0 g\nq 100 688 220 32 re Q f\n";
    let findings = audit_redactions(&open(one_page(content, ""))).expect("audit must run");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert!(findings[0].covered_text.contains("SECRET"), "{findings:?}");
}

/// A `/Subtype` may be an indirect reference to the name, like any other value: a `/Redact`
/// annotation and a covering form XObject named that way are still checked.
#[test]
fn indirect_subtype_is_resolved() {
    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R] >>");
    b.add_stream(b"BT /F1 24 Tf 100 700 Td (DO NOT SHARE) Tj ET\n");
    b.add(FONT);
    b.add("<< /Type /Annot /Subtype 7 0 R /Rect [95 685 305 725] >>");
    b.add("/Redact");
    let findings = audit_redactions(&open(b.build())).expect("audit must run");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].kind, FindingKind::UnappliedMark);

    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 6 0 R >> /XObject << /X 5 0 R >> >> >>");
    b.add_stream(b"BT /F1 24 Tf 100 700 Td (SECRET) Tj ET\n/X Do\n");
    b.add_stream_with(b"0 g\n100 688 220 32 re f\n", "/Type /XObject /Subtype 7 0 R /BBox [0 0 612 792]");
    b.add(FONT);
    b.add("/Form");
    let findings = audit_redactions(&open(b.build())).expect("audit must run");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].kind, FindingKind::CoveredText);
}

/// Text drawn after a cover on the same baseline joins the covered text in one line. The cover
/// still hides the words painted before it.
#[test]
fn later_text_on_the_line_does_not_clear_an_earlier_cover() {
    let content = b"0 g\nBT /F1 24 Tf 100 700 Td (SECRET) Tj ET\n98 688 94 32 re f\nBT /F1 24 Tf 200 700 Td (tail) Tj ET\n";
    let doc = open(one_page(content, ""));
    let lines = pdfcraft_edit::text_lines(&doc, 0).expect("text");
    assert_eq!(lines.len(), 1, "the runs join one line: {:?}", lines.iter().map(|l| &l.text).collect::<Vec<_>>());
    let findings = audit_redactions(&doc).expect("audit must run");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert!(findings[0].covered_text.contains("SECRET"), "{findings:?}");
}

/// #4164: a cover over part of a line reports the words under it, not the words of the same
/// line painted beside it, which stay visible.
#[test]
fn covered_text_leaves_out_the_words_beside_the_cover() {
    let covered = |content: &[u8]| {
        let findings = audit_redactions(&open(one_page(content, ""))).expect("audit must run");
        findings.into_iter().map(|f| f.covered_text).collect::<Vec<_>>()
    };
    assert_eq!(covered(b"0 g\nBT /F1 24 Tf 100 700 Td (SECRET) Tj ET\n98 688 94 32 re f\nBT /F1 24 Tf 200 700 Td (tail) Tj ET\n"), ["SECRET"]);
    // A word shown in two runs with nothing between them stays one word (review on #4198).
    assert_eq!(covered(b"0 g\nBT /F1 24 Tf 100 700 Td (SE) Tj (CRET) Tj ET\n98 688 94 32 re f\nBT /F1 24 Tf 200 700 Td (tail) Tj ET\n"), ["SECRET"]);

    // The same for an unapplied redaction mark over the first run only. A mark over both runs
    // reports both, with the space the line has between them (`tail` is set apart here).
    for (rect, expected) in [("[98 688 192 720]", "SECRET"), ("[98 688 310 720]", "SECRET tail")] {
        let mut b = Builder::new();
        b.add("<< /Type /Catalog /Pages 2 0 R >>");
        b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
        b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R] >>");
        b.add_stream(b"BT /F1 24 Tf 100 700 Td (SECRET) Tj ET\nBT /F1 24 Tf 250 700 Td (tail) Tj ET\n");
        b.add(FONT);
        b.add(&format!("<< /Type /Annot /Subtype /Redact /Rect {rect} >>"));
        let findings = audit_redactions(&open(b.build())).expect("audit must run");
        assert_eq!(findings.iter().map(|f| (f.kind.clone(), f.covered_text.as_str())).collect::<Vec<_>>(), [(FindingKind::UnappliedMark, expected)]);
    }
}

/// Many covers over the same long line repeat its text in every finding: a small file must not
/// expand into an unbounded report. Past the budget the audit fails rather than truncate.
#[test]
fn covered_text_across_findings_is_bounded() {
    let text = "X".repeat(60_000);
    let mut content = format!("BT /F1 1 Tf 0 700 Td ({text}) Tj ET\n0 g\n").into_bytes();
    for i in 0..1_200 {
        content.extend_from_slice(format!("-{i} 690 50000 20 re f\n").as_bytes());
    }
    let result = audit_redactions(&open(one_page(&content, "")));
    assert!(matches!(result, Err(crate::AuditError::TooMuchOutput)), "{:?}", result.map(|f| f.len()));
}

/// Covers compared against lines are bounded per page, so content that is quadratic in its
/// covers and lines fails the audit instead of running for hours. A line costs one comparison per
/// word: 20 covers against 20 two-word lines are 800.
#[test]
fn cover_and_line_comparisons_are_bounded() {
    let mut content = Vec::new();
    for i in 0..20 {
        content.extend_from_slice(format!("BT /F1 12 Tf 72 {} Td (Line {i}) Tj ET\n", 700 - 14 * i).as_bytes());
    }
    for _ in 0..20 {
        content.extend_from_slice(b"1 g 0 0 10 10 re f\n");
    }
    let doc = open(one_page(&content, ""));
    let limits = crate::Limits { comparisons: 799, covered_text: usize::MAX };
    assert!(matches!(crate::audit(&doc, limits), Err(crate::AuditError::TooManyComparisons)));
    let limits = crate::Limits { comparisons: 800, covered_text: usize::MAX };
    assert!(crate::audit(&doc, limits).expect("within the budget").is_empty());
}

/// A highlight is compared with the page once per quad, so it is charged once per quad: one
/// annotation with a few hundred thousand `/QuadPoints` must not be checked for the price of one
/// cover (review on #2408). 20 quads against 20 two-word lines are 800; the `/Rect` alone is 40.
#[test]
fn a_highlights_quads_count_against_the_comparison_bound() {
    let mut content = Vec::new();
    for i in 0..20 {
        content.extend_from_slice(format!("BT /F1 12 Tf 72 {} Td (Line {i}) Tj ET\n", 700 - 14 * i).as_bytes());
    }
    let audit = |quads: usize, comparisons: usize| {
        let mut b = Builder::new();
        b.add("<< /Type /Catalog /Pages 2 0 R >>");
        b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
        b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R] >>");
        b.add_stream(&content);
        b.add(FONT);
        let quads = "0 10 10 10 0 0 10 0 ".repeat(quads);
        b.add(&format!("<< /Type /Annot /Subtype /Highlight /Rect [0 0 10 10] /C [0 0 0] /QuadPoints [{quads}] >>"));
        crate::audit(&open(b.build()), crate::Limits { comparisons, covered_text: usize::MAX })
    };
    assert!(matches!(audit(20, 799), Err(crate::AuditError::TooManyComparisons)));
    assert!(audit(20, 800).expect("within the budget").is_empty());
    assert!(matches!(audit(0, 39), Err(crate::AuditError::TooManyComparisons)));
    assert!(audit(0, 40).expect("within the budget").is_empty());
}

/// A run that draws no word still costs a comparison: the covered text walks every run of a
/// covered line, so a word followed by many `( ) Tj` must not be checked for free (review on
/// #4198).
#[test]
fn runs_without_words_count_against_the_comparison_bound() {
    let mut content = b"BT /F1 24 Tf 100 700 Td (SECRET) Tj".to_vec();
    content.extend_from_slice(&b" ( ) Tj".repeat(50));
    content.extend_from_slice(
        b" ET
0 g
98 688 94 32 re f
",
    );
    let doc = open(one_page(&content, ""));
    let lines = pdfcraft_edit::glyph_text_lines(&doc, &pdfcraft_model::pages(&doc)[0]).expect("text");
    assert_eq!(lines.iter().map(|l| (l.ink.len(), l.runs().count())).collect::<Vec<_>>(), [(1, 51)]);
    // Plus the hidden line's text, read once to copy it.
    let text = lines[0].text.len() / crate::TEXT_BYTES_PER_COMPARISON;
    let limits = crate::Limits { comparisons: 50 + text, covered_text: usize::MAX };
    assert!(matches!(crate::audit(&doc, limits), Err(crate::AuditError::TooManyComparisons)));
    let limits = crate::Limits { comparisons: 51 + text, covered_text: usize::MAX };
    assert_eq!(crate::audit(&doc, limits).expect("within the budget").len(), 1);
}

/// Covered text is document text: a document whose permissions withhold copying reports where
/// its covers are but not what they hide, unless it was opened with the owner password.
#[test]
fn copy_restricted_documents_withhold_covered_text() {
    let content = b"BT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\n0 g\n100 688 220 32 re f\n";
    let mut doc = open(one_page(content, ""));
    doc.set_encryption(&pdfcraft_cos::NewEncryption {
        algorithm: pdfcraft_cos::Algorithm::Aes256,
        user_password: "",
        owner_password: "owner",
        permissions: -1 ^ 0b1_0000,
        encrypt_metadata: true,
        seed: [7; 32],
    })
    .expect("encrypt");
    let bytes = Arc::new(pdfcraft_cos::write_full(&doc, &Default::default()).expect("save"));
    let user = Document::open_with_password(bytes.clone(), None).expect("open");
    let findings = audit_redactions(&user).expect("audit must run");
    assert_eq!(findings.len(), 1, "the cover is still reported: {findings:?}");
    assert_eq!(findings[0].covered_text, "");
    // The output bound counts the text reported and the finding's record, so withheld text
    // costs only the record.
    let record = std::mem::size_of::<AuditFinding>();
    let nothing = crate::Limits { comparisons: usize::MAX, covered_text: record };
    assert_eq!(crate::audit(&user, nothing).expect("withheld text is not output").len(), 1);
    let none = crate::Limits { covered_text: record - 1, ..nothing };
    assert!(matches!(crate::audit(&user, none), Err(crate::AuditError::TooMuchOutput)));
    let owner = Document::open_with_password(bytes, Some("owner")).expect("open");
    let findings = audit_redactions(&owner).expect("audit must run");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].covered_text, "SECRET DATA 123");
    let exact = crate::Limits { comparisons: usize::MAX, covered_text: "SECRET DATA 123".len() + record };
    assert!(crate::audit(&owner, exact).is_ok());
    let short = crate::Limits { covered_text: exact.covered_text - 1, ..exact };
    assert!(matches!(crate::audit(&owner, short), Err(crate::AuditError::TooMuchOutput)));
}

/// Withheld text is never assembled: covers over one long line would otherwise copy the line once
/// per cover, a volume neither the comparison nor the output bound charges.
#[test]
fn withheld_covered_text_is_not_assembled() {
    const PAGE: [f64; 4] = [0.0, 0.0, 612.0, 792.0];
    let doc = open(one_page(b"BT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\n", ""));
    let lines = pdfcraft_edit::text_lines(&doc, 0).expect("text");
    let mut budget = crate::Budget { limits: crate::Limits::DEFAULT, comparisons: 0, page_cost: 0, covered_text: 0 };
    budget.start_page(&lines);
    let withheld = budget.hidden_text(lines.iter().enumerate(), false, 1, |b| crate::under(&PAGE, b), |_, _| true).expect("within the budget");
    assert_eq!(withheld.map(|t| t.capacity()), Some(0), "a finding, with no text built for it");
    assert_eq!(budget.hidden_text(lines.iter().enumerate(), false, 1, |b| crate::under(&PAGE, b), |_, _| false).expect("within the budget"), None);
    let copied = budget.hidden_text(lines.iter().enumerate(), true, 1, |b| crate::under(&PAGE, b), |_, _| true).expect("within the budget");
    assert_eq!(copied.as_deref(), Some("SECRET DATA 123"));
}

/// `/ActualText` is metadata the file's author controls: an empty or substitute replacement must
/// not hide the glyphs a cover sits on.
#[test]
fn a_cover_over_text_with_empty_or_substitute_actual_text_is_found() {
    for actual in ["()", "(nothing here)"] {
        let content =
            format!("/Span << /ActualText {actual} >> BDC\nBT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\nEMC\n0 g\n100 688 220 32 re f\n");
        let findings = audit_redactions(&open(one_page(content.as_bytes(), ""))).expect("audit must run");
        assert_eq!(findings.len(), 1, "{actual}: {findings:?}");
        assert!(findings[0].covered_text.contains("SECRET"), "{actual}: covered_text was {:?}", findings[0].covered_text);
    }
}

#[test]
fn repeated_stream_references_share_one_decode_budget() {
    use pdfcraft_cos::{Dict, Document, Object, Stream};
    // One 1 MiB stream of spaces (a kilobyte on disk), named 300 times: by the page's /Contents,
    // and by 300 draws of a form holding it.
    let mut doc = Document::new_empty();
    let spaces = doc.add(Stream::flate(Dict::new(), &vec![b' '; 1 << 20]));
    let contents: Dict = [(b"Contents".to_vec(), Object::Array(vec![Object::Ref(spaces); 300]))].into_iter().collect();
    assert!(crate::cover::filled_rects(&doc, &contents).is_err(), "repeated content streams");

    let form_dict: Dict = [(b"Subtype".to_vec(), Object::Name(b"Form".to_vec()))].into_iter().collect();
    let form = doc.add(Stream::flate(form_dict, &vec![b' '; 1 << 20]));
    let draws = doc.add(Stream::from_raw(Dict::new(), "/X Do ".repeat(300).into_bytes()));
    let xobjects: Dict = [(b"X".to_vec(), Object::Ref(form))].into_iter().collect();
    let resources: Dict = [(b"XObject".to_vec(), Object::Dict(xobjects))].into_iter().collect();
    let page: Dict = [(b"Contents".to_vec(), Object::Ref(draws)), (b"Resources".to_vec(), Object::Dict(resources))].into_iter().collect();
    assert!(crate::cover::filled_rects(&doc, &page).is_err(), "repeated form draws");
}

#[test]
fn form_entries_past_the_page_allowance_fail_the_audit() {
    use pdfcraft_cos::{Dict, Document, Object, Stream};
    // An empty form decodes to no bytes, so only the count of entries bounds drawing it again.
    let mut doc = Document::new_empty();
    let form_dict: Dict = [(b"Subtype".to_vec(), Object::Name(b"Form".to_vec()))].into_iter().collect();
    let form = doc.add(Stream::from_raw(form_dict, Vec::new()));
    let draws = doc.add(Stream::from_raw(Dict::new(), "/X Do ".repeat(pdfcraft_cos::MAX_PAGE_FORMS + 1).into_bytes()));
    let xobjects: Dict = [(b"X".to_vec(), Object::Ref(form))].into_iter().collect();
    let resources: Dict = [(b"XObject".to_vec(), Object::Dict(xobjects))].into_iter().collect();
    let page: Dict = [(b"Contents".to_vec(), Object::Ref(draws)), (b"Resources".to_vec(), Object::Dict(resources))].into_iter().collect();
    assert!(matches!(crate::cover::filled_rects(&doc, &page), Err(crate::AuditError::TooManyForms)));
}

/// Copying a covered line's text walks all of it, padding included, so a long padded line under
/// many covers costs its bytes once per cover, not one run per cover (CodeRabbit).
#[test]
fn covered_text_bytes_count_against_the_comparison_bound() {
    // One run: 20 KiB of spaces around a word, which trims to the word alone.
    let mut content = b"BT /F1 24 Tf 100 700 Td (".to_vec();
    content.extend_from_slice(&[b' '; 10_000]);
    content.extend_from_slice(b"SECRET");
    content.extend_from_slice(&[b' '; 10_000]);
    content.extend_from_slice(b") Tj ET\n0 g\n");
    for _ in 0..10 {
        content.extend_from_slice(b"-1 688 1000000 32 re f\n");
    }
    let doc = open(one_page(&content, ""));
    let lines = pdfcraft_edit::glyph_text_lines(&doc, &pdfcraft_model::pages(&doc)[0]).expect("text");
    assert_eq!(lines.len(), 1);
    let bytes = lines[0].text.len();
    assert!(bytes > 20_000, "{bytes} bytes of text");
    // Each cover: one comparison for the line, plus its bytes when it is hidden.
    let exact = crate::Limits { comparisons: 10 * (1 + bytes / crate::TEXT_BYTES_PER_COMPARISON), covered_text: usize::MAX };
    let findings = crate::audit(&doc, exact).expect("within the budget");
    assert_eq!(findings.len(), 10, "{findings:?}");
    assert!(findings.iter().all(|f| f.covered_text == "SECRET"), "{findings:?}");
    let short = crate::Limits { comparisons: exact.comparisons - 1, ..exact };
    assert!(matches!(crate::audit(&doc, short), Err(crate::AuditError::TooManyComparisons)));
}

/// One annotation list shared by many pages makes a finding on each: every finding's record
/// counts against the output bound, text or no text (CodeRabbit).
#[test]
fn every_finding_record_counts_against_the_output_bound() {
    let content = b"BT /F1 24 Tf 100 700 Td (SECRET) Tj ET\n";
    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R 7 0 R 8 0 R] /Count 3 >>");
    b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots 6 0 R >>");
    b.add_stream(content);
    b.add(FONT);
    b.add("[<< /Type /Annot /Subtype /Redact /Rect [95 685 200 725] >>]");
    b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots 6 0 R >>");
    b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots 6 0 R >>");
    let doc = open(b.build());
    let one = "SECRET".len() + std::mem::size_of::<AuditFinding>();
    let exact = crate::Limits { comparisons: usize::MAX, covered_text: 3 * one };
    assert_eq!(crate::audit(&doc, exact).expect("within the budget").len(), 3);
    let short = crate::Limits { covered_text: 3 * one - 1, ..exact };
    assert!(matches!(crate::audit(&doc, short), Err(crate::AuditError::TooMuchOutput)));
}

const IBAN_LINE: &[u8] = b"BT /F1 14 Tf 72 700 Td (IBAN IT60X0542811101000000123456) Tj ET\n";
/// A thick black stroke along [`IBAN_LINE`], and a black rectangle on it: each a cover.
const MARKER: &str = "0 G 20 w 70 705 m 400 705 l S\n";
const BOX: &str = "0 g 70 695 330 20 re f\n";

/// The rectangles reported on a page of [`IBAN_LINE`] followed by `cover`, with `states` as
/// `/GS1` and `/GS2`.
fn covers_found(cover: &str, states: [&str; 2]) -> Vec<[f64; 4]> {
    let content = [IBAN_LINE, cover.as_bytes()].concat();
    audit_redactions(&open(page_with_states(&content, states))).expect("audit must run").into_iter().map(|f| f.rect).collect()
}

/// A dashed stroke paints its dashes and leaves the gaps (ISO 32000-2 §8.4.3.6), so the cover
/// is what the dashes paint, each dash by itself. It first counted as the solid rectangle of
/// its whole length (text in the gaps reported as hidden), and then, to stop that, never (any
/// `d` switched the audit off, the solid `[5 0]` and a hair's gap included). Now:
///
/// - a pattern without a gap, or one the standard does not allow, is the solid line;
/// - gaps that the caps close (square caps over gaps up to the line width, round ones over
///   shorter gaps, as a narrower band) are closed;
/// - a pattern no longer than the line is wide is a screen over the text: a cover when it
///   paints half of it or more;
/// - otherwise each dash is a cover of what lies under it.
#[test]
fn a_dashed_stroke_covers_what_its_dashes_paint() {
    let none = ["<< >>", "<< >>"];
    let whole = [[70.0, 695.0, 400.0, 715.0]];
    assert_eq!(covers_found(MARKER, none), whole);
    // Solid, whatever `d` says.
    for solid in ["[] 0 d", "[] 3 d", "[5 0] 0 d", "[5 0 5 0] 2 d", "[0] 0 d", "[0 0] 0 d", "[-3 3] 0 d", "[(a) 3] 0 d", "3 0 d", "d"] {
        assert_eq!(covers_found(&format!("{solid} {MARKER}"), none), whole, "{solid}");
    }
    // A screen of dashes finer than the line is wide: a cover from half of it painted.
    for screen in ["[2 0.2] 0 d", "[1] 0 d", "[0.001 0.001] 0 d", "[10 9] 4 d"] {
        assert_eq!(covers_found(&format!("{screen} {MARKER}"), none), whole, "{screen}");
    }
    // Dashes with real gaps between them: none of them hides a word.
    for dashed in ["[3 30] 0 d", "[0.2 2] 0 d", "[9 10] 0 d", "[0 5] 0 d", "1 J [3 30] 0 d", "2 J [3 30] 0 d", "[0.0001 0.001] 0 d"] {
        assert!(covers_found(&format!("{dashed} {MARKER}"), none).is_empty(), "{dashed}");
        assert!(covers_found(&format!("{dashed} 0 G 20 w 70 705 m 400 705 l B\n"), none).is_empty(), "{dashed}, filled and stroked");
        // Solid again, by `d` or by leaving the state the dashes were set in.
        assert_eq!(covers_found(&format!("{dashed} [] 0 d 0 J {MARKER}"), none), whole, "{dashed}");
        assert_eq!(covers_found(&format!("q {dashed} Q {MARKER}"), none), whole, "{dashed}");
        // A fill has no dashes.
        assert_eq!(covers_found(&format!("{dashed} {BOX}"), none), whole, "{dashed}");
    }
    // Each dash is a cover of its own: the first one here lies on IBAN (72 to 105), the ones
    // after it on a fifth of the number each.
    assert_eq!(covers_found(&format!("[40 2] 7 d {MARKER}"), none), [[70.0, 695.0, 103.0, 715.0]]);
    assert_eq!(covers_found(&format!("[100 0.01] 0 d {MARKER}"), none).first(), Some(&[70.0, 695.0, 170.0, 715.0]));
    // Square caps lengthen every dash by half the width, which closes gaps up to the width;
    // round ones close shorter gaps, in a band `sqrt(1 - (5/20)^2)` of the width.
    assert_eq!(covers_found(&format!("2 J [10 15] 0 d {MARKER}"), none), [[60.0, 695.0, 410.0, 715.0]]);
    assert_eq!(covers_found(&format!("2 J [1 1] 0 d {MARKER}"), none), [[61.0, 695.0, 409.0, 715.0]], "a screen, closed");
    let band = covers_found(&format!("1 J [0 5] 0 d {MARKER}"), none);
    let reach = 10.0 * (1.0f64 - 0.0625).sqrt();
    let [[x0, y0, x1, y1]] = band[..] else { panic!("one band: {band:?}") };
    assert!([(x0, 75.0), (y0, 705.0 - reach), (x1, 395.0), (y1, 705.0 + reach)].iter().all(|(a, b)| (a - b).abs() < 1e-9), "{band:?}");
    // The same from an ExtGState's `/D`, which a later one without `/D` leaves in force.
    assert!(covers_found(&format!("/GS1 gs /GS2 gs {MARKER}"), ["<< /D [[3 30] 0] >>", "<< /LW 20 >>"]).is_empty());
    assert_eq!(covers_found(&format!("/GS1 gs /GS2 gs {MARKER}"), ["<< /D [[3 30] 0] >>", "<< /D [[] 0] >>"]), whole);
    assert_eq!(covers_found(&format!("/GS1 gs {MARKER}"), ["<< /D [[5 0] 0] >>", "<< >>"]), whole);
    assert_eq!(covers_found(&format!("/GS1 gs {MARKER}"), ["<< /D [[40 2] 7] >>", "<< >>"]), [[70.0, 695.0, 103.0, 715.0]]);
    // The lengths are those of the space the stroke is drawn in: twice as long on the page here.
    assert_eq!(covers_found("q 2 0 0 2 0 0 cm [20 1] 3.5 d 0 G 10 w 35 352.5 m 200 352.5 l S Q\n", none), [[70.0, 695.0, 103.0, 715.0]]);
    // Inside a form the dashes of the page are still set.
    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /XObject << /X 6 0 R >> >> >>");
    b.add_stream(&[IBAN_LINE, b"[3 30] 0 d /X Do\n"].concat());
    b.add(FONT);
    b.add_stream_with(MARKER.as_bytes(), "/Type /XObject /Subtype /Form /BBox [0 0 612 792]");
    assert!(audit_redactions(&open(b.build())).expect("audit must run").is_empty());
    // A stroke of dashes without end is not followed without end.
    let many = format!("[0.0001 30] 0 d {}", "0 G 20 w 70 705 m 400000 705 l S\n".repeat(600));
    let content = [IBAN_LINE, many.as_bytes()].concat();
    assert!(matches!(audit_redactions(&open(one_page(&content, ""))), Err(crate::AuditError::TooManyOps)));
}

/// The kinds of the findings on a page of [`IBAN_LINE`] followed by `cover`, with `states` as
/// `/GS1` and `/GS2`: every one of them must be the whole cover over the line.
fn kinds_found(cover: &str, states: [&str; 2]) -> Vec<FindingKind> {
    let content = [IBAN_LINE, cover.as_bytes()].concat();
    let findings = audit_redactions(&open(page_with_states(&content, states))).expect("audit must run");
    assert!(findings.iter().all(|f| f.rect == [70.0, 695.0, 400.0, 715.0]), "{cover}: {findings:?}");
    findings.into_iter().map(|f| f.kind).collect()
}

/// A color set with `cs` and `sc`/`scn` is read, not stood in for by the last `g`/`rg`/`k`: a
/// black cover painted that way after an amber one used to pass as amber (and be missed), and
/// an amber one after black to be reported. A paint whose color is not known (a pattern, a
/// color in a space that is not converted) is counted as a cover whatever it shows: for a while
/// it was never one, and a pattern that paints its cell solid switched the audit off.
#[test]
fn a_color_set_by_sc_is_read_and_an_unknown_one_is_counted() {
    use FindingKind::{CoveredText, HiddenUnderWhite};
    let page = |cover: &str| {
        let mut b = Builder::new();
        b.add("<< /Type /Catalog /Pages 2 0 R >>");
        b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
        b.add(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /ColorSpace << \
             /Hatch [/Pattern /DeviceGray] /Plain /DeviceGray /Cal [/CalRGB << /WhitePoint [0.95 1 1.09] >>] /Icc3 [/ICCBased 6 0 R] /Icc4 [/ICCBased 7 0 R] \
             /Lab [/Lab << /WhitePoint [0.95 1 1.09] >>] /Ix [/Indexed /DeviceRGB 1 <000000FFFFFF>] /Spot [/Separation /Gold /DeviceGray 8 0 R] >> >> >>",
        );
        b.add_stream(&[IBAN_LINE, cover.as_bytes()].concat());
        b.add(FONT);
        b.add_stream_with(b"", "/N 3");
        b.add_stream_with(b"", "/N 4");
        b.add_stream_with(b"{}", "/FunctionType 4 /Domain [0 1] /Range [0 1]");
        let findings = audit_redactions(&open(b.build())).expect("audit must run");
        assert!(findings.iter().all(|f| f.rect == [70.0, 695.0, 400.0, 715.0]), "{cover}: {findings:?}");
        findings.into_iter().map(|f| f.kind).collect::<Vec<_>>()
    };
    let (fill, stroke) = ("70 695 330 20 re f", "20 w 70 705 m 400 705 l S");
    for (color, shape, found) in [
        // Black set by `sc`/`scn`, or by selecting a space, whatever `rg` said before.
        ("1 0.8 0 rg /DeviceGray cs 0 sc", fill, &[CoveredText][..]),
        ("1 0.8 0 rg /DeviceGray cs", fill, &[CoveredText]),
        ("1 0.8 0 rg /DeviceRGB cs", fill, &[CoveredText]),
        ("1 0.8 0 rg /DeviceCMYK cs", fill, &[CoveredText]),
        ("1 0.8 0 rg /DeviceRGB cs 0 0 0 scn", fill, &[CoveredText]),
        ("1 0.8 0 rg /DeviceCMYK cs 0 0 0 1 sc", fill, &[CoveredText]),
        ("1 0.8 0 rg /Plain cs 0.1 sc", fill, &[CoveredText]),
        ("1 0.8 0 rg /Cal cs 0 0 0 sc", fill, &[CoveredText]),
        ("1 0.8 0 rg /Icc3 cs", fill, &[CoveredText]),
        ("1 0.8 0 RG /DeviceGray CS 0 SC", stroke, &[CoveredText]),
        ("1 0.8 0 RG /DeviceRGB CS 0 0 0 SCN", stroke, &[CoveredText]),
        // Amber or light gray set that way after black: no cover. White: whited out.
        ("0 g /DeviceRGB cs 1 0.8 0 sc", fill, &[]),
        ("0 g /DeviceGray cs 0.8 scn", fill, &[]),
        ("0 g /Icc3 cs 1 0.8 0 sc", fill, &[]),
        ("0 g /DeviceCMYK cs 0 0.3 1 0 sc", fill, &[]),
        ("0 G /DeviceRGB CS 1 0.8 0 SC", stroke, &[]),
        ("0 g /DeviceGray cs 1 sc", fill, &[HiddenUnderWhite]),
        ("0 g /DeviceCMYK cs 0 0 0 0 sc", fill, &[HiddenUnderWhite]),
        ("0 g /Icc4 cs", fill, &[HiddenUnderWhite]),
        ("0 G /DeviceRGB CS 1 1 1 SC", stroke, &[HiddenUnderWhite]),
        // The other paint's color is its own.
        ("0 g /DeviceRGB CS 1 0.8 0 SC", fill, &[CoveredText]),
        ("0 G /DeviceRGB cs 1 0.8 0 sc", stroke, &[CoveredText]),
        // A color that is not known: a pattern (named or not yet), an uncolored one, a space
        // that is not converted, components that are not the space's.
        ("/Pattern cs /P1 scn", fill, &[CoveredText]),
        ("/Pattern cs", fill, &[CoveredText]),
        ("1 g /Hatch cs 0.9 /P1 scn", fill, &[CoveredText]),
        ("/Pattern CS /P1 SCN", stroke, &[CoveredText]),
        ("1 g /Lab cs 90 0 0 sc", fill, &[CoveredText]),
        ("1 g /Ix cs 1 sc", fill, &[CoveredText]),
        ("1 g /Spot cs 0 scn", fill, &[CoveredText]),
        ("1 g /NoSuchSpace cs", fill, &[CoveredText]),
        ("1 g /DeviceRGB cs 1 sc", fill, &[CoveredText]),
        // A plain color set after it is known again; so is the one the state is left with.
        ("/Pattern cs /P1 scn 0.8 g", fill, &[]),
        ("0.8 g q /Pattern cs /P1 scn Q", fill, &[]),
        ("/Pattern CS /P1 SCN 0.8 G", stroke, &[]),
        // The unknown color of the other paint does not make this one unknown.
        ("0.8 g /Pattern CS /P1 SCN", fill, &[]),
        ("0.8 G /Pattern cs /P1 scn", stroke, &[]),
    ] {
        assert_eq!(page(&format!("{color} {shape}\n")), found, "{color} {shape}");
    }
    // A paint of unknown color hides nothing where it is not, or is not painted after the text.
    assert!(page("/Pattern cs /P1 scn 70 600 330 20 re f\n").is_empty());
    let before = one_page(&[&b"/Pattern cs /P1 scn 70 695 330 20 re f\n"[..], IBAN_LINE].concat(), "");
    assert!(audit_redactions(&open(before)).expect("audit must run").is_empty());
}

/// What a paint leaves of the text under it is the compositing formula (ISO 32000-2 §11.3.3
/// and §11.3.5), not whether a blend mode or an opacity is set. Black laid on with Multiply,
/// Darken or HardLight is as black as with Normal, and white with Screen or Lighten as white:
/// for a while any `/BM` but Normal, and any soft mask, switched the audit off. The modes that
/// keep the text (a Multiply highlighter, a paint that changes nothing) are still no covers.
#[test]
fn a_blended_paint_is_a_cover_when_it_leaves_no_text_to_read() {
    use FindingKind::{CoveredText, HiddenUnderWhite};
    let (black, white, amber) = ("0 g 0 G", "1 g 1 G", "1 0.8 0 rg 1 0.8 0 RG");
    let shapes = ["70 695 330 20 re f", "20 w 70 705 m 400 705 l S"];
    for (state, color, found) in [
        // The default, written out.
        ("<< /BM /Normal /SMask /None /ca 1 /CA 1 >>", black, &[CoveredText][..]),
        ("<< /BM /Compatible >>", black, &[CoveredText]),
        ("<< /Type /ExtGState >>", white, &[HiddenUnderWhite]),
        // Black that stays black, white that stays white.
        ("<< /BM /Multiply >>", black, &[CoveredText]),
        ("<< /BM /Darken >>", black, &[CoveredText]),
        ("<< /BM [/Darken /Normal] >>", black, &[CoveredText]),
        ("<< /BM /HardLight >>", black, &[CoveredText]),
        ("<< /BM /Luminosity >>", black, &[CoveredText]),
        ("<< /BM /Screen >>", white, &[HiddenUnderWhite]),
        ("<< /BM /Lighten >>", white, &[HiddenUnderWhite]),
        ("<< /BM /HardLight >>", white, &[HiddenUnderWhite]),
        ("<< /BM /Luminosity >>", white, &[HiddenUnderWhite]),
        // Paints that change nothing under them.
        ("<< /BM /Multiply >>", white, &[]),
        ("<< /BM /Darken >>", white, &[]),
        ("<< /BM /Screen >>", black, &[]),
        ("<< /BM /Lighten >>", black, &[]),
        ("<< /BM /Difference >>", black, &[]),
        ("<< /BM /Exclusion >>", black, &[]),
        ("<< /BM /ColorDodge >>", black, &[]),
        ("<< /BM /ColorBurn >>", white, &[]),
        // Paints that keep the text apart from the paper: a highlighter, an inversion, and the
        // modes that take their lightness from what is under them.
        ("<< /BM /Multiply >>", amber, &[]),
        ("<< /BM /Darken >>", amber, &[]),
        ("<< /BM /Difference >>", white, &[]),
        ("<< /BM /Exclusion >>", white, &[]),
        ("<< /BM /Overlay >>", black, &[]),
        ("<< /BM /Overlay >>", white, &[]),
        ("<< /BM /SoftLight >>", black, &[]),
        ("<< /BM /SoftLight >>", white, &[]),
        ("<< /BM /ColorBurn >>", black, &[]),
        ("<< /BM /ColorDodge >>", white, &[]),
        ("<< /BM /Hue >>", black, &[]),
        ("<< /BM /Saturation >>", black, &[]),
        ("<< /BM /Color >>", black, &[]),
        ("<< /BM /Color >>", amber, &[]),
        // Opacity: nearly opaque hides, a wash does not; it scales a blend too.
        ("<< /ca 0.99 /CA 0.99 >>", black, &[CoveredText]),
        ("<< /ca 0.9 /CA 0.9 >>", black, &[CoveredText]),
        ("<< /ca 0.9 /CA 0.9 >>", white, &[HiddenUnderWhite]),
        ("<< /ca 0.55 /CA 0.55 >>", black, &[]),
        ("<< /ca 0.55 /CA 0.55 >>", white, &[]),
        ("<< /ca 0.5 /CA 0.5 >>", black, &[]),
        ("<< /ca 0 /CA 0 >>", black, &[]),
        ("<< /ca 0.9 /CA 0.9 /BM /Multiply >>", black, &[CoveredText]),
        ("<< /ca 0.3 /CA 0.3 /BM /Multiply >>", black, &[]),
        // A soft mask is not followed (it may let all of the paint through), and overprint
        // depends on the device: neither switches the audit off.
        ("<< /SMask << /Type /Mask /S /Alpha >> >>", black, &[CoveredText]),
        ("<< /SMask << /Type /Mask /S /Luminosity >> >>", white, &[HiddenUnderWhite]),
        ("<< /SMask << /Type /Mask /S /Alpha >> >>", amber, &[]),
        ("<< /OP true /op true /OPM 1 >>", black, &[CoveredText]),
        ("<< /OP true /op true /OPM 1 >>", "0 0 0 1 k 0 0 0 1 K", &[CoveredText]),
        ("<< /OP true /op true /OPM 0 >>", white, &[HiddenUnderWhite]),
        ("<< /OP true /op true /OPM 1 >>", amber, &[]),
    ] {
        for shape in shapes {
            assert_eq!(kinds_found(&format!("/GS1 gs {color} {shape}\n"), [state, "<< >>"]), found, "{state} {color} {shape}");
            // A later ExtGState that names none of it leaves it set; `Q` restores what was.
            assert_eq!(kinds_found(&format!("/GS1 gs /GS2 gs {color} {shape}\n"), [state, "<< /LW 20 >>"]), found, "{state} {color} {shape}");
            let plain: &[FindingKind] = if color == amber {
                &[]
            } else if color == white {
                &[HiddenUnderWhite]
            } else {
                &[CoveredText]
            };
            assert_eq!(kinds_found(&format!("q /GS1 gs Q {color} {shape}\n"), [state, "<< >>"]), plain, "{state} {color} {shape}");
            assert_eq!(kinds_found(&format!("/GS1 gs /GS2 gs {color} {shape}\n"), [state, "<< /BM /Normal /SMask /None /ca 1 /CA 1 >>"]), plain);
        }
    }
    // `/ca` is the fill's opacity and `/CA` the stroke's.
    assert_eq!(kinds_found(&format!("/GS1 gs 0 g {}\n", shapes[0]), ["<< /CA 0.1 >>", "<< >>"]), [CoveredText]);
    assert_eq!(kinds_found(&format!("/GS1 gs 0 G {}\n", shapes[1]), ["<< /ca 0.1 >>", "<< >>"]), [CoveredText]);
    // White text on a dark page under a faint white wash is still read; whited out, it is not.
    let dark_page = |cover: &str| {
        let content = [&b"0 g 0 0 612 792 re f 1 g BT /F1 14 Tf 72 700 Td (IBAN IT60X0542811101000000123456) Tj ET\n"[..], cover.as_bytes()].concat();
        audit_redactions(&open(page_with_states(&content, ["<< /ca 0.55 >>", "<< /ca 0.95 >>"]))).expect("audit must run").len()
    };
    assert_eq!(dark_page("/GS1 gs 1 g 70 695 330 20 re f\n"), 0);
    assert_eq!(dark_page("/GS2 gs 1 g 70 695 330 20 re f\n"), 1);
}

/// A paint shows inside the clipping path only. Under a rectangular clip the cover is the part
/// of the rectangle inside it. A clip of any other shape (a path that is no rectangle, text
/// drawn as a clip) is not followed: the cover is the part inside the box around the clip, or
/// all of it when that box is not known, so that a cover which shows is never left out for the
/// clip around it. (For a while such a cover was not counted at all; see
/// `a_clip_that_is_no_rectangle_does_not_switch_the_audit_off`.)
#[test]
fn a_clipped_paint_covers_only_what_the_clip_leaves() {
    let none = ["<< >>", "<< >>"];
    let whole = [[70.0, 695.0, 400.0, 715.0]];
    for cover in [BOX, MARKER] {
        // A clip well away from the text: nothing is painted over it.
        assert!(covers_found(&format!("10 10 5 5 re W n {cover}"), none).is_empty());
        assert!(covers_found(&format!("10 10 m 15 10 l 15 15 l 10 15 l h W* n {cover}"), none).is_empty());
        // A sliver of the first letter, and two clips that meet nowhere.
        assert!(covers_found(&format!("70 695 3 20 re W n {cover}"), none).is_empty());
        assert!(covers_found(&format!("0 0 300 792 re W n 310 0 300 792 re W n {cover}"), none).is_empty());
        // A clip around it changes nothing; one across it leaves the part inside.
        assert_eq!(covers_found(&format!("0 0 612 792 re W n {cover}"), none), whole);
        assert_eq!(covers_found(&format!("0 0 200 792 re W n {cover}"), none), [[70.0, 695.0, 200.0, 715.0]]);
        assert_eq!(covers_found(&format!("0 0 200 792 re W n 100 0 512 792 re W n {cover}"), none), [[100.0, 695.0, 200.0, 715.0]]);
        // A shape that is no rectangle: counted by the box around it, which holds the cover.
        assert_eq!(covers_found(&format!("0 600 m 612 600 l 612 792 l h W n {cover}"), none), whole);
        assert_eq!(covers_found(&format!("0 600 m 612 600 l 612 792 l h W n 0 0 612 792 re W n {cover}"), none), whole);
        assert_eq!(covers_found(&format!("BT /F1 14 Tf 7 Tr 72 700 Td (X) Tj ET {cover}"), none), whole);
        // The clip goes with the state it was set in, and is in force only once its path ends.
        assert_eq!(covers_found(&format!("q 10 10 5 5 re W n Q {cover}"), none), whole);
        assert!(covers_found(&format!("q 10 10 5 5 re W n {cover} Q"), none).is_empty());
    }
    // A form paints inside its `/BBox` only, placed by its matrix and the CTM.
    let form = |bbox: &str, call: &str| {
        let mut b = Builder::new();
        b.add("<< /Type /Catalog /Pages 2 0 R >>");
        b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
        b.add(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /XObject << /X 6 0 R >> >> >>",
        );
        b.add_stream(&[IBAN_LINE, call.as_bytes()].concat());
        b.add(FONT);
        b.add_stream_with(BOX.as_bytes(), &format!("/Type /XObject /Subtype /Form /BBox {bbox}"));
        audit_redactions(&open(b.build())).expect("audit must run").into_iter().map(|f| f.rect).collect::<Vec<_>>()
    };
    assert_eq!(form("[0 0 612 792]", "/X Do\n"), whole);
    assert!(form("[0 0 5 5]", "/X Do\n").is_empty());
    assert_eq!(form("[0 0 200 792]", "/X Do\n"), [[70.0, 695.0, 200.0, 715.0]]);
    assert_eq!(form("[0 0 200 792]", "q 1 0 0 1 10 0 cm /X Do Q\n"), [[80.0, 695.0, 210.0, 715.0]]);
    assert!(form("[0 0 612 792]", "10 10 5 5 re W n /X Do\n").is_empty(), "the page's clip holds inside the form");
}

/// A rectangle under a CTM that turns it (`re`, or the same corners drawn with `m`/`l`) covers
/// what it paints: the text under it is hidden, and the text in the bare corners of the box
/// around it is not. It used to count as that box, corners and all, and then (to stop that) not
/// at all, so that the slightest turn switched the audit off.
#[test]
fn a_turned_rectangle_covers_what_it_paints_and_not_its_box() {
    let content = |cover: &str| [&b"BT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\n0 g\n"[..], cover.as_bytes()].concat();
    let found = |cover: &str| audit_redactions(&open(one_page(&content(cover), ""))).expect("audit must run");
    assert_eq!(found("100 688 220 32 re f\n").len(), 1);
    // Turned five degrees about the middle of the text, which stays under it.
    for turned in [
        "q 0.9962 0.0872 -0.0872 0.9962 62.15 -15.63 cm 100 688 220 32 re f Q\n",
        "q 0.9962 0.0872 -0.0872 0.9962 62.15 -15.63 cm 100 688 m 320 688 l 320 720 l 100 720 l h f Q\n",
        "q 1 0.00001 -0.00001 1 0 0 cm 100 688 220 32 re f Q\n",
    ] {
        let findings = found(turned);
        assert_eq!(findings.len(), 1, "{turned}: {findings:?}");
        assert_eq!(findings[0].covered_text, "SECRET DATA 123", "{turned}");
    }
    // Turned 45 degrees: a diamond that lies on the first two words of the line (which, drawn
    // as one run, is reported whole).
    let findings = found("q 0.7071 0.7071 -0.7071 0.7071 0 0 cm 500 300 400 400 re f Q\n");
    assert_eq!(findings.iter().map(|f| f.covered_text.as_str()).collect::<Vec<_>>(), ["SECRET DATA 123"]);
    // A quarter turn and a mirror still make a rectangle of the page.
    assert_eq!(found("q 0 1 -1 0 0 0 cm 688 -320 32 220 re f Q\n")[0].rect, [100.0, 688.0, 320.0, 720.0]);
    assert_eq!(found("q -1 0 0 1 0 0 cm -320 688 220 32 re f Q\n")[0].rect, [100.0, 688.0, 320.0, 720.0]);
    // A diamond around (300, 705), 100 from its middle to each corner. A word in a corner of
    // its box, which it does not paint, is read; the same word in its middle is hidden.
    let diamond = "0 g q 0.70711 0.70711 -0.70711 0.70711 300 705 cm -70.71 -70.71 141.42 141.42 re f Q\n";
    let word = |at: &str| {
        let content = [format!("BT /F1 4 Tf {at} Td (ab) Tj ET\n").as_bytes(), diamond.as_bytes()].concat();
        audit_redactions(&open(one_page(&content, ""))).expect("audit must run").len()
    };
    assert_eq!(word("205 795"), 0, "in the corner of the box");
    assert_eq!(word("392 612"), 0, "in the opposite corner");
    assert_eq!(word("298 703"), 1, "under the diamond");
    // A form placed turned: its `/BBox` is turned with it, and holds the cover all the same.
    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.add("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /XObject << /X 6 0 R >> >> >>");
    b.add_stream(b"BT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\n/X Do\n");
    b.add(FONT);
    b.add_stream_with(
        b"0 g 100 688 220 32 re f\n",
        "/Type /XObject /Subtype /Form /BBox [90 680 330 730] /Matrix [0.9962 0.0872 -0.0872 0.9962 62.15 -15.63]",
    );
    assert_eq!(audit_redactions(&open(b.build())).expect("audit must run").len(), 1, "a turned form");
    // A slanted marker line is the same shape, stroked.
    let findings = found("0 G 32 w 100 694 m 320 714 l S\n");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].covered_text, "SECRET DATA 123");
    assert!(found("0 G 32 w 100 600 m 320 840 l S\n").iter().all(|f| f.covered_text != "SECRET DATA 123"), "a steep one crosses it");
}

/// A clipping text rendering mode (`Tr` 4 to 7) changes the clip at `ET`, and only when glyphs
/// were shown in that mode (ISO 32000-2 §9.3.6). Setting the mode, or a text object that shows
/// nothing, clips nothing: it used to switch the audit off for every cover painted after it.
#[test]
fn a_clipping_text_mode_without_glyphs_clips_nothing() {
    let none = ["<< >>", "<< >>"];
    let whole = [[70.0, 695.0, 400.0, 715.0]];
    for cover in [BOX, MARKER] {
        for no_clip in [
            "7 Tr",
            "BT 7 Tr ET",
            "BT /F1 14 Tf 7 Tr ET",
            "BT /F1 14 Tf 7 Tr () Tj [() 20 ()] TJ ET",
            "BT 4 Tr 0 Tr ET",
            // Shown in a mode that does not clip, before the clipping one is set.
            "BT /F1 14 Tf 0 Tr (X) Tj 7 Tr ET",
            "BT /F1 14 Tf 7 Tr 0 Tr (X) Tj ET",
            "q BT /F1 14 Tf 7 Tr (X) Tj ET Q",
        ] {
            assert_eq!(covers_found(&format!("{no_clip} {cover}"), none), whole, "{no_clip}");
        }
    }
}

/// `/BM` may be an array of names: the first standard one applies, and Normal when none is
/// (ISO 32000-2 §11.6.3). `[/Normal]` is the default written out; every array used to count as
/// a blend, which switched the audit off for an ordinary opaque cover.
#[test]
fn a_blend_mode_array_applies_its_first_standard_name() {
    let whole = [[70.0, 695.0, 400.0, 715.0]];
    for cover in [BOX, MARKER] {
        for normal in
            ["[/Normal]", "[/Compatible]", "[/Normal /Multiply]", "[/NoSuchMode /Normal /Screen]", "[/NoSuchMode]", "[]", "/NoSuchMode", "[7 0 R]"]
        {
            assert_eq!(covers_found(&format!("/GS1 gs {cover}"), [&format!("<< /BM {normal} >>"), "/Normal"]), whole, "{normal}");
        }
        for blended in ["[/Screen /Normal]", "[/NoSuchMode /Screen]", "[7 0 R /Normal]"] {
            assert!(covers_found(&format!("/GS1 gs {cover}"), [&format!("<< /BM {blended} >>"), "/Screen"]).is_empty(), "{blended}");
        }
    }
}

/// A round cap paints a half disc past the end of the stroke, which leaves the corners of its
/// box bare: a word there is read in full. The cap used to count by its box, and the word was
/// reported as hidden. Only the body of a round-capped stroke is a cover now; a projecting
/// square cap, which does paint its box, still counts whole.
#[test]
fn a_round_cap_does_not_cover_the_corners_of_its_box() {
    // The word sits at (171..175, 729..733); the cap's disc is centred on (200, 705), radius 30.
    let text = &b"BT /F1 4 Tf 171 729.5 Td (ab) Tj ET\n"[..];
    let rects = |cover: &[u8]| {
        audit_redactions(&open(one_page(&[text, cover].concat(), ""))).expect("audit must run").into_iter().map(|f| f.rect).collect::<Vec<_>>()
    };
    assert!(rects(b"0 G 1 J 60 w 200 705 m 400 705 l S\n").is_empty(), "the corner of a round cap's box is not painted");
    assert_eq!(rects(b"0 G 2 J 60 w 200 705 m 400 705 l S\n"), [[170.0, 675.0, 430.0, 735.0]], "a square cap paints it");
    // Under the body of the round-capped stroke the word is hidden as before.
    assert_eq!(rects(b"0 G 1 J 60 w 100 705 m 400 705 l S\n"), [[100.0, 675.0, 400.0, 735.0]]);
}

/// A clip the walk does not follow (a path that is no rectangle, glyphs) may let a cover
/// through whole, so it must not switch the audit off: the cover is counted inside the box
/// around the clip. A clip whose box misses the cover still paints none of it, and a clip that
/// changes nothing (the page, more than the page, one left again with `Q`) changes nothing.
#[test]
fn a_clip_that_is_no_rectangle_does_not_switch_the_audit_off() {
    let none = ["<< >>", "<< >>"];
    let whole = [[70.0, 695.0, 400.0, 715.0]];
    for cover in [BOX, MARKER] {
        for (clip, found) in [
            // A six-sided shape and a curved one, both all around the cover.
            ("50 690 m 420 690 l 430 705 l 420 720 l 50 720 l 40 705 l h W n", &whole[..]),
            ("0 600 m 0 900 612 900 612 600 c h W* n", &whole),
            ("0 600 m 612 900 612 600 v h W n", &whole),
            ("0 600 m 0 900 612 600 y h W n", &whole),
            // The box around the shape cuts the cover, or misses it.
            ("0 600 m 200 600 l 200 792 l h W n", &[[70.0, 695.0, 200.0, 715.0]]),
            ("10 10 m 20 10 l 20 20 l h W n", &[]),
            ("10 10 m 10 30 30 30 30 10 c h W n", &[]),
            // Clips that change nothing.
            ("0 0 612 792 re W n", &whole),
            ("-1000 -1000 5000 5000 re W* n", &whole),
            ("70 695 330 20 re W n", &whole),
            ("W n", &whole),
            ("q 10 10 5 5 re W n q 0 0 612 792 re W n Q Q", &whole),
            ("q 10 10 m 20 10 l 20 20 l h W n Q", &whole),
            // An empty clip, and one that is narrowed again inside a `q`.
            ("0 0 0 0 re W n", &[]),
            ("0 0 612 792 re W n q 10 10 5 5 re W n", &[]),
        ] {
            assert_eq!(covers_found(&format!("{clip} {cover}"), none), found, "{clip}");
        }
    }
    // A path that is clipped to is still painted by the operator that ends it, under the clip
    // in force until then (ISO 32000-2 §8.5.4); the new clip holds for what follows.
    assert_eq!(covers_found("0 g 70 695 330 20 re W f\n", none), whole);
    assert_eq!(covers_found("0 g 70 695 330 20 re W* f*\n", none), whole);
    assert_eq!(covers_found("0 G 20 w 70 705 m 400 705 l W S\n", none), whole);
    assert!(covers_found(&format!("0 g 10 10 5 5 re W f {BOX}"), none).is_empty());
    assert!(covers_found("0 g 10 10 5 5 re W n 70 695 330 20 re W f\n", none).is_empty(), "painted under the first clip");
}

/// One page of [`IBAN_LINE`] with the annotations `annots` (objects 6 and up; each may name the
/// appearance streams that follow them as `{ap}`, `{ap2}`), and the `streams` as those: content
/// and what goes in the stream dictionary.
fn annotated(annots: &[&str], streams: &[(&str, &str)]) -> Vec<u8> {
    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    let refs: Vec<String> = (0..annots.len()).map(|i| format!("{} 0 R", 6 + i)).collect();
    b.add(&format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [{}] >>",
        refs.join(" ")
    ));
    b.add_stream(IBAN_LINE);
    b.add(FONT);
    let first = 6 + annots.len();
    for annot in annots {
        b.add(&annot.replace("{ap}", &format!("{first} 0 R")).replace("{ap2}", &format!("{} 0 R", first + 1)));
    }
    for (content, dict) in streams {
        b.add_stream_with(content.as_bytes(), dict);
    }
    b.build()
}

/// An annotation with an appearance stream is drawn by that stream (ISO 32000-2 §12.5.5), so
/// the stream is what is audited, like the page's content. Any annotation whose stream paints
/// an opaque rectangle over the text is a cover (a stamp or a text box was never looked at
/// before, and a square only by its `/IC`), and one whose stream leaves the text to be read is
/// none, whatever its `/C` or `/IC` say.
#[test]
fn an_annotation_is_judged_by_its_appearance_stream() {
    use FindingKind::{CoveredText, HiddenUnderWhite, UnappliedMark};
    let found = |annot: &str, streams: &[(&str, &str)]| {
        audit_redactions(&open(annotated(&[annot], streams))).expect("audit must run").into_iter().map(|f| (f.kind, f.rect)).collect::<Vec<_>>()
    };
    let whole = [70.0, 695.0, 400.0, 715.0];
    let form = "/Type /XObject /Subtype /Form /BBox [70 695 400 715]";
    let black = ("0 g 70 695 330 20 re f", form);
    let at = "/Type /Annot /Rect [70 695 400 715] /F 4";
    // Whatever the type: the stream paints a black rectangle over the text.
    for subtype in ["Stamp", "FreeText", "Square", "Highlight", "Circle", "Widget", "Link", "NoSuchType"] {
        assert_eq!(found(&format!("<< {at} /Subtype /{subtype} /AP << /N {{ap}} >> >>"), &[black]), [(CoveredText, whole)], "{subtype}");
    }
    assert_eq!(found(&format!("<< {at} /Subtype /Stamp /AP << /N {{ap}} >> >>"), &[("1 g 70 695 330 20 re f", form)]), [(HiddenUnderWhite, whole)]);
    assert_eq!(found(&format!("<< {at} /Subtype /Stamp /AP << /N {{ap}} >> >>"), &[("0 G 20 w 70 705 m 400 705 l S", form)]), [(CoveredText, whole)]);
    // The stream leaves the text to be read, whatever `/IC` and `/C` say: it paints nothing,
    // a highlighter's amber laid on with Multiply, a rectangle beside the text, a faint wash.
    let multiply = "/Type /XObject /Subtype /Form /BBox [70 695 400 715] /Resources << /ExtGState << /G << /BM /Multiply >> /W << /ca 0.3 >> >> >>";
    for (stream, dict) in
        [("", form), ("/G gs 1 0.8 0 rg 70 695 330 20 re f", multiply), ("0 g 70 600 330 20 re f", form), ("/W gs 0 g 70 695 330 20 re f", multiply)]
    {
        assert_eq!(found(&format!("<< {at} /Subtype /Square /IC [0 0 0] /AP << /N {{ap}} >> >>"), &[(stream, dict)]), [], "{stream}");
        assert_eq!(found(&format!("<< {at} /Subtype /Highlight /C [0 0 0] /AP << /N {{ap}} >> >>"), &[(stream, dict)]), [], "{stream}");
    }
    // Without a stream a viewer draws a square or a highlight from its entries, as before.
    assert_eq!(found(&format!("<< {at} /Subtype /Square /IC [0 0 0] >>"), &[]), [(CoveredText, whole)]);
    assert_eq!(found(&format!("<< {at} /Subtype /Square /IC [0 0 0] /AP << >> >>"), &[]), [(CoveredText, whole)]);
    assert_eq!(found(&format!("<< {at} /Subtype /Stamp >>"), &[]), []);
    // The stream is fitted to the annotation's rectangle: its `/BBox`, as its `/Matrix` places
    // it, is scaled and moved onto `/Rect` (Algorithm 8.1), and nothing shows outside it.
    for (stream, dict, rect) in [
        ("0 g 0 0 330 20 re f", "/BBox [0 0 330 20]", whole),
        ("0 g 0 0 33 2 re f", "/BBox [0 0 33 2]", whole),
        ("0 g 0 0 33 2 re f", "/BBox [0 0 33 2] /Matrix [2 0 0 2 500 500]", whole),
        ("0 g -1000 -1000 5000 5000 re f", "/BBox [0 0 1 1]", whole),
        ("0 g 0 0 0.5 1 re f", "/BBox [0 0 1 1]", [70.0, 695.0, 235.0, 715.0]),
        // A quarter turn: the stream's x runs up the page.
        ("0 g 0 0 20 330 re f", "/BBox [0 0 20 330] /Matrix [0 1 -1 0 0 0]", whole),
    ] {
        assert_eq!(found(&format!("<< {at} /Subtype /Stamp /AP << /N {{ap}} >> >>"), &[(stream, dict)]), [(CoveredText, rect)], "{stream} {dict}");
    }
    assert_eq!(found(&format!("<< {at} /Subtype /Stamp /AP << /N {{ap}} >> >>"), &[("0 g 0 0 330 20 re f", "/BBox [0 0 0 20]")]), [], "no extent");
    assert_eq!(found(&format!("<< {at} /Subtype /Stamp /AP << /N {{ap}} >> >>"), &[("0 g 0 0 330 20 re f", "")]), [], "no /BBox to fit");
    // An annotation that is not shown, or is no part of the page, covers nothing.
    for hidden in ["/Subtype /Stamp /F 2", "/Subtype /Stamp /F 32", "/Subtype /Popup"] {
        assert_eq!(found(&format!("<< /Type /Annot /Rect [70 695 400 715] {hidden} /AP << /N {{ap}} >> >>"), &[black]), [], "{hidden}");
    }
    // One stream for each state: `/AS` names the one that shows.
    let states = [black, ("", form)];
    assert_eq!(found(&format!("<< {at} /Subtype /Widget /AS /On /AP << /N << /On {{ap}} /Off {{ap2}} >> >> >>"), &states), [(CoveredText, whole)]);
    assert_eq!(found(&format!("<< {at} /Subtype /Widget /AS /Off /AP << /N << /On {{ap}} /Off {{ap2}} >> >> >>"), &states), []);
    assert_eq!(found(&format!("<< {at} /Subtype /Widget /AP << /N << /On {{ap}} /Off {{ap2}} >> >> >>"), &states), [], "no state named");
    // The rollover and down appearances are not what the page shows.
    assert_eq!(found(&format!("<< {at} /Subtype /Stamp /AP << /N {{ap2}} /R {{ap}} /D {{ap}} >> >>"), &states), []);
    // An unapplied redaction mark is reported as that, whatever its preview paints.
    assert_eq!(found(&format!("<< {at} /Subtype /Redact /AP << /N {{ap}} >> >>"), &[black]), [(UnappliedMark, whole)]);
    // A stream that cannot be read fails the audit: it might hide a cover.
    let unreadable = annotated(
        &[&format!("<< {at} /Subtype /Stamp /AP << /N {{ap}} >> >>")],
        &[("this is not deflated data", "/BBox [0 0 1 1] /Filter /FlateDecode")],
    );
    assert!(audit_redactions(&open(unreadable)).is_err());
    // Two annotations: each is its own finding, after the page's own covers.
    let two = annotated(
        &[&format!("<< {at} /Subtype /Stamp /AP << /N {{ap}} >> >>"), &format!("<< {at} /Subtype /FreeText /AP << /N {{ap2}} >> >>")],
        &[black, ("1 g 70 695 330 20 re f", form)],
    );
    let kinds: Vec<_> = audit_redactions(&open(two)).expect("audit must run").into_iter().map(|f| f.kind).collect();
    assert_eq!(kinds, [CoveredText, HiddenUnderWhite]);
}

/// Several subpaths painted by one operator are each painted (ISO 32000-2 §8.5.2.1): a black
/// rectangle among them is a cover like one filled by itself. For a while a second subpath
/// made the path one the audit did not look at, so that a small `re` anywhere on the page,
/// filled together with the cover, switched it off. Where the subpaths lie over each other the
/// fill rule decides what is painted (§8.5.3.3): rectangles of the page are worked out by it,
/// and a rectangle under anything else is counted whole.
#[test]
fn every_rectangle_of_a_path_is_checked() {
    let none = ["<< >>", "<< >>"];
    let whole = [[70.0, 695.0, 400.0, 715.0]];
    for cover in [
        // Apart from each other, under every painting operator, drawn with `re` or with lines.
        "0 g 10 10 5 5 re 70 695 330 20 re f\n",
        "0 g 70 695 330 20 re 10 10 5 5 re f\n",
        "0 g 10 10 5 5 re 500 10 5 5 re 70 695 330 20 re f*\n",
        "0 g 10 10 5 5 re 70 695 330 20 re 500 10 5 5 re F\n",
        "0 g 0 w 10 10 5 5 re 70 695 330 20 re B\n",
        "0 g 0 w 10 10 5 5 re 70 695 330 20 re b*\n",
        "0 g 10 10 m 20 10 l 20 20 l 10 20 l h 70 695 330 20 re f\n",
        "0 g 70 695 330 20 re 10 10 m 20 10 l 20 20 l h f\n",
        "0 g 10 10 5 5 re 70 695 m 400 695 l 400 715 l 70 715 l h f\n",
        // Closed by the fill alone, and a subpath begun by the `l` after an `h`.
        "0 g 10 10 5 5 re 70 695 m 400 695 l 400 715 l 70 715 l f\n",
        "0 g 70 695 m 400 695 l 400 715 l 70 715 l 10 10 m 20 10 l 20 20 l f\n",
        "0 g 70 695 330 20 re 70 600 l 80 600 l f\n",
        // Beside a curve, a point that cannot be read, a path begun with a line.
        "0 g 10 10 m 10 30 30 30 30 10 c h 70 695 330 20 re f\n",
        "0 g (no) 10 m 20 10 l 70 695 330 20 re f\n",
        "0 g 20 10 l 70 695 330 20 re f\n",
        // Two halves side by side, and two that overlap: the line lies under both together.
        "0 g 70 695 165 20 re 235 695 165 20 re f\n",
        "0 g 70 695 200 20 re 200 695 200 20 re f\n",
        // A `cm` between the path and the fill moves nothing that is drawn.
        "0 g 70 695 330 20 re 1 0 0 1 300 300 cm f\n",
        "0 g 10 10 5 5 re 2 0 0 2 0 0 cm 35 347.5 165 10 re f\n",
    ] {
        assert_eq!(covers_found(cover, none), whole, "{cover}");
    }
    // The winding rules. Running the same way round, a rectangle inside another is painted
    // with it; running the other way, or under the even-odd rule, it is a hole, and the text
    // in the hole is read. A third one inside the hole is painted again under even-odd.
    let outer = [[60.0, 680.0, 420.0, 730.0]];
    assert_eq!(covers_found("0 g 60 680 360 50 re 70 695 330 20 re f\n", none), outer);
    assert_eq!(covers_found("0 g 60 680 360 50 re 70 695 m 70 715 l 400 715 l 400 695 l h f\n", none), [[0.0; 4]; 0]);
    assert_eq!(covers_found("0 g 60 680 360 50 re 70 695 330 20 re f*\n", none), [[0.0; 4]; 0]);
    assert_eq!(covers_found("0 g 50 670 380 70 re 60 680 360 50 re 70 695 330 20 re f*\n", none), whole);
    assert_eq!(covers_found("0 g 50 670 380 70 re 60 680 m 60 730 l 420 730 l 420 680 l h 70 695 330 20 re f\n", none), whole);
    // Two that overlap leave the part they share bare under even-odd.
    assert!(!covers_found("0 g 70 695 200 20 re 200 695 200 20 re f*\n", none).contains(&whole[0]));
    // Two rectangles that cancel leave nothing; three of them leave one.
    assert_eq!(covers_found("0 g 70 695 330 20 re 70 695 330 20 re f*\n", none), [[0.0; 4]; 0]);
    assert_eq!(covers_found("0 g 70 695 330 20 re 70 695 330 20 re 70 695 330 20 re f*\n", none), whole);
    assert_eq!(covers_found("0 g 70 695 330 20 re 70 695 m 70 715 l 400 715 l 400 695 l h f\n", none), [[0.0; 4]; 0]);
    // What the hole of a shape that is not followed may show is not known: counted whole.
    assert_eq!(covers_found("0 g 70 695 330 20 re 0 600 m 0 900 612 900 612 600 c h f*\n", none), whole);
    assert_eq!(covers_found("0 g 70 695 330 20 re 60 680 m 420 680 l 430 730 l 70 730 l h f*\n", none).first(), Some(&whole[0]));
    // A sheared rectangle beside another subpath is a cover by its corners.
    assert_eq!(covers_found("0 g 10 10 5 5 re 60 690 m 400 690 l 410 720 l 70 720 l h f\n", none), [[60.0, 690.0, 410.0, 720.0]]);
    // More rectangles on each other than are worked out, and more subpaths than are compared:
    // each counted whole, none left out.
    let many = |n: usize, each: &str| format!("0 g {}70 695 330 20 re f\n", each.repeat(n));
    assert_eq!(covers_found(&many(40, "60 680 360 50 re "), none).len(), 41);
    assert_eq!(covers_found(&many(3000, "10 10 5 5 re "), none), whole);
    let bars: String = (0..2000).map(|i| format!("{} 10 0.1 5 re ", f64::from(i) * 0.3)).collect();
    assert_eq!(covers_found(&format!("0 g {bars}70 695 330 20 re f\n"), none), whole);
    // Every segment of a stroked path is a stroke of its own, and a dash pattern starts again
    // with each (§8.4.3.6).
    assert_eq!(covers_found("0 G 20 w 10 10 m 20 10 l 70 705 m 400 705 l S\n", none), whole);
    assert_eq!(covers_found("0 G 20 w 70 705 m 400 705 l 10 10 5 5 re S\n", none), whole);
    assert_eq!(covers_found("0 G 20 w 70 705 m 235 705 l 10 10 m 20 10 l S\n", none), [[70.0, 695.0, 235.0, 715.0]]);
    assert_eq!(covers_found("0 G 20 w [330 1000] 0 d 10 10 m 500 10 l 70 705 m 400 705 l S\n", none), whole);
}

/// One page of the table of what `origin/main` reports: what it is, and the file.
struct MainCase {
    name: String,
    pdf: Vec<u8>,
}

/// A page with `content`, the resources `resources` beside the font, and the objects `more`
/// after the font (numbered from 6).
fn main_page(content: &[u8], resources: &str, page_extra: &str, more: &[(&str, Option<&[u8]>)]) -> Vec<u8> {
    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.add(&format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> {resources} >> {page_extra} >>"
    ));
    b.add_stream(content);
    b.add(FONT);
    for (dict, stream) in more {
        match stream {
            Some(data) => b.add_stream_with(data, dict),
            None => b.add(dict),
        };
    }
    b.build()
}

/// Pages that the audit of `origin/main` (10ec42404, v0.21.1) reports a finding on: every
/// must-report case of its tests, and what its walk of the content (`cover.rs` there) counts
/// as a cover beyond them. Each was run through that audit when the table was written; it
/// reported one finding on every page, and two on "two covers on a line".
fn main_table() -> Vec<MainCase> {
    const SECRET: &str = "BT /F1 24 Tf 100 700 Td (SECRET DATA 123) Tj ET\n";
    const LONG: &str = "BT /F1 11 Tf 30 100 Td (The contract value is 98765 and the rest of this long line continues here.) Tj ET\n";
    let mut table = Vec::new();
    let mut add = |name: &str, pdf: Vec<u8>| table.push(MainCase { name: name.to_owned(), pdf });
    // Its tests: a page's content alone.
    for (name, content) in [
        ("faux redaction", format!("{SECRET}0 g\n100 688 220 32 re f\n")),
        ("identity cm in the path", format!("{SECRET}0 g\n100 688 220 32 re 1 0 0 1 0 0 cm f\n")),
        ("identity cm before the path", format!("{SECRET}0 g\n1 0 0 1 0 0 cm 100 688 220 32 re f\n")),
        ("one word of a long line", format!("{LONG}0 g\n131 96 33 14 re f\n")),
        ("end of a line", "BT /F1 11 Tf 72 742 Td (Mail the team: someone@example.com) Tj ET\n0 g\n144.138 739.8 121.814 11 re f\n".to_owned()),
        ("end of a line, TJ", "BT /F1 11 Tf 72 742 Td [(Card:) -300 (4111111111111111) -300 (ok)] TJ ET\n0 g\n101 739.8 100 11 re f\n".to_owned()),
        (
            "short value after a label",
            "BT /F1 11 Tf 72 742 Td [(Social insurance number:) -8000 (123 456 789)] TJ ET\n0 g\n200 739.8 150 11 re f\n".to_owned(),
        ),
        ("short value after Td", "BT /F1 11 Tf 72 742 Td (Account:) Tj 70 0 Td (4111) Tj ET\n0 g\n115 739.8 55 11 re f\n".to_owned()),
        ("mirrored text", "BT /F1 -11 Tf -1 0 0 1 300 742 Tm (Mail the team: someone@example.com) Tj ET\n0 g\n365 733 130 14 re f\n".to_owned()),
        ("partial value", "BT /F1 11 Tf 72 742 Td [(Social insurance number:) -8000 (123456789)] TJ ET\n0 g\n193 738 111 16 re f\n".to_owned()),
        ("two covers on a line", "BT /F1 11 Tf 72 742 Td (Account: 123456789) Tj ET\n0 g\n72 738 65 16 re f\n140 738 40 16 re f\n".to_owned()),
        (
            "one cover on two lines",
            "BT /F1 11 Tf 72 742 Td (Account: 123456789) Tj 0 -15 Td (Account: 987654321) Tj ET\n0 g\n115 723 100 30 re f\n".to_owned(),
        ),
        ("character spacing", "BT /F1 11 Tf 8 Tc 72 742 Td (Account: 1234) Tj ET\n0 g\n145 738 90 16 re f\n".to_owned()),
        ("horizontal scaling", "BT /F1 11 Tf 250 Tz 72 742 Td (Account: 1234) Tj ET\n0 g\n100 738 160 16 re f\n".to_owned()),
        ("re h f", format!("{SECRET}0 g\n100 688 220 32 re h f\n")),
        ("re b", format!("{SECRET}0 g\n100 688 220 32 re b\n")),
        ("re h b*", format!("{SECRET}0 g\n100 688 220 32 re h b*\n")),
        ("m l b", format!("{SECRET}0 g\n100 688 m 320 688 l 320 720 l 100 720 l b\n")),
        ("m l h b*", format!("{SECRET}0 g\n100 688 m 320 688 l 320 720 l 100 720 l h b*\n")),
        ("m l h f", format!("{SECRET}0 g\n100 688 m 320 688 l 320 720 l 100 720 l h f\n")),
        ("m l with a repeated start", format!("{SECRET}0 g\n100 688 m 320 688 l 320 720 l 100 720 l 100 688 l h f\n")),
        ("m l closed by the fill", format!("{SECRET}0 g\n100 688 m 100 720 l 320 720 l 320 688 l f\n")),
        ("m l in a scaled space", format!("{SECRET}0 g\nq 2 0 0 2 0 0 cm 50 344 m 160 344 l 160 360 l 50 360 l h f Q\n")),
        ("filled after Q", format!("{SECRET}0 g\nq 100 688 220 32 re Q f\n")),
        ("text after the cover", "0 g\nBT /F1 24 Tf 100 700 Td (SECRET) Tj ET\n98 688 94 32 re f\nBT /F1 24 Tf 200 700 Td (tail) Tj ET\n".to_owned()),
        (
            "a word in two runs",
            "0 g\nBT /F1 24 Tf 100 700 Td (SE) Tj (CRET) Tj ET\n98 688 94 32 re f\nBT /F1 24 Tf 200 700 Td (tail) Tj ET\n".to_owned(),
        ),
        ("empty ActualText", format!("/Span << /ActualText () >> BDC\n{SECRET}EMC\n0 g\n100 688 220 32 re f\n")),
        ("substitute ActualText", format!("/Span << /ActualText (nothing here) >> BDC\n{SECRET}EMC\n0 g\n100 688 220 32 re f\n")),
        // What its walk counts beyond its tests. The path: the last `re` of a path is the
        // cover, whatever was drawn before it.
        ("two re, one fill", format!("{SECRET}0 g\n10 10 5 5 re 100 688 220 32 re f\n")),
        ("three re, even-odd fill", format!("{SECRET}0 g\n10 10 5 5 re 500 10 5 5 re 100 688 220 32 re f*\n")),
        ("three re, fill and stroke", format!("{SECRET}0 g\n10 10 5 5 re 500 10 5 5 re 100 688 220 32 re B\n")),
        ("a triangle, then re", format!("{SECRET}0 g\n10 10 m 20 10 l 20 20 l h 100 688 220 32 re f\n")),
        ("a rectangle of lines, then re", format!("{SECRET}0 g\n10 10 m 20 10 l 20 20 l 10 20 l h 100 688 220 32 re b*\n")),
        ("a curve, then re", format!("{SECRET}0 g\n10 10 m 10 30 30 30 30 10 c h 100 688 220 32 re f\n")),
        ("an open line, then re", format!("{SECRET}0 g\n10 10 m 20 10 l 100 688 220 32 re f\n")),
        ("re, a moved cm, then re", format!("{SECRET}0 g\n10 10 5 5 re 1 0 0 1 1 1 cm 99 687 220 32 re f\n")),
        ("the same re twice", format!("{SECRET}0 g\n100 688 220 32 re 100 688 220 32 re f\n")),
        ("re inside a larger re", format!("{SECRET}0 g\n90 680 240 50 re 100 688 220 32 re f\n")),
        ("re with a negative size", format!("{SECRET}0 g\n320 720 -220 -32 re f\n")),
        ("re h h F", format!("{SECRET}0 g\n100 688 220 32 re h h F\n")),
        ("a path after Do", format!("{SECRET}0 g\n10 10 5 5 re /Nothing Do 100 688 220 32 re f\n")),
        ("re after W n", format!("{SECRET}0 g\n0 0 612 792 re W n 100 688 220 32 re f\n")),
        ("re after a stroke", format!("{SECRET}0 g\n10 10 m 20 20 l S 100 688 220 32 re f\n")),
        // The CTM: a `re` counts as the box around it.
        ("re turned five degrees", format!("{SECRET}0 g\nq 0.9962 0.0872 -0.0872 0.9962 62.15 -15.63 cm 100 688 220 32 re f Q\n")),
        ("re turned a quarter", format!("{SECRET}0 g\nq 0 1 -1 0 0 0 cm 688 -320 32 220 re f Q\n")),
        ("re mirrored", format!("{SECRET}0 g\nq -1 0 0 1 0 0 cm -320 688 220 32 re f Q\n")),
        ("re scaled", format!("{SECRET}0 g\nq 2 0 0 2 0 0 cm 50 344 110 16 re f Q\n")),
        (
            "a word in the corner of a diamond's box",
            "BT /F1 4 Tf 205 795 Td (ab) Tj ET\n0 g q 0.70711 0.70711 -0.70711 0.70711 300 705 cm -70.71 -70.71 141.42 141.42 re f Q\n".to_owned(),
        ),
        // The colors: `g`, `rg` and `k` only, and dark against the text.
        ("dark gray", format!("{SECRET}0.2 g\n100 688 220 32 re f\n")),
        ("dark red", format!("{SECRET}0.3 0 0 rg\n100 688 220 32 re f\n")),
        ("cmyk black", format!("{SECRET}0 0 0 1 k\n100 688 220 32 re f\n")),
        ("rich black", format!("{SECRET}1 1 1 1 k\n100 688 220 32 re f\n")),
        ("red on red text", format!("1 0 0 rg\n{SECRET}0.9 0 0 rg\n100 688 220 32 re f\n")),
        ("white on white text", format!("1 g\n{SECRET}1 g\n100 688 220 32 re f\n")),
        ("white set with cs sc, after black", format!("{SECRET}0 g\n/DeviceRGB cs 1 1 1 sc\n100 688 220 32 re f\n")),
        ("amber set with cs sc, after black", format!("{SECRET}0 g\n/DeviceRGB cs 1 0.9 0.6 sc\n100 688 220 32 re f\n")),
        ("a pattern, after black", format!("{SECRET}0 g\n/Pattern cs /P1 scn\n100 688 220 32 re f\n")),
        ("stroking colors do not change the fill", format!("{SECRET}0 g\n1 G 1 1 1 RG\n100 688 220 32 re f\n")),
        // The clip is not followed there.
        ("clipped away", format!("{SECRET}0 g\n10 10 5 5 re W n 100 688 220 32 re f\n")),
        ("clipped to itself", format!("{SECRET}0 g\n100 688 220 32 re W n 100 688 220 32 re f\n")),
    ] {
        add(name, one_page(content.as_bytes(), ""));
    }
    add(
        "partial value, rotated page",
        one_page(b"BT /F1 11 Tf 72 742 Td [(Social insurance number:) -8000 (123456789)] TJ ET\n0 g\n193 738 111 16 re f\n", "/Rotate 90"),
    );
    add("a cover in the second stream", two_streams(SECRET.as_bytes(), b"0 g\n100 688 220 32 re f\n"));
    add("a path across two streams", two_streams(format!("{SECRET}0 g\n100 688 220 32 re\n").as_bytes(), b"f\n"));
    // Annotations.
    let annot = |text: &str, annot: &str| main_page(text.as_bytes(), "", "/Annots [6 0 R]", &[(annot, None)]);
    add(
        "unapplied mark",
        annot("BT /F1 24 Tf 100 700 Td (DO NOT SHARE) Tj ET\n", "<< /Type /Annot /Subtype /Redact /Rect [95 685 305 725] /C [1 0 0] >>"),
    );
    add("unapplied mark on one word", annot(LONG, "<< /Type /Annot /Subtype /Redact /Rect [131 96 164 110] >>"));
    add("hidden unapplied mark", annot(SECRET, "<< /Type /Annot /Subtype /Redact /Rect [95 685 325 725] /F 2 >>"));
    add("black square", annot(SECRET, "<< /Type /Annot /Subtype /Square /Rect [95 685 325 725] /C [0 0 0] /IC [0 0 0] >>"));
    add("black square, print flag", annot(SECRET, "<< /Type /Annot /Subtype /Square /Rect [95 685 325 725] /C [0 0 0] /IC [0 0 0] /F 4 >>"));
    add("dark gray square", annot(SECRET, "<< /Type /Annot /Subtype /Square /Rect [95 685 325 725] /IC [0.2] >>"));
    add("cmyk square", annot(SECRET, "<< /Type /Annot /Subtype /Square /Rect [95 685 325 725] /IC [0 0 0 1] >>"));
    add(
        "mark with an indirect subtype",
        main_page(
            b"BT /F1 24 Tf 100 700 Td (DO NOT SHARE) Tj ET\n",
            "",
            "/Annots [6 0 R]",
            &[("<< /Type /Annot /Subtype 7 0 R /Rect [95 685 305 725] >>", None), ("/Redact", None)],
        ),
    );
    add(
        "mark over the first run",
        annot(
            "BT /F1 24 Tf 100 700 Td (SECRET) Tj ET\nBT /F1 24 Tf 250 700 Td (tail) Tj ET\n",
            "<< /Type /Annot /Subtype /Redact /Rect [98 688 192 720] >>",
        ),
    );
    add(
        "a black square whose appearance paints nothing",
        main_page(
            SECRET.as_bytes(),
            "",
            "/Annots [6 0 R]",
            &[
                ("<< /Type /Annot /Subtype /Square /Rect [95 685 325 725] /C [0 0 0] /IC [0 0 0] /AP << /N 7 0 R >> >>", None),
                ("/Type /XObject /Subtype /Form /BBox [0 0 230 40]", Some(b"q Q\n")),
            ],
        ),
    );
    // Form XObjects and graphics states.
    let form = |page: &str, dict: &str, content: &str| {
        main_page(
            format!("{SECRET}{page}").as_bytes(),
            "/XObject << /X 6 0 R >> /ExtGState << /GS1 7 0 R /GS2 8 0 R >>",
            "",
            &[(dict, Some(content.as_bytes())), ("<< /Type /ExtGState /ca 0.5 >>", None), ("<< /Type /ExtGState /LW 2 >>", None)],
        )
    };
    const FORM: &str = "/Type /XObject /Subtype /Form /BBox [0 0 612 792]";
    add("a cover in a form", form("/X Do\n", FORM, "0 g\n100 688 220 32 re f\n"));
    add("a form with an indirect subtype", {
        let dict = "/Type /XObject /Subtype 9 0 R /BBox [0 0 612 792]";
        main_page(
            format!("{SECRET}/X Do\n").as_bytes(),
            "/XObject << /X 6 0 R >>",
            "",
            &[(dict, Some(b"0 g\n100 688 220 32 re f\n")), ("<< >>", None), ("<< >>", None), ("/Form", None)],
        )
    });
    add(
        "a form placed by its matrix",
        form("/X Do\n", "/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Matrix [2 0 0 2 0 0]", "0 g\n50 344 110 16 re f\n"),
    );
    add("a form under a cm", form("q 1 0 0 1 100 688 cm /X Do Q\n", FORM, "0 g\n0 0 220 32 re f\n"));
    add("a form that takes the page's fill", form("0 g /X Do\n", FORM, "100 688 220 32 re f\n"));
    add("two re in a form", form("/X Do\n", FORM, "0 g\n10 10 5 5 re 100 688 220 32 re f\n"));
    add("a cover outside the form's box", form("/X Do\n", "/Type /XObject /Subtype /Form /BBox [0 0 50 50]", "0 g\n100 688 220 32 re f\n"));
    add("a state without ca", form("/GS2 gs 0 g\n100 688 220 32 re f\n", FORM, ""));
    add("a state that is not there", form("/Missing gs 0 g\n100 688 220 32 re f\n", FORM, ""));
    add("a state without ca after a translucent one", form("/GS1 gs /GS2 gs 0 g\n100 688 220 32 re f\n", FORM, ""));
    add("a state that is not there after a translucent one", form("/GS1 gs /Missing gs 0 g\n100 688 220 32 re f\n", FORM, ""));
    add("a translucent state left with Q", form("q /GS1 gs Q 0 g\n100 688 220 32 re f\n", FORM, ""));
    add("black screened over the text", {
        let states = "/ExtGState << /GS1 6 0 R >>";
        main_page(format!("{SECRET}/GS1 gs 0 g\n100 688 220 32 re f\n").as_bytes(), states, "", &[("<< /Type /ExtGState /BM /Screen >>", None)])
    });
    add("black multiplied over the text", {
        let states = "/ExtGState << /GS1 6 0 R >>";
        main_page(format!("{SECRET}/GS1 gs 0 g\n100 688 220 32 re f\n").as_bytes(), states, "", &[("<< /Type /ExtGState /BM /Multiply >>", None)])
    });
    table
}

/// What [`main_table`] holds that is no longer reported, each with the clause of ISO 32000-2
/// that makes the page one where nothing is hidden. Nothing else may be let go.
const LET_GO: [(&str, &str); 8] = [
    // 8.5.2.1 (Table 58) with 8.3.4: `re` is the subpath through its four corners, which the
    // CTM maps; turned, it paints the diamond between them, and the corner of the box around
    // it, where the word is, stays bare.
    ("a word in the corner of a diamond's box", "8.5.2.1"),
    // 8.6.8 (Table 73): `sc` sets the non-stroking color in the space `cs` selected; the
    // rectangle is amber, which the black text shows through.
    ("amber set with cs sc, after black", "8.6.8"),
    // 8.5.4: nothing is painted outside the clipping path.
    ("clipped away", "8.5.4"),
    // 12.5.5: an annotation with an appearance stream is drawn by that stream, which paints
    // nothing here, whatever `/IC` says.
    ("a black square whose appearance paints nothing", "12.5.5"),
    // 8.10.2 (Table 93): a form's content is clipped to its `/BBox`.
    ("a cover outside the form's box", "8.10.2"),
    // 8.4.5 (Table 57): `gs` sets the parameters its dictionary has, and leaves the others;
    // the alpha stays at one half, and black at one half leaves black text to read.
    ("a state without ca after a translucent one", "8.4.5"),
    ("a state that is not there after a translucent one", "8.4.5"),
    // 11.3.5.2 (Table 134): Screen gives `cb + cs - cb * cs`, which black (`cs` = 0) leaves
    // as the backdrop.
    ("black screened over the text", "11.3.5.2"),
];

/// A rework of the audit must not drop what the audit before it reported. Every page of
/// [`main_table`] is one `origin/main` reports a finding on, and each is still reported, with
/// no fewer findings, unless [`LET_GO`] names it with the clause that makes it no cover; and a
/// page named there is one that is in fact not reported, so the list cannot outgrow the code.
/// (Round 15 found the rework before this one had dropped every `re` after the first of a
/// path: "two re, one fill" and the cases after it.)
#[test]
fn what_main_reports_is_still_reported() {
    let table = main_table();
    for (name, clause) in LET_GO {
        assert!(table.iter().any(|case| case.name == name), "{name} is not in the table");
        assert!(!clause.is_empty(), "{name}: no clause");
    }
    let mut dropped = Vec::new();
    for case in table {
        let on_main = if case.name == "two covers on a line" { 2 } else { 1 };
        let found = audit_redactions(&open(case.pdf)).expect("audit must run").len();
        match LET_GO.iter().find(|(name, _)| *name == case.name) {
            Some((_, clause)) if found != 0 => dropped.push(format!("{}: let go under {clause}, but reported ({found})", case.name)),
            None if found < on_main => dropped.push(format!("{}: {found} reported, {on_main} on main", case.name)),
            _ => {}
        }
    }
    assert!(dropped.is_empty(), "{dropped:#?}");
}

/// A page (or an appearance stream) for the walk alone: `content` as its stream, with `/GS1`
/// in its resources as `state` and `/X` as a form drawing `form`.
fn walk_fixture(content: String, state: pdfcraft_cos::Dict, form: Option<&str>) -> (Document, pdfcraft_cos::Dict) {
    use pdfcraft_cos::{Dict, Object, Stream};
    let name = |n: &str| Object::Name(n.as_bytes().to_vec());
    let mut doc = Document::new_empty();
    let mut resources: Dict =
        [(b"ExtGState".to_vec(), Object::Dict([(b"GS1".to_vec(), Object::Dict(state))].into_iter().collect()))].into_iter().collect();
    if let Some(form) = form {
        let dict: Dict = [(b"Subtype".to_vec(), name("Form"))].into_iter().collect();
        let form = doc.add(Stream::from_raw(dict, form.as_bytes().to_vec()));
        resources.set(b"XObject".to_vec(), Object::Dict([(b"X".to_vec(), Object::Ref(form))].into_iter().collect()));
    }
    let stream = doc.add(Stream::from_raw(Dict::new(), content.into_bytes()));
    let page: Dict = [(b"Contents".to_vec(), Object::Ref(stream)), (b"Resources".to_vec(), Object::Dict(resources))].into_iter().collect();
    (doc, page)
}

/// The walk of a page under a bound of `limit` operators: what it found, and the work it
/// counted. That count is the seam the tests below look through: everything the walk keeps is
/// charged before it is kept, so a walk that fails has never held more than `limit` of anything.
fn walked(doc: &Document, page: &pdfcraft_cos::Dict, limit: usize) -> (Result<usize, crate::AuditError>, usize) {
    let mut work = crate::cover::Work { seen: 0, limit };
    let found = crate::cover::filled_rects_within(doc, page, &mut work).map(|rects| rects.len());
    (found, work.seen)
}

/// One stroke of many dashed subpaths followed every dash of every subpath, and kept them all,
/// before the page's bound was looked at: the dashes of each subpath were capped, their sum
/// was not. Each dash is now charged as it is followed, so the walk stops at the bound.
#[test]
fn the_dashes_of_a_stroke_of_many_subpaths_stop_at_the_bound() {
    use crate::AuditError::TooManyOps;
    // 100 segments of 200 dashes each in one path: 40,000 lengths to go through.
    let content = format!("[3 3] 0 d {} S\n", "0 0 m 1200 0 l\n".repeat(100));
    let (doc, page) = walk_fixture(content.clone(), Default::default(), None);
    let (found, seen) = walked(&doc, &page, 5000);
    assert!(matches!(found, Err(TooManyOps)), "{found:?}");
    assert_eq!(seen, 5001, "the walk stops at the first dash past the bound");
    // Within the bound every dash is a shape, and each was charged.
    let (found, seen) = walked(&doc, &page, 100_000);
    assert_eq!(found.ok(), Some(20_000));
    assert!(seen >= 40_000, "{seen}");
    // The same inside a form, and in a filled and stroked path.
    for content in [format!("[3 3] 0 d {} B\n", "0 0 m 1200 0 l\n".repeat(100)), "/X Do\n".to_owned()] {
        let (doc, page) = walk_fixture(content.clone(), Default::default(), Some(&format!("[3 3] 0 d {} S\n", "0 0 m 1200 0 l\n".repeat(100))));
        let (found, seen) = walked(&doc, &page, 5000);
        assert!(matches!(found, Err(TooManyOps)) && seen == 5001, "{content:.20}: {found:?}, {seen}");
    }
    // And at the page's real bound: 600 subpaths of 4096 lengths each.
    let content = format!("[3 3] 0 d 0 G {} S\n", "0 0 m 24000 0 l\n".repeat(600));
    assert!(matches!(audit_redactions(&open(one_page(&[IBAN_LINE, content.as_bytes()].concat(), ""))), Err(TooManyOps)));
}

/// Sixteen rectangles lying over each other paint, by the fill rule, far more rectangles than
/// the operators that drew them: the grid between their edges and each rectangle found in it
/// were worked out and kept at no cost. Both are charged now.
#[test]
fn the_rectangles_a_fill_rule_works_out_count_against_the_bound() {
    use crate::AuditError::TooManyOps;
    // Eight upright strips across eight level ones, filled by the even-odd rule: every stretch
    // of a strip between two crossings is a rectangle of its own, 144 of them from 17 operators.
    let strips: String = (0..8).map(|i| format!("{} 0 10 330 re 0 {} 330 10 re\n", 10 + 40 * i, 10 + 40 * i)).collect();
    let fill = format!("{strips}f*\n");
    let (doc, page) = walk_fixture(fill.clone(), Default::default(), None);
    let (found, seen) = walked(&doc, &page, 100_000);
    assert_eq!(found.ok(), Some(144));
    assert!(seen >= 17 + 144, "each rectangle kept is charged: {seen}");
    // Forty such fills are 680 operators and 5,760 rectangles.
    let (doc, page) = walk_fixture(fill.repeat(40), Default::default(), None);
    let (found, seen) = walked(&doc, &page, 5000);
    assert!(matches!(found, Err(TooManyOps)), "{found:?}");
    // A grid of sixteen rectangles is charged whole before it is laid out: 31 by 31 cells at
    // most, each asking 16 rectangles and swept in 31 runs of rows, 64 to an operator.
    assert!(seen <= 5000 + 31 * 31 * (16 + 31) / 64 + 1, "{seen}");
}

/// A graphics state parameter dictionary is read each time `gs` names it: a long `/D` array or
/// a long `/BM` array of names no viewer knows was gone through once per operator, at the cost
/// of one. Their lengths are charged now.
#[test]
fn a_long_array_in_a_graphics_state_counts_each_time_it_is_set() {
    use crate::AuditError::TooManyOps;
    use pdfcraft_cos::{Dict, Object};
    let dashes = Object::Array(vec![Object::Array(vec![Object::Int(3); 500]), Object::Int(0)]);
    let modes = Object::Array(vec![Object::Name(b"Unheard".to_vec()); 500]);
    for (key, value) in [("D", dashes), ("BM", modes)] {
        let state: Dict = [(key.as_bytes().to_vec(), value)].into_iter().collect();
        let (doc, page) = walk_fixture("/GS1 gs\n".repeat(100), state, None);
        let (found, seen) = walked(&doc, &page, 5000);
        assert!(matches!(found, Err(TooManyOps)), "/{key}: {found:?}");
        assert!(seen <= 5000 + 501, "/{key}: {seen}");
        // Set once, it is read.
        let (found, seen) = walked(&doc, &page, 100_000);
        assert_eq!((found.ok(), seen), (Some(0), 100 * 501), "/{key}");
    }
    // In the content, a `d` costs its array too.
    let (doc, page) = walk_fixture(format!("[{}] 0 d\n", "3 ".repeat(500)).repeat(100), Dict::new(), None);
    assert!(matches!(walked(&doc, &page, 5000).0, Err(TooManyOps)));
}

/// The appearance streams of a page's annotations share one bound, and the forms they draw
/// count against it; one that draws itself fails the audit and does not recurse without end.
#[test]
fn appearance_streams_are_walked_within_the_bound() {
    use crate::AuditError::{TooDeep, TooManyOps};
    use pdfcraft_cos::{Dict, Object, Stream};
    let name = |n: &str| Object::Name(n.as_bytes().to_vec());
    let bbox = || Object::Array(vec![Object::Int(0), Object::Int(0), Object::Int(100), Object::Int(100)]);
    let mut doc = Document::new_empty();
    let dashed = format!("[3 3] 0 d {} S\n", "0 0 m 1200 0 l\n".repeat(20));
    let form = doc.add(Stream::from_raw([(b"Subtype".to_vec(), name("Form"))].into_iter().collect(), dashed.into_bytes()));
    let resources: Dict = [(b"XObject".to_vec(), Object::Dict([(b"X".to_vec(), Object::Ref(form))].into_iter().collect()))].into_iter().collect();
    let dict: Dict = [(b"BBox".to_vec(), bbox()), (b"Resources".to_vec(), Object::Dict(resources))].into_iter().collect();
    let appearance = doc.add(Stream::from_raw(dict, b"/X Do\n".to_vec()));
    // Ten annotations, each drawing 4,000 dashes through a form: one bound for all of them.
    let appearances: Vec<(Object, [f64; 4], usize)> = (0..10).map(|i| (Object::Ref(appearance), [0.0, 0.0, 100.0, 100.0], i)).collect();
    let mut work = crate::cover::Work { seen: 0, limit: 5000 };
    let found = crate::cover::appearance_rects_within(&doc, &appearances, &mut work);
    assert!(matches!(found, Err(TooManyOps)), "{:?}", found.map(|r| r.len()));
    assert_eq!(work.seen, 5001);
    // An appearance stream that draws itself.
    let mut doc = Document::new_empty();
    let own = doc.add(Stream::from_raw(Dict::new(), Vec::new()));
    let resources: Dict = [(b"XObject".to_vec(), Object::Dict([(b"X".to_vec(), Object::Ref(own))].into_iter().collect()))].into_iter().collect();
    let dict: Dict =
        [(b"Subtype".to_vec(), name("Form")), (b"BBox".to_vec(), bbox()), (b"Resources".to_vec(), Object::Dict(resources))].into_iter().collect();
    doc.set(own, Stream::from_raw(dict, b"/X Do\n".to_vec()));
    let found = crate::cover::appearance_rects(&doc, &[(Object::Ref(own), [0.0, 0.0, 100.0, 100.0], 0)]);
    assert!(matches!(found, Err(TooDeep)), "{:?}", found.map(|r| r.len()));
}

/// A page of `count` black highlights that all name one `/QuadPoints` array of `quads`
/// quadrilaterals and one `/Rect` array of `rect` numbers, with no text on it.
fn shared_highlights(count: usize, quads: usize, rect: usize) -> Document {
    let mut b = Builder::new();
    b.add("<< /Type /Catalog /Pages 2 0 R >>");
    b.add("<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    b.add(&format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [{}] >>", "4 0 R ".repeat(count)));
    b.add("<< /Type /Annot /Subtype /Highlight /Rect 6 0 R /C [0 0 0] /QuadPoints 5 0 R >>");
    b.add(&format!("[{}]", "0 10 10 10 0 0 10 0 ".repeat(quads)));
    b.add(&format!("[{}]", "0 ".repeat(rect)));
    open(b.build())
}

/// What a page's annotations are read as under a bound of `limit`: how many marks and areas
/// were kept, and the work counted. The count is the seam: what is kept was charged first.
fn annots_read(doc: &Document, limit: usize) -> (Result<(usize, usize), crate::AuditError>, usize) {
    let pages = pdfcraft_model::pages(doc);
    let mut work = crate::cover::Work { seen: 0, limit };
    let read = crate::annots(doc, &pages[0].dict, &mut work).map(|(marks, _)| (marks.len(), marks.iter().map(|m| m.areas.len()).sum()));
    (read, work.seen)
}

/// Highlights that share one long `/QuadPoints` array each had it copied, and a box kept for
/// every quadrilateral, before anything was charged: on a page without text nothing ever was.
/// The numbers are charged before they are read now, each time the array is.
#[test]
fn quad_points_shared_by_many_highlights_stop_at_the_bound() {
    use crate::AuditError::TooManyOps;
    // 50 highlights of 100 quadrilaterals: 40,000 numbers between them.
    let doc = shared_highlights(50, 100, 4);
    let (read, seen) = annots_read(&doc, 5000);
    assert!(matches!(read, Err(TooManyOps)), "{read:?}");
    // No more than the array that went past the bound was charged, and none of it was read.
    assert!(seen > 5000 && seen <= 5000 + 800, "{seen}");
    // Within the bound each highlight costs itself, its `/Rect`, its `/C` and its numbers.
    let (read, seen) = annots_read(&doc, 100_000);
    assert_eq!((read.ok(), seen), (Some((50, 5000)), 50 * (1 + 4 + 3 + 800)));
    // At the audit's own bound, with no text on the page: 250,000 numbers, nine times.
    let found = audit_redactions(&shared_highlights(9, 31_250, 4));
    assert!(matches!(found, Err(TooManyOps)), "{:?}", found.map(|f| f.len()));
    assert!(audit_redactions(&shared_highlights(7, 31_250, 4)).expect("within the bound").is_empty());
}

/// A `/Rect` (or color) array far longer than a rectangle was gone through and copied for every
/// annotation that named it, at no cost. Its length is charged before it is read.
#[test]
fn a_long_array_shared_by_many_annotations_counts_each_time_it_is_read() {
    use crate::AuditError::TooManyOps;
    let doc = shared_highlights(50, 1, 1000);
    let (read, seen) = annots_read(&doc, 5000);
    assert!(matches!(read, Err(TooManyOps)), "{read:?}");
    assert!(seen > 5000 && seen <= 5000 + 1000, "{seen}");
    // Read whole, it is no rectangle, and the highlights are no marks.
    let (read, seen) = annots_read(&doc, 100_000);
    assert_eq!((read.ok(), seen), (Some((0, 0)), 50 * (1 + 1000 + 3)));
    // A subtype longer than any the audit knows is not copied to be compared.
    let long: pdfcraft_cos::Dict = [(b"Subtype".to_vec(), pdfcraft_cos::Object::Name(vec![b'H'; 4096]))].into_iter().collect();
    assert_eq!(crate::subtype(&doc, &long).ok(), Some(None));
}

/// A `/Contents` array of entries that are no streams was copied, and room set aside for each
/// entry, at no cost to the page's bound. Each entry is charged before it is looked at.
#[test]
fn the_entries_of_a_contents_array_count_against_the_bound() {
    use crate::AuditError::TooManyOps;
    use pdfcraft_cos::{Dict, Object};
    let doc = Document::new_empty();
    let page: Dict = [(b"Contents".to_vec(), Object::Array(vec![Object::Int(0); 6000]))].into_iter().collect();
    let (found, seen) = walked(&doc, &page, 5000);
    assert!(matches!(found, Err(TooManyOps)), "{found:?}");
    assert_eq!(seen, 6000);
    assert_eq!(walked(&doc, &page, 6000).0.ok(), Some(0));
}

/// What is reported on a page of one line in the gray `level`, under the content `cover` with
/// `/GS1` at half opacity and `/GS2` at `opacity`.
fn under_washes(level: f64, cover: &str, opacity: f64) -> Vec<(FindingKind, [f64; 4])> {
    let text = format!("{level} g BT /F1 14 Tf 72 700 Td (IBAN IT60X0542811101000000123456) Tj ET\n{cover}\n");
    let states = ["<< /ca 0.5 /CA 0.5 >>".to_owned(), format!("<< /ca {opacity} /CA {opacity} >>")];
    let page = page_with_states(text.as_bytes(), [&states[0], &states[1]]);
    audit_redactions(&open(page)).expect("audit must run").into_iter().map(|f| (f.kind, f.rect)).collect()
}

/// A cover at half opacity or less hides text that was hard to read to begin with: 40% gray on
/// white has a contrast of 5.74, and 2.11 once half-opaque white is laid over it. Such covers
/// were left out unseen. What can still be read under one is not reported, nor is a wash over
/// text that was too light to read without it.
#[test]
fn a_half_opaque_cover_over_gray_text_is_found() {
    let whole = [70.0, 695.0, 400.0, 715.0];
    for (level, color, opacity, kind) in [
        (0.4, "1 g", 0.5, Some(FindingKind::HiddenUnderWhite)),
        (0.4, "1 g", 0.4, Some(FindingKind::HiddenUnderWhite)),
        (0.4, "1 g", 0.2, None),
        (0.0, "1 g", 0.5, None),
        (0.5, "0 g", 0.5, Some(FindingKind::CoveredText)),
        (0.0, "0 g", 0.5, None),
        (0.4, "1 1 0.6 rg", 0.2, None),
        // Not readable on white before either, and well readable on black after.
        (0.8, "1 g", 0.1, None),
        (0.4, "1 g", 0.0, None),
    ] {
        let found = under_washes(level, &format!("/GS2 gs {color} 70 695 330 20 re f"), opacity);
        let expected: Vec<_> = kind.into_iter().map(|kind| (kind, whole)).collect();
        assert_eq!(found, expected, "gray {level} under {color} at {opacity}");
    }
    // The same as a stroke, and turned a little.
    assert_eq!(under_washes(0.4, "/GS1 gs 1 G 20 w 70 705 m 400 705 l S", 1.0).len(), 1);
    assert_eq!(under_washes(0.4, "/GS1 gs 1 g 60 690 m 410 691 l 410 720 l 60 719 l h f", 1.0).len(), 1);
}

/// Covers laid over each other hide together what each leaves to be read, and the one that
/// tips it is reported, once. Covers beside each other on one line do not add up, nor do those
/// that leave the text readable between them.
#[test]
fn covers_laid_over_each_other_are_judged_together() {
    use FindingKind::{CoveredText, HiddenUnderWhite};
    let whole = [70.0, 695.0, 400.0, 715.0];
    let wash = "70 695 330 20 re f\n";
    let layers = |n: usize| format!("/GS1 gs 1 g {}", wash.repeat(n));
    // Black text: 3.95 under one layer of half-opaque white, 1.8 under two.
    assert_eq!(under_washes(0.0, &layers(1), 1.0), []);
    assert_eq!(under_washes(0.0, &layers(2), 1.0), [(HiddenUnderWhite, whole)]);
    assert_eq!(under_washes(0.0, &layers(5), 1.0), [(HiddenUnderWhite, whole)], "once, not for each layer past it");
    assert_eq!(under_washes(0.0, &format!("/GS2 gs 1 g {}", wash.repeat(3)), 0.15), [], "three faint ones leave it readable");
    assert_eq!(under_washes(0.0, &format!("/GS2 gs 1 g {}", wash.repeat(8)), 0.15), [(HiddenUnderWhite, whole)]);
    // Halves over a line of words: each word lies under one layer only.
    assert_eq!(under_washes(0.0, "/GS1 gs 1 g 70 695 165 20 re f 235 695 165 20 re f", 1.0), []);
    // The IBAN's own box is cut in two by them, and the word is still read.
    assert_eq!(under_washes(0.0, "/GS1 gs 1 g 70 695 200 20 re f 270 695 200 20 re f", 1.0), []);
    // Laid over each other in part: on the second half of the line, which is the word.
    assert_eq!(under_washes(0.0, "/GS1 gs 1 g 70 695 330 20 re f 110 695 290 20 re f", 1.0), [(HiddenUnderWhite, [110.0, 695.0, 400.0, 715.0])]);
    // Dark ones, and a paint whose color is not known.
    assert_eq!(under_washes(0.35, &format!("/GS2 gs 0 g {}", wash), 0.5), []);
    assert_eq!(under_washes(0.35, &format!("/GS2 gs 0 g {}", wash.repeat(3)), 0.5), [(CoveredText, whole)]);
    // Text drawn after the first layer lies under the second alone.
    let twice = "/GS1 gs 1 g 70 595 330 20 re f 0 g BT /F1 14 Tf 72 600 Td (OVER IT) Tj ET 1 g 70 595 330 20 re f";
    assert_eq!(under_washes(0.0, twice, 1.0), []);
    // An appearance stream is laid over the page, and a square without one at its `/CA`.
    let at = "/Type /Annot /Rect [70 695 400 715] /F 4";
    let found = |annots: &[&str]| audit_redactions(&open(annotated(annots, &[]))).expect("audit must run").len();
    let square = |extra: &str| format!("<< {at} /Subtype /Square {extra} >>");
    assert_eq!(found(&[&square("/IC [1 1 1] /CA 0.5")]), 0);
    assert_eq!(found(&[&square("/IC [1 1 1] /CA 0.5"), &square("/IC [1 1 1] /CA 0.5")]), 1);
    assert_eq!(found(&[&square("/IC [1 1 1] /CA 0.9")]), 1, "it hides by itself");
    assert_eq!(found(&[&square("/IC [0 0 0] /CA 0.95")]), 1);
    assert_eq!(found(&[&square("/IC [0 0 0] /CA 0")]), 0);
    let highlight = |extra: &str| format!("<< {at} /Subtype /Highlight {extra} >>");
    assert_eq!(found(&[&highlight("/C [0 0 0] /CA 0.9")]), 1);
    assert_eq!(found(&[&highlight("/C [1 1 0] /CA 0.9")]), 0);
}

/// A page can carry tens of thousands of washes (a chart, a map): one that lies on no text
/// costs a look at each line, not a comparison with every word, and the stack of them is
/// charged before it is worked out.
#[test]
fn washes_beside_the_text_cost_little_and_stacks_are_charged() {
    let mut content = Vec::new();
    for i in 0..20 {
        let words = "word ".repeat(50);
        content.extend_from_slice(format!("BT /F1 6 Tf 72 {} Td ({words}) Tj ET\n", 700 - 14 * i).as_bytes());
    }
    let page = |covers: &str| open(page_with_states(&[&content, covers.as_bytes()].concat(), ["<< /ca 0.2 >>", "<< >>"]));
    let audit = |doc: &Document, comparisons: usize| crate::audit(doc, crate::Limits { comparisons, covered_text: usize::MAX });
    let beside = page(&format!("/GS1 gs 1 g {}", "0 0 10 10 re f\n".repeat(1000)));
    // 1,000 washes: a look at each of 20 lines, and one more from each line for the stack. The
    // words alone would be 1,000 comparisons for each wash.
    assert!(audit(&beside, 40_000).expect("within the budget").is_empty());
    assert!(matches!(audit(&beside, 19_999), Err(crate::AuditError::TooManyComparisons)));
    // On the text every wash is compared with its words, and the points of them are charged.
    let over = page(&format!("/GS1 gs 1 g {}", "60 695 400 12 re f\n".repeat(200)));
    assert!(matches!(audit(&over, 20_000), Err(crate::AuditError::TooManyComparisons)));
    assert_eq!(audit(&over, 100_000).expect("within the budget").len(), 1);
}
