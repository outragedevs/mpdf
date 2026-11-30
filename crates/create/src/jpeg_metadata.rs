//! A JPEG file carries more than its picture: EXIF (camera, author, GPS position, a thumbnail of
//! the picture before it was cropped), XMP, IPTC, comments, and often more files after its end
//! (a motion photo's video, a second picture). A JPEG is embedded in a PDF as it is, so all of that
//! would travel inside the PDF where no reader shows it. [`without_metadata`] leaves it behind
//! without touching the compressed picture.

use std::borrow::Cow;
use std::ops::Range;

/// The file's segments can't be told apart to its end, so what is metadata in it can't either.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Unreadable;

/// A JFIF header without a thumbnail: marker, length, then the 14 bytes of its fixed part.
const JFIF_LEN: usize = 18;

/// JPEG `bytes` without the segments that say something about the picture's origin instead of
/// its pixels, and without anything after its end. The compressed data is copied, never decoded.
///
/// Kept: everything decoding and colour need. That is every segment that is not an application
/// segment or a comment (tables, frame and scan headers, restart intervals), the JFIF header
/// (its density, without its thumbnail), the ICC profile (APP2 `ICC_PROFILE`) and Adobe's APP14,
/// which says how four components are stored.
///
/// Left behind: every other application segment (APP1 EXIF and XMP, APP13 IPTC and Photoshop
/// resources, APP2 MPF and FlashPix, APP11 JUMBF and the rest), comments, and the bytes after
/// the end-of-image marker.
///
/// The file is not trusted. Where its structure can't be read (a length under two, a segment cut
/// off by the end of the file, bytes between two segments that belong to neither) nobody can say what the bytes from there on are, so nothing is
/// copied and the answer is [`Unreadable`]: the caller embeds the pixels alone, encoded again, or
/// refuses the file. A file that just ends inside its compressed data is not that: all of it was
/// read. The caller reads resolution, colour and orientation from the original bytes first: of
/// those only the JFIF density, the ICC profile and APP14 are still here.
pub(crate) fn without_metadata(bytes: &[u8]) -> Result<Cow<'_, [u8]>, Unreadable> {
    // Two passes over the file and no list of what is left out: a file of nothing but two-byte
    // comments would make such a list many times its own size. The first pass measures.
    let (mut removed, mut added) = (0usize, 0usize);
    each_cut(bytes, |range, instead| {
        removed = removed.saturating_add(range.len());
        added = added.saturating_add(instead.map_or(0, <[u8]>::len));
    })?;
    if removed == 0 {
        return Ok(Cow::Borrowed(bytes));
    }
    // Never more than the file itself: a JFIF header takes the place of a longer one.
    let mut out = Vec::with_capacity(bytes.len().saturating_sub(removed).saturating_add(added));
    let mut at = 0;
    each_cut(bytes, |range, instead| {
        out.extend_from_slice(bytes.get(at..range.start).unwrap_or_default());
        out.extend_from_slice(instead.unwrap_or_default());
        at = range.end;
    })?;
    out.extend_from_slice(bytes.get(at..).unwrap_or_default());
    Ok(Cow::Owned(out))
}

