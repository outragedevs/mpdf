//! Scan & OCR ▸ Enhance ▸ Scanned document: clean up the pictures scanned pages are made of.
//!
//! Unlike Enhance ▸ Camera image, the page is not rendered and replaced: each scan image is
//! decoded, cleaned ([`crate::camera_clean::clean_samples`]) and written back **into the same
//! image object**, at the same size and in the same colour space. So everything else on the
//! page stays as it was: an invisible OCR text layer, comments, links, form fields, other
//! content, and the image's own soft mask, `/Interpolate` and other entries. A JPEG stays a JPEG
//! (at quality 90), any other grey or RGB image is stored losslessly (Flate), and a black and
//! white (1-bit) image stays 1-bit. An image several pages draw is cleaned once.
//!
//! A page is a scan when its pictures cover at least half of it (as for Recognize text); the
//! pictures each covering at least a tenth of the page are its scan. What is not cleaned is
//! reported, never skipped silently: pages that are no scan, and scan images in a form PdfCraft
//! can't rewrite yet (CMYK, indexed, JPEG 2000, JBIG2, CCITT fax, a stencil mask, a remapping
//! decode array, a scan drawn inside grouped Form artwork) or whose data is broken.
//!
//! Like Optimize, the work is a job: [`Session::scan_clean_job`] captures the document,
//! [`ScanCleanJob::run`] cleans anywhere (a worker thread), and [`Session::apply_scan_clean`]
//! makes the result one undoable step, "Enhance scanned file" (the name the Scan & OCR tool has).

mod deskew;

use pdfcraft_cos::{ObjRef, Object, Stream};

use crate::camera_clean::{CleanUp, MAX_LEVEL, clean_samples};
use crate::edit::check_permission;
use crate::{DocId, Edit, EditError, Session, guard, optimize};

pub use crate::camera_clean::DESPECKLE_FROM;

/// The JPEG quality a cleaned JPEG scan is written back at (as Enhance camera image).
const QUALITY: u8 = 90;
/// On a scanned page, an image covering at least this share of the page is part of the scan;
/// smaller ones (a logo or a signature pasted on) are left alone.
const PART_OF_SCAN: f64 = 0.1;
/// Why a scan drawn through grouped Form artwork stays as it is.
const IN_FORM: &str = "it is drawn inside grouped artwork (a form XObject), which can't be cleaned up yet";
/// Cumulative cap on encoded cleaned image streams held in memory during one scan-clean job
/// (1 GiB), preventing multi-hundred-page scan jobs from exhausting RAM on shared RDS hosts while
/// comfortably handling large multi-hundred-page colour scans.
const MAX_SCAN_CLEAN_BYTES: usize = 1 << 30;

/// How scanned pages are cleaned up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanCleanSettings {
    /// Background removal, 0 (off) … 100 (strongest), as Enhance camera image's clean-up level:
    /// the paper's illumination is evened out (fully from 50), so a grey, yellowed or unevenly lit
    /// background turns white; then the contrast is raised so faint strokes darken. Colour ink
    /// stays colour.
    pub level: u8,
    /// Edge shadow removal: shadows along the scan's edges (a book's gutter, a copier's dark
    /// border) are lightened to the paper next to them, line by line, before the level applies.
    pub edge_shadows: bool,
    /// Despeckle: isolated dark specks (dust, scanner noise), dark pixels with at most one dark
    /// neighbour, turn white.
    pub despeckle: bool,
    /// Deskew: straighten slightly tilted scanned pages (±8°) in place. Full-page scans with
    /// square pixels and no soft mask are rotated around their centre; already-straight pages are
    /// left untouched.
    pub deskew: bool,
}

impl ScanCleanSettings {
    /// The level `level` (capped at 100) with edge shadow removal (unless the level is 0), and
    /// despeckling from [`DESPECKLE_FROM`] as the camera tool does.
    pub fn at(level: u8) -> Self {
        let level = level.min(MAX_LEVEL);
        Self { level, edge_shadows: level > 0, despeckle: level >= DESPECKLE_FROM, deskew: false }
    }

    /// Straighten skewed scanned pages without changing paper brightness, shadows or specks.
    pub fn deskew_only() -> Self {
        Self { level: 0, edge_shadows: false, despeckle: false, deskew: true }
    }

