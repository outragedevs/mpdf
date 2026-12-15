use std::sync::Arc;

use pdfcraft_testkit::Pdf;

use super::*;

fn blank_rgba(w: u32, h: u32, bg: u8) -> Vec<u8> {
    let mut out = vec![255u8; (w * h * 4) as usize];
    for px in out.as_chunks_mut::<4>().0 {
        px[0] = bg;
        px[1] = bg;
        px[2] = bg;
        px[3] = 255;
    }
    out
}

fn put(rgba: &mut [u8], w: u32, h: u32, x: usize, y: usize, v: u8) {
    if x < w as usize && y < h as usize {
        let off = (y * w as usize + x) * 4;
        rgba[off] = v;
        rgba[off + 1] = v;
        rgba[off + 2] = v;
    }
}

fn draw_hline(rgba: &mut [u8], w: u32, h: u32, x0: usize, x1: usize, y: usize, v: u8) {
    for x in x0..=x1 {
        put(rgba, w, h, x, y, v);
    }
}

fn draw_vline(rgba: &mut [u8], w: u32, h: u32, x: usize, y0: usize, y1: usize, v: u8) {
    for y in y0..=y1 {
        put(rgba, w, h, x, y, v);
    }
}

#[test]
fn detects_22_cell_closed_iban_row_and_2_cell_date_row() {
    let (w, h, scale) = (800u32, 140u32, 2.0f64);
    let mut rgba = blank_rgba(w, h, 250);
    // 22-cell IBAN row at 14.2 pt pitch (28.4 px) and 18 pt height (36 px).
    let (x0, y0, box_h, pitch) = (40.0f64, 50.0f64, 36usize, 28.4f64);
    let x_end = (x0 + 22.0 * pitch).round() as usize;
    draw_hline(&mut rgba, w, h, x0 as usize, x_end, y0 as usize, 30);
    draw_hline(&mut rgba, w, h, x0 as usize, x_end, y0 as usize + box_h, 30);
    for k in 0..=22 {
        let x = (x0 + k as f64 * pitch).round() as usize;
        draw_vline(&mut rgba, w, h, x, y0 as usize, y0 as usize + box_h, 30);
    }

    // Click inside cell 0, cell 4, and cell 21.
    for cell in [0usize, 4, 21] {
        let cx = x0 + (cell as f64 + 0.6) * pitch;
        let cy = y0 + box_h as f64 * 0.5;
        let snap = detect_comb_in_rgba(&rgba, w, h, cx, cy, scale).expect("IBAN row should snap");
        let expected_left = x0 + cell as f64 * pitch;
        assert!((snap.left_px - expected_left).abs() <= 0.8, "cell {cell}: left {} vs {expected_left}", snap.left_px);
        assert!((snap.pitch_px - pitch).abs() <= 0.15, "cell {cell}: pitch {} vs {pitch}", snap.pitch_px);
        assert_eq!(snap.total_cells, 22);
        assert_eq!(snap.cells_from_click, 22 - cell);
    }

    // 2-cell German date field `TT` (`[ ][ ]`, 12 pt pitch = 24 px, 14 pt height = 28 px).
    let mut date = blank_rgba(300, 100, 255);
    draw_hline(&mut date, 300, 100, 50, 98, 30, 20);
    draw_hline(&mut date, 300, 100, 50, 98, 58, 20);
    for x in [50usize, 74, 98] {
        draw_vline(&mut date, 300, 100, x, 30, 58, 20);
    }
    let snap = detect_comb_in_rgba(&date, 300, 100, 60.0, 44.0, 2.0).expect("2-cell date should snap");
    assert_eq!(snap.total_cells, 2);
    assert!((snap.pitch_px - 24.0).abs() <= 0.5);
    assert!((snap.left_px - 50.0).abs() <= 0.5);
}

#[test]
fn detects_open_top_comb_and_noisy_grey_scan() {
    // Open-top comb `|_|_|_|_|_|` (5 boxes, 14 pt pitch = 28 px, 7 pt half-height ticks = 14 px)
    // on noisy grey paper (~215) with light grey rules (115) and a 1 px dropout in the baseline.
    let (w, h) = (320u32, 120u32);
    let mut rgba = blank_rgba(w, h, 215);
    for y in 0..h as usize {
        for x in 0..w as usize {
            let jitter = ((x * 13 + y * 7) % 11) as i16 - 5;
            let v = (215i16 + jitter).clamp(0, 255) as u8;
            put(&mut rgba, w, h, x, y, v);
        }
    }
    let (x0, base_y, pitch, tick_h) = (40usize, 78usize, 28usize, 14usize);
    draw_hline(&mut rgba, w, h, x0, x0 + 5 * pitch, base_y, 115);
    // Simulate a 1 px scan gap in the baseline.
    put(&mut rgba, w, h, x0 + 2 * pitch + 5, base_y, 215);
    for k in 0..=5 {
        let x = x0 + k * pitch;
        draw_vline(&mut rgba, w, h, x, base_y - tick_h, base_y, 115);
    }

    let snap = detect_comb_in_rgba(&rgba, w, h, (x0 + pitch + 10) as f64, (base_y - 10) as f64, 2.0).expect("open-top comb should snap");
    assert_eq!(snap.total_cells, 5);
    assert_eq!(snap.cells_from_click, 4);
    assert!((snap.pitch_px - 28.0).abs() <= 0.8);
    assert!((snap.left_px - (x0 + pitch) as f64).abs() <= 0.8);
}

