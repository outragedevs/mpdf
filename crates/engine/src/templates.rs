//! Office template pictures: a cover sheet put behind a page, and stamp pictures (a signature with
//! or without an office stamp) put under a page's text. They are compiled in from the private build
//! input `PDFCRAFT_TEMPLATES_DIR` (`pdfcraft_templates`); a build without it has none. Shared by the
//! template buttons and their automation tools.

use std::path::Path;
use std::sync::Arc;

use crate::signature_image::{SignatureImageError, clear_white, decode_source};
use crate::{Background, Edit, MarkFile};

/// The stamp's longer side as a share of the page width.
const STAMP_SHARE: f64 = 0.35;
/// The stamp's centre as shares of the page width and height: a little right of the middle.
const STAMP_CENTRE: [f64; 2] = [0.58, 0.5];
/// Near-white paper made transparent in a stamp picture without transparency: fully from this
/// level of its darkest channel, with a soft edge of [`FEATHER`] levels below it (as Fill & Sign
/// cleans a signature photo).
const WHITE_CUTOFF: u8 = 245;
const FEATHER: u8 = 35;

/// Why a template could not be used.
#[derive(Debug, thiserror::Error)]
pub enum TemplateError {
    #[error("this build has no cover sheet (it is compiled in from PDFCRAFT_TEMPLATES_DIR)")]
    NoCover,
    #[error("this build has no stamp pictures (they are compiled in from PDFCRAFT_TEMPLATES_DIR)")]
    NoStamps,
    #[error("there is no stamp named {0:?} (see stamp_picture_list)")]
    NotFound(String),
    #[error("{0}: {1}")]
    Picture(String, SignatureImageError),
}

/// Backing bytes for a [`TemplatePicture`]: either a static slice compiled into `.rdata` (shared
/// across OS processes with zero private heap at startup) or an owned buffer (tests/runtime).
#[derive(Clone, Debug, PartialEq)]
pub enum TemplateBytes {
    Static(&'static [u8]),
    Owned(Arc<Vec<u8>>),
}

impl TemplateBytes {
    pub fn as_slice(&self) -> &[u8] {
        match self {
            Self::Static(s) => s,
            Self::Owned(v) => v.as_slice(),
        }
    }

    pub fn to_arc(&self) -> Arc<Vec<u8>> {
        match self {
            Self::Static(s) => Arc::new(s.to_vec()),
            Self::Owned(v) => Arc::clone(v),
        }
    }
}

/// One template picture: the name shown for it and its file.
#[derive(Clone, Debug, PartialEq)]
pub struct TemplatePicture {
    /// The name shown: a stamp's file name without its extension.
    pub name: String,
    /// The file name, kept as the picture's name in the document.
    pub file: String,
    pub bytes: TemplateBytes,
}

impl TemplatePicture {
    pub fn new(name: &str, file: &str, bytes: Vec<u8>) -> Self {
        Self { name: name.to_string(), file: file.to_string(), bytes: TemplateBytes::Owned(Arc::new(bytes)) }
    }

    pub fn from_static(name: &str, file: &str, bytes: &'static [u8]) -> Self {
        Self { name: name.to_string(), file: file.to_string(), bytes: TemplateBytes::Static(bytes) }
    }
}

/// The template pictures a build has: a cover sheet, and stamps in the order the list shows them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Templates {
    pub cover: Option<TemplatePicture>,
    pub stamps: Vec<TemplatePicture>,
}

impl Templates {
    /// The pictures compiled into this build (none without `PDFCRAFT_TEMPLATES_DIR`).
    pub fn embedded() -> Self {
        let borrow = |t: &pdfcraft_templates::Template| TemplatePicture::from_static(t.name, t.file, t.bytes);
        Self { cover: pdfcraft_templates::COVER.as_ref().map(borrow), stamps: pdfcraft_templates::STAMPS.iter().map(borrow).collect() }
    }

    /// The names of the stamps, in list order.
    pub fn stamp_names(&self) -> Vec<&str> {
        self.stamps.iter().map(|s| s.name.as_str()).collect()
    }

    /// Put the cover sheet behind the content of `page`, stretched to the whole page, replacing
    /// a background the page already has (a second click replaces, never stacks).
    pub fn cover_edit(&self, page: usize) -> Result<Edit, TemplateError> {
        let cover = self.cover.as_ref().ok_or(TemplateError::NoCover)?;
        Ok(Edit::AddBackground {
            pages: vec![page],
            settings: Background { color: [1.0; 3], opacity: 1.0, scale: 1.0, replace_backdrop: true, stretch: true, source: None },
            replace: true,
            file: Some(MarkFile { name: cover.file.clone(), bytes: cover.bytes.to_arc(), page: 0 }),
        })
    }

    /// The stamp named `name`, prepared to place ([`StampPicture::prepare`]).
    pub fn stamp(&self, name: &str) -> Result<StampPicture, TemplateError> {
        if self.stamps.is_empty() {
            return Err(TemplateError::NoStamps);
        }
        let found = self.stamps.iter().find(|s| s.name == name).ok_or_else(|| TemplateError::NotFound(name.to_string()))?;
        StampPicture::prepare(&found.file, found.bytes.as_slice())
    }
}