    /// Whether only straightening (no colour, shadow or speck cleaning) is enabled.
    pub fn is_deskew_only(self) -> bool {
        self.deskew && self.level == 0 && !self.edge_shadows && !self.despeckle
    }

    /// Whether these settings change anything at all.
    pub fn changes_something(self) -> bool {
        self.level > 0 || self.edge_shadows || self.despeckle || self.deskew
    }
}

impl Default for ScanCleanSettings {
    fn default() -> Self {
        Self::at(50)
    }
}

/// What a clean-up did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScanCleanReport {
    /// Pages (0-based) whose scan was cleaned, in order.
    pub pages: Vec<usize>,
    /// Images rewritten. One drawn on several pages counts once.
    pub images: usize,
    /// Pages left alone because no picture covers most of them.
    pub not_scanned: Vec<usize>,
    /// Scan images left as they were, and why.
    pub skipped: Vec<SkippedImage>,
}

/// A scan image that was not cleaned.
#[derive(Clone, Debug, PartialEq)]
pub struct SkippedImage {
    /// The pages (0-based) that draw it, among those asked for.
    pub pages: Vec<usize>,
    /// Its resource name on the first of them.
    pub name: String,
    /// Why, in a sentence that follows "skipped because".
    pub reason: String,
}

/// One image to clean: its object, its name, the pages that draw it, and any reason it must not
/// be deskewed in place.
struct Target {
    object: ObjRef,
    name: String,
    pages: Vec<usize>,
    deskew_block: Option<&'static str>,
}

/// What cleaning scanned pages needs, independent of the session.
pub struct ScanCleanJob {
    cos: pdfcraft_cos::Document,
    targets: Vec<Target>,
    settings: ScanCleanSettings,
    /// The document's edit generation it was taken at: a result is for that state only.
    generation: u64,
    report: ScanCleanReport,
}

/// The cleaned images, ready for [`Session::apply_scan_clean`], and the report.
pub struct ScanCleaned {
    images: Vec<(ObjRef, Stream)>,
    deskew_only: bool,
    generation: u64,
    pub report: ScanCleanReport,
}

