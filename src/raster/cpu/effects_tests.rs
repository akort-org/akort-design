use super::*;
use crate::ir::{BooleanOp, Transform2D};
use crate::limits::RequestMemoryBudget;
use crate::raster::coverage::Passes;
use crate::raster::cpu::CpuReplayParams;
use crate::raster::display_list::{
    BgBlurSpec, BooleanExpr, DisplayList, DisplayListBuilder, EffectSource, PaintCmd, PathFillRule,
    PathId, ResolvedPaint,
};
use crate::traits::AssetLookup;
use tiny_skia::{PathBuilder, Rect, Transform};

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
        is_rect: true,
        is_in_round_clip: false,
        clip_shadow: None,
        cut: None,
        ink: None,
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
        passes: Passes::Mean,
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

/// A glass is dithered, so it may be a level beside what it blurs.
#[track_caller]
fn assert_near(actual: [u8; 4], expected: [u8; 4]) {
    let is_near = actual.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 1);
    assert!(is_near, "{actual:?} instead of {expected:?}");
}

#[test]
fn a_background_blur_sees_nothing_beside_its_shape_or_outside_the_clip() {
    let beside = render(&list(|b| {
        fill(b, [0.0, 0.0, 30.0, 40.0], RED);
        fill(b, [30.0, 0.0, 30.0, 40.0], BLUE);
        glass(b, [0.0, 0.0, 30.0, 40.0]);
    }));
    assert_near(rgba(&beside, 29, 20), [255, 0, 0, 255]);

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
        r >= 250 && b <= 1 && a >= 250,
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
fn a_boolean_cuts_what_a_background_blur_shows() {
    let shown = |is_cut: bool| {
        render(&list(|b| {
            fill(b, [0.0, 0.0, 30.0, 40.0], RED);
            fill(b, [30.0, 0.0, 30.0, 40.0], BLUE);
            let leaves =
                [[0.0, 0.0, 28.0, 40.0], [32.0, 0.0, 28.0, 40.0]].map(|xywh| BooleanExpr::Leaf {
                    path: rect(b, xywh),
                    fill_rule: RULE,
                    transform: Transform2D::identity(),
                });
            let expr = BooleanExpr::Combine {
                op: BooleanOp::Union,
                children: leaves.into(),
            };
            let cut = b.push_boolean(expr).unwrap();
            let spec = BgBlurSpec {
                path: rect(b, [0.0, 0.0, 60.0, 40.0]),
                fill_rule: RULE,
                transform: Transform2D::identity(),
                radius: 8.0,
                is_rect: true,
                is_in_round_clip: false,
                clip_shadow: None,
                cut: is_cut.then_some(EffectSource::Boolean(cut)),
                ink: None,
            };
            b.push_cmd(PaintCmd::BackgroundBlur { spec, opacity: 1.0 })
                .unwrap();
        }))
    };
    let (cut, whole) = (shown(true), shown(false));
    assert_eq!(rgba(&cut, 29, 20), [255, 0, 0, 255]);
    assert_eq!(rgba(&cut, 30, 20), [0, 0, 255, 255]);
    for x in [26, 33] {
        assert_eq!(rgba(&cut, x, 20), rgba(&whole, x, 20));
        assert!(rgba(&cut, x, 20)[2] > 40 && rgba(&cut, x, 20)[0] > 40);
    }
}

#[test]
fn a_background_blur_closes_the_gaps_behind_it_as_far_as_it_reaches() {
    let over_gap = |gap: f32| {
        render(&list(|b| {
            fill(b, [0.0, 0.0, 60.0, 8.0], RED);
            fill(b, [0.0, 8.0 + gap, 60.0, 32.0 - gap], RED);
            glass(b, [0.0, 0.0, 60.0, 40.0]);
        }))
    };
    let narrow = over_gap(12.0);
    assert!((0..40).all(|y| rgba(&narrow, 30, y)[3] == 255));
    let wide = over_gap(24.0);
    assert_eq!(rgba(&wide, 30, 10)[3], 255);
    assert_eq!(rgba(&wide, 30, 20), [0; 4]);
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
fn a_background_blur_sees_every_open_surface_but_no_page() {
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
        assert_near(rgba(&image, 11, 20), [6, 6, 6, 255]);
        assert_near(rgba(&image, 48, 20), [0, 0, 0, 204]);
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
    assert_near(rgba(&covered, 11, 20), [255, 0, 0, 255]);

    // Without a page colour what is known closes the hole beside the section, near its edge.
    let bare = render(&list(|b| {
        b.set_underlay(page(None));
        glass(b, pane);
    }));
    assert_near(rgba(&bare, 11, 20), [30, 30, 30, 255]);
    assert!(rgba(&bare, 33, 20)[3] > 200);
    let veil = ColorRgba::new(1.0, 1.0, 1.0, 0.4);
    let thin = render(&list(|b| {
        b.set_underlay(page(Some(veil)));
        glass(b, pane);
    }));
    assert_near(rgba(&thin, 11, 20), [30, 30, 30, 255]);
    assert_eq!(rgba(&thin, 48, 20), [0; 4]);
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
            is_layered: false,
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
                    is_layered: false,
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
fn an_inner_shadow_is_computed_as_far_as_its_hole_and_spread_reach() {
    let region = |sides: [f64; 4]| PixelRegion::uncut(sides, (0.0, 0.0));
    let square = [0., 0., 80., 80.];
    for (hole, spread, work) in [
        ([0., 16., 80., 96.], -8, [-1., 0., 81., 88.]),
        ([90., -40., 110., -20.], 0, square),
        ([900., 0., 980., 80.], 6, [0., -1., 86., 81.]),
    ] {
        let found = inner_shadow_region(region(square), region(hole), spread);
        assert_eq!(found, region(work));
    }
}

#[test]
fn an_inner_shadow_sees_its_hole_beyond_the_box() {
    let card = inner_shaded([5.0, 10.0, 50.0, 12.0], [0.0, -14.0, 0.0, -6.0]);
    let (near, far) = (rgba(&card, 30, 10)[2], rgba(&card, 30, 21)[2]);
    assert_eq!((near, far), (0, 255));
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

/// Green of the 40 pixels from `x + 4` in a glass of radius 8 at `x`, 130 wide, over the bars of Figma's cells BL3-glass: 10 wide, 20 apart, from `x - 10`.
fn glass_over_bars(x: f32, veil: f32, fade: Option<f32>) -> Vec<u8> {
    let white = |a| ColorRgba::new(1.0, 1.0, 1.0, a);
    let budget = RequestMemoryBudget::new(1024 * 1024);
    let size = [x as u32 + 200, 20];
    let crop = [0.0, 0.0, size[0] as f32, size[1] as f32];
    let mut b = DisplayListBuilder::new(crop, None, budget.clone()).unwrap();
    let page = DisplayListBuilder::new(crop, Some(white(1.0)), budget).unwrap();
    b.set_underlay(page.finish());
    fill(&mut b, crop, white(1.0));
    let greens = [0.0, 0.0, 0.0, 170.0, 0.0, 0.0, 0.0, 204.0];
    for (at, green) in greens.into_iter().enumerate() {
        let bar = [x - 10.0 + 20.0 * at as f32, 0.0, 10.0, 20.0];
        fill(&mut b, bar, ColorRgba::new(0.0, green / 255.0, 0.0, 1.0));
    }
    if let Some(opacity) = fade {
        b.push_cmd(PaintCmd::PushPassThroughLayer {
            opacity,
            roi_scene_bounds: None,
        })
        .unwrap();
    }
    let pane = [x, 0.0, 130.0, 20.0];
    glass(&mut b, pane);
    fill(&mut b, pane, white(veil));
    if fade.is_some() {
        b.push_cmd(PaintCmd::PopPassThroughLayer).unwrap();
    }

    let mut target = Pixmap::new(2 * size[0], 2 * size[1]).unwrap();
    let params = CpuReplayParams {
        viewport_ts: Transform::from_scale(2.0, 2.0),
        eff_scale: 2.0,
        passes: Passes::Mean,
        band_cull_active: false,
        band_cull_pad_px: 0.0,
    };
    let budget = RequestMemoryBudget::new(64 * 1024 * 1024);
    CpuTinySkiaBackend::new(&NoAssets, budget)
        .replay_into_pixmap(&b.finish(), &mut target, params, &mut Vec::new())
        .unwrap();
    let mean = |column: u32| {
        let column = 2 * (x as u32 + 4 + column);
        let columns = (0..2 * size[1]).flat_map(|y| [(column, y), (column + 1, y)]);
        let sum: u32 = columns
            .map(|(x, y)| u32::from(rgba(&target, x, y)[1]))
            .sum();
        ((sum + 2 * size[1]) / (4 * size[1])) as u8
    };
    (0..40).map(mean).collect()
}

/// The numbers are means over the rows of Figma's export at 1x; the lattice of the other glass is up to 8 levels away.
#[test]
fn a_glass_blurs_in_the_cells_that_figma_takes_for_it() {
    let straight = glass_over_bars(986.0, 0.01, None);
    let expected = [
        239, 226, 210, 191, 168, 139, 109, 81, 61, 46, 39, 40, 49, 65, 88, 115, 145, 173, 195, 210,
        218, 218, 210, 194, 173, 145, 114, 86, 64, 50, 42, 42, 51, 67, 89, 118, 148, 175, 198, 216,
    ];
    let is_near = |a: &[u8], b: &[u8]| a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= 2);
    assert!(is_near(&straight, &expected), "{straight:?}");
    let faded = glass_over_bars(218.0, 0.1, Some(0.5));
    let expected = [
        249, 243, 236, 227, 217, 204, 62, 49, 40, 33, 29, 30, 34, 40, 51, 64, 205, 218, 228, 235,
        239, 238, 235, 227, 218, 205, 63, 50, 40, 33, 30, 30, 33, 40, 51, 64, 204, 218, 228, 236,
    ];
    assert!(is_near(&faded, &expected), "{faded:?}");
}

#[test]
fn turned_glass_cpu_redrawn_reserves_source_and_pass_tables() {
    let white = ColorRgba::new(1.0, 1.0, 1.0, 1.0);
    let build_budget = RequestMemoryBudget::new(8 * 1024 * 1024);
    let crop = [0.0, 0.0, 300.0, 300.0];
    let mut b = DisplayListBuilder::new(crop, None, build_budget.clone()).unwrap();
    let page = DisplayListBuilder::new(crop, Some(white), build_budget).unwrap();
    b.set_underlay(page.finish());
    fill(&mut b, crop, ColorRgba::new(0.1, 0.2, 0.3, 1.0));
    let rad = 30.0_f32.to_radians();
    let (c, s) = (rad.cos(), rad.sin());
    let ts = Transform2D {
        m00: c,
        m01: -s,
        m02: 150.0,
        m10: s,
        m11: c,
        m12: 30.0,
    };
    let rect = tiny_skia::PathBuilder::from_rect(
        tiny_skia::Rect::from_xywh(0.0, 0.0, 180.0, 180.0).unwrap(),
    );
    let path = b.push_tiny_skia_path(&rect).unwrap();
    b.push_cmd(PaintCmd::BackgroundBlur {
        spec: BgBlurSpec {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: ts,
            radius: 4.0,
            is_rect: true,
            is_in_round_clip: false,
            clip_shadow: None,
            cut: None,
            ink: None,
        },
        opacity: 1.0,
    })
    .unwrap();
    let dl = b.finish();

    let params = CpuReplayParams {
        viewport_ts: Transform::from_scale(2.0, 2.0),
        eff_scale: 2.0,
        passes: Passes::Mean,
        band_cull_active: false,
        band_cull_pad_px: 0.0,
    };
    let mut target = Pixmap::new(600, 600).unwrap();
    let generous = RequestMemoryBudget::new(64 * 1024 * 1024);
    CpuTinySkiaBackend::new(&NoAssets, generous.clone())
        .replay_into_pixmap(&dl, &mut target, params, &mut Vec::new())
        .unwrap();
    assert_eq!(generous.current_bytes(), 0);
    // Output pixmap alone is <= 1.0 MiB; 4 retained pass tables + 1 working table + staging > 1.8 MiB.
    let min_expected = 1_800_000;
    assert!(
        generous.peak_bytes() >= min_expected,
        "expected redrawn turned blur peak_bytes >= {min_expected}, got {}",
        generous.peak_bytes()
    );

    let tight = RequestMemoryBudget::new(generous.peak_bytes().saturating_sub(64 * 1024));
    let err = CpuTinySkiaBackend::new(&NoAssets, tight.clone())
        .replay_into_pixmap(&dl, &mut target, params, &mut Vec::new())
        .unwrap_err();
    assert!(
        matches!(
            err,
            crate::error::DesignError::LimitExceeded {
                limit: "MAX_PEAK_REQUEST_BYTES",
                ..
            }
        ),
        "expected LimitExceeded under tight budget, got {err:?}"
    );
    assert_eq!(tight.current_bytes(), 0);
}
