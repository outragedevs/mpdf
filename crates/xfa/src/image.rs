//! Pictures in templates and data: JPEG (embedded as is), PNG, GIF, BMP and TIFF (decoded to
//! 8-bit samples with a soft mask for transparency). Sizes are read from the headers without
//! decoding, so layout stays cheap; decoding happens once, when the PDF is written.

/// Most pixels an image may have once decoded: decoding keeps up to 8 bytes per pixel alive
/// (the decoder's buffer, the colour samples and the coverage), so this is 160 MB at most.
pub const MAX_PIXELS: u64 = 20_000_000;
/// Widest or tallest an image may be (PNG headers can claim billions).
const MAX_SIDE: u32 = 65_535;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Jpeg,
    Png,
    Gif,
    Bmp,
    Tiff,
}

/// What the bytes are, by their signature (the declared content type is often wrong).
pub fn kind(data: &[u8]) -> Option<Kind> {
    if data.starts_with(&[0xFF, 0xD8]) {
        Some(Kind::Jpeg)
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(Kind::Png)
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        Some(Kind::Gif)
    } else if is_bmp(data) {
        Some(Kind::Bmp)
    } else if data.starts_with(b"II*\0") || data.starts_with(b"MM\0*") {
        Some(Kind::Tiff)
    } else {
        None
    }
}

/// "BM" alone is two letters of text: the info header that follows must have one of the sizes
/// the BMP versions define.
fn is_bmp(data: &[u8]) -> bool {
    data.starts_with(b"BM")
        && data.get(14..18).is_some_and(|b| matches!(u32::from_le_bytes([b[0], b[1], b[2], b[3]]), 12 | 16 | 40 | 52 | 56 | 64 | 108 | 124))
}

/// `data` with a BMP's pixel-data offset (`bfOffBits`) corrected when it points into the file or
/// info header or at its end with masks or a colour table still to come, as some writers leave it at 0: the rows then start after the headers, the colour
/// masks and the colour table. The `image` decoder seeks to the declared offset unchecked, so
/// such a picture would be read from the wrong place, shifted and wrapped. Anything else,
/// including a header too short to measure, is returned as it is.
pub fn bmp_with_pixel_offset(data: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    match bmp_pixel_offset_repair(data) {
        Some(offset) => {
            let mut fixed = data.to_vec();
            if let Some(field) = fixed.get_mut(10..14) {
                field.copy_from_slice(&offset.to_le_bytes());
            }
            std::borrow::Cow::Owned(fixed)
        }
        None => std::borrow::Cow::Borrowed(data),
    }
}

/// Where a BMP's rows start when its declared offset lies inside its headers, else `None`.
fn bmp_pixel_offset_repair(data: &[u8]) -> Option<u32> {
    let le16 = |at: usize| data.get(at..at + 2).map(|b| u32::from(u16::from_le_bytes([b[0], b[1]])));
    let le32 = |at: usize| data.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if !is_bmp(data) {
        return None;
    }
    let (declared, info_size) = (le32(10)?, le32(14)?);
    let headers_end = info_size.checked_add(14)?;
    // At the end of the headers is right only when no masks or colour table follow.
    if declared > headers_end {
        return None;
    }
    let (bpp, masks, used, entry) = if info_size == 12 {
        // BITMAPCOREHEADER: 16-bit fields, no colour count, 3-byte table entries.
        (le16(24)?, 0, 0, 3)
    } else if info_size < 40 {
        // OS/2's 16-byte header ends before the colour count; leave it to the decoder.
        return None;
    } else {
        // BI_BITFIELDS and BI_ALPHABITFIELDS put their masks after a 40-byte header; the larger
        // headers hold them inside.
        let masks = match (info_size, le32(30)?) {
            (40, 3) => 12,
            (40, 6) => 16,
            _ => 0,
        };
        (le16(28)?, masks, le32(46)?, 4)
    };
    let entries = match (used, bpp) {
        (0, 1..=8) => 1 << bpp,
        (0, _) => 0,
        (n, _) => n,
    };
    let offset = entries.checked_mul(entry)?.checked_add(masks)?.checked_add(headers_end)?;
    (offset != declared && usize::try_from(offset).ok()? <= data.len()).then_some(offset)
}

/// The pixel size, from the header alone; `None` when it can't be read or the image is bigger
/// than can be decoded (so layout gives such a picture its box, not a page-high strip).
pub fn size(data: &[u8]) -> Option<(u32, u32)> {
    header_size(data).filter(|&(w, h)| fits(w, h))
}

