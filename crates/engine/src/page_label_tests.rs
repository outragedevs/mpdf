//! Page labels as the viewer shows them (`PageInfo::label`, read by the inspector) after pages
//! are moved or reversed: every page keeps the label it shows. The edit works on the label
//! dictionaries as written, so it holds also where the inspector reads a dictionary another
//! way than the label editor does (a prefix written as a name).

use std::sync::Arc;

use crate::{Edit, Session};

/// A PDF of `objs`, numbered from 1, with a cross-reference table.
fn pdf_of(objs: &[String]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for o in offsets {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

/// Each page as (its width, which tells the pages apart; the label the viewer shows).
fn shown(session: &Session, id: crate::DocId) -> Vec<(u32, String)> {
    session.get(id).expect("open").info.pages.iter().map(|page| (page.width.round() as u32, page.label.clone())).collect()
}

#[test]
fn moved_and_reversed_pages_keep_the_labels_the_viewer_shows() {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = |bound: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        usize::try_from((seed >> 33) % bound.max(1) as u64).unwrap_or_default()
    };
    let specs = [
        "<< /S /D >>",
        "<< /S /D /St 5 >>",
        "<< /S /r /Mine 1 >>",
        "<< /S /R /P (R-) /St 3 >>",
        "<< /S /A /St 25 >>",
        "<< /P (Cover) >>",
        "<< /P () >>",
        "<< >>",
        // A prefix written as a name: the viewer shows it.
        "<< /S /D /P /Sec >>",
        "<< /P /Only >>",
        // A Roman numeral of over a thousand letters: those pages show their physical number.
        "<< /S /r /St 1012880 >>",
    ];
    let mut labelled_rounds = 0;
    for round in 0..120 {
        let count = 2 + next(7);
        let mut nums = String::new();
        for _ in 0..next(5) {
            nums.push_str(&format!("{} {} ", next(count + 1), specs[next(specs.len())]));
        }
        let mut objs = vec![format!("<< /Type /Catalog /Pages 2 0 R /PageLabels << /Nums [{nums}] >> >>")];
        let kids = (0..count).map(|i| format!("{} 0 R", i + 3)).collect::<Vec<_>>().join(" ");
        objs.push(format!("<< /Type /Pages /Kids [{kids}] /Count {count} >>"));
        objs.extend((0..count).map(|i| format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} 300] >>", 200 + i)));
        let what = format!("round {round}: {count} pages, /Nums [{nums}]");
        let picked: Vec<usize> = (0..count).filter(|_| next(2) == 0).collect();
        let picked = if picked.len() < 2 { vec![0, count - 1] } else { picked };
        let to = next(count + 1);
        for edit in [Edit::MovePages { pages: picked.clone(), to }, Edit::ReversePages { pages: picked.clone() }] {
            let mut session = Session::new().with_clock(|| 1_700_000_000);
            let id = session.open("labels.pdf", None, Arc::new(pdf_of(&objs)), None).expect("opens");
            let before = shown(&session, id);
            // A tree with no range for any page labels nothing: the pages show their places.
            let labelled = before.iter().enumerate().any(|(at, (_, label))| *label != (at + 1).to_string());
            session.apply(id, edit.clone()).unwrap_or_else(|e| panic!("{what}, {edit:?}: {e}"));
            let after = shown(&session, id);
            assert_eq!(after.len(), before.len(), "{what}, {edit:?}");
            if !labelled {
                continue;
            }
            labelled_rounds += 1;
            for (width, label) in &after {
                let was = before.iter().find(|(w, _)| w == width).map(|(_, label)| label);
                assert_eq!(Some(label), was, "{what}, {edit:?}: the page {width} wide");
            }
        }
    }
    assert!(labelled_rounds > 100, "the rounds exercise labelled documents: {labelled_rounds}");
}
