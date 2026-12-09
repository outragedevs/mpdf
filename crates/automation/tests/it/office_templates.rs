//! The office template tools end to end: `stamp_picture_list`, `stamp_picture_add` and
//! `cover_sheet_add`, with synthetic template pictures (CI builds compile none in).

use std::path::PathBuf;

use pdfcraft_automation::{Automation, Content};
use pdfcraft_engine::templates::{TemplatePicture, Templates};
use serde_json::{Value, json};

/// Three 200 × 100 pt pages saying "Hi": two on bare paper, the third a scan (a grey picture over
/// the whole page under the text).
fn fixture() -> Vec<u8> {
    let text = "0 g BT /F1 24 Tf 20 40 Td (Hi) Tj ET";
    let contents = [text.to_string(), text.to_string(), format!("q 200 0 0 100 0 0 cm /Im0 Do Q {text}")];
    let mut objs: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [4 0 R 6 0 R 8 0 R] /Count 3 /MediaBox [0 0 200 100] >>".into(),
        "<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 1 >>\nstream\n\u{80}\nendstream"
            .into(),
    ];
    for (i, c) in contents.iter().enumerate() {
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /Contents {} 0 R /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> /XObject << /Im0 3 0 R >> >> >>",
            5 + 2 * i
        ));
        objs.push(format!("<< /Length {} >>\nstream\n{c}\nendstream", c.len()));
    }
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

fn workdir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pdfcraft-automation-templates-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.pdf"), fixture()).unwrap();
    dir
}

/// A `w` × `h` PNG whose pixel at (x, y) is `px(x, y)`.
fn png(w: u32, h: u32, px: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let raw: Vec<u8> = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).flat_map(|(x, y)| px(x, y)).collect();
    let img = craft_image_codecs::Image::from_u8(w, h, craft_image_codecs::ChannelLayout::Rgba, raw).unwrap();
    craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &craft_image_codecs::EncodeOptions::default()).unwrap()
}

const RED: [u8; 3] = [255, 0, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const WHITE: [u8; 3] = [255, 255, 255];
const GREEN: [u8; 3] = [0, 160, 0];

/// A tall red cover (fitted it would leave the page's sides bare); "Zoe": blue ink in the middle
/// rows of white paper, without transparency; "anna": already transparent.
fn templates() -> Templates {
    let cover = png(2, 4, |_, _| [255, 0, 0, 255]);
    let zoe = png(20, 10, |_, y| if (4..6).contains(&y) { [0, 0, 255, 255] } else { [255, 255, 255, 255] });
    let anna = png(10, 10, |x, _| if x < 5 { [0, 0, 0, 0] } else { [0, 160, 0, 255] });
    Templates {
        cover: Some(TemplatePicture::new("cover", "cover.png", cover)),
        stamps: vec![TemplatePicture::new("anna", "anna.png", anna), TemplatePicture::new("Zoe", "Zoe.png", zoe)],
    }
}

fn call(a: &mut Automation, tool: &str, args: Value) -> Result<Value, String> {
    match a.call(tool, &args) {
        Ok(mut c) => match c.remove(0) {
            Content::Json(v) => Ok(v),
            other => panic!("{tool}: expected JSON, got {other:?}"),
        },
        Err(e) => Err(e.to_string()),
    }
}

fn ok(a: &mut Automation, tool: &str, args: Value) -> Value {
    call(a, tool, args.clone()).unwrap_or_else(|e| panic!("{tool} {args}: {e}"))
}

/// The RGB at (x, y) points from the top left of a page rendered at 72 dpi.
fn pixel(a: &mut Automation, page: u64, x: usize, y: usize) -> [u8; 3] {
    let rendered = a.call("page_render", &json!({ "doc": 1, "page": page, "dpi": 72 })).unwrap();
    let Content::Png { data, width, .. } = &rendered[0] else { panic!("expected a PNG") };
    let rgba = craft_image_codecs::decode(data).unwrap().to_rgba8();
    let at = (y * *width as usize + x) * 4;
    [rgba[at], rgba[at + 1], rgba[at + 2]]
}

fn near(a: [u8; 3], b: [u8; 3]) -> bool {
    a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 40)
}

