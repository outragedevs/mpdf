//! Photos from phones are stored sideways with an EXIF Orientation tag. PDF image XObjects have
//! no such tag, so a JPEG embedded as it is would show up turned. Every JPEG embedded by this
//! crate (pages made from images, stamps, added images, replacements) goes through here first.

use std::borrow::Cow;

use craft_image_codecs::jpeg_probe::{JpegVisit, jfif_dpi, walk_jpeg_segments};

/// Horizontal and vertical pixels per inch.
type Dpi = (f64, f64);

/// What a JPEG encoded again no longer says of its picture, read from the file it came from: the
/// resolution, which a four-component JPEG has no JFIF header to hold, and the ICC profile, which
/// the encoder does not write. Both ways to the encoder ([`upright`] and [`pixels_only`]) answer
/// with it, so a caller embedding the new bytes describes the same colours at the same size.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Carried {
    pub(crate) dpi: Option<Dpi>,
    pub(crate) icc: Option<Vec<u8>>,
}

/// Quality of a re-encoded JPEG (the camera's own is rarely higher).
const QUALITY: u8 = 92;
/// Larger photos are embedded as they are: turning them would take hundreds of MB.
const MAX_PIXELS: u64 = 64 << 20;

#[cfg(test)]
thread_local! {
    /// How many JPEGs [`turned`] handed to the decoder on this thread.
    static DECODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Reads the EXIF Orientation tag (1..=8) from APP1 Exif metadata in a JPEG, defaulting to 1.
pub fn jpeg_exif_orientation(bytes: &[u8]) -> u16 {
    let mut orientation = 1;
    let _ = walk_jpeg_segments(bytes, |marker, _span, seg| {
        if marker == 0xE1
            && let Some(tiff) = seg.strip_prefix(b"Exif\0\0")
        {
            if let Some(hdr_order) = tiff.get(0..2)
                && let Some(order) = match hdr_order {
                    b"II" => Some(craft_tiff::ByteOrder::Little),
                    b"MM" => Some(craft_tiff::ByteOrder::Big),
                    _ => None,
                }
                && let Some(off) = order.read_u32(tiff, 4)
                && let Ok((ifd, _)) = craft_tiff::parse_ifd_at(tiff, u64::from(off), order, 0, false, &craft_tiff::ParseOptions::default())
                && let Some(o) = ifd.u16(craft_tiff::tags::ORIENTATION)
            {
                orientation = o;
            }
            return Ok(JpegVisit::Stop);
        }
        Ok(JpegVisit::Continue)
    });
    orientation
}

/// A JPEG that has to be decoded and encoded again ends early: the decoder filled in the rows
/// the file does not have ([`crate::cut_off`]). Encoding that again would turn a damaged photo
/// into one that reads as whole, so there is no new JPEG.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CutOff;

/// Why [`encoded_again`] has no new JPEG.
enum Undecoded {
    /// The file does not decode, or the pixels do not encode.
    Unreadable,
    CutOff,
}

/// A JPEG whose EXIF Orientation is not "as stored" has its pixels turned (and re-encoded);
/// everything else, and any JPEG this can't read, is returned unchanged. With turned pixels comes
/// what the re-encoded bytes cannot be asked for ([`Carried`]): the resolution they have, where
/// the photo names one, and the photo's ICC profile. A photo to turn whose data ends early is
/// [`CutOff`]: it is neither re-encoded with the rows the decoder made up nor passed on sideways.
pub(crate) fn upright(bytes: &[u8]) -> Result<(Cow<'_, [u8]>, Carried), CutOff> {
    Ok(match turned(bytes)? {
        Some((out, carried)) => (Cow::Owned(out), carried),
        None => (Cow::Borrowed(bytes), Carried::default()),
    })
}

fn turned(bytes: &[u8]) -> Result<Option<(Vec<u8>, Carried)>, CutOff> {
    if !bytes.starts_with(&[0xFF, 0xD8]) || !decodable_metadata(bytes) {
        return Ok(None);
    }
    let orientation = jpeg_exif_orientation(bytes);
    if !matches!(orientation, 2..=8) {
        return Ok(None);
    }
    match encoded_again(bytes, orientation, false) {
        Ok(new) => Ok(Some(new)),
        Err(Undecoded::Unreadable) => Ok(None),
        Err(Undecoded::CutOff) => Err(CutOff),
    }
}

/// The pixels of JPEG `bytes` alone, decoded and encoded again, with the resolution they have
/// where the file names one and the file's ICC profile; `None` when it does not decode. For a file whose bytes can't be
/// embedded as they are, because nobody can tell which of them are the picture
/// ([`crate::jpeg_metadata::Unreadable`]).
pub(crate) fn pixels_only(bytes: &[u8]) -> Option<(Vec<u8>, Carried)> {
    if !bytes.starts_with(&[0xFF, 0xD8]) || !decodable_metadata(bytes) {
        return None;
    }
    // Such a file's end is what can't be read, which is all the decoder's warning says of it too
    // (it has no end marker where one belongs): a picture whose scan is whole, with a broken
    // segment after it, reads the same. The warning tells nothing new here and refuses nothing.
    encoded_again(bytes, jpeg_exif_orientation(bytes), true).ok()
}

/// JPEG `bytes` decoded, turned as `orientation` says and encoded again, with their resolution
/// and the ICC profile `bytes` carry.
///
/// `damaged_end`: the caller knows the file's end is unreadable, so the decoder's warning that
/// the data ends early is expected and the picture is kept; otherwise that is [`Undecoded::CutOff`].
fn encoded_again(bytes: &[u8], orientation: u16, damaged_end: bool) -> Result<(Vec<u8>, Carried), Undecoded> {
    #[cfg(test)]
    DECODES.with(|c| c.set(c.get().saturating_add(1)));
    let opts = craft_image_codecs::DecodeOptions {
        keep_orientation: false,
        limits: craft_image_codecs::Limits { max_pixels: MAX_PIXELS, ..Default::default() },
    };
    let mut img = craft_image_codecs::decode_as_with(craft_image_codecs::Format::Jpeg, bytes, &opts).map_err(|_| Undecoded::Unreadable)?;
    if !damaged_end && crate::cut_off(&img) {
        return Err(Undecoded::CutOff);
    }
    if let Some((mut dx, mut dy)) = jfif_density_dpi(bytes) {
        if matches!(orientation, 5..=8) {
            (dx, dy) = (dy, dx);
        }
        img.meta.dpi = Some((dx, dy));
    }
    let dpi = img.meta.dpi.filter(|(x, y)| x.is_finite() && y.is_finite() && *x > 0.0 && *y > 0.0);
    // Only the pixels and their resolution go into the new JPEG. The photo's own EXIF and XMP
    // (author, camera, GPS position) are left behind: the encoder would copy them into the
    // embedded JPEG. A CMYK JPEG gets no resolution either: the encoder would write it as a new
    // EXIF block, and the caller has it from here. The ICC profile is not metadata about the
    // photo's origin but what its samples mean: it goes to the caller too, as the file had it,
    // which makes it the image's colour space in the PDF.
    let written = if img.layout() == craft_image_codecs::ChannelLayout::Cmyk { None } else { dpi };
    img.meta = craft_image_codecs::Metadata { dpi: written, ..Default::default() };
    let enc_opts = craft_image_codecs::EncodeOptions { jpeg_quality: QUALITY, embed_metadata: true, ..Default::default() };
    let out = craft_image_codecs::encode(&img, craft_image_codecs::Format::Jpeg, &enc_opts).map_err(|_| Undecoded::Unreadable)?;
    let icc = craft_image_codecs::jpeg_probe::probe_jpeg(bytes).ok().and_then(|probe| probe.icc);
    Ok((out, Carried { dpi: dpi.map(|(x, y)| (f64::from(x), f64::from(y))), icc }))
}

/// Most Extended XMP chunks a JPEG handed to the decoder may carry (64 MB of metadata). The
/// decoder re-sorts and rescans every chunk so far after each marker, quadratic in their number.
const MAX_EXTENDED_XMP_CHUNKS: usize = 1024;

/// Whether JPEG `bytes` may be handed to a decoder (`image`'s or `zune-jpeg`'s, which `image` uses),
/// headers included: not when it carries more than [`MAX_EXTENDED_XMP_CHUNKS`]. Every path that
/// decodes a JPEG from a file checks this first: image import here, and image export.
pub(crate) fn decodable_metadata(bytes: &[u8]) -> bool {
    extended_xmp_chunks(bytes) <= MAX_EXTENDED_XMP_CHUNKS
}

/// How many Extended XMP chunks (APP1 segments) come before the image data.
fn extended_xmp_chunks(bytes: &[u8]) -> usize {
    let mut chunks = 0usize;
    each_extended_xmp(bytes, |_| chunks += 1);
    chunks
}

/// JPEG `bytes` without their Extended XMP chunks, which nothing here reads: what is left decodes
/// in time linear in its size however many chunks the file carried.
pub(crate) fn without_extended_xmp(bytes: &[u8]) -> Vec<u8> {
    // Only the bytes that are kept: a CMYK JPEG can be mostly Extended XMP, and reserving the
    // whole file for the little that remains aborts the export under a tight address-space limit.
    let mut removed = 0usize;
    each_extended_xmp(bytes, |r| removed = removed.saturating_add(r.len()));
    let mut out = Vec::with_capacity(bytes.len().saturating_sub(removed));
    let mut at = 0;
    each_extended_xmp(bytes, |r| {
        out.extend_from_slice(bytes.get(at..r.start).unwrap_or_default());
        at = r.end;
    });
    out.extend_from_slice(bytes.get(at..).unwrap_or_default());
    out
}

/// Calls `f` with the byte range of each Extended XMP chunk (APP1 segment) before the image data.
fn each_extended_xmp(bytes: &[u8], mut f: impl FnMut(std::ops::Range<usize>)) {
    const PREFIX: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
    let mut i = 2usize;
    while let Some(&byte) = bytes.get(i) {
        // Stray bytes between segments, which the decoder skips too.
        if byte != 0xFF {
            i += 1;
            continue;
        }
        let Some(&marker) = bytes.get(i.saturating_add(1)) else { break };
        match marker {
            // Fill bytes before a marker.
            0xFF => i += 1,
            // Markers without a segment.
            0x00 | 0x01 | 0xD0..=0xD7 => i += 2,
            // The image data starts (or ends): no headers after it.
            0xDA | 0xD9 => break,
            _ => {
                let Some(&[hi, lo]) = bytes.get(i.saturating_add(2)..i.saturating_add(4)) else { break };
                let len = usize::from(u16::from_be_bytes([hi, lo]));
                let end = i.saturating_add(2).saturating_add(len.max(2));
                // The prefix must start the APP1 segment's own payload: a zero-length header
                // followed by prefix bytes is not a chunk.
                if marker == 0xE1 && bytes.get(i.saturating_add(4)..end.min(bytes.len())).is_some_and(|seg| seg.starts_with(PREFIX)) {
                    f(i..end.min(bytes.len()));
                }
                i = end;
            }
        }
    }
}

fn jfif_density_dpi(bytes: &[u8]) -> Option<(f32, f32)> {
    let mut dpi = None;
    let _ = walk_jpeg_segments(bytes, |marker, _span, seg| {
        if marker == 0xE0
            && let Some((x, y)) = jfif_dpi(seg)
        {
            dpi = Some((x as f32, y as f32));
            return Ok(JpegVisit::Stop);
        }
        Ok(JpegVisit::Continue)
    });
    dpi
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::tests::phone_jpeg;

    #[test]
    fn orientation_is_applied_and_plain_images_are_left_alone() {
        let photo = phone_jpeg(6, 144);
        let (turned, _) = upright(&photo).unwrap();
        assert!(matches!(turned, Cow::Owned(_)));
        let decoded = craft_image_codecs::decode(&turned).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (20, 60));
        assert_eq!(jfif_density_dpi(&turned), Some((72.0, 144.0)));
        let stored = phone_jpeg(1, 72);
        assert!(matches!(upright(&stored).unwrap().0, Cow::Borrowed(_)));
        assert!(matches!(upright(b"\x89PNG\r\n\x1a\n").unwrap().0, Cow::Borrowed(_)));
        assert!(matches!(upright(b"\xff\xd8 not a jpeg").unwrap().0, Cow::Borrowed(_)));
    }

    /// A sideways photo whose EXIF names its author and whose XMP packet carries a GPS position.
    fn private_phone_jpeg() -> Vec<u8> {
        let photo = phone_jpeg(1, 144);
        // phone_jpeg: SOI, an 18-byte JFIF APP0, then its own 30-byte Exif APP1, replaced here.
        let (head, tail) = (&photo[..20], &photo[50..]);
        let artist = b"Erika Mustermann\0";
        let mut tiff = b"II\x2a\0\x08\0\0\0\x02\0".to_vec();
        tiff.extend_from_slice(b"\x12\x01\x03\0\x01\0\0\0\x06\0\0\0"); // Orientation 6
        tiff.extend_from_slice(b"\x3b\x01\x02\0"); // Artist, ASCII
        tiff.extend_from_slice(&u32::try_from(artist.len()).unwrap().to_le_bytes());
        tiff.extend_from_slice(&38u32.to_le_bytes()); // right after this IFD
        tiff.extend_from_slice(&[0; 4]);
        tiff.extend_from_slice(artist);
        let exif = [b"Exif\0\0".as_slice(), &tiff].concat();
        let xmp = [
            b"http://ns.adobe.com/xap/1.0/\0".as_slice(),
            b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">",
            b"<rdf:Description xmlns:exif=\"http://ns.adobe.com/exif/1.0/\" exif:GPSLatitude=\"50,54.6N\"/></rdf:RDF></x:xmpmeta>",
        ]
        .concat();
        let mut out = head.to_vec();
        for seg in [exif, xmp] {
            out.extend_from_slice(&[0xff, 0xe1]);
            out.extend_from_slice(&u16::try_from(seg.len() + 2).unwrap().to_be_bytes());
            out.extend_from_slice(&seg);
        }
        out.extend_from_slice(tail);
        out
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn a_turned_photo_leaves_its_exif_and_xmp_behind() {
        let photo = private_phone_jpeg();
        // The fixture is read as intended: the tags are there and the photo is turned.
        assert_eq!(jpeg_exif_orientation(&photo), 6);
        let source = craft_image_codecs::decode(&photo).unwrap();
        assert!(source.meta.exif.as_deref().is_some_and(|e| contains(e, b"Erika Mustermann")));
        assert!(source.meta.xmp.as_deref().is_some_and(|x| x.contains("GPSLatitude")));
        let (turned, _) = upright(&photo).unwrap();
        assert!(matches!(turned, Cow::Owned(_)));
        let decoded = craft_image_codecs::decode(&turned).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (20, 60));
        // The author and the position did not come along, in any segment.
        assert!(!contains(&turned, b"Erika Mustermann"));
        assert!(!contains(&turned, b"GPSLatitude"));
        assert!(!contains(&turned, b"Exif\0\0") && !contains(&turned, b"http://ns.adobe.com/xap/1.0/"));
        // What the page needs did: the pixels are upright and the resolution turned with them.
        assert_eq!(jpeg_exif_orientation(&turned), 1);
        assert_eq!(jfif_density_dpi(&turned), Some((72.0, 144.0)));
    }

    fn extended_xmp_chunk() -> Vec<u8> {
        let mut seg = b"http://ns.adobe.com/xmp/extension/\0".to_vec();
        seg.extend_from_slice(&[b'0'; 32]); // the packet's GUID
        seg.extend_from_slice(&1000u32.to_be_bytes()); // its full length
        seg.extend_from_slice(&0u32.to_be_bytes()); // this chunk's offset
        let mut chunk = vec![0xFF, 0xE1];
        chunk.extend_from_slice(&u16::try_from(seg.len() + 2).unwrap().to_be_bytes());
        chunk.extend_from_slice(&seg);
        chunk
    }

    /// `jpeg` with `n` empty chunks of one never-complete Extended XMP packet after its SOI.
    pub(crate) fn with_extended_xmp_chunks(jpeg: &[u8], n: usize) -> Vec<u8> {
        let chunk = extended_xmp_chunk();
        [&jpeg[..2], b"\0".as_slice(), &chunk.repeat(n), &jpeg[2..]].concat()
    }

    #[test]
    fn a_jpeg_with_thousands_of_extended_xmp_chunks_is_not_decoded() {
        // Empty chunks of one never-complete extended packet: the decoder re-sorts and rescans every
        // chunk so far after each marker, quadratic in their number.
        let photo = phone_jpeg(6, 144);
        let with = |n: usize| with_extended_xmp_chunks(&photo, n);
        DECODES.with(|c| c.set(0));
        assert!(matches!(upright(&with(4)).unwrap().0, Cow::Owned(_)), "a few chunks are an ordinary photo");
        assert!(matches!(upright(&with(5_000)).unwrap().0, Cow::Borrowed(_)));
        assert_eq!(DECODES.with(std::cell::Cell::get), 1, "only the ordinary photo reached the decoder");
    }

    #[test]
    fn stray_bytes_and_ff00_before_extended_xmp_chunks_are_preflighted_and_stripped() {
        let photo = phone_jpeg(6, 144);
        let noise = b"\x00\x12\xFF\xFF\xFF\x00\xFF\x01\xFF\xD0";
        let chunks = extended_xmp_chunk().repeat(MAX_EXTENDED_XMP_CHUNKS + 1);
        let flooded = [&photo[..2], noise.as_slice(), &chunks, &photo[2..]].concat();

        assert!(!decodable_metadata(&flooded));
        DECODES.with(|c| c.set(0));
        assert!(matches!(upright(&flooded).unwrap().0, Cow::Borrowed(_)));
        assert_eq!(DECODES.with(std::cell::Cell::get), 0);
        assert_eq!(without_extended_xmp(&flooded), [&photo[..2], noise.as_slice(), &photo[2..]].concat());
    }

    #[test]
    fn short_and_truncated_app1_segments_are_handled_safely() {
        const PREFIX: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";

        // Zero-length and short APP1 segments followed by PREFIX bytes must not be misread as chunks.
        let mut short_segments = vec![0xFF, 0xD8];
        short_segments.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x00]);
        short_segments.extend_from_slice(PREFIX);
        short_segments.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x04, 0x00, 0x00]);
        short_segments.extend_from_slice(PREFIX);
        assert_eq!(extended_xmp_chunks(&short_segments), 0);
        assert_eq!(without_extended_xmp(&short_segments), short_segments);

        // A truncated length header stops cleanly without panicking.
        let truncated_header = [0xFF, 0xD8, 0xFF, 0xE1, 0x00];
        assert_eq!(extended_xmp_chunks(&truncated_header), 0);
        assert_eq!(without_extended_xmp(&truncated_header), truncated_header);

        // A truncated Extended-XMP APP1 payload is still counted and stripped up to EOF.
        let mut truncated_payload = vec![0xFF, 0xD8, 0xFF, 0xE1, 0x01, 0x00];
        truncated_payload.extend_from_slice(PREFIX);
        assert_eq!(extended_xmp_chunks(&truncated_payload), 1);
        assert_eq!(without_extended_xmp(&truncated_payload), &[0xFF, 0xD8]);
    }
}
