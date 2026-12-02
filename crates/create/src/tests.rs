use std::sync::Arc;

use pdfcraft_cos::{SaveOptions, write_full};

use super::*;

fn reopen(doc: &Document) -> Document {
    let bytes = write_full(doc, &SaveOptions::default()).unwrap();
    hayro_syntax::Pdf::new(bytes.clone()).expect("parses");
    Document::open(Arc::new(bytes)).unwrap()
}

fn pages(doc: &Document) -> Vec<Dict> {
    let pages = doc.get(doc.root().unwrap()).as_dict().unwrap().reference(b"Pages").unwrap();
    let kids = doc.get(pages).as_dict().unwrap().get(b"Kids").unwrap().as_array().unwrap().clone();
    kids.iter().map(|k| doc.resolve(k).as_dict().cloned().unwrap()).collect()
}

fn media(d: &Dict) -> Vec<f64> {
    d.get(b"MediaBox").unwrap().as_array().unwrap().iter().map(|o| o.as_f64().unwrap()).collect()
}

/// A tiny PNG: 4×2 RGBA with one transparent pixel, 144 dpi.
fn png_bytes(alpha: bool) -> Vec<u8> {
    let layout = if alpha { craft_image_codecs::ChannelLayout::Rgba } else { craft_image_codecs::ChannelLayout::Rgb };
    let n = if alpha { 4 } else { 3 };
    let mut data = vec![200u8; 8 * n];
    if alpha {
        data[3] = 0;
    }
    let mut img = craft_image_codecs::Image::from_u8(4, 2, layout, data).unwrap();
    img.meta.dpi = Some((144.0, 144.0));
    craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &craft_image_codecs::EncodeOptions::default()).unwrap()
}

/// A 16-bit PNG is embedded at eight bits, its samples' high bytes, colour and transparency
/// alike, and so is a 16-bit TIFF.
#[test]
fn sixteen_bit_images_are_embedded_as_their_high_bytes() {
    use craft_image_codecs::{ChannelLayout, EncodeOptions, Format, Image, SampleType};
    // Two pixels: the high and low bytes differ, so taking the wrong one shows.
    let rgba: [u16; 8] = [0x1234, 0x5678, 0x9ABC, 0x00FF, 0xFEDC, 0xBA98, 0x7654, 0xFF00];
    let png =
        craft_image_codecs::encode(&Image::from_u16(2, 1, ChannelLayout::Rgba, &rgba).unwrap(), Format::Png, &EncodeOptions::default()).unwrap();
    // The fixture is what it is meant to be: the decoder hands out 16-bit samples.
    assert_eq!(craft_image_codecs::decode(&png).unwrap().sample_type(), SampleType::U16);
    let grey: [u16; 2] = [0x1234, 0xFEDC];
    let tiff =
        craft_image_codecs::encode(&Image::from_u16(2, 1, ChannelLayout::Gray, &grey).unwrap(), Format::Tiff, &EncodeOptions::default()).unwrap();
    assert_eq!(craft_image_codecs::decode(&tiff).unwrap().sample_type(), SampleType::U16);

    let doc = reopen(&from_images(&[("deep.png".into(), png), ("deep.tif".into(), tiff)]).unwrap());
    let image = image_stream(&doc, 0);
    assert_eq!(image.dict.int(b"BitsPerComponent"), Some(8));
    assert_eq!(image.decoded().unwrap(), [0x12, 0x56, 0x9A, 0xFE, 0xBA, 0x76]);
    let Object::Stream(mask) = (*doc.resolve(image.dict.get(b"SMask").unwrap())).clone() else { panic!("no soft mask") };
    assert_eq!(mask.decoded().unwrap(), [0x00, 0xFF]);
    let image = image_stream(&doc, 1);
    assert_eq!((image.dict.int(b"BitsPerComponent"), image.decoded().unwrap()), (Some(8), vec![0x12, 0xFE]));
}

/// Sixteen-bit samples become eight-bit ones in one buffer of exactly their number, asked for
/// fallibly and filled from the decoder's own. They were copied whole first (a second buffer
/// as large as the decoded picture) and the eight-bit buffer was collected after that, both
/// past the decoder's limit and both aborting the process when the memory isn't there.
#[test]
fn sixteen_bit_samples_are_narrowed_without_a_copy_of_them() {
    use craft_image_codecs::{ChannelLayout, Image};
    let deep = Image::from_u16(3, 1, ChannelLayout::Gray, &[0x0102, 0xA0B0, 0xFFFF]).unwrap();
    let Ok(std::borrow::Cow::Owned(narrow)) = eight_bit_samples(&deep) else { panic!("16-bit samples are narrowed") };
    assert_eq!((narrow.as_slice(), narrow.capacity()), (&[0x01, 0xA0, 0xFF][..], 3), "the high bytes, in a buffer of their size");
    // Eight-bit samples are the decoder's own, not a copy.
    let plain = Image::from_u8(3, 1, ChannelLayout::Gray, vec![1, 2, 3]).unwrap();
    assert!(matches!(eight_bit_samples(&plain), Ok(std::borrow::Cow::Borrowed([1, 2, 3]))));
    // Other samples are refused, not misread.
    let float = Image::from_f32(1, 1, ChannelLayout::Gray, &[0.5]).unwrap();
    assert_eq!(eight_bit_samples(&float).err(), Some(SampleError::Unsupported));
    // No import path copies the decoded samples out before narrowing them: the accessor that
    // does allocates a second buffer of the decoded size, infallibly.
    let code = include_str!("lib.rs");
    assert!(!code.contains(".to_u16_samples()"), "16-bit samples are read through `eight_bit_samples`");
}

/// A minimal baseline JPEG header (SOI, JFIF at 300 dpi, SOF0 3×2 RGB, EOI). Only the headers
/// matter: the data is embedded as is.
fn jpeg_bytes() -> Vec<u8> {
    let mut v = vec![0xFF, 0xD8];
    v.extend_from_slice(&[0xFF, 0xE0, 0, 16, b'J', b'F', b'I', b'F', 0, 1, 1, 1, 0x01, 0x2C, 0x01, 0x2C, 0, 0]);
    v.extend_from_slice(&[0xFF, 0xC0, 0, 17, 8, 0, 2, 0, 3, 3, 1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1]);
    v.extend_from_slice(&[0xFF, 0xD9]);
    v
}

#[test]
fn blank_documents() {
    let doc = reopen(&blank(612.0, 792.0, 3).unwrap());
    assert_eq!(pages(&doc).len(), 3);
    assert_eq!(media(&pages(&doc)[0]), [0.0, 0.0, 612.0, 792.0]);
    assert!(blank(1.0, 792.0, 1).is_err() && blank(612.0, 792.0, 0).is_err());
}

#[test]
fn images_become_pages_at_their_resolution() {
    let doc =
        from_images(&[("photo.png".into(), png_bytes(true)), ("scan.jpg".into(), jpeg_bytes()), ("flat.png".into(), png_bytes(false))]).unwrap();
    let doc = reopen(&doc);
    let p = pages(&doc);
    assert_eq!(p.len(), 3);
    // 4×2 px at 144 dpi → 2×1 pt; 3×2 px at 300 dpi → 0.72×0.48 pt.
    let m0 = media(&p[0]);
    assert!((m0[2] - 2.0).abs() < 0.01 && (m0[3] - 1.0).abs() < 0.01, "{m0:?}");
    let m1 = media(&p[1]);
    assert!((m1[2] - 0.72).abs() < 0.01, "{m1:?}");
    let img = |d: &Dict| {
        let x = doc.resolve(d.get(b"Resources").unwrap());
        let xo = doc.resolve(x.as_dict().unwrap().get(b"XObject").unwrap());
        doc.resolve(xo.as_dict().unwrap().get(b"Im0").unwrap()).as_dict().cloned().unwrap()
    };
    assert!(img(&p[0]).contains(b"SMask"), "transparency is kept");
    assert!(!img(&p[2]).contains(b"SMask"));
    assert_eq!(img(&p[1]).name(b"Filter"), Some(&b"DCTDecode"[..]));
    assert_eq!(img(&p[1]).name(b"ColorSpace"), Some(&b"DeviceRGB"[..]));
    let title = doc.resolve(doc.trailer().get(b"Info").unwrap());
    assert_eq!(title.as_dict().unwrap().get(b"Title").unwrap().as_string().unwrap().to_text(), "photo");
    assert!(matches!(from_images(&[("x.gif".into(), b"GIF89a".to_vec())]), Err(CreateError::Image(..))));
}

#[test]
fn image_resolution_override_changes_size_without_resampling() {
    let images = [("photo.png".into(), png_bytes(true)), ("scan.jpg".into(), jpeg_bytes())];
    for (dpi, sizes) in [(72.0, [(4.0, 2.0), (3.0, 2.0)]), (300.0, [(0.96, 0.48), (0.72, 0.48)])] {
        let doc = reopen(&from_images_with_resolution(&images, ImageResolution::Dpi(dpi)).unwrap());
        for (page, size) in pages(&doc).iter().zip(sizes) {
            let m = media(page);
            assert!((m[2] - size.0).abs() < 0.001 && (m[3] - size.1).abs() < 0.001);
            let res = doc.resolve(page.get(b"Resources").unwrap());
            let xo = doc.resolve(res.as_dict().unwrap().get(b"XObject").unwrap());
            let img = doc.resolve(xo.as_dict().unwrap().get(b"Im0").unwrap());
            let Object::Stream(stream) = &*img else { panic!("expected an image stream") };
            if stream.dict.name(b"Filter") == Some(&b"DCTDecode"[..]) {
                assert_eq!(*stream.raw, jpeg_bytes());
            } else {
                assert_eq!(stream.dict.int(b"Width"), Some(4));
                assert_eq!(stream.dict.int(b"Height"), Some(2));
                assert!(stream.dict.contains(b"SMask"));
            }
        }
    }
    for dpi in [0.0, -1.0, f64::NAN, f64::INFINITY, 1201.0] {
        assert!(matches!(from_images_with_resolution(&images, ImageResolution::Dpi(dpi)), Err(CreateError::Invalid(_))));
    }
}

#[test]
fn text_is_wrapped_and_paginated() {
    let long: String = (0..200).map(|i| format!("Line {i} of a plain text file\n")).collect();
    let doc = reopen(&from_text("notes", &format!("{long}\u{c}After a form feed"), LETTER, 11.0).unwrap());
    let p = pages(&doc);
    assert!(p.len() >= 5, "{} pages", p.len());
    let content = |d: &Dict| {
        let c = doc.resolve(d.get(b"Contents").unwrap());
        let Object::Stream(s) = &*c else { panic!() };
        String::from_utf8_lossy(&s.decoded().unwrap()).into_owned()
    };
    assert!(content(&p[0]).contains("(Line 0 of a plain text file) Tj"));
    assert!(content(p.last().unwrap()).contains("(After a form feed) Tj"), "a form feed starts a page");
}

#[test]
fn text_of_many_form_feeds_makes_its_pages_in_linear_time() {
    // Each form feed starts a page: adding each to the page tree copied all the pages before it,
    // which made forty thousand of them take over a minute in a debug build, against about two
    // seconds when the tree is written once.
    let text = "x\u{c}".repeat(40_000);
    let start = std::time::Instant::now();
    let doc = from_text("many", &text, LETTER, 11.0).unwrap();
    let took = start.elapsed();
    let tree = doc.get(doc.get(doc.root().unwrap()).as_dict().unwrap().reference(b"Pages").unwrap());
    let tree = tree.as_dict().unwrap();
    assert_eq!(tree.get(b"Kids").and_then(|k| k.as_array()).map(|a| a.len()), Some(40_001));
    assert_eq!(tree.int(b"Count"), Some(40_001));
    assert!(took < std::time::Duration::from_secs(30), "{took:?}");
    // Blank documents and pages made from images keep their pages, in order.
    let doc = reopen(&blank(200.0, 300.0, 3).unwrap());
    assert_eq!(pages(&doc).len(), 3);
    let doc = reopen(&from_images(&[("a.png".into(), png_bytes(false)), ("b.png".into(), png_bytes(true))]).unwrap());
    assert_eq!(pages(&doc).len(), 2);
}

#[test]
fn text_keeps_leading_spaces_and_tabs() {
    let doc = reopen(&from_text("t", "    indented\n\ttabbed\nplain", LETTER, 11.0).unwrap());
    let p = pages(&doc);
    let c = doc.resolve(p[0].get(b"Contents").unwrap());
    let Object::Stream(s) = &*c else { panic!() };
    let content = String::from_utf8_lossy(&s.decoded().unwrap()).into_owned();
    assert!(content.contains("(    indented) Tj"), "{content}");
    assert!(content.contains("(    tabbed) Tj"), "{content}");
    assert!(content.contains("(plain) Tj"), "{content}");
}

/// Text Helvetica can't draw is refused with its line and character, never set as `?`; text
/// PdfCraft generates writes such characters as [U+XXXX] and says so.
#[test]
fn text_helvetica_cannot_draw_is_refused_or_escaped() {
    let err = from_text("notes", "Café —\tok\r\n\u{c}第二页 notes", LETTER, 11.0).unwrap_err();
    let CreateError::Invalid(msg) = &err else { panic!("{err:?}") };
    assert!(msg.contains("(line 2)") && msg.contains("\"第\" (U+7B2C)") && msg.contains("Cyrillic letters"), "{msg}");
    // Western European text, tabs, CRLF and form feeds included, still converts.
    from_text("notes", "Café —\tok\r\n\u{c}Seite zwei: Grüße", LETTER, 11.0).unwrap();
    let (doc, escaped) = from_text_escaped("Summary of Comments on 报告.pdf", "Comment: 签名 ok\nPage 2", LETTER, 11.0).unwrap();
    assert_eq!(escaped, 2);
    let doc = reopen(&doc);
    let p = pages(&doc);
    let c = doc.resolve(p[0].get(b"Contents").unwrap());
    let Object::Stream(s) = &*c else { panic!() };
    let shown = String::from_utf8_lossy(&s.decoded().unwrap()).into_owned();
    assert!(shown.contains("(Comment: [U+7B7E][U+540D] ok) Tj") && shown.contains(&format!("({ESCAPED_NOTE}) Tj")), "{shown}");
    assert!(!shown.contains('?'), "{shown}");
    // Nothing to escape: no note.
    let (doc, escaped) = from_text_escaped("r", "Plain report", LETTER, 11.0).unwrap();
    assert_eq!(escaped, 0);
    let p = pages(&doc);
    let Object::Stream(s) = &*doc.resolve(p[0].get(b"Contents").unwrap()) else { panic!() };
    assert!(!String::from_utf8_lossy(&s.decoded().unwrap()).contains("U+XXXX"));
}

/// The decoded content of each page.
fn page_contents(doc: &Document) -> Vec<String> {
    pages(doc)
        .iter()
        .map(|p| {
            let Object::Stream(s) = &*doc.resolve(p.get(b"Contents").unwrap()) else { panic!("no content stream") };
            String::from_utf8_lossy(&s.decoded().unwrap()).into_owned()
        })
        .collect()
}

/// The text each page shows, read back through its font's `ToUnicode`, one line per `Tj`.
fn page_text(doc: &Document, page: &Dict) -> Vec<String> {
    let res = doc.resolve(page.get(b"Resources").unwrap()).as_dict().cloned().unwrap();
    let fonts = doc.resolve(res.get(b"Font").unwrap()).as_dict().cloned().unwrap();
    let font = doc.resolve(fonts.get(b"F1").unwrap()).as_dict().cloned().unwrap();
    let metrics = pdfcraft_fonts::pdf::Metrics::from_dict(doc, &font);
    let Object::Stream(s) = &*doc.resolve(page.get(b"Contents").unwrap()) else { panic!("no content stream") };
    let content = String::from_utf8_lossy(&s.decoded().unwrap()).into_owned();
    content
        .split("> Tj")
        .filter_map(|part| part.rsplit_once('<').map(|(_, hex)| hex))
        .map(|hex| {
            let bytes: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
            metrics.decode(&bytes)
        })
        .collect()
}

const PANGRAM: &str = "Жълтата дюля беше щастлива, че пухът, който цъфна, замръзна като гьон.";

/// Cyrillic text was refused (Helvetica can't draw it). Text with letters Helvetica lacks is set
/// in the bundled Inter face when that draws all of it, its Latin lines too, with Helvetica's
/// page, margins, line height, wrapping, tabs and form feeds; it reads back as typed.
#[test]
fn text_with_cyrillic_is_set_in_the_bundled_face() {
    let long: String = (0..120).map(|i| format!("Ред {i}: {PANGRAM}\n")).collect();
    let text = format!("{long}\tТаб, „кавички“, № 5 и Ελληνικά\u{c}Нова страница");
    let doc = reopen(&from_text("бележки", &text, LETTER, 11.0).unwrap());
    let fonts: Vec<_> = doc.scan_objects().filter_map(|(_, o)| o.as_dict().and_then(|d| d.name(b"BaseFont").map(<[u8]>::to_vec))).collect();
    assert!(fonts.iter().any(|f| f == b"Inter") && !fonts.iter().any(|f| f == b"Helvetica"), "{fonts:?}");
    let programs = doc.scan_objects().filter(|(_, o)| matches!(o.as_ref(), Object::Stream(s) if s.dict.get(b"PCFullFont").is_some())).count();
    assert_eq!(programs, 1, "one copy of the face for every page");
    let p = pages(&doc);
    let contents = page_contents(&doc);
    assert!(p.len() >= 4, "{} pages", p.len());
    assert_eq!(media(&p[0]), [0.0, 0.0, 612.0, 792.0]);
    // The same page set-up as Helvetica's: 11 pt, 1.25 line height, 1-inch margins.
    assert!(contents[0].starts_with("BT /F1 11 Tf 13.750 TL 72 709.000 Td\n<"), "{}", contents[0]);
    assert!(contents.iter().all(|c| !c.contains('?') && !c.contains("[U+")));
    // Each line fits between the margins in Inter's widths, and long lines wrap.
    let lines: Vec<String> = p.iter().flat_map(|page| page_text(&doc, page)).collect();
    assert!(lines.len() > 120, "{} lines", lines.len());
    assert!(lines.iter().all(|l| pdfcraft_fonts::inter_width(l, 11.0) <= 612.0 - 144.0 + 1e-6), "{lines:?}");
    let joined = lines.join(" ");
    assert!(joined.contains("Ред 0: Жълтата дюля") && joined.contains("Ред 119:"), "{joined}");
    assert!(joined.contains("    Таб, „кавички“, № 5 и Ελληνικά"), "a tab is four spaces: {joined}");
    assert_eq!(page_text(&doc, p.last().unwrap()), ["Нова страница"], "a form feed starts a page");
    // As many lines on a page as in Helvetica.
    let latin: String = (0..120).map(|i| format!("Row {i}\n")).collect();
    let cyrillic: String = (0..120).map(|i| format!("Ред {i}\n")).collect();
    let per_page =
        |text: &str| page_contents(&from_text("t", text, LETTER, 11.0).unwrap()).iter().map(|c| c.matches("Tj T*").count()).collect::<Vec<_>>();
    assert_eq!(per_page(&cyrillic), per_page(&latin));
}

/// Text the bundled face can't draw all of keeps the Helvetica way: refused, naming the first
/// character neither face draws, or, for text PdfCraft generates, escaped as before. Text it draws
/// all of is set in it with nothing escaped, and Western European text stays in Helvetica.
#[test]
fn text_the_bundled_face_cannot_draw_is_refused_or_escaped_as_before() {
    let err = from_text("t", "Бележка\nПодпис: 签名", LETTER, 11.0).unwrap_err();
    let CreateError::Invalid(msg) = &err else { panic!("{err:?}") };
    assert!(msg.contains("(line 2)") && msg.contains("\"签\" (U+7B7E)"), "{msg}");
    let (doc, escaped) = from_text_escaped("r", "Бележка: 签名", LETTER, 11.0).unwrap();
    assert_eq!(escaped, 9, "every character Helvetica can't draw, as before");
    let shown = page_contents(&reopen(&doc)).join("\n");
    assert!(shown.contains(&format!("({ESCAPED_NOTE}) Tj")) && shown.contains("([U+0411][U+0435]"), "{shown}");
    let (doc, escaped) = from_text_escaped("Обобщение на коментарите", &format!("Коментар: {PANGRAM}\nPage 2"), LETTER, 11.0).unwrap();
    assert_eq!(escaped, 0);
    let doc = reopen(&doc);
    let shown = page_contents(&doc).join("\n");
    assert!(!shown.contains("[U+") && !shown.contains(ESCAPED_NOTE), "{shown}");
    assert_eq!(page_text(&doc, &pages(&doc)[0]), [format!("Коментар: {PANGRAM}"), "Page 2".to_string()]);
    // A soft hyphen, which Inter lacks, is drawn as the hyphen Helvetica draws for it.
    let doc = reopen(&from_text("t", "при\u{ad}мер", LETTER, 11.0).unwrap());
    assert_eq!(page_text(&doc, &pages(&doc)[0]), ["при-мер"]);
    // Western European text is still set in Helvetica, exactly as before.
    let doc = from_text("t", "Café 5€ ™", LETTER, 11.0).unwrap();
    let fonts: Vec<_> = doc.scan_objects().filter_map(|(_, o)| o.as_dict().and_then(|d| d.name(b"BaseFont").map(<[u8]>::to_vec))).collect();
    assert_eq!(fonts, [b"Helvetica".to_vec()]);
}

fn image_of(doc: &Document, page: usize) -> Dict {
    let p = &pages(doc)[page];
    let res = doc.resolve(p.get(b"Resources").unwrap()).as_dict().cloned().unwrap();
    let xo = doc.resolve(res.get(b"XObject").unwrap()).as_dict().cloned().unwrap();
    match &*doc.resolve(xo.get(b"Im0").unwrap()) {
        Object::Stream(s) => s.dict.clone(),
        _ => panic!("not an image"),
    }
}

#[test]
fn bmp_gif_and_multi_page_tiff_images() {
    // BMP: 3×2 opaque colour.
    let bmp_img = craft_image_codecs::Image::from_u8(3, 2, craft_image_codecs::ChannelLayout::Rgb, [10, 20, 30].repeat(6)).unwrap();
    let bmp = craft_image_codecs::encode(&bmp_img, craft_image_codecs::Format::Bmp, &craft_image_codecs::EncodeOptions::default()).unwrap();
    // GIF: 2×2 with a transparent pixel.
    let gif_img = craft_image_codecs::Image::from_u8(
        2,
        2,
        craft_image_codecs::ChannelLayout::Rgba,
        vec![0, 0, 0, 0, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255],
    )
    .unwrap();
    let gif = craft_image_codecs::encode(&gif_img, craft_image_codecs::Format::Gif, &craft_image_codecs::EncodeOptions::default()).unwrap();
    // TIFF: two 8-bit gray pages, one at 144 dpi and one of only black and white.
    let tif = {
        let w = craft_tiff::TiffWriter::new(craft_tiff::ByteOrder::Little, false);
        let mut p1 = craft_tiff::IfdBuilder::new()
            .with(craft_tiff::tags::IMAGE_WIDTH, craft_tiff::Value::Long(vec![4]))
            .with(craft_tiff::tags::IMAGE_LENGTH, craft_tiff::Value::Long(vec![2]))
            .with(craft_tiff::tags::BITS_PER_SAMPLE, craft_tiff::Value::Short(vec![8]))
            .with(craft_tiff::tags::COMPRESSION, craft_tiff::Value::Short(vec![1]))
            .with(craft_tiff::tags::PHOTOMETRIC, craft_tiff::Value::Short(vec![1]))
            .with(craft_tiff::tags::SAMPLES_PER_PIXEL, craft_tiff::Value::Short(vec![1]))
            .with(craft_tiff::tags::RESOLUTION_UNIT, craft_tiff::Value::Short(vec![2]))
            .with(craft_tiff::tags::X_RESOLUTION, craft_tiff::Value::Rational(vec![(144, 1)]))
            .with(craft_tiff::tags::Y_RESOLUTION, craft_tiff::Value::Rational(vec![(144, 1)]));
        p1.set_image(craft_tiff::ImageData::Strips { rows_per_strip: 2, strips: vec![vec![128; 8]] });
        let mut p2 = craft_tiff::IfdBuilder::new()
            .with(craft_tiff::tags::IMAGE_WIDTH, craft_tiff::Value::Long(vec![2]))
            .with(craft_tiff::tags::IMAGE_LENGTH, craft_tiff::Value::Long(vec![2]))
            .with(craft_tiff::tags::BITS_PER_SAMPLE, craft_tiff::Value::Short(vec![8]))
            .with(craft_tiff::tags::COMPRESSION, craft_tiff::Value::Short(vec![1]))
            .with(craft_tiff::tags::PHOTOMETRIC, craft_tiff::Value::Short(vec![1]))
            .with(craft_tiff::tags::SAMPLES_PER_PIXEL, craft_tiff::Value::Short(vec![1]));
        p2.set_image(craft_tiff::ImageData::Strips { rows_per_strip: 2, strips: vec![vec![0, 255, 255, 0]] });
        w.write(&[p1, p2]).unwrap()
    };
    let doc = from_images(&[("a.bmp".into(), bmp), ("b.gif".into(), gif), ("scan.tif".into(), tif)]).unwrap();
    let doc = reopen(&doc);
    assert_eq!(pages(&doc).len(), 4, "one page per BMP and GIF, two for the TIFF");
    assert_eq!(media(&pages(&doc)[0]), [0.0, 0.0, 3.0, 2.0]);
    assert_eq!(image_of(&doc, 0).name(b"ColorSpace"), Some(&b"DeviceRGB"[..]));
    assert!(image_of(&doc, 1).contains(b"SMask"), "GIF transparency");
    assert_eq!(media(&pages(&doc)[2]), [0.0, 0.0, 2.0, 1.0], "4×2 px at 144 dpi");
    assert_eq!(image_of(&doc, 2).name(b"ColorSpace"), Some(&b"DeviceGray"[..]));
    assert!(matches!(from_images(&[("x.webp".into(), b"RIFF0000WEBP".to_vec())]), Err(CreateError::Image(..))));
}

/// #4937: a BMP whose header gives the pixel data's offset as 0 is placed as the same image as
/// the intact file, not shifted by the header bytes.
#[test]
fn a_bmp_with_a_zero_pixel_offset_is_placed_like_the_intact_file() {
    let pixels: Vec<u8> = (0..18).map(|i| i * 13).collect();
    let bmp_img = craft_image_codecs::Image::from_u8(3, 2, craft_image_codecs::ChannelLayout::Rgb, pixels).unwrap();
    let bmp = craft_image_codecs::encode(&bmp_img, craft_image_codecs::Format::Bmp, &craft_image_codecs::EncodeOptions::default()).unwrap();
    let mut zero = bmp.clone();
    zero[10..14].copy_from_slice(&0u32.to_le_bytes());
    let samples = |data: Vec<u8>| {
        let doc = reopen(&from_images(&[("a.bmp".into(), data)]).unwrap());
        let res = doc.resolve(pages(&doc)[0].get(b"Resources").unwrap()).as_dict().cloned().unwrap();
        let xo = doc.resolve(res.get(b"XObject").unwrap()).as_dict().cloned().unwrap();
        let Object::Stream(s) = &*doc.resolve(xo.get(b"Im0").unwrap()) else { panic!("not an image") };
        s.decoded().unwrap()
    };
    assert_eq!(samples(zero), samples(bmp));
}

/// #665 lifted the tiff crate's 256 MiB decode limit; a few bytes claiming a 60000x60000 page
/// (3.6 GB of gray pixels) must still be refused, not allocated.
#[test]
fn a_tiff_claiming_enormous_dimensions_is_refused() {
    let entries: [(u16, u16, u32); 9] = [
        (256, 4, 60_000), // ImageWidth
        (257, 4, 60_000), // ImageLength
        (258, 3, 8),      // BitsPerSample
        (259, 3, 1),      // Compression: none
        (262, 3, 1),      // BlackIsZero
        (273, 4, 122),    // StripOffsets: just past the IFD
        (277, 3, 1),      // SamplesPerPixel
        (278, 4, 60_000), // RowsPerStrip
        (279, 4, 1),      // StripByteCounts
    ];
    let mut tif = b"II*\0".to_vec();
    tif.extend_from_slice(&8u32.to_le_bytes());
    tif.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for (tag, kind, value) in entries {
        tif.extend_from_slice(&tag.to_le_bytes());
        tif.extend_from_slice(&kind.to_le_bytes());
        tif.extend_from_slice(&1u32.to_le_bytes());
        tif.extend_from_slice(&value.to_le_bytes());
    }
    tif.extend_from_slice(&0u32.to_le_bytes());
    assert_eq!(tif.len(), 122);
    tif.push(0);
    assert!(matches!(from_images(&[("huge.tif".into(), tif)]), Err(CreateError::Image(..))));
}

/// A PNG of a few bytes whose header claims `w`×`h` 8-bit RGBA pixels, with no pixel data.
fn png_claiming(w: u32, h: u32) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut c = !0u32;
        for &b in bytes {
            c ^= u32::from(b);
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
        !c
    }
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8], data: &[u8]| {
        png.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let body = [kind, data].concat();
        png.extend_from_slice(&body);
        png.extend_from_slice(&crc32(&body).to_be_bytes());
    };
    let ihdr = [&w.to_be_bytes()[..], &h.to_be_bytes(), &[8, 6, 0, 0, 0]].concat();
    chunk(b"IHDR", &ihdr);
    // An empty zlib stream: one stored block of no bytes.
    chunk(b"IDAT", &[0x78, 0x01, 0x01, 0x00, 0x00, 0xff, 0xff, 0x00, 0x00, 0x00, 0x01]);
    chunk(b"IEND", &[]);
    png
}

#[test]
fn a_tiny_png_claiming_huge_dimensions_is_refused_before_allocating() {
    // 68 bytes claiming 13 GiB (and 1 TiB) of pixels: refused before anything is allocated,
    // where it used to abort the process when the allocation failed.
    for (w, h) in [(60_000, 60_000), (1 << 20, 1 << 18)] {
        let png = png_claiming(w, h);
        assert_eq!(png.len(), 68);
        let r = from_images(&[("huge.png".into(), png)]);
        assert!(matches!(&r, Err(CreateError::Image(_, m)) if m.contains("too large")), "{w}x{h}");
    }
}

#[test]
fn a_small_png_claiming_a_large_frame_is_refused_before_zero_filling() {
    // 100 MP RGBA = 400 MB is under the 2 GiB ceiling, but 68 bytes cannot hold it.
    let r = from_images(&[("big.png".into(), png_claiming(10_000, 10_000))]);
    assert!(matches!(&r, Err(CreateError::Image(_, m)) if m.contains("too large")));
}

/// Likewise a PNG: the png crate's limits don't cover the frame buffer, which its header sizes
fn png_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn push_png_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let crc = png_crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// (60000x60000 RGBA is 14.4 GB). Refused before anything is allocated, not after.
#[test]
fn a_png_claiming_enormous_dimensions_is_refused() {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&60_000u32.to_be_bytes());
    ihdr.extend_from_slice(&60_000u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_png_chunk(&mut png, *b"IHDR", &ihdr);
    // A zlib stream holding one zero byte: far too little data, but a well-formed start.
    push_png_chunk(&mut png, *b"IDAT", &[0x78, 0x01, 0x01, 0x01, 0x00, 0xFE, 0xFF, 0x00, 0x00, 0x01, 0x00, 0x01]);
    push_png_chunk(&mut png, *b"IEND", &[]);
    match from_images(&[("huge.png".into(), png)]) {
        Err(CreateError::Image(_, m)) => assert!(m.contains("too large"), "{m}"),
        other => panic!("expected a refusal, got {:?}", other.map(|_| ())),
    }
}

#[test]
fn images_export_as_jpeg_unchanged_and_others_as_png() {
    let doc = reopen(
        &from_images(&[("photo.png".into(), png_bytes(true)), ("scan.jpg".into(), jpeg_bytes()), ("flat.png".into(), png_bytes(false))]).unwrap(),
    );
    let out = extract_images(&doc, &[0, 1, 2], 0);
    assert!(out.skipped.is_empty(), "{:?}", out.skipped);
    let kinds: Vec<(usize, &str, u32, u32)> = out.images.iter().map(|i| (i.page, i.extension, i.width, i.height)).collect();
    assert_eq!(kinds, [(0, "png", 4, 2), (1, "jpg", 3, 2), (2, "png", 4, 2)]);
    assert_eq!(out.images[1].data, jpeg_bytes(), "JPEG data is written as is");
    // The PNG round-trips the pixels, with the soft mask as alpha.
    let img = craft_image_codecs::decode_as_with(craft_image_codecs::Format::Png, &out.images[0].data, &craft_image_codecs::DecodeOptions::default())
        .unwrap();
    assert_eq!(img.layout(), craft_image_codecs::ChannelLayout::Rgba);
    let buf = img.as_u8().unwrap();
    assert_eq!(&buf[..8], &[200, 200, 200, 0, 200, 200, 200, 200]);
    // Pages filter; small images can be left out.
    assert_eq!(extract_images(&doc, &[2], 0).images.len(), 1);
    assert!(extract_images(&doc, &[0, 1, 2], 3).images.iter().all(|i| i.width.min(i.height) >= 3));
}