/// Calls `cut` with each stretch of `bytes` that [`without_metadata`] leaves out and what is
/// written in its place, in file order and without overlaps; no stretch is empty. One pass over
/// the file with nothing kept between two stretches: every step moves forward by at least one
/// byte. [`Unreadable`] when a segment's bounds can't be told, whatever the segment is.
fn each_cut(bytes: &[u8], mut cut: impl FnMut(Range<usize>, Option<&[u8]>)) -> Result<(), Unreadable> {
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return Ok(());
    }
    // After a scan header comes compressed data, where 0xFF 0x00 stands for a data byte 0xFF.
    // Anywhere else a byte that is not 0xFF belongs to no segment: a decoder skips it, so it
    // would travel in the PDF unseen, whatever it says. Such a file is not copied.
    let mut in_scan = false;
    let mut i = 2usize;
    while let Some(&byte) = bytes.get(i) {
        if byte != 0xFF {
            if !in_scan {
                return Err(Unreadable);
            }
            i += 1;
            continue;
        }
        let start = i;
        // A marker may follow any number of 0xFF fill bytes.
        let mut at = i + 1;
        while bytes.get(at) == Some(&0xFF) {
            at += 1;
        }
        let Some(&marker) = bytes.get(at) else {
            // The file ends in fill bytes that announce nothing.
            cut(start..bytes.len(), None);
            break;
        };
        i = at + 1;
        match marker {
            // The end of the image: what follows is another file.
            0xD9 => {
                if i < bytes.len() {
                    cut(i..bytes.len(), None);
                }
                break;
            }
            0x00 if in_scan => {}
            // Markers without a segment.
            0xD8 | 0x01 | 0xD0..=0xD7 => {}
            _ => {
                let payload = i.saturating_add(2);
                let len = bytes.get(i..payload).map(|l| usize::from(u16::from_be_bytes([l[0], l[1]])));
                let end = len.filter(|len| *len >= 2).map(|len| i.saturating_add(len));
                // Without this segment's end there is no telling where the next one starts, so
                // the rest of the file could be anything: metadata, or another file.
                let seg = end.and_then(|end| bytes.get(payload..end)).ok_or(Unreadable)?;
                let end = payload.saturating_add(seg.len());
                if !kept(marker, seg) {
                    cut(start..end, None);
                } else if marker == 0xE0
                    && let Some(fixed) = seg.get(..12)
                    && seg.len() > 14
                {
                    // A JFIF header with a thumbnail: the header alone, saying it has none.
                    let mut plain = [0u8; JFIF_LEN];
                    plain[..4].copy_from_slice(&[0xFF, 0xE0, 0, 16]);
                    plain[4..16].copy_from_slice(fixed);
                    cut(start..end, Some(&plain));
                }
                // Compressed data follows a scan header alone: after any other segment between
                // two scans the next marker is due.
                in_scan = marker == 0xDA;
                i = end;
            }
        }
    }
    Ok(())
}

