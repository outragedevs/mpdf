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

/// The fixed part of a JFIF header's payload that is kept as the file has it: `JFIF\0`, the
/// version, the density unit and the two densities. The size of its thumbnail follows.
const JFIF_FIXED: usize = 12;
/// A JFIF header's payload without a thumbnail: [`JFIF_FIXED`], then a thumbnail of 0 × 0.
const JFIF_PAYLOAD: usize = JFIF_FIXED + 2;
/// The payload of Adobe's APP14: `Adobe`, a version, two flag words and the colour transform.
const ADOBE_PAYLOAD: usize = 12;
/// What comes before the profile bytes in an ICC chunk: `ICC_PROFILE\0`, the chunk's number and
/// the number of chunks.
const ICC_HEAD: usize = 14;

/// JPEG `bytes` without the segments that say something about the picture's origin instead of
/// its pixels, and without anything after its end. The compressed data is copied, never decoded.
///
/// Kept, as they are, are the segments decoding needs and no others: frame headers (SOF),
/// Huffman, arithmetic and quantisation tables (DHT, DAC, DQT), the restart interval (DRI),
/// scan headers (SOS) with their compressed data and its restart markers (RST), the number of
/// lines (DNL) and the end of the image (EOI).
///
/// Kept besides are the three application segments that say what the samples mean, each cut
/// down to what says so, so that nothing can ride along behind it:
/// - the first JFIF header (APP0 `JFIF`): its version and density, saying it has no thumbnail;
/// - Adobe's APP14, which says how three or four components are stored: its twelve bytes;
/// - the ICC profile (APP2 `ICC_PROFILE`): its chunks, when they are a whole profile the way
///   the importer reads one (every chunk from one to the count they all name, each once, in
///   any order) and hold at least as many bytes as the profile says it is long
///   ([`declared_profile`]). Each chunk is cut down to its bytes of that length, so nothing
///   rides along behind the profile's end. That profile is what the image's colour space in
///   the PDF holds too. Chunks that are no such profile are read by nothing, and are left
///   behind.
///
/// Left behind: every other application segment (APP1 EXIF and XMP, APP13 IPTC and Photoshop
/// resources, APP2 MPF and FlashPix, APP11 JUMBF, a second JFIF header and the rest), comments,
/// segments under reserved markers and markers of other JPEG codings, which no decoder of this
/// picture reads (it skips them or refuses the file for them), what follows the fixed part of
/// the three segments above, and the bytes after the end-of-image marker.
///
/// The file is not trusted. Where nobody can say what its bytes are, or what a decoder makes of
/// them, nothing is copied and the answer is [`Unreadable`]: the caller embeds the pixels alone,
/// encoded again, or refuses the file. That is so where the structure can't be read (a length
/// under two, a segment cut off by the end of the file, bytes between two segments that belong
/// to neither), and where a segment that decides the colours can't be checked: an Adobe segment
/// that is too short, names no known transform or comes twice, and the segments of
/// hierarchical coding (DHP, EXP), which neither can be left out nor are decoded by anything
/// here. A file that just
/// ends inside its compressed data is not that: all of it was read. The caller reads resolution,
/// colour and orientation from the original bytes first: of those only the JFIF density, the
/// ICC profile and APP14 are still here.
pub(crate) fn without_metadata(bytes: &[u8]) -> Result<Cow<'_, [u8]>, Unreadable> {
    // Passes over the file and no list of what is left out: a file of nothing but two-byte
    // comments would make such a list many times its own size. The first pass says whether the
    // ICC chunks are a profile and how much of each belongs to it, which only the last of them
    // tells; the second measures.
    let profile = each_cut(bytes, None, |_, _| {})?;
    let (mut removed, mut added) = (0usize, 0usize);
    each_cut(bytes, profile, |range, instead| {
        removed = removed.saturating_add(range.len());
        added = added.saturating_add(instead.map_or(0, <[u8]>::len));
    })?;
    if removed == 0 {
        return Ok(Cow::Borrowed(bytes));
    }
    // Never more than the file itself: what is written in a stretch's place is never longer.
    let mut out = Vec::new();
    out.try_reserve_exact(bytes.len().saturating_sub(removed).saturating_add(added)).map_err(|_| Unreadable)?;
    let mut at = 0;
    each_cut(bytes, profile, |range, instead| {
        out.extend_from_slice(bytes.get(at..range.start).unwrap_or_default());
        out.extend_from_slice(instead.unwrap_or_default());
        at = range.end;
    })?;
    out.extend_from_slice(bytes.get(at..).unwrap_or_default());
    Ok(Cow::Owned(out))
}

