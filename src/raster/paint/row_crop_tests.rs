use super::*;
use tiny_skia::{FillRule, Mask, Rect};

const W: u32 = 90;
const H: u32 = 120;

fn rounded(x: f32, y: f32, w: f32, h: f32, r: f32, pb: &mut PathBuilder) {
    let k = r * 0.447_715_24;
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - k, y, x + w, y + k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - k, x + w - k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + k, y + h, x, y + h - k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + k, x + k, y, x + r, y);
    pb.close();
}

fn coverage(path: &Path, rule: FillRule, ts: Transform) -> Vec<u8> {
    let mut mask = Mask::new(W, H).unwrap();
    mask.fill_path(path, rule, true, ts);
    mask.data().to_vec()
}

fn shapes() -> Vec<Path> {
    let mut out = Vec::new();
    for (x, y, w, h, r) in [
        (3.37, 2.81, 71.13, 111.9, 9.4),
        (-20.6, -300.2, 95.21, 900.7, 14.0),
        (10.5, -50.25, 300.0, 400.0, 0.5),
        (40.1, -5.0, 0.3, 200.0, 0.05),
    ] {
        let mut card = PathBuilder::new();
        rounded(x, y, w, h, r, &mut card);
        out.push(card.finish().unwrap());
        let mut ring = PathBuilder::new();
        rounded(x, y, w, h, r, &mut ring);
        let t = (w * 0.1).min(1.3);
        rounded(x + t, y + t, w - 2.0 * t, h - 2.0 * t, r * 0.5, &mut ring);
        out.push(ring.finish().unwrap());
    }
    out.push(PathBuilder::from_rect(
        Rect::from_xywh(5.2, 3.3, 60.6, 100.9).unwrap(),
    ));
    out
}

#[test]
fn cropped_paths_cover_the_kept_rows_exactly() {
    let mut cropped_cases = 0;
    for path in shapes() {
        for ts in [
            Transform::identity(),
            Transform::from_translate(1.37, -7.61),
            Transform::from_row(1.13, 0.0, 0.0, 1.27, -4.2, -0.93),
            Transform::from_row(-1.0, 0.0, 0.0, 1.0, 80.3, 0.4),
        ] {
            for rule in [FillRule::Winding, FillRule::EvenOdd] {
                let full = coverage(&path, rule, ts);
                for (top, bottom) in [(0, 20), (17, 41), (48, 96), (90, 120), (60, 61)] {
                    let Some(cropped) = crop_to_rows(&path, ts, Placement::Grid, top..bottom)
                    else {
                        continue;
                    };
                    cropped_cases += 1;
                    let got = coverage(&cropped, rule, Transform::identity());
                    let kept = (top * W) as usize..(bottom * W) as usize;
                    assert_eq!(
                        got[kept.clone()],
                        full[kept],
                        "{path:?} {ts:?} {top}..{bottom}"
                    );
                    let outside = got[..(top * W) as usize]
                        .iter()
                        .chain(&got[(bottom * W) as usize..]);
                    assert!(outside.into_iter().all(|&v| v == 0));
                }
            }
        }
    }
    assert!(
        cropped_cases > 100,
        "only {cropped_cases} cases were cropped"
    );
}

#[test]
fn paths_that_bend_or_slant_inside_the_rows_are_not_cropped() {
    let mut card = PathBuilder::new();
    rounded(5.0, 5.0, 60.0, 100.0, 12.0, &mut card);
    let card = card.finish().unwrap();
    let id = Transform::identity();
    assert!(crop_to_rows(&card, id, Placement::Grid, 40..60).is_some());
    assert!(crop_to_rows(&card, id, Placement::Grid, 10..60).is_none());
    assert!(crop_to_rows(&card, id, Placement::Grid, 40..102).is_none());
    assert!(crop_to_rows(&card, Transform::from_rotate(3.0), Placement::Grid, 40..60).is_none());
    assert!(
        crop_to_rows(
            &card,
            Transform::from_translate(2.0e6, 0.0),
            Placement::Grid,
            40..60
        )
        .is_none()
    );
    let circle = PathBuilder::from_circle(40.0, 60.0, 50.0).unwrap();
    assert!(crop_to_rows(&circle, id, Placement::Grid, 50..70).is_none());
}
