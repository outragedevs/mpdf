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
    match encoded_again(bytes, orientation, None) {
        Ok(new) => Ok(Some(new)),
        Err(Undecoded::Unreadable) => Ok(None),
        Err(Undecoded::CutOff) => Err(CutOff),
    }
}

/// The pixels of JPEG `bytes` alone, decoded and encoded again, with the resolution they have
/// where the file names one and the file's ICC profile. For a file whose bytes can't be
/// embedded as they are, because nobody can tell which of them are the picture
/// ([`crate::jpeg_metadata::Unreadable`]). `Ok(None)` when it does not decode.
///
/// Such a file often has no end marker where one belongs (a broken segment stands there). The
/// decoder says of that what it says of a picture cut short, that the data ends early, and of a
/// picture cut short before a segment it skips it says nothing at all. So its warning is not
/// what decides here: the picture is kept when its scans are known to be all there
/// ([`scans_are_whole`]), read to the marker that ends them. One whose data ends early, or of
/// which that can't be known, is [`CutOff`], as everywhere else in this crate.
pub(crate) fn pixels_only(bytes: &[u8]) -> Result<Option<(Vec<u8>, Carried)>, CutOff> {
    if !bytes.starts_with(&[0xFF, 0xD8]) || !decodable_metadata(bytes) {
        return Ok(None);
    }
    match encoded_again(bytes, jpeg_exif_orientation(bytes), Some(scans_are_whole)) {
        Ok(new) => Ok(Some(new)),
        Err(Undecoded::Unreadable) => Ok(None),
        Err(Undecoded::CutOff) => Err(CutOff),
    }
}

/// Whether the picture of JPEG `bytes` is known to be all there although the file does not read
/// to its end: every scan the frame needs is in the file ([`scans_end`]), and each of them
/// decodes to its last block when the file is ended where its scans end.
///
/// The second decode is by `craft-jpeg`, which says when a scan's data ran out or was damaged
/// ([`craft_jpeg::Decoded::damaged`]); the decoder the pixels come from says only that the file
/// has no end marker. A frame `craft-jpeg` does not read is not known to be whole.
fn scans_are_whole(bytes: &[u8]) -> bool {
    let Some(end) = scans_end(bytes) else { return false };
    let Some(head) = bytes.get(..end) else { return false };
    let mut ended = Vec::new();
    if ended.try_reserve_exact(head.len().saturating_add(2)).is_err() {
        return false;
    }
    ended.extend_from_slice(head);
    ended.extend_from_slice(&[0xFF, 0xD9]);
    let mut limits = craft_jpeg::Limits::default();
    limits.max_pixels = MAX_PIXELS;
    limits.max_alloc = limits.max_alloc.min(decoder_room(&ended));
    craft_jpeg::decode(&ended, &limits, None).is_ok_and(|decoded| !decoded.damaged)
}

