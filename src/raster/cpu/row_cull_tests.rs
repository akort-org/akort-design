use crate::raster::coverage::Passes;
use tiny_skia::{Path, PathBuilder, Pixmap, Rect, Transform};

use super::*;
use crate::ir::{BlendMode, ColorRgba, StrokeAlign, StrokeCap, StrokeJoin};
use crate::limits::RequestMemoryBudget;
use crate::raster::cpu::CpuReplayParams;
use crate::raster::display_list::{
    BgBlurSpec, DisplayListBuilder, PathFillRule, PathId, StrokeSpec,
};
use crate::traits::AssetLookup;

const W: u32 = 60;
const H: u32 = 240;

struct NoAssets;
impl AssetLookup for NoAssets {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

struct Scene(DisplayListBuilder);

impl Scene {
    fn new() -> Self {
        let budget = RequestMemoryBudget::new(32 * 1024 * 1024);
        let bounds = [0.0, 0.0, W as f32, H as f32];
        Self(DisplayListBuilder::new(bounds, None, budget).unwrap())
    }

    fn cmd(&mut self, cmd: PaintCmd) {
        self.0.push_cmd(cmd).unwrap();
    }

    fn path(&mut self, path: &Path) -> PathId {
        self.0.push_tiny_skia_path(path).unwrap()
    }

    fn rect(&mut self, y: f32, h: f32) -> PathId {
        let rect = Rect::from_xywh(6.3, y, 44.4, h).unwrap();
        self.path(&PathBuilder::from_rect(rect))
    }

    fn circle(&mut self, y: f32, r: f32) -> PathId {
        self.path(&PathBuilder::from_circle(30.2, y, r).unwrap())
    }

    fn fill(&mut self, path: PathId, shade: f32) {
        self.cmd(PaintCmd::FillPath {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            node_size: [44.4, 40.0],
            paint: solid(shade),
            blend_mode: BlendMode::Normal,
            opacity: 0.8,
        });
    }

    fn inside_stroke(&mut self, path: PathId) {
        self.cmd(PaintCmd::StrokePath {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            node_size: [44.4, 40.0],
            stroke: StrokeSpec {
                weight: 1.7,
                align: StrokeAlign::Inside,
                cap: StrokeCap::None,
                join: StrokeJoin::Miter,
                miter_limit: 4.0,
                dash_pattern: Vec::new(),
                dash_offset: 0.0,
                ring: None,
                open_shape: false,
                svg_hairline_compat: false,
            },
            paint: solid(0.1),
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        });
    }

    fn shadows(&mut self, path: PathId) {
        let source = EffectSource::Path {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
        };
        self.cmd(PaintCmd::DropShadow {
            source,
            color: ColorRgba::new(0.1, 0.2, 0.9, 0.7),
            offset: [1.5, 9.25],
            radius: 7.0,
            spread: 0.0,
            show_behind_node: false,
            blend_mode: BlendMode::Normal,
            is_layered: false,
        });
        self.cmd(PaintCmd::InnerShadow {
            source,
            color: ColorRgba::new(0.9, 0.2, 0.1, 0.7),
            offset: [0.0, -4.0],
            radius: 5.0,
            spread: 0.0,
            blend_mode: BlendMode::LinearBurn,
        });
    }

    fn push_clip(&mut self, path: PathId, inverted: bool) {
        self.cmd(PaintCmd::PushClip {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            inverted,
        });
    }

    fn push_layer(&mut self, blur: Option<f32>, bounds_hint: Option<[f32; 4]>) {
        self.cmd(PaintCmd::PushIsolatedLayer {
            opacity: 0.6,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: blur,
            bg_blurs: Vec::new(),
            bounds_hint,
        });
    }

