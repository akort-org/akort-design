//! Drop shadows without a closed form against the tables of `exact::lattice`; the reference has the noise, the store and the knock-out of its own.

use akort_design::ir::{BlendMode, BlurKernel, BooleanOp, ColorRgba, Transform2D};
use akort_design::raster::display_list::{
    BooleanExpr, DisplayList, EffectSource, PaintCmd, PathFillRule,
};
use akort_design::raster::exact::lattice::{LatticeShadow, Silhouette};
use akort_design::raster::exact::noise::NoiseTile;
use akort_design::raster::exact::tent::{TentCaster, TentKind, TentShadow};
use akort_design::raster::exact::{
    SAMPLE_OFFSETS_SIXTEENTHS, dithered, is_shaded, over, store, under_light,
};
use akort_design::raster::gpu::ForcedSlices;

use super::harness::{Canvas, Gpu, MODES, View, assert_exact, fill, four_passes, list, rect_path};
use super::tent_reference::{push_outline, texel_and_pass};

/// More than one tile of the lattice each way.
const VIEW: View = View {
    size: [300, 280],
    canvas: Canvas::Double,
    background: None,
    rounding: MODES[0],
};
/// Output pixels; the lower right one runs out of the view.
const CARDS: [[f32; 4]; 2] = [[120.0, 90.0, 210.0, 170.0], [180.0, 130.0, 2500.0, 700.0]];
const OFFSET: [f32; 2] = [6.0, -9.0];
const INK: [f32; 4] = [0.137, 0.711, 0.918, 0.6431];
const PAPER: [u8; 4] = [240, 200, 90, 255];

#[derive(Debug, Clone, Copy)]
struct Case {
    /// `None` casts the shadow of the first card alone.
    op: Option<BooleanOp>,
    radius: f32,
    behind: bool,
    inner: bool,
    /// Output pixels.
    offset: [f32; 2],
}

const CASES: [Case; 10] = [
    Case {
        op: None,
        radius: 2.0,
        behind: false,
        inner: false,
        offset: OFFSET,
    },
    Case {
        op: None,
        radius: 108.0,
        behind: true,
        inner: false,
        offset: OFFSET,
    },
    Case {
        op: None,
        radius: 6.0,
        behind: false,
        inner: false,
        offset: OFFSET,
    },
    Case {
        op: Some(BooleanOp::Union),
        radius: 4.0,
        behind: false,
        inner: false,
        offset: OFFSET,
    },
    Case {
        op: Some(BooleanOp::Exclude),
        radius: 12.5,
        behind: false,
        inner: false,
        offset: OFFSET,
    },
    Case {
        op: Some(BooleanOp::Subtract),
        radius: 40.0,
        behind: true,
        inner: false,
        offset: OFFSET,
    },
    Case {
        op: None,
        radius: 9.0,
        behind: false,
        inner: true,
        offset: OFFSET,
    },
    Case {
        op: Some(BooleanOp::Subtract),
        radius: 5.0,
        behind: false,
        inner: true,
        offset: OFFSET,
    },
    // The shadow ends between the samples of a texel (material3 58966:3972).
    Case {
        op: None,
        radius: 3.5,
        behind: false,
        inner: false,
        offset: [6.125, -8.8125],
    },
    Case {
        op: Some(BooleanOp::Union),
        radius: 12.3,
        behind: true,
        inner: false,
        offset: OFFSET,
    },
];

fn scene(case: Case) -> DisplayList {
    let [r, g, b, a] = INK;
    list(|builder| {
        let page = rect_path(builder, [0.0, 0.0, 300.0, 280.0]);
        builder.push_cmd(fill(page, PAPER)).unwrap();
        let [first, second] = CARDS.map(|card| rect_path(builder, card));
        let (fill_rule, transform) = (PathFillRule::NonZero, Transform2D::identity());
        let source = match case.op {
            None => EffectSource::Path {
                path: first,
                fill_rule,
                transform,
            },
            Some(op) => {
                let children = [first, second].map(|path| BooleanExpr::Leaf {
                    path,
                    fill_rule,
                    transform,
                });
                let expr = BooleanExpr::Combine {
                    op,
                    children: children.into(),
                };
                EffectSource::Boolean(builder.push_boolean(expr).unwrap())
            }
        };
        let (color, radius) = (ColorRgba::new(r, g, b, a), case.radius);
        let shadow = if case.inner {
            PaintCmd::InnerShadow {
                source,
                color,
                offset: case.offset,
                radius,
                spread: 0.0,
                blend_mode: BlendMode::Normal,
            }
        } else {
            PaintCmd::DropShadow {
                source,
                color,
                offset: case.offset,
                radius,
                spread: 0.0,
                show_behind_node: case.behind,
                blend_mode: BlendMode::Normal,
                is_layered: false,
            }
        };
        builder.push_cmd(shadow).unwrap();
    })
}

