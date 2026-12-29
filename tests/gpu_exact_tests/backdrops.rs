//! Random scenes look the same with one shared copy of the frame below its blending draws as with a new copy for every draw, and the same in slices as whole.

use std::collections::BTreeSet;

use akort_design::ir::{
    BlendMode, BooleanOp, CapabilityDiagnostic, FigmaRounding, MaskKind, Transform2D,
};
use akort_design::raster::RequestMemoryBudget;
use akort_design::raster::display_list::{
    BgBlurSpec, BooleanExpr, BooleanId, DisplayList, DisplayListBuilder, EffectSource, PaintCmd,
    PathFillRule, PathId, ResolvedPaint,
};
use akort_design::raster::gpu::ForcedSlices;
use tiny_skia::{PathBuilder, Rect};

use super::harness::{Canvas, Gpu, View, assert_exact, unit};

/// Two tiles in both directions on the canvas.
const SIZE: [u32; 2] = [290, 330];
const SEED: u32 = 0x7e57_0002;
/// A debug build takes minutes for what a release build draws in seconds.
const SCENES: u32 = if cfg!(debug_assertions) { 20 } else { 100 };
/// Scenes that once failed: a layer blurred in a blurred one (two), a clip on a leftover winding, a turned shadow.
const ONCE_WRONG: [u32; 4] = [70, 86, 233, 247];
const MANY_SCENES: u32 = 3000;
const RULE: PathFillRule = PathFillRule::NonZero;

const MODES: [BlendMode; 18] = [
    BlendMode::Normal,
    BlendMode::Darken,
    BlendMode::Multiply,
    BlendMode::LinearBurn,
    BlendMode::ColorBurn,
    BlendMode::Lighten,
    BlendMode::Screen,
    BlendMode::LinearDodge,
    BlendMode::ColorDodge,
    BlendMode::Overlay,
    BlendMode::SoftLight,
    BlendMode::HardLight,
    BlendMode::Difference,
    BlendMode::Exclusion,
    BlendMode::Hue,
    BlendMode::Saturation,
    BlendMode::Color,
    BlendMode::Luminosity,
];

/// Where every grid of `compare` cuts, in output pixels.
const CUT: f32 = 256.0;
/// How far the frame of a slice may reach beyond its cut in these scenes: a glass and a layer blur, one after the other.
const PADDING: f32 = 48.0;

/// Numbers that repeat from run to run.
struct Random(u32);

impl Random {
    fn below(&mut self, bound: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 % bound
    }

    fn chance(&mut self, percent: u32) -> bool {
        self.below(100) < percent
    }

    fn between(&mut self, low: f32, high: f32) -> f32 {
        low + (high - low) * self.below(4096) as f32 / 4096.0
    }

    fn mode(&mut self) -> BlendMode {
        MODES[self.below(MODES.len() as u32) as usize]
    }
}

/// One random list; every group it opens is closed again.
struct Scene<'b> {
    /// Whether the rasteriser gets every sample right; else no shape is turned and no oval crosses the edge of a frame.
    is_exact: bool,
    /// Whether this lies behind an export, where nothing is ever recorded that reads what is below it.
    is_behind: bool,
    random: &'b mut Random,
    list: &'b mut DisplayListBuilder,
}