fn fits(w: u32, h: u32) -> bool {
    w <= MAX_SIDE && h <= MAX_SIDE && u64::from(w) * u64::from(h) <= MAX_PIXELS
}

/// What the header claims, unchecked.
fn header_size(data: &[u8]) -> Option<(u32, u32)> {
    match kind(data)? {
        Kind::Jpeg => crate::pdf::jpeg_size(data),
        Kind::Png => {
            // The IHDR chunk is first: length, "IHDR", width, height (big-endian).
            if data.get(12..16)? != b"IHDR" {
                return None;
            }
            let be = |at: usize| data.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
            let (w, h) = (be(16)?, be(20)?);
            (w > 0 && h > 0).then_some((w, h))
        }
        Kind::Gif => {
            let le = |at: usize| data.get(at..at + 2).map(|b| u32::from(u16::from_le_bytes([b[0], b[1]])));
            let (w, h) = (le(6)?, le(8)?);
            (w > 0 && h > 0).then_some((w, h))
        }
        // The decoders read only the headers (TIFF: the first IFD) until asked for pixels.
        Kind::Bmp => craft_image_codecs::probe_size(&bmp_with_pixel_offset(data)).ok().filter(|&(w, h)| w > 0 && h > 0),
        Kind::Tiff => {
            let info = craft_image_codecs::tiff_info(data).ok()?;
            let page = info.default_page().and_then(|i| info.pages.get(i))?;
            // Shown turned a quarter: the size viewers show is the stored one swapped.
            let turned = (5..=8).contains(&craft_image_codecs::tiff_orientation(data));
            let (w, h) = if turned { (page.height, page.width) } else { (page.width, page.height) };
            (w > 0 && h > 0).then_some((w, h))
        }
    }
}

fn decode_limits() -> craft_image_codecs::Limits {
    craft_image_codecs::Limits { max_width: MAX_SIDE, max_height: MAX_SIDE, max_pixels: MAX_PIXELS, max_alloc: MAX_PIXELS * 4 }
}

/// Samples ready for an image XObject.
#[derive(Debug)]
pub struct Decoded {
    pub width: u32,
    pub height: u32,
    /// `DeviceGray` or `DeviceRGB`.
    pub color_space: &'static str,
    /// 8-bit samples, row by row.
    pub samples: Vec<u8>,
    /// 8-bit coverage per pixel when any pixel is not opaque.
    pub alpha: Option<Vec<u8>>,
}

fn too_big() -> String {
    format!("an image has more than {} million pixels and is left out", MAX_PIXELS / 1_000_000)
}

/// Whether the decoder made up part of `img`: the image data ends early and the decoder filled in
/// the rest. Drawn on a page, such a picture would look whole, so [`decode`] leaves it out and
/// says why, as it does for a picture that does not decode at all.
fn cut_off(img: &craft_image_codecs::Image) -> bool {
    img.warnings.iter().any(|w| matches!(w, craft_image_codecs::DecodeWarning::Truncated { .. }))
}

const CUT_OFF: &str = "its data ends early (the picture is cut off or damaged), so part of it is missing";

/// PNG `data` without the chunks `dropped` names (by their kind and data): what nobody here
/// reads, or what would inflate past a limit of its own while the pixels are decoded.
/// `Borrowed` when there is none; `None` when there is no memory for the copy. Reading stops at
/// the first chunk that is not all there: the decoder sees the rest as it is.
pub fn png_without(data: &[u8], dropped: impl FnMut(&[u8; 4], &[u8]) -> bool) -> Option<std::borrow::Cow<'_, [u8]>> {
    /// Length, kind and checksum, around a chunk's data.
    const AROUND: usize = 12;
    let mut dropped = dropped;
    let mut out: Option<Vec<u8>> = None;
    let mut at = 8usize;
    let mut kept_to = 0usize;
    while let Some((head, rest)) = data.get(at..).and_then(|rest| rest.split_first_chunk::<8>()) {
        let [l0, l1, l2, l3, kind @ ..] = head;
        let len = usize::try_from(u32::from_be_bytes([*l0, *l1, *l2, *l3])).ok();
        let Some((len, chunk)) = len.and_then(|len| Some((len, rest.get(..len)?))) else { break };
        let Some(next) = len.checked_add(AROUND).and_then(|n| at.checked_add(n)).filter(|next| *next <= data.len()) else { break };
        if dropped(kind, chunk) {
            let mut kept = match out.take() {
                Some(kept) => kept,
                None => {
                    let mut kept = Vec::new();
                    kept.try_reserve_exact(data.len()).ok()?;
                    kept
                }
            };
            kept.extend_from_slice(data.get(kept_to..at).unwrap_or_default());
            out = Some(kept);
            kept_to = next;
        }
        at = next;
    }
    Some(match out {
        Some(mut kept) => {
            kept.extend_from_slice(data.get(kept_to..).unwrap_or_default());
            std::borrow::Cow::Owned(kept)
        }
        None => std::borrow::Cow::Borrowed(data),
    })
}