#[test]
fn indexed_and_one_bit_images_decode() {
    let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
    // Replace the page's image with a 4×1 indexed image (two colours) and add a 1-bit mask.
    let page = pdfcraft_model::pages(&doc)[0].clone();
    let res = doc.resolve(page.dict.get(b"Resources").unwrap()).as_dict().cloned().unwrap();
    let xo = doc.resolve(res.get(b"XObject").unwrap()).as_dict().cloned().unwrap();
    let (_, r) = xo.iter().next().map(|(k, v)| (k.clone(), v.as_ref().unwrap())).unwrap();
    let mut d = Dict::new();
    d.set(b"Type".to_vec(), Object::name("XObject"));
    d.set(b"Subtype".to_vec(), Object::name("Image"));
    d.set(b"Width".to_vec(), Object::Int(4));
    d.set(b"Height".to_vec(), Object::Int(1));
    d.set(b"BitsPerComponent".to_vec(), Object::Int(1));
    d.set(
        b"ColorSpace".to_vec(),
        Object::Array(vec![
            Object::name("Indexed"),
            Object::name("DeviceRGB"),
            Object::Int(1),
            Object::String(PdfString::literal(vec![255, 0, 0, 0, 0, 255])),
        ]),
    );
    doc.set(r, Object::Stream(Stream::from_raw(d, vec![0b0101_0000])));
    let out = extract_images(&doc, &[0], 0);
    let img = craft_image_codecs::decode_as_with(craft_image_codecs::Format::Png, &out.images[0].data, &craft_image_codecs::DecodeOptions::default())
        .unwrap();
    let buf = img.as_u8().unwrap();
    assert_eq!(&buf[..12], &[255, 0, 0, 0, 0, 255, 255, 0, 0, 0, 0, 255]);
}

#[test]
fn jpeg_2000_images_are_embedded_as_is() {
    // A JP2 file: signature, ftyp, jp2h (ihdr 30 × 20, 3 components; resc 5906 px/m ≈ 150 dpi),
    // and a (stub) codestream.
    let bx = |ty: &[u8], payload: &[u8]| {
        let mut v = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(ty);
        v.extend_from_slice(payload);
        v
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&20u32.to_be_bytes());
    ihdr.extend_from_slice(&30u32.to_be_bytes());
    ihdr.extend_from_slice(&[0, 3, 7, 7, 0, 0]);
    let mut resc = Vec::new();
    for _ in 0..2 {
        resc.extend_from_slice(&5906u16.to_be_bytes());
        resc.extend_from_slice(&1u16.to_be_bytes());
    }
    resc.extend_from_slice(&[0, 0]);
    let jp2h = [bx(b"ihdr", &ihdr), bx(b"res ", &bx(b"resc", &resc))].concat();
    let file = [JP2_SIGNATURE.to_vec(), bx(b"ftyp", b"jp2 \0\0\0\0jp2 "), bx(b"jp2h", &jp2h), bx(b"jp2c", &[0xFF, 0x4F, 0xFF, 0x51])].concat();
    let doc = reopen(&from_images(&[("photo.jp2".into(), file.clone())]).unwrap());
    let p = &pages(&doc)[0];
    let m = media(p);
    assert!((m[2] - 30.0 * 72.0 / 150.0).abs() < 0.2 && (m[3] - 20.0 * 72.0 / 150.0).abs() < 0.2, "{m:?}");
    let out = extract_images(&doc, &[0], 0);
    assert!(out.images.is_empty() && out.skipped.len() == 1, "JPX can't be exported yet: {:?}", out.skipped);
    // A raw codestream: the size comes from SIZ.
    let mut siz = vec![0xFF, 0x4F, 0xFF, 0x51, 0, 41, 0, 0];
    for v in [64u32, 48, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    let doc = reopen(&from_images(&[("raw.j2k".into(), siz)]).unwrap());
    assert_eq!(media(&pages(&doc)[0])[2], 64.0);
}

#[test]
fn text_files_are_decoded_by_byte_order_mark_then_utf8_then_code_page() {
    let utf16 = |text: &str, big: bool| -> Vec<u8> {
        let mut v = if big { vec![0xFE, 0xFF] } else { vec![0xFF, 0xFE] };
        for u in text.encode_utf16() {
            v.extend_from_slice(&if big { u.to_be_bytes() } else { u.to_le_bytes() });
        }
        v
    };
    assert_eq!(decode_text("Kış İstanbul".as_bytes()), "Kış İstanbul");
    assert_eq!(decode_text(b"\xEF\xBB\xBFMerhaba"), "Merhaba", "a UTF-8 byte order mark is dropped");
    assert_eq!(decode_text(&utf16("Kış İstanbul\r\nŞubat", false)), "Kış İstanbul\r\nŞubat");
    assert_eq!(decode_text(&utf16("Grüße 日本", true)), "Grüße 日本");
    // Not UTF-8: Windows-1254 for Turkish, 1252 for other Western text (Icelandic included).
    assert_eq!(decode_text(b"K\xFD\xFE \xDDstanbul \xF0\xFC\xE7"), "Kış İstanbul ğüç");
    assert_eq!(decode_text(b"\xDE\xF3r\xF0ur \xE1 \xEDslandi"), "Þórður á íslandi");
    assert_eq!(decode_text(b"caf\xE9 \x80 5"), "café € 5");
    // Odd and broken input never fails.
    assert_eq!(decode_text(&[0xFF, 0xFE, b'A']), "\u{FFFD}");
    assert_eq!(decode_text(b""), "");
}

#[test]
fn source_kind_tells_pdfs_images_and_text_apart() {
    assert_eq!(source_kind("a.bin", b"%PDF-1.7\n"), Some(SourceKind::Pdf));
    assert_eq!(source_kind("a.txt", b"junk before\n%PDF-1.4"), Some(SourceKind::Pdf), "a header after leading junk");
    assert_eq!(source_kind("a", &png_bytes(false)), Some(SourceKind::Image));
    assert_eq!(source_kind("a.txt", &jpeg_bytes()), Some(SourceKind::Image), "bytes win over the name");
    assert_eq!(source_kind("notes.TXT", b"hello"), Some(SourceKind::Text));
    assert_eq!(source_kind("notes.text", b""), Some(SourceKind::Text));
    // Text that merely starts like a BMP stays text; a truncated BMP header is not an image.
    assert_eq!(source_kind("b.txt", b"BMW drivers"), Some(SourceKind::Text));
    assert_eq!(source_kind("b.bmp", b"BM"), None);
    assert_eq!(source_kind("a.docx", b"PK\x03\x04"), Some(SourceKind::Office), "Office documents convert through LibreOffice");
    assert_eq!(source_kind("", b""), None);
    // Only the GIF versions Create decodes count as images, so detection never promises a
    // conversion that then fails.
    assert_eq!(source_kind("a.gif", b"GIF8x not a gif"), None);
    assert_eq!(source_kind("notes.txt", b"GIF8 is a word here"), Some(SourceKind::Text));
}

/// BigTIFF (version 43, used for large scans) is detected and converted like a classic TIFF.
#[test]
fn bigtiff_images_become_pages() {
    let mut img = craft_image_codecs::Image::from_u8(4, 2, craft_image_codecs::ChannelLayout::Gray, vec![128; 8]).unwrap();
    img.meta.dpi = Some((144.0, 144.0));
    let opts = craft_image_codecs::EncodeOptions { tiff_bigtiff: true, ..Default::default() };
    let tif = craft_image_codecs::encode(&img, craft_image_codecs::Format::Tiff, &opts).unwrap();
    assert!(tif.starts_with(b"II+\0"), "the encoder wrote a BigTIFF");
    assert_eq!(source_kind("scan.tif", &tif), Some(SourceKind::Image));
    let doc = reopen(&from_images(&[("scan.tif".into(), tif)]).unwrap());
    assert_eq!(pages(&doc).len(), 1);
    assert_eq!(media(&pages(&doc)[0]), [0.0, 0.0, 2.0, 1.0], "4×2 px at 144 dpi");
}

/// A PCX header for a `w` by `h` image at 72 dpi.
fn pcx_header(version: u8, bits: u8, planes: u8, stride: u16, w: u16, h: u16) -> Vec<u8> {
    let mut pcx = vec![0u8; 128];
    pcx[..4].copy_from_slice(&[0x0A, version, 1, bits]);
    pcx[8..10].copy_from_slice(&(w - 1).to_le_bytes());
    pcx[10..12].copy_from_slice(&(h - 1).to_le_bytes());
    pcx[12..14].copy_from_slice(&72u16.to_le_bytes());
    pcx[14..16].copy_from_slice(&72u16.to_le_bytes());
    pcx[65] = planes;
    pcx[66..68].copy_from_slice(&stride.to_le_bytes());
    pcx
}

/// A 24-bit PCX: each scanline holds a red, a green and a blue row.
#[test]
fn pcx_images_become_pages() {
    let mut pcx = pcx_header(5, 8, 3, 2, 2, 2);
    pcx.extend_from_slice(&[10, 11, 20, 21, 30, 31]);
    pcx.extend_from_slice(&[40, 41, 50, 51, 60, 61]);
    let embedded = super::pcx("a.pcx", &pcx).unwrap();
    assert_eq!(embedded.data, [10, 20, 30, 11, 21, 31, 40, 50, 60, 41, 51, 61]);
    let doc = reopen(&from_images(&[("a.pcx".into(), pcx)]).unwrap());
    assert_eq!(pages(&doc).len(), 1);
    assert_eq!(media(&pages(&doc)[0]), [0.0, 0.0, 2.0, 2.0]);
    assert_eq!(image_of(&doc, 0).name(b"ColorSpace"), Some(&b"DeviceRGB"[..]));
}

#[test]
fn a_pcx_run_may_cross_planes_but_not_scanlines() {
    // 0xC4 repeats 7 four times: the red row and half of the green one
    let mut pcx = pcx_header(5, 8, 3, 2, 2, 1);
    pcx.extend_from_slice(&[0xC4, 7, 8, 9]);
    assert_eq!(super::pcx("a.pcx", &pcx).unwrap().data[..], [7, 7, 8, 7, 7, 9]);
    let mut pcx = pcx_header(5, 8, 3, 2, 2, 2);
    pcx.extend_from_slice(&[0xC8, 7, 1, 2, 3, 4]);
    assert!(super::pcx("a.pcx", &pcx).is_err(), "eight bytes in a six-byte scanline");
}

#[test]
fn an_8_bit_pcx_uses_its_palette_and_is_grey_without_one() {
    let mut pcx = pcx_header(5, 8, 1, 2, 2, 1);
    pcx.extend_from_slice(&[1, 2]);
    assert_eq!(super::pcx("a.pcx", &pcx).unwrap().data[..], [1, 1, 1, 2, 2, 2], "no palette: grey");
    pcx.push(0x0C);
    let mut palette = vec![0u8; 768];
    palette[3..9].copy_from_slice(&[9, 8, 7, 6, 5, 4]);
    pcx.extend_from_slice(&palette);
    assert_eq!(super::pcx("a.pcx", &pcx).unwrap().data[..], [9, 8, 7, 6, 5, 4]);
}

#[test]
fn bit_plane_pcx_images_read_their_palette() {
    // version 2, one plane: black and white
    let mut pcx = pcx_header(2, 1, 1, 2, 2, 1);
    pcx.extend_from_slice(&[0b1000_0000, 0]);
    assert!(from_images(&[("a.pcx".into(), pcx.clone())]).is_ok(), "an old version is still a PCX");
    assert_eq!(super::pcx("a.pcx", &pcx).unwrap().data[..], [255, 255, 255, 0, 0, 0]);
    // two planes: colour 3 is at byte 16 + 9
    let mut pcx = pcx_header(5, 1, 2, 1, 1, 1);
    pcx[25..28].copy_from_slice(&[1, 2, 3]);
    pcx.extend_from_slice(&[0x80, 0x80]);
    assert_eq!(super::pcx("a.pcx", &pcx).unwrap().data[..], [1, 2, 3]);
}

#[test]
fn damaged_pcx_headers_and_bodies_are_refused() {
    let no_planes = pcx_header(5, 8, 0, 2, 2, 1);
    let no_stride = pcx_header(5, 8, 3, 0, 2, 1);
    let short_stride = pcx_header(5, 8, 3, 1, 2, 1);
    let short_body = pcx_header(5, 8, 3, 2, 2, 1);
    for bytes in [no_planes, no_stride, short_stride, short_body] {
        assert!(super::pcx("a.pcx", &bytes).is_err());
    }
    assert!(super::pcx("a.pcx", &[0x0A, 5, 1, 8]).is_err(), "no header");
}

/// A synthetic ICC profile: a 128-byte header (size, device class, colour space, `acsp`) and
/// some payload. Only the header is read.
fn icc_profile(space: &[u8; 4]) -> Vec<u8> {
    let mut p = vec![0u8; 300];
    p[..4].copy_from_slice(&300u32.to_be_bytes());
    p[12..16].copy_from_slice(b"prtr");
    p[16..20].copy_from_slice(space);
    p[36..40].copy_from_slice(b"acsp");
    for (i, b) in p.iter_mut().enumerate().skip(128) {
        *b = i as u8;
    }
    p
}

/// A minimal CMYK JPEG header (SOI, Adobe APP14, `profile` in two APP2 ICC_PROFILE chunks,
/// SOF0 3×2 with four components, EOI).
fn cmyk_jpeg_bytes(profile: &[u8]) -> Vec<u8> {
    let mut v = vec![0xFF, 0xD8];
    v.extend_from_slice(&[0xFF, 0xEE, 0, 14, b'A', b'd', b'o', b'b', b'e', 0, 100, 0, 0, 0, 0, 2]);
    let (a, b) = profile.split_at(profile.len() / 2);
    // Written out of order: the sequence numbers decide.
    for (seq, part) in [(2u8, b), (1, a)] {
        v.extend_from_slice(&[0xFF, 0xE2]);
        v.extend_from_slice(&(2 + 14 + part.len() as u16).to_be_bytes());
        v.extend_from_slice(b"ICC_PROFILE\0");
        v.extend_from_slice(&[seq, 2]);
        v.extend_from_slice(part);
    }
    v.extend_from_slice(&[0xFF, 0xC0, 0, 20, 8, 0, 2, 0, 3, 4, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0, 4, 0x11, 0]);
    v.extend_from_slice(&[0xFF, 0xD9]);
    v
}

/// The ICC profile behind an image's colour space: (`/N`, `/Alternate`, profile bytes, object).
fn icc_of(doc: &Document, image: &Dict) -> Option<(i64, Vec<u8>, Vec<u8>, Object)> {
    let cs = image.get(b"ColorSpace")?.as_array()?.clone();
    assert_eq!(cs.first().and_then(Object::as_name), Some(&b"ICCBased"[..]));
    let r = cs.get(1)?.clone();
    let Object::Stream(s) = &*doc.resolve(&r) else { panic!("the ICC profile is not a stream") };
    Some((s.dict.int(b"N")?, s.dict.name(b"Alternate")?.to_vec(), s.decoded().unwrap(), r))
}

/// Move the synthetic fixture's frame before its application segments.
fn jpeg_frame_first(mut bytes: Vec<u8>) -> Vec<u8> {
    let at = bytes.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    let len = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
    let frame: Vec<_> = bytes.drain(at..at + 2 + len).collect();
    bytes.splice(2..2, frame);
    bytes
}

#[test]
fn jpeg_fill_bytes_and_metadata_after_frame_are_preserved() {
    let profile = icc_profile(b"CMYK");
    let mut bytes = jpeg_frame_first(cmyk_jpeg_bytes(&profile));
    // Fill before SOF and APP14, including multiple consecutive fill bytes.
    bytes.splice(24..24, [0xFF, 0xFF]);
    bytes.insert(2, 0xFF);
    let doc = reopen(&from_images(&[("filled.jpg".into(), bytes.clone())]).unwrap());
    let image = image_of(&doc, 0);
    let (n, alt, data, _) = icc_of(&doc, &image).unwrap();
    assert_eq!((n, alt.as_slice(), data), (4, &b"DeviceCMYK"[..], profile));
    assert!(image.contains(b"Decode"), "APP14 after SOF still inverts CMYK");
    assert_eq!(extract_images(&doc, &[0], 0).images[0].data, bytes);

    let embedded = jpeg("density.jpg", &jpeg_frame_first(jpeg_bytes()), Default::default()).unwrap();
    assert_eq!(embedded.px, (3, 2));
    assert_eq!(embedded.dpi, (300.0, 300.0), "JFIF after SOF is read");

    // A mismatched profile found after SOF still falls back leniently, as in #729.
    let bytes = jpeg_frame_first(cmyk_jpeg_bytes(&icc_profile(b"RGB ")));
    let doc = reopen(&from_images(&[("mismatch.jpg".into(), bytes)]).unwrap());
    assert_eq!(image_of(&doc, 0).name(b"ColorSpace"), Some(&b"DeviceCMYK"[..]));
}

#[test]
fn jpeg_segment_scan_stops_at_sos_or_eoi() {
    let profile = icc_profile(b"CMYK");
    for marker in [0xDA, 0xD9] {
        let mut bytes = jpeg_frame_first(cmyk_jpeg_bytes(&profile));
        bytes.truncate(bytes.len() - 2);
        // Neither marker needs a segment length to stop metadata scanning. The trailing
        // invalid APP2 would fail if entropy data or bytes after EOI were walked.
        bytes.extend_from_slice(&[0xFF, 0xFF, marker, 0xFF, 0xE2, 0, 1]);
        let probe = probe_jpeg(&bytes).unwrap();
        assert_eq!(probe.icc, Some(profile.clone()));
        assert_eq!((probe.width, probe.height), (3, 2));
        let embedded = jpeg("boundary.jpg", &bytes, Default::default());
        if marker == 0xD9 {
            // What follows the end of the image is left behind, whatever it is.
            let embedded = embedded.unwrap();
            assert_eq!((embedded.icc, embedded.px), (Some(profile.clone()), (3, 2)));
            assert!(embedded.data.ends_with(&[0xFF, 0xFF, 0xD9]));
        } else {
            // A scan header that runs past the end of the file has no picture after it, and
            // nobody can say what its bytes are: they are not embedded.
            assert!(embedded.is_err());
        }
    }
}

#[test]
fn jpeg_segment_scan_rejects_truncated_or_invalid_lengths() {
    for tail in [&[0xFF][..], &[0xFF, 0xFF], &[0xFF, 0xE2], &[0xFF, 0xE2, 0], &[0xFF, 0xE2, 0, 0], &[0xFF, 0xE2, 0, 1], &[0xFF, 0xE2, 0, 3]] {
        let mut bytes = jpeg_bytes();
        bytes.truncate(bytes.len() - 2);
        bytes.extend_from_slice(tail);
        assert!(jpeg("truncated.jpg", &bytes, Default::default()).is_err(), "tail: {tail:?}");
    }
}

#[test]
fn embedded_icc_profiles_tag_the_image_colour_space() {
    // A CMYK JPEG keeps its profile as /ICCBased (N 4), its data byte for byte and its Decode.
    let cmyk = icc_profile(b"CMYK");
    let jpeg = cmyk_jpeg_bytes(&cmyk);
    let rgb = icc_profile(b"RGB ");
    let png = {
        let mut img = craft_image_codecs::Image::from_u8(2, 1, craft_image_codecs::ChannelLayout::Rgb, vec![10, 20, 30, 40, 50, 60]).unwrap();
        img.icc = Some(rgb.clone());
        craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &craft_image_codecs::EncodeOptions::default()).unwrap()
    };
    let doc = reopen(&from_images(&[("a.jpg".into(), jpeg.clone()), ("b.jpg".into(), jpeg.clone()), ("c.png".into(), png)]).unwrap());
    let (n, alt, data, first) = icc_of(&doc, &image_of(&doc, 0)).expect("the CMYK JPEG is ICC-tagged");
    assert_eq!((n, alt.as_slice(), data), (4, &b"DeviceCMYK"[..], cmyk.clone()));
    assert!(image_of(&doc, 0).contains(b"Decode"), "Adobe CMYK stays inverted");
    let p = &pages(&doc)[0];
    let res = doc.resolve(p.get(b"Resources").unwrap()).as_dict().cloned().unwrap();
    let xo = doc.resolve(res.get(b"XObject").unwrap()).as_dict().cloned().unwrap();
    let Object::Stream(s) = &*doc.resolve(xo.get(b"Im0").unwrap()) else { panic!() };
    assert_eq!(*s.raw, jpeg, "the JPEG data is embedded as is");
    let (_, _, _, second) = icc_of(&doc, &image_of(&doc, 1)).unwrap();
    assert_eq!(first, second, "images with the same profile share one profile object");
    // A PNG iCCP profile tags an RGB image (N 3).
    let (n, alt, data, _) = icc_of(&doc, &image_of(&doc, 2)).expect("the PNG is ICC-tagged");
    assert_eq!((n, alt.as_slice(), data), (3, &b"DeviceRGB"[..], rgb.clone()));
    // The colour space is still exported as CMYK / RGB.
    let out = extract_images(&doc, &[0, 1, 2], 0);
    assert_eq!(out.images.len(), 3, "{:?}", out.skipped);

    // A profile for another colour space, a damaged one or a missing chunk: the device space.
    let mut no_acsp = cmyk.clone();
    no_acsp[36] = b'x';
    let missing_chunk = {
        let mut v = cmyk_jpeg_bytes(&cmyk);
        // Drop the first APP2 segment (sequence 2 of 2).
        let at = v.windows(2).position(|w| w == [0xFF, 0xE2]).unwrap();
        let len = u16::from_be_bytes([v[at + 2], v[at + 3]]) as usize;
        v.drain(at..at + 2 + len);
        v
    };
    for (what, bytes) in [("an RGB profile", cmyk_jpeg_bytes(&rgb)), ("no acsp", cmyk_jpeg_bytes(&no_acsp)), ("a missing chunk", missing_chunk)] {
        let doc = reopen(&from_images(&[("x.jpg".into(), bytes)]).unwrap());
        assert_eq!(image_of(&doc, 0).name(b"ColorSpace"), Some(&b"DeviceCMYK"[..]), "{what}");
    }

    // image_xobject (stamps, signatures, inserted images) tags its image the same way.
    let mut doc = Document::new_empty();
    let (r, _) = image_xobject(&mut doc, "a.jpg", &jpeg).unwrap();
    let Object::Stream(s) = &*doc.get(r) else { panic!() };
    assert_eq!(icc_of(&doc, &s.dict).map(|(n, ..)| n), Some(4));
}

/// Replaces page 0's image with the stream `image` builds (it can add objects, e.g. a mask).
fn with_image(doc: &mut Document, image: impl FnOnce(&mut Document) -> Stream) {
    let page = pdfcraft_model::pages(doc)[0].clone();
    let res = doc.resolve(page.dict.get(b"Resources").unwrap()).as_dict().cloned().unwrap();
    let xo = doc.resolve(res.get(b"XObject").unwrap()).as_dict().cloned().unwrap();
    let r = xo.iter().next().map(|(_, v)| v.as_ref().unwrap()).unwrap();
    let s = image(doc);
    doc.set(r, Object::Stream(s));
}

fn image_dict(w: i64, h: i64, space: &str, bpc: i64) -> Dict {
    let mut d = Dict::new();
    d.set(b"Type".to_vec(), Object::name("XObject"));
    d.set(b"Subtype".to_vec(), Object::name("Image"));
    d.set(b"Width".to_vec(), Object::Int(w));
    d.set(b"Height".to_vec(), Object::Int(h));
    d.set(b"ColorSpace".to_vec(), Object::name(space));
    d.set(b"BitsPerComponent".to_vec(), Object::Int(bpc));
    d
}

/// The exported file's extension and its pixels as RGBA.
fn exported_rgba(doc: &Document) -> (&'static str, Vec<u8>) {
    let out = extract_images(doc, &[0], 0);
    assert!(out.skipped.is_empty(), "{:?}", out.skipped);
    let img = &out.images[0];
    let ext = if img.extension == "jpg" { "jpg" } else { "png" };
    let decoded = craft_image_codecs::decode(&img.data).unwrap().to_rgba8();
    (ext, decoded)
}

fn alphas(rgba: &[u8]) -> Vec<u8> {
    rgba.as_chunks::<4>().0.iter().map(|p| p[3]).collect()
}

/// A 4×2 grey JPEG (mid grey).
fn real_jpeg() -> Vec<u8> {
    let img = craft_image_codecs::Image::from_u8(4, 2, craft_image_codecs::ChannelLayout::Gray, vec![128u8; 8]).unwrap();
    let opts = craft_image_codecs::EncodeOptions { jpeg_quality: 95, ..Default::default() };
    craft_image_codecs::encode(&img, craft_image_codecs::Format::Jpeg, &opts).unwrap()
}

#[test]
fn jpeg_images_with_a_soft_mask_export_as_png_with_alpha() {
    // Issue #645: a cut-out photo (JPEG with an /SMask) lost its transparent background.
    let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
    with_image(&mut doc, |doc| {
        let mask = Stream::from_raw(image_dict(4, 2, "DeviceGray", 8), vec![0, 255, 0, 255, 255, 0, 255, 0]);
        let m = doc.add(Object::Stream(mask));
        let mut d = image_dict(4, 2, "DeviceGray", 8);
        d.set(b"Filter".to_vec(), Object::name("DCTDecode"));
        d.set(b"SMask".to_vec(), Object::Ref(m));
        Stream::from_raw(d, real_jpeg())
    });
    let (ext, rgba) = exported_rgba(&doc);
    assert_eq!(ext, "png", "a JPEG with transparency is written as a PNG");
    assert_eq!(alphas(&rgba), [0, 255, 0, 255, 255, 0, 255, 0]);
    assert!(rgba.as_chunks::<4>().0.iter().all(|p| p[0].abs_diff(128) <= 4 && p[0] == p[1] && p[1] == p[2]), "{rgba:?}");
    // Without a mask the JPEG is still written as is.
    let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
    with_image(&mut doc, |_| {
        let mut d = image_dict(4, 2, "DeviceGray", 8);
        d.set(b"Filter".to_vec(), Object::name("DCTDecode"));
        Stream::from_raw(d, real_jpeg())
    });
    let out = extract_images(&doc, &[0], 0);
    assert_eq!((out.images[0].extension, &out.images[0].data), ("jpg", &real_jpeg()));
}

#[test]
/// Both image export paths apply mask intervals independently of the image's component Decode.
fn soft_mask_decode_ranges_become_exported_alpha() {
    for indirect in [false, true] {
        for (range, expected) in [
            ([0.25, 0.75], [64, 128, 191]),
            ([0.75, 0.25], [191, 127, 64]),
            ([1.0, 0.0], [255, 127, 0]),
            ([-1.0, 2.0], [0, 129, 255]),
            ([0.5, 0.5], [128, 128, 128]),
        ] {
            let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
            with_image(&mut doc, |doc| {
                let endpoints = range.into_iter().map(|v| {
                    let value = Object::Real(v);
                    if indirect { Object::Ref(doc.add(value)) } else { value }
                });
                let decode = Object::Array(endpoints.collect());
                let decode = if indirect { Object::Ref(doc.add(decode)) } else { decode };
                let mut mask = image_dict(3, 1, "DeviceGray", 8);
                mask.set(b"Decode".to_vec(), decode);
                let mask = doc.add(Object::Stream(Stream::from_raw(mask, vec![0, 128, 255])));
                let mut image = image_dict(3, 1, "DeviceRGB", 8);
                image.set(b"SMask".to_vec(), Object::Ref(mask));
                image.set(b"Decode".to_vec(), decode_array(&[1.0, 0.0, 0.0, 1.0, 0.0, 1.0]));
                Stream::from_raw(image, [0, 64, 255].repeat(3))
            });
            let doc = reopen(&doc);
            let out = extract_images(&doc, &[0], 0);
            assert!(out.skipped.is_empty(), "{:?}", out.skipped);
            assert_eq!(out.images.len(), 1);
            let pixels = exported_png_pixels(&out.images[0].data);
            assert_eq!(alphas(&pixels), expected, "Decode {range:?}, indirect={indirect}");
            assert!(pixels.as_chunks::<4>().0.iter().all(|p| p[..3] == [255, 64, 255]), "image component Decode stays independent");
            let (ext, bytes) = image_file(&doc, out.images[0].object).unwrap();
            assert_eq!(ext, "png");
            assert_eq!(exported_png_pixels(&bytes), pixels, "Save Image As and Export all images agree");
        }
    }
}

#[test]
/// Packed and JPEG samples map to opacity before resizing to their image's dimensions.
fn soft_mask_decode_maps_packed_and_jpeg_masks_before_resizing() {
    for jpeg in [false, true] {
        let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
        with_image(&mut doc, |doc| {
            let mask = if jpeg {
                let mut mask = image_dict(4, 2, "DeviceGray", 8);
                mask.set(b"Filter".to_vec(), Object::name("DCTDecode"));
                mask.set(b"Decode".to_vec(), decode_array(&[0.25, 0.25]));
                Stream::from_raw(mask, real_jpeg())
            } else {
                let mut mask = image_dict(2, 1, "DeviceGray", 1);
                mask.set(b"Decode".to_vec(), decode_array(&[-1.0, 2.0]));
                Stream::from_raw(mask, vec![0b0100_0000])
            };
            let mask = doc.add(Object::Stream(mask));
            let mut image = image_dict(4, 2, "DeviceRGB", 8);
            image.set(b"SMask".to_vec(), Object::Ref(mask));
            Stream::from_raw(image, vec![10; 24])
        });
        // Clipping before resizing differs from resizing first, then clipping to [0, 255].
        let expected = if jpeg { vec![64; 8] } else { vec![0, 64, 191, 255, 0, 64, 191, 255] };
        assert_eq!(alphas(&exported_rgba(&reopen(&doc)).1), expected, "jpeg={jpeg}");
    }
}

#[test]
fn soft_masks_of_another_size_and_stencil_and_colour_key_masks_become_alpha() {
    // A 2×1 soft mask on a 4×2 image is scaled to the image's size.
    let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
    with_image(&mut doc, |doc| {
        let m = doc.add(Object::Stream(Stream::from_raw(image_dict(2, 1, "DeviceGray", 8), vec![0, 255])));
        let mut d = image_dict(4, 2, "DeviceRGB", 8);
        d.set(b"SMask".to_vec(), Object::Ref(m));
        Stream::from_raw(d, vec![10; 24])
    });
    let a = alphas(&exported_rgba(&doc).1);
    assert!(a[0] < 64 && a[3] > 192 && a[4] < 64 && a[7] > 192, "{a:?}");

    // A stencil /Mask: its 1 samples hide the image.
    let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
    with_image(&mut doc, |doc| {
        let mut md = Dict::new();
        md.set(b"Type".to_vec(), Object::name("XObject"));
        md.set(b"Subtype".to_vec(), Object::name("Image"));
        md.set(b"Width".to_vec(), Object::Int(4));
        md.set(b"Height".to_vec(), Object::Int(2));
        md.set(b"ImageMask".to_vec(), Object::Bool(true));
        let m = doc.add(Object::Stream(Stream::from_raw(md, vec![0b1100_0000, 0b0011_0000])));
        let mut d = image_dict(4, 2, "DeviceRGB", 8);
        d.set(b"Mask".to_vec(), Object::Ref(m));
        Stream::from_raw(d, vec![10; 24])
    });
    assert_eq!(alphas(&exported_rgba(&doc).1), [0, 0, 255, 255, 255, 255, 0, 0]);

    // A colour-key /Mask: pure white pixels are transparent.
    let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
    with_image(&mut doc, |_| {
        let mut d = image_dict(2, 1, "DeviceRGB", 8);
        d.set(b"Mask".to_vec(), Object::Array([250, 255, 250, 255, 250, 255].map(Object::Int).to_vec()));
        Stream::from_raw(d, vec![255, 255, 255, 255, 0, 0])
    });
    assert_eq!(exported_rgba(&doc).1, [255, 255, 255, 0, 255, 0, 0, 255]);

    // A soft mask with /Matte: the colours are un-blended from the matte colour.
    let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
    with_image(&mut doc, |doc| {
        let mut md = image_dict(2, 1, "DeviceGray", 8);
        md.set(b"Matte".to_vec(), Object::Array(vec![Object::Int(1)]));
        let m = doc.add(Object::Stream(Stream::from_raw(md, vec![255, 128])));
        let mut d = image_dict(2, 1, "DeviceGray", 8);
        d.set(b"SMask".to_vec(), Object::Ref(m));
        // Black at half alpha, pre-blended with white: 255 + (0 − 255) × 128 / 255 ≈ 127.
        Stream::from_raw(d, vec![0, 127])
    });
    let rgba = exported_rgba(&doc).1;
    assert_eq!(rgba[..4], [0, 0, 0, 255]);
    assert!(rgba[4] <= 2 && rgba[7] == 128, "{rgba:?}");
}

#[test]
fn damaged_masks_and_sizes_never_panic() {
    for (w, h, mw, mh, data) in [(4, 2, -3, 1, vec![]), (4, 2, i64::MAX, 2, vec![0; 8]), (-4, 2, 4, 2, vec![0; 8]), (4, 2, 4, 2, vec![])] {
        let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
        with_image(&mut doc, |doc| {
            let m = doc.add(Object::Stream(Stream::from_raw(image_dict(mw, mh, "DeviceGray", 8), data.clone())));
            let mut d = image_dict(w, h, "DeviceRGB", 8);
            d.set(b"SMask".to_vec(), Object::Ref(m));
            d.set(b"Mask".to_vec(), Object::Array(vec![Object::Real(f64::NAN), Object::Int(-5)]));
            Stream::from_raw(d, vec![10; 24])
        });
        let page = pdfcraft_model::pages(&doc)[0].clone();
        let res = doc.resolve(page.dict.get(b"Resources").unwrap()).as_dict().cloned().unwrap();
        let xo = doc.resolve(res.get(b"XObject").unwrap()).as_dict().cloned().unwrap();
        let r = xo.iter().next().map(|(_, v)| v.as_ref().unwrap()).unwrap();
        let _ = extract_images(&doc, &[0], 0);
        let _ = image_file(&doc, r);
    }
}

