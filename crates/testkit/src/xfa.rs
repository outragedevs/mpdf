//! XFA forms (`/AcroForm /XFA`), which mPDF neither lays out nor runs: fixtures for the tests that
//! check such a file opens, fills as an ordinary form where it has one, and keeps its packets.

use crate::Pdf;

/// The datasets packet a form's XFA data lives in, holding `data` (the children of `xfa:data`).
pub fn datasets(data: &str) -> String {
    format!("<xfa:datasets xmlns:xfa=\"http://www.xfa.org/schema/xfa-data/1.0/\"><xfa:data>{data}</xfa:data></xfa:datasets>")
}

/// The template packet of [`static_form`]: a subform `form1` with a text field `name` and a check
/// box `agree` on `page1`.
pub const STATIC_TEMPLATE: &str = "<template xmlns=\"http://www.xfa.org/schema/xfa-template/3.3/\"><subform name=\"form1\"><subform name=\"page1\"><field name=\"name\"/><field name=\"agree\"><ui><checkButton/></ui></field></subform></subform></template>";

/// A static XFA form: one page with an AcroForm text field `form1[0].page1[0].name[0]` and check
/// box `form1[0].page1[0].agree[0]`, and an `/XFA` array of a `template` packet
/// ([`STATIC_TEMPLATE`]) and a `datasets` packet holding `data` (objects 5 and 6).
pub fn static_form(data: &str) -> Vec<u8> {
    let datasets = datasets(data);
    Pdf::new()
        .obj("<< /Type /Catalog /Pages 2 0 R /AcroForm << /XFA [(template) 5 0 R (datasets) 6 0 R] /Fields [7 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv << /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >> >> >> >> >>")
        .obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        .obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Annots [9 0 R 10 0 R] >>")
        .stream("", "")
        .stream("", STATIC_TEMPLATE)
        .stream("", datasets)
        .obj("<< /T (form1[0]) /Kids [8 0 R] >>")
        .obj("<< /T (page1[0]) /Parent 7 0 R /Kids [9 0 R 10 0 R] >>")
        .obj("<< /Type /Annot /Subtype /Widget /FT /Tx /T (name[0]) /Parent 8 0 R /Rect [72 700 300 720] /P 3 0 R /DA (/Helv 10 Tf 0 g) /MK << /BC [0 0 0] >> >>")
        .obj("<< /Type /Annot /Subtype /Widget /FT /Btn /T (agree[0]) /Parent 8 0 R /Rect [72 660 84 672] /P 3 0 R /V /Off /AS /Off /MK << /BC [0 0 0] >> /AP << /N << /1 11 0 R /Off 11 0 R >> >> >>")
        .stream("/Type /XObject /Subtype /Form /BBox [0 0 12 12]", "")
        .build()
}

/// The template packet of [`dynamic_form`].
pub const DYNAMIC_TEMPLATE: &str = "<template xmlns=\"http://www.xfa.org/schema/xfa-template/3.3/\"><subform name=\"form1\" layout=\"tb\"><pageSet><pageArea name=\"Page1\"><contentArea w=\"8in\" h=\"10in\"/><medium stock=\"letter\"/></pageArea></pageSet><field name=\"name\" w=\"3in\" h=\"9mm\"><ui><textEdit/></ui></field></subform></template>";

/// A dynamic XFA form as files carry it: `/NeedsRendering true`, an AcroForm without fields, one
/// placeholder page ("Please wait..."), and the whole form as one XML Data Package stream
/// (object 5) of [`DYNAMIC_TEMPLATE`] and a datasets packet holding `data`.
pub fn dynamic_form(data: &str) -> Vec<u8> {
    let xdp = format!("<xdp:xdp xmlns:xdp=\"http://ns.adobe.com/xdp/\">{DYNAMIC_TEMPLATE}{}</xdp:xdp>", datasets(data));
    Pdf::new()
        .obj("<< /Type /Catalog /Pages 2 0 R /NeedsRendering true /AcroForm << /XFA 5 0 R /Fields [] >> >>")
        .obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        .obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>")
        .stream("", "BT /F1 12 Tf 72 700 Td (Please wait...) Tj ET")
        .stream("", xdp)
        .build()
}
