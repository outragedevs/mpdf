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
    static_form_with(data, "")
}

/// [`static_form`] as an earlier PdfCraft laid it out: its AcroForm carries the layout's mark,
/// with `warnings` as what the layout recorded it left out.
pub fn laid_out_form(data: &str, warnings: &[&str]) -> Vec<u8> {
    let warnings: Vec<String> = warnings.iter().map(|w| format!("({w})")).collect();
    static_form_with(data, &format!("/PCXfaLayout << /Warnings [{}] >>", warnings.join(" ")))
}

/// [`laid_out_form`] as an earlier PdfCraft saved it for Adobe's viewers: the layout's mark and
/// `/NeedsRendering true` on the AcroForm together.
pub fn laid_out_form_needing_rendering(data: &str) -> Vec<u8> {
    static_form_with(data, "/PCXfaLayout << /Warnings [] >> /NeedsRendering true")
}

/// [`static_form`] with `extra` entries in its AcroForm dictionary.
fn static_form_with(data: &str, extra: &str) -> Vec<u8> {
    let datasets = datasets(data);
    Pdf::new()
        .obj(format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << {extra} /XFA [(template) 5 0 R (datasets) 6 0 R] /Fields [7 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv << /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >> >> >> >> >>"))
        .obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        .obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Annots [9 0 R 10 0 R] >>")
        .stream("", "")
        .stream("", STATIC_TEMPLATE)
        .stream("", datasets)
        .obj("<< /T (form1[0]) /Kids [8 0 R] >>")
        .obj("<< /T (page1[0]) /Parent 7 0 R /Kids [9 0 R 10 0 R] >>")
        .obj("<< /Type /Annot /Subtype /Widget /FT /Tx /T (name[0]) /Parent 8 0 R /Rect [72 700 300 720] /P 3 0 R /DA (/Helv 10 Tf 0 g) /MK << /BC [0 0 0] >> /AP << /N 12 0 R >> >>")
        .obj("<< /Type /Annot /Subtype /Widget /FT /Btn /T (agree[0]) /Parent 8 0 R /Rect [72 660 84 672] /P 3 0 R /V /Off /AS /Off /MK << /BC [0 0 0] >> /AP << /N << /1 11 0 R /Off 11 0 R >> >> >>")
        .stream("/Type /XObject /Subtype /Form /BBox [0 0 12 12]", "")
        .stream("/Type /XObject /Subtype /Form /BBox [0 0 228 20]", "")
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

/// The config packet Designer writes for a static form: `dynamicRender` forbidden.
pub const STATIC_CONFIG: &str =
    "<config xmlns=\"http://www.xfa.org/schema/xci/3.0/\"><acrobat><acrobat7><dynamicRender>forbidden</dynamicRender></acrobat7></acrobat></config>";

/// A static form as Designer can save it without any AcroForm field: the page is the form (it
/// draws "Name:"), the AcroForm has no fields and no `/NeedsRendering`, and the `/XFA` array holds
/// a config packet saying the form is static ([`STATIC_CONFIG`], object 5) and a template
/// (object 6).
pub fn static_form_without_fields() -> Vec<u8> {
    Pdf::new()
        .obj("<< /Type /Catalog /Pages 2 0 R /AcroForm << /XFA [(config) 5 0 R (template) 6 0 R] /Fields [] >> >>")
        .obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        .obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>")
        .stream("", "BT /F1 12 Tf 72 700 Td (Name:) Tj ET")
        .stream("", STATIC_CONFIG)
        .stream("", STATIC_TEMPLATE)
        .build()
}

/// A dynamic XFA form that also carries a fallback AcroForm: [`dynamic_form`]'s
/// `/NeedsRendering true` and XML Data Package stream (object 5), with a page drawing the fallback
/// form and its one text field `fallback`, holding "Ada" (object 6, its appearance object 7).
pub fn dynamic_form_with_fallback(data: &str) -> Vec<u8> {
    let xdp = format!("<xdp:xdp xmlns:xdp=\"http://ns.adobe.com/xdp/\">{DYNAMIC_TEMPLATE}{}</xdp:xdp>", datasets(data));
    Pdf::new()
        .obj("<< /Type /Catalog /Pages 2 0 R /NeedsRendering true /AcroForm << /XFA 5 0 R /Fields [6 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv << /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >> >> >> >> >>")
        .obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        .obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Annots [6 0 R] >>")
        .stream("", "")
        .stream("", xdp)
        .obj("<< /Type /Annot /Subtype /Widget /FT /Tx /T (fallback) /V (Ada) /Rect [72 700 300 720] /P 3 0 R /DA (/Helv 10 Tf 0 g) /AP << /N 7 0 R >> >>")
        .stream("/Type /XObject /Subtype /Form /BBox [0 0 228 20]", "BT 2 6 Td (Ada) Tj ET")
        .build()
}

/// [`static_form`] whose `/XFA` array holds a config packet saying `dynamicRender` is `required`
/// (Designer's dynamic form) in place of the template, without `/NeedsRendering`: fields of its
/// own, but a form that asks to be laid out from its template.
pub fn dynamic_config_form() -> Vec<u8> {
    let bytes = static_form("");
    let config = STATIC_CONFIG.replace("forbidden", "required");
    let template = STATIC_TEMPLATE;
    // Same length keeps the stream length and cross-reference offsets right: the config, the
    // shorter packet, is padded with spaces.
    let padded = format!("{config:<width$}", width = template.len());
    let text = String::from_utf8_lossy(&bytes).replacen(template, &padded, 1).replacen("(template) 5 0 R", "(config)   5 0 R", 1);
    text.into_bytes()
}