#[test]
fn a_jpeg_with_thousands_of_extended_xmp_chunks_keeps_its_mask() {
    // Export decodes a JPEG with a soft mask, or a JPEG soft mask, to make a PNG with alpha. A JPEG
    // whose Extended XMP chunks would take the decoder quadratic time is decoded without them,
    // which is linear in what is left, so the mask survives; a JPEG mask past the same bound is
    // still left out, without reaching the decoder.
    let flood = crate::upright_image::tests::with_extended_xmp_chunks(&real_jpeg(), 5_000);
    let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
    with_image(&mut doc, |doc| {
        let mask = doc.add(Object::Stream(Stream::from_raw(image_dict(4, 2, "DeviceGray", 8), vec![0; 8])));
        let mut d = image_dict(4, 2, "DeviceGray", 8);
        d.set(b"Filter".to_vec(), Object::name("DCTDecode"));
        d.set(b"SMask".to_vec(), Object::Ref(mask));
        Stream::from_raw(d, flood.clone())
    });
    crate::extract::JPEGS_DECODED.with(|n| n.set(0));
    let out = extract_images(&doc, &[0], 0);
    assert_eq!(out.images[0].extension, "png");
    assert_eq!(crate::extract::JPEGS_DECODED.with(std::cell::Cell::get), 1);
    // The chunks themselves are gone, so the decoder never saw them.
    assert!(!out.images[0].data.windows(5).any(|w| w == b"http:"));

    crate::extract::JPEGS_DECODED.with(|n| n.set(0));

    let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
    with_image(&mut doc, |doc| {
        let mut md = image_dict(4, 2, "DeviceGray", 8);
        md.set(b"Filter".to_vec(), Object::name("DCTDecode"));
        let mask = doc.add(Object::Stream(Stream::from_raw(md, flood.clone())));
        let mut d = image_dict(4, 2, "DeviceRGB", 8);
        d.set(b"SMask".to_vec(), Object::Ref(mask));
        Stream::from_raw(d, vec![10; 24])
    });
    assert_eq!(alphas(&exported_rgba(&doc).1), [255; 8]);
    assert_eq!(crate::extract::JPEGS_DECODED.with(std::cell::Cell::get), 0);
}

#[test]
fn indexed_image_export_clamps_samples_to_hival() {
    for palette in [vec![255, 0, 0, 0, 0, 255], vec![255, 0, 0, 0, 0, 255, 0, 255, 0, 255, 255, 255]] {
        let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
        let page = pdfcraft_model::pages(&doc)[0].clone();
        let res = doc.resolve(page.dict.get(b"Resources").unwrap()).as_dict().cloned().unwrap();
        let xo = doc.resolve(res.get(b"XObject").unwrap()).as_dict().cloned().unwrap();
        let image = xo.iter().next().unwrap().1.as_ref().unwrap();
        let mut dict = Dict::new();
        dict.set(b"Type".to_vec(), Object::name("XObject"));
        dict.set(b"Subtype".to_vec(), Object::name("Image"));
        dict.set(b"Width".to_vec(), Object::Int(4));
        dict.set(b"Height".to_vec(), Object::Int(1));
        dict.set(b"BitsPerComponent".to_vec(), Object::Int(2));
        dict.set(
            b"ColorSpace".to_vec(),
            Object::Array(vec![Object::name("Indexed"), Object::name("DeviceRGB"), Object::Int(1), Object::String(PdfString::literal(palette))]),
        );
        // Default Decode preserves sample values0,1,2,3. Values2 and3 clamp to hival1.
        doc.set(image, Object::Stream(Stream::from_raw(dict, vec![0b0001_1011])));
        let out = extract_images(&doc, &[0], 0);
        assert!(out.skipped.is_empty(), "{:?}", out.skipped);
        assert_eq!(out.images.len(), 1);
        assert_eq!(exported_png_pixels(&out.images[0].data), vec![255, 0, 0, 0, 0, 255, 0, 0, 255, 0, 0, 255]);
    }
}

fn exported_png_pixels(bytes: &[u8]) -> Vec<u8> {
    let img = craft_image_codecs::decode_as_with(craft_image_codecs::Format::Png, bytes, &craft_image_codecs::DecodeOptions::default()).unwrap();
    img.as_u8().unwrap().to_vec()
}

fn indexed_export_fixture(
    hival: Object,
    palette: Vec<u8>,
    stream_table: bool,
    indirect_hival: bool,
    bpc: i64,
    samples: Vec<u8>,
) -> (Document, pdfcraft_cos::ObjRef) {
    let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
    let page = pdfcraft_model::pages(&doc)[0].clone();
    let res = doc.resolve(page.dict.get(b"Resources").unwrap()).as_dict().cloned().unwrap();
    let xo = doc.resolve(res.get(b"XObject").unwrap()).as_dict().cloned().unwrap();
    let image = xo.iter().next().unwrap().1.as_ref().unwrap();
    let table = if stream_table {
        Object::Ref(doc.add(Object::Stream(Stream::flate(Dict::new(), &palette))))
    } else {
        Object::String(PdfString::literal(palette))
    };
    let hival = if indirect_hival { Object::Ref(doc.add(hival)) } else { hival };
    let mut dict = Dict::new();
    dict.set(b"Type".to_vec(), Object::name("XObject"));
    dict.set(b"Subtype".to_vec(), Object::name("Image"));
    dict.set(b"Width".to_vec(), Object::Int(4));
    dict.set(b"Height".to_vec(), Object::Int(1));
    dict.set(b"BitsPerComponent".to_vec(), Object::Int(bpc));
    dict.set(b"ColorSpace".to_vec(), Object::Array(vec![Object::name("Indexed"), Object::name("DeviceRGB"), hival, table]));
    doc.set(image, Object::Stream(Stream::from_raw(dict, samples)));
    (doc, image)
}

#[test]
fn indexed_hival_resolves_indirect_values_and_stream_palettes() {
    for (bpc, samples) in [(2, vec![0x1b]), (4, vec![0x01, 0x23]), (8, vec![0, 1, 2, 255])] {
        let (doc, image) = indexed_export_fixture(Object::Int(1), vec![255, 0, 0, 0, 0, 255], true, true, bpc, samples);
        let (ext, bytes) = crate::extract::image_file(&doc, image).unwrap();
        assert_eq!(ext, "png");
        assert_eq!(exported_png_pixels(&bytes), vec![255, 0, 0, 0, 0, 255, 0, 0, 255, 0, 0, 255]);
    }
}

#[test]
fn indexed_lookup_stream_has_a_size_cap() {
    // A lookup table needs 256 × 4 bytes at most; a 1 MiB one is refused, not decoded whole.
    let mut palette = vec![255, 0, 0, 0, 0, 255];
    palette.resize(1 << 20, 0);
    let (doc, image) = indexed_export_fixture(Object::Int(1), palette, true, false, 8, vec![0, 1, 0, 1]);
    assert!(crate::extract::image_file(&doc, image).unwrap_err().contains("lookup table"));
}

#[test]
fn indexed_hival_boundary_values_keep_valid_palette_entries() {
    let palette: Vec<u8> = (0..=255u8).flat_map(|i| [i, 255 - i, 17]).collect();
    for high in [0, 255] {
        let (doc, image) = indexed_export_fixture(Object::Int(high), palette.clone(), false, false, 8, vec![0, 1, 254, 255]);
        let (_, bytes) = crate::extract::image_file(&doc, image).unwrap();
        let expected: Vec<u8> = [0u8, 1, 254, 255]
            .into_iter()
            .flat_map(|i| {
                let i = i.min(high as u8);
                [i, 255 - i, 17]
            })
            .collect();
        assert_eq!(exported_png_pixels(&bytes), expected);
    }
}

#[test]
fn indexed_hival_rejects_invalid_values_without_panicking() {
    for high in [Object::Int(-1), Object::Int(256), Object::Real(1.0), Object::Null, Object::name("bad")] {
        let (doc, image) = indexed_export_fixture(high, vec![255, 0, 0], false, false, 8, vec![0; 4]);
        assert!(crate::extract::image_file(&doc, image).unwrap_err().contains("invalid hival"));
        let out = extract_images(&doc, &[0], 0);
        assert!(out.images.is_empty());
        assert_eq!(out.skipped.len(), 1);
        assert!(out.skipped[0].2.contains("invalid hival"));
    }
}

#[test]
fn indexed_hival_clamping_preserves_raw_colour_key_mask_samples() {
    let (mut doc, image) = indexed_export_fixture(Object::Int(1), vec![255, 0, 0, 0, 0, 255], false, false, 2, vec![0x1b]);
    let Object::Stream(mut stream) = (*doc.get(image)).clone() else { panic!("image stream") };
    stream.dict.set(b"Mask".to_vec(), Object::Array(vec![Object::Int(2), Object::Int(2)]));
    doc.set(image, Object::Stream(stream));
    let (_, bytes) = crate::extract::image_file(&doc, image).unwrap();
    assert_eq!(exported_png_pixels(&bytes), vec![255, 0, 0, 255, 0, 0, 255, 255, 0, 0, 255, 0, 0, 0, 255, 255]);
}

#[test]
fn indexed_hival_missing_element_returns_export_error() {
    let (mut doc, image) = indexed_export_fixture(Object::Int(1), vec![255, 0, 0], false, false, 8, vec![0; 4]);
    let Object::Stream(mut stream) = (*doc.get(image)).clone() else { panic!("image stream") };
    stream.dict.set(b"ColorSpace".to_vec(), Object::Array(vec![Object::name("Indexed"), Object::name("DeviceRGB")]));
    doc.set(image, Object::Stream(stream));
    assert!(crate::extract::image_file(&doc, image).unwrap_err().contains("invalid hival"));
}

