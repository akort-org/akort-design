use std::ops::Range;

use tiny_skia::Path;

use super::*;
use crate::ir::{BlendMode, CapabilityDiagnostic, ColorRgba, CornerRadii, Transform2D};
use crate::limits::RequestMemoryBudget;
use crate::raster::cpu::CpuReplayParams;
use crate::raster::display_list::{
    DisplayList, DisplayListBuilder, EffectSource, PaintCmd, PathFillRule, ResolvedPaint,
};
use crate::raster::exact::over;
use crate::raster::exact::tent::TentCaster;
use crate::raster::geometry::build_rounded_rect_path;
use crate::traits::AssetLookup;

const SCALE: f32 = 2.0;
const SIZE: [u32; 2] = [180, 140];
const RULE: PathFillRule = PathFillRule::NonZero;
const INK: ColorRgba = ColorRgba {
    r: 0.1,
    g: 0.35,
    b: 0.8,
    a: 0.7,
};
/// The node that casts, in scene units and off the pixel grid.
const BOX: [f32; 4] = [25.25, 20.5, 61.0, 48.75];

struct NoAssets;
impl AssetLookup for NoAssets {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

#[derive(Debug, Clone, Copy)]
struct Shadow {
    kind: TentKind,
    corner: f32,
    spread: f32,
    blur: f32,
    offset: [f32; 2],
    transform: Transform2D,
    blend_mode: BlendMode,
    behind: bool,
}

impl Shadow {
    fn new(kind: TentKind) -> Self {
        Self {
            kind,
            corner: 0.0,
            spread: 0.0,
            blur: 6.0,
            offset: [2.5, 3.25],
            transform: Transform2D::identity(),
            blend_mode: BlendMode::Normal,
            behind: false,
        }
    }

    /// Rect and radius as they are recorded, with the spread applied.
    fn cast(self) -> ([f32; 4], f32) {
        let outset = match self.kind {
            TentKind::Drop => self.spread,
            TentKind::Inner => -self.spread,
        };
        let [x0, y0, x1, y1] = BOX;
        let rect = [x0 - outset, y0 - outset, x1 + outset, y1 + outset];
        let is_round = self.corner > 0.0;
        let radius = if is_round { self.corner + outset } else { 0.0 };
        (rect, radius.max(0.0))
    }

    fn record(self, b: &mut DisplayListBuilder, closed_form: bool) {
        let path = b.push_tiny_skia_path(&outline(BOX, self.corner)).unwrap();
        let (fill_rule, transform) = (RULE, self.transform);
        let (rect, radius) = self.cast();
        let source = if closed_form {
            EffectSource::RoundRect {
                path,
                rect,
                radius,
                fill_rule,
                transform,
            }
        } else {
            EffectSource::Path {
                path,
                fill_rule,
                transform,
            }
        };
        let (color, offset, radius) = (INK, self.offset, self.blur);
        let (spread, blend_mode) = (self.spread, self.blend_mode);
        b.push_cmd(match self.kind {
            TentKind::Drop => PaintCmd::DropShadow {
                source,
                color,
                offset,
                radius,
                spread,
                show_behind_node: self.behind,
                blend_mode,
            },
            TentKind::Inner => PaintCmd::InnerShadow {
                source,
                color,
                offset,
                radius,
                spread,
                blend_mode,
            },
        })
        .unwrap();
    }

