//! Drop shadows without a closed form against the tables of `exact::lattice`; the reference has the noise, the store and the knock-out of its own.

use akort_design::ir::{BlendMode, BooleanOp, ColorRgba, Transform2D};
use akort_design::raster::display_list::{
    BooleanExpr, DisplayList, EffectSource, PaintCmd, PathFillRule,
};
use akort_design::raster::exact::lattice::{LatticeShadow, Silhouette};
use akort_design::raster::exact::noise::NoiseTile;
use akort_design::raster::exact::tent::{TentCaster, TentKind, TentShadow};
use akort_design::raster::exact::{dithered, over, store};
use akort_design::raster::gpu::ForcedSlices;

use super::harness::{Canvas, Gpu, MODES, View, assert_exact, fill, four_passes, list, rect_path};
use super::tent_reference::texel_and_pass;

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
}

const CASES: [Case; 6] = [
    Case {
        op: None,
        radius: 2.0,
        behind: false,
    },
    Case {
        op: None,
        radius: 108.0,
        behind: true,
    },
    Case {
        op: None,
        radius: 6.0,
        behind: false,
    },
    Case {
        op: Some(BooleanOp::Union),
        radius: 4.0,
        behind: false,
    },
    Case {
        op: Some(BooleanOp::Exclude),
        radius: 12.5,
        behind: false,
    },
    Case {
        op: Some(BooleanOp::Subtract),
        radius: 40.0,
        behind: true,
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
        let shadow = PaintCmd::DropShadow {
            source,
            color: ColorRgba::new(r, g, b, a),
            offset: OFFSET,
            radius: case.radius,
            spread: 0.0,
            show_behind_node: case.behind,
            blend_mode: BlendMode::Normal,
        };
        builder.push_cmd(shadow).unwrap();
    })
}

fn expected(case: Case) -> Vec<[u8; 4]> {
    let cards = CARDS.map(|card| card.map(|v| v as i32 * 2));
    let [dx, dy] = OFFSET.map(|v| v as i32 * 2);
    let [first, second] = cards.map(|[x0, y0, x1, y1]| {
        let corners = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
        let corners = corners.map(|[x, y]| [x + dx, y + dy].map(f64::from));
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
    let color = [r * a, g * a, b * a, a];
    let radius = f64::from(case.radius) * 2.0;
    let shadow = LatticeShadow::new(silhouette, color, radius, VIEW.rounding);
    let size = VIEW.size.map(|side| side as i32 * 2);
    let tables = shadow.tables(0..size[0], 0..size[1]);
    let noise = NoiseTile::get().unwrap();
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
        let seen = tables.evaluate(x as usize, y as usize, pass);
        if seen[3] <= 0.0 || (is_own && !case.behind) {
            return PAPER;
        }
        let offset = noise.at(x as u32, y as u32);
        over(dithered(seen, offset).map(store), PAPER)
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

/// The closed form of a turned card; the noise, the store and the shader's formula are checked together.
#[test]
fn a_turned_card_has_the_shadow_of_the_rust_formula() {
    let Some(mut gpu) = Gpu::open("a_turned_card") else {
        return;
    };
    let (sin, cos) = 0.35_f64.sin_cos();
    let transform = Transform2D {
        m00: cos as f32,
        m01: -sin as f32,
        m02: 130.0,
        m10: sin as f32,
        m11: cos as f32,
        m12: 60.0,
    };
    for (radius, blur) in [(0.0, 16.0), (9.0, 5.0)] {
        let (rect, [r, g, b, a]) = ([0.0, 0.0, 100.0, 70.0], INK);
        let dl = list(|builder| {
            let page = rect_path(builder, [0.0, 0.0, 300.0, 280.0]);
            builder.push_cmd(fill(page, PAPER)).unwrap();
            let path = rect_path(builder, rect);
            let source = EffectSource::RoundRect {
                path,
                rect,
                radius,
                fill_rule: PathFillRule::NonZero,
                transform,
            };
            let shadow = PaintCmd::DropShadow {
                source,
                color: ColorRgba::new(r, g, b, a),
                offset: OFFSET,
                radius: blur,
                spread: 0.0,
                show_behind_node: true,
                blend_mode: BlendMode::Normal,
            };
            builder.push_cmd(shadow).unwrap();
        });
        let ts = [transform.m00, transform.m01, transform.m10, transform.m11].map(f64::from);
        let middle = [
            130.0 + ts[0] * 50.0 + ts[1] * 35.0 + 6.0,
            60.0 + ts[2] * 50.0 + ts[3] * 35.0 - 9.0,
        ]
        .map(|v| v * 2.0);
        let caster = TentCaster {
            x: [middle[0] - 100.0, middle[0] + 100.0],
            y: [middle[1] - 70.0, middle[1] + 70.0],
            corner_radius: f64::from(radius) * 2.0,
        };
        let tent = TentShadow::new(TentKind::Drop, caster, 0.0, f64::from(blur) * 2.0).unwrap();
        let size = VIEW.size.map(|side| side as i32 * 2);
        let tables = tent.turned([cos, sin]).tables(0..size[0], 0..size[1]);
        let noise = NoiseTile::get().unwrap();
        let expected = four_passes(VIEW, |at| {
            let ([x, y], pass) = texel_and_pass(VIEW, at);
            let strength = tables.evaluate(x, y, pass);
            if strength <= 0.0 {
                return PAPER;
            }
            let color = [r * a, g * a, b * a, a].map(|channel| channel * strength);
            over(
                dithered(color, noise.at(x as u32, y as u32)).map(store),
                PAPER,
            )
        });
        let found = gpu.premultiplied(&dl, VIEW);
        // Square roots and quotients may end in another bit, which moves a byte at a tie of the store.
        let pairs = found.iter().zip(&expected);
        let wrong: Vec<_> = pairs.filter(|(a, b)| a != b).collect();
        assert!(wrong.len() <= found.len() / 1000, "{} wrong", wrong.len());
        let near = |a: &[u8; 4], b: &[u8; 4]| a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= 1);
        assert!(wrong.iter().all(|(a, b)| near(a, b)));
        assert!(expected.iter().any(|pixel| *pixel != PAPER));
    }
}
