//! Every place a person picks or drops an image refuses a GIF, PCX or JPEG 2000 file (formats
//! mPDF removed, why/removed-features.md) by its bytes, whatever its name, before using it, and
//! says so in the interface language. Create from images, Combine, Insert and opening are
//! covered in create.rs, editing.rs and the open worker's tests.

use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use pdfcraft_ui_egui::PdfCraftApp;

/// A one-pixel GIF.
const GIF: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;";

/// What every entry point says for `name`.
fn refusal(name: &str) -> String {
    format!("{name}: use a PNG, JPEG, TIFF or BMP image")
}

/// The GIF written under `name` (an allowed extension) in a fresh folder.
fn gif_named(name: &str) -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("mpdf-removed-images-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, GIF).unwrap();
    path
}

fn harness() -> Harness<'static, PdfCraftApp> {
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(|_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.open_bytes("form.pdf", None, include_bytes!("../data/form.pdf").to_vec()).unwrap();
        app
    });
    h.run_steps(4);
    h
}

fn toast(h: &Harness<'static, PdfCraftApp>) -> String {
    h.state().toast.clone().expect("a notice").0
}

fn unchanged(h: &Harness<'static, PdfCraftApp>) -> bool {
    let s = h.state();
    s.session.get(s.views[0].id).unwrap().can_undo().is_none()
}

/// Add image, Add image behind the text and an image field's picture share one picker, which
/// refuses before the edit.
#[test]
fn the_image_picker_refuses_a_removed_format_before_editing() {
    let mut h = harness();
    let gif = gif_named("photo.png");
    h.state_mut().save_override = Some(gif.to_string_lossy().into_owned());
    h.state_mut().add_image_dialog();
    h.run_steps(2);
    assert_eq!(toast(&h), refusal("photo.png"));
    assert!(unchanged(&h));
    h.state_mut().toast = None;
    h.state_mut().add_image_behind_dialog();
    h.run_steps(2);
    assert_eq!(toast(&h), refusal("photo.png"));
    h.state_mut().toast = None;
    h.state_mut().choose_field_image("anything");
    h.run_steps(2);
    assert_eq!(toast(&h), refusal("photo.png"));
    assert!(unchanged(&h));
}

/// Create custom stamp: the dialog doesn't open for a GIF, whatever it is called.
#[test]
fn a_new_custom_stamp_refuses_a_removed_format() {
    let mut h = harness();
    h.state_mut().start_custom_stamp("logo.png".into(), GIF.to_vec());
    h.run_steps(2);
    assert_eq!(toast(&h), refusal("logo.png"));
    assert_eq!(h.state().dialog, None);
    assert!(h.state().custom_stamps.is_empty());
}

/// Watermark, background and header & footer ▸ Browse… keep no file the marks can't use: a
/// refused replacement leaves no file at all, not the one chosen before, and OK waits for one.
#[test]
fn a_watermark_file_refuses_a_removed_format() {
    let mut h = harness();
    h.state_mut().execute("edit.watermark");
    h.run_steps(2);
    crate::support::outside_menus(&h, "File").click();
    h.run_steps(2);
    let gif = gif_named("logo.jpg");
    let letterhead = gif.with_file_name("letterhead.pdf");
    std::fs::write(&letterhead, include_bytes!("../data/form.pdf")).unwrap();
    h.state_mut().pick_override = Some(vec![letterhead.to_string_lossy().into_owned()]);
    h.get_by_label("Browse…").click();
    h.run_steps(3);
    assert_eq!(h.state().marks_draft.file.as_ref().map(|f| f.0.as_str()), Some("letterhead.pdf"));
    // OK waits while the letterhead is checked, off the UI thread.
    let ok_disabled = |h: &Harness<'static, PdfCraftApp>| h.get_by_role_and_label(egui::accesskit::Role::Button, "OK").accesskit_node().is_disabled();
    for _ in 0..500 {
        if !ok_disabled(&h) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        h.run_steps(1);
    }
    assert!(!ok_disabled(&h), "OK is ready once the pages are counted");
    h.state_mut().pick_override = Some(vec![gif.to_string_lossy().into_owned()]);
    h.get_by_label("Browse…").click();
    // The file is checked off the UI thread; the notice comes with the answer.
    assert!(crate::support::step_until(&mut h, |h| h.state().toast.is_some()), "the GIF was refused");
    // A mark's source may also be a PDF page, so the notice says so.
    assert_eq!(toast(&h), "logo.jpg: use a PDF, or a PNG, JPEG, TIFF or BMP image");
    assert!(h.state().marks_draft.file.is_none(), "the letterhead chosen before is gone");
    assert!(h.get_by_role_and_label(egui::accesskit::Role::Button, "OK").accesskit_node().is_disabled());
}