/// What becomes of a segment.
#[derive(Debug, PartialEq, Eq)]
enum Part {
    /// Kept as it is.
    Whole,
    /// Left out.
    Dropped,
    /// Its first bytes are kept (this many of its payload), `then` follows them, and its length
    /// says so: whatever else it held is left out.
    Head(usize, &'static [u8]),
}

/// How many bytes of profile data each ICC chunk keeps, by the chunk's number.
type IccKept = [u16; 256];

/// The length an ICC profile says it has: its first four bytes, big-endian (ICC.1, 7.2.2).
/// `None` when that is less than the 128-byte header every profile has, or more than the
/// `available` bytes there are: such bytes are no profile.
fn declared_size(first: [u8; 4], available: usize) -> Option<usize> {
    let declared = usize::try_from(u32::from_be_bytes(first)).ok()?;
    (ICC_PROFILE_HEADER..=available).contains(&declared).then_some(declared)
}

/// The size of the header every ICC profile starts with.
const ICC_PROFILE_HEADER: usize = 128;

/// ICC `profile` as long as it says it is: bytes behind its declared length are no part of it
/// and are cut off, whatever they are. `None` when the bytes are no profile by their length
/// ([`declared_size`]). The rule [`without_metadata`] cuts a JPEG's ICC chunks by, so the
/// profile in the embedded JPEG and the one in the PDF's colour space are the same bytes.
pub(crate) fn declared_profile(mut profile: Vec<u8>) -> Option<Vec<u8>> {
    let declared = declared_size(*profile.first_chunk::<4>()?, profile.len())?;
    profile.truncate(declared);
    Some(profile)
}

/// What the walk remembers of the segments it has passed, to judge the next one.
struct Seen {
    jfif: bool,
    adobe: bool,
    /// How much of each ICC chunk is kept, which a walk before this one found out
    /// ([`Seen::icc_kept`]). `None`: the chunks are no profile, and none is kept.
    keep_icc: Option<IccKept>,
    /// The ICC chunks so far: the count the first one named, how many came, which numbers
    /// came (one bit each), and whether one of them didn't fit the others.
    icc_count: u8,
    icc_chunks: usize,
    icc_numbers: [u64; 4],
    icc_odd: bool,
    /// By chunk number: how many bytes of profile data the chunk holds, and the first four
    /// of them (the profile's length is its first four bytes, wherever the chunks split it).
    icc_sizes: IccKept,
    icc_firsts: [[u8; 4]; 256],
}

impl Seen {
    /// What becomes of the segment of `marker` with payload `seg`: whether decoding the picture
    /// or knowing its colours and resolution needs it, and how much of it. [`Unreadable`] for
    /// one that decides the colours and can't be checked, or that can neither be left out nor
    /// decoded.
    fn part(&mut self, marker: u8, seg: &[u8]) -> Result<Part, Unreadable> {
        Ok(match marker {
            // Frame headers, Huffman tables, arithmetic conditioning, quantisation tables, the
            // number of lines, the restart interval and scan headers: what a decoder reads.
            0xC0..=0xC7 | 0xC9..=0xCF | 0xDA..=0xDD => Part::Whole,
            // Hierarchical coding (DHP, EXP) changes what the frames after it mean: leaving
            // it out is not safe, and nothing here shows such a picture.
            0xDE | 0xDF => return Err(Unreadable),
            // The first JFIF header: its fixed part, with a thumbnail of no size.
            0xE0 if !self.jfif && seg.starts_with(b"JFIF\0") && seg.len() >= JFIF_PAYLOAD => {
                self.jfif = true;
                Part::Head(JFIF_FIXED, &[0, 0])
            }
            // An ICC chunk, as the importer counts them: a shorter segment is none to it.
            0xE2 if seg.starts_with(b"ICC_PROFILE\0") && seg.len() >= ICC_HEAD => {
                self.icc_chunk(seg);
                let data = seg.len().saturating_sub(ICC_HEAD);
                let number = seg.get(ICC_HEAD - 2).copied().unwrap_or_default();
                match self.keep_icc.as_ref().and_then(|kept| kept.get(usize::from(number))).map(|kept| usize::from(*kept)) {
                    None => Part::Dropped,
                    Some(kept) if kept >= data => Part::Whole,
                    // The profile ends inside this chunk, or before it: what follows its end
                    // is left out. A chunk left empty stays, so the others keep their count.
                    Some(kept) => Part::Head(ICC_HEAD.saturating_add(kept), &[]),
                }
            }
            0xEE if seg.starts_with(b"Adobe") => {
                // Decoders differ in what they make of a short or second Adobe segment, and
                // only transforms 0 to 2 are defined.
                if self.adobe || seg.get(ADOBE_PAYLOAD - 1).is_none_or(|transform| *transform > 2) {
                    return Err(Unreadable);
                }
                self.adobe = true;
                Part::Head(ADOBE_PAYLOAD, &[])
            }
            // Every other application segment, comments, and what is under a reserved marker
            // (0x02 to 0xBF, JPG, JPGn) or belongs to another coding: a decoder of this picture
            // skips it, or refuses the file for it, so the picture is the same without it.
            _ => Part::Dropped,
        })
    }