/// Where the readable part of JPEG `bytes` ends (its end marker, or the first place where no
/// marker segment can be read), if the scans before that place are all the frame needs: every
/// component has a scan, and in a progressive frame every coefficient of every component has
/// been refined to its last bit. `None` otherwise, and when the file ends inside a scan's data:
/// a scan counts only when a marker ends it.
fn scans_end(bytes: &[u8]) -> Option<usize> {
    /// A coefficient no scan has touched.
    const UNSEEN: u8 = u8::MAX;
    /// A component's id and the lowest bit each of its 64 coefficients has been coded down to.
    type Coded = (u8, [u8; 64]);
    // The frame: whether it is progressive, and its components.
    let mut frame: Option<(bool, Vec<Coded>)> = None;
    let mut i = 2usize;
    let end = loop {
        // Bytes between segments that announce no marker are skipped, as the decoders skip
        // them: the scans counted here are the ones they decode.
        match bytes.get(i) {
            Some(0xFF) => {}
            Some(_) => {
                i = i.saturating_add(1);
                continue;
            }
            None => break i,
        }
        let mut at = i.saturating_add(1);
        while bytes.get(at) == Some(&0xFF) {
            at = at.saturating_add(1);
        }
        let Some(&marker) = bytes.get(at) else { break i };
        let payload = at.saturating_add(3);
        match marker {
            0xD9 => break i,
            0x00 | 0x01 | 0xD0..=0xD8 => {
                i = at.saturating_add(1);
                continue;
            }
            _ => {}
        }
        let len = bytes.get(at.saturating_add(1)..payload).map(|l| usize::from(u16::from_be_bytes([l[0], l[1]])));
        let Some(seg) = len.filter(|len| *len >= 2).and_then(|len| bytes.get(payload..at.saturating_add(1).saturating_add(len))) else { break i };
        let mut next = payload.saturating_add(seg.len());
        match marker {
            // A frame header (not the Huffman tables, the reserved marker or the arithmetic
            // conditioning that share its range). A second one is a file nobody here reads.
            0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                if frame.is_some() {
                    return None;
                }
                let count = usize::from(*seg.get(5)?);
                let components = (0..count).map(|k| seg.get(6 + 3 * k).map(|id| (*id, [UNSEEN; 64]))).collect::<Option<Vec<_>>>()?;
                frame = Some((matches!(marker, 0xC2 | 0xCA), components));
            }
            0xDA => {
                let (progressive, components) = frame.as_mut()?;
                let count = usize::from(*seg.first()?);
                let (first, last, bits) = (*seg.get(1 + 2 * count)?, *seg.get(2 + 2 * count)?, *seg.get(3 + 2 * count)?);
                // A sequential scan codes every coefficient of its components whole.
                let (first, last, low) = if *progressive { (usize::from(first), usize::from(last), bits & 0x0F) } else { (0, 63, 0) };
                for k in 0..count {
                    let id = *seg.get(1 + 2 * k)?;
                    let (_, coded) = components.iter_mut().find(|(c, _)| *c == id)?;
                    for bit in coded.get_mut(first..=last.min(63))? {
                        *bit = (*bit).min(low);
                    }
                }
                // The scan's data runs to the next marker that is not a stuffed 0xFF, a restart
                // or a fill byte. Without one the file ends inside the scan.
                loop {
                    next = next.saturating_add(bytes.get(next..)?.iter().position(|b| *b == 0xFF)?);
                    match bytes.get(next.saturating_add(1)) {
                        Some(0x00 | 0xD0..=0xD7) => next = next.saturating_add(2),
                        Some(0xFF) => next = next.saturating_add(1),
                        Some(_) => break,
                        None => return None,
                    }
                }
            }
            _ => {}
        }
        i = next;
    };
    let (_, components) = frame?;
    (!components.is_empty() && components.iter().all(|(_, coded)| coded.iter().all(|bit| *bit == 0))).then_some(end)
}

/// The memory decoding JPEG `bytes` may take: what the frame in its header needs
/// ([`crate::extract::jpeg_limits`]), with room for what comes with a small picture. A file whose
/// frame can't be read from here (a segment before it is broken, see [`pixels_only`]) may still
/// decode: it gets what the largest frame allowed ([`MAX_PIXELS`]) needs, not the decoder's 8 GiB.
fn decoder_room(bytes: &[u8]) -> u64 {
    const LEAST: u64 = 64 << 20;
    const SIDE: usize = 8 << 10; // squared, MAX_PIXELS
    let (w, h, n) = crate::extract::jpeg_frame(bytes).unwrap_or((SIDE, SIDE, 4));
    crate::extract::jpeg_limits(w, h, n).max_alloc.max(LEAST)
}