    fn push_pass_through(&mut self, bounds: [f32; 4]) {
        self.cmd(PaintCmd::PushPassThroughLayer {
            opacity: 0.5,
            roi_scene_bounds: Some(bounds),
        });
    }
}

fn solid(shade: f32) -> ResolvedPaint {
    ResolvedPaint::Solid(ColorRgba::new(shade, 1.0 - shade, 0.4, 0.9))
}

fn plain_scene() -> DisplayList {
    let mut s = Scene::new();
    let page = s.rect(-30.0, 330.0);
    s.fill(page, 0.9);
    for i in 0..6_u8 {
        let y = 5.4 + 38.7 * f32::from(i);
        let card = s.rect(y, 30.2);
        let dot = s.circle(y + 12.0, 9.0);
        s.shadows(card);
        s.fill(card, 0.15 * f32::from(i));
        s.inside_stroke(card);
        s.push_clip(card, false);
        s.push_clip(dot, i == 2);
        s.fill(page, 0.5);
        s.cmd(PaintCmd::PopClip);
        s.fill(dot, 0.3);
        s.cmd(PaintCmd::PopClip);
        let bounds = [6.3, y, 50.7, y + 30.2];
        s.push_layer(None, Some(bounds));
        s.shadows(dot);
        s.push_pass_through(bounds);
        s.fill(dot, 0.7);
        s.inside_stroke(page);
        s.cmd(PaintCmd::PopPassThroughLayer);
        s.cmd(PaintCmd::PopIsolatedLayer);
    }
    s.0.finish()
}

fn blurred_scene() -> DisplayList {
    let mut s = Scene::new();
    let page = s.rect(-30.0, 330.0);
    s.fill(page, 0.9);
    for i in 0..4_u8 {
        let y = 9.4 + 58.7 * f32::from(i);
        let card = s.rect(y, 40.0);
        let dot = s.circle(y + 20.0, 14.0);
        let bounds = [6.3, y, 50.7, y + 40.0];
        s.fill(dot, 0.2);
        if i == 1 {
            s.push_layer(Some(3.0), Some(bounds));
            s.fill(card, 0.6);
            s.cmd(PaintCmd::PopIsolatedLayer);
        }
        if i == 2 {
            let spec = BgBlurSpec {
                path: card,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                radius: 4.0,
                is_rect: true,
                is_in_round_clip: false,
                clip_shadow: None,
                cut: None,
                ink: None,
            };
            s.cmd(PaintCmd::BackgroundBlur { spec, opacity: 0.9 });
        }
        if i == 3 {
            s.push_pass_through(bounds);
            s.fill(dot, 0.8);
            s.cmd(PaintCmd::PopPassThroughLayer);
        }
        s.shadows(card);
    }
    s.0.finish()
}

fn replay(dl: &DisplayList, scale: f32, ty: f32, rows: Option<Range<u32>>) -> Pixmap {
    let mut target = Pixmap::new(W, H).unwrap();
    let params = CpuReplayParams {
        viewport_ts: Transform::from_row(scale, 0.0, 0.0, scale, 0.0, ty),
        eff_scale: scale,
        passes: Passes::Mean,
        band_cull_active: false,
        band_cull_pad_px: 0.0,
    };
    let budget = RequestMemoryBudget::new(32 * 1024 * 1024);
    let mut backend = CpuTinySkiaBackend::new(&NoAssets, budget);
    let mut diagnostics = Vec::new();
    match rows {
        Some(rows) => {
            backend.replay_band_into_pixmap(dl, &mut target, params, rows, &mut diagnostics)
        }
        None => backend.replay_into_pixmap(dl, &mut target, params, &mut diagnostics),
    }
    .unwrap();
    assert!(diagnostics.is_empty());
    target
}

#[test]
fn kept_rows_match_a_full_replay_byte_for_byte() {
    for (name, dl) in [("plain", plain_scene()), ("blurred", blurred_scene())] {
        for (scale, ty) in [(1.0, 0.0), (1.0, -13.0), (2.0, -110.0)] {
            let full = replay(&dl, scale, ty, None);
            for top in (0..H).step_by(12) {
                for height in [1, 24] {
                    let rows = top..(top + height).min(H);
                    let band = replay(&dl, scale, ty, Some(rows.clone()));
                    let kept = (rows.start * W * 4) as usize..(rows.end * W * 4) as usize;
                    assert!(
                        band.data()[kept.clone()] == full.data()[kept],
                        "{name} scale={scale} ty={ty} rows={rows:?}"
                    );
                }
            }
        }
    }
}

/// Swaps every shadow cast by a path for one cast by the box of that path.
fn with_round_rect_sources(mut dl: DisplayList) -> DisplayList {
    let mut commands = std::mem::take(&mut dl.commands);
    for cmd in &mut commands {
        if let PaintCmd::DropShadow { source, .. } | PaintCmd::InnerShadow { source, .. } = cmd
            && let EffectSource::Path {
                path,
                fill_rule,
                transform,
            } = *source
        {
            *source = EffectSource::RoundRect {
                path,
                rect: dl.path(path).unwrap().bounds,
                radius: 0.0,
                fill_rule,
                transform,
                is_circle: false,
            };
        }
    }
    dl.commands = commands;
    dl
}

#[test]
fn round_rect_sources_are_culled_like_their_path() {
    let (paths, rects) = (plain_scene(), with_round_rect_sources(plain_scene()));
    assert_ne!(paths.commands, rects.commands);

    let budget = RequestMemoryBudget::new(1024 * 1024);
    let mut backend = CpuTinySkiaBackend::new(&NoAssets, budget);
    backend.visible_rows = Some(VisibleRows {
        top: 0.0,
        bottom: 24.0,
    });
    let view = ReplayView::new(Transform::identity(), &paths);
    let next = |dl, idx| backend.index_after_hidden(dl, idx, view).unwrap();
    let shadows = (0..paths.commands.len()).filter(|&idx| {
        matches!(
            paths.commands[idx],
            PaintCmd::DropShadow { .. } | PaintCmd::InnerShadow { .. }
        )
    });
    let mut skipped = 0;
    for idx in shadows {
        assert_eq!(next(&rects, idx), next(&paths, idx), "command {idx}");
        skipped += usize::from(next(&rects, idx).is_some());
    }
    assert!(skipped > 0);
}

#[test]
fn commands_that_miss_the_kept_rows_are_skipped() {
    let mut s = Scene::new();
    let far = s.rect(150.0, 20.0);
    s.fill(far, 0.5);
    s.push_clip(far, false);
    s.fill(far, 0.5);
    s.cmd(PaintCmd::PopClip);
    let dl = s.0.finish();
    let ink = |p: Pixmap| p.data().iter().any(|&v| v != 0);
    assert!(ink(replay(&dl, 1.0, 0.0, None)));
    assert!(ink(replay(&dl, 1.0, 0.0, Some(160..170))));
    assert!(!ink(replay(&dl, 1.0, 0.0, Some(0..20))));
}

#[test]
fn groups_that_report_diagnostics_or_split_subtrees_are_never_skipped() {
    let icon = PaintCmd::DrawSvgIcon {
        tinted_svg: String::new(),
        transform: Transform2D::identity(),
        svg_size: [1.0; 2],
        node_size: [1.0; 2],
    };
    let begin = PaintCmd::BeginSubtree {
        cull_bounds: None,
        end_index: 1,
    };
    assert!(is_self_contained(&[begin.clone(), PaintCmd::EndSubtree]));
    assert!(!is_self_contained(&[icon]));
    assert!(!is_self_contained(&[begin]));
    assert!(!is_self_contained(&[PaintCmd::EndSubtree]));
}

#[test]
fn row_cull_keeps_path_shifted_into_band_by_page_origin() {
    // At page_origin y = 1e8 (ULP = 8), m12 = 4.5 rounds up to +8.0, shifting +21 texels at 6x.
    let mut s = Scene::new();
    let rect = s.path(&PathBuilder::from_rect(
        Rect::from_xywh(4.0, 0.0, 10.0, 1.0).unwrap(),
    ));
    s.cmd(PaintCmd::FillPath {
        path: rect,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D {
            m12: 4.5,
            ..Transform2D::identity()
        },
        node_size: [10.0, 1.0],
        paint: solid(0.2),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    });
    let mut dl = s.0.finish();
    dl.page_origin = Some([0.0, 100_000_000.0]);
    // Unrounded y is [27..33]; PageStart shifts +37 texels to [64..70] inside band [60..80].
    let whole = replay(&dl, 6.0, 0.0, None);
    let banded = replay(&dl, 6.0, 0.0, Some(60..80));
    let row_bytes = (W * 4) as usize;
    let slice_whole = &whole.data()[60 * row_bytes..80 * row_bytes];
    let slice_banded = &banded.data()[60 * row_bytes..80 * row_bytes];
    assert!(
        slice_whole.iter().any(|&v| v != 0),
        "shifted rect must land in rows 60..80"
    );
    assert_eq!(slice_banded, slice_whole, "row cull dropped shifted path");
}
