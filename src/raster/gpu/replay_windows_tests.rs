use tiny_skia::{PathBuilder, Rect};

use super::super::slices::{Canvas, ForcedSlices, Frames};
use super::tests::{MIB, Rig, clip, fill, list};
use super::{GpuReplayTarget, render_display_list_to_rgba_blocking};
use crate::ir::{BlendMode, BlurLook, ColorRgba, FigmaRounding, ImageScaleMode, Transform2D};
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::{
    DisplayList, DisplayListBuilder, EffectSource, PaintCmd, PathFillRule, PathId, ResolvedPaint,
};
use crate::raster::gpu::replay_state::FrameArea;

/// Pixels of the output; its canvas has twice as many texels, so two tiles along each axis.
const SIZE: [u32; 2] = [400, 400];
const TARGET: GpuReplayTarget = GpuReplayTarget {
    viewport_ts: Transform2D {
        m00: 1.0,
        m01: 0.0,
        m02: 0.0,
        m10: 0.0,
        m11: 1.0,
        m12: 0.0,
    },
    eff_scale: 1.0,
    target_size: SIZE,
    background: None,
    rounding: FigmaRounding::DEFAULT,
    look: BlurLook::DEFAULT,
};

fn rect(b: &mut DisplayListBuilder, [x, y, w, h]: [f32; 4]) -> PathId {
    let rect = PathBuilder::from_rect(Rect::from_xywh(x, y, w, h).unwrap());
    b.push_tiny_skia_path(&rect).unwrap()
}

/// An image that no assets hold, which its diagnostic names `node`.
fn image(path: PathId, node: &str) -> PaintCmd {
    let mut cmd = fill(path);
    if let PaintCmd::FillPath { paint, .. } = &mut cmd {
        *paint = ResolvedPaint::Image {
            asset_hash: "absent".to_owned(),
            node_id: node.to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            turns: Default::default(),
            filters: None,
            is_video_poster: false,
            is_direct: false,
        };
    }
    cmd
}

/// A shadow without a blur, which has no closed form.
fn hard_shadow(path: PathId) -> PaintCmd {
    PaintCmd::DropShadow {
        source: EffectSource::RoundRect {
            path,
            rect: [900.0, 0.0, 910.0, 10.0],
            radius: 2.0,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            is_circle: false,
        },
        color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
        offset: [0.0; 2],
        radius: 0.0,
        spread: 0.0,
        show_behind_node: false,
        blend_mode: BlendMode::Normal,
        is_layered: false,
    }
}

const LAYER: PaintCmd = PaintCmd::PushIsolatedLayer {
    opacity: 0.5,
    blend_mode: BlendMode::Normal,
    layer_blur_radius: None,
    bg_blurs: Vec::new(),
    bounds_hint: None,
};

/// Content in the first tile, and more that is beside the canvas, under a clip that hides it, or in a hidden layer.
fn scene() -> DisplayList {
    list(|b| {
        let near = rect(b, [10.0, 10.0, 50.0, 50.0]);
        let last = rect(b, [300.0, 300.0, 50.0, 50.0]);
        let away = rect(b, [900.0, 0.0, 10.0, 10.0]);
        for cmd in [
            fill(near),
            image(near, "shown"),
            image(away, "beside"),
            hard_shadow(away),
            clip(away),
            image(near, "clipped"),
            LAYER,
            fill(near),
            PaintCmd::PopIsolatedLayer,
            PaintCmd::PopClip,
            LAYER,
            image(away, "hidden"),
            PaintCmd::PopIsolatedLayer,
            fill(last),
        ] {
            b.push_cmd(cmd).unwrap();
        }
    })
}

#[test]
fn boxes_hold_what_commands_draw_and_two_texels_more() {
    let budget = RequestMemoryBudget::new(MIB);
    let canvas = Canvas::of(&TARGET, 2, None);
    let frames = Frames::derive(&scene(), &canvas, &budget).unwrap();
    let boxed = |command: usize| frames.boxes.around(command..command + 1).unwrap();
    let FrameArea { min, max } = boxed(0);
    assert!(min.iter().all(|v| (10..=18).contains(v)), "{min:?}");
    assert!(max.iter().all(|v| (122..=130).contains(v)), "{max:?}");
    for beside in [2, 3, 4] {
        assert!(boxed(beside).is_empty(), "{beside}: {:?}", boxed(beside));
    }
    assert_eq!(frames.boxes.around(0..3), Some(boxed(0)));

    let broken = list(|b| {
        b.push_cmd(PaintCmd::PopClip).unwrap();
    });
    let frames = Frames::derive(&broken, &canvas, &budget).unwrap();
    assert_eq!(frames.boxes.around(0..1), None);
}

#[test]
fn what_no_window_shows_is_reported_once_and_changes_no_pixel() {
    let Some(mut rig) = Rig::new("what_no_window_shows_is_reported_once") else {
        return;
    };
    rig.budget = RequestMemoryBudget::new(64 * MIB);
    let dl = scene();
    let mut render = |slices| {
        rig.ctx.forced_slices = slices;
        let mut found = Vec::new();
        let rendered =
            render_display_list_to_rgba_blocking(rig.resources(), &dl, TARGET, &mut found);
        let mut said: Vec<_> = found
            .into_iter()
            .filter(|said| said.code != "GpuTestSlices")
            .map(|said| (said.code, said.node_id.unwrap_or_default()))
            .collect();
        said.sort();
        (rendered.unwrap().0, said)
    };
    let (whole, said) = render(None);
    let missing = ["beside", "clipped", "hidden", "shown"];
    let expected = missing.map(|node| ("MissingImageAsset".to_owned(), node.to_owned()));
    let fallback = ("TentShadowFallback".to_owned(), String::new());
    assert_eq!(said, [expected.as_slice(), &[fallback]].concat());
    let sliced = render(Some(ForcedSlices::Grid([2, 2])));
    assert!(sliced.0 == whole);
    assert_eq!(sliced.1, said);
}