/// JPEG `bytes` decoded, turned as `orientation` says and encoded again, with their resolution
/// and the ICC profile `bytes` carry.
///
/// A picture that is not all there is [`Undecoded::CutOff`]. Without `whole` the decoder's
/// warning that the data ends early says so. A caller whose file does not read to its end gives
/// `whole`, which decides in the warning's place: such a file gets the warning for its missing
/// end marker alone, or gets none though its scan is cut short.
fn encoded_again(bytes: &[u8], orientation: u16, whole: Option<fn(&[u8]) -> bool>) -> Result<(Vec<u8>, Carried), Undecoded> {
    #[cfg(test)]
    DECODES.with(|c| c.set(c.get().saturating_add(1)));
    let opts = craft_image_codecs::DecodeOptions {
        keep_orientation: false,
        limits: craft_image_codecs::Limits { max_pixels: MAX_PIXELS, max_alloc: decoder_room(bytes), ..Default::default() },
    };
    let mut img = craft_image_codecs::decode_as_with(craft_image_codecs::Format::Jpeg, bytes, &opts).map_err(|_| Undecoded::Unreadable)?;
    if whole.map_or_else(|| crate::cut_off(&img), |whole| !whole(bytes)) {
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
    /// The decoder gets memory for the frame the header names, and where that can't be read for
    /// the largest one that is decoded; never the gigabytes it allows itself.
    #[test]
    fn a_jpeg_is_decoded_in_the_memory_its_frame_needs() {
        let frame = |w: u16, h: u16| {
            let ([w0, w1], [h0, h1]) = (w.to_be_bytes(), h.to_be_bytes());
            vec![0xFF, 0xD8, 0xFF, 0xC0, 0, 17, 8, h0, h1, w0, w1, 3, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0, 0xFF, 0xD9]
        };
        assert_eq!(super::decoder_room(&frame(64, 64)), 64 << 20);
        let large = super::decoder_room(&frame(4000, 3000));
        assert!((4000 * 3000 * 3 * 8..4000 * 3000 * 3 * 11).contains(&large), "{large}");
        let unread = super::decoder_room(b"\xFF\xD8\xFF");
        assert!((super::MAX_PIXELS * 4 * 8..8 << 30).contains(&unread), "{unread}");
    }

    use super::*;
    use crate::tests::phone_jpeg;

    /// The scans a frame needs, told from the headers alone: one for every component, and in a
    /// progressive frame every coefficient refined to its last bit, each scan ended by a marker.
    #[test]
    fn the_scans_of_a_frame_are_all_there_or_not() {
        let segment = |marker: u8, payload: &[u8]| [&[0xFF, marker][..], &u16::try_from(payload.len() + 2).unwrap().to_be_bytes(), payload].concat();
        let frame = |marker: u8| segment(marker, &[8, 0, 8, 0, 8, 2, 1, 0x11, 0, 2, 0x11, 0]);
        // A scan of `components` over coefficients `first..=last`, down to bit `low`, with data.
        let scan = |components: &[u8], first: u8, last: u8, low: u8| {
            let mut payload = vec![u8::try_from(components.len()).unwrap()];
            payload.extend(components.iter().flat_map(|c| [*c, 0]));
            payload.extend([first, last, low]);
            [segment(0xDA, &payload), vec![0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD0, 0x56]].concat()
        };
        let file = |parts: &[Vec<u8>]| [&[0xFF, 0xD8][..], &parts.concat()].concat();
        let broken = vec![0xFF, 0xFE, 0x40, 0, b'x'];
        // Sequential: both components in one scan, or in one each.
        let both = file(&[frame(0xC0), scan(&[1, 2], 0, 63, 0), broken.clone()]);
        assert_eq!(scans_end(&both), Some(both.len() - broken.len()));
        assert_eq!(scans_end(&file(&[frame(0xC0), scan(&[1], 0, 63, 0), scan(&[2], 0, 63, 0), vec![0xFF, 0xD9]])).map(|end| end > 0), Some(true));
        assert_eq!(scans_end(&file(&[frame(0xC0), scan(&[1], 0, 63, 0), broken.clone()])), None, "the second component has no scan");
        // The file ends inside the scan's data: nothing says the scan is over.
        let open = file(&[frame(0xC0), scan(&[1, 2], 0, 63, 0)]);
        assert_eq!(scans_end(&open), None);
        assert_eq!(scans_end(&[&open[..], &[0xFF]].concat()), None);
        // Progressive: the first bits alone are not the picture.
        let dc = scan(&[1, 2], 0, 0, 1);
        let dc_last = scan(&[1, 2], 0, 0, 0);
        let ac = |c: u8, low: u8| scan(&[c], 1, 63, low);
        let all = [frame(0xC2), dc.clone(), ac(1, 1), ac(2, 1), dc_last.clone(), ac(1, 0), ac(2, 0)];
        assert!(scans_end(&file(&[all.concat(), broken.clone()])).is_some());
        // (The first passes are the decoder's to miss; what is counted is the last bit.)
        for missing in 4..all.len() {
            let mut parts = all.to_vec();
            parts.remove(missing);
            assert_eq!(scans_end(&file(&[parts.concat(), broken.clone()])), None, "without scan {missing}");
        }
        // No frame, two frames, a scan naming a component the frame has not.
        assert_eq!(scans_end(&file(std::slice::from_ref(&broken))), None);
        assert_eq!(scans_end(&file(&[frame(0xC0), frame(0xC0), scan(&[1, 2], 0, 63, 0), broken.clone()])), None);
        assert_eq!(scans_end(&file(&[frame(0xC0), scan(&[1, 3], 0, 63, 0), broken])), None);
    }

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