/// Decode a PNG, GIF (its first frame), BMP or TIFF (its first page). JPEGs are embedded as they
/// are and are not decoded here. The error is the warning to show.
pub fn decode(data: &[u8]) -> Result<Decoded, String> {
    let bad = |m: String| format!("an image could not be decoded and is left out: {m}");
    let (w, h) = header_size(data).ok_or_else(|| bad("unreadable header".into()))?;
    if !fits(w, h) {
        return Err(too_big());
    }
    match kind(data) {
        Some(Kind::Png) => {
            let opts = craft_image_codecs::DecodeOptions { keep_orientation: true, limits: decode_limits() };
            // Only the pixels are taken: text and a colour profile could each inflate to the
            // limit the pixels have, only to be thrown away.
            let data = png_without(data, |kind, _| matches!(kind, b"iCCP" | b"tEXt" | b"zTXt" | b"iTXt")).ok_or_else(too_big)?;
            let img = craft_image_codecs::decode_as_with(craft_image_codecs::Format::Png, &data, &opts).map_err(|e| match e {
                craft_image_codecs::CodecError::LimitExceeded(_) => too_big(),
                other => bad(other.to_string()),
            })?;
            if cut_off(&img) {
                return Err(bad(CUT_OFF.into()));
            }
            let (fw, fh) = (img.width(), img.height());
            if !fits(fw, fh) {
                return Err(too_big());
            }
            let (channels, color_space) = match img.layout() {
                craft_image_codecs::ChannelLayout::Gray => (1, "DeviceGray"),
                craft_image_codecs::ChannelLayout::GrayA => (2, "DeviceGray"),
                craft_image_codecs::ChannelLayout::Rgb => (3, "DeviceRGB"),
                craft_image_codecs::ChannelLayout::Rgba => (4, "DeviceRGB"),
                _ => return Err(bad("unexpected PNG colour layout".into())),
            };
            let samples: std::borrow::Cow<'_, [u8]> = if let Some(u8s) = img.as_u8() {
                std::borrow::Cow::Borrowed(u8s)
            } else if let Some(u16s) = img.to_u16_samples() {
                std::borrow::Cow::Owned(u16s.into_iter().map(|v| (v >> 8) as u8).collect())
            } else {
                return Err(bad("expected 8-bit or 16-bit samples".into()));
            };
            let has_alpha = channels == 2 || channels == 4;
            let colour_n = channels - usize::from(has_alpha);
            let mut colour = Vec::with_capacity(samples.len() / channels * colour_n);
            let mut alpha = Vec::with_capacity(if has_alpha { samples.len() / channels } else { 0 });
            for px in samples.chunks_exact(channels) {
                colour.extend_from_slice(px.get(..colour_n).unwrap_or_default());
                if has_alpha && let Some(&a) = px.get(colour_n) {
                    alpha.push(a);
                }
            }
            let alpha = (has_alpha && alpha.iter().any(|a| *a != 255)).then_some(alpha);
            Ok(Decoded { width: fw, height: fh, color_space, samples: colour, alpha })
        }
        Some(k @ (Kind::Gif | Kind::Bmp | Kind::Tiff)) => {
            let format = match k {
                Kind::Gif => craft_image_codecs::Format::Gif,
                Kind::Bmp => craft_image_codecs::Format::Bmp,
                _ => craft_image_codecs::Format::Tiff,
            };
            let data = if k == Kind::Bmp { bmp_with_pixel_offset(data) } else { std::borrow::Cow::Borrowed(data) };
            let opts = craft_image_codecs::DecodeOptions { keep_orientation: false, limits: decode_limits() };
            let img = craft_image_codecs::decode_as_with(format, &data, &opts).map_err(|e| match e {
                craft_image_codecs::CodecError::LimitExceeded(_) => too_big(),
                other => bad(other.to_string()),
            })?;
            if cut_off(&img) {
                return Err(bad(CUT_OFF.into()));
            }
            let raw = img.to_rgba8();
            let (width, height) = (img.width(), img.height());
            if !fits(width, height) {
                return Err(too_big());
            }
            let px = raw.as_chunks::<4>().0;
            let gray = px.iter().all(|p| p[0] == p[1] && p[1] == p[2]);
            let samples: Vec<u8> = if gray { px.iter().map(|p| p[0]).collect() } else { px.iter().flat_map(|p| [p[0], p[1], p[2]]).collect() };
            let alpha = px.iter().any(|p| p[3] != 255).then(|| px.iter().map(|p| p[3]).collect());
            Ok(Decoded { width, height, color_space: if gray { "DeviceGray" } else { "DeviceRGB" }, samples, alpha })
        }
        Some(Kind::Jpeg) | None => Err(bad("not a PNG, GIF, BMP or TIFF".into())),
    }
}

