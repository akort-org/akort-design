use tiny_skia::{PathBuilder, Rect};

use super::super::super::GpuWorkTracker;
use super::super::super::device::PoolTextureFormat;
use super::super::super::readback::ensure_healthy;
use super::super::super::replay_draw::DrawState;
use super::super::accounting_tests::{FRAME, Rig, charged};
use super::super::blur::run_exact_or_pyramid_blur;
use super::super::draw_drop_shadow;
use super::*;
use crate::ir::{BlendMode, ColorRgba, Transform2D};
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::{DisplayListBuilder, PathFillRule, PathId};

const RECT: [f32; 4] = [12.0, 10.0, 30.0, 26.0];

fn node_list() -> DisplayList {
    let budget = RequestMemoryBudget::default();
    let mut builder = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
    let [x0, y0, x1, y1] = RECT;
    let rect = PathBuilder::from_rect(Rect::from_ltrb(x0, y0, x1, y1).unwrap());
    builder.push_tiny_skia_path(&rect).unwrap();
    builder.finish()
}

fn shadow(rect: [f32; 4], transform: Transform2D) -> Shadow {
    Shadow {
        source: EffectSource::RoundRect {
            path: PathId(0),
            rect,
            radius: 0.0,
            fill_rule: PathFillRule::NonZero,
            transform,
            is_circle: false,
        },
        color: ColorRgba::new(0.1, 0.2, 0.3, 0.5),
        offset: [2.0, 3.0],
        radius: 5.0,
        spread: 0.0,
        blend_mode: BlendMode::Normal,
        is_layered: false,
    }
}

#[test]
fn a_drop_shadow_charges_a_copy_and_a_cover_of_what_its_blur_reaches() {
    let Some(mut rig) = Rig::new("a_drop_shadow_charges_one_cover") else {
        return;
    };
    let (dl, identity) = (node_list(), Transform2D::identity());
    let mut session = rig.session();
    let clear = wgpu::Color::TRANSPARENT;
    session.push_target_frame(FRAME, [0, 0], clear).unwrap();
    // On a cleared frame the first read would copy nothing.
    session.frame_pass(FrameArea::full(FRAME)).unwrap();
    let mut draw = DrawState::default();
    let mut cost = |shadow: Shadow, behind_node| {
        charged(&mut session, |s| {
            draw_drop_shadow(s, &mut draw, &dl, shadow, behind_node).unwrap();
        })
    };
    // The rect is 18x16 texels large and reaches 5 more on every side.
    let samples = 4 * (18 + 10) * (16 + 10);
    let shown = shadow(RECT, identity);
    assert_eq!(cost(shown, true), (2, (1 + SAMPLE_LOADS) * samples));
    // The outline of the node is marked as a clip before that.
    let (draws, texels) = cost(shown, false);
    assert!(draws > 2 && texels > (1 + SAMPLE_LOADS) * samples);
    assert!(texels < 2 * SAMPLE_LOADS * samples, "{texels}");
    let empty = shadow([12.0, 10.0, 12.0, 26.0], identity);
    let away = Transform2D {
        m02: 900.0,
        ..identity
    };
    for unseen in [empty, shadow(RECT, away)] {
        assert_eq!(cost(unseen, false), (0, 0));
    }
    drop(session.pop_target_frame().unwrap());
    session.finish().unwrap();
    assert!(rig.diagnostics.is_empty(), "{:?}", rig.diagnostics);
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn a_large_blur_is_exact_only_while_a_quarter_of_the_cap_stays_free() {
    const SIDE: u32 = 64;
    const SIGMA: f32 = 30.0;
    let Some(mut rig) = Rig::new("a_large_blur_is_exact_only_while") else {
        return;
    };
    // Two passes of 2 * 90 + 1 reads.
    let cost = 2 * u64::from(SIDE * SIDE) * 181;
    let cap = cost.div_ceil(3) * 4;
    for (used, codes) in [(0, &[][..]), (cap / 100, &["GpuBlurApproximation"])] {
        rig.diagnostics.clear();
        let mut session = rig.session();
        session.work = GpuWorkTracker::with_caps(100, cap);
        session.work.charge_texel_ops(used).unwrap();
        let format = PoolTextureFormat::Rgba8Unorm;
        let source = session.acquire_1x(format, [SIDE; 2]).unwrap();
        drop(run_exact_or_pyramid_blur(&mut session, source, SIGMA).unwrap());
        session.finish().unwrap();
        let found: Vec<_> = rig.diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert_eq!(found, codes, "{used} used");
    }
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn a_half_turn_that_f32_leaves_slightly_skewed_counts_as_upright() {
    let caster = |m01: f32| RoundRectCaster {
        rect: RECT,
        radius: 2.0,
        transform: Transform2D {
            m00: -1.0,
            m01,
            m02: 40.0,
            m10: -m01,
            m11: -1.0,
            m12: 36.0,
        },
        is_circle: false,
    };
    let scale = CanvasScale {
        viewport: transform2d_to_skia(Transform2D::identity()),
        shift: [0.0; 2],
        eff_scale: 1.0,
    };
    let tent = |m01| {
        let kind = TentKind::Drop;
        tent_shadow(kind, caster(m01), scale, [2.0, 3.0], 5.0)
    };
    let (_, reached) = tent(8.7e-8).unwrap();
    assert_eq!(reached, [7.0, 8.0, 35.0, 34.0]);
    let (turned, _) = tent(1e-3).unwrap();
    assert!(turned.unwrap().tables(0..1, 0..1).turned.is_some());
}
