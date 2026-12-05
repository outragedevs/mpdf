//! Pixel difference between two screenshots, to show a renderer change draws the same page.

use std::io::Read as _;
use std::path::Path;

/// Largest PNG file read; a 5120×2880 screenshot is well under this.
const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;
/// Most bytes one image may take decoded, and again as RGBA (8192×8192 RGBA). `compare` holds
/// two images and briefly a third buffer, so it stays under 1 GiB.
const MAX_DECODED_BYTES: usize = 256 * 1024 * 1024;

/// How far two images of the same size are apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Diff {
    /// The largest difference of any one channel (R, G, B or A) at any pixel.
    pub max_channel: u8,
    /// Pixels where at least one channel differs.
    pub pixels_differing: u64,
}

/// Compares two PNGs pixel by pixel after converting both to 8-bit RGBA. Different sizes are
/// an error, as are files that are not PNGs.
pub fn compare(a: &Path, b: &Path) -> Result<Diff, String> {
    let (wa, ha, pa) = read_rgba(a)?;
    let (wb, hb, pb) = read_rgba(b)?;
    if (wa, ha) != (wb, hb) {
        return Err(format!("the images differ in size: {} is {wa}×{ha}, {} is {wb}×{hb}", a.display(), b.display()));
    }
    let mut diff = Diff { max_channel: 0, pixels_differing: 0 };
    for (x, y) in pa.as_chunks::<4>().0.iter().zip(pb.as_chunks::<4>().0) {
        let worst = x.iter().zip(y).map(|(p, q)| p.abs_diff(*q)).max().unwrap_or(0);
        if worst > 0 {
            diff.pixels_differing = diff.pixels_differing.saturating_add(1);
            diff.max_channel = diff.max_channel.max(worst);
        }
    }
    Ok(diff)
}

/// Width and height of a PNG file, from its header; nothing is decoded.
#[cfg(any(windows, test))]
pub fn size(path: &Path) -> Result<(u32, u32), String> {
    let fail = |what: &str| format!("{}: {what}", path.display());
    let file = std::fs::File::open(path).map_err(|e| fail(&e.to_string()))?;
    let decoder = png::Decoder::new_with_limits(std::io::BufReader::new(file), png::Limits { bytes: MAX_DECODED_BYTES });
    let reader = decoder.read_info().map_err(|e| fail(&format!("not a readable PNG: {e}")))?;
    Ok(reader.info().size())
}

/// Width, height and 8-bit RGBA pixels of a PNG file.
fn read_rgba(path: &Path) -> Result<(u32, u32, Vec<u8>), String> {
    let fail = |what: &str| format!("{}: {what}", path.display());
    let file = std::fs::File::open(path).map_err(|e| fail(&e.to_string()))?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES.saturating_add(1)).read_to_end(&mut bytes).map_err(|e| fail(&e.to_string()))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_FILE_BYTES {
        return Err(fail(&format!("larger than {} MiB", MAX_FILE_BYTES / (1024 * 1024))));
    }
    let mut decoder = png::Decoder::new_with_limits(std::io::Cursor::new(bytes), png::Limits { bytes: MAX_DECODED_BYTES });
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|e| fail(&format!("not a readable PNG: {e}")))?;
    let size = reader.output_buffer_size().ok_or_else(|| fail("image too large"))?;
    // The RGBA copy made below is 4 bytes a pixel whatever the PNG's own format, so bound that
    // too, before anything is decoded.
    let (width, height) = reader.info().size();
    let rgba_bytes = u64::from(width).saturating_mul(u64::from(height)).saturating_mul(4);
    if size > MAX_DECODED_BYTES || rgba_bytes > u64::try_from(MAX_DECODED_BYTES).unwrap_or(u64::MAX) {
        return Err(fail("image too large"));
    }
    let mut buf = vec![0; size];
    let info = reader.next_frame(&mut buf).map_err(|e| fail(&format!("not a readable PNG: {e}")))?;
    let data = buf.get(..info.buffer_size()).ok_or_else(|| fail("short image data"))?;
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => data.to_vec(),
        png::ColorType::Rgb => data.as_chunks::<3>().0.iter().flat_map(|[r, g, b]| [*r, *g, *b, 255]).collect(),
        png::ColorType::GrayscaleAlpha => data.as_chunks::<2>().0.iter().flat_map(|[g, a]| [*g, *g, *g, *a]).collect(),
        png::ColorType::Grayscale => data.iter().flat_map(|g| [*g, *g, *g, 255]).collect(),
        png::ColorType::Indexed => return Err(fail("indexed colour was not expanded")),
    };
    let pixels = u64::from(info.width).saturating_mul(u64::from(info.height));
    if u64::try_from(rgba.len()).unwrap_or(u64::MAX) != pixels.saturating_mul(4) || info.bit_depth != png::BitDepth::Eight {
        return Err(fail("unexpected pixel layout"));
    }
    Ok((info.width, info.height, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_png(path: &Path, width: u32, height: u32, rgba: &[u8]) {
        let file = std::fs::File::create(path).unwrap();
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(rgba).unwrap();
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rds-bench-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn png_diff_reports_the_largest_channel_difference() {
        let dir = temp_dir("png-diff");
        let base = [10u8, 20, 30, 255].repeat(4);
        let mut other = base.clone();
        other[6] += 1; // pixel 1, blue
        write_png(&dir.join("a.png"), 2, 2, &base);
        write_png(&dir.join("b.png"), 2, 2, &other);
        assert_eq!(compare(&dir.join("a.png"), &dir.join("b.png")).unwrap(), Diff { max_channel: 1, pixels_differing: 1 });
        assert_eq!(compare(&dir.join("a.png"), &dir.join("a.png")).unwrap(), Diff { max_channel: 0, pixels_differing: 0 });
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A PNG chunk with its CRC (the decoder checks it).
    fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut crc = 0xFFFF_FFFFu32;
        for byte in kind.iter().chain(data) {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        let mut out = u32::try_from(data.len()).unwrap().to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&(!crc).to_be_bytes());
        out
    }

    #[test]
    fn a_greyscale_png_too_large_as_rgba_is_refused_before_decoding() {
        let dir = temp_dir("png-diff-huge");
        // 9000×8000 greyscale: 72 MB as the PNG stores it, 288 MB as RGBA.
        let mut ihdr = 9000u32.to_be_bytes().to_vec();
        ihdr.extend_from_slice(&8000u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 0, 0, 0, 0]);
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend(chunk(b"IHDR", &ihdr));
        png.extend(chunk(b"IDAT", &[0x78, 0x9c]));
        std::fs::write(dir.join("huge.png"), png).unwrap();
        write_png(&dir.join("a.png"), 2, 2, &[0; 16]);
        assert!(compare(&dir.join("huge.png"), &dir.join("a.png")).unwrap_err().contains("too large"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn different_sizes_and_non_pngs_are_errors() {
        let dir = temp_dir("png-diff-bad");
        write_png(&dir.join("a.png"), 2, 2, &[0; 16]);
        write_png(&dir.join("wide.png"), 4, 1, &[0; 16]);
        std::fs::write(dir.join("junk.png"), b"\x89PNG\r\n\x1a\nnot really").unwrap();
        assert!(compare(&dir.join("a.png"), &dir.join("wide.png")).unwrap_err().contains("size"));
        assert!(compare(&dir.join("a.png"), &dir.join("junk.png")).unwrap_err().contains("not a readable PNG"));
        assert!(compare(&dir.join("a.png"), &dir.join("absent.png")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