impl Scene<'_> {
    fn push(&mut self, cmd: PaintCmd) {
        self.list.push_cmd(cmd).unwrap();
    }

    fn shape(&mut self) -> (PathId, Transform2D, [f32; 2]) {
        let largest = if self.random.chance(20) { 300.0 } else { 90.0 };
        let [w, h] = [0; 2].map(|_| self.random.between(4.0, largest));
        let bounds = Rect::from_xywh(0.0, 0.0, w, h).unwrap();
        let is_oval = self.random.chance(50);
        let turn = if self.random.chance(30) && self.is_exact {
            0.4_f32
        } else {
            0.0
        };
        let (sin, cos) = turn.sin_cos();
        let [x, y] = [260.0, 300.0].map(|high| self.random.between(-20.0, high));
        let transform = Transform2D {
            m00: cos,
            m01: -sin,
            m02: x,
            m10: sin,
            m11: cos,
            m12: y,
        };
        // llvmpipe clips a triangle at the edge of a frame and then misjudges samples on its long edges:
        // 12 of 102 ellipses that crossed it were wrong and none of 1,025 inside. NVIDIA is right at 74 frame heights.
        let stays_inside = [(x, w), (y, h)]
            .iter()
            .all(|(low, side)| *low >= 0.0 && low + side <= CUT - PADDING);
        let mut path = PathBuilder::new();
        if is_oval && (self.is_exact || stays_inside) {
            path.push_oval(bounds);
        } else {
            path.push_rect(bounds);
        }
        let path = self.list.push_tiny_skia_path(&path.finish().unwrap());
        (path.unwrap(), transform, [w, h])
    }

    fn paint(&mut self) -> ResolvedPaint {
        let mut ink = [0; 4].map(|_| self.random.below(256) as u8);
        if self.random.chance(30) {
            ink[3] = 255;
        }
        ResolvedPaint::Solid(unit(ink))
    }

    fn fill(&mut self) {
        let (path, transform, node_size) = self.shape();
        let cmd = PaintCmd::FillPath {
            path,
            fill_rule: RULE,
            transform,
            node_size,
            paint: self.paint(),
            blend_mode: self.random.mode(),
            opacity: 1.0,
        };
        self.push(cmd);
    }

    fn boolean(&mut self) {
        let bool_id = self.shapes();
        let cmd = PaintCmd::FillBoolean {
            bool_id,
            transform: Transform2D::identity(),
            node_size: SIZE.map(|side| side as f32),
            paint: self.paint(),
            blend_mode: self.random.mode(),
            opacity: 1.0,
        };
        self.push(cmd);
    }

    fn shapes(&mut self) -> BooleanId {
        let leaves = [0; 2].map(|_| {
            let (path, transform, _) = self.shape();
            BooleanExpr::Leaf {
                path,
                fill_rule: RULE,
                transform,
            }
        });
        let expr = BooleanExpr::Combine {
            op: BooleanOp::Exclude,
            children: leaves.to_vec(),
        };
        self.list.push_boolean(expr).unwrap()
    }

    fn shadow(&mut self) {
        let (path, transform, [w, h]) = self.shape();
        let source = if self.random.chance(50) {
            EffectSource::RoundRect {
                path,
                rect: [0.0, 0.0, w, h],
                radius: 0.0,
                fill_rule: RULE,
                transform,
                is_circle: false,
            }
        } else {
            EffectSource::Path {
                path,
                fill_rule: RULE,
                transform,
            }
        };
        let (color, offset) = (unit([20, 40, 160, 210]), [7.3, -4.1]);
        // Only Normal ones may take the closed form.
        let blend_mode = if self.random.chance(60) {
            BlendMode::Normal
        } else {
            self.random.mode()
        };
        let radius = self.random.between(0.0, 20.0);
        let cmd = if self.random.chance(50) {
            PaintCmd::DropShadow {
                source,
                color,
                offset,
                radius,
                spread: 2.0,
                show_behind_node: true,
                blend_mode,
                is_layered: false,
            }
        } else {
            PaintCmd::InnerShadow {
                source,
                color,
                offset,
                radius,
                spread: 2.0,
                blend_mode,
            }
        };
        self.push(cmd);
    }

    fn glass(&mut self) -> BgBlurSpec {
        let (path, transform, _) = self.shape();
        BgBlurSpec {
            path,
            fill_rule: RULE,
            transform,
            radius: self.random.between(2.0, 12.0),
            is_rect: true,
            is_in_round_clip: false,
            clip_shadow: None,
            cut: if self.random.chance(30) {
                Some(EffectSource::Boolean(self.shapes()))
            } else {
                None
            },
            ink: None,
        }
    }

    fn blur(&mut self) -> Option<f32> {
        let blurs = self.random.chance(25);
        blurs.then(|| self.random.between(2.0, 12.0))
    }

    fn opacity(&mut self) -> f32 {
        self.random.between(0.3, 1.2).min(1.0)
    }

    fn isolated(&mut self, depth: u32) {
        let glass = self.random.chance(20);
        let cmd = PaintCmd::PushIsolatedLayer {
            opacity: self.opacity(),
            blend_mode: self.random.mode(),
            layer_blur_radius: self.blur(),
            bg_blurs: if glass {
                vec![self.glass()]
            } else {
                Vec::new()
            },
            bounds_hint: None,
        };
        self.push(cmd);
        self.fill_group(depth - 1);
        self.push(PaintCmd::PopIsolatedLayer);
    }

    fn pass_through(&mut self, depth: u32) {
        let cmd = PaintCmd::PushPassThroughLayer {
            opacity: self.opacity(),
            roi_scene_bounds: None,
        };
        self.push(cmd);
        self.fill_group(depth - 1);
        self.push(PaintCmd::PopPassThroughLayer);
    }

    fn clipped(&mut self, depth: u32) {
        let (path, transform, _) = self.shape();
        let cmd = PaintCmd::PushClip {
            path,
            fill_rule: RULE,
            transform,
            inverted: self.random.chance(40),
        };
        self.push(cmd);
        self.fill_group(depth - 1);
        self.push(PaintCmd::PopClip);
    }

    fn masked(&mut self, depth: u32) {
        let kinds = [MaskKind::Vector, MaskKind::Alpha, MaskKind::Luminance];
        let kind = kinds[self.random.below(3) as usize];
        let (path, transform, _) = self.shape();
        let vector_mask = (kind == MaskKind::Vector).then_some((path, RULE, transform));
        self.push(PaintCmd::PushMaskGroup { kind, vector_mask });
        if kind != MaskKind::Vector {
            self.fill_group(1);
        }
        self.push(PaintCmd::BeginMaskContent);
        self.fill_group(depth - 1);
        self.push(PaintCmd::PopMaskGroup);
    }

    fn fill_group(&mut self, depth: u32) {
        for _ in 0..3 + self.random.below(6) {
            let kinds = if depth > 0 { 12 } else { 8 };
            match self.random.below(kinds) {
                0..=4 => self.fill(),
                5 => self.boolean(),
                6 => self.shadow(),
                7 if self.is_behind => self.fill(),
                7 => {
                    let (spec, opacity) = (self.glass(), self.opacity());
                    self.push(PaintCmd::BackgroundBlur { spec, opacity });
                }
                8 => self.isolated(depth),
                9 => self.pass_through(depth),
                10 => self.clipped(depth),
                _ => self.masked(depth),
            }
        }
    }
}

