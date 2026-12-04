//! Pixel difference between two screenshots, to show a renderer change draws the same page.

use std::io::Read as _;
use std::path::Path;

/// Largest PNG file read; a 5120×2880 screenshot is well under this.
const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;
/// Most bytes the decoder may allocate for one image (RGBA 16384×16384).
const MAX_DECODED_BYTES: usize = 1024 * 1024 * 1024;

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
    if size > MAX_DECODED_BYTES {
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