#[test]
fn indexed_hival_keeps_existing_short_palette_fallback() {
    let (doc, image) = indexed_export_fixture(Object::Int(1), vec![255, 0, 0], false, false, 2, vec![0x1b]);
    let (_, bytes) = crate::extract::image_file(&doc, image).unwrap();
    assert_eq!(exported_png_pixels(&bytes), vec![255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
}

/// Save and reopen a synthetic image before checking both export entry points.
fn decode_fixture(dict: Dict, samples: Vec<u8>) -> (Document, pdfcraft_cos::ObjRef) {
    let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
    with_image(&mut doc, |_| Stream::from_raw(dict, samples));
    let doc = reopen(&doc);
    let page = pdfcraft_model::pages(&doc)[0].clone();
    let res = doc.resolve(page.dict.get(b"Resources").unwrap());
    let xo = doc.resolve(res.as_dict().unwrap().get(b"XObject").unwrap());
    let image = xo.as_dict().unwrap().iter().next().unwrap().1.as_ref().unwrap();
    (doc, image)
}

fn assert_decode_pixels(dict: Dict, samples: Vec<u8>, expected: &[u8]) {
    let (doc, image) = decode_fixture(dict, samples);
    let out = extract_images(&doc, &[0], 0);
    assert!(out.skipped.is_empty(), "{:?}", out.skipped);
    assert_eq!(out.images.len(), 1);
    assert_eq!(exported_png_pixels(&out.images[0].data), expected);
    let (ext, bytes) = image_file(&doc, image).unwrap();
    assert_eq!(ext, "png");
    assert_eq!(exported_png_pixels(&bytes), expected);
}

fn decode_array(values: &[f64]) -> Object {
    Object::Array(values.iter().copied().map(Object::Real).collect())
}

#[test]
fn lossless_decode_maps_each_component_before_colour_conversion() {
    for (space, samples, decode, expected) in [
        ("DeviceRGB", vec![0, 64, 255], vec![1., 0., 0., 1., 0., 1.], [255, 64, 255]),
        ("DeviceRGB", vec![0, 64, 255], vec![0., 1., 1., 0., 0., 1.], [0, 191, 255]),
        ("DeviceGray", vec![0], vec![0.2, 0.8], [51, 51, 51]),
        ("DeviceGray", vec![128], vec![-1., 2.], [129, 129, 129]),
        ("DeviceCMYK", vec![0, 0, 0, 0], vec![0., 1., 1., 0., 0., 1., 0., 1.], [255, 0, 255]),
    ] {
        let mut dict = image_dict(1, 1, space, 8);
        dict.set(b"Decode".to_vec(), decode_array(&decode));
        assert_decode_pixels(dict, samples, &expected);
    }
}

#[test]
fn lossless_decode_scales_packed_samples_by_their_bit_depth() {
    let mut dict = image_dict(4, 1, "DeviceGray", 2);
    dict.set(b"Decode".to_vec(), decode_array(&[0.2, 0.8]));
    assert_decode_pixels(dict, vec![0x1b], &[51, 51, 51, 102, 102, 102, 153, 153, 153, 204, 204, 204]);
}

#[test]
fn lossless_decode_identity_and_defaults_keep_depth_and_row_padding() {
    for (bpc, samples, expected) in [
        (1, vec![0x7f, 0xff], vec![0, 0, 0, 255, 255, 255]),
        (2, vec![0x7f, 0xbf], vec![85, 85, 85, 170, 170, 170]),
        (4, vec![0x5f, 0xaf], vec![85, 85, 85, 170, 170, 170]),
        (8, vec![85, 170], vec![85, 85, 85, 170, 170, 170]),
        (16, vec![85, 255, 170, 0], vec![85, 85, 85, 170, 170, 170]),
    ] {
        for decode in [None, Some(Object::Null), Some(decode_array(&[0., 1.]))] {
            let mut dict = image_dict(1, 2, "DeviceGray", bpc);
            if let Some(decode) = decode {
                dict.set(b"Decode".to_vec(), decode);
            }
            assert_decode_pixels(dict, samples.clone(), &expected);
        }
    }
}

#[test]
fn lossless_indexed_decode_rounds_in_index_units_then_clamps() {
    let palette = vec![10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120];
    for (bpc, samples, decode, expected) in [
        (2, vec![0x1b], Some(vec![3., 0.]), vec![100, 110, 120, 70, 80, 90, 40, 50, 60, 10, 20, 30]),
        (2, vec![0x1b], Some(vec![-1., 5.]), vec![10, 20, 30, 40, 50, 60, 100, 110, 120, 100, 110, 120]),
        (2, vec![0x1b], Some(vec![0.5, 0.5]), vec![40, 50, 60, 40, 50, 60, 40, 50, 60, 40, 50, 60]),
        (8, vec![0, 1, 2, 255], None, vec![10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120]),
        // Existing 16-bit policy retains the high byte, 42 / 255 * 3 < 0.5.
        (16, vec![0x2a, 0xab, 0, 0, 255, 255, 128, 0], Some(vec![0., 3.]), vec![10, 20, 30, 10, 20, 30, 100, 110, 120, 70, 80, 90]),
    ] {
        let (mut doc, image) = indexed_export_fixture(Object::Int(3), palette.clone(), false, false, bpc, samples);
        if let Some(decode) = decode {
            let Object::Stream(mut stream) = (*doc.get(image)).clone() else { panic!() };
            stream.dict.set(b"Decode".to_vec(), decode_array(&decode));
            doc.set(image, Object::Stream(stream));
        }
        let doc = reopen(&doc);
        let out = extract_images(&doc, &[0], 0);
        assert!(out.skipped.is_empty(), "{:?}", out.skipped);
        assert_eq!(exported_png_pixels(&out.images[0].data), expected);
        let (_, bytes) = image_file(&doc, out.images[0].object).unwrap();
        assert_eq!(exported_png_pixels(&bytes), expected);
    }
}

#[test]
fn lossless_decode_keeps_colour_key_comparisons_in_raw_samples() {
    let mut dict = image_dict(2, 1, "DeviceGray", 8);
    dict.set(b"Decode".to_vec(), decode_array(&[0.2, 0.8]));
    dict.set(b"Mask".to_vec(), Object::Array(vec![Object::Int(0), Object::Int(0)]));
    assert_decode_pixels(dict, vec![0, 255], &[51, 51, 51, 0, 204, 204, 204, 255]);

    let (mut doc, image) = indexed_export_fixture(Object::Int(1), vec![255, 0, 0, 0, 0, 255], false, false, 2, vec![0x1b]);
    let Object::Stream(mut stream) = (*doc.get(image)).clone() else { panic!() };
    stream.dict.set(b"Decode".to_vec(), decode_array(&[3., 0.]));
    stream.dict.set(b"Mask".to_vec(), Object::Array(vec![Object::Int(2), Object::Int(2)]));
    doc.set(image, Object::Stream(stream));
    let doc = reopen(&doc);
    let out = extract_images(&doc, &[0], 0);
    let expected = [0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 0, 255, 0, 0, 255];
    assert_eq!(exported_png_pixels(&out.images[0].data), expected);
    let (_, bytes) = image_file(&doc, out.images[0].object).unwrap();
    assert_eq!(exported_png_pixels(&bytes), expected);
}

#[test]
fn lossless_decode_resolves_indirect_arrays_and_endpoints() {
    let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
    with_image(&mut doc, |doc| {
        let lo = doc.add(Object::Real(0.2));
        let hi = doc.add(Object::Real(0.8));
        let decode = doc.add(Object::Array(vec![Object::Ref(lo), Object::Ref(hi)]));
        let mut dict = image_dict(1, 1, "DeviceGray", 8);
        dict.set(b"Decode".to_vec(), Object::Ref(decode));
        Stream::from_raw(dict, vec![0])
    });
    let doc = reopen(&doc);
    let out = extract_images(&doc, &[0], 0);
    assert_eq!(exported_png_pixels(&out.images[0].data), [51, 51, 51]);
    let (_, bytes) = image_file(&doc, out.images[0].object).unwrap();
    assert_eq!(exported_png_pixels(&bytes), [51, 51, 51]);

    let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
    with_image(&mut doc, |doc| {
        let decode = doc.add(Object::Null);
        let mut dict = image_dict(1, 1, "DeviceGray", 8);
        dict.set(b"Decode".to_vec(), Object::Ref(decode));
        Stream::from_raw(dict, vec![64])
    });
    let doc = reopen(&doc);
    let out = extract_images(&doc, &[0], 0);
    assert_eq!(exported_png_pixels(&out.images[0].data), [64, 64, 64]);
    let (_, bytes) = image_file(&doc, out.images[0].object).unwrap();
    assert_eq!(exported_png_pixels(&bytes), [64, 64, 64]);
}

#[test]
fn lossless_decode_interpolation_avoids_endpoint_difference_overflow() {
    let (mut doc, image) = decode_fixture(image_dict(3, 1, "DeviceGray", 8), vec![0, 64, 255]);
    let Object::Stream(mut stream) = (*doc.get(image)).clone() else { panic!() };
    stream.dict.set(b"Decode".to_vec(), decode_array(&[-f64::MAX, f64::MAX]));
    doc.set(image, Object::Stream(stream));
    let expected = [0, 0, 0, 0, 0, 0, 255, 255, 255];
    let out = extract_images(&doc, &[0], 0);
    assert_eq!(exported_png_pixels(&out.images[0].data), expected);
    let (_, bytes) = image_file(&doc, image).unwrap();
    assert_eq!(exported_png_pixels(&bytes), expected);
}

#[test]
fn lossless_decode_falls_back_to_the_default_mapping_when_malformed() {
    for (space, samples, decode, expected) in [
        ("DeviceRGB", vec![0, 64, 255], decode_array(&[1., 0.]), [0, 64, 255]),
        ("DeviceGray", vec![64], Object::name("bad"), [64, 64, 64]),
        ("DeviceGray", vec![64], decode_array(&[]), [64, 64, 64]),
        ("DeviceGray", vec![64], decode_array(&[0.]), [64, 64, 64]),
        ("DeviceGray", vec![64], decode_array(&[1., 0., 0., 1.]), [64, 64, 64]),
        ("DeviceGray", vec![64], Object::Array(vec![Object::Int(1), Object::name("bad")]), [64, 64, 64]),
        ("DeviceGray", vec![64], Object::Array(vec![Object::Int(1), Object::Null]), [64, 64, 64]),
    ] {
        let mut dict = image_dict(1, 1, space, 8);
        dict.set(b"Decode".to_vec(), decode);
        assert_decode_pixels(dict, samples, &expected);
    }
    // Non-finite reals cannot be serialized as PDF numbers. Exercise the in-memory input.
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut dict = image_dict(1, 1, "DeviceGray", 8);
        dict.set(b"Decode".to_vec(), decode_array(&[1., value]));
        let (mut doc, image) = decode_fixture(image_dict(1, 1, "DeviceGray", 8), vec![64]);
        doc.set(image, Object::Stream(Stream::from_raw(dict, vec![64])));
        let out = extract_images(&doc, &[0], 0);
        assert!(out.skipped.is_empty(), "{:?}", out.skipped);
        assert_eq!(exported_png_pixels(&out.images[0].data), [64, 64, 64]);
        let (_, bytes) = image_file(&doc, image).unwrap();
        assert_eq!(exported_png_pixels(&bytes), [64, 64, 64]);
    }
}

/// An 8×8 baseline JPEG of one flat colour with four components, stored as `samples`, and an
/// Adobe APP14 segment with `transform` (0: CMYK, 2: YCCK).
fn flat_four_component_jpeg(samples: [u8; 4], transform: u8) -> Vec<u8> {
    flat_jpeg(&samples, Some(transform))
}

/// An 8×8 baseline JPEG of one flat colour, stored as `samples` (one for each component, which
/// are numbered from 1), with an Adobe APP14 segment with the transform `adobe` if any.
fn flat_jpeg(samples: &[u8], adobe: Option<u8>) -> Vec<u8> {
    fn put(bits: &mut Vec<bool>, value: u32, n: u32) {
        bits.extend((0..n).rev().map(|i| value >> i & 1 == 1));
    }
    let n = samples.len() as u8;
    let mut v = vec![0xFF, 0xD8];
    if let Some(transform) = adobe {
        v.extend_from_slice(&[0xFF, 0xEE, 0, 14, b'A', b'd', b'o', b'b', b'e', 0, 100, 0, 0, 0, 0, transform]);
    }
    v.extend_from_slice(&[0xFF, 0xDB, 0, 67, 0]);
    v.extend_from_slice(&[1; 64]);
    v.extend_from_slice(&[0xFF, 0xC0, 0, 8 + 3 * n, 8, 0, 8, 0, 8, n]);
    for id in 1..=n {
        v.extend_from_slice(&[id, 0x11, 0]);
    }
    // DC table: categories 0 to 11 with four-bit codes equal to the category. AC table: EOB, "0".
    v.extend_from_slice(&[0xFF, 0xC4, 0, 31, 0x00, 0, 0, 0, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    v.extend(0..12u8);
    v.extend_from_slice(&[0xFF, 0xC4, 0, 20, 0x10, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    v.extend_from_slice(&[0xFF, 0xDA, 0, 6 + 2 * n, n]);
    for id in 1..=n {
        v.extend_from_slice(&[id, 0]);
    }
    v.extend_from_slice(&[0, 63, 0]);
    let mut bits = Vec::new();
    for &s in samples {
        // With every quantiser 1, a flat block's DC coefficient is 8 × (sample − 128).
        let dc = (i32::from(s) - 128) * 8;
        let category = 32 - dc.unsigned_abs().leading_zeros();
        put(&mut bits, category, 4);
        put(&mut bits, if dc < 0 { (dc + (1 << category) - 1) as u32 } else { dc as u32 }, category);
        put(&mut bits, 0, 1);
    }
    bits.resize(bits.len().div_ceil(8) * 8, true);
    for byte in bits.chunks(8).map(|b| b.iter().fold(0u8, |a, &x| a << 1 | u8::from(x))) {
        v.push(byte);
        if byte == 0xFF {
            v.push(0);
        }
    }
    v.extend_from_slice(&[0xFF, 0xD9]);
    v
}

#[test]
fn cmyk_and_ycck_jpegs_export_in_the_colours_the_page_shows() {
    // Issue #1640: in a PDF a CMYK JPEG's samples are ink amounts, inverted only by its /Decode,
    // while JPEG decoders and image viewers read them inverted (Adobe's convention for files).
    // Exported cyan came out red. YCCK samples (Y 179, Cb 171, Cr 1) are cyan ink too.
    let inverting = Object::Array([1, 0, 1, 0, 1, 0, 1, 0].map(Object::Int).to_vec());
    for (what, samples, transform, decode, masked) in [
        ("CMYK", [255, 0, 0, 0], 0, None, true),
        ("YCCK", [179, 171, 1, 0], 2, None, true),
        ("inverted CMYK with an inverting /Decode", [0, 255, 255, 255], 0, Some(&inverting), true),
        ("CMYK without a mask", [255, 0, 0, 0], 0, None, false),
        ("inverted CMYK with an inverting /Decode, without a mask", [0, 255, 255, 255], 0, Some(&inverting), false),
    ] {
        let jpeg = flat_four_component_jpeg(samples, transform);
        let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
        with_image(&mut doc, |doc| {
            let mut d = image_dict(8, 8, "DeviceCMYK", 8);
            d.set(b"Filter".to_vec(), Object::name("DCTDecode"));
            if let Some(decode) = decode {
                d.set(b"Decode".to_vec(), decode.clone());
            }
            if masked {
                let m = doc.add(Object::Stream(Stream::from_raw(image_dict(8, 8, "DeviceGray", 8), vec![255; 64])));
                d.set(b"SMask".to_vec(), Object::Ref(m));
            }
            Stream::from_raw(d, jpeg.clone())
        });
        let (ext, rgba) = exported_rgba(&doc);
        assert!(rgba.as_chunks::<4>().0.iter().all(|p| p[0] <= 6 && p[1] >= 249 && p[2] >= 249), "{what}: {:?}", &rgba[..4]);
        if decode.is_some() && !masked {
            // Inverted like an image file expects: still written as is.
            assert_eq!((ext, &extract_images(&doc, &[0], 0).images[0].data), ("jpg", &jpeg), "{what}");
        }
    }
}

/// A 60 x 20 JPEG at `dpi` x 72 dpi, tagged with EXIF `orientation` (6: shown turned 90 degrees
/// clockwise).
pub(crate) fn phone_jpeg(orientation: u8, dpi: u16) -> Vec<u8> {
    oriented_jpeg(craft_image_codecs::ChannelLayout::Rgb, orientation, dpi)
}

/// [`phone_jpeg`] with the samples of `layout` (grey, RGB or CMYK).
pub(crate) fn oriented_jpeg(layout: craft_image_codecs::ChannelLayout, orientation: u8, dpi: u16) -> Vec<u8> {
    let image = craft_image_codecs::Image::from_u8(60, 20, layout, vec![20; 60 * 20 * layout.channels()]).unwrap();
    let jpeg = craft_image_codecs::encode(&image, craft_image_codecs::Format::Jpeg, &craft_image_codecs::EncodeOptions::default()).unwrap();
    let mut exif = b"Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
    exif.extend_from_slice(&[orientation, 0, 0, 0, 0, 0, 0, 0]);
    let mut out = jpeg[..2].to_vec();
    // JFIF APP0 with pixel density in inches (`dpi` x 72 dpi).
    out.extend_from_slice(&[0xff, 0xe0, 0x00, 0x10]);
    out.extend_from_slice(b"JFIF\0\x01\x01\x01");
    out.extend_from_slice(&dpi.to_be_bytes());
    out.extend_from_slice(&72u16.to_be_bytes());
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(&[0xff, 0xe1]);
    out.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(&exif);
    out.extend_from_slice(&jpeg[2..]);
    out
}

#[test]
fn a_turned_jpeg_keeps_its_size_on_the_page_in_every_colour_model() {
    // A four-component JPEG has no JFIF header, so the turned bytes cannot say their density:
    // the page came out at 72 dpi, 20 x 60 pt instead of 20 x 30 pt.
    use craft_image_codecs::ChannelLayout::{Cmyk, Gray, Rgb};
    for (layout, space) in [(Gray, "DeviceGray"), (Rgb, "DeviceRGB"), (Cmyk, "DeviceCMYK")] {
        let photo = oriented_jpeg(layout, 6, 144);
        let doc = reopen(&from_images(&[("photo.jpg".into(), photo)]).unwrap());
        let m = media(&pages(&doc)[0]);
        assert!((m[2] - 20.0).abs() < 0.01 && (m[3] - 30.0).abs() < 0.01, "{space}: {m:?}");
        let img = image_of(&doc, 0);
        assert_eq!((img.int(b"Width"), img.int(b"Height")), (Some(20), Some(60)), "{space}");
        assert_eq!(img.name(b"ColorSpace"), Some(space.as_bytes()), "{space}");
        // Nothing but the pixels came along: no EXIF block, not even one made for the density.
        let saved = write_full(&doc, &SaveOptions::default()).unwrap();
        assert!(saved.windows(4).any(|w| w == [0xFF, 0xD8, 0xFF, if layout == Cmyk { 0xEE } else { 0xE0 }]), "{space}: the JPEG is stored as it is");
        for private in [&b"Exif\0\0"[..], b"http://ns.adobe.com/xap/1.0/"] {
            assert!(!saved.windows(private.len()).any(|w| w == private), "{space}: {private:?}");
        }
    }
}

#[test]
fn a_jpeg_with_an_exif_orientation_becomes_an_upright_page() {
    let doc = reopen(&from_images(&[("photo.jpg".into(), phone_jpeg(6, 144)), ("plain.jpg".into(), phone_jpeg(1, 72))]).unwrap());
    // Stored 60 x 20 px at 144 x 72 dpi; turned it is 20 x 60 px at 72 x 144 dpi: 20 x 30 pt.
    let m0 = media(&pages(&doc)[0]);
    assert!((m0[2] - 20.0).abs() < 0.01 && (m0[3] - 30.0).abs() < 0.01, "{m0:?}");
    let img = image_of(&doc, 0);
    assert_eq!((img.int(b"Width"), img.int(b"Height")), (Some(20), Some(60)));
    // "As stored" stays as it is.
    let m1 = media(&pages(&doc)[1]);
    assert!((m1[2] - 60.0).abs() < 0.01 && (m1[3] - 20.0).abs() < 0.01, "{m1:?}");
    let img = image_of(&doc, 1);
    assert_eq!((img.int(b"Width"), img.int(b"Height")), (Some(60), Some(20)));
}

#[test]
fn a_cyclic_indexed_colour_space_is_refused() {
    let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
    // 5 0 obj [/Indexed 5 0 R 255 <00>]: the base is the indexed space itself.
    let cs = doc.add(Object::Null);
    doc.set(cs, Object::Array(vec![Object::name("Indexed"), Object::Ref(cs), Object::Int(255), Object::String(PdfString::literal(vec![0]))]));
    with_image(&mut doc, |_| {
        let mut dict = image_dict(1, 1, "DeviceGray", 8);
        dict.set(b"ColorSpace".to_vec(), Object::Ref(cs));
        Stream::from_raw(dict, vec![0])
    });
    let out = extract_images(&doc, &[0], 0);
    assert!(out.images.is_empty());
    assert_eq!(out.skipped.len(), 1, "{:?}", out.skipped);
}

/// A baseline TIFF of one uncompressed strip of 1-bit samples, `packed` rows each starting on a
/// byte, 0 for black (BlackIsZero; TIFF 6.0, section 3): the `tiff` crate writes no 1-bit images.
fn one_bit_tiff(w: u32, h: u32, packed: &[u8]) -> Vec<u8> {
    // Tag, type (3 SHORT, 4 LONG), value; the strip follows the IFD.
    let entries: [(u16, u16, u32); 8] =
        [(256, 4, w), (257, 4, h), (258, 3, 1), (259, 3, 1), (262, 3, 1), (273, 4, 0), (278, 4, h), (279, 4, packed.len() as u32)];
    let strip = 8 + 2 + entries.len() as u32 * 12 + 4;
    let mut out = b"II*\0".to_vec();
    out.extend(8u32.to_le_bytes());
    out.extend((entries.len() as u16).to_le_bytes());
    for (tag, kind, value) in entries {
        let value = if tag == 273 { strip } else { value };
        out.extend(tag.to_le_bytes());
        out.extend(kind.to_le_bytes());
        out.extend(1u32.to_le_bytes());
        match kind {
            3 => out.extend((value as u16).to_le_bytes().into_iter().chain([0, 0])),
            _ => out.extend(value.to_le_bytes()),
        }
    }
    out.extend(0u32.to_le_bytes());
    out.extend_from_slice(packed);
    out
}

/// A bilevel TIFF (one bit a sample) stays one bit, stored as Group 4 when that is smaller, and
/// exports as its picture.
#[test]
fn a_one_bit_tiff_is_stored_as_group_4() {
    let (w, h) = (1200u32, 240u32);
    let bits = strokes(w, h);
    let stride = (w as usize).div_ceil(8);
    let picture: Vec<bool> =
        (0..(w * h) as usize).map(|i| bits[i / w as usize * stride + i % w as usize / 8] & (0x80 >> (i % w as usize % 8)) != 0).collect();
    let doc = from_images(&[("scan.tif".into(), one_bit_tiff(w, h, &bits))]).unwrap();
    let im = image_of(&doc, 0);
    assert_eq!((im.int(b"BitsPerComponent"), im.name(b"Filter")), (Some(1), Some(&b"CCITTFaxDecode"[..])));
    let out = extract_images(&doc, &[0], 0);
    assert!(out.skipped.is_empty(), "{:?}", out.skipped);
    assert_eq!(exported_white(&out.images[0].data), picture);
}

/// A TIFF of `pages` 64×64 gray pages, then (with `unreadable`) one whose samples Create can't read.
fn gray_tiff(pages: usize, unreadable: bool) -> Vec<u8> {
    let mut ifds = Vec::with_capacity(pages + usize::from(unreadable));
    for _ in 0..pages {
        let mut ifd = craft_tiff::IfdBuilder::new()
            .with(craft_tiff::tags::IMAGE_WIDTH, craft_tiff::Value::Long(vec![64]))
            .with(craft_tiff::tags::IMAGE_LENGTH, craft_tiff::Value::Long(vec![64]))
            .with(craft_tiff::tags::BITS_PER_SAMPLE, craft_tiff::Value::Short(vec![8]))
            .with(craft_tiff::tags::COMPRESSION, craft_tiff::Value::Short(vec![1]))
            .with(craft_tiff::tags::PHOTOMETRIC, craft_tiff::Value::Short(vec![1]))
            .with(craft_tiff::tags::SAMPLES_PER_PIXEL, craft_tiff::Value::Short(vec![1]));
        ifd.set_image(craft_tiff::ImageData::Strips { rows_per_strip: 64, strips: vec![vec![128; 64 * 64]] });
        ifds.push(ifd);
    }
    if unreadable {
        // 32-bit IEEE float RGB (SampleFormat = 3), unreadable by Create.
        let mut ifd = craft_tiff::IfdBuilder::new()
            .with(craft_tiff::tags::IMAGE_WIDTH, craft_tiff::Value::Long(vec![1]))
            .with(craft_tiff::tags::IMAGE_LENGTH, craft_tiff::Value::Long(vec![1]))
            .with(craft_tiff::tags::BITS_PER_SAMPLE, craft_tiff::Value::Short(vec![32, 32, 32]))
            .with(craft_tiff::tags::COMPRESSION, craft_tiff::Value::Short(vec![1]))
            .with(craft_tiff::tags::PHOTOMETRIC, craft_tiff::Value::Short(vec![2]))
            .with(craft_tiff::tags::SAMPLES_PER_PIXEL, craft_tiff::Value::Short(vec![3]))
            .with(craft_tiff::tags::SAMPLE_FORMAT, craft_tiff::Value::Short(vec![3, 3, 3]));
        let f = 0.5f32.to_le_bytes();
        let px: Vec<u8> = [f, f, f].concat();
        ifd.set_image(craft_tiff::ImageData::Strips { rows_per_strip: 1, strips: vec![px] });
        ifds.push(ifd);
    }
    craft_tiff::TiffWriter::new(craft_tiff::ByteOrder::Little, false).write(&ifds).unwrap()
}

/// Many small IFDs can each decode to a large page: the pages a TIFF keeps in memory together
/// are bounded, and embedding one image reads only its first page.
#[test]
fn tiff_pages_are_decoded_within_a_total_budget() {
    let tif = gray_tiff(3, false);
    assert!(matches!(tiff_pages_within("t.tif", &tif, usize::MAX, 10_000), Err(CreateError::Image(..))), "12 KiB of pages past a 10 KB budget");
    assert_eq!(tiff_pages_within("t.tif", &tif, usize::MAX, 20_000).unwrap().len(), 3);
    let tif = gray_tiff(1, true);
    let mut doc = Document::new_empty();
    assert!(image_xobject(&mut doc, "t.tif", &tif).is_ok(), "the unreadable last page is never decoded");
}

/// A TIFF whose list of directories ends in damage (the last directory's link points past the end
/// of the file, or back at the first directory) still lists its leading pages. Converting only
/// those would lose the rest silently: the whole file is refused, with the count that was read.
/// Placing it as one picture reads only the first page, which is intact.
#[test]
fn a_tiff_with_a_damaged_page_list_is_refused_instead_of_cut_short() {
    let intact = gray_tiff(2, false);
    let info = craft_image_codecs::tiff_info(&intact).unwrap();
    assert!(info.complete);
    let (first, last) = (info.pages[0].ifd_offset, info.pages[1].ifd_offset as usize);
    let entries = usize::from(u16::from_le_bytes([intact[last], intact[last + 1]]));
    let link = last + 2 + 12 * entries;
    assert_eq!(intact[link..link + 4], [0; 4], "the last directory ends the chain");
    for (target, what) in [(intact.len() as u32 + 4096, "past the end"), (first as u32, "a cycle")] {
        let mut tif = intact.clone();
        tif[link..link + 4].copy_from_slice(&target.to_le_bytes());
        let info = craft_image_codecs::tiff_info(&tif).unwrap();
        assert!(!info.complete && info.pages.len() == 2, "{what}: two readable pages, then damage");
        match from_images(&[("cut.tif".into(), tif.clone())]) {
            Err(CreateError::Image(name, m)) => {
                assert_eq!(name, "cut.tif");
                assert!(m.contains("only 2 pages could be read"), "{what}: {m}");
            }
            other => panic!("{what}: converted a damaged page list: {:?}", other.map(|d| pages(&reopen(&d)).len())),
        }
        let mut doc = Document::new_empty();
        assert!(image_xobject(&mut doc, "cut.tif", &tif).is_ok(), "{what}: the first page alone is readable");
    }
    assert_eq!(pages(&reopen(&from_images(&[("whole.tif".into(), intact)]).unwrap())).len(), 2);
}

/// A 1-bit TIFF transparency mask directory (NewSubfileType bit 2, PhotometricInterpretation 4),
/// with bit 0 as well when `reduced`.
fn tiff_mask_ifd(reduced: bool) -> craft_tiff::IfdBuilder {
    let mut ifd = craft_tiff::IfdBuilder::new()
        .with(craft_tiff::tags::NEW_SUBFILE_TYPE, craft_tiff::Value::Long(vec![4 | u32::from(reduced)]))
        .with(craft_tiff::tags::IMAGE_WIDTH, craft_tiff::Value::Long(vec![64]))
        .with(craft_tiff::tags::IMAGE_LENGTH, craft_tiff::Value::Long(vec![64]))
        .with(craft_tiff::tags::BITS_PER_SAMPLE, craft_tiff::Value::Short(vec![1]))
        .with(craft_tiff::tags::COMPRESSION, craft_tiff::Value::Short(vec![1]))
        .with(craft_tiff::tags::PHOTOMETRIC, craft_tiff::Value::Short(vec![4]))
        .with(craft_tiff::tags::SAMPLES_PER_PIXEL, craft_tiff::Value::Short(vec![1]));
    ifd.set_image(craft_tiff::ImageData::Strips { rows_per_strip: 64, strips: vec![vec![0xF0; 8 * 64]] });
    ifd
}

/// One 64×64 gray page, as [`gray_tiff`] writes them.
fn gray_tiff_ifd() -> craft_tiff::IfdBuilder {
    let mut ifd = craft_tiff::IfdBuilder::new()
        .with(craft_tiff::tags::IMAGE_WIDTH, craft_tiff::Value::Long(vec![64]))
        .with(craft_tiff::tags::IMAGE_LENGTH, craft_tiff::Value::Long(vec![64]))
        .with(craft_tiff::tags::BITS_PER_SAMPLE, craft_tiff::Value::Short(vec![8]))
        .with(craft_tiff::tags::COMPRESSION, craft_tiff::Value::Short(vec![1]))
        .with(craft_tiff::tags::PHOTOMETRIC, craft_tiff::Value::Short(vec![1]))
        .with(craft_tiff::tags::SAMPLES_PER_PIXEL, craft_tiff::Value::Short(vec![1]));
    ifd.set_image(craft_tiff::ImageData::Strips { rows_per_strip: 64, strips: vec![vec![128; 64 * 64]] });
    ifd
}

/// A PNG's `pHYs` chunk and a JPEG's JFIF density size the page as they did before the codecs
/// were changed: both axes or none. Pixels per metre and per centimetre are converted, a unit
/// that gives only the aspect ratio is no resolution, and a zero on either axis leaves both at
/// 72 dpi.
#[test]
fn png_and_jpeg_resolutions_count_for_both_axes_or_none() {
    let near = |got: (f64, f64), want: (f64, f64), what: &str| {
        // A whole number of dpi stored as pixels per metre is read as that whole number.
        assert!((got.0 - want.0).abs() < 0.02 && (got.1 - want.1).abs() < 0.02, "{what}: {got:?}, expected {want:?}");
    };
    let png = |phys: Option<(u32, u32, u8)>| {
        let mut bytes = png_of(2, 1, TestPngColor::Grayscale, TestPngDepth::Eight, &[0, 255], None, None);
        if let Some((x, y, unit)) = phys {
            let mut chunk = Vec::new();
            push_png_chunk(&mut chunk, *b"pHYs", &[&x.to_be_bytes()[..], &y.to_be_bytes()[..], &[unit]].concat());
            // After the signature (8 bytes) and the header chunk (25).
            bytes.splice(33..33, chunk);
        }
        png_image("scan.png", &bytes).unwrap().dpi
    };
    near(png(None), (72.0, 72.0), "PNG without pHYs");
    near(png(Some((11811, 5906, 1))), (11811.0 * 0.0254, 5906.0 * 0.0254), "PNG, per metre");
    near(png(Some((11811, 5906, 0))), (72.0, 72.0), "PNG, aspect ratio only");
    near(png(Some((11811, 0, 1))), (72.0, 72.0), "PNG, no vertical value");
    near(png(Some((0, 11811, 1))), (72.0, 72.0), "PNG, no horizontal value");

    let jpg = |unit: u8, x: u16, y: u16| {
        let mut bytes = jpeg_bytes();
        // SOI, the APP0 marker and length, "JFIF\0", the version: the unit is at 13.
        bytes[13] = unit;
        bytes[14..16].copy_from_slice(&x.to_be_bytes());
        bytes[16..18].copy_from_slice(&y.to_be_bytes());
        jpeg("scan.jpg", &bytes, Default::default()).unwrap().dpi
    };
    near(jpg(1, 300, 150), (300.0, 150.0), "JPEG, per inch");
    near(jpg(2, 118, 59), (118.0 * 2.54, 59.0 * 2.54), "JPEG, per centimetre");
    near(jpg(0, 300, 150), (72.0, 72.0), "JPEG, aspect ratio only");
    near(jpg(1, 300, 0), (72.0, 72.0), "JPEG, no vertical value");
    near(jpg(1, 0, 300), (72.0, 72.0), "JPEG, no horizontal value");
}

/// A TIFF page is sized by each axis's own resolution tag. A scan tagged on one axis only keeps
/// that side's physical size and takes 72 dpi for the other; when the codec's resolution pair,
/// which needs both tags, sized the page, the tagged side fell back to 72 dpi too, and a 300 px
/// side scanned at 300 dpi came out 300 pt long instead of 72.
#[test]
fn a_tiff_resolution_counts_for_each_axis_on_its_own() {
    use craft_tiff::{Value, tags};
    let rational = |n: u32, d: u32| Value::Rational(vec![(n, d)]);
    let dpi_of = |unit: Option<u16>, x: Option<Value>, y: Option<Value>| {
        let mut ifd = gray_tiff_ifd();
        if let Some(unit) = unit {
            ifd.set(tags::RESOLUTION_UNIT, Value::Short(vec![unit]));
        }
        if let Some(x) = x {
            ifd.set(tags::X_RESOLUTION, x);
        }
        if let Some(y) = y {
            ifd.set(tags::Y_RESOLUTION, y);
        }
        let tif = craft_tiff::TiffWriter::new(craft_tiff::ByteOrder::Little, false).write(&[ifd]).unwrap();
        (tiff_pages("scan.tif", &tif, 1).unwrap().remove(0).dpi, tif)
    };
    let near = |got: (f64, f64), want: (f64, f64), what: &str| {
        assert!((got.0 - want.0).abs() < 1e-6 && (got.1 - want.1).abs() < 1e-6, "{what}: {got:?}, expected {want:?}");
    };
    // One tag only, with the unit given or left to its default (inches).
    for unit in [None, Some(2)] {
        near(dpi_of(unit, Some(rational(300, 1)), None).0, (300.0, 72.0), "only XResolution");
        near(dpi_of(unit, None, Some(rational(300, 1))).0, (72.0, 300.0), "only YResolution");
    }
    // The page itself: 64 px at 300 dpi are 15.36 pt, the untagged side 64 pt.
    let (_, tif) = dpi_of(None, Some(rational(300, 1)), None);
    let doc = reopen(&from_images(&[("scan.tif".into(), tif)]).unwrap());
    let size = media(&pages(&doc)[0]);
    assert!((size[2] - 15.36).abs() < 1e-3 && (size[3] - 64.0).abs() < 1e-3, "{size:?}");
    // Both tags, in each unit: per centimetre is converted, "no absolute unit" counts as given.
    near(dpi_of(Some(2), Some(rational(300, 1)), Some(rational(150, 1))).0, (300.0, 150.0), "inches");
    near(dpi_of(Some(3), Some(rational(100, 1)), Some(rational(50, 1))).0, (254.0, 127.0), "centimetres");
    near(dpi_of(Some(3), Some(rational(100, 1)), None).0, (254.0, 72.0), "centimetres, one tag");
    near(dpi_of(Some(1), Some(rational(200, 1)), Some(rational(100, 1))).0, (200.0, 100.0), "no absolute unit");
    // A value that is no resolution leaves its own axis at 72 and the other as tagged.
    near(dpi_of(Some(2), Some(rational(0, 1)), Some(rational(300, 1))).0, (72.0, 300.0), "zero");
    near(dpi_of(Some(2), Some(rational(300, 0)), Some(rational(300, 1))).0, (72.0, 300.0), "a zero denominator");
    near(dpi_of(Some(2), Some(rational(1, 2)), Some(rational(300, 1))).0, (72.0, 300.0), "below 1");
    near(dpi_of(Some(2), Some(Value::Short(vec![300])), Some(Value::Double(vec![f64::NAN]))).0, (300.0, 72.0), "not a number");
    near(dpi_of(None, None, None).0, (72.0, 72.0), "no tags");
}

/// A transparency mask is another image's mask, not a page: whether it hangs off a page as a
/// SubIFD or sits in the main chain, the TIFF converts and the mask gets no page of its own.
#[test]
fn a_tiff_transparency_mask_is_not_a_page() {
    let writer = craft_tiff::TiffWriter::new(craft_tiff::ByteOrder::Little, false);
    for reduced in [false, true] {
        let mut page = gray_tiff_ifd();
        page.add_sub_ifd(tiff_mask_ifd(reduced));
        let tif = writer.write(&[page, tiff_mask_ifd(reduced), gray_tiff_ifd()]).unwrap();
        let info = craft_image_codecs::tiff_info(&tif).unwrap();
        assert_eq!(info.pages.iter().filter(|p| p.kind == craft_image_codecs::TiffPageKind::Mask).count(), 2, "the fixture has both masks");
        let doc = reopen(&from_images(&[("masked.tif".into(), tif)]).unwrap());
        assert_eq!(pages(&doc).len(), 2, "two pages, no page for either mask (reduced: {reduced})");
        for page in 0..2 {
            assert_eq!(image_of(&doc, page).name(b"ColorSpace"), Some(&b"DeviceGray"[..]));
            assert_eq!(image_of(&doc, page).int(b"BitsPerComponent"), Some(8), "the page, not the 1-bit mask");
        }
    }
    // Nothing but a mask is no document: say so instead of returning one without pages.
    let only_mask = writer.write(&[tiff_mask_ifd(false)]).unwrap();
    assert!(matches!(from_images(&[("mask.tif".into(), only_mask)]), Err(CreateError::Image(_, m)) if m.contains("no full-resolution image")));
}

/// A picture kept in a SubIFD goes with the page that lists it (a preview, an original) and is
/// not a page, even when nothing flags it as reduced or as a mask: the pages are the main
/// chain's, which is also what the codec's own page count says.
#[test]
fn a_picture_in_an_unflagged_tiff_sub_ifd_is_not_a_page() {
    let mut aux = craft_tiff::IfdBuilder::new()
        .with(craft_tiff::tags::IMAGE_WIDTH, craft_tiff::Value::Long(vec![8]))
        .with(craft_tiff::tags::IMAGE_LENGTH, craft_tiff::Value::Long(vec![8]))
        .with(craft_tiff::tags::BITS_PER_SAMPLE, craft_tiff::Value::Short(vec![8]))
        .with(craft_tiff::tags::COMPRESSION, craft_tiff::Value::Short(vec![1]))
        .with(craft_tiff::tags::PHOTOMETRIC, craft_tiff::Value::Short(vec![1]))
        .with(craft_tiff::tags::SAMPLES_PER_PIXEL, craft_tiff::Value::Short(vec![1]));
    aux.set_image(craft_tiff::ImageData::Strips { rows_per_strip: 8, strips: vec![vec![7; 8 * 8]] });
    let mut first = gray_tiff_ifd();
    first.add_sub_ifd(aux);
    let tif = craft_tiff::TiffWriter::new(craft_tiff::ByteOrder::Little, false).write(&[first, gray_tiff_ifd()]).unwrap();
    let info = craft_image_codecs::tiff_info(&tif).unwrap();
    assert_eq!(info.pages.len(), 3, "the fixture has the SubIFD");
    assert!(
        info.pages[1].parent == Some(0) && info.pages[1].kind == craft_image_codecs::TiffPageKind::Page,
        "unflagged, so it reads as full resolution"
    );
    assert_eq!(tiff_document_pages(&info).count(), info.page_count(), "one count, the codec's");
    let doc = reopen(&from_images(&[("aux.tif".into(), tif)]).unwrap());
    assert_eq!(pages(&doc).len(), 2, "the two pages of the main chain");
    for page in 0..2 {
        assert_eq!(
            (image_of(&doc, page).int(b"Width"), image_of(&doc, page).int(b"Height")),
            (Some(64), Some(64)),
            "page {page}, not the 8×8 picture"
        );
    }
}

/// `tif` (little-endian, classic) with strip `strip` of the directory at `ifd` moved past the end
/// of the file: the directory list stays whole, and that strip's rows are in no file.
fn without_strip(mut tif: Vec<u8>, ifd: usize, strip: usize) -> Vec<u8> {
    let u16_at = |b: &[u8], at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
    let u32_at = |b: &[u8], at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    let gone = u32::try_from(tif.len()).unwrap() + 4096;
    for entry in (0..usize::from(u16_at(&tif, ifd))).map(|i| ifd + 2 + 12 * i) {
        if u16_at(&tif, entry) != craft_tiff::tags::STRIP_OFFSETS {
            continue;
        }
        let (kind, count) = (u16_at(&tif, entry + 2), u32_at(&tif, entry + 4) as usize);
        assert!(kind == 4 && strip < count, "StripOffsets are LONGs, one a strip");
        let values = if count == 1 { entry + 8 } else { u32_at(&tif, entry + 8) as usize };
        tif[values + 4 * strip..values + 4 * strip + 4].copy_from_slice(&gone.to_le_bytes());
        return tif;
    }
    panic!("the directory has no StripOffsets");
}

/// A TIFF whose directories are all there but whose second page lacks one of its two strips
/// decodes to a page half empty. Embedding it would pass a damaged scan off as a whole one: the
/// file is refused, and the message names the page. The first page alone is still a picture.
#[test]
fn a_tiff_page_missing_part_of_its_image_data_is_refused() {
    let page = || {
        let mut ifd = craft_tiff::IfdBuilder::new()
            .with(craft_tiff::tags::IMAGE_WIDTH, craft_tiff::Value::Long(vec![64]))
            .with(craft_tiff::tags::IMAGE_LENGTH, craft_tiff::Value::Long(vec![64]))
            .with(craft_tiff::tags::BITS_PER_SAMPLE, craft_tiff::Value::Short(vec![8]))
            .with(craft_tiff::tags::COMPRESSION, craft_tiff::Value::Short(vec![1]))
            .with(craft_tiff::tags::PHOTOMETRIC, craft_tiff::Value::Short(vec![1]))
            .with(craft_tiff::tags::SAMPLES_PER_PIXEL, craft_tiff::Value::Short(vec![1]));
        ifd.set_image(craft_tiff::ImageData::Strips { rows_per_strip: 32, strips: vec![vec![128; 64 * 32], vec![128; 64 * 32]] });
        ifd
    };
    let whole = craft_tiff::TiffWriter::new(craft_tiff::ByteOrder::Little, false).write(&[page(), page()]).unwrap();
    let info = craft_image_codecs::tiff_info(&whole).unwrap();
    let (first, second) = (info.pages[0].ifd_offset as usize, info.pages[1].ifd_offset as usize);
    let damaged = without_strip(whole.clone(), second, 1);
    let info = craft_image_codecs::tiff_info(&damaged).unwrap();
    assert!(info.complete && info.page_count() == 2, "the list of pages is whole");
    let decoded = craft_image_codecs::decode_tiff_page(&damaged, 1, &craft_image_codecs::DecodeOptions::default()).unwrap();
    assert!(cut_off(&decoded), "the decoder fills the page in and says so: {:?}", decoded.warnings);
    match from_images(&[("scan.tif".into(), damaged.clone())]) {
        Err(CreateError::Image(name, m)) => {
            assert_eq!(name, "scan.tif");
            assert!(m.contains("page 2 of the TIFF is incomplete"), "{m}");
        }
        other => panic!("converted a page with half its rows missing: {:?}", other.map(|d| pages(&reopen(&d)).len())),
    }
    let mut doc = Document::new_empty();
    assert!(image_xobject(&mut doc, "scan.tif", &damaged).is_ok(), "the first page is whole, and it is all a picture reads");
    match image_xobject(&mut doc, "scan.tif", &without_strip(whole.clone(), first, 1)) {
        Err(CreateError::Image(_, m)) => assert!(m.contains("page 1 of the TIFF is incomplete"), "{m}"),
        other => panic!("placed a picture with half its rows missing: {:?}", other.map(|(_, size)| size)),
    }
    assert_eq!(pages(&reopen(&from_images(&[("whole.tif".into(), whole)]).unwrap())).len(), 2);
}

/// A sideways photo is decoded, turned and encoded again. One whose data ends early decodes with
/// the missing rows made up, and encoding that again would make a whole-looking photo of it: it
/// is refused instead, by Create and wherever a picture is placed.
#[test]
fn a_sideways_jpeg_cut_off_in_its_data_is_not_encoded_again() {
    // Noise, so the scan is long enough to cut in the middle.
    let mut seed = 0x2545_f491u32;
    let noise: Vec<u8> = (0..96 * 96 * 3)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed >> 24) as u8
        })
        .collect();
    let image = craft_image_codecs::Image::from_u8(96, 96, craft_image_codecs::ChannelLayout::Rgb, noise).unwrap();
    let jpeg = craft_image_codecs::encode(&image, craft_image_codecs::Format::Jpeg, &craft_image_codecs::EncodeOptions::default()).unwrap();
    let mut exif = b"Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
    exif.extend_from_slice(&[6, 0, 0, 0, 0, 0, 0, 0]);
    let mut photo = jpeg[..2].to_vec();
    photo.extend_from_slice(&[0xff, 0xe1]);
    photo.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
    photo.extend_from_slice(&exif);
    photo.extend_from_slice(&jpeg[2..]);
    assert!(from_images(&[("whole.jpg".into(), photo.clone())]).is_ok(), "the whole photo converts");
    // The file stops in the middle of the scan, as a broken download does.
    let cut = photo[..photo.len() - jpeg.len() / 2].to_vec();
    let decoded = craft_image_codecs::decode(&cut).unwrap();
    assert!(cut_off(&decoded), "the decoder fills the photo in and says so: {:?}", decoded.warnings);
    assert_eq!(upright_image::upright(&cut).map(|_| ()), Err(upright_image::CutOff));
    match from_images(&[("cut.jpg".into(), cut.clone())]) {
        Err(CreateError::Image(name, m)) => {
            assert_eq!(name, "cut.jpg");
            assert!(m.contains("ends early"), "{m}");
        }
        other => panic!("encoded a cut-off photo again: {:?}", other.map(|d| pages(&reopen(&d)).len())),
    }
    let mut doc = Document::new_empty();
    assert!(matches!(image_xobject(&mut doc, "cut.jpg", &cut), Err(CreateError::Image(..))));
}

/// A TIFF of `pages` one-pixel grey pages: all directories, next to no pixels.
fn one_pixel_pages_tiff(pages: usize) -> Vec<u8> {
    let page = || {
        let mut ifd = craft_tiff::IfdBuilder::new()
            .with(craft_tiff::tags::IMAGE_WIDTH, craft_tiff::Value::Long(vec![1]))
            .with(craft_tiff::tags::IMAGE_LENGTH, craft_tiff::Value::Long(vec![1]))
            .with(craft_tiff::tags::BITS_PER_SAMPLE, craft_tiff::Value::Short(vec![8]))
            .with(craft_tiff::tags::COMPRESSION, craft_tiff::Value::Short(vec![1]))
            .with(craft_tiff::tags::PHOTOMETRIC, craft_tiff::Value::Short(vec![1]))
            .with(craft_tiff::tags::SAMPLES_PER_PIXEL, craft_tiff::Value::Short(vec![1]));
        ifd.set_image(craft_tiff::ImageData::Strips { rows_per_strip: 1, strips: vec![vec![128]] });
        ifd
    };
    let ifds: Vec<_> = (0..pages).map(|_| page()).collect();
    craft_tiff::TiffWriter::new(craft_tiff::ByteOrder::Little, false).write(&ifds).unwrap()
}

/// Converting a TIFF of n pages reads its directories a number of times that grows with n, not
/// with n²: the list of them is made once, and each page is opened from it. Each page used to be
/// opened by its number, for which the codec lists every directory of the file again: 600
/// pages read 360,600 directories, 4,000 pages 16 million, and a file of a few hundred
/// kilobytes took seconds. The count is of what this crate asks of the codec
/// (`TIFF_DIRECTORY_VISITS`), which reads the directories itself; that a page opened from a list
/// does not list them again, nor count the list again for its `MorePages` warning, is the
/// codec's to pin: nothing here can count inside it (`open_counted` in mPDF's fork of
/// craft-libs, whose test `pages_opened_with_their_count_given_do_not_count_the_list_again`
/// counts the list entries looked at). What is pinned here is that the page count is taken once
/// and handed to it.
#[test]
fn a_tiff_of_many_pages_is_converted_in_one_pass_over_its_directories() {
    let visits = |tif: &[u8], wanted: usize, pages: usize| {
        TIFF_DIRECTORY_VISITS.with(|c| c.set(0));
        assert_eq!(tiff_pages("many.tif", tif, wanted).unwrap().len(), pages);
        TIFF_DIRECTORY_VISITS.with(std::cell::Cell::get)
    };
    let tif = one_pixel_pages_tiff(600);
    // One walk over the 600, and each page's own directory.
    assert_eq!(visits(&tif, usize::MAX, 600), 600 + 600);
    // A page that is not wanted is not read.
    assert_eq!(visits(&tif, 7, 7), 600 + 7);
    // Twice the pages, twice the visits.
    assert_eq!(visits(&one_pixel_pages_tiff(1200), usize::MAX, 1200), 2 * (600 + 600));

    // The page is the one the codec's own page decoder gives.
    let info = craft_image_codecs::tiff_info(&tif).unwrap();
    assert_eq!(info.page_count(), 600);
    let opts = craft_image_codecs::DecodeOptions { keep_orientation: true, ..Default::default() };
    let twice = craft_image_codecs::decode_tiff_page(&tif, 599, &opts).unwrap();
    let once = tiff_page_as_stored(&tif, &info, 600, 599, &opts.limits).unwrap();
    assert_eq!((once.dimensions(), once.layout(), once.data()), (twice.dimensions(), twice.layout(), twice.data()));
    assert_eq!(once.warnings, twice.warnings, "the same notice that the file holds more pages");

    // Nothing in the crate reaches a page's pixels by a way that lists the directories again:
    // the list is made in one place, and a page is opened from it in one place.
    // (Assembled here so that this test's own text is not what it finds.)
    let code: String = [include_str!("lib.rs"), include_str!("upright_image.rs"), include_str!("extract.rs")].concat();
    let calls = |function: &str| code.matches(&format!("{function}(")).count();
    assert_eq!(calls("TiffBands::open"), 0, "opening a page by its number lists every directory of the file");
    assert_eq!(calls("decode_tiff_page"), 0, "the codec's page decoder lists the directories twice");
    assert_eq!(calls("TiffBands::open_listed"), 0, "opening a page from the list alone counts the whole list for each page");
    assert_eq!(calls("TiffBands::open_counted"), 1, "a page is opened in `tiff_page_as_stored` alone");
    assert_eq!(calls("page_count"), 0, "the pages are counted by `tiff_document_pages`, once a conversion");
    assert_eq!(calls("tiff_document_pages(&info).count"), 1, "which is the count the pages are opened with");
    assert_eq!(calls("craft_image_codecs::tiff_info"), 1, "the directories are listed in `tiff_directories` alone");
    assert_eq!(calls(" tiff_directories"), 2, "which the conversion calls once");
}

/// A one-pixel GIF on a `w`×`h` logical screen: the decoder paints it on a canvas that size.
fn gif_on_screen(w: u16, h: u16) -> Vec<u8> {
    let mut gif = b"GIF89a".to_vec();
    gif.extend_from_slice(&w.to_le_bytes());
    gif.extend_from_slice(&h.to_le_bytes());
    gif.extend_from_slice(&[0x80, 0, 0, 0xFF, 0xFF, 0xFF, 0, 0, 0]);
    gif.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 1, 0, 0x3B]);
    gif
}

/// The decoder's own limit lets a 74-byte GIF ask for a canvas of hundreds of MB, which the
/// conversion then copies; a screen past [`MAX_GIF_PIXELS`] is refused before decoding.
#[test]
fn a_tiny_gif_on_a_huge_screen_is_refused() {
    assert!(matches!(from_images(&[("big.gif".into(), gif_on_screen(4200, 4100))]), Err(CreateError::Image(..))));
    let doc = reopen(&from_images(&[("small.gif".into(), gif_on_screen(40, 30))]).unwrap());
    assert_eq!(media(&pages(&doc)[0]), [0.0, 0.0, 40.0, 30.0]);
}

#[derive(Clone, Copy)]
enum TestPngColor {
    Grayscale,
    Rgb,
    Indexed,
}

#[derive(Clone, Copy)]
enum TestPngDepth {
    One,
    Eight,
}

fn zlib_uncompressed(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let chunks: Vec<&[u8]> = if data.is_empty() { vec![&[][..]] } else { data.chunks(65_535).collect() };
    for (i, chunk) in chunks.iter().enumerate() {
        let last = u8::from(i + 1 == chunks.len());
        let len = chunk.len() as u16;
        out.push(last);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    let (mut s1, mut s2) = (1u32, 0u32);
    for &b in data {
        s1 = (s1 + u32::from(b)) % 65_521;
        s2 = (s2 + s1) % 65_521;
    }
    out.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());
    out
}

/// A PNG of `w` × `h` samples `data` in `color` at `depth`, with a palette or an ICC profile.
fn png_of(w: u32, h: u32, color: TestPngColor, depth: TestPngDepth, data: &[u8], palette: Option<Vec<u8>>, icc: Option<Vec<u8>>) -> Vec<u8> {
    let color_byte = match color {
        TestPngColor::Grayscale => 0u8,
        TestPngColor::Rgb => 2,
        TestPngColor::Indexed => 3,
    };
    let bit_depth = match depth {
        TestPngDepth::One => 1u8,
        TestPngDepth::Eight => 8,
    };
    let row_bytes = match (color, depth) {
        (TestPngColor::Grayscale | TestPngColor::Indexed, TestPngDepth::One) => (w as usize).div_ceil(8),
        (TestPngColor::Grayscale | TestPngColor::Indexed, TestPngDepth::Eight) => w as usize,
        (TestPngColor::Rgb, TestPngDepth::Eight) => w as usize * 3,
        (TestPngColor::Rgb, TestPngDepth::One) => panic!("one-bit RGB is not a valid PNG test fixture"),
    };
    let mut raw = Vec::with_capacity((1 + row_bytes) * h as usize);
    for row in data.chunks_exact(row_bytes) {
        raw.push(0); // filter type None
        raw.extend_from_slice(row);
    }
    let idat = zlib_uncompressed(&raw);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[bit_depth, color_byte, 0, 0, 0]);
    push_png_chunk(&mut out, *b"IHDR", &ihdr);
    if let Some(icc) = icc {
        let compressed = zlib_uncompressed(&icc);
        let mut iccp = b"test\0\0".to_vec();
        iccp.extend_from_slice(&compressed);
        push_png_chunk(&mut out, *b"iCCP", &iccp);
    }
    if let Some(palette) = palette {
        push_png_chunk(&mut out, *b"PLTE", &palette);
    }
    push_png_chunk(&mut out, *b"IDAT", &idat);
    push_png_chunk(&mut out, *b"IEND", &[]);
    out
}

/// Rows of `w` one-bit samples (1 white), each on a new byte: lines of glyphs drawn from a few
/// shapes at uneven spacing, whose edges move a pixel now and then, as a scan of text has them.
/// (Clean, evenly spaced strokes favour Flate over Group 4.)
fn strokes(w: u32, h: u32) -> Vec<u8> {
    let stride = (w as usize).div_ceil(8);
    let mut data = vec![0xFF; stride * h as usize];
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let (w, h) = (w as usize, h as usize);
    for line in (4..h.saturating_sub(18)).step_by(24) {
        let mut x = 8;
        while x + 16 < w {
            let wide = 5 + (next() % 4) as usize;
            let shape = next() % 4;
            let mut fill = |x0: usize, x1: usize, y0: usize, y1: usize| {
                for y in line + y0..line + y1 {
                    let ragged = |r: u64| match r % 8 {
                        0 => 0,
                        1 => 2,
                        _ => 1,
                    };
                    let (left, right) = ((x + x0 + 1).saturating_sub(ragged(next())), x + x1 + ragged(next()));
                    for xx in left..right.saturating_sub(1).min(w) {
                        data[y * stride + xx / 8] &= !(0x80 >> (xx % 8));
                    }
                }
            };
            match shape {
                0 => fill(0, 2, 0, 14),
                1 => {
                    fill(0, wide, 4, 6);
                    fill(0, wide, 12, 14);
                    fill(0, 2, 4, 14);
                    fill(wide - 2, wide, 4, 14);
                }
                2 => {
                    fill(0, 2, 4, 14);
                    fill(wide - 2, wide, 6, 14);
                    fill(0, wide - 1, 4, 6);
                }
                _ => {
                    fill(0, 2, 7, 14);
                    fill(0, 2, 2, 4);
                }
            }
            x += wide + 2 + (next() % 2) as usize + if next() % 6 == 0 { 7 } else { 0 };
        }
    }
    data
}