fn expected(case: Case) -> Vec<[u8; 4]> {
    let cards = CARDS.map(|card| card.map(|v| v as i32 * 2));
    let [dx, dy] = case.offset.map(|v| f64::from(v) * 2.0);
    let [first, second] = cards.map(|[x0, y0, x1, y1]| {
        let corners = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
        let corners = corners.map(|[x, y]| [f64::from(x) + dx, f64::from(y) + dy]);
        let lines: Vec<_> = (0..4).map(|i| [corners[i], corners[(i + 1) % 4]]).collect();
        Silhouette::outline(&lines, false)
    });
    let silhouette = match case.op {
        None => first,
        Some(op) => Silhouette::Combined {
            op,
            parts: vec![first, second],
        },
    };
    let [r, g, b, a] = INK;
    let color = if case.inner {
        [0.0, 0.0, 0.0, 1.0]
    } else {
        [r * a, g * a, b * a, a]
    };
    let radius = f64::from(case.radius) * 2.0;
    let shadow = LatticeShadow::new(silhouette, color, (BlurKernel::Tent, radius), VIEW.rounding);
    let size = VIEW.size.map(|side| side as i32 * 2);
    let tables = shadow.tables(0..size[0], 0..size[1]);
    let noise = NoiseTile::get().unwrap();
    // A shadow ends at its radius from the box of the casters, whatever its cells hold beyond.
    let casters = if case.op.is_some() { 2 } else { 1 };
    let reached = |x: i32, y: i32, pass: usize| {
        let [right, down] = SAMPLE_OFFSETS_SIXTEENTHS[pass].map(|part| f64::from(part) / 16.0);
        let (x, y) = (f64::from(x) + right, f64::from(y) + down);
        let ends = |at: usize| cards[..casters].iter().map(move |card| card[at]);
        let first = |at: usize| f64::from(ends(at).min().unwrap()) - radius;
        let last = |at: usize| f64::from(ends(at).max().unwrap()) + radius;
        (first(0) + dx..last(2) + dx).contains(&x) && (first(1) + dy..last(3) + dy).contains(&y)
    };
    four_passes(VIEW, |at| {
        let ([x, y], pass) = texel_and_pass(VIEW, at);
        let [in_a, in_b] =
            cards.map(|[x0, y0, x1, y1]| (x0..x1).contains(&x) && (y0..y1).contains(&y));
        let is_own = match case.op {
            None => in_a,
            Some(BooleanOp::Union) => in_a || in_b,
            Some(BooleanOp::Intersect) => in_a && in_b,
            Some(BooleanOp::Subtract) => in_a && !in_b,
            Some(BooleanOp::Exclude) => in_a != in_b,
        };
        let seen = tables.evaluate(x as usize, y as usize, pass, VIEW.rounding);
        let is_cut = if case.inner {
            !is_own
        } else {
            (is_own && !case.behind) || !reached(x, y, pass)
        };
        let shows = if case.inner {
            is_shaded(seen[3])
        } else {
            seen[3] > 0.0
        };
        if !shows || is_cut {
            return PAPER;
        }
        let offset = noise.at(x as u32, y as u32);
        let source = if case.inner {
            under_light([r * a, g * a, b * a, a], seen[3], offset)
        } else {
            dithered(seen, offset)
        };
        over(source.map(store), PAPER)
    })
}

#[test]
fn a_raster_shadow_shows_the_cells_of_the_rust_rule_in_every_slice() {
    let Some(mut gpu) = Gpu::open("a_raster_shadow_shows_the_cells") else {
        return;
    };
    let scenes = CASES.map(|case| (case, scene(case), expected(case)));
    for (case, dl, expected) in &scenes {
        assert!(expected.iter().any(|pixel| *pixel != PAPER));
        let whole = gpu.premultiplied(dl, VIEW);
        assert_exact(&format!("{case:?}"), VIEW, &whole, expected);
    }
    for grid in [[2, 1], [1, 2], [3, 2]] {
        gpu.force_slices(ForcedSlices::Grid(grid));
        for (case, dl, expected) in &scenes {
            let (sliced, found) = gpu.premultiplied_with_diagnostics(dl, VIEW);
            assert!(found.iter().all(|d| d.code == "GpuTestSlices"), "{found:?}");
            assert_exact(&format!("{case:?} in {grid:?}"), VIEW, &sliced, expected);
        }
    }
}

