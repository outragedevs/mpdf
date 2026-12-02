//! Which pages are scans: pictures of a page, whose raster images (or a picture inside Form
//! artwork) cover most of it. Enhance ▸ Scanned document ([`crate::scan_clean`]) cleans these up.

use pdfcraft_render::PageInfo;

use crate::Document;

/// A page is a scan when its images cover at least this share of it.
const COVERED: f64 = 0.5;
/// A picture inside Form artwork is taken for a scan when it has at least this resolution over
/// the area the artwork covers (a quarter of the pixels a 72 dpi scan would have).
const MIN_FORM_DPI: f64 = 36.0;

/// A page that is a scan, classified in one pass: its raster images (larger than one pixel) and
/// the grouped Form artwork that holds a raster picture, each with the share of the page it
/// covers, when together they cover most of the page; `None` otherwise. The flag says whether the
/// raster images alone do. Enhance ▸ Scanned document cleans the images and
/// reports the Forms, which it can't clean yet, so a page mixing both gets both.
#[allow(clippy::type_complexity)]
pub(crate) fn scan_parts(
    doc: &Document,
    page: usize,
    info: &PageInfo,
) -> Option<(Vec<(pdfcraft_edit::PageImage, f64)>, Vec<(pdfcraft_edit::PageImage, f64)>, bool)> {
    let area = page_area(info)?;
    let editor = doc.editor.as_ref();
    let (mut images, mut forms) = (Vec::new(), Vec::new());
    let (mut own, mut covered) = (0.0, 0.0);
    for i in doc.page_images(page) {
        let Some(share) = share(info, area, &i) else { continue };
        if !i.is_form {
            if i.width > 1 && i.height > 1 {
                own += share;
                covered += share;
                images.push((i, share));
            }
        } else if let (Some(form), Some(editor)) = (i.object, editor)
            && holds_scan(&editor.cos, form, share * area)
        {
            covered += share;
            forms.push((i, share));
        }
    }
    (covered >= COVERED).then_some((images, forms, own >= COVERED))
}

/// Whether Form `form`, covering `points` square points of the page, draws a picture that could
/// be a scan of it: one with at least [`MIN_FORM_DPI`] over that area, not a logo inside a page
/// of vector artwork.
fn holds_scan(cos: &pdfcraft_cos::Document, form: pdfcraft_cos::ObjRef, points: f64) -> bool {
    let Some(picture) = crate::copy_image::picture_in_form(cos, form) else { return false };
    let obj = cos.get(picture);
    let pdfcraft_cos::Object::Stream(s) = &*obj else { return false };
    let px = |k: &[u8]| s.dict.int(k).unwrap_or(0).max(0) as f64;
    let per_point = MIN_FORM_DPI / 72.0;
    px(b"Width") * px(b"Height") >= points * per_point * per_point
}

/// The area of `info`'s crop box, when it is a usable one.
fn page_area(info: &PageInfo) -> Option<f64> {
    let [cx0, cy0, cx1, cy1] = info.crop.map(f64::from);
    let area = (cx1 - cx0) * (cy1 - cy0);
    (area.is_finite() && area > 0.0).then_some(area)
}

/// The share of the crop box (of area `area`) that `image` covers, when it is a number.
fn share(info: &PageInfo, area: f64, image: &pdfcraft_edit::PageImage) -> Option<f64> {
    let [cx0, cy0, cx1, cy1] = info.crop.map(f64::from);
    let r = image.visible_rect.unwrap_or(image.rect);
    let w = (r[2].min(cx1) - r[0].max(cx0)).max(0.0);
    let h = (r[3].min(cy1) - r[1].max(cy0)).max(0.0);
    let share = w * h / area;
    share.is_finite().then_some(share)
}
