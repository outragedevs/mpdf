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

    // Click just 1 px to the right of a divider (x = 71, divider at x = 70, pitch 30 px) must
    // snap to the cell on the right (left_px = 70), never the cell to the left (40).
    let mut div = blank_rgba(300, 100, 255);
    draw_hline(&mut div, 300, 100, 40, 160, 30, 20);
    draw_hline(&mut div, 300, 100, 40, 160, 64, 20);
    for x in [40usize, 70, 100, 130, 160] {
        draw_vline(&mut div, 300, 100, x, 30, 64, 20);
    }
    let right_of_div = detect_comb_in_rgba(&div, 300, 100, 71.0, 47.0, 2.0).expect("right of divider should snap");
    assert!((right_of_div.left_px - 70.0).abs() <= 0.5, "expected left_px 70, got {}", right_of_div.left_px);
    assert_eq!(right_of_div.cells_from_click, 3);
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

#[test]
fn rejects_irregular_interior_wall_handles_underline_above_open_comb_and_out_of_range_user_unit() {
    // 1. Irregular row: 10 pt (20 px) pitch with an extra interior divider splitting cell 1 in half.
    //    Must NOT skip the extra wall to claim a regular 10 pt grid!
    let (w, h) = (320u32, 120u32);
    let mut irreg = blank_rgba(w, h, 255);
    draw_hline(&mut irreg, w, h, 40, 140, 40, 20);
    draw_hline(&mut irreg, w, h, 40, 140, 68, 20);
    for x in [40usize, 60, 70, 80, 100, 120, 140] {
        draw_vline(&mut irreg, w, h, x, 40, 68, 20);
    }
    assert_eq!(detect_comb_in_rgba(&irreg, w, h, 64.0, 54.0, 2.0), None, "extra wall inside clicked cell must reject");
    assert_eq!(detect_comb_in_rgba(&irreg, w, h, 90.0, 54.0, 2.0), None, "extra wall inside matched span must reject");

    // 2. Open-top comb `|_|_|_|_|_|` with an unrelated label underline 18 pt (36 px) above its baseline.
    //    Closed-box detection fails on that pair, so it must fall back to open-top comb detection!
    let mut open_with_label = blank_rgba(320, 120, 255);
    let (x0, base_y, pitch, tick_h) = (40usize, 82usize, 28usize, 14usize);
    draw_hline(&mut open_with_label, 320, 120, 30, 260, base_y - 36, 20); // unrelated label line above
    draw_hline(&mut open_with_label, 320, 120, x0, x0 + 5 * pitch, base_y, 20);
    for k in 0..=5 {
        draw_vline(&mut open_with_label, 320, 120, x0 + k * pitch, base_y - tick_h, base_y, 20);
    }
    let snap = detect_comb_in_rgba(&open_with_label, 320, 120, (x0 + pitch + 8) as f64, (base_y - 8) as f64, 2.0)
        .expect("open-top comb below a label underline should still snap");
    assert_eq!(snap.total_cells, 5);
    assert!((snap.pitch_px - 28.0).abs() <= 0.8);

    // 3. /UserUnit 4 page where 12 view-pt boxes are only 3 user-space units (< MIN_COMB_PITCH = 4):
    //    must return None instead of clamping to 4.
    let mut small_u = String::from("0.2 w 0 G 20 120 15 5 re S ");
    for k in 1..5 {
        let x = 20 + k * 3;
        small_u.push_str(&format!("{x} 120 m {x} 125 l S "));
    }
    let pdf = Pdf::new()
        .obj("<< /Type /Catalog /Pages 2 0 R >>")
        .obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        .obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /UserUnit 4 /Contents 4 0 R >>")
        .stream("", &small_u)
        .build();
    let mut s = Session::new();
    let id = s.open("uu4.pdf", None, Arc::new(pdf), None).unwrap();
    assert_eq!(s.detect_comb_at(id, 0, [21.5, 122.5]).unwrap(), None, "pitch below MIN_COMB_PITCH must not clamp");

    // 3b. /UserUnit 5 page with box_height = 3.6 user units (< MIN_SNAP_FONT_PT * 1.35):
    //     must return None rather than inflating font_size above the box height.
    let mut short_u = String::from("0.16 w 0 G 30 100 30 3.6 re S ");
    for x in [36, 42, 48, 54] {
        short_u.push_str(&format!("{x} 100 m {x} 103.6 l S "));
    }
    let short_pdf = Pdf::new()
        .obj("<< /Type /Catalog /Pages 2 0 R >>")
        .obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        .obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /UserUnit 5 /Contents 4 0 R >>")
        .stream("", &short_u)
        .build();
    let sid = s.open("uu5-short.pdf", None, Arc::new(short_pdf), None).unwrap();
    assert_eq!(s.detect_comb_at(sid, 0, [33.0, 101.8]).unwrap(), None, "box shorter than minimum font height must not inflate");

    // 3c. Full 22-box IBAN row across an A4 page: clicking Box 1 detects all 22 cells without truncation.
    let mut iban = String::from("0.8 w 0 G 40 500 312.4 18 re S ");
    for k in 1..22 {
        let x = 40.0 + k as f64 * 14.2;
        iban.push_str(&format!("{x:.2} 500 m {x:.2} 518 l S "));
    }
    let iban_pdf = Pdf::new()
        .obj("<< /Type /Catalog /Pages 2 0 R >>")
        .obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>")
        .obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R >>")
        .stream("", &iban)
        .build();
    let iid = s.open("iban.pdf", None, Arc::new(iban_pdf), None).unwrap();
    let iban_snap = s.detect_comb_at(iid, 0, [47.0, 509.0]).unwrap().expect("22-cell IBAN should snap");
    assert_eq!(iban_snap.total_cells, 22);
    assert_eq!(iban_snap.cells_from_click, 22);
    assert!((iban_snap.comb_pitch - 14.2).abs() <= 0.15, "pitch {}", iban_snap.comb_pitch);

    // 3d. Separated closed boxes with a 2 pt (4 px) gap between rectangles (`┌─┐ ┌─┐ ┌─┐ ┌─┐ ┌─┐`):
    //     5 boxes of width 12 pt (24 px) + 2 pt (4 px) gap -> pitch = 14 pt (28 px).
    let mut sep = blank_rgba(320, 120, 255);
    for k in 0..5usize {
        let bx0 = 40 + k * 28;
        let bx1 = bx0 + 24;
        draw_hline(&mut sep, 320, 120, bx0, bx1, 40, 20);
        draw_hline(&mut sep, 320, 120, bx0, bx1, 74, 20);
        draw_vline(&mut sep, 320, 120, bx0, 40, 74, 20);
        draw_vline(&mut sep, 320, 120, bx1, 40, 74, 20);
    }
    let sep_snap = detect_comb_in_rgba(&sep, 320, 120, 78.0, 57.0, 2.0).expect("separated boxes should snap");
    assert_eq!(sep_snap.total_cells, 5);
    assert_eq!(sep_snap.cells_from_click, 4);
    assert!((sep_snap.pitch_px - 28.0).abs() <= 0.5, "pitch {}", sep_snap.pitch_px);
    // Box 1 spans [68, 92] (centre 80); left_px = 80 - 14 = 66 so char 0 lands dead-centre at 80.
    assert!((sep_snap.left_px - 66.0).abs() <= 0.8, "left_px {}", sep_snap.left_px);

    // 4. anchor_for adjusts cleanly for non-zero border and custom font size.
    let sample = CombSnap {
        at: [100.0, 520.0],
        cell_top_left: [100.0, 520.0],
        comb_pitch: 15.0,
        font_size: 12.0,
        box_height: 20.0,
        cells_from_click: 5,
        total_cells: 5,
    };
    let anchor = sample.anchor_for(0, 14.0, 15.0, 2.0);
    // Border 2 shifts outer left edge left by 2 so inner cell 0 left wall stays at 100.
    assert!((anchor[0] - 98.0).abs() < 1e-6, "anchor={anchor:?}");
    let rect = crate::comb_box_at(0, anchor, "A", 14.0, 15.0, 2.0).unwrap();
    let mid_y = (rect[1] + rect[3]) * 0.5;
    assert!((mid_y - 510.0).abs() < 1e-6, "box should stay vertically centred around 510, got {mid_y} ({rect:?})");

    // 5. A pre-cancelled CombSnapJob exits immediately with Ok(None).
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let cancelled = s.get(iid).unwrap().comb_snap_job(0, [47.0, 509.0]).unwrap().with_cancel(cancel).run_checked().unwrap();
    assert_eq!(cancelled, None, "pre-cancelled comb snap job must return None");
}