/// Closed forms of a turned card and of a circle; the noise, the store and the shader's formula are checked together.
#[test]
fn turned_cards_and_circles_have_the_shadows_of_the_rust_formula() {
    let Some(mut gpu) = Gpu::open("turned_cards_and_circles") else {
        return;
    };
    for (size, radius, blur, angle, is_inner) in [
        ([100.0, 70.0], 0.0, 16.0, 0.35, false),
        ([100.0, 70.0], 9.0, 5.0, 0.35, false),
        ([100.0, 70.0], 0.0, 16.0, 0.35, true),
        ([100.0, 70.0], 9.0, 5.0, 0.35, true),
        ([80.0, 80.0], 40.0, 12.0, 0.0, true),
    ] {
        let (sin, cos) = f64::sin_cos(angle);
        let transform = Transform2D {
            m00: cos as f32,
            m01: -sin as f32,
            m02: 130.0,
            m10: sin as f32,
            m11: cos as f32,
            m12: 60.0,
        };
        let is_circle = angle == 0.0;
        let (rect, [r, g, b, a]) = ([0.0, 0.0, size[0], size[1]], INK);
        let dl = list(|builder| {
            let page = rect_path(builder, [0.0, 0.0, 300.0, 280.0]);
            builder.push_cmd(fill(page, PAPER)).unwrap();
            let source = EffectSource::RoundRect {
                path: push_outline(builder, (rect, radius)),
                rect,
                radius,
                fill_rule: PathFillRule::NonZero,
                transform,
                is_circle,
            };
            let color = ColorRgba::new(r, g, b, a);
            let shadow = if is_inner {
                PaintCmd::InnerShadow {
                    source,
                    color,
                    offset: OFFSET,
                    radius: blur,
                    spread: 0.0,
                    blend_mode: BlendMode::Normal,
                }
            } else {
                PaintCmd::DropShadow {
                    source,
                    color,
                    offset: OFFSET,
                    radius: blur,
                    spread: 0.0,
                    show_behind_node: true,
                    blend_mode: BlendMode::Normal,
                    is_layered: false,
                }
            };
            builder.push_cmd(shadow).unwrap();
        });
        let ts = [transform.m00, transform.m01, transform.m10, transform.m11].map(f64::from);
        let half = size.map(f64::from).map(|side| side / 2.0);
        let node_middle = [
            130.0 + ts[0] * half[0] + ts[1] * half[1],
            60.0 + ts[2] * half[0] + ts[3] * half[1],
        ]
        .map(|v| v * 2.0);
        let middle = [node_middle[0] + 12.0, node_middle[1] - 18.0];
        let caster = TentCaster {
            x: [middle[0] - half[0] * 2.0, middle[0] + half[0] * 2.0],
            y: [middle[1] - half[1] * 2.0, middle[1] + half[1] * 2.0],
            corner_radius: f64::from(radius) * 2.0,
        };
        let kind = if is_inner {
            TentKind::Inner
        } else {
            TentKind::Drop
        };
        let tent = TentShadow::new(kind, caster, 0.0, f64::from(blur) * 2.0).unwrap();
        let tent = if is_circle {
            tent.of_circle(true)
        } else {
            tent.turned([cos, sin])
        };
        let canvas = VIEW.size.map(|side| side as i32 * 2);
        let tables = tent.tables(0..canvas[0], 0..canvas[1]);
        // How far a point lies inside the outline of the node, in texels.
        let depth = |x: f64, y: f64| {
            let (dx, dy) = (x - node_middle[0], y - node_middle[1]);
            let corner = f64::from(radius) * 2.0;
            let u = (dx * cos + dy * sin).abs() - half[0] * 2.0 + corner;
            let v = (dy * cos - dx * sin).abs() - half[1] * 2.0 + corner;
            corner - u.max(0.0).hypot(v.max(0.0)) - u.max(v).min(0.0)
        };
        let noise = NoiseTile::get().unwrap();
        let expected = four_passes(VIEW, |at| {
            let ([x, y], pass) = texel_and_pass(VIEW, at);
            let strength = tables.evaluate(x, y, pass);
            let is_hidden = is_inner && depth(f64::from(x) + 0.5, f64::from(y) + 0.5) < 0.0;
            if strength <= 0.0 || is_hidden {
                return PAPER;
            }
            let offset = noise.at(x as u32, y as u32);
            let ink = [r * a, g * a, b * a, a];
            let sample = if is_inner {
                under_light(ink, 1.0 - strength, offset)
            } else {
                dithered(ink.map(|channel| channel * strength), offset)
            };
            over(sample.map(store), PAPER)
        });
        let found = gpu.premultiplied(&dl, VIEW);
        // The edge of the node is left to the tests of outlines.
        let is_edge = |at: usize| {
            let [x, y] = [at as u32 % VIEW.size[0], at as u32 / VIEW.size[0]];
            is_inner && depth(f64::from(x * 2 + 1), f64::from(y * 2 + 1)).abs() < 3.0
        };
        // Square roots and quotients may end in another bit, which moves a byte at a tie of the store.
        let pairs = found.iter().zip(&expected).enumerate();
        let wrong: Vec<_> = pairs
            .filter(|(at, (a, b))| a != b && !is_edge(*at))
            .map(|(_, pair)| pair)
            .collect();
        assert!(wrong.len() <= found.len() / 1000, "{} wrong", wrong.len());
        let near = |a: &[u8; 4], b: &[u8; 4]| a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= 1);
        assert!(wrong.iter().all(|(a, b)| near(a, b)));
        assert!(expected.iter().any(|pixel| *pixel != PAPER));
    }
}