impl Session {
    /// Capture what cleaning up the scans on `pages` (0-based; empty = all) of document `id`
    /// needs. Errors when the document can't be changed (read-only, or its permissions forbid
    /// changes) or a page doesn't exist.
    pub fn scan_clean_job(&self, id: DocId, pages: &[usize], settings: ScanCleanSettings) -> Result<ScanCleanJob, EditError> {
        let doc = self.get(id).ok_or(EditError::NoDocument)?;
        if let Some(why) = &doc.read_only_reason {
            return Err(EditError::ReadOnly(why.clone()));
        }
        let editor = doc.editor.as_ref().ok_or_else(|| EditError::ReadOnly(String::new()))?;
        if let Some(p) = editor.cos.permissions() {
            check_permission(&Edit::EnhanceScan { images: Vec::new(), deskew_only: settings.is_deskew_only() }, &p)?;
        }
        let all = doc.info.pages.len();
        let mut wanted: Vec<usize> = if pages.is_empty() { (0..all).collect() } else { pages.to_vec() };
        if let Some(p) = wanted.iter().find(|p| **p >= all) {
            return Err(EditError::Invalid(format!("there is no page {}: the document has {all}", p.saturating_add(1))));
        }
        wanted.sort_unstable();
        wanted.dedup();
        let mut report = ScanCleanReport::default();
        let mut targets: Vec<Target> = Vec::new();
        // Form artwork already reported, and where in `report.skipped`.
        let mut forms_reported: Vec<(ObjRef, usize)> = Vec::new();
        // One O(N) walk of the page tree when deskew needs per-page `/Annots` checks.
        let cos_pages = if settings.deskew { pdfcraft_model::pages(&editor.cos) } else { Vec::new() };
        for &page in &wanted {
            let Some(info) = doc.info.pages.get(page) else { continue };
            // Ordinary images and scan-holding Forms are classified together, so a page that
            // mixes them gets its images cleaned and its Forms reported.
            let Some((images, forms, own_scan)) = crate::scan_pages::scan_parts(doc, page, info) else {
                report.not_scanned.push(page);
                continue;
            };
            let forms: Vec<_> = forms.into_iter().filter(|(_, share)| *share >= PART_OF_SCAN).collect();
            if !own_scan && forms.is_empty() {
                report.not_scanned.push(page);
                continue;
            }
            let has_forms = !forms.is_empty();
            // A scan drawn through a Form XObject is a scan all the same: say why it stays.
            for (form, _) in forms {
                let known = form.object.and_then(|o| forms_reported.iter().find(|(r, _)| *r == o)).and_then(|(_, k)| report.skipped.get_mut(*k));
                match known {
                    Some(s) if !s.pages.contains(&page) => s.pages.push(page),
                    Some(_) => {}
                    None => {
                        if let Some(o) = form.object {
                            forms_reported.push((o, report.skipped.len()));
                        }
                        report.skipped.push(SkippedImage { pages: vec![page], name: form.name, reason: IN_FORM.into() });
                    }
                }
            }
            let page_has_text = settings.deskew && !doc.text_lines(page).is_empty();
            let page_has_annots = settings.deskew && cos_pages.get(page).is_some_and(|p| page_has_annotations(&editor.cos, p));
            let scan_images: Vec<_> = images.into_iter().filter(|(_, share)| *share >= PART_OF_SCAN).collect();
            let multi_part = settings.deskew && (scan_images.len() > 1 || has_forms);
            for (image, share) in scan_images {
                let Some(object) = image.object else {
                    report.skipped.push(SkippedImage {
                        pages: vec![page],
                        name: image.name,
                        reason: "it is stored inside the page's resources rather than as an object of its own".into(),
                    });
                    continue;
                };
                let block = if page_has_text {
                    Some("its page already has a text layer (such as OCR text), which straightening would misalign")
                } else if page_has_annots {
                    Some("its page already has form fields, links or annotations, which straightening would misalign")
                } else if multi_part {
                    Some("the page's scan is split into multiple images, so straightening one part alone would distort the page")
                } else if settings.deskew {
                    placement_deskew_block(info, &image, share)
                } else {
                    None
                };
                match targets.iter_mut().find(|t| t.object == object) {
                    Some(t) => {
                        if t.deskew_block.is_none() {
                            t.deskew_block = block;
                        }
                        if !t.pages.contains(&page) {
                            t.pages.push(page);
                        }
                    }
                    None => targets.push(Target { object, name: image.name, pages: vec![page], deskew_block: block }),
                }
            }
        }
        // When deskewing, verify no other page (unselected, or a selected page where the image
        // appears only as a small reuse or inside a Form XObject) draws the same image object.
        if settings.deskew && !targets.is_empty() {
            let mut visited_forms = std::collections::HashSet::new();
            for page in 0..all {
                let is_selected = wanted.binary_search(&page).is_ok();
                let mut drawn_refs = std::collections::HashSet::new();
                for img in doc.page_images(page) {
                    let Some(obj) = img.object else { continue };
                    drawn_refs.insert(obj);
                    if img.is_form {
                        visited_forms.clear();
                        collect_form_xobject_refs(&editor.cos, obj, 0, &mut visited_forms, &mut drawn_refs);
                    }
                }
                for t in &mut targets {
                    if t.deskew_block.is_some() || !drawn_refs.contains(&t.object) {
                        continue;
                    }
                    if !is_selected {
                        t.deskew_block = Some("it is shared with another page that was not selected");
                    } else if !t.pages.contains(&page) {
                        t.deskew_block = Some("it is reused elsewhere in the document, where straightening would change another placement");
                    }
                }
            }
        }
        Ok(ScanCleanJob { cos: editor.cos.clone(), targets, settings, generation: doc.edit_generation(), report })
    }

    /// Write the images [`ScanCleanJob::run`] cleaned into document `id` as one undoable step,
    /// "Enhance scanned file" (none when nothing was cleaned), and return the report. Refused
    /// when the document changed since the job was taken.
    pub fn apply_scan_clean(&mut self, id: DocId, cleaned: ScanCleaned) -> Result<ScanCleanReport, EditError> {
        let doc = self.get(id).ok_or(EditError::NoDocument)?;
        if doc.edit_generation() != cleaned.generation {
            return Err(EditError::Invalid("the document changed while its scans were being cleaned up; nothing was changed, try again".into()));
        }
        if !cleaned.images.is_empty() {
            self.apply(id, Edit::EnhanceScan { images: cleaned.images, deskew_only: cleaned.deskew_only })?;
        }
        Ok(cleaned.report)
    }