fn builder(background: Option<[u8; 4]>) -> DisplayListBuilder {
    let budget = RequestMemoryBudget::default();
    DisplayListBuilder::new([0.0; 4], background.map(unit), budget).unwrap()
}

/// Half of the scenes are exports with a page and blending ancestors behind them.
fn scene(random: &mut Random, is_exact: bool) -> DisplayList {
    let mut list = builder(None);
    if random.chance(50) {
        let mut below = builder(Some([90, 140, 60, 255]));
        let mut page = Scene {
            is_exact,
            is_behind: true,
            random: &mut *random,
            list: &mut below,
        };
        page.fill_group(0);
        list.set_underlay(below.finish());
    }
    let mut all = Scene {
        is_exact,
        is_behind: false,
        random,
        list: &mut list,
    };
    all.fill_group(2);
    list.finish()
}

/// The kinds of approximation in the frame; how it was cut is not one.
fn codes(found: &[CapabilityDiagnostic]) -> BTreeSet<&str> {
    let codes = found.iter().map(|d| d.code.as_str());
    let cuts = ["GpuTestSlices", "GpuSliceRetry"];
    codes.filter(|code| !cuts.contains(code)).collect()
}

/// Compares every scene, drawn whole and in slices with shared backdrops, with the whole one whose draws each copy their own.
fn compare(gpu: &mut Gpu, scenes: u32) {
    let mut random = Random(SEED);
    let is_exact = !gpu.is_software();
    for index in 0..scenes.max(ONCE_WRONG[3] + 1) {
        let dl = scene(&mut random, is_exact);
        let background = [None, Some(unit([200, 60, 90, 180]))][random.below(2) as usize];
        let view = View {
            size: SIZE,
            canvas: Canvas::Double,
            background,
            rounding: FigmaRounding::DEFAULT,
        };
        if index >= scenes && !ONCE_WRONG.contains(&index) {
            continue;
        }
        let mut draw = |grid, always_copy| {
            gpu.force_slices(ForcedSlices::Grid(grid));
            gpu.always_copy_backdrops(always_copy);
            gpu.premultiplied_with_diagnostics(&dl, view)
        };
        let (whole, found) = draw([1, 1], true);
        for grid in [[1, 1], [1, 2], [2, 2]] {
            let (actual, same) = draw(grid, false);
            let what = format!("scene {index} of {SEED:#x} in {grid:?}");
            assert_exact(&what, view, &actual, &whole);
            assert_eq!(codes(&same), codes(&found), "{what}");
        }
    }
}