/// A stamp picture ready to place: a PNG with transparency, upright, decoded within the limits
/// image signatures are decoded within (and scaled down as they are).
#[derive(Clone, Debug, PartialEq)]
pub struct StampPicture {
    /// The picture's file name in the document.
    pub name: String,
    pub png: Arc<Vec<u8>>,
    /// Width and height in pixels.
    pub size: [usize; 2],
}

impl StampPicture {
    /// Prepare the picture file `bytes` named `name`. A picture with no transparency at all (a
    /// scan on white paper) gets its near-white background made transparent, with soft edges; one
    /// that already has transparency is used as it is.
    pub fn prepare(name: &str, bytes: &[u8]) -> Result<Self, TemplateError> {
        let picture = |e| TemplateError::Picture(name.to_string(), e);
        // Decoded as an image signature is (the limits the build input was checked against), but
        // the PNG written goes into the document, not into settings: it has no size cap of its own.
        let mut rgba = decode_source(bytes).map_err(picture)?.into_rgba8();
        if rgba.pixels().all(|px| px[3] == u8::MAX) {
            clear_white(&mut rgba, WHITE_CUTOFF, FEATHER);
        }
        let (w, h) = rgba.dimensions();
        let encoded = craft_image_codecs::Image::from_u8(w, h, craft_image_codecs::ChannelLayout::Rgba, rgba.into_raw())
            .and_then(|img| craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &craft_image_codecs::EncodeOptions::default()))
            .map_err(|e| picture(SignatureImageError::Decode(e.to_string())))?;
        let png_name = Path::new(name).with_extension("png");
        let name = png_name.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        Ok(Self { name, png: Arc::new(encoded), size: [w as usize, h as usize] })
    }

    /// Put the picture under the text of `page`, whose displayed size is `page_size` points, at
    /// [`stamp_rect`].
    pub fn edit(&self, page: usize, page_size: (f64, f64)) -> Edit {
        Edit::AddImage { page, rect: Some(stamp_rect(page_size, self.size)), name: self.name.clone(), bytes: self.png.clone(), behind: true }
    }
}