    /// Enhance ▸ Scanned document in one call: [`Self::scan_clean_job`], run, then
    /// [`Self::apply_scan_clean`] (the CLI and agents use this).
    pub fn enhance_scanned_pages(&mut self, id: DocId, pages: &[usize], settings: ScanCleanSettings) -> Result<ScanCleanReport, EditError> {
        let job = self.scan_clean_job(id, pages, settings)?;
        let cleaned = job.run(|_, _| true)?;
        self.apply_scan_clean(id, cleaned)
    }
}

impl ScanCleanJob {
    /// The images to clean (one drawn on several pages counts once).
    pub fn total(&self) -> usize {
        self.targets.len()
    }

    /// Clean every scan image. `progress(done, total)` is called before each image; returning
    /// `false` stops with [`EditError::Cancelled`]. A panic is returned as an error, so a worker
    /// thread always reports back.
    pub fn run(self, mut progress: impl FnMut(usize, usize) -> bool) -> Result<ScanCleaned, EditError> {
        self.run_with_limit(&mut progress, MAX_SCAN_CLEAN_BYTES)
    }

    fn run_with_limit(self, progress: &mut dyn FnMut(usize, usize) -> bool, max_output_bytes: usize) -> Result<ScanCleaned, EditError> {
        guard(move || self.work_with_limit(progress, max_output_bytes))
            .map_err(|m| EditError::Invalid(format!("cleaning up the scans failed unexpectedly ({m})")))?
    }

    fn work_with_limit(self, progress: &mut dyn FnMut(usize, usize) -> bool, max_output_bytes: usize) -> Result<ScanCleaned, EditError> {
        let ScanCleanJob { cos, targets, settings, generation, mut report } = self;
        let total = targets.len();
        let mut images = Vec::new();
        let mut changed_pages: Vec<usize> = Vec::new();
        let mut accumulated_bytes: usize = 0;
        let limit_mib = (max_output_bytes >> 20).max(1);
        // One decoding allowance for the whole run, sized by the file.
        let mut budget = pdfcraft_cos::ImageBudget::new(&cos);
        for (done, target) in targets.into_iter().enumerate() {
            if !progress(done, total) {
                return Err(EditError::Cancelled);
            }
            let first_page = target.pages.first().copied().unwrap_or(0);
            let mut skip = |reason: String| report.skipped.push(SkippedImage { pages: target.pages.clone(), name: target.name.clone(), reason });
            match clean_image(&cos, target.object, target.deskew_block, settings, &mut budget) {
                Ok(Some(stream)) => {
                    let next = accumulated_bytes.checked_add(stream.raw.len());
                    if next.is_none_or(|n| n > max_output_bytes) {
                        return Err(EditError::ScanCleanMemoryLimit { limit_mib, page: first_page.saturating_add(1) });
                    }
                    if let Some(n) = next {
                        accumulated_bytes = n;
                    }
                    images.push((target.object, stream));
                    changed_pages.extend(target.pages.iter().copied());
                }
                Ok(None) => {
                    let msg =
                        if settings.is_deskew_only() { "it is already straight" } else { "it is already clean: nothing changes at these settings" };
                    skip(msg.into());
                }
                Err(reason) => skip(reason),
            }
        }
        changed_pages.sort_unstable();
        changed_pages.dedup();
        report.images = images.len();
        report.pages = changed_pages;
        report.skipped.sort_by_key(|s| s.pages.first().copied());
        Ok(ScanCleaned { images, deskew_only: settings.is_deskew_only(), generation, report })
    }
}

/// Whether `page` has any annotations (form fields, links, comments, stamps, etc.) in `/Annots`.
fn page_has_annotations(cos: &pdfcraft_cos::Document, page: &pdfcraft_model::Page) -> bool {
    let Some(annots) = page.dict.get(b"Annots").map(|a| cos.resolve(a)) else { return false };
    matches!(&*annots, Object::Array(a) if !a.is_empty())
}