#[test]
fn rejects_blank_dark_plain_text_underlined_wide_tables_and_barcodes() {
    // Blank white.
    assert_eq!(detect_comb_in_rgba(&blank_rgba(300, 100, 255), 300, 100, 150.0, 50.0, 2.0), None);
    // Solid dark.
    assert_eq!(detect_comb_in_rgba(&blank_rgba(300, 100, 20), 300, 100, 150.0, 50.0, 2.0), None);

    // Underlined plain text (baseline with no regular vertical dividers).
    let mut ul = blank_rgba(300, 100, 255);
    draw_hline(&mut ul, 300, 100, 30, 270, 65, 20);
    assert_eq!(detect_comb_in_rgba(&ul, 300, 100, 100.0, 50.0, 2.0), None);

    // Wide table row (columns 120 pt = 240 px wide, well above MAX_PITCH_PT).
    let mut table = blank_rgba(600, 100, 255);
    draw_hline(&mut table, 600, 100, 20, 500, 30, 20);
    draw_hline(&mut table, 600, 100, 20, 500, 66, 20);
    for x in [20usize, 260, 500] {
        draw_vline(&mut table, 600, 100, x, 30, 66, 20);
    }
    assert_eq!(detect_comb_in_rgba(&table, 600, 100, 100.0, 48.0, 2.0), None);

    // Dense barcode / dark hatching inside boxes.
    let mut barcode = blank_rgba(300, 100, 255);
    draw_hline(&mut barcode, 300, 100, 40, 200, 30, 10);
    draw_hline(&mut barcode, 300, 100, 40, 200, 66, 10);
    for x in (40..=200).step_by(2) {
        draw_vline(&mut barcode, 300, 100, x, 30, 66, 10);
    }
    assert_eq!(detect_comb_in_rgba(&barcode, 300, 100, 80.0, 48.0, 2.0), None);
}

#[test]
fn detects_vector_comb_boxes_on_upright_rotated_and_user_unit_pages() {
    // Draw a 5-box closed comb in user space: x in [100, 175] (pitch 15 pt), y in [500, 520] (height 20 pt).
    let mut stream = String::from("0.8 w 0 G 100 500 75 20 re S ");
    for k in 1..5 {
        let x = 100 + k * 15;
        stream.push_str(&format!("{x} 500 m {x} 520 l S "));
    }

    for (rotation, user_unit) in [(0, None), (90, None), (180, None), (270, None), (0, Some(2.0))] {
        let uu = user_unit.map_or(String::new(), |u| format!(" /UserUnit {u}"));
        let pdf = Pdf::new()
            .obj("<< /Type /Catalog /Pages 2 0 R >>")
            .obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
            .obj(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Rotate {rotation}{uu} /Contents 4 0 R >>"))
            .stream("", &stream)
            .build();
        let mut s = Session::new();
        let id = s.open("form.pdf", None, Arc::new(pdf), None).unwrap();
        let info = s.get(id).unwrap().info.pages[0].clone();

        // Click inside the center of cell 1 (user coords (122.5, 510.0) on 0°; for rotated pages,
        // the boxes sit along the same user coordinates, which rotate on screen!).
        // On 90°/270° rotated pages, the horizontal box row in user space becomes vertical in view
        // space; instead draw a row that is horizontal *as displayed* on the rotated page!
        if rotation == 90 || rotation == 270 {
            // Draw a displayed-horizontal 5-box row on the rotated page using view_to_user.
            let mut rstream = String::from("0.8 w 0 G ");
            let mut line = |vx0: f32, vy0: f32, vx1: f32, vy1: f32| {
                let a = info.view_to_user(vx0, vy0);
                let b = info.view_to_user(vx1, vy1);
                rstream.push_str(&format!("{:.2} {:.2} m {:.2} {:.2} l S ", a[0], a[1], b[0], b[1]));
            };
            line(100.0, 200.0, 175.0, 200.0);
            line(100.0, 220.0, 175.0, 220.0);
            for k in 0..=5 {
                let x = 100.0 + k as f32 * 15.0;
                line(x, 200.0, x, 220.0);
            }
            let rpdf = Pdf::new()
                .obj("<< /Type /Catalog /Pages 2 0 R >>")
                .obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
                .obj(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Rotate {rotation} /Contents 4 0 R >>"))
                .stream("", &rstream)
                .build();
            let rid = s.open("rot.pdf", None, Arc::new(rpdf), None).unwrap();
            let rinfo = s.get(rid).unwrap().info.pages[0].clone();
            let click_u = rinfo.view_to_user(122.0, 210.0);
            let snap = s.detect_comb_at(rid, 0, [f64::from(click_u[0]), f64::from(click_u[1])]).unwrap().expect("rotated comb should snap");
            assert_eq!(snap.total_cells, 5, "rot {rotation}");
            assert!((snap.comb_pitch - 15.0).abs() <= 0.6, "rot {rotation}: pitch {}", snap.comb_pitch);
            let snap_v = rinfo.user_to_view(snap.at[0] as f32, snap.at[1] as f32);
            assert!((snap_v[0] - 115.0).abs() <= 1.2, "rot {rotation}: left vx {}", snap_v[0]);
            continue;
        }

        let snap = s.detect_comb_at(id, 0, [122.5, 510.0]).unwrap().expect("comb should snap");
        assert_eq!(snap.total_cells, 5, "rot {rotation} uu {user_unit:?}");
        assert!((snap.comb_pitch - 15.0).abs() <= 0.6, "rot {rotation} uu {user_unit:?}: pitch {}", snap.comb_pitch);
        // On 180°, displayed cell 1's left wall is at user x = 130.0; on 0° it is at user x = 115.0.
        let expected_x = if rotation == 180 { 130.0 } else { 115.0 };
        assert!((snap.at[0] - expected_x).abs() <= 1.2, "rot {rotation} uu {user_unit:?}: at {:?}", snap.at);
    }
}
