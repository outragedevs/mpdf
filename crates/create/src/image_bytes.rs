//! Header-level helpers for picture files: repairing a BMP's pixel-data offset, dropping PNG
//! chunks before decoding, and reading a JPEG's size without decoding it. They read and copy
//! bytes only; decoding is left to `craft_image_codecs`.

/// Most pixels a picture may have for [`jpeg_size`] to report its size.
const MAX_PIXELS: u64 = 20_000_000;
/// Widest or tallest a picture may be for [`jpeg_size`] to report its size.
const MAX_SIDE: u32 = 65_535;

/// "BM" alone is two letters of text: the info header that follows must have one of the sizes
/// the BMP versions define.
fn is_bmp(data: &[u8]) -> bool {
    data.starts_with(b"BM")
        && data.get(14..18).is_some_and(|b| matches!(u32::from_le_bytes([b[0], b[1], b[2], b[3]]), 12 | 16 | 40 | 52 | 56 | 64 | 108 | 124))
}

/// `data` with a BMP's pixel-data offset (`bfOffBits`) corrected when it points into the file or
/// info header, or at its end with masks or a colour table still to come, as some writers leave
/// it at 0: the rows then start after the headers, the colour masks and the colour table. The
/// decoder seeks to the declared offset unchecked, so such a picture would be read from the
/// wrong place, shifted and wrapped. Anything else, including a header too short to measure, is
/// returned as it is.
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

/// Width and height of a JPEG from its first frame header (SOF0–SOF15, not the DHT, JPG and DAC
/// markers), as stored (not turned by an Exif orientation). `None` for anything else, and for a
/// picture too big to be decoded.
pub fn jpeg_size(data: &[u8]) -> Option<(u32, u32)> {
    if data.get(0..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut i = 2usize;
    let mut guard = 0;
    while i + 4 <= data.len() && guard < 10_000 {
        guard += 1;
        if *data.get(i)? != 0xFF {
            i += 1;
            continue;
        }
        let marker = *data.get(i + 1)?;
        if marker == 0xFF {
            i += 1;
            continue;
        }
        if (0xD0..=0xD9).contains(&marker) || marker == 0x01 {
            i += 2;
            continue;
        }
        let len = usize::from(u16::from_be_bytes([*data.get(i + 2)?, *data.get(i + 3)?]));
        let sof = matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if sof {
            let h = u32::from(u16::from_be_bytes([*data.get(i + 5)?, *data.get(i + 6)?]));
            let w = u32::from(u16::from_be_bytes([*data.get(i + 7)?, *data.get(i + 8)?]));
            let fits = w <= MAX_SIDE && h <= MAX_SIDE && u64::from(w) * u64::from(h) <= MAX_PIXELS;
            return (w > 0 && h > 0 && fits).then_some((w, h));
        }
        i = i.checked_add(2)?.checked_add(len.max(2))?;
    }
    None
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

    /// A 2 × 1 BMP with a 40-byte info header, 8 bits per pixel and a two-entry colour table,
    /// whose pixel-data offset says `offset`.
    fn palette_bmp(offset: u32) -> Vec<u8> {
        let mut b = b"BM".to_vec();
        b.extend_from_slice(&0u32.to_le_bytes()); // file size, unchecked
        b.extend_from_slice(&0u32.to_le_bytes()); // reserved
        b.extend_from_slice(&offset.to_le_bytes());
        b.extend_from_slice(&40u32.to_le_bytes());
        b.extend_from_slice(&2i32.to_le_bytes());
        b.extend_from_slice(&1i32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&8u16.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
        b.extend_from_slice(&4u32.to_le_bytes()); // image size
        b.extend_from_slice(&[0; 8]); // resolution
        b.extend_from_slice(&2u32.to_le_bytes()); // colours used
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&[0, 0, 0, 0, 255, 255, 255, 0]); // the colour table
        b.extend_from_slice(&[0, 1, 0, 0]); // one padded row
        b
    }

    #[test]
    fn a_bmp_pixel_offset_inside_its_headers_is_moved_past_the_colour_table() {
        // 14 + 40 bytes of headers and two 4-byte colour table entries.
        let right = palette_bmp(62);
        assert!(matches!(super::bmp_with_pixel_offset(&right), std::borrow::Cow::Borrowed(_)), "an intact file is left as it is");
        for wrong in [0, 14, 54] {
            let fixed = super::bmp_with_pixel_offset(&palette_bmp(wrong)).into_owned();
            assert_eq!(fixed, right, "offset {wrong}");
        }
        // Not a BMP, or a header too short to measure: left alone.
        for data in [&b"BM"[..], b"BMP is three letters of text", b""] {
            assert!(matches!(super::bmp_with_pixel_offset(data), std::borrow::Cow::Borrowed(_)));
        }
    }

    /// A JPEG's start, an APP0 segment and a baseline frame header of `w` × `h`.
    fn jpeg_header(w: u16, h: u16) -> Vec<u8> {
        let mut b = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 0, 0];
        b.extend_from_slice(&[0xFF, 0xC0, 0, 11, 8]);
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&[1, 1, 0x11, 0]);
        b
    }

    #[test]
    fn a_jpeg_size_is_read_from_its_frame_header() {
        assert_eq!(super::jpeg_size(&jpeg_header(640, 480)), Some((640, 480)));
        // Too many pixels to decode, an empty frame, or no JPEG at all.
        assert_eq!(super::jpeg_size(&jpeg_header(60_000, 60_000)), None);
        assert_eq!(super::jpeg_size(&jpeg_header(0, 480)), None);
        assert_eq!(super::jpeg_size(b"\x89PNG\r\n\x1a\n"), None);
        let header = jpeg_header(640, 480);
        assert_eq!(super::jpeg_size(&header[..header.len() - 6]), None, "a frame header cut short");
    }
}