/// Collect every XObject `ObjRef` reachable inside a drawn Form XObject (with cycle protection
/// and a depth limit) so images drawn through nested Forms are accounted for without false
/// positives on unused entries in shared `/Resources` dictionaries.
fn collect_form_xobject_refs(
    cos: &pdfcraft_cos::Document,
    form_ref: ObjRef,
    depth: usize,
    visited_forms: &mut std::collections::HashSet<ObjRef>,
    out: &mut std::collections::HashSet<ObjRef>,
) {
    if depth >= 16 || !visited_forms.insert(form_ref) {
        return;
    }
    let target = cos.get(form_ref);
    let Object::Stream(s) = &*target else { return };
    if s.dict.name(b"Subtype") != Some(b"Form") {
        return;
    }
    let Some(res) = s.dict.get(b"Resources").map(|r| cos.resolve(r)) else { return };
    let Some(res_dict) = res.as_dict() else { return };
    let Some(xobjs) = res_dict.get(b"XObject").map(|x| cos.resolve(x)) else { return };
    let Some(xdict) = xobjs.as_dict() else { return };
    for (_, val) in xdict.iter() {
        if let Object::Ref(r) = val {
            out.insert(*r);
            collect_form_xobject_refs(cos, *r, depth + 1, visited_forms, out);
        }
    }
}

/// Reason a raster placement cannot safely be deskewed in place, or `None` when it covers most
/// of the page unclipped with near-square, orthogonal pixels.
fn placement_deskew_block(info: &pdfcraft_render::PageInfo, image: &pdfcraft_edit::PageImage, share: f64) -> Option<&'static str> {
    if share < 0.5 || image.width == 0 || image.height == 0 {
        return Some("it is a partial strip of a page or stretched, so straightening it alone would distort the page");
    }
    // Check that CropBox / clipping paths expose essentially the whole raster, so rotating the
    // unclipped raster cannot push visible content outside the page's visible area.
    let [ix0, iy0, ix1, iy1] = image.rect;
    let drawn_area = (ix1 - ix0).max(0.0) * (iy1 - iy0).max(0.0);
    let [cx0, cy0, cx1, cy1] = info.crop.map(f64::from);
    let vis = image.visible_rect.unwrap_or(image.rect);
    let vis_w = (vis[2].min(cx1) - vis[0].max(cx0)).max(0.0);
    let vis_h = (vis[3].min(cy1) - vis[1].max(cy0)).max(0.0);
    let vis_area = vis_w * vis_h;
    if !drawn_area.is_finite() || drawn_area <= 1e-6 || vis_area < drawn_area * 0.98 {
        return Some("it is cropped or clipped on the page, so straightening could move content outside the visible area");
    }
    let [a, b, c, d, _, _] = image.matrix;
    let len_u = a.hypot(b);
    let len_v = c.hypot(d);
    if !len_u.is_finite() || !len_v.is_finite() || len_u <= 1e-6 || len_v <= 1e-6 {
        return Some("it is a partial strip of a page or stretched, so straightening it alone would distort the page");
    }
    let ortho = (a * c + b * d).abs() / (len_u * len_v);
    if ortho > 0.05 {
        return Some("it is a partial strip of a page or stretched, so straightening it alone would distort the page");
    }
    let scale_x = len_u / f64::from(image.width);
    let scale_y = len_v / f64::from(image.height);
    let aspect = (scale_x / scale_y).max(scale_y / scale_x);
    if !aspect.is_finite() || aspect > 1.15 {
        return Some("it is a partial strip of a page or stretched, so straightening it alone would distort the page");
    }
    None
}