/// The one-bit samples (true for white) a Group 4 image stream decodes to, through an
/// independent decoder.
fn g4_rows(s: &Stream) -> Vec<Vec<bool>> {
    struct Rows(Vec<Vec<bool>>, Vec<bool>, usize);
    impl hayro_ccitt::Decoder for Rows {
        fn push_pixel(&mut self, white: bool) {
            self.1.push(white);
        }
        fn push_pixel_chunk(&mut self, white: bool, chunks: u32) {
            self.1.extend(std::iter::repeat_n(white, chunks as usize * 8));
        }
        fn next_line(&mut self) {
            let mut row = std::mem::take(&mut self.1);
            row.truncate(self.2);
            self.0.push(row);
        }
    }
    let (w, h) = (s.dict.int(b"Width").unwrap() as u32, s.dict.int(b"Height").unwrap() as u32);
    let settings = hayro_ccitt::DecodeSettings {
        columns: w,
        rows: h,
        end_of_block: true,
        end_of_line: false,
        rows_are_byte_aligned: false,
        encoding: hayro_ccitt::EncodingMode::Group4,
        invert_black: false,
    };
    let mut out = Rows(Vec::new(), Vec::new(), w as usize);
    hayro_ccitt::decode(&s.raw, &mut out, &mut hayro_ccitt::DecoderContext::new(settings)).unwrap();
    out.0
}

fn image_stream(doc: &Document, page: usize) -> Stream {
    let p = &pages(doc)[page];
    let res = doc.resolve(p.get(b"Resources").unwrap()).as_dict().cloned().unwrap();
    let xo = doc.resolve(res.get(b"XObject").unwrap()).as_dict().cloned().unwrap();
    match &*doc.resolve(xo.get(b"Im0").unwrap()) {
        Object::Stream(s) => s.clone(),
        _ => panic!("not an image"),
    }
}

/// Black-and-white pictures are stored at one bit per pixel, as CCITT Group 4 when that is
/// smaller, whichever way the file holds them: a 1-bit PNG (which decodes to eight bits), eight-bit
/// grey of only black and white, a two-colour palette, black-and-white RGB. The bits are the
/// picture's. A grey profile stays; a picture with any other shade, colour, or an RGB profile is
/// stored as before.
#[test]
fn black_and_white_images_are_stored_at_one_bit() {
    use TestPngColor as ColorType;
    use TestPngDepth as BitDepth;
    let (w, h) = (1200u32, 240u32);
    let bits = strokes(w, h);
    let stride = (w as usize).div_ceil(8);
    let white = |x: usize, y: usize| bits[y * stride + x / 8] & (0x80 >> (x % 8)) != 0;
    let expected: Vec<Vec<bool>> = (0..h as usize).map(|y| (0..w as usize).map(|x| white(x, y)).collect()).collect();
    let grey: Vec<u8> = expected.iter().flatten().map(|&wh| if wh { 255 } else { 0 }).collect();
    let rgb: Vec<u8> = grey.iter().flat_map(|&v| [v, v, v]).collect();
    let pictures = [
        png_of(w, h, ColorType::Grayscale, BitDepth::One, &bits, None, None),
        png_of(w, h, ColorType::Grayscale, BitDepth::Eight, &grey, None, None),
        png_of(w, h, ColorType::Indexed, BitDepth::One, &bits.iter().map(|b| !b).collect::<Vec<_>>(), Some(vec![255, 255, 255, 0, 0, 0]), None),
        png_of(w, h, ColorType::Rgb, BitDepth::Eight, &rgb, None, None),
        png_of(w, h, ColorType::Grayscale, BitDepth::One, &bits, None, Some(icc_profile(b"GRAY"))),
    ];
    let files: Vec<(String, Vec<u8>)> = pictures.into_iter().enumerate().map(|(i, p)| (format!("{i}.png"), p)).collect();
    let doc = reopen(&from_images(&files).unwrap());
    for page in 0..5 {
        let s = image_stream(&doc, page);
        assert_eq!((s.dict.int(b"BitsPerComponent"), s.dict.name(b"Filter")), (Some(1), Some(&b"CCITTFaxDecode"[..])), "page {page}");
        assert_eq!(g4_rows(&s), expected, "page {page}");
        assert!(s.raw.len() < bits.len(), "page {page}: {} bytes, smaller than its one-bit samples", s.raw.len());
    }
    assert_eq!(image_of(&doc, 3).name(b"ColorSpace"), Some(&b"DeviceGray"[..]), "black-and-white RGB becomes grey");
    assert_eq!(icc_of(&doc, &image_of(&doc, 4)).map(|(n, ..)| n), Some(1), "the grey profile stays");

    // Another shade, colour, an RGB profile: as before. A tiny picture: one bit, but Flate.
    let mut shaded = grey.clone();
    shaded[5] = 128;
    let mut coloured = rgb.clone();
    coloured[0] = 200;
    let others = [
        png_of(w, h, ColorType::Grayscale, BitDepth::Eight, &shaded, None, None),
        png_of(w, h, ColorType::Rgb, BitDepth::Eight, &coloured, None, None),
        png_of(w, h, ColorType::Rgb, BitDepth::Eight, &rgb, None, Some(icc_profile(b"RGB "))),
        png_of(2, 2, ColorType::Grayscale, BitDepth::Eight, &[0, 255, 255, 0], None, None),
    ];
    let files: Vec<(String, Vec<u8>)> = others.into_iter().enumerate().map(|(i, p)| (format!("o{i}.png"), p)).collect();
    let doc = reopen(&from_images(&files).unwrap());
    let kept: Vec<(Option<i64>, Option<Vec<u8>>)> =
        (0..4).map(|p| (image_of(&doc, p).int(b"BitsPerComponent"), image_of(&doc, p).name(b"Filter").map(<[u8]>::to_vec))).collect();
    assert_eq!(
        kept[..3],
        [(Some(8), Some(b"FlateDecode".to_vec())), (Some(8), Some(b"FlateDecode".to_vec())), (Some(8), Some(b"FlateDecode".to_vec()))]
    );
    assert_eq!(kept[3], (Some(1), Some(b"FlateDecode".to_vec())), "Group 4 isn't smaller for 2 × 2");
}

/// The pixels of an exported PNG (RGB), as true for white.
fn exported_white(png_data: &[u8]) -> Vec<bool> {
    let img = craft_image_codecs::decode_as_with(craft_image_codecs::Format::Png, png_data, &craft_image_codecs::DecodeOptions::default()).unwrap();
    assert_eq!(img.layout(), craft_image_codecs::ChannelLayout::Rgb);
    img.as_u8().unwrap().as_chunks::<3>().0.iter().map(|p| *p == [255, 255, 255]).collect()
}

/// Export ▸ Images reads CCITT fax images: a page created from a 1-bit PNG (Group 4 now) exports as
/// the picture, as does the picture coded the other way round with /BlackIs1, the picture with its
/// filter and parameters in arrays, with /K and /Columns given by reference, with a /Rows below its
/// height, and behind another filter (its parameters by reference too). One whose /Columns aren't
/// its width is skipped, not misread.
#[test]
fn ccitt_fax_images_export_as_their_picture() {
    use TestPngColor as ColorType;
    use TestPngDepth as BitDepth;
    let (w, h) = (1200u32, 240u32);
    let bits = strokes(w, h);
    let stride = (w as usize).div_ceil(8);
    let picture: Vec<bool> =
        (0..h as usize).flat_map(|y| (0..w as usize).map(move |x| (y, x))).map(|(y, x)| bits[y * stride + x / 8] & (0x80 >> (x % 8)) != 0).collect();
    let mut doc = from_images(&[("scan.png".into(), png_of(w, h, ColorType::Grayscale, BitDepth::One, &bits, None, None))]).unwrap();
    assert_eq!(image_of(&doc, 0).name(b"Filter"), Some(&b"CCITTFaxDecode"[..]));
    let out = extract_images(&doc, &[0], 0);
    assert!(out.skipped.is_empty(), "{:?}", out.skipped);
    assert_eq!(exported_white(&out.images[0].data), picture);

    // The same picture coded with 1 for black, which /BlackIs1 says.
    let r = {
        let page = pdfcraft_model::pages(&doc)[0].clone();
        let res = doc.resolve(page.dict.get(b"Resources").unwrap()).as_dict().cloned().unwrap();
        let xo = doc.resolve(res.get(b"XObject").unwrap()).as_dict().cloned().unwrap();
        xo.get(b"Im0").and_then(Object::as_ref).unwrap()
    };
    let base = image_of(&doc, 0);
    let with = |black_is_1: bool, columns: i64, data: Vec<u8>| {
        let mut d = base.clone();
        let mut parms = Dict::new();
        parms.set(b"K".to_vec(), Object::Int(-1));
        parms.set(b"Columns".to_vec(), Object::Int(columns));
        parms.set(b"Rows".to_vec(), Object::Int(i64::from(h)));
        parms.set(b"BlackIs1".to_vec(), Object::Bool(black_is_1));
        d.set(b"DecodeParms".to_vec(), Object::Dict(parms));
        d.remove(b"Length");
        Stream::from_raw(d, data)
    };
    let inverted: Vec<u8> = bits.iter().map(|b| !b).collect();
    let stream = with(true, i64::from(w), pdfcraft_filters::encode_g4(&inverted, w, h).unwrap());
    doc.set(r, Object::Stream(stream));
    let out = extract_images(&doc, &[0], 0);
    assert_eq!(exported_white(&out.images[0].data), picture, "BlackIs1");

    let mut stream = with(false, i64::from(w), pdfcraft_filters::encode_g4(&bits, w, h).unwrap());
    let parms = stream.dict.get(b"DecodeParms").cloned().unwrap();
    stream.dict.set(b"DecodeParms".to_vec(), Object::Array(vec![parms]));
    stream.dict.set(b"Filter".to_vec(), Object::Array(vec![Object::name("CCITTFaxDecode")]));
    doc.set(r, Object::Stream(stream));
    let out = extract_images(&doc, &[0], 0);
    assert!(out.skipped.is_empty(), "{:?}", out.skipped);
    assert_eq!(exported_white(&out.images[0].data), picture, "in arrays");

    let mut stream = with(false, i64::from(w), pdfcraft_filters::encode_g4(&bits, w, h).unwrap());
    let mut parms = stream.dict.get(b"DecodeParms").and_then(Object::as_dict).cloned().unwrap();
    parms.set(b"K".to_vec(), Object::Ref(doc.add(Object::Int(-1))));
    parms.set(b"Columns".to_vec(), Object::Ref(doc.add(Object::Int(i64::from(w)))));
    parms.set(b"Rows".to_vec(), Object::Int(1));
    stream.dict.set(b"DecodeParms".to_vec(), Object::Dict(parms));
    doc.set(r, Object::Stream(stream));
    let out = extract_images(&doc, &[0], 0);
    assert!(out.skipped.is_empty(), "{:?}", out.skipped);
    assert_eq!(exported_white(&out.images[0].data), picture, "/K and /Columns by reference, /Rows 1");

    // Behind another filter, with its parameters second in the array, as 7.4.1 pairs them.
    let g4 = pdfcraft_filters::encode_g4(&bits, w, h).unwrap();
    let hex = g4.iter().map(|b| format!("{b:02x}")).chain([">".to_string()]).collect::<String>().into_bytes();
    for (outer, data) in [("ASCIIHexDecode", hex), ("FlateDecode", pdfcraft_filters::encode_flate(&g4))] {
        let mut stream = with(false, i64::from(w), data);
        let parms = stream.dict.get(b"DecodeParms").cloned().unwrap();
        stream.dict.set(b"DecodeParms".to_vec(), Object::Array(vec![Object::Null, parms]));
        stream.dict.set(b"Filter".to_vec(), Object::Array(vec![Object::name(outer), Object::name("CCITTFaxDecode")]));
        doc.set(r, Object::Stream(stream));
        let out = extract_images(&doc, &[0], 0);
        assert!(out.skipped.is_empty(), "{outer}: {:?}", out.skipped);
        assert_eq!(exported_white(&out.images[0].data), picture, "behind {outer}");
    }
    // Behind Flate with a PNG predictor, whose parameters are given by reference.
    let padded: Vec<u8> = g4.iter().copied().chain(std::iter::repeat_n(0, 16 - g4.len() % 16)).collect();
    let params = pdfcraft_filters::Params { predictor: 12, colors: 1, bits_per_component: 8, columns: 16, early_change: 1 };
    let predicted = pdfcraft_filters::encode(&pdfcraft_filters::Filter::Flate, &params, &padded).unwrap();
    let mut flate_parms = Dict::new();
    flate_parms.set(b"Predictor".to_vec(), Object::Int(12));
    flate_parms.set(b"Columns".to_vec(), Object::Int(16));
    let flate_parms = doc.add(Object::Dict(flate_parms));
    let mut stream = with(false, i64::from(w), predicted);
    let parms = stream.dict.get(b"DecodeParms").cloned().unwrap();
    stream.dict.set(b"DecodeParms".to_vec(), Object::Array(vec![Object::Ref(flate_parms), parms]));
    stream.dict.set(b"Filter".to_vec(), Object::Array(vec![Object::name("FlateDecode"), Object::name("CCITTFaxDecode")]));
    doc.set(r, Object::Stream(stream));
    let out = extract_images(&doc, &[0], 0);
    assert!(out.skipped.is_empty(), "{:?}", out.skipped);
    assert_eq!(exported_white(&out.images[0].data), picture, "behind Flate with a predictor given by reference");
    // CCITT before another filter isn't a picture yet.
    let mut stream = with(false, i64::from(w), pdfcraft_filters::encode_flate(&g4));
    stream.dict.set(b"Filter".to_vec(), Object::Array(vec![Object::name("CCITTFaxDecode"), Object::name("FlateDecode")]));
    doc.set(r, Object::Stream(stream));
    let out = extract_images(&doc, &[0], 0);
    assert!(out.images.is_empty() && out.skipped.len() == 1, "CCITT, then Flate: skipped");

    let stream = with(false, i64::from(w) + 8, pdfcraft_filters::encode_g4(&bits, w, h).unwrap());
    doc.set(r, Object::Stream(stream));
    let out = extract_images(&doc, &[0], 0);
    assert!(out.images.is_empty() && out.skipped.len() == 1, "columns other than the width: skipped");
}

/// Group 3 data: rows of run lengths below 64, white first, coded one-dimensionally with T.4's
/// terminating codes (ITU-T T.4 Tables 2 and 3). Each row starts with an end-of-line code with
/// `eol`, then with `tag` a 1 bit (the next row one-dimensional, as `/K` above 0 has it). Fill bits
/// (0s) go where `fill` says.
fn group_3(rows: &[impl AsRef<[u32]>], eol: bool, tag: bool, fill: Fill) -> Vec<u8> {
    // The codes for runs 0 to 63, in order.
    const WHITE: &str = concat!(
        "00110101 000111 0111 1000 1011 1100 1110 1111 10011 10100 00111 01000 001000 000011 110100 110101 101010 101011 ",
        "0100111 0001100 0001000 0010111 0000011 0000100 0101000 0101011 0010011 0100100 0011000 00000010 00000011 00011010 ",
        "00011011 00010010 00010011 00010100 00010101 00010110 00010111 00101000 00101001 00101010 00101011 00101100 00101101 ",
        "00000100 00000101 00001010 00001011 01010010 01010011 01010100 01010101 00100100 00100101 01011000 01011001 01011010 ",
        "01011011 01001010 01001011 00110010 00110011 00110100",
    );
    const BLACK: &str = concat!(
        "0000110111 010 11 10 011 0011 0010 00011 000101 000100 0000100 0000101 0000111 00000100 00000111 000011000 0000010111 ",
        "0000011000 0000001000 00001100111 00001101000 00001101100 00000110111 00000101000 00000010111 00000011000 ",
        "000011001010 000011001011 000011001100 000011001101 000001101000 000001101001 000001101010 000001101011 000011010010 ",
        "000011010011 000011010100 000011010101 000011010110 000011010111 000001101100 000001101101 000011011010 000011011011 ",
        "000001010100 000001010101 000001010110 000001010111 000001100100 000001100101 000001010010 000001010011 000000100100 ",
        "000000110111 000000111000 000000100111 000000101000 000001011000 000001011001 000000101011 000000101100 000001011010 ",
        "000001100110 000001100111",
    );
    let code = |white: bool, run: u32| (if white { WHITE } else { BLACK }).split(' ').nth(run as usize).expect("a run below 64");
    let mut bits = String::new();
    for row in rows {
        // The end-of-line code is 12 bits.
        let ends_code = if fill == Fill::CodeEnd && eol { 12 } else { 0 };
        while fill != Fill::None && !(bits.len() + ends_code).is_multiple_of(8) {
            bits.push('0');
        }
        if eol {
            bits.push_str("000000000001");
        }
        if tag {
            bits.push('1');
        }
        row.as_ref().iter().enumerate().for_each(|(i, run)| bits.push_str(code(i % 2 == 0, *run)));
    }
    bits.as_bytes().chunks(8).map(|c| c.iter().enumerate().fold(0u8, |b, (i, d)| b | (u8::from(*d == b'1') << (7 - i)))).collect()
}

/// `count` text-like pictures `w` by `h` for [`group_3`], from a fixed seed: rows of random runs,
/// long white ones and short black ones, and a row may start black.
fn random_pictures(w: u32, h: u32, count: usize) -> Vec<Vec<Vec<u32>>> {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut random = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n) as u32
    };
    let mut row = || {
        let (mut runs, mut left) = (Vec::new(), w);
        while left > 0 {
            let run = match runs.len() % 2 {
                0 if runs.is_empty() => random(31),
                0 => 1 + random(30),
                _ => 1 + random(5),
            };
            runs.push(run.min(left));
            left -= run.min(left);
        }
        runs
    };
    (0..count).map(|_| (0..h).map(|_| row()).collect()).collect()
}

/// The picture `rows` of runs (white first) make, `w` by `h`, true where white.
fn white_of(rows: &[Vec<u32>], w: u32, h: u32) -> Vec<bool> {
    let mut white = vec![false; (w * h) as usize];
    for (y, row) in rows.iter().enumerate() {
        let mut x = y * w as usize;
        for (i, run) in row.iter().enumerate() {
            white[x..x + *run as usize].fill(i % 2 == 0);
            x += *run as usize;
        }
    }
    white
}

/// Where [`group_3`] puts fill bits: none; so each row, its end-of-line code first, starts on a
/// byte; or so each end-of-line code ends on one (T.4's fill, as TIFF writes it).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fill {
    None,
    RowStart,
    CodeEnd,
}

/// What Export ▸ Images claims for CCITT and for parameters given by reference, each checked
/// against the same picture stored another way: Group 3 one-dimensional data (`/K 0`) exports as
/// its picture; a CCITT soft mask and a CCITT stencil `/Mask` export as the same masks in Flate;
/// and a Flate image's PNG predictor, and an indexed image's lookup table stream with one, read
/// the same with their `/DecodeParms` given by reference as direct.
#[test]
fn group_3_ccitt_masks_and_parameters_by_reference_export_as_their_picture() {
    use TestPngColor as ColorType;
    use TestPngDepth as BitDepth;
    let (w, h) = (64u32, 16u32);
    let rows: Vec<&[u32]> = (0..h).map(|y| if y % 2 == 0 { &[32u32, 32][..] } else { &[16, 16, 32][..] }).collect();
    let mut bits = vec![0u8; 8 * h as usize];
    for (y, runs) in rows.iter().enumerate() {
        let mut x = 0;
        for (i, run) in runs.iter().enumerate() {
            if i % 2 == 0 {
                (x..x + *run as usize).for_each(|xx| bits[y * 8 + xx / 8] |= 0x80 >> (xx % 8));
            }
            x += *run as usize;
        }
    }
    let picture: Vec<bool> = (0..(w * h) as usize).map(|i| bits[i / 8] & (0x80 >> (i % 8)) != 0).collect();
    let mut doc = from_images(&[("scan.png".into(), png_of(w, h, ColorType::Grayscale, BitDepth::One, &bits, None, None))]).unwrap();
    let r = {
        let page = pdfcraft_model::pages(&doc)[0].clone();
        let res = doc.resolve(page.dict.get(b"Resources").unwrap()).as_dict().cloned().unwrap();
        let xo = doc.resolve(res.get(b"XObject").unwrap()).as_dict().cloned().unwrap();
        xo.get(b"Im0").and_then(Object::as_ref).unwrap()
    };
    let image = |entries: &[(&str, Object)]| {
        let mut d = Dict::new();
        d.set(b"Type".to_vec(), Object::name("XObject"));
        d.set(b"Subtype".to_vec(), Object::name("Image"));
        d.set(b"Width".to_vec(), Object::Int(w.into()));
        d.set(b"Height".to_vec(), Object::Int(h.into()));
        for (k, v) in entries {
            d.set(k.as_bytes().to_vec(), v.clone());
        }
        d
    };
    let fax = |k: i64| {
        let mut parms = Dict::new();
        parms.set(b"K".to_vec(), Object::Int(k));
        parms.set(b"Columns".to_vec(), Object::Int(w.into()));
        parms.set(b"Rows".to_vec(), Object::Int(h.into()));
        [("Filter", Object::name("CCITTFaxDecode")), ("DecodeParms", Object::Dict(parms))]
    };
    let grey = |bits: i64| [("BitsPerComponent", Object::Int(bits)), ("ColorSpace", Object::name("DeviceGray"))];

    // One-dimensional (/K 0) plain, with end-of-line codes, with each row on a byte, and with
    // both; mixed (/K 1, each row tagged one-dimensional) with end-of-line codes and without.
    // Byte-aligned with end-of-line codes either way: each code starting on a byte, or ending on
    // one (T.4's fill, as TIFF writes it). /EncodedByteAlign is given by reference once, and so is
    // a /BlackIs1 that inverts the picture.
    let inverted: Vec<bool> = picture.iter().map(|white| !white).collect();
    for (k, eol, fill, align_by_reference, black_is_1) in [
        (0, false, Fill::None, false, false),
        (0, true, Fill::None, false, false),
        (0, false, Fill::RowStart, true, false),
        (0, true, Fill::RowStart, false, false),
        (0, true, Fill::CodeEnd, false, false),
        (1, true, Fill::None, false, false),
        (1, false, Fill::None, false, false),
        (1, true, Fill::CodeEnd, false, false),
        (0, false, Fill::None, false, true),
    ] {
        let mut d = image(&[&grey(1)[..], &fax(k)].concat());
        let align = Object::Bool(fill != Fill::None);
        let align = if align_by_reference { Object::Ref(doc.add(align)) } else { align };
        let inverts = Object::Ref(doc.add(Object::Bool(black_is_1)));
        if let Some(Object::Dict(parms)) = d.get_mut(b"DecodeParms") {
            parms.set(b"EndOfLine".to_vec(), Object::Bool(eol));
            parms.set(b"EncodedByteAlign".to_vec(), align);
            parms.set(b"BlackIs1".to_vec(), inverts);
        }
        doc.set(r, Object::Stream(Stream::from_raw(d, group_3(&rows, eol, k > 0, fill))));
        let case = format!("/K {k}, EndOfLine {eol}, fill {fill:?}, BlackIs1 {black_is_1}");
        let out = extract_images(&doc, &[0], 0);
        assert!(out.skipped.is_empty(), "{case}: {:?}", out.skipped);
        assert_eq!(exported_white(&out.images[0].data), if black_is_1 { inverted.clone() } else { picture.clone() }, "{case}");
    }
    // Byte-aligned rows against /EndOfLine, over several pictures, as how a misreading comes out
    // depends on the picture: no codes (as TIFF's Modified Huffman has it), and /EndOfLine without
    // them; codes, each starting on a byte or ending on one, /EndOfLine or not. Each exports as its
    // picture, and a byte short is reported. The first picture is stripes, every row 32 white then
    // 32 black; the others are text-like rows of random runs.
    let image_with = |doc: &mut Document, k: i64, eol: bool, data: Vec<u8>| {
        let mut d = image(&[&grey(1)[..], &fax(k)].concat());
        if let Some(Object::Dict(parms)) = d.get_mut(b"DecodeParms") {
            parms.set(b"EndOfLine".to_vec(), Object::Bool(eol));
            parms.set(b"EncodedByteAlign".to_vec(), Object::Bool(true));
        }
        doc.set(r, Object::Stream(Stream::from_raw(d, data)));
        extract_images(doc, &[0], 0)
    };
    let mut pictures = vec![vec![vec![32u32, 32]; h as usize]];
    pictures.extend(random_pictures(w, h, 8));
    for (n, runs) in pictures.iter().enumerate() {
        let white = white_of(runs, w, h);
        for k in [0, 1] {
            for (codes, fill, eol) in [
                (false, Fill::RowStart, false),
                (false, Fill::RowStart, true),
                (true, Fill::RowStart, false),
                (true, Fill::RowStart, true),
                (true, Fill::CodeEnd, false),
                (true, Fill::CodeEnd, true),
            ] {
                let out = image_with(&mut doc, k, eol, group_3(runs, codes, k > 0, fill));
                let case = format!("picture {n}, /K {k}, codes {codes}, fill {fill:?}, /EndOfLine {eol}");
                assert!(out.skipped.is_empty(), "{case}: {:?}", out.skipped);
                assert_eq!(exported_white(&out.images[0].data), white, "{case}");
                // A byte short, it is reported, not read the other way into other rows.
                let mut short = group_3(runs, codes, k > 0, fill);
                short.pop();
                let out = image_with(&mut doc, k, eol, short);
                assert!(out.images.is_empty() && out.skipped.len() == 1, "{case}, a byte short: {:?}", out.skipped);
                // At /K 1, codes with none before the first row (the first code and its fill are 2
                // bytes here) are read on bytes: the picture or reported, never another picture.
                if k == 1 && fill == Fill::CodeEnd {
                    let out = image_with(&mut doc, k, eol, group_3(runs, codes, true, fill).split_off(2));
                    assert!(out.images.iter().all(|i| exported_white(&i.data) == white), "{case}, no code first");
                }
            }
        }
    }
    // Group 4 rows on bytes keep their aligned read, /EndOfLine or not: here white rows, each the
    // one code 1 (vertical, no change) and its fill.
    for eol in [false, true] {
        let out = image_with(&mut doc, -1, eol, vec![0x80; h as usize]);
        assert!(out.skipped.is_empty(), "byte-aligned Group 4, /EndOfLine {eol}: {:?}", out.skipped);
        assert!(exported_white(&out.images[0].data).iter().all(|white| *white), "byte-aligned Group 4, /EndOfLine {eol}");
    }

    // A grey picture under the same bits as a soft mask, then as a stencil mask: CCITT against Flate.
    let g4 = pdfcraft_filters::encode_g4(&bits, w, h).unwrap();
    for (key, mask) in [("SMask", grey(1).to_vec()), ("Mask", vec![("ImageMask", Object::Bool(true))])] {
        let mut exported = Vec::new();
        for coded in [true, false] {
            let m = if coded { Stream::from_raw(image(&[&mask[..], &fax(-1)].concat()), g4.clone()) } else { Stream::flate(image(&mask), &bits) };
            let m = doc.add(Object::Stream(m));
            let d = image(&[&grey(8)[..], &[(key, Object::Ref(m))]].concat());
            doc.set(r, Object::Stream(Stream::flate(d, &vec![100u8; (w * h) as usize])));
            exported.push(exported_rgba(&doc));
        }
        assert!(exported[0].1.chunks(4).any(|p| p[3] == 0), "{key}: masked somewhere");
        assert_eq!(exported[0], exported[1], "{key}: CCITT as Flate");
    }

    // A PNG predictor given by reference, for the samples and for a lookup table.
    let predicted = |rows: &[u8], columns: i64| {
        let params = pdfcraft_filters::Params { predictor: 12, colors: 1, bits_per_component: 8, columns, early_change: 1 };
        let mut parms = Dict::new();
        parms.set(b"Predictor".to_vec(), Object::Int(12));
        parms.set(b"Columns".to_vec(), Object::Int(columns));
        (pdfcraft_filters::encode(&pdfcraft_filters::Filter::Flate, &params, rows).unwrap(), parms)
    };
    let shades: Vec<u8> = (0..w * h).map(|i| (i * 7 % 256) as u8).collect();
    let (table, table_parms) = predicted(&[255, 0, 0, 0, 0, 255], 3);
    let indices: Vec<u8> = (0..w * h).map(|i| (i % 3 % 2) as u8).collect();
    let mut exported = Vec::new();
    for by_reference in [false, true] {
        let parms = |doc: &mut Document, p: &Dict| if by_reference { Object::Ref(doc.add(Object::Dict(p.clone()))) } else { Object::Dict(p.clone()) };
        let (samples, sample_parms) = predicted(&shades, w.into());
        let sample_parms = parms(&mut doc, &sample_parms);
        let d = image(&[&grey(8)[..], &[("Filter", Object::name("FlateDecode")), ("DecodeParms", sample_parms)]].concat());
        doc.set(r, Object::Stream(Stream::from_raw(d, samples)));
        let plain = exported_rgba(&doc);

        let mut lookup = Dict::new();
        lookup.set(b"Filter".to_vec(), Object::name("FlateDecode"));
        lookup.set(b"DecodeParms".to_vec(), parms(&mut doc, &table_parms));
        let lookup = doc.add(Object::Stream(Stream::from_raw(lookup, table.clone())));
        let cs = Object::Array(vec![Object::name("Indexed"), Object::name("DeviceRGB"), 1.into(), Object::Ref(lookup)]);
        let d = image(&[("BitsPerComponent", Object::Int(8)), ("ColorSpace", cs)]);
        doc.set(r, Object::Stream(Stream::flate(d, &indices)));
        exported.push((plain, exported_rgba(&doc)));
    }
    assert_eq!(exported[0].0.1.chunks(4).map(|p| p[0]).collect::<Vec<_>>(), shades, "the samples, direct");
    assert_eq!(exported[0].1.1.get(..8), Some(&[255, 0, 0, 255, 0, 0, 255, 255][..]), "red, then blue");
    assert_eq!(exported[1], exported[0], "by reference as direct");
}

/// An image whose PNG predictor is given by reference exports as its picture: its `/DecodeParms`
/// dictionary given by reference, as an array's entry, or direct with its numbers by reference. So
/// do an indexed image whose lookup table is a stream with its `/DecodeParms` given by reference,
/// and a JBIG2 image whose `/JBIG2Globals` stream has them so. `Stream::decoded` reads only a
/// direct `/DecodeParms` with direct numbers: the row tags stayed in the samples, and the picture
/// came out shifted.
#[test]
fn images_whose_predictor_is_given_by_reference_export_as_their_picture() {
    // PNG predictor parameters for `columns` one-byte samples a row.
    let parms = |columns: i64| {
        let mut p = Dict::new();
        p.set(b"Predictor".to_vec(), Object::Int(15));
        p.set(b"Colors".to_vec(), Object::Int(1));
        p.set(b"BitsPerComponent".to_vec(), Object::Int(8));
        p.set(b"Columns".to_vec(), Object::Int(columns));
        p
    };
    // Two rows of four grey samples, each behind a PNG "None" row tag.
    let predicted = pdfcraft_filters::encode_flate(&[0, 10, 20, 30, 40, 0, 50, 60, 70, 80]);
    let grey: Vec<u8> = [10u8, 20, 30, 40, 50, 60, 70, 80].iter().flat_map(|v| [*v, *v, *v, 255]).collect();
    for form in ["a reference", "an array of a reference", "numbers by reference"] {
        let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
        with_image(&mut doc, |doc| {
            let mut d = image_dict(4, 2, "DeviceGray", 8);
            d.set(b"Filter".to_vec(), Object::name("FlateDecode"));
            let decode_parms = match form {
                "numbers by reference" => {
                    let mut p = parms(4);
                    for key in [&b"Predictor"[..], b"Columns"] {
                        let v = p.get(key).cloned().unwrap();
                        p.set(key.to_vec(), Object::Ref(doc.add(v)));
                    }
                    Object::Dict(p)
                }
                "a reference" => Object::Ref(doc.add(Object::Dict(parms(4)))),
                _ => Object::Array(vec![Object::Ref(doc.add(Object::Dict(parms(4))))]),
            };
            d.set(b"DecodeParms".to_vec(), decode_parms);
            Stream::from_raw(d, predicted.clone())
        });
        assert_eq!(exported_rgba(&doc), ("png", grey.clone()), "/DecodeParms as {form}");
    }
    // An indexed image's lookup table, red then blue, as a stream behind a "None" row tag.
    let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
    with_image(&mut doc, |doc| {
        let mut t = Dict::new();
        t.set(b"Filter".to_vec(), Object::name("FlateDecode"));
        t.set(b"DecodeParms".to_vec(), Object::Ref(doc.add(Object::Dict(parms(6)))));
        let table = doc.add(Object::Stream(Stream::from_raw(t, pdfcraft_filters::encode_flate(&[0, 255, 0, 0, 0, 0, 255]))));
        let mut d = image_dict(4, 1, "DeviceGray", 8);
        d.set(b"ColorSpace".to_vec(), Object::Array(vec![Object::name("Indexed"), Object::name("DeviceRGB"), Object::Int(1), Object::Ref(table)]));
        Stream::from_raw(d, vec![0, 1, 0, 1])
    });
    let (red, blue) = ([255, 0, 0, 255], [0, 0, 255, 255]);
    assert_eq!(exported_rgba(&doc), ("png", [red, blue, red, blue].concat()), "the lookup table's /DecodeParms by reference");
    // A JBIG2 image whose globals hold one extension segment (ISO/IEC 14492 7.4.14) a decoder
    // ignores, behind a "None" row tag. With the tag left in, the globals can't be read and the
    // image is skipped.
    let segment = [0, 0, 0, 0, 0x3E, 0, 0, 0, 0, 0, 4, 0, 0, 0, 1];
    let bits = [0xF0u8, 0x0F, 0xAA, 0x55];
    let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
    with_image(&mut doc, |doc| {
        let mut g = Dict::new();
        g.set(b"Filter".to_vec(), Object::name("FlateDecode"));
        g.set(b"DecodeParms".to_vec(), Object::Ref(doc.add(Object::Dict(parms(segment.len() as i64)))));
        let tagged: Vec<u8> = [0].iter().chain(&segment).copied().collect();
        let globals = doc.add(Object::Stream(Stream::from_raw(g, pdfcraft_filters::encode_flate(&tagged))));
        let mut decode_parms = Dict::new();
        decode_parms.set(b"JBIG2Globals".to_vec(), Object::Ref(globals));
        let mut d = image_dict(16, 2, "DeviceGray", 1);
        d.set(b"Filter".to_vec(), Object::name("JBIG2Decode"));
        d.set(b"DecodeParms".to_vec(), Object::Dict(decode_parms));
        Stream::from_raw(d, pdfcraft_filters::encode_jbig2_generic(&bits, 16, 2).unwrap())
    });
    let picture: Vec<u8> = (0..32).flat_map(|i| if bits[i / 8] & (0x80 >> (i % 8)) != 0 { [255, 255, 255, 255] } else { [0, 0, 0, 255] }).collect();
    assert_eq!(exported_rgba(&doc), ("png", picture), "the JBIG2 globals' /DecodeParms by reference");
}