/// A file dropped on the window, as the windowing layer hands it over.
#[derive(Debug)]
struct Dropped(std::path::PathBuf, Vec<u8>);

impl egui::DroppedFile for Dropped {
    fn path(&self) -> &std::path::Path {
        &self.0
    }
    fn bytes(&self) -> Result<Vec<u8>, String> {
        Ok(self.1.clone())
    }
}

/// A signature image, as an earlier import left it on the pad.
fn imported() -> pdfcraft_engine::SignatureImage {
    let img = craft_image_codecs::Image::from_u8(12, 4, craft_image_codecs::ChannelLayout::Rgba, [20, 30, 40, 255].repeat(48)).unwrap();
    let png = craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &craft_image_codecs::EncodeOptions::default()).unwrap();
    pdfcraft_engine::SignatureImage::from_bytes(&png).unwrap()
}

/// The signature pad's Image and Scan tabs, picked or dropped, refuse a GIF in words, not with
/// the decoder's English, naming the two formats a signature image can be, and leave nothing
/// imported: not the image imported before.
#[test]
fn the_signature_pad_refuses_a_removed_format() {
    let mut h = harness();
    h.state_mut().execute("sign.fill.signature");
    h.run_steps(2);
    for tab in ["Image", "Scan"] {
        h.get_by_label(tab).click();
        h.run_steps(2);
        let gif = gif_named("signature.png");
        h.state_mut().signature_draft.image = Some(imported());
        h.state_mut().pick_override = Some(vec![gif.to_string_lossy().into_owned()]);
        h.get_by_label(if tab == "Image" { "Browse…" } else { "Choose photo…" }).click();
        h.run_steps(3);
        assert_eq!(toast(&h), "signature.png: use a PNG or JPEG image", "{tab}: picked");
        assert!(h.state().signature_draft.image.is_none(), "{tab}: the earlier image is gone after a pick");
        h.state_mut().toast = None;
        h.state_mut().signature_draft.image = Some(imported());
        h.input_mut().dropped_files.push(std::sync::Arc::new(Dropped("dropped.png".into(), GIF.to_vec())));
        h.run_steps(3);
        assert_eq!(toast(&h), "dropped.png: use a PNG or JPEG image", "{tab}: dropped");
        h.state_mut().toast = None;
        assert!(h.state().signature_draft.image.is_none() && h.state().signature_draft.scan.is_none());
    }
}

/// A PDF whose bytes before its header happen to look like a GIF is a PDF, as the PDF reader
/// takes it: a new stamp, a saved stamp and a watermark file all use it.
#[test]
fn a_pdf_with_leading_bytes_like_a_gif_is_not_refused() {
    let mut pdf = b"GIF89a\n".to_vec();
    pdf.extend_from_slice(include_bytes!("../data/form.pdf"));
    let mut h = harness();
    h.state_mut().start_custom_stamp("seal.pdf".into(), pdf.clone());
    h.run_steps(2);
    assert!(h.state().toast.is_none(), "{:?}", h.state().toast);
    assert_eq!(h.state().dialog, Some(pdfcraft_ui_egui::Dialog::CreateStamp));
    h.get_by_label("OK").click();
    h.run_steps(2);
    assert!(!h.state().custom_stamps[0].unavailable(), "a saved stamp of it isn't greyed");

    h.state_mut().set_option("quick", "select").unwrap();
    h.state_mut().execute("edit.watermark");
    h.run_steps(2);
    crate::support::outside_menus(&h, "File").click();
    h.run_steps(2);
    let dir = gif_named("unused.png").parent().unwrap().to_path_buf();
    let path = dir.join("letterhead.pdf");
    std::fs::write(&path, &pdf).unwrap();
    h.state_mut().pick_override = Some(vec![path.to_string_lossy().into_owned()]);
    h.get_by_label("Browse…").click();
    h.run_steps(3);
    assert!(h.state().toast.is_none(), "{:?}", h.state().toast);
    assert_eq!(h.state().marks_draft.file.as_ref().map(|f| f.0.as_str()), Some("letterhead.pdf"));
    // Read as a PDF page, so its page can be chosen: by what it is, not by a "%PDF" at its start.
    assert!(crate::support::step_until(&mut h, |h| h.query_by_label("Page number").is_some()), "checked as a PDF");
    assert!(h.state().toast.is_none(), "{:?}", h.state().toast);
}