#[cfg(test)]
mod tests {
    /// A chunk with its checksum left zero, which dropping it does not look at.
    fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        [&u32::try_from(data.len()).unwrap().to_be_bytes()[..], kind, data, &[0; 4]].concat()
    }

    #[test]
    fn chunks_are_dropped_from_a_png_wherever_they_are() {
        let sign = b"\x89PNG\r\n\x1a\n".to_vec();
        let (a, b, text) = (chunk(b"IHDR", &[1; 13]), chunk(b"IDAT", b"pixels"), chunk(b"zTXt", b"x\0\0words"));
        let end = chunk(b"IEND", &[]);
        let without = |data: &[u8]| super::png_without(data, |kind, _| kind == b"zTXt").unwrap().into_owned();
        let plain = [&sign[..], &a, &b, &end].concat();
        assert!(matches!(super::png_without(&plain, |kind, _| kind == b"zTXt"), Some(std::borrow::Cow::Borrowed(_))));
        assert_eq!(without(&[&sign[..], &a, &text, &text, &b, &text, &end].concat()), plain);
        // A chunk that is not all there is left as it is, with everything from it on.
        let cut = [&sign[..], &a, &text, &b, &text[..text.len() - 1]].concat();
        assert_eq!(without(&cut), [&sign[..], &a, &b, &text[..text.len() - 1]].concat());
        for data in [&b""[..], b"\x89PNG\r\n\x1a\n", b"\x89PNG\r\n\x1a\n\xff\xff\xff\xffzTXt"] {
            assert_eq!(without(data), data);
        }
    }

    /// A 1 × 2 grey TIFF of two one-row strips; with `cut`, the second strip lies past the end of
    /// the file.
    fn two_strip_tiff(cut: bool) -> Vec<u8> {
        // Header (8), the IFD (2 + 8 entries of 12 + 4), the two StripOffsets (8), the two
        // StripByteCounts (8), then the strips.
        let (offsets_at, counts_at, strips_at) = (110u32, 118u32, 126u32);
        let (short, long) = (3u16, 4u16);
        let mut b = b"II*\0".to_vec();
        b.extend_from_slice(&8u32.to_le_bytes());
        b.extend_from_slice(&8u16.to_le_bytes());
        for (tag, ty, count, value) in [
            (256u16, short, 1u32, 1u32),
            (257, short, 1, 2),
            (258, short, 1, 8),
            (259, short, 1, 1),
            (262, short, 1, 1),
            (273, long, 2, offsets_at),
            (278, short, 1, 1),
            (279, long, 2, counts_at),
        ] {
            b.extend_from_slice(&tag.to_le_bytes());
            b.extend_from_slice(&ty.to_le_bytes());
            b.extend_from_slice(&count.to_le_bytes());
            b.extend_from_slice(&value.to_le_bytes());
        }
        b.extend_from_slice(&0u32.to_le_bytes());
        for v in [strips_at, if cut { strips_at + 4096 } else { strips_at + 1 }, 1, 1] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&[0x40, 0x80]);
        b
    }

    /// A TIFF that lacks one of its strips decodes with that part empty. It is left out with the
    /// reason, not drawn as if it were the whole picture.
    #[test]
    fn a_picture_missing_part_of_its_data_is_left_out() {
        let whole = super::decode(&two_strip_tiff(false)).unwrap();
        assert_eq!((whole.width, whole.height, &whole.samples[..]), (1, 2, &[0x40, 0x80][..]));
        let Err(why) = super::decode(&two_strip_tiff(true)) else { panic!("drew a picture half of which is in no file") };
        assert!(why.contains("left out") && why.contains("ends early"), "{why}");
    }
}