/// An image the optimizer stored as JBIG2 symbols (a symbol dictionary and text regions, rather
/// than one generic region) exports as its picture.
#[test]
fn symbol_coded_jbig2_images_export_as_their_picture() {
    const LETTERS: [[&str; 7]; 3] = [
        ["#####", "#....", "####.", "#....", "#....", "#....", "#####"],
        [".###.", "#...#", "#....", "#....", "#....", "#...#", ".###."],
        ["#...#", "#...#", "#####", "#...#", "#...#", "#...#", "#...#"],
    ];
    let (w, h) = (400usize, 40usize);
    let stride = w.div_ceil(8);
    // 1 samples white, as a grey image's are; the letters' pixels 0.
    let mut bits = vec![0xFFu8; stride * h];
    for (line, top) in [2usize, 12, 22, 32].into_iter().enumerate() {
        for (k, x) in (3..w - 6).step_by(7).enumerate() {
            for (dy, row) in LETTERS[(k + line) % 3].iter().enumerate() {
                for (dx, c) in row.bytes().enumerate() {
                    if c == b'#' {
                        bits[(top + dy) * stride + (x + dx) / 8] &= !(0x80 >> ((x + dx) % 8));
                    }
                }
            }
        }
    }
    let jbig2 = pdfcraft_filters::encode_jbig2(&bits, w as u32, h as u32).unwrap();
    let generic = pdfcraft_filters::encode_jbig2_generic(&bits, w as u32, h as u32).unwrap();
    assert!(jbig2.len() < generic.len(), "symbol coded: {} bytes, generic {}", jbig2.len(), generic.len());
    let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
    with_image(&mut doc, |_| {
        let mut d = image_dict(w as i64, h as i64, "DeviceGray", 1);
        d.set(b"Filter".to_vec(), Object::name("JBIG2Decode"));
        Stream::from_raw(d, jbig2)
    });
    let picture: Vec<u8> = (0..w * h)
        .flat_map(|i| if bits[i / w * stride + i % w / 8] & (0x80 >> (i % w % 8)) != 0 { [255, 255, 255, 255] } else { [0, 0, 0, 255] })
        .collect();
    assert_eq!(exported_rgba(&doc), ("png", picture));
}

/// Export ▸ Images reads JBIG2 images (ISO 32000-2 §7.4.7), JBIG2 black as 0: as the image, and as
/// a stencil `/Mask` of another. Their `/JBIG2Globals` are read, from a dictionary or the one in
/// an array, so globals that can't be read skip the image rather than being ignored. A JBIG2 page
/// of another size than the image (a taller one too: PdfCraft's renderer draws the whole page into
/// the image), refused before it is decoded however large, or data that isn't JBIG2, skips the
/// image.
#[test]
fn jbig2_images_export_as_their_picture() {
    let (w, h) = (203i64, 41i64);
    let stride = 26;
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let bits: Vec<u8> = (0..stride * h as usize)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u8
        })
        .collect();
    // The first `rows` rows as RGBA: a 1 sample white, a 0 black.
    let picture = |rows: i64| -> Vec<u8> {
        (0..rows as usize)
            .flat_map(|y| (0..w as usize).map(move |x| (x, y)))
            .flat_map(|(x, y)| {
                let v = if bits[y * stride + x / 8] & (0x80 >> (x % 8)) != 0 { 255 } else { 0 };
                [v, v, v, 255]
            })
            .collect()
    };
    let jbig2 = pdfcraft_filters::encode_jbig2_generic(&bits, w as u32, h as u32).unwrap();
    // A page whose image is `data` as JBIG2, `width` × `height`. With `globals`, its /DecodeParms
    // (an array when `.1`) name a globals stream; with `mask`, it is the stencil /Mask of a grey
    // image.
    let page = |width: i64, height: i64, data: &[u8], globals: Option<(&[u8], bool)>, mask: bool| {
        let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
        with_image(&mut doc, |doc| {
            let mut d = image_dict(width, height, "DeviceGray", 1);
            d.set(b"Filter".to_vec(), Object::name("JBIG2Decode"));
            if let Some((g, in_array)) = globals {
                let g = doc.add(Object::Stream(Stream::from_raw(Dict::new(), g.to_vec())));
                let mut parms = Dict::new();
                parms.set(b"JBIG2Globals".to_vec(), Object::Ref(g));
                d.set(b"DecodeParms".to_vec(), if in_array { Object::Array(vec![Object::Dict(parms)]) } else { Object::Dict(parms) });
            }
            if !mask {
                return Stream::from_raw(d, data.to_vec());
            }
            d.remove(b"ColorSpace");
            d.set(b"ImageMask".to_vec(), Object::Bool(true));
            let m = doc.add(Object::Stream(Stream::from_raw(d, data.to_vec())));
            let mut image = image_dict(width, height, "DeviceGray", 8);
            image.set(b"Mask".to_vec(), Object::Ref(m));
            Stream::from_raw(image, vec![128; (width * height) as usize])
        });
        doc
    };
    let skipped = |doc: &Document| {
        let out = extract_images(doc, &[0], 0);
        out.images.is_empty() && out.skipped.len() == 1
    };

    assert_eq!(exported_rgba(&page(w, h, &jbig2, None, false)), ("png", picture(h)));
    assert_eq!(exported_rgba(&page(w, h, &jbig2, Some((&[][..], false)), false)).1, picture(h), "empty globals");
    for in_array in [false, true] {
        assert!(skipped(&page(w, h, &jbig2, Some((&b"not JBIG2"[..], in_array)), false)), "unreadable globals, in an array: {in_array}");
    }
    for (width, height, data) in
        [(w + 8, h, &jbig2[..]), (w - 1, h, &jbig2[..]), (w, h + 1, &jbig2[..]), (w, h - 5, &jbig2[..]), (w, h, &b"not JBIG2"[..])]
    {
        assert!(skipped(&page(width, height, data, None, false)), "{width} × {height}, {} bytes", data.len());
    }
    // The same stream with its page information (the first segment's data, after its 11-byte
    // header: width, then height) claiming a 20,000 × 10,000 page, behind an image of 20,000 × 4:
    // the decoder would decode the whole page, so it is refused first.
    let mut large = jbig2.clone();
    large[11..15].copy_from_slice(&20_000u32.to_be_bytes());
    large[15..19].copy_from_slice(&10_000u32.to_be_bytes());
    assert!(skipped(&page(20_000, 4, &large, None, false)), "a page far taller than the image");
    // Refused the same ways as a stencil /Mask, it is left out: the image exports opaque.
    for (width, height, mask) in [(w + 8, h, &jbig2), (20_000, 4, &large)] {
        let rgba = exported_rgba(&page(width, height, mask, None, true)).1;
        assert_eq!(rgba.len() as i64, width * height * 4, "a {width}-wide mask");
        assert!(alphas(&rgba).iter().all(|a| *a == 255), "a refused {width}-wide mask is left out");
    }
    // Damaged data never panics.
    for end in [0, 1, 10, 20, 30, jbig2.len() / 2] {
        let _ = extract_images(&page(w, h, &jbig2[..end], None, false), &[0], 0);
    }

    // As a stencil /Mask, its 1 samples (JBIG2 white) hide the image.
    let alpha: Vec<u8> = picture(h).as_chunks::<4>().0.iter().map(|p| 255 - p[0]).collect();
    assert_eq!(alphas(&exported_rgba(&page(w, h, &jbig2, None, true)).1), alpha);
}

/// A JBIG2 image behind another filter (ASCIIHexDecode) exports as its picture, as a fax image does,
/// with the `/JBIG2Globals` at its own place in a `/DecodeParms` array: globals that can't be read
/// there skip the image, and ones at the other filter's place aren't the image's.
#[test]
fn jbig2_images_behind_another_filter_export_as_their_picture() {
    let bits = [0xF0u8, 0x0F, 0xAA, 0x55];
    let jbig2 = pdfcraft_filters::encode_jbig2_generic(&bits, 16, 2).unwrap();
    let hex: Vec<u8> = jbig2.iter().flat_map(|b| format!("{b:02x}").into_bytes()).chain(*b">").collect();
    let picture: Vec<u8> = (0..32).flat_map(|i| if bits[i / 8] & (0x80 >> (i % 8)) != 0 { [255; 4] } else { [0, 0, 0, 255] }).collect();
    // With unreadable globals at place `at` of its /DecodeParms.
    let page = |at: Option<usize>| {
        let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
        with_image(&mut doc, |doc| {
            let mut d = image_dict(16, 2, "DeviceGray", 1);
            d.set(b"Filter".to_vec(), Object::Array(vec![Object::name("ASCIIHexDecode"), Object::name("JBIG2Decode")]));
            if let Some(at) = at {
                let mut parms = Dict::new();
                parms.set(b"JBIG2Globals".to_vec(), Object::Ref(doc.add(Object::Stream(Stream::from_raw(Dict::new(), b"not JBIG2".to_vec())))));
                let mut entries = vec![Object::Null, Object::Null];
                entries[at] = Object::Dict(parms);
                d.set(b"DecodeParms".to_vec(), Object::Array(entries));
            }
            Stream::from_raw(d, hex.clone())
        });
        doc
    };
    assert_eq!(exported_rgba(&page(None)), ("png", picture.clone()));
    assert_eq!(exported_rgba(&page(Some(0))).1, picture, "globals at ASCIIHexDecode's place");
    let out = extract_images(&page(Some(1)), &[0], 0);
    assert!(out.images.is_empty() && out.skipped.len() == 1, "unreadable globals at its own place");
}

/// A JBIG2 image's `/JBIG2Globals` are decoded before its JBIG2 page's size is known, so they have
/// a limit of their own, 32 MiB, far below the 1 GiB of any stream: globals that Flate-decode to
/// one byte more skip the image, with the limit in the reason, though they take a few kilobytes
/// in the file. Globals of exactly the limit are read, and the limit is the same through an
/// indirect `/DecodeParms`, in an array or not.
#[test]
fn jbig2_globals_are_decoded_within_a_limit_of_their_own() {
    const LIMIT: usize = pdfcraft_cos::MAX_JBIG2_GLOBALS;
    assert_eq!(LIMIT, 32 << 20);
    let bits = [0xF0u8, 0x0F, 0xAA, 0x55];
    let jbig2 = pdfcraft_filters::encode_jbig2_generic(&bits, 16, 2).unwrap();
    let picture: Vec<u8> = (0..32).flat_map(|i| if bits[i / 8] & (0x80 >> (i % 8)) != 0 { [255; 4] } else { [0, 0, 0, 255] }).collect();
    // Globals of `len` bytes, Flate-encoded: one extension segment (ISO/IEC 14492 7.4.14), which a
    // decoder skips; its 11-byte header gives the length of the data after it.
    let globals = |len: usize| {
        let mut g = vec![0, 0, 0, 0, 0x3E, 0, 0];
        g.extend_from_slice(&u32::try_from(len - 11).unwrap().to_be_bytes());
        g.extend_from_slice(&[0, 0, 0, 1]);
        g.resize(len, 0);
        pdfcraft_filters::encode_flate(&g)
    };
    // The image, its /DecodeParms naming `flated` as its globals: direct (0), by reference (1), or
    // by reference in an array (2).
    let page = |flated: &[u8], form: usize| {
        let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
        with_image(&mut doc, |doc| {
            let mut g = Dict::new();
            g.set(b"Filter".to_vec(), Object::name("FlateDecode"));
            let g = doc.add(Object::Stream(Stream::from_raw(g, flated.to_vec())));
            let mut parms = Dict::new();
            parms.set(b"JBIG2Globals".to_vec(), Object::Ref(g));
            let parms = match form {
                0 => Object::Dict(parms),
                1 => Object::Ref(doc.add(Object::Dict(parms))),
                _ => Object::Array(vec![Object::Ref(doc.add(Object::Dict(parms)))]),
            };
            let mut d = image_dict(16, 2, "DeviceGray", 1);
            d.set(b"Filter".to_vec(), Object::name("JBIG2Decode"));
            d.set(b"DecodeParms".to_vec(), parms);
            Stream::from_raw(d, jbig2.clone())
        });
        doc
    };

    let (small, full, over) = (globals(15), globals(LIMIT), globals(LIMIT + 1));
    assert!(over.len() < 64 << 10, "the oversized globals take {} bytes in the file", over.len());
    assert_eq!(exported_rgba(&page(&full, 0)).1, picture, "globals of exactly the limit");
    for form in 0..3 {
        assert_eq!(exported_rgba(&page(&small, form)).1, picture, "small globals, form {form}");
        let out = extract_images(&page(&over, form), &[0], 0);
        assert!(out.images.is_empty(), "globals over the limit, form {form}");
        let why = &out.skipped.first().expect("the image is skipped").2;
        assert!(why.contains("the JBIG2 globals can't be read") && why.contains(&format!("limit of {LIMIT} bytes")), "{why}");
    }
}

/// One allowance for all the images of an export: an image past it is left out, saying so.
#[test]
fn jbig2_images_past_the_exports_allowance_are_left_out_with_the_reason() {
    use pdfcraft_cos::{Dict, Document, ImageBudget, Object, Stream};
    let mut dict = Dict::new();
    dict.set(b"Subtype".to_vec(), Object::name("Image"));
    dict.set(b"Width".to_vec(), Object::Int(16));
    dict.set(b"Height".to_vec(), Object::Int(2));
    dict.set(b"BitsPerComponent".to_vec(), Object::Int(1));
    dict.set(b"ColorSpace".to_vec(), Object::name("DeviceGray"));
    dict.set(b"Filter".to_vec(), Object::name("JBIG2Decode"));
    let image = Stream::from_raw(dict, pdfcraft_filters::encode_jbig2_generic(&[0xFF; 4], 16, 2).unwrap());
    let mut cost = ImageBudget::with_work(u64::MAX);
    cost.decode(&Document::new_empty(), &image, 1 << 20).unwrap();
    let cost = u64::MAX - cost.work_left();

    let pdf = b"%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >> endobj\ntrailer << /Root 1 0 R >>\n%%EOF".to_vec();
    let mut doc = Document::open(std::sync::Arc::new(pdf)).unwrap();
    let (a, b) = (doc.add(Object::Stream(image.clone())), doc.add(Object::Stream(image)));
    let mut xobjects = Dict::new();
    xobjects.set(b"A".to_vec(), Object::Ref(a));
    xobjects.set(b"B".to_vec(), Object::Ref(b));
    let mut resources = Dict::new();
    resources.set(b"XObject".to_vec(), Object::Dict(xobjects));
    let page = pdfcraft_model::pages(&doc).swap_remove(0).obj;
    doc.update_dict(page, |p| p.set(b"Resources".to_vec(), Object::Dict(resources))).unwrap();

    let export = crate::extract::extract_images_within(&doc, &[0], 1, &mut ImageBudget::with_work(cost), usize::MAX);
    assert_eq!(export.images.len(), 1);
    assert_eq!(export.skipped.len(), 1);
    assert!(export.skipped[0].2.contains("more image decoding than"), "{:?}", export.skipped);
    // What an export holds is bounded too: the files are all in memory until it ends.
    let export = crate::extract::extract_images_within(&doc, &[0], 1, &mut ImageBudget::with_work(u64::MAX), 1);
    assert_eq!(export.images.len(), 1, "the first goes past it");
    assert_eq!(export.skipped.len(), 1);
    assert!(export.skipped[0].2.contains("than one export can hold"), "{:?}", export.skipped);
    // A file of many images shares one allowance too, image by image.
    let mut budget = ImageBudget::with_work(cost);
    assert!(crate::extract::image_file_within(&doc, a, &mut budget).is_ok());
    assert!(crate::extract::image_file_within(&doc, b, &mut budget).is_err());
}

/// An image that isn't JBIG2 shares the allowance too: a file of filter bombs would hold an export
/// as long as one of JBIG2. What isn't decoded here, a JPEG, is still exported.
#[test]
fn flate_images_past_the_exports_allowance_are_left_out_with_the_reason() {
    use pdfcraft_cos::{Dict, Document, ImageBudget, Object, Stream};
    let image = |filter: &str, raw: Vec<u8>| {
        let mut dict = Dict::new();
        dict.set(b"Subtype".to_vec(), Object::name("Image"));
        dict.set(b"Width".to_vec(), Object::Int(2));
        dict.set(b"Height".to_vec(), Object::Int(2));
        dict.set(b"BitsPerComponent".to_vec(), Object::Int(8));
        dict.set(b"ColorSpace".to_vec(), Object::name("DeviceGray"));
        dict.set(b"Filter".to_vec(), Object::name(filter));
        Stream::from_raw(dict, raw)
    };
    let flate = image("FlateDecode", pdfcraft_filters::encode_flate(&[0x80; 4]));
    let mut cost = ImageBudget::with_work(u64::MAX);
    cost.decode(&Document::new_empty(), &flate, 1 << 20).unwrap();
    let cost = u64::MAX - cost.work_left();

    let mut doc = Document::new_empty();
    let (a, b) = (doc.add(Object::Stream(flate.clone())), doc.add(Object::Stream(flate)));
    let mut budget = ImageBudget::with_work(cost);
    assert!(crate::extract::image_file_within(&doc, a, &mut budget).is_ok());
    let refused = crate::extract::image_file_within(&doc, b, &mut budget).unwrap_err();
    assert!(refused.contains("more image decoding than"), "{refused}");
    assert_eq!(budget.refused(), 1);

    let jpeg_img = craft_image_codecs::Image::from_u8(2, 2, craft_image_codecs::ChannelLayout::Rgb, vec![9; 2 * 2 * 3]).unwrap();
    let bytes = craft_image_codecs::encode(&jpeg_img, craft_image_codecs::Format::Jpeg, &craft_image_codecs::EncodeOptions::default()).unwrap();
    let jpeg = doc.add(Object::Stream(image("DCTDecode", bytes)));
    assert!(crate::extract::image_file_within(&doc, jpeg, &mut budget).is_ok(), "nothing charged");
    assert_eq!(budget.refused(), 1);
}

/// A page of many pictures in a device space, whose default would be read in the page's
/// resources, is exported within the allowance in seconds: the resources each picture is drawn
/// with are found once for the page and shared, not found again, or copied, for each picture
/// before the allowance can refuse it, which on this page is hours and gigabytes.
#[test]
fn a_page_of_many_pictures_finds_their_resources_once() {
    use pdfcraft_cos::{Document, ImageBudget};
    const COUNT: usize = 10_000;
    const SECONDS: u64 = 120;
    let data = pdfcraft_filters::encode_flate(&[0x80; 4]);
    let names: String = (0..COUNT).map(|i| format!("/Im{i} {} 0 R ", 5 + i)).collect();
    let mut pdf = format!(
        "%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
         2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 300] >> endobj\n\
         3 0 obj << /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /XObject << {names}>> >> >> endobj\n\
         4 0 obj << /Length 0 >> stream\n\nendstream endobj\n"
    )
    .into_bytes();
    for i in 0..COUNT {
        let dict = format!(
            "{} 0 obj << /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode /Length {} >> stream\n",
            5 + i,
            data.len()
        );
        pdf.extend_from_slice(dict.as_bytes());
        pdf.extend_from_slice(&data);
        pdf.extend_from_slice(b"\nendstream endobj\n");
    }
    pdf.extend_from_slice(b"trailer << /Root 1 0 R >>\n%%EOF");
    let doc = Document::open(Arc::new(pdf)).unwrap();
    let mut one = ImageBudget::with_work(u64::MAX);
    let first = pdfcraft_cos::ObjRef { num: 5, generation: 0 };
    crate::extract::page_image_file_within(&doc, 0, first, &mut one).unwrap();
    let cost = u64::MAX - one.work_left();

    assert_eq!(crate::PageImages::of(&doc, 0).copies(), 1, "the pictures of one resource dictionary share one copy of it");

    // On a thread of its own, so that a regression fails here instead of running for hours.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let export = crate::extract::extract_images_within(&doc, &[0], 0, &mut ImageBudget::with_work(100 * cost), usize::MAX);
        let page = crate::PageImages::of(&doc, 0);
        let mut budget = ImageBudget::with_work(100 * cost);
        let files = (0..COUNT)
            .filter(|i| {
                let image = pdfcraft_cos::ObjRef { num: 5 + *i as u32, generation: 0 };
                crate::page_image_file_in(&doc, &page, image, &mut budget).is_ok()
            })
            .count();
        let _ = tx.send((export.images.len(), export.skipped.len(), files, budget.refused()));
    });
    let (images, skipped, files, refused) =
        rx.recv_timeout(std::time::Duration::from_secs(SECONDS)).unwrap_or_else(|e| panic!("{COUNT} pictures did not finish in {SECONDS} s: {e}"));
    assert_eq!((images, skipped), (100, COUNT - 100));
    assert_eq!((files, refused), (100, COUNT - 100));
}

/// An indexed image's lookup table, given as a stream, is read within the export's allowance as
/// the image's samples are: each image reads it again, and its filters can do work that makes
/// nothing (Flate over empty blocks). Past the allowance the image is left out with the reason.
#[test]
fn a_lookup_table_is_read_within_the_exports_allowance() {
    use pdfcraft_cos::{Dict, Document, ImageBudget, Object, PdfString, Stream};
    let table = [255, 0, 0, 0, 0, 255];
    let lookup = Stream::flate(Dict::new(), &table);
    let exported = |as_stream: bool, work: u64| {
        let mut doc = Document::new_empty();
        let table = if as_stream { Object::Ref(doc.add(Object::Stream(lookup.clone()))) } else { Object::String(PdfString::literal(table.to_vec())) };
        let mut dict = Dict::new();
        dict.set(b"Subtype".to_vec(), Object::name("Image"));
        dict.set(b"Width".to_vec(), Object::Int(2));
        dict.set(b"Height".to_vec(), Object::Int(1));
        dict.set(b"BitsPerComponent".to_vec(), Object::Int(8));
        dict.set(b"ColorSpace".to_vec(), Object::Array(vec![Object::name("Indexed"), Object::name("DeviceRGB"), Object::Int(1), table]));
        let image = doc.add(Object::Stream(Stream::flate(dict, &[0, 1])));
        let mut budget = ImageBudget::with_work(work);
        let file = crate::extract::image_file_within(&doc, image, &mut budget);
        (file, work - budget.work_left(), budget.refused())
    };
    let (direct, image_alone, _) = exported(false, u64::MAX);
    let (streamed, both, _) = exported(true, u64::MAX);
    assert_eq!(streamed.unwrap(), direct.unwrap(), "the same picture");
    let read = (lookup.raw.len() + table.len()) as u64 + pdfcraft_filters::FLATE_READ_WORK * lookup.raw.len() as u64;
    assert_eq!(both, image_alone + read, "the table is paid for as it is read");
    let (refused, _, count) = exported(true, image_alone);
    assert!(refused.unwrap_err().contains("more image decoding than"));
    assert_eq!(count, 1);
}

/// A JPEG's colour space is read once for an export, its lookup table paid for once: whether it is
/// CMYK (a negative as is) and what its samples are both come from that reading. An indexed JPEG
/// isn't valid, and is written as it is, but its soft mask makes it go on past the first. With the
/// mask, a table the allowance can't pay for leaves the image out, with the reason.
#[test]
fn a_jpegs_lookup_table_is_paid_for_once() {
    use pdfcraft_cos::{Dict, Document, ImageBudget, Object, PdfString, Stream};
    let table = [255, 0, 0, 0, 0, 255];
    let lookup = Stream::flate(Dict::new(), &table);
    let jpeg = craft_image_codecs::encode(
        &craft_image_codecs::Image::from_u8(2, 1, craft_image_codecs::ChannelLayout::Gray, vec![1, 1]).unwrap(),
        craft_image_codecs::Format::Jpeg,
        &craft_image_codecs::EncodeOptions::default(),
    )
    .unwrap();
    // `given`: None gives a colour space that reads nothing (Pattern, not valid for an image),
    // Some(true) gives the table as a stream.
    let exported = |given: Option<bool>, work: u64| {
        let mut doc = Document::new_empty();
        let table = given.map(|as_stream| {
            if as_stream { Object::Ref(doc.add(Object::Stream(lookup.clone()))) } else { Object::String(PdfString::literal(table.to_vec())) }
        });
        let mut mask = Dict::new();
        for (k, v) in
            [("Subtype", Object::name("Image")), ("Width", Object::Int(2)), ("Height", Object::Int(1)), ("BitsPerComponent", Object::Int(8))]
        {
            mask.set(k.as_bytes().to_vec(), v);
        }
        mask.set(b"ColorSpace".to_vec(), Object::name("DeviceGray"));
        let mask = doc.add(Object::Stream(Stream::flate(mask, &[255, 128])));
        let mut dict = Dict::new();
        for (k, v) in
            [("Subtype", Object::name("Image")), ("Width", Object::Int(2)), ("Height", Object::Int(1)), ("BitsPerComponent", Object::Int(8))]
        {
            dict.set(k.as_bytes().to_vec(), v);
        }
        match table {
            Some(table) => {
                dict.set(b"ColorSpace".to_vec(), Object::Array(vec![Object::name("Indexed"), Object::name("DeviceRGB"), Object::Int(1), table]))
            }
            None => dict.set(b"ColorSpace".to_vec(), Object::name("Pattern")),
        }
        dict.set(b"Filter".to_vec(), Object::name("DCTDecode"));
        dict.set(b"SMask".to_vec(), Object::Ref(mask));
        let image = doc.add(Object::Stream(Stream::from_raw(dict, jpeg.clone())));
        let mut budget = ImageBudget::with_work(work);
        let file = crate::extract::image_file_within(&doc, image, &mut budget);
        (file, work - budget.work_left(), budget.refused())
    };
    let (direct, direct_cost, _) = exported(Some(false), u64::MAX);
    let (streamed, streamed_cost, _) = exported(Some(true), u64::MAX);
    // An indexed JPEG (not valid) doesn't decode; with a soft mask it is left out, not written as
    // it is without its transparency.
    assert!(direct.as_ref().is_err_and(|e| e.contains("transparency")), "{direct:?}");
    assert_eq!(streamed, direct);
    let read = (lookup.raw.len() + table.len()) as u64 + pdfcraft_filters::FLATE_READ_WORK * lookup.raw.len() as u64;
    assert_eq!(streamed_cost, direct_cost + read, "one reading of the table");

    // With a colour space that reads nothing, nothing is read after the soft mask, so this is
    // what the mask costs. (Without one, the JPEG is drawn and exported in its own colours.)
    let (none, mask, _) = exported(None, u64::MAX);
    assert_eq!(none.unwrap_err(), "Pattern images can't be exported yet");
    // Read first, the table would be refused a step short of the mask too, and the mask after it.
    assert!(read >= mask, "the table costs at least what the mask does");
    assert_eq!(exported(Some(true), mask - 1).2, 1, "the mask is read first, and refused alone");
    let (refused, _, count) = exported(Some(true), mask + read - 1);
    let refused = refused.unwrap_err();
    assert!(refused.contains("more image decoding than"), "{refused}");
    assert_eq!(count, 1, "refused at the table, and nothing after it asks to be paid for");
}

/// A JPEG is written as it is, at no cost, unless something means decoding it, here a mask: that
/// pays for its samples, and past the allowance the image goes, with the reason, as it would come out without
/// its transparency otherwise.
#[test]
fn a_jpeg_that_has_to_be_decoded_shares_the_allowance() {
    use pdfcraft_cos::{Dict, Document, ImageBudget, Object, Stream};
    let jpeg = craft_image_codecs::encode(
        &craft_image_codecs::Image::from_u8(4, 4, craft_image_codecs::ChannelLayout::Rgb, vec![9; 4 * 4 * 3]).unwrap(),
        craft_image_codecs::Format::Jpeg,
        &craft_image_codecs::EncodeOptions::default(),
    )
    .unwrap();
    let image_dict = |extra: Option<(&[u8], Object)>| {
        let mut d = Dict::new();
        d.set(b"Subtype".to_vec(), Object::name("Image"));
        d.set(b"Width".to_vec(), Object::Int(4));
        d.set(b"Height".to_vec(), Object::Int(4));
        d.set(b"BitsPerComponent".to_vec(), Object::Int(8));
        d.set(b"ColorSpace".to_vec(), Object::name("DeviceRGB"));
        d.set(b"Filter".to_vec(), Object::name("DCTDecode"));
        if let Some((key, value)) = extra {
            d.set(key.to_vec(), value);
        }
        d
    };
    let mut doc = Document::new_empty();
    let mut mask = Dict::new();
    mask.set(b"Subtype".to_vec(), Object::name("Image"));
    mask.set(b"Width".to_vec(), Object::Int(4));
    mask.set(b"Height".to_vec(), Object::Int(4));
    mask.set(b"BitsPerComponent".to_vec(), Object::Int(8));
    mask.set(b"ColorSpace".to_vec(), Object::name("DeviceGray"));
    let mask = doc.add(Object::Stream(Stream::from_raw(mask, vec![0x80; 16])));
    let doc_jpeg_len = jpeg.len();
    let masked = doc.add(Object::Stream(Stream::from_raw(image_dict(Some((b"SMask", Object::Ref(mask)))), jpeg.clone())));
    let plain = doc.add(Object::Stream(Stream::from_raw(image_dict(None), jpeg)));

    let mut budget = ImageBudget::with_work(0);
    assert!(crate::extract::image_file_within(&doc, plain, &mut budget).is_ok(), "written as it is");
    assert_eq!(budget.refused(), 0);
    let mut budget = ImageBudget::with_work(u64::MAX);
    assert!(crate::extract::image_file_within(&doc, masked, &mut budget).is_ok());
    let cost = u64::MAX - budget.work_left();
    let read = 4 * doc_jpeg_len as u64;
    assert_eq!(cost, 16 + 16 + 2 * 4 * 4 * 3 + read, "the mask's bytes and pixels, the JPEG's samples twice and its reading");
    let mut budget = ImageBudget::with_work(cost - 1);
    let refused = crate::extract::image_file_within(&doc, masked, &mut budget).unwrap_err();
    assert!(refused.contains("more image decoding than"), "{refused}");
    assert_eq!(budget.refused(), 1);
}

/// A JPEG that is itself a mask pays for its samples, each time an image reads it: images can
/// share one, and only the images are ever seen once.
#[test]
fn a_jpeg_mask_pays_for_its_samples() {
    use pdfcraft_cos::{Dict, Document, ImageBudget, Object, Stream};
    let jpeg = craft_image_codecs::encode(
        &craft_image_codecs::Image::from_u8(4, 4, craft_image_codecs::ChannelLayout::Gray, vec![90; 4 * 4]).unwrap(),
        craft_image_codecs::Format::Jpeg,
        &craft_image_codecs::EncodeOptions::default(),
    )
    .unwrap();
    let mut mask = Dict::new();
    mask.set(b"Subtype".to_vec(), Object::name("Image"));
    mask.set(b"Width".to_vec(), Object::Int(4));
    mask.set(b"Height".to_vec(), Object::Int(4));
    mask.set(b"BitsPerComponent".to_vec(), Object::Int(8));
    mask.set(b"ColorSpace".to_vec(), Object::name("DeviceGray"));
    mask.set(b"Filter".to_vec(), Object::name("DCTDecode"));
    let mut doc = Document::new_empty();
    let read = 4 * jpeg.len() as u64;
    let mask = doc.add(Object::Stream(Stream::from_raw(mask, jpeg)));
    let mut image = Dict::new();
    image.set(b"Subtype".to_vec(), Object::name("Image"));
    image.set(b"Width".to_vec(), Object::Int(1));
    image.set(b"Height".to_vec(), Object::Int(1));
    image.set(b"BitsPerComponent".to_vec(), Object::Int(8));
    image.set(b"ColorSpace".to_vec(), Object::name("DeviceGray"));
    image.set(b"SMask".to_vec(), Object::Ref(mask));
    let image = doc.add(Object::Stream(Stream::from_raw(image, vec![0x80])));
    let mut budget = ImageBudget::with_work(u64::MAX);
    assert!(crate::extract::image_file_within(&doc, image, &mut budget).is_ok());
    assert_eq!(u64::MAX - budget.work_left(), 2 * 4 * 4 + read + 2, "its samples twice, its reading, and the image's byte and pixel");
    // Just short of what the mask costs: it isn't decoded, and takes the image with it.
    let mut budget = ImageBudget::with_work(2 * 4 * 4 + read - 1);
    let refused = crate::extract::image_file_within(&doc, image, &mut budget).unwrap_err();
    assert!(refused.contains("more image decoding than"), "{refused}");
    assert_eq!((budget.work_left(), budget.refused()), (0, 1));
}