    /// Counts ICC chunk `seg` (an APP2 payload of `ICC_PROFILE\0`, the chunk's number and the
    /// number of chunks, then profile bytes). The chunks are a profile when each names the
    /// same count and every number from one to it came once, in any order: the rule the
    /// importer reads the profile by, so what is kept here is what the PDF's colour space holds.
    fn icc_chunk(&mut self, seg: &[u8]) {
        let (Some(&number), Some(&count)) = (seg.get(ICC_HEAD - 2), seg.get(ICC_HEAD - 1)) else { return };
        if self.icc_chunks == 0 {
            self.icc_count = count;
        }
        self.icc_chunks = self.icc_chunks.saturating_add(1);
        let bit = 1u64 << (number % 64);
        let came = self.icc_numbers.get_mut(usize::from(number / 64));
        match came {
            Some(word) if number >= 1 && number <= count && count == self.icc_count && *word & bit == 0 => {
                *word |= bit;
                let data = seg.get(ICC_HEAD..).unwrap_or_default();
                if let Some(size) = self.icc_sizes.get_mut(usize::from(number)) {
                    *size = u16::try_from(data.len()).unwrap_or(u16::MAX);
                }
                if let Some(first) = self.icc_firsts.get_mut(usize::from(number)) {
                    for (to, from) in first.iter_mut().zip(data) {
                        *to = *from;
                    }
                }
            }
            _ => self.icc_odd = true,
        }
    }