#[test]
fn shared_backdrops_and_slices_change_no_random_scene() {
    let test = "shared_backdrops_and_slices_change_no_random_scene";
    if let Some(mut gpu) = Gpu::open(test) {
        compare(&mut gpu, SCENES);
    }
}

#[test]
#[ignore = "takes many minutes; run it in release after changes to slices, frames or backdrops"]
fn shared_backdrops_and_slices_change_none_of_many_random_scenes() {
    let test = "shared_backdrops_and_slices_change_none_of_many_random_scenes";
    if let Some(mut gpu) = Gpu::open(test) {
        compare(&mut gpu, MANY_SCENES);
    }
}

/// The case that llvmpipe gets wrong; every real card has to pass it.
#[test]
fn an_ellipse_across_the_edge_of_a_frame_keeps_its_samples() {
    let Some(mut gpu) = Gpu::open("an_ellipse_across_the_edge_of_a_frame") else {
        return;
    };
    if gpu.is_software() {
        // Even with AKORT_REQUIRE_GPU=1, because the software one is chosen on purpose.
        let test = "an_ellipse_across_the_edge_of_a_frame";
        super::skip::notice(&format!("SKIP {test}: the software rasteriser clips it"));
        return;
    }
    // A sample of its outline lies 0.0002 texels from a chord that ends 24 pixels below it.
    for up in 0..24_u8 {
        let dl = super::harness::list(|b| {
            let mut path = PathBuilder::new();
            path.push_oval(Rect::from_xywh(0.0, 0.0, 77.421875, 291.54492).unwrap());
            let path = b.push_tiny_skia_path(&path.finish().unwrap()).unwrap();
            let mut cmd = super::harness::fill(path, [137, 42, 250, 255]);
            if let PaintCmd::FillPath { transform, .. } = &mut cmd {
                (transform.m02, transform.m12) = (164.02344, 190.0 - f32::from(up));
            }
            b.push_cmd(cmd).unwrap();
        });
        let mut draw = |height| {
            let view = View {
                size: [SIZE[0], height],
                canvas: Canvas::Double,
                background: None,
                rounding: FigmaRounding::DEFAULT,
            };
            (view, gpu.premultiplied(&dl, view))
        };
        let (_, whole) = draw(500);
        for height in [259, 264, 267] {
            let (view, cut) = draw(height);
            let what = format!("moved up by {up}, in a frame of {height}");
            assert_exact(&what, view, &cut, &whole[..cut.len()]);
        }
    }
}