/// What decoding a JPEG takes goes by its header, so that is what has to agree with the
/// dictionary before it is decoded: one image of a pixel can hold a page of 500 megapixels. The
/// file comes out as it is either way, so what shows is whether it was decoded.
#[test]
fn a_jpeg_larger_than_its_dictionary_says_isnt_decoded() {
    use pdfcraft_cos::{Dict, Document, ImageBudget, Object, Stream};
    let jpeg = craft_image_codecs::encode(
        &craft_image_codecs::Image::from_u8(4, 4, craft_image_codecs::ChannelLayout::Rgb, vec![9; 4 * 4 * 3]).unwrap(),
        craft_image_codecs::Format::Jpeg,
        &craft_image_codecs::EncodeOptions::default(),
    )
    .unwrap();
    // A colour key means decoding it, to find the pixels it hides.
    let keyed = |side: i64| {
        let mut d = Dict::new();
        d.set(b"Subtype".to_vec(), Object::name("Image"));
        d.set(b"Width".to_vec(), Object::Int(side));
        d.set(b"Height".to_vec(), Object::Int(side));
        d.set(b"BitsPerComponent".to_vec(), Object::Int(8));
        d.set(b"ColorSpace".to_vec(), Object::name("DeviceRGB"));
        d.set(b"Filter".to_vec(), Object::name("DCTDecode"));
        d.set(b"Mask".to_vec(), Object::Array(vec![Object::Int(0); 6]));
        Stream::from_raw(d, jpeg.clone())
    };
    // Whether the file was made, and how many JPEGs that decoded.
    let made = |doc: &Document, image: pdfcraft_cos::ObjRef| {
        crate::extract::JPEGS_DECODED.with(|n| n.set(0));
        let file = crate::extract::image_file_within(doc, image, &mut ImageBudget::with_work(u64::MAX));
        (file.is_ok(), crate::extract::JPEGS_DECODED.with(std::cell::Cell::get))
    };
    let decodes = |doc: &Document, image: pdfcraft_cos::ObjRef| {
        let (ok, decoded) = made(doc, image);
        assert!(ok);
        decoded
    };
    let mut doc = Document::new_empty();
    let (honest, lying) = (doc.add(Object::Stream(keyed(4))), doc.add(Object::Stream(keyed(1))));
    assert_eq!(decodes(&doc, honest), 1);
    // Not decoded, and left out: written as is, it would lose its colour key.
    assert_eq!(made(&doc, lying), (false, 0));
    // The same as a mask: read as none, without being decoded.
    let mut mask = keyed(1);
    mask.dict.remove(b"Mask");
    let mask = doc.add(Object::Stream(mask));
    let mut image = Dict::new();
    image.set(b"Subtype".to_vec(), Object::name("Image"));
    image.set(b"Width".to_vec(), Object::Int(1));
    image.set(b"Height".to_vec(), Object::Int(1));
    image.set(b"BitsPerComponent".to_vec(), Object::Int(8));
    image.set(b"ColorSpace".to_vec(), Object::name("DeviceGray"));
    image.set(b"SMask".to_vec(), Object::Ref(mask));
    let image = doc.add(Object::Stream(Stream::from_raw(image, vec![0x80])));
    assert_eq!(decodes(&doc, image), 0);
    // Reading the header to find that out is paid for: a mask can be mostly tables, shared by
    // every image of a file, and with nothing left it isn't read.
    let mut budget = ImageBudget::with_work(u64::MAX);
    assert!(crate::extract::image_file_within(&doc, image, &mut budget).is_ok());
    assert_eq!(u64::MAX - budget.work_left(), 2 + 4 * jpeg.len() as u64 + 2, "its one declared sample twice, its bytes, the image's byte and pixel");
    let mut budget = ImageBudget::with_work(0);
    assert!(crate::extract::image_file_within(&doc, image, &mut budget).is_err());
    assert_eq!(budget.refused(), 1, "the image goes, with its mask unread");
}

/// A mask past the allowance can't be left out as an unreadable one is, or the image comes out
/// opaque, showing what the mask hides: the image goes, with the reason.
#[test]
fn an_image_whose_jbig2_mask_is_past_the_allowance_is_left_out() {
    use pdfcraft_cos::{Dict, Document, ImageBudget, Object, Stream};
    let mut mask = Dict::new();
    mask.set(b"Subtype".to_vec(), Object::name("Image"));
    mask.set(b"Width".to_vec(), Object::Int(16));
    mask.set(b"Height".to_vec(), Object::Int(2));
    mask.set(b"BitsPerComponent".to_vec(), Object::Int(1));
    mask.set(b"ColorSpace".to_vec(), Object::name("DeviceGray"));
    mask.set(b"Filter".to_vec(), Object::name("JBIG2Decode"));
    let mut doc = Document::new_empty();
    let mask = doc.add(Object::Stream(Stream::from_raw(mask, pdfcraft_filters::encode_jbig2_generic(&[0xFF; 4], 16, 2).unwrap())));
    // A JPEG, read for nothing until its mask is, so only the mask can be what stops it.
    let jpeg = craft_image_codecs::encode(
        &craft_image_codecs::Image::from_u8(1, 1, craft_image_codecs::ChannelLayout::Rgb, vec![9, 9, 9]).unwrap(),
        craft_image_codecs::Format::Jpeg,
        &craft_image_codecs::EncodeOptions::default(),
    )
    .unwrap();
    let mut image = Dict::new();
    image.set(b"Subtype".to_vec(), Object::name("Image"));
    image.set(b"Width".to_vec(), Object::Int(1));
    image.set(b"Height".to_vec(), Object::Int(1));
    image.set(b"BitsPerComponent".to_vec(), Object::Int(8));
    image.set(b"ColorSpace".to_vec(), Object::name("DeviceRGB"));
    image.set(b"Filter".to_vec(), Object::name("DCTDecode"));
    image.set(b"SMask".to_vec(), Object::Ref(mask));
    let image = doc.add(Object::Stream(Stream::from_raw(image, jpeg)));
    assert!(crate::extract::image_file_within(&doc, image, &mut ImageBudget::with_work(u64::MAX)).is_ok());
    let refused = crate::extract::image_file_within(&doc, image, &mut ImageBudget::with_work(0)).unwrap_err();
    assert!(refused.contains("more image decoding than"), "{refused}");
}

/// A large honest file keeps its images: what an export may hold grows with the file past the fixed
/// part, and a file too long to double doesn't wrap round to nothing.
#[test]
fn an_export_may_hold_twice_a_large_file() {
    let fixed = crate::extract::export_bytes(0);
    assert_eq!(fixed, 2 << 30);
    assert_eq!(crate::extract::export_bytes(fixed / 2), fixed);
    assert_eq!(crate::extract::export_bytes(fixed / 2 + 1), fixed + 2);
    assert_eq!(crate::extract::export_bytes(usize::MAX), usize::MAX);
}

/// `/Decode` says which way round a stencil mask is, and its numbers can be given by reference. Read
/// as absent, they gave the wrong answer, so the file came out a negative of what the page draws.
#[test]
fn a_stencil_masks_decode_array_can_hold_references() {
    use pdfcraft_cos::Document;
    let export = |decode: &str| {
        let pdf = format!(
            "%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
             2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
             3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /XObject << /Im 4 0 R >> >> >> endobj\n\
             4 0 obj << /Subtype /Image /ImageMask true /Width 8 /Height 1 /BitsPerComponent 1 /Decode {decode} /Filter /ASCIIHexDecode /Length 3 >> stream\nF0>\nendstream endobj\n\
             5 0 obj 1 endobj\n6 0 obj 0 endobj\n7 0 obj 7 0 R endobj\n8 0 obj 9 0 R endobj\n9 0 obj 8 0 R endobj\n\
             trailer << /Root 1 0 R >>\n%%EOF"
        );
        let doc = Document::open(std::sync::Arc::new(pdf.into_bytes())).unwrap();
        let mut export = crate::extract::extract_images(&doc, &[0], 1);
        assert_eq!(export.images.len(), 1, "{decode}: {:?}", export.skipped);
        export.images.remove(0).data
    };
    let (inverted, identity) = (export("[1 0]"), export("[0 1]"));
    assert_ne!(inverted, identity, "the two ways round differ");
    for decode in ["[5 0 R 0]", "[1 6 0 R]", "[5 0 R 6 0 R]"] {
        assert_eq!(export(decode), inverted, "{decode}");
    }
    for decode in ["[0 5 0 R]", "[6 0 R 1]", "[6 0 R 5 0 R]"] {
        assert_eq!(export(decode), identity, "{decode}");
    }
    // A reference that only leads back to itself holds no number, and an end that is missing or isn't
    // a number leaves the default mapping, whichever end it is.
    for decode in ["[7 0 R 0]", "[1 7 0 R]", "[8 0 R 0]", "[1 8 0 R]", "[7 0 R 8 0 R]", "[1]", "[1 /Name]", "[/Name 0]"] {
        assert_eq!(export(decode), identity, "{decode}");
    }
    // Equal ends aren't the two ways round either, and a number too long to hold reads as infinite.
    assert_eq!(export("[1 1]"), identity);
    assert_eq!(export(&format!("[{} 0]", "9".repeat(400))), identity);
}

/// A mask of other proportions than its image is scaled to it, however far apart they are: the
/// first two shapes asked for 160 GB on the way, in a file of a kilobyte, and that aborted the
/// process. The third would ask for 10 GB if it went across first, which is why the way round
/// depends on the shapes. The value comes through, and masks of ordinary proportions, of the
/// image's size and larger than it, are scaled as they always were.
#[test]
fn a_mask_of_other_proportions_than_its_image_is_scaled_without_the_memory_of_both() {
    use pdfcraft_cos::{Dict, Document, Object, Stream};
    let gray = |w: i64, h: i64, data: &[u8]| {
        let mut d = Dict::new();
        d.set(b"Subtype".to_vec(), Object::name("Image"));
        d.set(b"Width".to_vec(), Object::Int(w));
        d.set(b"Height".to_vec(), Object::Int(h));
        d.set(b"BitsPerComponent".to_vec(), Object::Int(8));
        d.set(b"ColorSpace".to_vec(), Object::name("DeviceGray"));
        d.set(b"Filter".to_vec(), Object::name("FlateDecode"));
        Stream::from_raw(d, pdfcraft_filters::encode_flate(data))
    };
    let shapes = [
        (100_000usize, 1usize, 1usize, 100_000usize),
        (100_000, 64, 64, 100_000),
        (1, 100_000, 100_000, 1),
        (64, 1, 1, 64),
        (3, 2, 6, 4),
        (3, 2, 3, 2),
        (6, 4, 3, 2),
    ];
    for (mask_w, mask_h, w, h) in shapes {
        let mut doc = Document::new_empty();
        let mask = doc.add(Object::Stream(gray(mask_w as i64, mask_h as i64, &vec![0x80; mask_w * mask_h])));
        let mut image = gray(w as i64, h as i64, &vec![0x40; w * h]);
        image.dict.set(b"SMask".to_vec(), Object::Ref(mask));
        let image = doc.add(Object::Stream(image));
        let (name, png) = crate::image_file(&doc, image).unwrap_or_else(|e| panic!("{mask_w} × {mask_h} on {w} × {h}: {e}"));
        assert_eq!(name, "png");
        let decoded =
            craft_image_codecs::decode_as_with(craft_image_codecs::Format::Png, &png, &craft_image_codecs::DecodeOptions::default()).unwrap();
        assert_eq!((decoded.width() as usize, decoded.height() as usize, decoded.layout()), (w, h, craft_image_codecs::ChannelLayout::Rgba));
        let rgba = decoded.as_u8().unwrap();
        assert!(rgba.as_chunks::<4>().0.iter().all(|p| p[3].abs_diff(0x80u8) <= 1), "{mask_w} × {mask_h} on {w} × {h}");
    }
}

/// The long way round is for proportions far apart: up to a quarter over the larger image the
/// buffer is no danger, and such a mask scales as it always did, to the byte. Noise, as a flat mask comes
/// out the same either way.
#[test]
fn proportions_up_to_the_limit_scale_as_they_did() {
    let noise = |w: u32, h: u32| {
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let px = (0..w * h)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed as u8
            })
            .collect();
        image::GrayImage::from_raw(w, h, px).unwrap()
    };
    // Each exactly a quarter over the larger: the source's size, then the target's.
    for (mw, mh, w, h) in [(25, 16, 10, 20), (20, 5, 16, 25)] {
        let mask = noise(mw, mh);
        let direct = image::imageops::resize(&mask, w, h, image::imageops::FilterType::Triangle);
        assert_eq!(crate::extract::scaled(&mask, w, h), direct, "{mw} × {mh} to {w} × {h}");
    }
    // A step past it goes the long way, which is how to tell.
    let mask = noise(25, 15);
    let direct = image::imageops::resize(&mask, 10, 20, image::imageops::FilterType::Triangle);
    assert_ne!(crate::extract::scaled(&mask, 10, 20), direct);
    // A mask of its image's size comes through as it is.
    let mask = noise(20, 10);
    assert_eq!(crate::extract::scaled(&mask, 20, 10), mask);
}

/// A CMYK JPEG past the decoder's Extended XMP bound is still decoded (its chunks left out) and
/// exported with the colours the page shows, not written as stored, which inverts them.
#[test]
fn a_cmyk_jpeg_flooded_with_extended_xmp_is_exported_in_its_colours() {
    let jpeg = crate::upright_image::tests::with_extended_xmp_chunks(&flat_four_component_jpeg([255, 0, 0, 0], 0), 5_000);
    let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
    with_image(&mut doc, |doc| {
        let mut d = image_dict(8, 8, "DeviceCMYK", 8);
        d.set(b"Filter".to_vec(), Object::name("DCTDecode"));
        let m = doc.add(Object::Stream(Stream::from_raw(image_dict(8, 8, "DeviceGray", 8), vec![255; 64])));
        d.set(b"SMask".to_vec(), Object::Ref(m));
        Stream::from_raw(d, jpeg.clone())
    });
    let (_, rgba) = exported_rgba(&doc);
    assert!(rgba.as_chunks::<4>().0.iter().all(|p| p[0] <= 6 && p[1] >= 249 && p[2] >= 249), "{:?}", &rgba[..4]);
}

/// Stripping leaves everything but the Extended XMP chunks, byte for byte.
#[test]
fn stripping_extended_xmp_leaves_the_rest_of_the_jpeg() {
    let plain = flat_four_component_jpeg([255, 0, 0, 0], 0);
    let flooded = crate::upright_image::tests::with_extended_xmp_chunks(&plain, 3);
    assert_ne!(flooded, plain);
    // The helper puts a stray byte before the chunks, which the decoder skips: it stays.
    assert_eq!(crate::upright_image::without_extended_xmp(&flooded), [&plain[..2], b"\0".as_slice(), &plain[2..]].concat());
}

#[test]
fn convertible_is_the_image_and_text_extensions() {
    let both: Vec<&str> = IMAGE_EXTENSIONS.iter().chain(TEXT_EXTENSIONS.iter()).copied().collect();
    assert_eq!(both, CONVERTIBLE.to_vec());
    assert!(OFFICE_EXTENSIONS.iter().all(|e| !CONVERTIBLE.contains(e) && *e != "pdf"));
}

#[test]
fn office_documents_are_their_own_kind() {
    assert_eq!(source_kind("Report.docx", b"PK\x03\x04\x14\x00"), Some(SourceKind::Office));
    assert_eq!(source_kind("Budget.xls", &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]), Some(SourceKind::Office));
    // A PDF saved with a Word name is still a PDF; a ZIP that isn't named like Office is nothing.
    assert_eq!(source_kind("Report.docx", b"%PDF-1.7\n"), Some(SourceKind::Pdf));
    assert_eq!(source_kind("photos.zip", b"PK\x03\x04\x14\x00"), None);
}

#[test]
fn flate_wrapped_jpeg_exports_with_and_without_a_soft_mask() {
    for masked in [false, true] {
        let jpeg = real_jpeg();
        let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
        with_image(&mut doc, |doc| {
            let mut d = image_dict(4, 2, "DeviceGray", 8);
            d.set(b"Filter".to_vec(), Object::Array(vec![Object::name("FlateDecode"), Object::name("DCTDecode")]));
            if masked {
                let mask = Stream::from_raw(image_dict(4, 2, "DeviceGray", 8), vec![0, 255, 0, 255, 255, 0, 255, 0]);
                d.set(b"SMask".to_vec(), Object::Ref(doc.add(Object::Stream(mask))));
            }
            Stream::from_raw(d, pdfcraft_filters::encode_flate(&jpeg))
        });
        let doc = reopen(&doc);
        let out = crate::extract::extract_images(&doc, &[0], 0);
        assert!(out.skipped.is_empty(), "{:?}", out.skipped);
        assert_eq!(out.images.len(), 1);
        if masked {
            assert_eq!(out.images[0].extension, "png");
            assert_eq!(alphas(&exported_png_pixels(&out.images[0].data)), vec![0, 255, 0, 255, 255, 0, 255, 0]);
        } else {
            assert_eq!(out.images[0].extension, "jpg");
            assert_eq!(out.images[0].data, jpeg);
        }
    }
}

#[test]
fn flate_wrapped_jpeg_rejects_corruption_and_spent_budget() {
    for corrupt in [false, true] {
        let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
        with_image(&mut doc, |_| {
            let mut d = image_dict(4, 2, "DeviceGray", 8);
            d.set(b"Filter".to_vec(), Object::Array(vec![Object::name("FlateDecode"), Object::name("DCTDecode")]));
            let bytes = if corrupt { vec![1, 2, 3] } else { pdfcraft_filters::encode_flate(&real_jpeg()) };
            Stream::from_raw(d, bytes)
        });
        let doc = reopen(&doc);
        let mut budget = pdfcraft_cos::ImageBudget::with_work(if corrupt { u64::MAX } else { 0 });
        let out = crate::extract::extract_images_within(&doc, &[0], 0, &mut budget, usize::MAX);
        assert!(out.images.is_empty());
        assert_eq!(out.skipped.len(), 1, "{:?}", out.skipped);
    }
}

#[test]
fn shared_pcx_keeps_monochrome_policy_and_resolution() {
    let mut bytes = pcx_header(2, 1, 1, 2, 2, 1);
    bytes[16..22].copy_from_slice(&[100, 20, 30, 10, 200, 40]);
    bytes[12..14].copy_from_slice(&144u16.to_le_bytes());
    bytes[14..16].copy_from_slice(&288u16.to_le_bytes());
    bytes.extend_from_slice(&[0x80, 0]);
    let image = super::pcx("legacy.pcx", &bytes).unwrap();
    assert_eq!(image.data, [255, 255, 255, 0, 0, 0]);
    assert_eq!(image.dpi, (144.0, 288.0));
    bytes[12..14].fill(0);
    assert_eq!(super::pcx("legacy.pcx", &bytes).unwrap().dpi, (72.0, 72.0));
}

#[test]
fn shared_pcx_rejects_zero_length_runs_and_oversized_planes() {
    let mut zero = pcx_header(5, 8, 3, 1, 1, 1);
    zero.extend_from_slice(&[0xC0, 9, 1, 2, 3]);
    assert!(super::pcx("zero.pcx", &zero).is_err());
    let oversized = pcx_header(5, 8, 3, u16::MAX, 1, u16::MAX);
    assert!(super::pcx("large.pcx", &oversized).is_err());
    let rgba = pcx_header(5, 8, 4, 1, 1, 1);
    assert!(super::pcx("rgba.pcx", &rgba).is_err(), "do not silently expand accepted layouts");
}

#[test]
fn shared_pcx_keeps_version_four_rgb_and_palette_pixels() {
    let mut rgb = pcx_header(4, 8, 3, 1, 1, 1);
    rgb.extend_from_slice(&[10, 20, 30]);
    assert!(super::is_image(&rgb));
    assert_eq!(super::pcx("windows.pcx", &rgb).unwrap().data, [10, 20, 30]);
    let mut palette = pcx_header(4, 1, 2, 1, 1, 1);
    palette[25..28].copy_from_slice(&[4, 5, 6]);
    palette.extend_from_slice(&[0x80, 0x80]);
    assert_eq!(super::pcx("windows.pcx", &palette).unwrap().data, [4, 5, 6]);
    assert!(from_images(&[("windows.pcx".into(), rgb)]).is_ok());
}

fn jpeg_segment(marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut seg = vec![0xFF, marker];
    seg.extend_from_slice(&u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
    seg.extend_from_slice(payload);
    seg
}

/// What a photo says about where it comes from: EXIF with its author and a GPS position, an XMP
/// packet, IPTC in Photoshop's resources, and a comment.
const PRIVATE: [&[u8]; 6] =
    [b"Erika Mustermann", b"\x32\0\0\0\x01\0\0\0\x36\0\0\0\x01\0\0\0", b"GPSLatitude", b"Freiberg", b"taken at home", b"Exif\0\0"];

fn private_segments() -> Vec<u8> {
    let artist = b"Erika Mustermann\0";
    // IFD0: Artist and the GPS directory. GPS: latitude north, 50 degrees 54 minutes.
    let mut tiff = b"II\x2a\0\x08\0\0\0\x02\0".to_vec();
    tiff.extend_from_slice(b"\x3b\x01\x02\0\x11\0\0\0\x26\0\0\0");
    tiff.extend_from_slice(b"\x25\x88\x04\0\x01\0\0\0\x37\0\0\0");
    tiff.extend_from_slice(&[0; 4]);
    tiff.extend_from_slice(artist);
    tiff.extend_from_slice(b"\x02\0\x01\0\x02\0\x02\0\0\0N\0\0\0\x02\0\x05\0\x03\0\0\0\x55\0\0\0");
    tiff.extend_from_slice(&[0; 4]);
    tiff.extend_from_slice(b"\x32\0\0\0\x01\0\0\0\x36\0\0\0\x01\0\0\0\0\0\0\0\x01\0\0\0");
    let xmp = [
        b"http://ns.adobe.com/xap/1.0/\0".as_slice(),
        b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">",
        b"<rdf:Description xmlns:exif=\"http://ns.adobe.com/exif/1.0/\" exif:GPSLatitude=\"50,54.6N\"/></rdf:RDF></x:xmpmeta>",
    ]
    .concat();
    // IPTC record 2, data set 90 (city), in Photoshop's image resource 0x0404.
    let iptc = b"Photoshop 3.0\08BIM\x04\x04\0\0\0\0\0\x0d\x1c\x02\x5a\0\x08Freiberg\0";
    [
        jpeg_segment(0xE1, &[b"Exif\0\0".as_slice(), &tiff].concat()),
        jpeg_segment(0xE1, &xmp),
        jpeg_segment(0xED, iptc),
        jpeg_segment(0xFE, b"taken at home"),
    ]
    .concat()
}

/// A 60 x 20 RGB JPEG at 144 x 72 dpi, as stored (no turn), with an ICC profile, everything in
/// [`PRIVATE`] and another file after its end.
fn private_jpeg(profile: &[u8]) -> Vec<u8> {
    let plain = phone_jpeg(1, 144);
    // phone_jpeg: SOI, an 18-byte JFIF APP0, then its own 30-byte Exif APP1, replaced here.
    let icc = jpeg_segment(0xE2, &[b"ICC_PROFILE\0\x01\x01".as_slice(), profile].concat());
    [&plain[..20], &private_segments(), &icc, &plain[50..], b"Erika Mustermann's video"].concat()
}

fn has(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn a_jpeg_leaves_its_metadata_behind_and_keeps_its_picture() {
    let profile = icc_profile(b"RGB ");
    let photo = private_jpeg(&profile);
    // The fixture is read as intended: it is embedded as stored, and it says all of it.
    assert!(matches!(crate::upright_image::upright(&photo).unwrap().0, std::borrow::Cow::Borrowed(_)));
    for private in PRIVATE {
        assert!(has(&photo, private), "{private:?}");
    }
    let source = craft_image_codecs::decode(&photo).unwrap();
    assert!(source.meta.exif.as_deref().is_some_and(|e| has(e, b"Erika Mustermann")));
    assert!(source.meta.xmp.as_deref().is_some_and(|x| x.contains("GPSLatitude")));

    let doc = reopen(&from_images(&[("photo.jpg".into(), photo.clone())]).unwrap());
    let saved = write_full(&doc, &SaveOptions::default()).unwrap();
    for private in PRIVATE {
        assert!(!has(&saved, private), "{private:?} is in the PDF");
    }
    // The resolution was read before: 60 x 20 px at 144 x 72 dpi are 30 x 20 pt.
    let m = media(&pages(&doc)[0]);
    assert!((m[2] - 30.0).abs() < 0.01 && (m[3] - 20.0).abs() < 0.01, "{m:?}");
    // So was the profile, and both are still in the image itself.
    let image = image_of(&doc, 0);
    let (n, alt, data, _) = icc_of(&doc, &image).unwrap();
    assert_eq!((n, alt.as_slice(), data), (3, &b"DeviceRGB"[..], profile.clone()));
    let embedded = &extract_images(&doc, &[0], 0).images[0];
    assert_eq!(embedded.extension, "jpg");
    let probe = probe_jpeg(&embedded.data).unwrap();
    assert_eq!((probe.dpi, probe.icc), ((144.0, 72.0), Some(profile)));
    // The picture is the same, sample for sample: its compressed data was copied, not encoded again.
    let shown = craft_image_codecs::decode(&embedded.data).unwrap();
    assert_eq!((shown.width(), shown.height(), shown.as_u8()), (60, 20, source.as_u8()));
    let scan = |bytes: &[u8]| bytes[bytes.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap()..].to_vec();
    assert_eq!(scan(&embedded.data), scan(&photo[..photo.len() - b"Erika Mustermann's video".len()]));
}

/// A JPEG's ICC chunks can hold more than the profile: the profile says how long it is, and what
/// follows that end inside the last chunk is read by nothing. It stays out of both copies the
/// PDF has of the profile, the chunks in the embedded JPEG and the image's colour space, for a
/// photo embedded as stored and for one that is encoded again.
#[test]
fn bytes_behind_a_jpegs_icc_profile_stay_out_of_both_copies_in_the_pdf() {
    const MARKER: &[u8] = b"Erika Mustermann, Am Obermarkt 1, Freiberg";
    let profile = icc_profile(b"RGB ");
    let ridden = [&profile[..], MARKER].concat();
    let turned = {
        let plain = oriented_jpeg(craft_image_codecs::ChannelLayout::Rgb, 6, 144);
        let icc = jpeg_segment(0xE2, &[b"ICC_PROFILE\0\x01\x01".as_slice(), &ridden].concat());
        // oriented_jpeg: SOI, an 18-byte JFIF APP0, its Exif APP1 (the turn), the rest.
        let after_exif = 22 + usize::from(u16::from_be_bytes([plain[22], plain[23]]));
        [&plain[..after_exif], &icc, &plain[after_exif..]].concat()
    };
    assert!(matches!(crate::upright_image::upright(&turned).unwrap().0, std::borrow::Cow::Owned(_)), "the fixture is turned");
    for (what, photo) in [("as stored", private_jpeg(&ridden)), ("encoded again", turned)] {
        assert!(has(&photo, MARKER), "{what}: the fixture carries the marker");
        assert_eq!(probe_jpeg(&photo).unwrap().icc, Some(ridden.clone()), "{what}: inside the profile's chunk");
        let doc = reopen(&from_images(&[("photo.jpg".into(), photo)]).unwrap());
        let image = image_of(&doc, 0);
        let (_, _, colour_space, _) = icc_of(&doc, &image).unwrap();
        assert_eq!(colour_space, profile, "{what}: the colour space is the profile as long as it says it is");
        let embedded = &extract_images(&doc, &[0], 0).images[0];
        assert!(!has(&embedded.data, MARKER), "{what}: the marker is in the embedded JPEG");
        // The JPEG's stream is stored as it is, so a marker in it would show in the file.
        let saved = write_full(&doc, &SaveOptions::default()).unwrap();
        assert!(!has(&saved, MARKER), "{what}: the marker is in the PDF");
    }
    // As stored, the JPEG still carries the profile, now ending where it says.
    let doc = reopen(&from_images(&[("photo.jpg".into(), private_jpeg(&ridden))]).unwrap());
    assert_eq!(probe_jpeg(&extract_images(&doc, &[0], 0).images[0].data).unwrap().icc, Some(profile));
}

/// A turned photo is encoded again, and the encoder writes no profile: the page showed a
/// wide-gamut RGB or a press CMYK photo in device colours. EXIF and XMP still stay behind.
#[test]
fn a_turned_jpeg_keeps_its_colour_profile_and_leaves_its_metadata_behind() {
    use craft_image_codecs::ChannelLayout::{Cmyk, Rgb};
    for (layout, space, n, device) in [(Rgb, b"RGB ", 3, &b"DeviceRGB"[..]), (Cmyk, b"CMYK", 4, &b"DeviceCMYK"[..])] {
        let profile = icc_profile(space);
        let plain = oriented_jpeg(layout, 6, 144);
        // oriented_jpeg: SOI, an 18-byte JFIF APP0, its 30-byte Exif APP1 (the turn), the rest.
        let icc = jpeg_segment(0xE2, &[b"ICC_PROFILE\0\x01\x01".as_slice(), &profile].concat());
        let photo = [&plain[..50], &private_segments(), &icc, &plain[50..]].concat();
        // The fixture is read as intended: it is turned, tagged, and says who took it where.
        assert!(matches!(crate::upright_image::upright(&photo).unwrap().0, std::borrow::Cow::Owned(_)), "{device:?}");
        assert_eq!(probe_jpeg(&photo).unwrap().icc, Some(profile.clone()), "{device:?}");
        for private in PRIVATE {
            assert!(has(&photo, private), "{device:?}: {private:?}");
        }

        let doc = reopen(&from_images(&[("photo.jpg".into(), photo)]).unwrap());
        let image = image_of(&doc, 0);
        assert_eq!((image.int(b"Width"), image.int(b"Height")), (Some(20), Some(60)), "{device:?}: the pixels are turned");
        let (components, alternate, data, _) = icc_of(&doc, &image).unwrap_or_else(|| panic!("{device:?}: the profile is gone"));
        assert_eq!((components, alternate.as_slice()), (n, device));
        assert_eq!(data, profile, "{device:?}: the profile is the file's, byte for byte");
        let saved = write_full(&doc, &SaveOptions::default()).unwrap();
        for private in PRIVATE.iter().copied().chain([&b"Exif\0\0"[..], b"http://ns.adobe.com/xap/1.0/"]) {
            assert!(!has(&saved, private), "{device:?}: {private:?} is in the PDF");
        }
    }
}

/// Bytes between two segments belong to neither, and a decoder skips them: copied with the file
/// they would be in the PDF where no reader shows them. The picture is embedded without them.
#[test]
fn a_jpeg_with_bytes_between_its_segments_is_embedded_without_them() {
    let note = b"a note no reader shows";
    let plain = phone_jpeg(1, 144);
    // phone_jpeg: SOI, an 18-byte JFIF APP0, its 30-byte Exif APP1, then the encoder's segments.
    for at in [2, 20, 50] {
        let photo = [&plain[..at], note, &plain[at..]].concat();
        let doc = reopen(&from_images(&[("photo.jpg".into(), photo)]).unwrap());
        let saved = write_full(&doc, &SaveOptions::default()).unwrap();
        assert!(!has(&saved, note), "after byte {at}: the note is in the PDF");
        let image = image_of(&doc, 0);
        assert_eq!((image.int(b"Width"), image.int(b"Height")), (Some(60), Some(20)), "after byte {at}");
        // The size on the page is the file's: 60 x 20 px at 144 x 72 dpi are 30 x 20 pt.
        let m = media(&pages(&doc)[0]);
        assert!((m[2] - 30.0).abs() < 0.01 && (m[3] - 20.0).abs() < 0.01, "after byte {at}: {m:?}");
    }
}

#[test]
fn a_cmyk_jpeg_without_its_metadata_decodes_to_the_same_inks() {
    for (samples, transform) in [([255, 0, 0, 0], 0), ([179, 171, 1, 0], 2)] {
        let plain = flat_four_component_jpeg(samples, transform);
        // After Adobe's APP14, which says how the four components are stored.
        let photo = [&plain[..18], &private_segments(), &plain[18..]].concat();
        let doc = reopen(&from_images(&[("print.jpg".into(), photo.clone())]).unwrap());
        let image = image_of(&doc, 0);
        assert_eq!(image.name(b"ColorSpace"), Some(&b"DeviceCMYK"[..]));
        assert!(image.contains(b"Decode"), "Adobe's inversion is still declared");
        let saved = write_full(&doc, &SaveOptions::default()).unwrap();
        for private in PRIVATE {
            assert!(!has(&saved, private), "{private:?} is in the PDF");
        }
        // What is left is the file as it was before the metadata went in.
        assert!(has(&saved, &plain), "transform {transform}");
        let embedded = crate::jpeg_metadata::without_metadata(&photo).unwrap();
        assert_eq!(embedded, plain);
        let (before, after) = (craft_image_codecs::decode(&photo).unwrap(), craft_image_codecs::decode(&embedded).unwrap());
        assert_eq!((after.layout(), after.as_u8()), (craft_image_codecs::ChannelLayout::Cmyk, before.as_u8()));
    }
}

/// What a segment holds behind the bytes it is kept for, and what a segment under a marker no
/// decoder reads holds, stays out of the PDF: the picture is embedded without it, or encoded
/// again where the segment that decides its colours can't be checked.
#[test]
fn a_jpeg_segment_carries_nothing_past_what_it_is_kept_for() {
    const RIDER: &[u8] = b"Dear diary, nobody reads this";
    let plain = flat_four_component_jpeg([179, 171, 1, 0], 2);
    let inks = craft_image_codecs::decode(&plain).unwrap();
    // SOI, then Adobe's APP14: two bytes of marker, two of length, twelve of payload.
    let (adobe, rest) = (&plain[6..18], &plain[18..]);
    let with = |segments: &[Vec<u8>]| [&plain[..2], &segments.concat(), rest].concat();
    let chunk = |number: u8, count: u8| jpeg_segment(0xE2, &[&b"ICC_PROFILE\0"[..], &[number, count], RIDER].concat());
    let jfif = jpeg_segment(0xE0, &[&b"JFIF\0\x01\x02\x01\x01\x2c\x01\x2c\0\0"[..], RIDER].concat());
    let copied: [(&str, Vec<u8>); 5] = [
        ("behind Adobe's APP14", with(&[jpeg_segment(0xEE, &[adobe, RIDER].concat())])),
        ("behind a JFIF header", with(&[jfif, plain[2..18].to_vec()])),
        ("in an ICC chunk of no profile", with(&[plain[2..18].to_vec(), chunk(1, 2)])),
        ("under a reserved marker", with(&[plain[2..18].to_vec(), jpeg_segment(0xF0, RIDER)])),
        ("under a marker of another coding", with(&[jpeg_segment(0x51, RIDER), plain[2..18].to_vec()])),
    ];
    for (place, photo) in copied {
        assert!(has(&photo, RIDER));
        let doc = reopen(&from_images(&[("print.jpg".into(), photo.clone())]).unwrap());
        let image = image_of(&doc, 0);
        assert_eq!(image.name(b"ColorSpace"), Some(&b"DeviceCMYK"[..]), "{place}");
        assert!(image.contains(b"Decode"), "{place}: Adobe's inversion is still declared");
        let saved = write_full(&doc, &SaveOptions::default()).unwrap();
        assert!(!has(&saved, RIDER), "what was {place} is in the PDF");
        // The compressed picture is the file's own, and decodes to the same inks.
        let embedded = image_stream(&doc, 0).raw.to_vec();
        assert!(embedded.ends_with(rest), "{place}");
        let after = craft_image_codecs::decode(&embedded).unwrap();
        assert_eq!((after.layout(), after.as_u8()), (inks.layout(), inks.as_u8()), "{place}");
    }
    // An Adobe segment that can't be checked: the picture is encoded again or refused, and
    // what the segment held is in no PDF either way.
    let unchecked: [(&str, Vec<u8>); 2] = [
        ("an unknown transform", with(&[jpeg_segment(0xEE, &[&adobe[..11], &[9], RIDER].concat())])),
        ("a second Adobe segment", with(&[plain[2..18].to_vec(), jpeg_segment(0xEE, &[adobe, RIDER].concat())])),
    ];
    for (what, photo) in unchecked {
        assert_eq!(crate::jpeg_metadata::without_metadata(&photo).err(), Some(crate::jpeg_metadata::Unreadable), "{what}");
        if let Ok(doc) = from_images(&[("print.jpg".into(), photo)]) {
            let saved = write_full(&reopen(&doc), &SaveOptions::default()).unwrap();
            assert!(!has(&saved, RIDER), "{what}: what the segment held is in the PDF");
        }
    }
}

#[test]
fn a_jpeg_cut_off_anywhere_is_a_clean_image_or_an_error() {
    let photo = private_jpeg(&icc_profile(b"RGB "));
    for len in 0..photo.len() {
        let cut = &photo[..len];
        if let Ok(stripped) = crate::jpeg_metadata::without_metadata(cut) {
            assert!(stripped.len() <= cut.len());
        }
        // Cut off inside its headers it is refused, as before. Past them it is an image or an
        // error, and the image is only what was read to its end: nothing private, and nothing
        // that a second look would still leave out.
        let made = embed("cut.jpg", cut, 1);
        assert!(probe_jpeg(cut).is_ok() || made.is_err(), "{len} bytes");
        if let Ok(images) = made {
            let data = &images[0].data;
            for private in PRIVATE {
                assert!(!has(data, private), "{private:?} after {len} bytes");
            }
            assert!(matches!(crate::jpeg_metadata::without_metadata(data), Ok(std::borrow::Cow::Borrowed(_))), "{len} bytes");
        }
    }
    // Lengths that lie: under two, and past the end of the file.
    for lie in [[0, 0], [0, 1], [0xFF, 0xFF]] {
        let mut lying = photo.clone();
        lying[22..24].copy_from_slice(&lie);
        assert!(crate::jpeg_metadata::without_metadata(&lying).is_err(), "{lie:?}");
        assert!(embed("lying.jpg", &lying, 1).is_err(), "{lie:?}");
    }
}

/// A file that can't be read to its end is embedded as its pixels alone, and the decoder warns
/// of every such file that its data ends early, since no end marker stands where one belongs.
/// That warning used to be waived for all of them, so a picture really cut short, with a broken
/// segment after what was left of it, was encoded again with the rows the decoder made up and
/// read as whole in the PDF. Only a picture whose scan is all there is kept, whatever the
/// decoder warns of.
#[test]
fn a_picture_cut_short_before_a_broken_segment_is_refused() {
    const DIARY: &[u8] = b"Dear diary, nobody reads this";
    // Noise, so that the scan is long and every part of it carries picture.
    let mut seed = 0x2545_F491u32;
    let noise: Vec<u8> = (0..96 * 96 * 3)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        })
        .collect();
    let image = craft_image_codecs::Image::from_u8(96, 96, craft_image_codecs::ChannelLayout::Rgb, noise).unwrap();
    let whole = craft_image_codecs::encode(&image, craft_image_codecs::Format::Jpeg, &craft_image_codecs::EncodeOptions::default()).unwrap();
    let scan = whole.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
    let data = scan + 2 + usize::from(u16::from_be_bytes([whole[scan + 2], whole[scan + 3]]));
    let end = whole.len() - 2;
    assert!(end - data > 4096, "a scan of {} bytes", end - data);
    for broken in [[0xFF, 0xF0, 0x40, 0], [0xFF, 0xF0, 0, 1]] {
        let tail = [&broken[..], DIARY, &[0xFF, 0xD9]].concat();
        // All of the scan, then the broken segment: the picture is there, and is embedded.
        let photo = [&whole[..end], &tail[..]].concat();
        assert_eq!(crate::jpeg_metadata::without_metadata(&photo).err(), Some(crate::jpeg_metadata::Unreadable));
        let doc = reopen(&from_images(&[("photo.jpg".into(), photo)]).unwrap());
        assert!(!has(&write_full(&doc, &SaveOptions::default()).unwrap(), DIARY));
        // Half, a tenth or all but a few bytes of it, then the same segment: refused, and said why.
        for kept in [(end - data) / 2, (end - data) / 10, end - data - 64] {
            let photo = [&whole[..data + kept], &tail[..]].concat();
            assert_eq!(crate::jpeg_metadata::without_metadata(&photo).err(), Some(crate::jpeg_metadata::Unreadable));
            // The decoder fills in the rest. It says so where the segment hides the end marker,
            // and not where it skips the segment and finds the marker.
            let cut = craft_image_codecs::decode(&photo).unwrap();
            assert_eq!(crate::cut_off(&cut), broken[2] != 0, "{broken:?}");
            let refused = from_images(&[("photo.jpg".into(), photo)]).err().map(|e| e.to_string());
            assert_eq!(refused, Some(format!("photo.jpg: {INCOMPLETE}")), "{kept} of {} bytes, before {broken:?}", end - data);
        }
    }
}

