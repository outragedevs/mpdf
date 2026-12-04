//! The synthetic test PDF every run scrolls through.
//!
//! Written by hand, byte for byte, so the same page count always gives the same file: A4 pages
//! of standard-14 Helvetica text (referenced, not embedded), a ruled table, a gray filled
//! rectangle and a page number. Nothing in it comes from any product; it is generated on the
//! machine that runs the bench and never committed.

use std::fmt::Write as _;

/// A4 in PDF points.
const WIDTH: u32 = 595;
const HEIGHT: u32 = 842;
/// Text lines per page.
const LINES: u32 = 50;
const TABLE_ROWS: u32 = 6;
const TABLE_COLUMNS: u32 = 4;

/// Object numbers: 1 catalog, 2 page tree, 3 font, then a page and its content per page.
const FIRST_PAGE_OBJECT: u32 = 4;

/// The test PDF with `pages` pages. The bytes are identical for the same `pages`.
pub fn bench_pdf(pages: u32) -> Vec<u8> {
    let mut objects: Vec<String> = Vec::new();
    let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", page_object(i))).collect();
    objects.push("<< /Type /Catalog /Pages 2 0 R >>".into());
    objects.push(format!("<< /Type /Pages /Kids [{}] /Count {pages} >>", kids.join(" ")));
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into());
    for i in 0..pages {
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {WIDTH} {HEIGHT}] \
             /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
            page_object(i).saturating_add(1)
        ));
        let content = page_content(i.saturating_add(1));
        objects.push(format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()));
    }
    assemble(&objects)
}

fn page_object(index: u32) -> u32 {
    FIRST_PAGE_OBJECT.saturating_add(index.saturating_mul(2))
}

/// The content stream of page `number` (1-based).
fn page_content(number: u32) -> String {
    let mut s = String::new();
    // Gray band across the top. `write!` to a String cannot fail, so its results are ignored.
    let _ = writeln!(s, "0.85 g 40 790 515 32 re f 0 g");
    let _ = writeln!(s, "BT /F1 9 Tf 11 TL 48 776 Td");
    for line in 1..=LINES {
        let _ = writeln!(s, "(Page {number}, line {line}: the quick brown fox jumps over the lazy dog 0123456789.) '");
    }
    let _ = writeln!(s, "ET");
    table(&mut s, number);
    let _ = writeln!(s, "BT /F1 10 Tf 280 30 Td (Page {number}) Tj ET");
    s
}

/// A ruled table with a number in every cell, below the text.
fn table(s: &mut String, number: u32) {
    let (left, bottom, cell_w, cell_h) = (48u32, 60u32, 125u32, 24u32);
    let right = left + TABLE_COLUMNS * cell_w;
    let top = bottom + TABLE_ROWS * cell_h;
    let _ = writeln!(s, "0.5 w");
    for row in 0..=TABLE_ROWS {
        let y = bottom + row * cell_h;
        let _ = writeln!(s, "{left} {y} m {right} {y} l S");
    }
    for column in 0..=TABLE_COLUMNS {
        let x = left + column * cell_w;
        let _ = writeln!(s, "{x} {bottom} m {x} {top} l S");
    }
    let _ = writeln!(s, "BT /F1 9 Tf");
    for row in 0..TABLE_ROWS {
        for column in 0..TABLE_COLUMNS {
            let x = left + column * cell_w + 6;
            let y = top - (row + 1) * cell_h + 8;
            let _ = writeln!(s, "1 0 0 1 {x} {y} Tm ({number}.{row}.{column}) Tj");
        }
    }
    let _ = writeln!(s, "ET");
}

/// Header, numbered objects, cross-reference table and trailer.
fn assemble(objects: &[String]) -> Vec<u8> {
    let mut out = String::from("%PDF-1.7\n");
    let mut offsets = Vec::with_capacity(objects.len());
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        let _ = writeln!(out, "{} 0 obj\n{body}\nendobj", i + 1);
    }
    let xref = out.len();
    let _ = write!(out, "xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for offset in offsets {
        let _ = writeln!(out, "{offset:010} 00000 n ");
    }
    let _ = writeln!(out, "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF", objects.len() + 1);
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bench_pdf_has_the_pages_asked_for_and_is_deterministic() {
        let bytes = bench_pdf(200);
        let doc = lopdf::Document::load_mem(&bytes).unwrap();
        assert_eq!(doc.get_pages().len(), 200);
        assert_eq!(bytes, bench_pdf(200));
    }
}