/// Whether the segment of `marker` starting with `seg` is needed to decode the picture or to
/// know its colours and resolution.
fn kept(marker: u8, seg: &[u8]) -> bool {
    match marker {
        0xE0 => seg.starts_with(b"JFIF\0"),
        0xE2 => seg.starts_with(b"ICC_PROFILE\0"),
        0xEE => seg.starts_with(b"Adobe"),
        // Every other application segment, and comments.
        0xE1 | 0xE3..=0xED | 0xEF | 0xFE => false,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
        let mut seg = vec![0xFF, marker];
        seg.extend_from_slice(&u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
        seg.extend_from_slice(payload);
        seg
    }

    #[test]
    fn segments_between_scans_and_the_bytes_after_the_end_are_left_behind() {
        let table = segment(0xC4, &[0x10, 1, 2, 3]);
        let scan = segment(0xDA, &[1, 1, 0, 0, 63, 0]);
        // Compressed data with a stuffed 0xFF, a restart marker and bytes that look like a length.
        let data = [0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD0, 0xFF, 0x00, 0xFE, 0x00, 0x01];
        let file = [
            &[0xFF, 0xD8][..],
            &segment(0xE1, b"Exif\0\0 first"),
            &table,
            &scan,
            &data,
            &segment(0xFE, b"between the scans"),
            &table,
            // Fill bytes before a marker go with the segment they announce.
            &[0xFF, 0xFF],
            &segment(0xED, b"Photoshop 3.0\08BIM"),
            &scan,
            &data,
            &[0xFF, 0xD9],
            b"a video after the end",
        ]
        .concat();
        let plain = [&[0xFF, 0xD8][..], &table, &scan, &data, &table, &scan, &data, &[0xFF, 0xD9]].concat();
        assert_eq!(without_metadata(&file).unwrap(), plain);
        // Nothing to leave behind: the same bytes, not a copy.
        assert!(matches!(without_metadata(&plain), Ok(Cow::Borrowed(_))));
        assert!(matches!(without_metadata(b"\x89PNG\r\n\x1a\n"), Ok(Cow::Borrowed(_))));
    }

    #[test]
    fn only_the_segments_the_picture_needs_are_kept() {
        let icc = segment(0xE2, b"ICC_PROFILE\0\x01\x01profile");
        let adobe = segment(0xEE, b"Adobe\0\x64\0\0\0\0\x02");
        let jfif = segment(0xE0, b"JFIF\0\x01\x02\x01\0\x90\0\x48\0\0");
        let frame = segment(0xC0, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]);
        let mut with_thumbnail = b"JFIF\0\x01\x02\x01\0\x90\0\x48\x01\x01".to_vec();
        with_thumbnail.extend_from_slice(b"rgb");
        let others: Vec<Vec<u8>> = [
            (0xE0, &b"JFXX\0\x10thumbnail"[..]),
            (0xE2, b"MPF\0second picture"),
            (0xE2, b"FPXR\0"),
            (0xEE, b"Other"),
            (0xEB, b"JP\0\0jumbf"),
            (0xEC, b"Ducky"),
            (0xEF, b"anything"),
            (0xFE, b"a comment"),
        ]
        .iter()
        .map(|(marker, payload)| segment(*marker, payload))
        .collect();
        let file = [&[0xFF, 0xD8][..], &segment(0xE0, &with_thumbnail), &others.concat(), &icc, &adobe, &frame, &[0xFF, 0xD9]].concat();
        // The thumbnail of the JFIF header goes; its version and density stay.
        assert_eq!(without_metadata(&file).unwrap(), [&[0xFF, 0xD8][..], &jfif, &icc, &adobe, &frame, &[0xFF, 0xD9]].concat());
    }

    #[test]
    fn a_file_that_cannot_be_read_to_its_end_is_not_copied() {
        let frame = segment(0xC0, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]);
        let scan = segment(0xDA, &[1, 1, 0, 0, 63, 0]);
        let head = [&[0xFF, 0xD8][..], &segment(0xFE, b"hello"), &frame].concat();
        // A length under two, a segment cut off by the end of the file, a marker without a
        // length: whether the segment would have been kept or not, and before a scan or after.
        let broken: [&[u8]; 9] = [
            &[0xFF, 0xDB, 0, 1, 9, 9],
            &[0xFF, 0xDB, 0, 60, 1, 2],
            &[0xFF, 0xDB, 0],
            &[0xFF, 0xDB],
            &[0xFF, 0xE1, 0, 60, b'E', b'x', b'i', b'f'],
            &[0xFF, 0xFE, 0xFF, 0xFF, b'x'],
            &[0xFF, 0xE1, 0],
            &[0xFF, 0xED, 0, 0, b'8'],
            &[0xFF, 0xFF, 0xC4],
        ];
        for tail in broken {
            for head in [head.clone(), [&head[..], &scan, &[1, 2, 3]].concat()] {
                // What follows the broken segment would be read as segments again, were it not
                // for the stop: an EXIF block and the end of the image.
                let rest = [&segment(0xE1, b"Exif\0\0 after")[..], &[0xFF, 0xD9]].concat();
                assert_eq!(without_metadata(&[&head[..], tail].concat()).err(), Some(Unreadable), "{tail:?}");
                assert_eq!(without_metadata(&[&head[..], tail, &rest].concat()).err(), Some(Unreadable), "{tail:?}");
            }
        }
        // A file that ends in its compressed data was read to its end: it stays as far as it
        // goes, without the fill bytes that announce nothing.
        let clean = [&[0xFF, 0xD8][..], &frame, &scan, &[1, 2, 0xFF, 0x00, 3]].concat();
        for tail in [&[][..], &[0xFF], &[0xFF, 0xFF]] {
            let file = [&head[..], &scan, &[1, 2, 0xFF, 0x00, 3], tail].concat();
            assert_eq!(without_metadata(&file).unwrap(), clean, "{tail:?}");
        }
    }

    #[test]
    fn bytes_between_segments_that_belong_to_none_are_not_copied() {
        let frame = segment(0xC0, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]);
        let table = segment(0xC4, &[0x10, 1, 2, 3]);
        let scan = segment(0xDA, &[1, 1, 0, 0, 63, 0]);
        let data = [0x12, 0xFF, 0x00, 0x34];
        let note = b"a note no reader shows";
        let end = [0xFF, 0xD9];
        // A decoder skips bytes that are not 0xFF where a marker is due, so they would be embedded
        // unseen: right after the start, between two headers, before the first scan, and after a
        // table that follows a scan's data.
        let hidden: [Vec<u8>; 4] = [
            [&[0xFF, 0xD8][..], note, &frame, &scan, &data, &end].concat(),
            [&[0xFF, 0xD8][..], &frame, note, &table, &scan, &data, &end].concat(),
            [&[0xFF, 0xD8][..], &frame, &table, note, &scan, &data, &end].concat(),
            [&[0xFF, 0xD8][..], &frame, &scan, &data, &table, note, &scan, &data, &end].concat(),
        ];
        for file in hidden {
            assert_eq!(without_metadata(&file).err(), Some(Unreadable), "{file:?}");
        }
        // The same bytes right after a scan header are the picture's compressed data.
        let file = [&[0xFF, 0xD8][..], &frame, &scan, note, &end].concat();
        assert!(matches!(without_metadata(&file), Ok(Cow::Borrowed(_))));
    }

    #[test]
    fn a_file_of_a_million_tiny_segments_needs_no_list_of_them() {
        // A million comments of no text at all, four bytes each, then the picture's frame.
        const COMMENTS: usize = 1_000_000;
        let frame = segment(0xC0, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]);
        let mut file = vec![0xFF, 0xD8];
        for _ in 0..COMMENTS {
            file.extend_from_slice(&[0xFF, 0xFE, 0, 2]);
        }
        file.extend_from_slice(&frame);
        file.extend_from_slice(&[0xFF, 0xD9]);
        // Each stretch left out is handed over and forgotten: what the walk holds between two of
        // them is the closure's own state, here one number, however many there are.
        let mut seen = 0usize;
        let count = |range: Range<usize>, instead: Option<&[u8]>| {
            assert_eq!((range.len(), instead), (4, None));
            seen += 1;
        };
        assert!(std::mem::size_of_val(&count) <= std::mem::size_of::<usize>());
        each_cut(&file, count).unwrap();
        assert_eq!(seen, COMMENTS);
        // And the result is allocated once, for what is kept and no more.
        let plain = [&[0xFF, 0xD8][..], &frame, &[0xFF, 0xD9]].concat();
        let Ok(Cow::Owned(out)) = without_metadata(&file) else { panic!("nothing was left out") };
        assert_eq!(out, plain);
        assert_eq!(out.capacity(), plain.len());
        // A JFIF header that loses its thumbnail never makes the output longer than the file.
        let mut jfif = b"JFIF\0\x01\x02\x01\0\x90\0\x48\x01\x01".to_vec();
        jfif.push(b'x');
        let file = [&[0xFF, 0xD8][..], &segment(0xE0, &jfif), &frame, &[0xFF, 0xD9]].concat();
        let Ok(Cow::Owned(out)) = without_metadata(&file) else { panic!("the thumbnail stayed") };
        assert!(out.capacity() <= file.len(), "{} > {}", out.capacity(), file.len());
    }
}