/// Image `object` cleaned with `settings`: the new stream, `None` when nothing changes, or why it
/// can't be cleaned.
fn clean_image(
    cos: &pdfcraft_cos::Document,
    object: ObjRef,
    deskew_block: Option<&'static str>,
    settings: ScanCleanSettings,
    budget: &mut pdfcraft_cos::ImageBudget,
) -> Result<Option<Stream>, String> {
    let obj = cos.get(object);
    let Object::Stream(s) = &*obj else { return Err("it is not an image".into()) };
    if s.dict.name(b"Subtype") != Some(b"Image") {
        return Err("it is not an image".into());
    }
    // A colour-key mask names sample values to leave unpainted: cleaned samples would match others.
    if matches!(s.dict.get(b"Mask").map(|m| cos.resolve(m)).as_deref(), Some(Object::Array(_))) {
        return Err("it has a colour-key mask, which cleaning would change".into());
    }
    if settings.deskew {
        if s.dict.get(b"SMask").is_some() {
            return Err("it has a soft mask, which straightening would misalign".into());
        }
        if s.dict.get(b"Mask").is_some() {
            return Err("it has an explicit image mask, which straightening would misalign".into());
        }
        if let Some(reason) = deskew_block {
            return Err(reason.into());
        }
    }
    let optimize::Samples { width, height, components, data: orig_data, jpeg, bilevel, inverted } =
        optimize::decode_samples(cos, s, budget).map_err(|e| e.to_string())?;
    // Move `orig_data` directly when no pixel-cleaning pass runs (avoiding a full-page clone on
    // deskew-only runs), and release `orig_data` as soon as `clean_samples` finishes so deskew
    // never holds three full-resolution page buffers simultaneously.
    let (mut cleaned, mut changed) = if bilevel {
        if !settings.despeckle && !settings.deskew {
            return Err("it is black and white, which only Despeckle or Straighten changes, and both are off".into());
        }
        if settings.despeckle {
            let out = clean_samples(&orig_data, 1, width, height, CleanUp { level: 0, edge_shadows: false, despeckle: true })
                .ok_or("its samples don't match its size")?;
            let diff = out != orig_data;
            drop(orig_data);
            (out, diff)
        } else {
            (orig_data, false)
        }
    } else {
        if !settings.changes_something() {
            return Ok(None);
        }
        if settings.level > 0 || settings.edge_shadows || settings.despeckle {
            let how = CleanUp { level: settings.level, edge_shadows: settings.edge_shadows, despeckle: settings.despeckle };
            let out = clean_samples(&orig_data, components, width, height, how).ok_or("its samples don't match its size")?;
            let diff = out != orig_data;
            drop(orig_data);
            (out, diff)
        } else {
            (orig_data, false)
        }
    };
    if settings.deskew {
        match deskew::deskew_samples(&cleaned, components, width, height, bilevel) {
            deskew::DeskewOutcome::Straightened { data, .. } => {
                if !changed {
                    changed = data != cleaned;
                }
                cleaned = data;
            }
            deskew::DeskewOutcome::AlreadyStraight => {}
            deskew::DeskewOutcome::TooSmall => {
                if settings.is_deskew_only() || !changed {
                    return Err("it is too small to measure skew reliably".into());
                }
            }
            deskew::DeskewOutcome::NoConfidentSkew => {
                if settings.is_deskew_only() || !changed {
                    return Err("no reliable skew angle could be measured".into());
                }
            }
            deskew::DeskewOutcome::TooSkewed(_) => {
                return Err("its skew exceeds the ±8° straightening limit".into());
            }
            deskew::DeskewOutcome::WouldClipEdges => {
                return Err("straightening it would clip content near the edges".into());
            }
            deskew::DeskewOutcome::OutOfMemory => {
                return Err("not enough memory to straighten this image".into());
            }
        }
    }
    if !changed {
        return Ok(None);
    }
    let cleaned = optimize::Samples { width, height, components, data: cleaned, jpeg, bilevel, inverted };
    optimize::encode_samples(s, &cleaned, QUALITY).map(Some).ok_or_else(|| "it could not be written back".into())
}

/// [`Edit::EnhanceScan`]: put the cleaned images in place. Each object must still be an image.
pub(crate) fn write_back(doc: &mut pdfcraft_cos::Document, images: &[(ObjRef, Stream)]) -> Result<(), EditError> {
    for (object, stream) in images {
        let is_image = matches!(&*doc.get(*object), Object::Stream(s) if s.dict.name(b"Subtype") == Some(b"Image"));
        if !is_image {
            return Err(EditError::Invalid(format!("object {} is no longer an image; the scan was not changed", object.num)));
        }
        doc.set(*object, Object::Stream(stream.clone()));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
