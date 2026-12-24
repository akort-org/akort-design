use super::*;
use crate::ir::Transform2D;
use crate::limits::RequestMemoryBudget;
use crate::raster::cpu::CpuReplayParams;
use crate::raster::display_list::{
    BgBlurSpec, BooleanExpr, DisplayList, DisplayListBuilder, EffectSource, PaintCmd, PathFillRule,
    PathId, ResolvedPaint,
};
use crate::traits::AssetLookup;
use tiny_skia::{PathBuilder, Rect};

const RULE: PathFillRule = PathFillRule::NonZero;
const RED: ColorRgba = ColorRgba {
    r: 1.0,
    g: 0.0,
    b: 0.0,
    a: 1.0,
};
const BLUE: ColorRgba = ColorRgba {
    r: 0.0,
    g: 0.0,
    b: 1.0,
    a: 1.0,
};

struct NoAssets;
impl AssetLookup for NoAssets {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

fn list(build: impl FnOnce(&mut DisplayListBuilder)) -> DisplayList {
    let budget = RequestMemoryBudget::new(1024 * 1024);
    let mut b = DisplayListBuilder::new([0.0, 0.0, 60.0, 40.0], None, budget).unwrap();
    build(&mut b);
    b.finish()
}

fn rect(b: &mut DisplayListBuilder, [x, y, w, h]: [f32; 4]) -> PathId {
    let path = PathBuilder::from_rect(Rect::from_xywh(x, y, w, h).unwrap());
    b.push_tiny_skia_path(&path).unwrap()
}

fn fill(b: &mut DisplayListBuilder, xywh: [f32; 4], color: ColorRgba) {
    let path = rect(b, xywh);
    b.push_cmd(PaintCmd::FillPath {
        path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        node_size: [xywh[2], xywh[3]],
        paint: ResolvedPaint::Solid(color),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
}

fn glass(b: &mut DisplayListBuilder, xywh: [f32; 4]) {
    let spec = BgBlurSpec {
        path: rect(b, xywh),
        fill_rule: RULE,
        transform: Transform2D::identity(),
        radius: 8.0,
    };
    b.push_cmd(PaintCmd::BackgroundBlur { spec, opacity: 1.0 })
        .unwrap();
}

fn inner_shaded(xywh: [f32; 4], [x, y, radius, spread]: [f32; 4]) -> Pixmap {
    render(&list(|b| {
        fill(b, xywh, RED);
        let source = EffectSource::Path {
            path: rect(b, xywh),
            fill_rule: RULE,
            transform: Transform2D::identity(),
        };
        b.push_cmd(PaintCmd::InnerShadow {
            source,
            color: BLUE,
            offset: [x, y],
            radius,
            spread,
            blend_mode: BlendMode::Normal,
        })
        .unwrap();
    }))
}

fn render(dl: &DisplayList) -> Pixmap {
    let mut target = Pixmap::new(60, 40).unwrap();
    let params = CpuReplayParams {
        viewport_ts: Transform::identity(),
        eff_scale: 1.0,
        band_cull_active: false,
        band_cull_pad_px: 0.0,
    };
    let budget = RequestMemoryBudget::new(8 * 1024 * 1024);
    CpuTinySkiaBackend::new(&NoAssets, budget)
        .replay_into_pixmap(dl, &mut target, params, &mut Vec::new())
        .unwrap();
    target
}

fn rgba(image: &Pixmap, x: u32, y: u32) -> [u8; 4] {
    let px = image.pixel(x, y).unwrap();
    [px.red(), px.green(), px.blue(), px.alpha()]
}

#[test]
fn a_background_blur_sees_nothing_beside_its_shape_or_outside_the_clip() {
    let beside = render(&list(|b| {
        fill(b, [0.0, 0.0, 30.0, 40.0], RED);
        fill(b, [30.0, 0.0, 30.0, 40.0], BLUE);
        glass(b, [0.0, 0.0, 30.0, 40.0]);
    }));
    assert_eq!(rgba(&beside, 29, 20), [255, 0, 0, 255]);

    let clipped = render(&list(|b| {
        fill(b, [0.0, 0.0, 30.0, 40.0], RED);
        fill(b, [30.0, 0.0, 30.0, 40.0], BLUE);
        let clip = rect(b, [0.0, 0.0, 30.0, 40.0]);
        b.push_cmd(PaintCmd::PushClip {
            path: clip,
            fill_rule: RULE,
            transform: Transform2D::identity(),
            inverted: false,
        })
        .unwrap();
        glass(b, [0.0, 0.0, 60.0, 40.0]);
        b.push_cmd(PaintCmd::PopClip).unwrap();
    }));
    let [r, _, b, a] = rgba(&clipped, 29, 20);
    assert!(
        r >= 250 && b == 0 && a >= 250,
        "{:?}",
        rgba(&clipped, 29, 20)
    );
    assert_eq!(rgba(&clipped, 31, 20), [0, 0, 255, 255]);

    let inside = render(&list(|b| {
        fill(b, [0.0, 0.0, 30.0, 40.0], RED);
        fill(b, [30.0, 0.0, 30.0, 40.0], BLUE);
        glass(b, [10.0, 0.0, 40.0, 40.0]);
    }));
    assert!(rgba(&inside, 29, 20)[2] > 40);
}

#[test]
fn a_background_blur_closes_the_gaps_behind_it() {
    let image = render(&list(|b| {
        fill(b, [0.0, 0.0, 60.0, 12.0], RED);
        fill(b, [0.0, 28.0, 60.0, 12.0], RED);
        glass(b, [0.0, 0.0, 60.0, 40.0]);
    }));
    for y in [0, 12, 19, 20, 27, 39] {
        let alpha = rgba(&image, 30, y)[3];
        assert!(alpha > 150, "row {y} has alpha {alpha}");
    }
    let nothing = render(&list(|b| glass(b, [0.0, 0.0, 60.0, 40.0])));
    assert!(nothing.data().iter().all(|byte| *byte == 0));
}

/// A page of this colour, half of it under a dark section.
fn page(color: Option<ColorRgba>) -> DisplayList {
    let budget = RequestMemoryBudget::new(1024 * 1024);
    let mut below = DisplayListBuilder::new([0.0, 0.0, 60.0, 40.0], color, budget).unwrap();
    let grey = 30.0 / 255.0;
    let section = ColorRgba::new(grey, grey, grey, 1.0);
    fill(&mut below, [-9.0, -9.0, 39.0, 99.0], section);
    below.finish()
}

#[test]
fn a_background_blur_sees_the_page_and_every_open_surface() {
    let white = ColorRgba::new(1.0, 1.0, 1.0, 1.0);
    let tint = ColorRgba::new(0.0, 0.0, 0.0, 0.8);
    let pane = [10.0, 5.0, 40.0, 30.0];
    let isolated = |b: &mut DisplayListBuilder| {
        b.push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: None,
            bg_blurs: Vec::new(),
            bounds_hint: None,
        })
        .unwrap();
    };
    for nested in [false, true] {
        let image = render(&list(|b| {
            b.set_underlay(page(Some(white)));
            if nested {
                isolated(b);
                isolated(b);
            }
            glass(b, pane);
            fill(b, pane, tint);
            if nested {
                b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
                b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
            }
        }));
        assert_eq!(rgba(&image, 11, 20), [6, 6, 6, 255], "nested {nested}");
        assert_eq!(rgba(&image, 48, 20), [51, 51, 51, 255], "nested {nested}");
        assert_eq!(rgba(&image, 5, 20), [0; 4]);
        assert_eq!(rgba(&image, 55, 20), [0; 4]);
    }

    let covered = render(&list(|b| {
        b.set_underlay(page(Some(white)));
        fill(b, [0.0, 0.0, 60.0, 40.0], RED);
        isolated(b);
        glass(b, pane);
        b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    }));
    assert_eq!(rgba(&covered, 11, 20), [255, 0, 0, 255]);

    // Without a page colour what is known closes the hole beside the section, near its edge.
    let bare = render(&list(|b| {
        b.set_underlay(page(None));
        glass(b, pane);
    }));
    assert_eq!(rgba(&bare, 11, 20), [30, 30, 30, 255]);
    assert!(rgba(&bare, 33, 20)[3] > 200);
    let veil = ColorRgba::new(1.0, 1.0, 1.0, 0.4);
    let thin = render(&list(|b| {
        b.set_underlay(page(Some(veil)));
        glass(b, pane);
    }));
    assert_eq!(rgba(&thin, 48, 20), [102; 4]);
}

#[test]
fn a_spread_outline_casts_the_shadow_and_the_shape_knocks_it_out() {
    let image = render(&list(|b| {
        let path = rect(b, [20.0, 10.0, 20.0, 20.0]);
        let round = PathBuilder::from_circle(30.0, 20.0, 14.0).unwrap();
        let spread_path = b.push_tiny_skia_path(&round).unwrap();
        b.push_cmd(PaintCmd::DropShadow {
            source: EffectSource::SpreadPath {
                path,
                spread_path,
                fill_rule: RULE,
                transform: Transform2D::identity(),
            },
            color: BLUE,
            offset: [0.0; 2],
            radius: 0.0,
            spread: 4.0,
            show_behind_node: false,
            blend_mode: BlendMode::Normal,
        })
        .unwrap();
    }));
    assert_eq!(rgba(&image, 17, 20), [0, 0, 255, 255]);
    // A square kernel would reach this corner of the grown box.
    assert_eq!(rgba(&image, 17, 7)[3], 0);
    assert_eq!(rgba(&image, 30, 20)[3], 0);
}

#[test]
fn content_shadows_follow_the_union_of_its_shapes() {
    let image = render(&list(|b| {
        let children = [[10.0, 10.0, 20.0, 10.0], [10.0, 20.0, 10.0, 10.0]]
            .map(|xywh| BooleanExpr::Leaf {
                path: rect(b, xywh),
                fill_rule: RULE,
                transform: Transform2D::identity(),
            })
            .into();
        let op = crate::ir::BooleanOp::Union;
        let source = b
            .push_boolean(BooleanExpr::Combine { op, children })
            .unwrap();
        for (color, offset) in [(RED, [4.0, 4.0]), (BLUE, [-3.0, 0.0])] {
            let source = EffectSource::Boolean(source);
            let cmd = if color == RED {
                PaintCmd::DropShadow {
                    source,
                    color,
                    offset,
                    radius: 0.0,
                    spread: 0.0,
                    show_behind_node: false,
                    blend_mode: BlendMode::Normal,
                }
            } else {
                PaintCmd::InnerShadow {
                    source,
                    color,
                    offset,
                    radius: 0.0,
                    spread: 0.0,
                    blend_mode: BlendMode::Normal,
                }
            };
            b.push_cmd(cmd).unwrap();
        }
    }));
    // Below the notch of the L, beside its foot, and in the box corner that it leaves free.
    assert_eq!(rgba(&image, 25, 22), [255, 0, 0, 255]);
    assert_eq!(rgba(&image, 22, 28), [255, 0, 0, 255]);
    assert_eq!(rgba(&image, 28, 28)[3], 0);
    assert_eq!(rgba(&image, 28, 15), [0, 0, 255, 255]);
    assert_eq!(rgba(&image, 18, 25), [0, 0, 255, 255]);
    assert_eq!(rgba(&image, 12, 15)[3], 0);
}

#[test]
fn an_inner_shadow_is_computed_as_far_as_its_hole_and_blur_reach() {
    let region = |sides: [f64; 4]| PixelRegion::uncut(sides, (0.0, 0.0));
    let (card, cast) = ([0., 0., 640., 84.], [0., -160., 640., -76.]);
    let (square, below) = ([0., 0., 80., 80.], [0., 16., 80., 96.]);
    for (own, hole, reach, spread, work) in [
        (card, cast, 211, -130, [-131., -211., 771., 84.]),
        (square, below, 49, -8, [-9., 0., 89., 105.]),
        (square, [90., -40., 110., -20.], 0, 0, square),
        (square, square, 49, 0, [-1., -1., 81., 81.]),
    ] {
        let found = inner_shadow_region(region(own), region(hole), reach, spread);
        assert_eq!(found, region(work));
    }
}

#[test]
fn an_inner_shadow_sees_its_hole_beyond_the_box() {
    let card = inner_shaded([5.0, 10.0, 50.0, 12.0], [0.0, -20.0, 16.0, -16.0]);
    let (near, far) = (rgba(&card, 30, 10)[2], rgba(&card, 30, 21)[2]);
    assert!(near < 90 && far > 130, "near {near}, far {far}");
    let sides = inner_shaded([10.0, 5.0, 30.0, 30.0], [0.0, 8.0, 16.0, -4.0]);
    let (side, middle) = (rgba(&sides, 10, 20)[2], rgba(&sides, 25, 20)[2]);
    assert!(side > 60 && side > middle + 30, "{side}, {middle}");
}

#[test]
fn a_hard_inner_shadow_hides_the_content_at_soft_edges() {
    let soft = [10.4, 10.0, 20.0, 20.0];
    let shaded = inner_shaded(soft, [30.0, 0.0, 0.0, 0.0]);
    let plain = render(&list(|b| fill(b, soft, BLUE)));
    for x in [10, 30] {
        let (got, want) = (rgba(&shaded, x, 20), rgba(&plain, x, 20));
        assert!((1..255).contains(&want[3]), "{want:?}");
        let close = got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 2);
        assert!(close, "x {x}: {got:?} is not {want:?}");
    }
}