/// Where a stamp of `pixels` (width, height) goes on a page displayed `page` points wide and high,
/// as a display box (left, bottom, right, top; points from the bottom left): its longer side 35 %
/// of the page width, at most 90 % of either page side, its centre a little right of the middle.
pub fn stamp_rect(page: (f64, f64), pixels: [usize; 2]) -> [f64; 4] {
    let usable = |v: f64| if v.is_finite() && v > 0.0 { v } else { 1.0 };
    let (pw, ph) = (usable(page.0), usable(page.1));
    let (iw, ih) = (usable(pixels[0] as f64), usable(pixels[1] as f64));
    let k = (STAMP_SHARE * pw / iw.max(ih)).min(0.9 * pw / iw).min(0.9 * ph / ih);
    let (w, h) = (iw * k, ih * k);
    // Centred where it belongs, then moved back onto the page if that runs off an edge.
    let x = (STAMP_CENTRE[0] * pw - w / 2.0).clamp(0.0, (pw - w).max(0.0));
    let y = (STAMP_CENTRE[1] * ph - h / 2.0).clamp(0.0, (ph - h).max(0.0));
    [x, y, x + w, y + h]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_of(img: &image::RgbaImage) -> Vec<u8> {
        let (w, h) = img.dimensions();
        let img = craft_image_codecs::Image::from_u8(w, h, craft_image_codecs::ChannelLayout::Rgba, img.as_raw().clone()).unwrap();
        craft_image_codecs::encode(&img, craft_image_codecs::Format::Png, &craft_image_codecs::EncodeOptions::default()).unwrap()
    }

    fn decode(png: &[u8]) -> image::RgbaImage {
        let d = craft_image_codecs::decode(png).unwrap();
        image::RgbaImage::from_raw(d.width(), d.height(), d.to_rgba8()).unwrap()
    }

    /// A white-backed picture loses its white; one with transparency keeps every pixel.
    #[test]
    fn white_turns_transparent_only_without_transparency() {
        let mut img = image::RgbaImage::from_pixel(20, 10, image::Rgba([255, 255, 255, 255]));
        for x in 5..15 {
            img.put_pixel(x, 5, image::Rgba([20, 40, 160, 255]));
        }
        let stamp = StampPicture::prepare("Anna Muster.jpg", &png_of(&img)).unwrap();
        assert_eq!(stamp.name, "Anna Muster.png");
        assert_eq!(stamp.size, [20, 10]);
        let out = decode(&stamp.png);
        assert_eq!(out.get_pixel(0, 0)[3], 0, "the paper is transparent");
        assert_eq!(out.get_pixel(7, 5)[3], 255, "the ink stays");

        // Already transparent somewhere: the white stays white.
        img.put_pixel(0, 0, image::Rgba([0, 0, 0, 0]));
        let kept = decode(&StampPicture::prepare("b.png", &png_of(&img)).unwrap().png);
        assert_eq!(kept.get_pixel(1, 1)[3], 255);
        assert_eq!(kept.get_pixel(0, 0)[3], 0);
    }

    /// A stamp whose PNG comes out larger than a saved signature may be (a detailed scan sent as
    /// a JPEG) is still prepared: it goes into the document, not into the settings.
    #[test]
    fn a_stamp_larger_as_png_than_a_saved_signature_is_prepared() {
        let (w, h) = (1500u32, 1500u32);
        let mut seed = 0x2545_F491_u32;
        let noise: Vec<u8> = (0..w * h * 3)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed >> 24) as u8
            })
            .collect();
        let img = craft_image_codecs::Image::from_u8(w, h, craft_image_codecs::ChannelLayout::Rgb, noise).unwrap();
        let jpeg = craft_image_codecs::encode(&img, craft_image_codecs::Format::Jpeg, &craft_image_codecs::EncodeOptions::default()).unwrap();
        assert!(jpeg.len() < crate::signature_image::MAX_SIGNATURE_IMAGE_BYTES, "{} bytes", jpeg.len());
        let stamp = StampPicture::prepare("Scan.jpg", &jpeg).unwrap();
        assert!(stamp.png.len() > crate::signature_image::MAX_SIGNATURE_IMAGE_BYTES, "{} bytes", stamp.png.len());
        assert_eq!(stamp.size, [1500, 1500]);
    }

    /// No templates, an unknown name or a broken picture: an error, never a panic.
    #[test]
    fn missing_or_broken_templates_are_errors() {
        let none = Templates::default();
        assert!(matches!(none.cover_edit(0), Err(TemplateError::NoCover)));
        assert!(matches!(none.stamp("Anna"), Err(TemplateError::NoStamps)));
        let some = Templates { cover: None, stamps: vec![TemplatePicture::new("Anna", "Anna.png", b"not a picture".to_vec())] };
        assert!(matches!(some.stamp("Bert"), Err(TemplateError::NotFound(_))));
        assert!(matches!(some.stamp("Anna"), Err(TemplateError::Picture(..))));
    }

    /// The cover replaces the page's background and is stretched to the page.
    #[test]
    fn the_cover_is_a_stretched_replacing_background() {
        let t = Templates { cover: Some(TemplatePicture::new("cover", "cover.png", vec![1, 2])), stamps: Vec::new() };
        let Ok(Edit::AddBackground { pages, settings, replace, file }) = t.cover_edit(2) else { panic!("a background") };
        assert_eq!(pages, [2]);
        assert!(replace && settings.stretch && settings.opacity == 1.0);
        assert_eq!(file.map(|f| f.name), Some("cover.png".to_string()));
    }

    /// The stamp's longer side is 35 % of the page width, its centre right of the middle, and it
    /// stays on the page for any picture shape.
    #[test]
    fn the_stamp_lands_right_of_centre_at_a_third_of_the_width() {
        let r = stamp_rect((600.0, 800.0), [700, 300]);
        assert!(((r[2] - r[0]) - 210.0).abs() < 1e-9 && ((r[3] - r[1]) - 90.0).abs() < 1e-9, "{r:?}");
        assert!(((r[0] + r[2]) / 2.0 - 348.0).abs() < 1e-9 && ((r[1] + r[3]) / 2.0 - 400.0).abs() < 1e-9, "{r:?}");
        let tall = stamp_rect((600.0, 800.0), [300, 700]);
        assert!(((tall[3] - tall[1]) - 210.0).abs() < 1e-9, "{tall:?}");
        for (page, px) in [((300.0, 100.0), [10_000, 10]), ((100.0, 300.0), [10, 10_000]), ((0.0, f64::NAN), [0, 0])] {
            let r = stamp_rect(page, px);
            assert!(r.iter().all(|v| v.is_finite()) && r[0] >= 0.0 && r[1] >= 0.0 && r[2] > r[0] && r[3] > r[1], "{r:?}");
            let (pw, ph) = (if page.0 > 0.0 { page.0 } else { 1.0 }, if page.1.is_finite() && page.1 > 0.0 { page.1 } else { 1.0 });
            assert!(r[2] <= pw + 1e-9 && r[3] <= ph + 1e-9, "{r:?}");
        }
    }

    #[test]
    fn static_template_stays_zero_copy_until_needed() {
        static DATA: &[u8] = &[1, 2, 3, 4];
        let pic = TemplatePicture::from_static("cover", "cover.png", DATA);
        assert!(matches!(pic.bytes, TemplateBytes::Static(s) if std::ptr::eq(s.as_ptr(), DATA.as_ptr())));
        assert_eq!(pic.bytes.as_slice(), DATA);
        assert_eq!(pic.bytes.to_arc().as_slice(), DATA);
    }
}