    /// How much of each ICC chunk that came belongs to the profile, by the chunk's number.
    /// `None` when the chunks are no profile: they are not a whole set, or the bytes they
    /// hold together are fewer than the profile says it is long, or it says it is shorter
    /// than a profile's header ([`declared_size`]). The profile's bytes are the chunks' in
    /// the order of their numbers, and it ends where it says it does: a chunk keeps what
    /// lies before that end, the chunk it falls in loses what follows it, and those after
    /// it keep nothing.
    fn icc_kept(&self) -> Option<IccKept> {
        if self.icc_odd || self.icc_chunks != usize::from(self.icc_count) {
            return None;
        }
        let numbers = 1..=usize::from(self.icc_count);
        let sizes = || numbers.clone().filter_map(|n| self.icc_sizes.get(n)).map(|size| usize::from(*size));
        let mut first = [0u8; 4];
        let bytes = numbers
            .clone()
            .filter_map(|n| Some((self.icc_firsts.get(n)?, usize::from(*self.icc_sizes.get(n)?))))
            .flat_map(|(four, size)| four.iter().take(size));
        let mut got = 0usize;
        for (to, from) in first.iter_mut().zip(bytes) {
            *to = *from;
            got = got.saturating_add(1);
        }
        if got < first.len() {
            return None;
        }
        let mut left = declared_size(first, sizes().fold(0usize, usize::saturating_add))?;
        let mut kept = [0u16; 256];
        for n in numbers {
            let size = self.icc_sizes.get(n).copied().unwrap_or_default();
            let keep = size.min(u16::try_from(left).unwrap_or(u16::MAX));
            if let Some(slot) = kept.get_mut(n) {
                *slot = keep;
            }
            left = left.saturating_sub(usize::from(keep));
        }
        Some(kept)
    }
}

/// Calls `cut` with each stretch of `bytes` that [`without_metadata`] leaves out and what is
/// written in its place, in file order and without overlaps; no stretch is empty, and what is
/// written in its place is never longer than it. One pass over the file with nothing kept
/// between two stretches but [`Seen`]: every step moves forward by at least one byte.
/// Of each ICC chunk `keep_icc` says how much stays, and without it they all go; the answer is
/// how much of those in the file belongs to a profile ([`Seen::icc_kept`]), which is what
/// `keep_icc` is to be.
/// [`Unreadable`] when a segment's bounds can't be told, whatever the segment is, and when a
/// segment that decides the colours can't be checked ([`Seen::part`]).
fn each_cut(bytes: &[u8], keep_icc: Option<IccKept>, mut cut: impl FnMut(Range<usize>, Option<&[u8]>)) -> Result<Option<IccKept>, Unreadable> {
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return Ok(None);
    }
    let mut seen = Seen {
        jfif: false,
        adobe: false,
        keep_icc,
        icc_count: 0,
        icc_chunks: 0,
        icc_numbers: [0; 4],
        icc_odd: false,
        icc_sizes: [0; 256],
        icc_firsts: [[0; 4]; 256],
    };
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
                match seen.part(marker, seg)? {
                    Part::Whole => {}
                    Part::Dropped => cut(start..end, None),
                    Part::Head(head, then) => {
                        let head = head.min(seg.len());
                        // A segment's length counts its own two bytes. The new one is never
                        // more than the old, which fit in them.
                        let length = u16::try_from(head.saturating_add(then.len()).saturating_add(2)).map_err(|_| Unreadable)?;
                        if usize::from(length) != seg.len().saturating_add(2) {
                            cut(i..payload, Some(&length.to_be_bytes()));
                        }
                        if seg.get(head..) != Some(then) {
                            cut(payload.saturating_add(head)..end, (!then.is_empty()).then_some(then));
                        }
                    }
                }
                // Compressed data follows a scan header alone: after any other segment between
                // two scans the next marker is due.
                in_scan = marker == 0xDA;
                i = end;
            }
        }
    }
    Ok(seen.icc_kept())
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

    /// `len` bytes that say, as an ICC profile's first four do, that they are `declared` long.
    fn profile_saying(declared: u32, len: usize) -> Vec<u8> {
        let mut profile: Vec<u8> = (0..len).map(|i| i as u8).collect();
        profile[..4].copy_from_slice(&declared.to_be_bytes());
        profile
    }

    /// An ICC chunk: number `number` of `count`, holding `data`.
    fn icc_chunk(number: u8, count: u8, data: &[u8]) -> Vec<u8> {
        segment(0xE2, &[&b"ICC_PROFILE\0"[..], &[number, count], data].concat())
    }

    #[test]
    fn only_the_segments_the_picture_needs_are_kept() {
        let icc = icc_chunk(1, 1, &profile_saying(200, 200));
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

    /// Whether `needle` is somewhere in `hay`.
    fn has(hay: &[u8], needle: &[u8]) -> bool {
        hay.windows(needle.len()).any(|w| w == needle)
    }

    /// The segments that are kept for what they say of the colours are kept as far as they say
    /// it. They were kept whole by their first bytes alone: a segment starting with `Adobe`,
    /// `JFIF` or `ICC_PROFILE` carried whatever followed into the PDF.
    #[test]
    fn nothing_rides_along_in_a_segment_that_is_kept() {
        const RIDER: &[u8] = b"Erika Mustermann, Freiberg";
        let frame = segment(0xC0, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]);
        let end = [0xFF, 0xD9];
        let file = |segments: &[&[u8]]| [&[0xFF, 0xD8][..], &segments.concat(), &frame, &end].concat();
        let adobe = b"Adobe\0\x64\0\0\0\0\x02";
        let jfif = b"JFIF\0\x01\x02\x01\0\x90\0\x48\0\0";
        let plain = |payload: &[u8], marker: u8| file(&[&segment(marker, payload)]);

        // Adobe's APP14 is its twelve bytes, and its length says so.
        let ridden = file(&[&segment(0xEE, &[adobe, RIDER].concat())]);
        assert_eq!(without_metadata(&ridden).unwrap(), plain(adobe, 0xEE));
        // One that can't be checked decides the colours all the same, so the file isn't copied:
        // too short for its transform, a transform nobody defined, or a second one.
        let unchecked: [Vec<u8>; 4] = [
            segment(0xEE, &[&b"Adobe"[..], RIDER].concat()[..11]),
            segment(0xEE, b"Adobe"),
            segment(0xEE, &[&adobe[..11], &[3], RIDER].concat()),
            [segment(0xEE, adobe), segment(0xEE, &[adobe, RIDER].concat())].concat(),
        ];
        for segments in unchecked {
            assert_eq!(without_metadata(&file(&[&segments])).err(), Some(Unreadable), "{segments:?}");
        }

        // A JFIF header is its version and density, without a thumbnail and without what
        // follows one: with a thumbnail size and bytes after it, and with bytes after no
        // thumbnail.
        for tail in [[&[1, 1][..], RIDER].concat(), [&[0, 0][..], RIDER].concat(), vec![9, 9]] {
            let ridden = file(&[&segment(0xE0, &[&jfif[..12], &tail].concat())]);
            assert_eq!(without_metadata(&ridden).unwrap(), plain(jfif, 0xE0), "{tail:?}");
        }
        // One too short to hold a density says nothing, and neither does a second one.
        let short = segment(0xE0, &[&b"JFIF\0"[..], &RIDER[..8]].concat());
        assert_eq!(without_metadata(&file(&[&short])).unwrap(), file(&[]));
        let twice = [segment(0xE0, jfif), segment(0xE0, &[&jfif[..12], RIDER].concat())].concat();
        assert_eq!(without_metadata(&file(&[&twice])).unwrap(), plain(jfif, 0xE0));

        // ICC chunks are kept when they are a profile: each of the count they all name, once,
        // in any order.
        let chunk = icc_chunk;
        let whole = profile_saying(200, 200);
        let whole = whole.as_slice();
        let profile = file(&[&chunk(2, 2, &whole[90..]), &chunk(1, 2, &whole[..90])]);
        assert!(matches!(without_metadata(&profile), Ok(Cow::Borrowed(_))));
        // Chunks that are none are read by nobody, whatever their first bytes say: a number of
        // zero or past the count, a count of zero, a missing chunk, one that comes twice, counts
        // that differ, and a segment too short to be a chunk.
        let no_profile: [Vec<u8>; 8] = [
            chunk(0, 1, RIDER),
            chunk(2, 1, RIDER),
            chunk(1, 0, RIDER),
            chunk(1, 2, RIDER),
            [chunk(1, 1, whole), chunk(1, 1, RIDER)].concat(),
            [chunk(1, 2, whole), chunk(2, 3, RIDER)].concat(),
            [chunk(1, 2, whole), chunk(2, 2, whole), chunk(3, 2, RIDER)].concat(),
            segment(0xE2, b"ICC_PROFILE\0\x01"),
        ];
        for segments in no_profile {
            assert_eq!(without_metadata(&file(&[&segments])).unwrap(), file(&[]), "{segments:?}");
        }
    }

    /// An ICC profile says how long it is, and ends there. Bytes behind that end, inside the
    /// chunks, are no part of it: nothing reads them for colour, so they would travel in the
    /// PDF unseen. Each chunk keeps its bytes of the profile and no more, wherever the end
    /// falls, and bytes that are no profile by their length go altogether.
    #[test]
    fn nothing_rides_along_behind_the_end_an_icc_profile_declares() {
        const RIDER: &[u8] = b"Erika Mustermann, Freiberg";
        let frame = segment(0xC0, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]);
        let file = |segments: &[&[u8]]| [&[0xFF, 0xD8][..], &segments.concat(), &frame, &[0xFF, 0xD9]].concat();
        let whole = profile_saying(200, 200);
        let ridden = [&whole[..], RIDER].concat();
        let assembled = |jpeg: &[u8]| craft_image_codecs::jpeg_probe::probe_jpeg(jpeg).unwrap().icc;

        // In one chunk: the chunk is the profile, and its length says so.
        let out = without_metadata(&file(&[&icc_chunk(1, 1, &ridden)])).unwrap().into_owned();
        assert_eq!(out, file(&[&icc_chunk(1, 1, &whole)]));
        // In the last of two chunks, written first: the order of their numbers decides.
        let out = without_metadata(&file(&[&icc_chunk(2, 2, &ridden[90..]), &icc_chunk(1, 2, &ridden[..90])])).unwrap().into_owned();
        assert_eq!(out, file(&[&icc_chunk(2, 2, &whole[90..]), &icc_chunk(1, 2, &whole[..90])]));
        // The end falls in the first chunk: the second holds nothing of the profile and stays
        // empty, so the count both name still holds.
        let late = [&icc_chunk(1, 2, &ridden[..210]), &icc_chunk(2, 2, &ridden[210..])[..]].concat();
        let out = without_metadata(&file(&[&late])).unwrap().into_owned();
        assert_eq!(out, file(&[&icc_chunk(1, 2, &whole), &icc_chunk(2, 2, b"")]));
        assert!(!has(&out, RIDER) && !has(&out, &RIDER[10..]));
        // The length is the profile's first four bytes, wherever the chunks split them.
        let split = [&icc_chunk(1, 3, &ridden[..3]), &icc_chunk(2, 3, &ridden[3..150])[..], &icc_chunk(3, 3, &ridden[150..])].concat();
        let out = without_metadata(&file(&[&split])).unwrap().into_owned();
        assert_eq!(assembled(&out), Some(whole.clone()));
        // What is kept is what the importer reads from the file for the PDF's colour space.
        for jpeg in [file(&[&icc_chunk(1, 1, &ridden)]), file(&[&late]), file(&[&split])] {
            assert_eq!(assembled(&jpeg).and_then(declared_profile), Some(whole.clone()));
        }
        // A profile whose bytes end where it says is kept as it is.
        assert!(matches!(without_metadata(&file(&[&icc_chunk(1, 1, &whole)])), Ok(Cow::Borrowed(_))));

        // No profile by its length: longer than the bytes there are, shorter than a profile's
        // header, or too short to say. Its chunks go, and the importer reads none either.
        let not_one = [profile_saying(201, 200), profile_saying(127, 200), profile_saying(0, 200), RIDER.to_vec(), vec![0, 0, 0]];
        for bytes in not_one {
            let jpeg = file(&[&icc_chunk(1, 1, &bytes)]);
            assert_eq!(without_metadata(&jpeg).unwrap(), file(&[]), "{bytes:?}");
            assert_eq!(assembled(&jpeg).and_then(declared_profile), None, "{bytes:?}");
        }
        assert_eq!(declared_profile(profile_saying(128, 128)).map(|p| p.len()), Some(128));
    }

    /// Only the segments decoding needs are kept by their marker. Every marker that was not an
    /// application segment or a comment was: a segment under a reserved marker, with a length
    /// that is right, went into the PDF with whatever it held.
    #[test]
    fn a_segment_no_decoder_reads_is_left_behind_whatever_its_marker() {
        const RIDER: &[u8] = b"Erika Mustermann, Freiberg";
        let frame = segment(0xC0, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]);
        let scan = segment(0xDA, &[1, 1, 0, 0, 63, 0]);
        let data = [0x12, 0xFF, 0x00, 0x34];
        let end = [0xFF, 0xD9];
        let plain = [&[0xFF, 0xD8][..], &frame, &scan, &data, &end].concat();
        // Reserved markers, JPG and its extensions, and the markers of JPEG 2000 and JPEG-LS:
        // before the frame, between the frame and the scan, and after the scan's data.
        for marker in [0x02, 0x4F, 0x51, 0x90, 0xBF, 0xC8, 0xF0, 0xF7, 0xF8, 0xFD] {
            let odd = segment(marker, RIDER);
            for file in [
                [&[0xFF, 0xD8][..], &odd, &frame, &scan, &data, &end].concat(),
                [&[0xFF, 0xD8][..], &frame, &odd, &scan, &data, &end].concat(),
                [&[0xFF, 0xD8][..], &frame, &scan, &data, &odd, &end].concat(),
            ] {
                let out = without_metadata(&file).unwrap();
                assert!(!has(&out, RIDER), "marker {marker:#04X} is kept");
                assert_eq!(out, plain, "marker {marker:#04X}");
            }
        }
        // What a decoder reads stays as it is: every frame kind, Huffman and arithmetic tables,
        // quantisation tables, the restart interval and the number of lines.
        for marker in [0xC0, 0xC1, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC9, 0xCA, 0xCB, 0xCC, 0xCD, 0xCE, 0xCF, 0xDB, 0xDC, 0xDD] {
            let file = [&[0xFF, 0xD8][..], &segment(marker, &[0, 1, 2, 3]), &frame, &scan, &data, &end].concat();
            assert!(matches!(without_metadata(&file), Ok(Cow::Borrowed(_))), "marker {marker:#04X}");
        }
        // Hierarchical coding can neither be left out nor shown: the file isn't copied.
        for marker in [0xDE, 0xDF] {
            let file = [&[0xFF, 0xD8][..], &segment(marker, RIDER), &frame, &scan, &data, &end].concat();
            assert_eq!(without_metadata(&file).err(), Some(Unreadable), "marker {marker:#04X}");
        }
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
        each_cut(&file, None, count).unwrap();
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