#[test]
fn what_follows_a_broken_segment_does_not_reach_the_pdf() {
    const DIARY: &[u8] = b"Dear diary, nobody reads this";
    let profile = icc_profile(b"RGB ");
    let whole = private_jpeg(&profile);
    let whole = &whole[..whole.len() - b"Erika Mustermann's video".len()];
    let source = craft_image_codecs::decode(whole).unwrap();
    // After the picture's data, where its end should be: a segment whose length runs past the
    // end of the file or is under two. Nobody can say what the bytes after
    // it are.
    for broken in [[0xFF, 0xF0, 0x40, 0], [0xFF, 0xC8, 0xFF, 0xFF], [0xFF, 0xF0, 0, 1]] {
        let photo = [&whole[..whole.len() - 2], &broken, DIARY, &[0xFF, 0xD9]].concat();
        assert!(probe_jpeg(&photo).is_ok());
        assert_eq!(crate::jpeg_metadata::without_metadata(&photo).err(), Some(crate::jpeg_metadata::Unreadable));
        // The picture decodes, so it is embedded: its pixels alone, encoded again.
        let doc = reopen(&from_images(&[("photo.jpg".into(), photo.clone())]).unwrap());
        let saved = write_full(&doc, &SaveOptions::default()).unwrap();
        assert!(!has(&saved, DIARY), "the bytes after {broken:?} are in the PDF");
        for private in PRIVATE {
            assert!(!has(&saved, private), "{private:?} is in the PDF");
        }
        // It is the same picture, at the size its resolution gives it and in its own colours.
        let m = media(&pages(&doc)[0]);
        assert!((m[2] - 30.0).abs() < 0.01 && (m[3] - 20.0).abs() < 0.01, "{m:?}");
        let (n, _, data, _) = icc_of(&doc, &image_of(&doc, 0)).unwrap();
        assert_eq!((n, data), (3, profile.clone()));
        let embedded = &extract_images(&doc, &[0], 0).images[0];
        let shown = craft_image_codecs::decode(&embedded.data).unwrap();
        assert_eq!((shown.width(), shown.height()), (60, 20));
        let off = shown.as_u8().unwrap().iter().zip(source.as_u8().unwrap()).map(|(a, b)| a.abs_diff(*b)).max();
        assert!(off.is_some_and(|off| off <= 2), "{off:?}");
    }
    // A table with a length under two is one the decoder gives up on: the file is refused, and
    // nothing of it is embedded. Before the picture's data the headers don't even read.
    let photo = [&whole[..whole.len() - 2], &[0xFF, 0xDB, 0, 1], DIARY, &[0xFF, 0xD9]].concat();
    assert!(probe_jpeg(&photo).is_ok());
    let refused = from_images(&[("photo.jpg".into(), photo)]).err().map(|e| e.to_string());
    assert_eq!(refused.as_deref(), Some("photo.jpg: the JPEG is damaged: its data can't be read to the end and the picture doesn't decode"));
    let scan = whole.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
    let photo = [&whole[..scan], &[0xFF, 0xDB, 0, 1], DIARY, &whole[scan..]].concat();
    assert!(from_images(&[("photo.jpg".into(), photo)]).is_err());
}

/// A CMYK JPEG has to be decoded to come out in the page's colours, and what decoding it takes
/// goes by its own header: the frame was made room for before its size was compared with the
/// dictionary's, which is what had been paid for. It is compared first now, and the decoder is
/// held to the size that was checked. Not decoded, it is left out with the reason: written as
/// it is, it would show as a negative.
#[test]
fn a_cmyk_jpeg_larger_than_its_dictionary_says_isnt_decoded() {
    use pdfcraft_cos::{Document, ImageBudget};
    let jpeg = flat_four_component_jpeg([255, 0, 0, 0], 0);
    let image = |side: i64| {
        let mut d = image_dict(side, side, "DeviceCMYK", 8);
        d.set(b"Filter".to_vec(), Object::name("DCTDecode"));
        Stream::from_raw(d, jpeg.clone())
    };
    let decodes = |doc: &Document, image: pdfcraft_cos::ObjRef| {
        crate::extract::JPEGS_DECODED.with(|n| n.set(0));
        let file = crate::extract::image_file_within(doc, image, &mut ImageBudget::with_work(u64::MAX)).map(|f| f.0);
        (crate::extract::JPEGS_DECODED.with(std::cell::Cell::get), file)
    };
    let mut doc = Document::new_empty();
    let (honest, lying) = (doc.add(Object::Stream(image(8))), doc.add(Object::Stream(image(1))));
    assert_eq!(decodes(&doc, honest), (1, Ok("png")));
    let (decoded, file) = decodes(&doc, lying);
    assert_eq!(decoded, 0, "not decoded");
    assert!(file.is_err(), "left out, not written as a negative: {file:?}");
    // The decoder refuses a frame of another size than the one it is given the room for, and
    // has the room for one of that size, whatever its components are sampled at.
    assert!(matches!(craft_jpeg::decode(&jpeg, &crate::extract::jpeg_limits(1, 1, 4), Some(0)), Err(craft_jpeg::Error::LimitExceeded(_))));
    assert!(craft_jpeg::decode(&jpeg, &crate::extract::jpeg_limits(8, 8, 4), Some(0)).is_ok());
    let photo = phone_jpeg(1, 72);
    assert!(craft_jpeg::decode(&photo, &crate::extract::jpeg_limits(60, 20, 3), None).is_ok());
    assert!(craft_jpeg::decode(&photo, &crate::extract::jpeg_limits(20, 20, 3), None).is_err());
}

/// A three-component JPEG that has to be decoded (here for its soft mask) was decoded without
/// its Adobe segment being read, so samples stored as RGB (transform 0) came out converted from
/// YCbCr, in other colours than the page shows. It is decoded as the page renderer decodes it:
/// the segment decides, then the filter's `/ColorTransform`, then the default, except that
/// `/ColorTransform 0` leaves samples the segment calls YCbCr as they are, and that four
/// components are not read by `/ColorTransform`.
#[test]
fn a_decoded_jpeg_is_read_in_the_colours_its_transform_says() {
    // Stored as they are these samples are a red; read as YCbCr they are a green.
    let stored = [200, 50, 50];
    let as_stored = |p: &[u8]| p[0].abs_diff(200) <= 2 && p[1].abs_diff(50) <= 2 && p[2].abs_diff(50) <= 2;
    let converted = |p: &[u8]| p[0].abs_diff(91) <= 3 && p[1] >= 250 && p[2].abs_diff(62) <= 3;
    let parms = |transform: i64| Object::Dict([(b"ColorTransform".to_vec(), Object::Int(transform))].into_iter().collect());
    #[derive(Clone, Copy, Debug)]
    enum Given {
        Direct,
        ByReference,
        /// Behind a Flate filter, in the array of both filters' parameters.
        InAChain,
    }
    for (what, adobe, entry, given, shown) in [
        ("an Adobe segment saying none", Some(0), None, Given::Direct, true),
        ("an Adobe segment saying YCbCr", Some(1), None, Given::Direct, false),
        ("nothing: the default", None, None, Given::Direct, false),
        ("/ColorTransform 0", None, Some(0), Given::Direct, true),
        ("/ColorTransform 0 by reference", None, Some(0), Given::ByReference, true),
        ("/ColorTransform 0 behind another filter", None, Some(0), Given::InAChain, true),
        ("/ColorTransform 1", None, Some(1), Given::Direct, false),
        ("nothing, behind another filter", None, None, Given::InAChain, false),
        // The segment is what counts where both are given, for none.
        ("an Adobe segment saying none and /ColorTransform 1", Some(0), Some(1), Given::Direct, true),
        // Not where `/ColorTransform 0` is given too: the page renderer leaves the samples as
        // they are, and so does the export.
        ("an Adobe segment saying YCbCr and /ColorTransform 0", Some(1), Some(0), Given::Direct, true),
    ] {
        let jpeg = flat_jpeg(&stored, adobe);
        let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
        with_image(&mut doc, |doc| {
            let mut d = image_dict(8, 8, "DeviceRGB", 8);
            let m = doc.add(Object::Stream(Stream::from_raw(image_dict(8, 8, "DeviceGray", 8), vec![255; 64])));
            d.set(b"SMask".to_vec(), Object::Ref(m));
            let entry = entry.map(parms);
            match given {
                Given::Direct | Given::ByReference => {
                    d.set(b"Filter".to_vec(), Object::name("DCTDecode"));
                    if let Some(entry) = entry {
                        let entry = if matches!(given, Given::ByReference) { Object::Ref(doc.add(entry)) } else { entry };
                        d.set(b"DecodeParms".to_vec(), entry);
                    }
                    Stream::from_raw(d, jpeg.clone())
                }
                Given::InAChain => {
                    d.set(b"Filter".to_vec(), Object::Array(vec![Object::name("FlateDecode"), Object::name("DCTDecode")]));
                    if let Some(entry) = entry {
                        d.set(b"DecodeParms".to_vec(), Object::Array(vec![Object::Null, entry]));
                    }
                    Stream::from_raw(d, pdfcraft_filters::encode_flate(&jpeg))
                }
            }
        });
        let (ext, rgba) = exported_rgba(&doc);
        assert_eq!(ext, "png", "{what}");
        let right = |p: &[u8; 4]| if shown { as_stored(p) } else { converted(p) };
        assert!(rgba.as_chunks::<4>().0.iter().all(right), "{what}: {:?}", &rgba[..4]);
    }
    // Four components without an Adobe segment: the page renderer doesn't read `/ColorTransform`
    // for them, so `/ColorTransform 1` leaves the inks as stored, not YCCK (which is cyan here).
    let jpeg = flat_jpeg(&[179, 171, 1, 0], None);
    let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
    with_image(&mut doc, |_| {
        let mut d = image_dict(8, 8, "DeviceCMYK", 8);
        d.set(b"Filter".to_vec(), Object::name("DCTDecode"));
        d.set(b"DecodeParms".to_vec(), parms(1));
        Stream::from_raw(d, jpeg.clone())
    });
    let (_, rgba) = exported_rgba(&doc);
    assert!(
        rgba.as_chunks::<4>().0.iter().all(|p| p[0].abs_diff(76) <= 3 && p[1].abs_diff(84) <= 3 && p[2] >= 250),
        "CMYK as stored despite /ColorTransform 1: {:?}",
        &rgba[..4]
    );
}

/// A JPEG is written as is only where a decoder reading the file by itself shows what the page
/// shows. One the PDF reads otherwise (its `/ColorTransform` against what the file says or
/// leaves to the default, its `/Decode`) is decoded the way the page reads it and written as a
/// PNG: as is, a red stored untransformed under `/ColorTransform 0` came out green.
#[test]
fn a_jpeg_is_written_as_is_only_when_a_decoder_reads_it_as_the_page_does() {
    let red = [200u8, 50, 50];
    let parms = |transform: i64| Object::Dict([(b"ColorTransform".to_vec(), Object::Int(transform))].into_iter().collect());
    let near = |p: &[u8], want: [u8; 3]| p.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 3);
    let real = |n: f64| Object::Real(n);
    let ints = |v: &[i64]| Object::Array(v.iter().map(|&i| Object::Int(i)).collect());
    // (what, samples, Adobe segment, colour space, /ColorTransform, behind Flate, /Decode, written as is, colour shown)
    #[allow(clippy::type_complexity)]
    let cases: Vec<(&str, Vec<u8>, Option<u8>, &str, Option<i64>, bool, Option<Object>, bool, [u8; 3])> = vec![
        ("RGB, nothing said", red.to_vec(), None, "DeviceRGB", None, false, None, true, [91, 255, 62]),
        ("RGB, /ColorTransform 0", red.to_vec(), None, "DeviceRGB", Some(0), false, None, false, red),
        ("RGB, /ColorTransform 0 behind Flate", red.to_vec(), None, "DeviceRGB", Some(0), true, None, false, red),
        ("RGB, /ColorTransform 1", red.to_vec(), None, "DeviceRGB", Some(1), false, None, true, [91, 255, 62]),
        ("RGB, Adobe none", red.to_vec(), Some(0), "DeviceRGB", None, false, None, false, red),
        ("RGB, Adobe none and /ColorTransform 1", red.to_vec(), Some(0), "DeviceRGB", Some(1), false, None, false, red),
        ("RGB, Adobe YCbCr and /ColorTransform 0", red.to_vec(), Some(1), "DeviceRGB", Some(0), false, None, false, red),
        ("RGB, default /Decode", red.to_vec(), None, "DeviceRGB", None, false, Some(ints(&[0, 1, 0, 1, 0, 1])), true, [91, 255, 62]),
        ("RGB, inverting /Decode", red.to_vec(), Some(0), "DeviceRGB", None, false, Some(ints(&[1, 0, 1, 0, 1, 0])), false, [55, 205, 205]),
        (
            "RGB, /Decode halving red",
            red.to_vec(),
            Some(0),
            "DeviceRGB",
            None,
            false,
            Some(Object::Array(vec![real(0.0), real(0.5), real(0.0), real(1.0), real(0.0), real(1.0)])),
            false,
            [100, 50, 50],
        ),
        ("grey, inverting /Decode", vec![200], None, "DeviceGray", None, false, Some(ints(&[1, 0])), false, [55, 55, 55]),
        ("grey, /ColorTransform 0", vec![200], None, "DeviceGray", Some(0), false, None, true, [200, 200, 200]),
    ];
    for (what, samples, adobe, space, entry, chained, decode, as_is, shown) in cases {
        let jpeg = flat_jpeg(&samples, adobe);
        let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
        with_image(&mut doc, |_| {
            let mut d = image_dict(8, 8, space, 8);
            if let Some(decode) = decode.clone() {
                d.set(b"Decode".to_vec(), decode);
            }
            if chained {
                d.set(b"Filter".to_vec(), Object::Array(vec![Object::name("FlateDecode"), Object::name("DCTDecode")]));
                if let Some(entry) = entry {
                    d.set(b"DecodeParms".to_vec(), Object::Array(vec![Object::Null, parms(entry)]));
                }
                Stream::from_raw(d, pdfcraft_filters::encode_flate(&jpeg))
            } else {
                d.set(b"Filter".to_vec(), Object::name("DCTDecode"));
                if let Some(entry) = entry {
                    d.set(b"DecodeParms".to_vec(), parms(entry));
                }
                Stream::from_raw(d, jpeg.clone())
            }
        });
        let doc = reopen(&doc);
        let out = extract_images(&doc, &[0], 0);
        assert!(out.skipped.is_empty(), "{what}: {:?}", out.skipped);
        let image = &out.images[0];
        assert_eq!(image.extension == "jpg", as_is, "{what}");
        if as_is {
            // What a decoder shows of the file is what the JPEG itself says.
            assert_eq!(image.data, jpeg, "{what}");
        } else {
            let rgba = craft_image_codecs::decode(&image.data).unwrap().to_rgba8();
            assert!(rgba.as_chunks::<4>().0.iter().all(|p| near(p, shown)), "{what}: {:?}", &rgba[..4]);
        }
        // Save image as writes the same file.
        let page = pdfcraft_model::pages(&doc)[0].clone();
        let res = doc.resolve(page.dict.get(b"Resources").unwrap()).as_dict().cloned().unwrap();
        let xo = doc.resolve(res.get(b"XObject").unwrap()).as_dict().cloned().unwrap();
        let r = xo.iter().next().map(|(_, v)| v.as_ref().unwrap()).unwrap();
        assert_eq!(image_file(&doc, r).unwrap(), (image.extension, image.data.clone()), "{what}");
    }
}

/// A JPEG that can't be decoded the way the page reads it (too large to decode, or not the size
/// its dictionary says) is left out with the reason where a file of it would show other colours
/// than the page, and written as is, as before, where it would show the same.
#[test]
fn a_jpeg_that_cant_be_read_as_the_page_does_is_left_out_not_miscoloured() {
    let parms = Object::Dict([(b"ColorTransform".to_vec(), Object::Int(0))].into_iter().collect());
    for (what, w, transform) in [
        ("too large, /ColorTransform 0", 20_000, true),
        ("too large", 20_000, false),
        ("not its size, /ColorTransform 0", 4, true),
        ("not its size", 4, false),
    ] {
        let jpeg = flat_jpeg(&[200, 50, 50], None);
        let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
        with_image(&mut doc, |_| {
            let mut d = image_dict(w, w, "DeviceRGB", 8);
            d.set(b"Filter".to_vec(), Object::name("DCTDecode"));
            if transform {
                d.set(b"DecodeParms".to_vec(), parms.clone());
            }
            Stream::from_raw(d, jpeg.clone())
        });
        let out = extract_images(&doc, &[0], 0);
        if transform {
            assert!(out.images.is_empty() && out.skipped.len() == 1, "{what}: {:?}", out.skipped);
        } else {
            assert_eq!((out.images.len(), out.images.first().map(|i| &i.data)), (1, Some(&jpeg)), "{what}");
        }
    }
}

/// A JPEG that can't be decoded (too large to, or not the size its dictionary says) is written
/// as is only when it has no transparency: with a soft mask, a stencil mask or a colour key, the
/// file would show what the mask hides, so it is left out with the reason instead. Behind
/// another filter too, where the JPEG is unwrapped first. (Not compared with the rendered page:
/// the renderer makes room for the dictionary's size, gigabytes for these.)
#[test]
fn a_masked_jpeg_that_cant_be_decoded_is_left_out_not_written_opaque() {
    for side in [20_000, 4] {
        for wrapped in [false, true] {
            for mask in ["none", "soft mask", "stencil mask", "colour key"] {
                let what = format!("{side} × {side}, wrapped {wrapped}, {mask}");
                let jpeg = flat_jpeg(&[200, 50, 50], None);
                let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
                with_image(&mut doc, |doc| {
                    let mut d = image_dict(side, side, "DeviceRGB", 8);
                    match mask {
                        "soft mask" => {
                            let m = doc.add(Object::Stream(Stream::from_raw(image_dict(8, 8, "DeviceGray", 8), vec![0; 64])));
                            d.set(b"SMask".to_vec(), Object::Ref(m));
                        }
                        "stencil mask" => {
                            let mut md = image_dict(8, 8, "DeviceGray", 1);
                            md.remove(b"ColorSpace");
                            md.set(b"ImageMask".to_vec(), Object::Bool(true));
                            let m = doc.add(Object::Stream(Stream::from_raw(md, vec![0xFF; 8])));
                            d.set(b"Mask".to_vec(), Object::Ref(m));
                        }
                        "colour key" => d.set(b"Mask".to_vec(), Object::Array([190, 210, 40, 60, 40, 60].map(Object::Int).to_vec())),
                        _ => {}
                    }
                    if wrapped {
                        d.set(b"Filter".to_vec(), Object::Array(vec![Object::name("FlateDecode"), Object::name("DCTDecode")]));
                        Stream::from_raw(d, pdfcraft_filters::encode_flate(&jpeg))
                    } else {
                        d.set(b"Filter".to_vec(), Object::name("DCTDecode"));
                        Stream::from_raw(d, jpeg.clone())
                    }
                });
                let doc = reopen(&doc);
                let out = extract_images(&doc, &[0], 0);
                if mask == "none" {
                    assert_eq!((out.images.len(), out.images.first().map(|i| &i.data)), (1, Some(&jpeg)), "{what}: written as is");
                } else {
                    assert!(
                        out.images.is_empty() && out.skipped.len() == 1,
                        "{what}: {:?}",
                        out.images.iter().map(|i| i.extension).collect::<Vec<_>>()
                    );
                }
            }
        }
    }
}

/// A soft mask that is a JPEG behind another filter is read, as the image itself is: it was
/// left out, and the image exported without its transparency.
#[test]
fn a_flate_wrapped_jpeg_soft_mask_is_kept() {
    let mask = flat_jpeg(&[0], None);
    let mut doc = from_images(&[("flat.png".into(), png_bytes(false))]).unwrap();
    with_image(&mut doc, |doc| {
        let mut m = image_dict(8, 8, "DeviceGray", 8);
        m.set(b"Filter".to_vec(), Object::Array(vec![Object::name("FlateDecode"), Object::name("DCTDecode")]));
        let m = doc.add(Object::Stream(Stream::from_raw(m, pdfcraft_filters::encode_flate(&mask))));
        let mut d = image_dict(8, 8, "DeviceRGB", 8);
        d.set(b"Filter".to_vec(), Object::name("DCTDecode"));
        d.set(b"SMask".to_vec(), Object::Ref(m));
        Stream::from_raw(d, flat_jpeg(&[200, 50, 50], Some(0)))
    });
    let doc = reopen(&doc);
    let (ext, rgba) = exported_rgba(&doc);
    assert_eq!(ext, "png");
    assert!(alphas(&rgba).iter().all(|&a| a <= 3), "{:?}", alphas(&rgba));
}

/// An RLE8 BMP of `side` × `side` pixels that has only its header, `data` bytes nobody reads and
/// the end of the picture: everything it is is in its header.
fn sparse_bmp(side: i32, data: usize) -> Vec<u8> {
    let offset = 14 + 40 + 4;
    let mut bmp = b"BM".to_vec();
    bmp.extend_from_slice(&u32::try_from(offset + data + 2).unwrap().to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&u32::try_from(offset).unwrap().to_le_bytes());
    bmp.extend_from_slice(&40u32.to_le_bytes());
    bmp.extend_from_slice(&side.to_le_bytes());
    bmp.extend_from_slice(&side.to_le_bytes());
    bmp.extend_from_slice(&1u16.to_le_bytes());
    bmp.extend_from_slice(&8u16.to_le_bytes());
    for field in [1u32, 0, 2835, 2835, 1, 0] {
        bmp.extend_from_slice(&field.to_le_bytes());
    }
    bmp.extend_from_slice(&[10, 20, 30, 0]); // the palette's one colour
    bmp.extend_from_slice(&[0, 1]); // end of the picture
    bmp.resize(bmp.len() + data, 0);
    bmp
}

/// A BMP's header alone says how large it is, and the decoder makes room for all of it. More than
/// 512 MiB is refused before that, as it was by the decoder before this one; with the decoder's
/// own limit a file of 64 KB got gigabytes.
#[test]
fn a_bmp_that_decodes_to_more_than_512_mib_is_refused() {
    let (over, under) = (sparse_bmp(13_400, 1 << 16), sparse_bmp(300, 0));
    const { assert!(13_400 * 13_400 * 3 > MAX_DECODED_SMALL) };
    match embed("over.bmp", &over, 1) {
        Err(CreateError::Image(_, why)) => assert!(why.contains("too large"), "{why}"),
        Err(other) => panic!("{other:?}"),
        Ok(pages) => panic!("decoded {} bytes", pages[0].data.len()),
    }
    assert_eq!(embed("under.bmp", &under, 1).unwrap()[0].px, (300, 300));
}

/// What is made of decoded pixels is at most as large as they are: one byte for a gray pixel,
/// three for a coloured one, and one more for its opacity.
#[test]
fn an_image_takes_no_more_than_its_decoded_pixels() {
    let image = |made: Option<Embedded>| made.map(|e| (e.data, e.smask.map(|(_, alpha)| alpha))).unwrap();
    assert_eq!(image(coloured_image::<3>(&[1, 2, 3, 4, 4, 4], (2, 1), (72.0, 72.0))), (vec![1, 2, 3, 4, 4, 4], None));
    assert_eq!(image(coloured_image::<3>(&[7, 7, 7, 4, 4, 4], (2, 1), (72.0, 72.0))), (vec![7, 4], None));
    assert_eq!(image(coloured_image::<4>(&[1, 2, 3, 255, 4, 4, 4, 9], (2, 1), (72.0, 72.0))), (vec![1, 2, 3, 4, 4, 4], Some(vec![255, 9])));
    assert_eq!(image(coloured_image::<4>(&[5, 5, 5, 255], (1, 1), (72.0, 72.0))), (vec![5], None));
    assert_eq!(image(coloured_image::<2>(&[5, 255, 6, 0], (2, 1), (72.0, 72.0))), (vec![5, 6], Some(vec![255, 0])));
}

/// A PNG's colour profile and text may inflate to 64 MiB, as with the decoder before this one,
/// not to the gigabytes its pixels may take. A profile past that is left out, as one that can't
/// be read is; the picture is kept.
#[test]
fn a_png_profile_or_text_that_inflates_past_its_limit_is_left_out() {
    let chunk = |kind: &[u8; 4], data: &[u8]| {
        let body = [&kind[..], data].concat();
        [&u32::try_from(data.len()).unwrap().to_be_bytes()[..], &body, &png_crc32(&body).to_be_bytes()].concat()
    };
    let img = craft_image_codecs::Image::from_u8(2, 1, craft_image_codecs::ChannelLayout::Rgb, vec![1, 2, 3, 4, 5, 6]).unwrap();
    let plain = craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &craft_image_codecs::EncodeOptions::default()).unwrap();
    // After the signature and the header.
    let with = |extra: &[u8]| [&plain[..33], extra, &plain[33..]].concat();
    let zeros = |mib: usize| pdfcraft_filters::encode_flate(&vec![0u8; mib << 20]);
    let profile = |mib: usize| chunk(b"iCCP", &[b"p\0\0".as_slice(), &zeros(mib)].concat());
    let icc = |png: &[u8]| {
        let page = embed("a.png", png, 1).unwrap().remove(0);
        assert_eq!(page.data, [1, 2, 3, 4, 5, 6], "the picture is kept");
        page.icc.map(|icc| icc.len())
    };
    assert_eq!(icc(&with(&profile(2))), Some(2 << 20), "a large profile is the picture's");
    assert_eq!(icc(&with(&profile(70))), None, "one past the limit is not read");
    let text = chunk(b"zTXt", &[b"words\0\0".as_slice(), &zeros(70)].concat());
    assert!(matches!(png_metadata_bounded(&with(&text)), Some(std::borrow::Cow::Owned(kept)) if kept == plain));
    let small = chunk(b"tEXt", b"words\0a few");
    assert!(matches!(png_metadata_bounded(&with(&small)), Some(std::borrow::Cow::Borrowed(_))));
    assert_eq!(icc(&with(&[text, small].concat())), None);
}