#[test]
fn the_stamps_are_listed_by_name_and_a_build_without_them_says_so() {
    let dir = workdir("list");
    let mut a = Automation::new().with_root(&dir).unwrap().with_templates(templates());
    assert_eq!(ok(&mut a, "stamp_picture_list", json!({})), json!({ "stamps": ["anna", "Zoe"], "cover": true }));

    let mut none = Automation::new().with_root(&dir).unwrap().with_templates(Templates::default());
    assert_eq!(ok(&mut none, "stamp_picture_list", json!({})), json!({ "stamps": [], "cover": false }));
    ok(&mut none, "doc_open", json!({ "path": "a.pdf" }));
    let e = call(&mut none, "cover_sheet_add", json!({ "doc": 1, "page": 1 })).unwrap_err();
    assert!(e.contains("no cover sheet") && e.contains("PDFCRAFT_TEMPLATES_DIR"), "{e}");
    let e = call(&mut none, "stamp_picture_add", json!({ "doc": 1, "page": 1, "name": "Zoe" })).unwrap_err();
    assert!(e.contains("no stamp pictures"), "{e}");
    let e = call(&mut a, "stamp_picture_add", json!({ "doc": 1, "page": 1, "name": "Zoe" })).unwrap_err();
    assert!(e.contains("doc"), "no document open yet: {e}");
    ok(&mut a, "doc_open", json!({ "path": "a.pdf" }));
    let e = call(&mut a, "stamp_picture_add", json!({ "doc": 1, "page": 1, "name": "Nobody" })).unwrap_err();
    assert!(e.contains("Nobody") && e.contains("stamp_picture_list"), "{e}");
    let e = call(&mut a, "cover_sheet_add", json!({ "doc": 1, "page": 4 })).unwrap_err();
    assert!(e.contains("page"), "{e}");
    assert!(!ok(&mut a, "doc_list", json!({}))["documents"][0]["modified"].as_bool().unwrap_or(false), "refused calls change nothing");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The cover fills the whole page behind the text, a second one replaces it, and undo goes back
/// one cover at a time. The other page stays bare.
#[test]
fn the_cover_sheet_fills_the_page_and_replaces_itself() {
    let dir = workdir("cover");
    let mut a = Automation::new().with_root(&dir).unwrap().with_templates(templates());
    ok(&mut a, "doc_open", json!({ "path": "a.pdf" }));
    let corner = |a: &mut Automation, page| pixel(a, page, 190, 5);
    assert_eq!(corner(&mut a, 2), WHITE);
    let r = ok(&mut a, "cover_sheet_add", json!({ "doc": 1, "page": 2 }));
    assert_eq!(r["page"], 2);
    assert!(near(corner(&mut a, 2), RED), "stretched over the corner a fitted tall picture leaves bare: {:?}", corner(&mut a, 2));
    assert_eq!(corner(&mut a, 1), WHITE, "only the page asked for");
    // The text stays readable on top: the "Hi" at (20, 40) from the bottom is dark.
    let ink = (14..60).flat_map(|x| (40..80).map(move |y| (x, y))).any(|(x, y)| pixel(&mut a, 2, x, y).iter().all(|c| *c < 60));
    assert!(ink, "the page's text is drawn over the cover");
    ok(&mut a, "cover_sheet_add", json!({ "doc": 1, "page": 2 }));
    let backgrounds = ok(&mut a, "content_list", json!({ "doc": 1 }));
    assert!(backgrounds["items"].as_array().is_none_or(Vec::is_empty), "a background is not added content: {backgrounds}");
    ok(&mut a, "edit_undo", json!({ "doc": 1 }));
    assert!(near(corner(&mut a, 2), RED), "undoing the second cover leaves the first, not a stack");
    ok(&mut a, "edit_undo", json!({ "doc": 1 }));
    assert_eq!(corner(&mut a, 2), WHITE, "and undoing the first leaves the page bare");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A stamp lands under the text, right of the middle at 35 % of the page width, with its white
/// paper transparent; a picture with transparency of its own is used as it is; undo removes it.
#[test]
fn a_stamp_lands_behind_the_text_with_its_paper_transparent() {
    let dir = workdir("stamp");
    let mut a = Automation::new().with_root(&dir).unwrap().with_templates(templates());
    ok(&mut a, "doc_open", json!({ "path": "a.pdf" }));
    // A coloured page, so a white stamp paper would show.
    ok(&mut a, "doc_background", json!({ "doc": 1, "pages": [2], "color": "#FF0000" }));
    let r = ok(&mut a, "stamp_picture_add", json!({ "doc": 1, "page": 2, "name": "Zoe" }));
    assert_eq!((r["index"].as_u64(), r["hidden_behind"].as_bool()), (Some(1), Some(false)), "{r}");
    let rect: Vec<f64> = r["rect"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    // 20 × 10 pixels: 70 × 35 points, centred at 116 across and 50 down.
    let want = [81.0, 32.5, 151.0, 67.5];
    assert!(rect.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.01), "{rect:?}");
    let item = &ok(&mut a, "content_list", json!({ "doc": 1 }))["items"][0];
    assert_eq!(item["page"], 2);
    assert_eq!((item["type"].as_str(), item["behind"].as_bool()), (Some("image"), Some(true)), "{item}");
    assert!(near(pixel(&mut a, 2, 90, 36), RED), "the stamp's paper is transparent: {:?}", pixel(&mut a, 2, 90, 36));
    assert!(near(pixel(&mut a, 2, 116, 50), BLUE), "its ink shows: {:?}", pixel(&mut a, 2, 116, 50));

    ok(&mut a, "stamp_picture_add", json!({ "doc": 1, "page": 1, "name": "anna" }));
    // 10 × 10 pixels: 35 points square at 116, 50; its left half is transparent.
    assert_eq!(pixel(&mut a, 1, 104, 50), WHITE);
    assert!(near(pixel(&mut a, 1, 128, 50), GREEN), "{:?}", pixel(&mut a, 1, 128, 50));

    // On a scan the stamp is under the picture covering the page, and the result says so.
    let r = ok(&mut a, "stamp_picture_add", json!({ "doc": 1, "page": 3, "name": "Zoe" }));
    assert_eq!(r["hidden_behind"].as_bool(), Some(true), "{r}");
    ok(&mut a, "edit_undo", json!({ "doc": 1 }));

    ok(&mut a, "edit_undo", json!({ "doc": 1 }));
    ok(&mut a, "edit_undo", json!({ "doc": 1 }));
    assert!(near(pixel(&mut a, 2, 116, 50), RED), "undo takes the stamp away");
    assert!(ok(&mut a, "content_list", json!({ "doc": 1 }))["items"].as_array().is_none_or(Vec::is_empty));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn doc_save_fixed_bakes_cover_and_stamp_and_optionally_locks_permissions() {
    let dir = workdir("fixed");
    let mut a = Automation::new().with_root(&dir).unwrap().with_templates(templates());
    ok(&mut a, "doc_open", json!({ "path": "a.pdf" }));
    ok(&mut a, "cover_sheet_add", json!({ "doc": 1, "page": 1 }));
    ok(&mut a, "stamp_picture_add", json!({ "doc": 1, "page": 1, "name": "Zoe" }));

    // Passing permissions_password without lock_permissions is rejected cleanly.
    let e = call(&mut a, "doc_save_fixed", json!({ "doc": 1, "path": "bad.pdf", "permissions_password": "pw" })).unwrap_err();
    assert!(e.contains("lock_permissions"), "{e}");

    // Escape outside --root is rejected cleanly.
    let e = call(&mut a, "doc_save_fixed", json!({ "doc": 1, "path": "../outside_fixiert.pdf" })).unwrap_err();
    assert!(!e.is_empty(), "outside-root path must be refused");

    // Overwriting an open source document is refused and leaves the source file intact.
    let before_source = std::fs::read(dir.join("a.pdf")).unwrap();
    let e = call(&mut a, "doc_save_fixed", json!({ "doc": 1, "path": "a.pdf" })).unwrap_err();
    assert!(e.contains("open document"), "{e}");
    assert_eq!(std::fs::read(dir.join("a.pdf")).unwrap(), before_source);

    // Unlocked non-editable PDF: bakes cover + stamp + text into flat images, leaves original doc modified & untouched.
    let saved = ok(&mut a, "doc_save_fixed", json!({ "doc": 1, "path": "a_fixiert.pdf", "dpi": 150 }));
    assert_eq!(saved["pages"], 3);
    assert_eq!(saved["locked"], false);
    assert!(saved["bytes"].as_u64().unwrap_or(0) > 100);
    assert!(ok(&mut a, "doc_list", json!({}))["documents"][0]["dirty"].as_bool().unwrap_or(false), "original document stays dirty/untouched");

    let opened = ok(&mut a, "doc_open", json!({ "path": "a_fixiert.pdf" }));
    let fixed_id = opened["doc"].as_u64().unwrap();
    let info = ok(&mut a, "doc_info", json!({ "doc": fixed_id }));
    assert_eq!(info["pages"].as_array().unwrap().len(), 3);
    assert!((info["pages"][0]["width"].as_f64().unwrap() - 200.0).abs() < 0.5);
    assert!((info["pages"][0]["height"].as_f64().unwrap() - 100.0).abs() < 0.5);
    assert_eq!(opened["encrypted"], false);
    assert_eq!(info["security"]["protected"], false);
    assert!(ok(&mut a, "content_list", json!({ "doc": fixed_id }))["items"].as_array().is_none_or(Vec::is_empty));
    let orig_text = ok(&mut a, "text_extract", json!({ "doc": 1, "pages": [1] }));
    assert!(orig_text["pages"][0]["text"].as_str().expect("source page text").contains("Hi"), "{orig_text}");
    let text = ok(&mut a, "text_extract", json!({ "doc": fixed_id, "pages": [1, 2, 3] }));
    let extracted_pages = text["pages"].as_array().expect("pages array");
    assert_eq!(extracted_pages.len(), 3, "{text}");
    for (idx, p) in extracted_pages.iter().enumerate() {
        assert!(
            p["text"].as_str().expect("page text string").trim().is_empty(),
            "fixed PDF page {} must have zero extractable text: {text}",
            idx + 1
        );
    }

    // Visual check: page 1 keeps both the red cover corner and the blue Zoe stamp.
    let rendered = a.call("page_render", &json!({ "doc": fixed_id, "page": 1, "dpi": 72 })).unwrap();
    let Content::Png { data, width, .. } = &rendered[0] else { panic!("expected a PNG") };
    let rgba = craft_image_codecs::decode(data).unwrap().to_rgba8();
    let px = |x: usize, y: usize| {
        let at = (y * *width as usize + x) * 4;
        [rgba[at], rgba[at + 1], rgba[at + 2]]
    };
    assert!(near(px(190, 5), RED), "cover sheet must be baked in: {:?}", px(190, 5));
    assert!(near(px(116, 50), BLUE), "stamp must be baked in: {:?}", px(116, 50));

    // Locked variant: random owner password, opens without user password, disallows edits & copying, allows high-res printing.
    let locked = ok(&mut a, "doc_save_fixed", json!({ "doc": 1, "path": "a_locked_fixiert.pdf", "dpi": 100, "lock_permissions": true }));
    assert_eq!(locked["locked"], true);
    assert!(!locked.to_string().contains("password"));
    let locked_open = ok(&mut a, "doc_open", json!({ "path": "a_locked_fixiert.pdf" }));
    let locked_id = locked_open["doc"].as_u64().unwrap();
    let locked_info = ok(&mut a, "doc_info", json!({ "doc": locked_id }));
    assert_eq!(locked_open["encrypted"], true);
    let sec = &locked_info["security"];
    assert_eq!(sec["protected"], true);
    assert_eq!(sec["modify"], false);
    assert_eq!(sec["copy"], false);
    assert_eq!(sec["annotate"], false);
    assert_eq!(sec["printing"], "high");

    let _ = std::fs::remove_dir_all(&dir);
}