    /// The formula on the 2x canvas, built without the code under test.
    fn tables(self) -> TentTables {
        let ([x0, y0, x1, y1], radius) = self.cast();
        let scale = f64::from(SCALE);
        let [dx, dy] = self.offset.map(f64::from);
        let edge = |v: f32, by: f64| (f64::from(v) + by) * scale;
        let caster = TentCaster {
            x: [edge(x0, dx), edge(x1, dx)],
            y: [edge(y0, dy), edge(y1, dy)],
            corner_radius: f64::from(radius) * scale,
        };
        TentShadow::new(self.kind, caster, 0.0, f64::from(self.blur) * scale)
            .unwrap()
            .tables(0..SIZE[0] as i32, 0..SIZE[1] as i32)
    }
}

fn outline([x0, y0, x1, y1]: [f32; 4], corner: f32) -> Path {
    let radii = CornerRadii {
        top_left: corner,
        top_right: corner,
        bottom_right: corner,
        bottom_left: corner,
    };
    build_rounded_rect_path(x1 - x0, y1 - y0, radii, 0.0)
        .and_then(|path| path.transform(Transform::from_translate(x0, y0)))
        .unwrap()
}

fn list([x, y]: [f32; 2], build: impl FnOnce(&mut DisplayListBuilder)) -> DisplayList {
    let budget = RequestMemoryBudget::new(1 << 20);
    let mut b = DisplayListBuilder::new([x, y, 90.0, 70.0], None, budget).unwrap();
    build(&mut b);
    b.finish()
}

fn fill(b: &mut DisplayListBuilder, rect: [f32; 4], corner: f32, color: ColorRgba) {
    let path = b.push_tiny_skia_path(&outline(rect, corner)).unwrap();
    b.push_cmd(PaintCmd::FillPath {
        path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        node_size: [90.0, 70.0],
        paint: ResolvedPaint::Solid(color),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
}

/// A page behind the upper half of the canvas.
fn page(b: &mut DisplayListBuilder) {
    let color = ColorRgba::new(0.9, 0.6, 0.2, 1.0);
    fill(b, [0.0, 0.0, 90.0, 34.0], 0.0, color);
}

fn shaded(shadow: Shadow, closed_form: bool) -> DisplayList {
    list([0.0; 2], |b| {
        page(b);
        shadow.record(b, closed_form);
    })
}

/// `band` holds the canvas row at the top of the surface and the surface rows to keep.
fn replay(
    dl: &DisplayList,
    [w, h]: [u32; 2],
    band: Option<(u32, Range<u32>)>,
) -> (Pixmap, Vec<CapabilityDiagnostic>) {
    let mut target = Pixmap::new(w, h).unwrap();
    let [x, y, ..] = dl.crop_bounds;
    let top = band.as_ref().map_or(0, |(top, _)| *top);
    let whole = Transform::from_scale(SCALE, SCALE).pre_translate(-x, -y);
    let params = CpuReplayParams {
        viewport_ts: Transform::from_translate(0.0, -(top as f32)).pre_concat(whole),
        eff_scale: SCALE,
        band_cull_active: band.is_some(),
        band_cull_pad_px: 0.0,
    };
    let mut backend = CpuTinySkiaBackend::new(&NoAssets, RequestMemoryBudget::new(64 << 20));
    let mut found = Vec::new();
    match band {
        Some((_, rows)) => {
            backend.replay_band_into_pixmap(dl, &mut target, params, rows, &mut found)
        }
        None => backend.replay_into_pixmap(dl, &mut target, params, &mut found),
    }
    .unwrap();
    (target, found)
}

fn render(dl: &DisplayList) -> Pixmap {
    let (image, diagnostics) = replay(dl, SIZE, None);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    image
}

fn texels(image: &Pixmap) -> &[[u8; 4]] {
    image.data().as_chunks::<4>().0
}

/// The coverage of the node itself.
fn node_mask(corner: f32) -> Mask {
    let mut mask = Mask::new(SIZE[0], SIZE[1]).unwrap();
    let scale = Transform::from_scale(SCALE, SCALE);
    mask.fill_path(&outline(BOX, corner), RULE.to_skia(), true, scale);
    mask
}

/// Every shape, spread, blur and offset that the formula test draws.
fn cases() -> Vec<Shadow> {
    let mut cases = Vec::new();
    for kind in [TentKind::Drop, TentKind::Inner] {
        for corner in [0.0, 7.0, 14.125] {
            for spread in [0.0, 5.5, -4.0] {
                for blur in [0.4, 6.0, 31.0] {
                    for offset in [[0.0, 0.0], [2.5, -3.25], [-14.0, 11.7]] {
                        cases.push(Shadow {
                            corner,
                            spread,
                            blur,
                            offset,
                            ..Shadow::new(kind)
                        });
                    }
                }
            }
        }
    }
    cases
}

#[test]
fn every_texel_is_the_mean_of_the_formula_blended_per_sample() {
    let empty = render(&list([0.0; 2], page));
    let (mut largest, mut drawn) = (0.0_f64, 0_u32);
    let color = [INK.r * INK.a, INK.g * INK.a, INK.b * INK.a, INK.a];
    for shadow in cases() {
        let image = render(&shaded(shadow, true));
        let (tables, node) = (shadow.tables(), node_mask(shadow.corner));
        for (at, (got, below)) in texels(&image).iter().zip(texels(&empty)).enumerate() {
            let (x, y) = (at as u32 % SIZE[0], at as u32 / SIZE[0]);
            let shown = match (shadow.kind, node.data()[at]) {
                (TentKind::Drop, 0) | (TentKind::Inner, 255) => true,
                (TentKind::Drop, 255) | (TentKind::Inner, 0) => false,
                _ => continue,
            };
            if !shown {
                assert_eq!(got, below, "{shadow:?} draws at {x}, {y}");
                continue;
            }
            let samples: [[u8; 4]; PASS_COUNT] = std::array::from_fn(|pass| {
                let strength = tables.evaluate(x as i32, y as i32, pass);
                if strength <= 0.0 {
                    return *below;
                }
                let offset = NoiseTile::get().unwrap().at(x, y);
                over(
                    dithered(color.map(|c| c * strength), offset).map(store),
                    *below,
                )
            });
            for channel in 0..4 {
                let sum: u32 = samples.iter().map(|px| u32::from(px[channel])).sum();
                let difference = (f64::from(got[channel]) - f64::from(sum) / 4.0).abs();
                largest = largest.max(difference);
            }
            drawn += u32::from(got != below);
        }
    }
    assert!(drawn > 100_000, "{drawn}");
    // Only the rounding of the mean is left.
    assert!(largest <= 0.5, "{largest}");
}

#[test]
fn the_node_hides_a_drop_shadow_and_bounds_an_inner_one() {
    let empty = render(&list([0.0; 2], page));
    for (kind, spread) in [(TentKind::Drop, 5.0), (TentKind::Inner, 5.0)] {
        let shadow = Shadow {
            corner: 7.0,
            spread,
            offset: [0.0; 2],
            ..Shadow::new(kind)
        };
        assert_ne!(shadow.cast().0, BOX);
        let node = node_mask(shadow.corner);
        let image = render(&shaded(shadow, true));
        let is_drop = kind == TentKind::Drop;
        for (at, (got, below)) in texels(&image).iter().zip(texels(&empty)).enumerate() {
            if node.data()[at] == if is_drop { 255 } else { 0 } {
                assert_eq!(got, below, "{kind:?} at {at}");
            }
        }
        // At the middle of the left edge the spread moves the shadow past half strength.
        let row = 69 * SIZE[0] as usize;
        let beside = row + if is_drop { 49 } else { 52 };
        let alone = render(&list([0.0; 2], |b| shadow.record(b, true)));
        let flat = Shadow {
            spread: 0.0,
            ..shadow
        };
        let flat = render(&list([0.0; 2], |b| flat.record(b, true)));
        let [spread_alpha, flat_alpha] = [&alone, &flat].map(|image| texels(image)[beside][3]);
        assert!(
            spread_alpha > flat_alpha + 40,
            "{kind:?}: {spread_alpha} against {flat_alpha}"
        );

        let behind = Shadow {
            behind: true,
            ..shadow
        };
        let behind = render(&shaded(behind, true));
        assert_eq!(is_drop, texels(&behind) != texels(&image));
    }
}

#[test]
fn a_spread_that_leaves_nothing_drops_no_shadow_and_fills_the_shape() {
    let collapsed = |kind, spread| Shadow {
        corner: 7.0,
        spread,
        ..Shadow::new(kind)
    };
    let empty = render(&list([0.0; 2], page));
    let nothing = collapsed(TentKind::Drop, -20.0);
    assert_eq!(texels(&render(&shaded(nothing, true))), texels(&empty));

    let full = render(&shaded(collapsed(TentKind::Inner, 20.0), true));
    let color = [INK.r * INK.a, INK.g * INK.a, INK.b * INK.a, INK.a];
    for (at, covered) in node_mask(7.0).data().iter().enumerate() {
        match covered {
            0 => assert_eq!(texels(&full)[at], texels(&empty)[at]),
            255 => {
                let (x, y) = (at as u32 % SIZE[0], at as u32 / SIZE[0]);
                let offset = NoiseTile::get().unwrap().at(x, y);
                let source = dithered(color, offset).map(store);
                assert_eq!(texels(&full)[at], over(source, texels(&empty)[at]));
            }
            _ => {}
        }
    }
}

#[test]
fn a_mirrored_box_casts_the_mirrored_shadow() {
    let [x0, _, x1, _] = BOX;
    let shadow = Shadow {
        corner: 7.0,
        spread: 3.0,
        ..Shadow::new(TentKind::Drop)
    };
    let mirrored = Shadow {
        transform: Transform2D {
            m00: -1.0,
            m02: x0 + x1,
            ..Transform2D::identity()
        },
        ..shadow
    };
    // The box is its own mirror image, and the offset belongs to the canvas.
    let [plain, mirrored] =
        [shadow, mirrored].map(|shadow| render(&list([0.0; 2], |b| shadow.record(b, true))));
    let node = node_mask(7.0);
    for (at, covered) in node.data().iter().enumerate() {
        if *covered == 0 {
            assert_eq!(texels(&plain)[at], texels(&mirrored)[at], "at {at}");
        }
    }
}

#[test]
fn what_has_no_closed_form_is_drawn_from_its_path_and_reported() {
    let (sin, cos) = 0.3_f32.sin_cos();
    let turned = Transform2D {
        m00: cos,
        m01: -sin,
        m02: 20.0,
        m10: sin,
        m11: cos,
        m12: -10.0,
    };
    let stretched = Transform2D {
        m00: 1.25,
        ..Transform2D::identity()
    };
    for kind in [TentKind::Drop, TentKind::Inner] {
        let shadow = Shadow {
            corner: 7.0,
            spread: 2.0,
            ..Shadow::new(kind)
        };
        for (reason, shadow) in [
            (
                "turns or skews",
                Shadow {
                    transform: turned,
                    ..shadow
                },
            ),
            (
                "stretches round corners",
                Shadow {
                    transform: stretched,
                    ..shadow
                },
            ),
            (
                "blur radius",
                Shadow {
                    blur: 0.0,
                    ..shadow
                },
            ),
            (
                "blend mode",
                Shadow {
                    blend_mode: BlendMode::Multiply,
                    ..shadow
                },
            ),
        ] {
            let (closed, diagnostics) = replay(&shaded(shadow, true), SIZE, None);
            assert!(
                matches!(&diagnostics[..], [one] if one.code == "TentShadowFallback" && one.message.contains(reason)),
                "{shadow:?}: {diagnostics:?}"
            );
            let path = render(&shaded(shadow, false));
            assert_eq!(texels(&closed), texels(&path), "{shadow:?}");
        }
    }
    let stretched_square = Shadow {
        transform: stretched,
        ..Shadow::new(TentKind::Drop)
    };
    render(&shaded(stretched_square, true));
}

/// Shadows that reach 400 texels and leave no soft edge of their node on the canvas.
fn bare_scene(crop: [f32; 2]) -> DisplayList {
    list(crop, |b| {
        fill(
            b,
            [0.0, 0.0, 200.0, 400.0],
            0.0,
            ColorRgba::new(0.9, 0.6, 0.2, 1.0),
        );
        let shift = 250.0 + 1.0 / 3.0;
        let shadow = Shadow {
            corner: 7.0,
            spread: 4.5,
            blur: 200.0,
            behind: true,
            transform: down(shift),
            ..Shadow::new(TentKind::Drop)
        };
        let [x0, y0, x1, y1] = BOX;
        let subtree = b.begin_subtree(Some([x0, y0 + shift, x1, y1 + shift]));
        shadow.record(b, true);
        b.end_subtree(subtree.unwrap()).unwrap();
        Shadow {
            blur: 17.0,
            transform: down(77.7),
            ..shadow
        }
        .record(b, true);
    })
}

/// One shadow of a node whose subtree is culled by its box.
fn far_scene(shadow: Shadow) -> DisplayList {
    list([0.0; 2], |b| {
        let color = ColorRgba::new(0.9, 0.6, 0.2, 1.0);
        fill(b, [0.0, 0.0, 95.0, 1000.0], 0.0, color);
        let ts = shadow.transform;
        let [x0, y0, x1, y1] = BOX.map(|edge| edge * ts.m11);
        let subtree = b.begin_subtree(Some([x0, y0 + ts.m12, x1, y1 + ts.m12]));
        shadow.record(b, true);
        b.end_subtree(subtree.unwrap()).unwrap();
    })
}

/// Shadows with the edges of their nodes, on the canvas and in a clipped, blurred layer.
fn layered_scene() -> DisplayList {
    list([0.0; 2], |b| {
        fill(
            b,
            [0.0, 0.0, 95.0, 330.0],
            0.0,
            ColorRgba::new(0.9, 0.6, 0.2, 1.0),
        );
        let shadow = Shadow {
            corner: 7.0,
            spread: 4.5,
            blur: 40.0,
            transform: down(250.25),
            ..Shadow::new(TentKind::Drop)
        };
        shadow.record(b, true);
        Shadow {
            kind: TentKind::Inner,
            blur: 9.0,
            ..shadow
        }
        .record(b, true);
        let clip = outline([4.25, 3.0, 88.0, 290.0], 6.0);
        let clip = b.push_tiny_skia_path(&clip).unwrap();
        for command in [
            PaintCmd::PushClip {
                path: clip,
                fill_rule: RULE,
                transform: Transform2D::identity(),
                inverted: false,
            },
            PaintCmd::PushIsolatedLayer {
                opacity: 0.8,
                blend_mode: BlendMode::Normal,
                layer_blur_radius: Some(3.0),
                bg_blurs: Vec::new(),
                bounds_hint: Some([10.0, 40.0, 80.0, 300.0]),
            },
        ] {
            b.push_cmd(command).unwrap();
        }
        Shadow {
            transform: down(101.5),
            ..shadow
        }
        .record(b, true);
        b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
        b.push_cmd(PaintCmd::PopClip).unwrap();
    })
}

fn down(shift: f32) -> Transform2D {
    Transform2D {
        m12: shift,
        ..Transform2D::identity()
    }
}

#[test]
fn bands_show_the_bytes_of_the_whole_canvas() {
    const HEIGHT: u32 = 2016;
    const KEPT: u32 = 72;
    const PAD: u32 = 32;
    let width = SIZE[0] as usize;
    let wide = Shadow {
        corner: 7.0,
        blur: 348.0,
        transform: down(420.25),
        ..Shadow::new(TentKind::Drop)
    };
    // The scale is that of a pattern's tile.
    let tile = Shadow {
        spread: 40.0,
        blur: 6.0,
        transform: Transform2D {
            m00: 4.0,
            m11: 4.0,
            ..down(380.0)
        },
        ..wide
    };
    // Outlines may round differently per band, so only the bare shadows lie at odd places.
    for (name, dl) in [
        ("bare", bare_scene([0.0; 2])),
        ("bare, cropped", bare_scene([3.7, 10.1])),
        ("layered", layered_scene()),
        ("a blur of 696 texels", far_scene(wide)),
        ("a spread of 320 texels", far_scene(tile)),
    ] {
        let (whole, diagnostics) = replay(&dl, [SIZE[0], HEIGHT], None);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        for first in (0..HEIGHT).step_by(KEPT as usize) {
            let pad = PAD.min(first);
            let size = [SIZE[0], pad + KEPT + PAD];
            let (band, _) = replay(&dl, size, Some((first - pad, pad..pad + KEPT)));
            let kept = texels(&band).chunks_exact(width).skip(pad as usize);
            let rows = texels(&whole).chunks_exact(width).skip(first as usize);
            for (row, (got, want)) in kept.zip(rows).take(KEPT as usize).enumerate() {
                assert!(got == want, "{name}: canvas row {}", first as usize + row);
            }
        }
    }
}

#[test]
fn every_band_reads_the_formula_at_the_same_canvas_rows() {
    let crop = [3.7, 10.1];
    let whole = Transform::from_scale(SCALE, SCALE).pre_translate(-crop[0], -crop[1]);
    let frame = |rows: f32, roi_offset| {
        let viewport_ts = Transform::from_translate(0.0, -rows).pre_concat(whole);
        let view = ReplayView {
            viewport_ts,
            roi_offset,
        };
        CanvasFrame::new(view, [crop[0], crop[1], 90.0, 70.0])
    };
    let first = frame(0.0, (0.0, 0.0));
    assert_eq!(first.origin, [0, 0]);
    let far = frame(5_000.0, (7.0, 11.0));
    assert_eq!((far.shift, far.origin), (first.shift, [7, 5_011]));
    // Without the correction the edges would move by this much.
    assert_ne!(whole.ty - 5_000.0 + 5_000.0, whole.ty);
}

#[test]
fn lines_that_are_clear_of_each_other_cross_where_an_inner_shadow_is_zero() {
    let mut skipped = 0;
    for shadow in cases().into_iter().filter(|s| s.kind == TentKind::Inner) {
        let tables = shadow.tables();
        for (y, row) in tables.rows.iter().enumerate() {
            for (x, column) in tables.columns.iter().enumerate() {
                if Clearance::new(row).is_clear_of(Clearance::new(column)) {
                    let of = |pass| tables.evaluate(x as i32, y as i32, pass);
                    assert_eq!([0, 1, 2, 3].map(of), [0.0; 4], "{shadow:?} at {x}, {y}");
                    skipped += 1;
                }
            }
        }
    }
    assert!(skipped > 10_000, "{skipped}");
}

#[test]
#[ignore = "prints times; run it in a release build"]
fn times() {
    let size = [2_880, 1_800];
    let [w, h] = size.map(|side| side as f32 / SCALE);
    for (what, kind, blur) in [
        ("card, radius 12", TentKind::Drop, 12.0),
        ("card, radius 100", TentKind::Drop, 100.0),
        ("inner, radius 12", TentKind::Inner, 12.0),
    ] {
        let time = |closed_form: bool| {
            let shadow = Shadow {
                corner: 7.0,
                blur,
                transform: Transform2D {
                    m00: w / 60.0,
                    m02: -BOX[0] * w / 60.0 + w * 0.2,
                    m11: w / 60.0,
                    m12: -BOX[1] * w / 60.0 + h * 0.15,
                    ..Transform2D::identity()
                },
                ..Shadow::new(kind)
            };
            let dl = list([0.0; 2], |b| shadow.record(b, closed_form));
            let mut runs: Vec<_> = (0..7)
                .map(|_| {
                    let start = std::time::Instant::now();
                    replay(&dl, size, None);
                    start.elapsed()
                })
                .collect();
            runs.sort();
            runs[3]
        };
        println!("{what}: Gaussian {:?}, tent {:?}", time(false), time(true));
    }
}
