//! Boxes that lists carry or the replays derive for shadows must never change a pixel, on either backend.

use tiny_skia::{PathBuilder, Pixmap, Rect, Transform};

use super::cpu::{CpuReplayParams, CpuTinySkiaBackend};
use super::display_list::record_boolean::test_support::{node, record_root, solid as red};
use super::display_list::{
    BooleanExpr, DisplayList, DisplayListBuilder, EffectSource, PaintCmd, PathFillRule, PathId,
};
use crate::ir::{
    BlendMode, BlurKernel, BlurLook, BooleanOp, ColorRgba, CornerRadii, Effect, EffectKind,
    NodeKind, NodeRecord, ResolvedView, Transform2D,
};
use crate::limits::RequestMemoryBudget;
use crate::raster::coverage::Passes;
use crate::traits::AssetLookup;

/// Scene units, of which every replay draws two texels each.
const SIZE: [f32; 2] = [200.0, 160.0];
const EVERYWHERE: Option<[f32; 4]> = Some([-1000.0, -1000.0, 1000.0, 1000.0]);
const RULE: PathFillRule = PathFillRule::NonZero;
const INK: ColorRgba = ColorRgba {
    r: 0.1,
    g: 0.2,
    b: 0.7,
    a: 0.9,
};
const TENT: BlurLook = BlurLook::DEFAULT;
const GAUSSIAN: BlurLook = BlurLook {
    kernel: BlurKernel::Gaussian,
    dither: true,
};

struct NoAssets;
impl AssetLookup for NoAssets {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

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

    /// Hard edges as often as blurred ones.
    fn radius(&mut self) -> f32 {
        if self.chance(50) {
            0.0
        } else {
            self.between(1.0, 16.0)
        }
    }

    fn look(&mut self) -> BlurLook {
        [TENT, GAUSSIAN][self.below(2) as usize]
    }
}

fn turned(degrees: f32, scale: f32, [x, y]: [f32; 2]) -> Transform2D {
    let (sin, cos) = degrees.to_radians().sin_cos();
    Transform2D {
        m00: cos * scale,
        m01: -sin * scale,
        m02: x,
        m10: sin * scale,
        m11: cos * scale,
        m12: y,
    }
}

/// Texel rows that a band draws beside its own, more than any spread or layer blur below reads.
const PAD: u32 = 260;

/// The rows `rows` of the frame, drawn like a band, or the whole frame.
fn on_cpu(dl: &DisplayList, look: BlurLook, rows: Option<[u32; 2]>) -> Vec<u8> {
    let [width, height] = SIZE.map(|side| side as u32 * 2);
    let [top, bottom] = rows.unwrap_or([0, height]);
    let above = top.min(PAD);
    let drawn = if rows.is_some() {
        // The mask of a spread is cut at the edges of the frame, so a band ends there too.
        above + (height - top).min(bottom - top + PAD)
    } else {
        height
    };
    let mut target = Pixmap::new(width, drawn).unwrap();
    let mut backend = CpuTinySkiaBackend::new(&NoAssets, RequestMemoryBudget::new(64 << 20));
    backend.look = look;
    let params = CpuReplayParams {
        viewport_ts: Transform::from_row(2.0, 0.0, 0.0, 2.0, 0.0, above as f32 - top as f32),
        eff_scale: 2.0,
        passes: Passes::One(0),
        band_cull_active: rows.is_some(),
        band_cull_pad_px: if rows.is_some() { PAD as f32 } else { 0.0 },
    };
    let kept = above..above + bottom - top;
    backend
        .replay_band_into_pixmap(dl, &mut target, params, kept, &mut Vec::new())
        .unwrap();
    let row = width as usize * 4;
    target.data()[kept_bytes(above, bottom - top, row)].to_vec()
}

fn kept_bytes(top: u32, rows: u32, row: usize) -> std::ops::Range<usize> {
    top as usize * row..(top + rows) as usize * row
}

/// Every band of the frame that differs from the same rows of the whole one.
fn wrong_bands(dl: &DisplayList, look: BlurLook, whole: &[u8]) -> Vec<[u32; 2]> {
    const ROWS: u32 = 16;
    let [width, height] = SIZE.map(|side| side as u32 * 2);
    let bands = (0..height)
        .step_by(ROWS as usize)
        .map(|top| [top, top + ROWS]);
    let differs = |[top, bottom]: &[u32; 2]| {
        let bytes = kept_bytes(*top, bottom - top, width as usize * 4);
        on_cpu(dl, look, Some([*top, *bottom])) != whole[bytes]
    };
    bands.filter(differs).collect()
}

/// Takes every box off a list and returns the commands as they were.
fn strip_boxes(dl: &mut DisplayList) -> Vec<PaintCmd> {
    let boxed = dl.commands.clone();
    for cmd in &mut dl.commands {
        match cmd {
            PaintCmd::BeginSubtree { cull_bounds, .. } => *cull_bounds = None,
            PaintCmd::PushPassThroughLayer {
                roi_scene_bounds: bounds,
                ..
            }
            | PaintCmd::PushIsolatedLayer {
                bounds_hint: bounds,
                ..
            } => *bounds = EVERYWHERE,
            _ => {}
        }
    }
    boxed
}

#[cfg(feature = "gpu")]
mod on_gpu {
    use super::*;
    use crate::ir::FigmaRounding;
    use crate::raster::gpu::replay::tests::Rig;
    use crate::raster::gpu::replay::{GpuReplayTarget, render_display_list_to_rgba_blocking};
    use crate::raster::gpu::slices::ForcedSlices;

    /// Output pixels at which slices meet, 512 texels from the corner.
    const CUT: usize = 256;

    /// What of the scene a frame shows.
    #[derive(Debug, Clone, Copy)]
    pub(super) struct Frame {
        size: [u32; 2],
        /// Where the origin of the scene lies.
        shift: [f32; 2],
    }

    impl Frame {
        /// The one of the CPU, which is smaller than a slice.
        pub(super) const SMALL: Self = Self {
            size: [200, 160],
            shift: [0.0; 2],
        };
        /// The slices of this one meet in the middle of the scene.
        pub(super) const CUT: Self = Self {
            size: [380, 336],
            shift: [180.0, 176.0],
        };

        /// Whether something is drawn without a gap across a cut in each direction.
        pub(super) fn has_ink_across_cuts(self, pixels: &[u8]) -> bool {
            let [width, height] = self.size.map(|side| side as usize);
            let pixels = pixels.as_chunks::<4>().0;
            let is_inked = |x: usize, y: usize| pixels[y * width + x][3] > 0;
            (0..height).any(|y| is_inked(CUT - 1, y) && is_inked(CUT, y))
                && (0..width).any(|x| is_inked(x, CUT - 1) && is_inked(x, CUT))
        }
    }

    /// The pixels and the number of slices that the frame is planned in.
    pub(super) fn draw(
        rig: &mut Rig,
        dl: &DisplayList,
        look: BlurLook,
        (frame, grid): (Frame, [u32; 2]),
    ) -> (Vec<u8>, usize) {
        rig.ctx.forced_slices = Some(ForcedSlices::Grid(grid));
        let [x, y] = frame.shift;
        let target = GpuReplayTarget {
            viewport_ts: Transform2D {
                m02: x,
                m12: y,
                ..Transform2D::identity()
            },
            eff_scale: 1.0,
            target_size: frame.size,
            background: None,
            rounding: FigmaRounding::DEFAULT,
            look,
        };
        let (slices, mut found) = (rig.slices_of(dl, &target), Vec::new());
        let drawn = render_display_list_to_rgba_blocking(rig.resources(), dl, target, &mut found);
        // Layer blurs in each other may need more slices than planned, but 1x has none.
        let fallback = (found.iter()).find(|found| found.code == "GpuSupersampleFallback");
        assert_eq!(fallback, None);
        (drawn.unwrap().0, slices)
    }
}

/// Fails with every scene that a box changes.
fn assert_boxes_change_nothing(
    test: &str,
    scenes: impl Iterator<Item = (String, DisplayList, BlurLook)>,
) {
    let mut wrong = Vec::new();
    #[cfg(feature = "gpu")]
    let mut rig = crate::raster::gpu::replay::tests::Rig::new(test);
    #[cfg(not(feature = "gpu"))]
    let _ = test;
    let mut drawn = 0;
    #[cfg(feature = "gpu")]
    let (mut count, mut across) = (0, 0);
    for (name, mut dl, look) in scenes {
        let boxed = strip_boxes(&mut dl);
        let whole = on_cpu(&dl, look, None);
        #[cfg(feature = "gpu")]
        let on_card = rig.as_mut().map(|rig| {
            let frames = [on_gpu::Frame::SMALL, on_gpu::Frame::CUT];
            frames.map(|frame| (frame, on_gpu::draw(rig, &dl, look, (frame, [1, 1]))))
        });
        dl.commands = boxed;
        drawn += usize::from(whole.iter().any(|&byte| byte != 0));
        if on_cpu(&dl, look, None) != whole {
            wrong.push(format!("{name}: CPU, whole frame"));
        }
        let bands = wrong_bands(&dl, look, &whole);
        if !bands.is_empty() {
            wrong.push(format!("{name}: CPU, rows {bands:?}"));
        }
        #[cfg(feature = "gpu")]
        if let Some((rig, [small, cut])) = rig.as_mut().zip(on_card) {
            count += 1;
            across += usize::from(cut.0.has_ink_across_cuts(&cut.1.0));
            for ((frame, (whole, _)), grid) in [(&small, [1, 1]), (&cut, [1, 1]), (&cut, [2, 2])] {
                let (pixels, slices) = on_gpu::draw(rig, &dl, look, (*frame, grid));
                assert_eq!(slices as u32, grid[0] * grid[1], "{name}: {frame:?}");
                if pixels != *whole {
                    wrong.push(format!("{name}: GPU, {frame:?}, grid {grid:?}"));
                }
            }
        }
    }
    assert!(drawn > 0, "nothing is drawn");
    #[cfg(feature = "gpu")]
    assert!(
        3 * across >= count,
        "{test}: {across} of {count} scenes lie across the cuts"
    );
    assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
}

fn isolated() -> PaintCmd {
    PaintCmd::PushIsolatedLayer {
        opacity: 0.5,
        blend_mode: BlendMode::Normal,
        layer_blur_radius: None,
        bg_blurs: Vec::new(),
        bounds_hint: None,
    }
}

fn rect_path(list: &mut DisplayListBuilder, [x0, y0, x1, y1]: [f32; 4]) -> PathId {
    let rect = Rect::from_ltrb(x0, y0, x1, y1).unwrap();
    list.push_tiny_skia_path(&PathBuilder::from_rect(rect))
        .unwrap()
}

/// One shadow of any source under a node that the bands may pass over.
fn random_shadow(random: &mut Random, list: &mut DisplayListBuilder) {
    let [w, h] = [0; 2].map(|_| random.between(6.0, 60.0));
    let degrees = [0.0, 45.0, random.between(0.0, 360.0)][random.below(3) as usize];
    let scale = [1.0, random.between(0.5, 2.0)][random.below(2) as usize];
    let place = SIZE.map(|side| random.between(0.0, side));
    let transform = turned(degrees, scale, place);
    let path = rect_path(list, [0.0, 0.0, w, h]);
    let mut spread = random.between(-4.0, 24.0);
    let radius = random.radius();
    let is_inner = random.chance(25);
    // A pattern scales the shape and the spread in its outline, but not the number beside it.
    let outset = if is_inner { -spread } else { spread }.max(-0.4 * w.min(h));
    let grown = [-outset, -outset, w + outset, h + outset];
    let source = match random.below(4) {
        0 => EffectSource::Path {
            path,
            fill_rule: RULE,
            transform,
        },
        1 if radius > 0.0 => EffectSource::RoundRect {
            path,
            rect: grown,
            radius: 0.0,
            is_circle: false,
            fill_rule: RULE,
            transform,
        },
        2 => {
            let other = turned(degrees + 20.0, scale, place.map(|v| v + 9.0));
            let children = [transform, other].map(|transform| BooleanExpr::Leaf {
                path,
                fill_rule: RULE,
                transform,
            });
            let expr = BooleanExpr::Combine {
                op: BooleanOp::Union,
                children: children.to_vec(),
            };
            EffectSource::Boolean(list.push_boolean(expr).unwrap())
        }
        _ => EffectSource::SpreadPath {
            path,
            spread_path: rect_path(list, grown),
            fill_rule: RULE,
            transform,
        },
    };
    // Like the recorder, which leaves the spread out of a blur without an outline for it.
    if radius > 0.0 && matches!(source, EffectSource::Path { .. } | EffectSource::Boolean(_)) {
        spread = 0.0;
    }
    let offset = [0; 2].map(|_| random.between(-20.0, 20.0));
    let blend_mode = if random.chance(70) {
        BlendMode::Normal
    } else {
        BlendMode::Multiply
    };
    let corners = [[0.0, 0.0], [w, 0.0], [w, h], [0.0, h]].map(|[x, y]| {
        [
            transform.m00 * x + transform.m01 * y + transform.m02,
            transform.m10 * x + transform.m11 * y + transform.m12,
        ]
    });
    let axis = |at: usize| corners.map(|corner| corner[at]);
    let least = |at: usize| axis(at).into_iter().fold(f32::INFINITY, f32::min);
    let most = |at: usize| axis(at).into_iter().fold(f32::NEG_INFINITY, f32::max);
    // The box of the second operand of a Boolean belongs to the node too.
    let own = if matches!(source, EffectSource::Boolean(_)) {
        None
    } else {
        Some([least(0), least(1), most(0), most(1)])
    };
    let begin = list.begin_subtree(own).unwrap();
    let cmd = if is_inner {
        PaintCmd::InnerShadow {
            source,
            color: INK,
            offset,
            radius,
            spread,
            blend_mode,
        }
    } else {
        PaintCmd::DropShadow {
            source,
            color: INK,
            offset,
            radius,
            spread,
            show_behind_node: random.chance(50),
            blend_mode,
            is_layered: false,
        }
    };
    list.push_cmd(cmd).unwrap();
    list.end_subtree(begin).unwrap();
}

fn list_of(build: impl FnOnce(&mut DisplayListBuilder)) -> DisplayList {
    let budget = RequestMemoryBudget::new(4 << 20);
    let mut list = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
    build(&mut list);
    list.finish()
}

#[test]
fn no_box_cuts_the_shadow_of_a_random_source() {
    const SCENES: u32 = 120;
    let mut random = Random(0x5EED_0B0C);
    let scenes = (0..SCENES).map(|index| {
        let dl = list_of(|list| {
            for _ in 0..1 + random.below(2) {
                list.push_cmd(isolated()).unwrap();
                random_shadow(&mut random, list);
                list.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
                random_shadow(&mut random, list);
            }
        });
        (format!("scene {index}"), dl, random.look())
    });
    assert_boxes_change_nothing("no_box_cuts_the_shadow_of_a_random_source", scenes);
}

/// A 60 x 60 square on its corner; its spread is an outline of its own, whose tips reach 1.41 times as far.
#[test]
fn no_box_cuts_the_tips_of_a_turned_spread() {
    let transform = turned(45.0, 1.0, [100.0, 35.0]);
    let dl = |layer: Option<PaintCmd>| {
        list_of(|list| {
            let path = rect_path(list, [0.0, 0.0, 60.0, 60.0]);
            let shadow = PaintCmd::DropShadow {
                source: EffectSource::SpreadPath {
                    path,
                    spread_path: rect_path(list, [-20.0, -20.0, 80.0, 80.0]),
                    fill_rule: RULE,
                    transform,
                },
                color: INK,
                offset: [0.0; 2],
                radius: 0.0,
                spread: 20.0,
                show_behind_node: true,
                blend_mode: BlendMode::Normal,
                is_layered: false,
            };
            let close = layer.is_some();
            for cmd in layer.into_iter().chain([shadow]) {
                list.push_cmd(cmd).unwrap();
            }
            if close {
                list.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
            }
        })
    };
    let scenes = [
        ("in a layer".to_owned(), dl(Some(isolated())), TENT),
        ("alone".to_owned(), dl(None), TENT),
    ];
    let test = "no_box_cuts_the_tips_of_a_turned_spread";
    assert_boxes_change_nothing(test, scenes.into_iter());
}

fn drop_shadow([offset_x, offset_y]: [f32; 2], radius: f32, spread: f32) -> Effect {
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: INK,
            offset_x,
            offset_y,
            radius,
            spread,
            show_shadow_behind_node: false,
        },
        color_token: None,
    }
}

fn faded(id: &str, xywh: [f32; 4], children: &[&str]) -> NodeRecord {
    NodeRecord {
        opacity: 0.5,
        blend_mode: BlendMode::PassThrough,
        ..node(id, NodeKind::Frame, xywh, children)
    }
}

#[test]
fn a_faded_frame_keeps_the_shadow_of_a_child_beyond_its_box() {
    let mut frame = faded("root", [40.0, 10.0, 60.0, 60.0], &["child"]);
    frame.effects = vec![drop_shadow([0.0, 20.0], 10.0, 0.0)];
    let mut child = node("child", NodeKind::Rectangle, [10.0, 50.0, 40.0, 50.0], &[]);
    child.fills = vec![red(0.8)];
    let test = "a_faded_frame_keeps_the_shadow_of_a_child";
    let scenes = [TENT, GAUSSIAN].map(|look| {
        let nodes = vec![frame.clone(), child.clone()];
        let dl = record_root(nodes, &ResolvedView::default(), "root");
        (format!("{look:?}"), dl, look)
    });
    assert_boxes_change_nothing(test, scenes.into_iter());
}

#[test]
fn a_faded_square_on_its_corner_keeps_the_tips_of_its_spread() {
    let frame = faded("root", [0.0, 0.0, 10.0, 10.0], &["square"]);
    let mut square = node("square", NodeKind::Rectangle, [0.0, 0.0, 60.0, 60.0], &[]);
    square.transform = turned(45.0, 1.0, [100.0, 35.0]);
    square.fills = vec![red(0.8)];
    square.effects = vec![drop_shadow([0.0, 0.0], 0.0, 20.0)];
    let dl = record_root(vec![frame, square], &ResolvedView::default(), "root");
    let test = "a_faded_square_on_its_corner_keeps_the_tips_of_its_spread";
    let scenes = [("square".to_owned(), dl, TENT)];
    assert_boxes_change_nothing(test, scenes.into_iter());
}

/// Adds a node with up to `depth` levels below it and returns its id.
fn random_node(random: &mut Random, depth: u32, nodes: &mut Vec<NodeRecord>) -> String {
    let id = format!("n{}", nodes.len());
    let at = nodes.len();
    nodes.push(NodeRecord::default());
    let kinds = [NodeKind::Rectangle, NodeKind::Ellipse, NodeKind::Frame];
    let kind = if depth > 0 {
        NodeKind::Frame
    } else {
        kinds[random.below(3) as usize]
    };
    let count = if depth > 0 { 1 + random.below(3) } else { 0 };
    let children: Vec<_> = (0..count)
        .map(|_| random_node(random, depth - 1, nodes))
        .collect();
    let children: Vec<_> = children.iter().map(String::as_str).collect();
    let xywh = [
        random.between(-10.0, 60.0),
        random.between(-10.0, 50.0),
        random.between(8.0, 70.0),
        random.between(8.0, 60.0),
    ];
    let mut made = node(&id, kind, xywh, &children);
    if random.chance(40) {
        let degrees = [45.0, random.between(0.0, 360.0)][random.below(2) as usize];
        made.transform = turned(degrees, 1.0, [xywh[0], xywh[1]]);
    }
    if random.chance(70) {
        made.fills = vec![red(random.between(0.2, 1.0))];
        made.fills[0].opacity = random.between(0.3, 1.2).min(1.0);
    }
    made.clips_content = random.chance(20);
    if random.chance(30) {
        made.corner_radii = CornerRadii::uniform(random.between(1.0, 12.0));
    }
    if random.chance(50) {
        made.blend_mode = BlendMode::PassThrough;
        made.opacity = random.between(0.3, 0.9);
    }
    if random.chance(60) {
        let offset = [0; 2].map(|_| random.between(-20.0, 20.0));
        let effect = drop_shadow(offset, random.radius(), random.between(-4.0, 20.0));
        made.effects.push(effect);
    }
    if random.chance(20) {
        let kind = EffectKind::BackgroundBlur {
            radius: random.between(2.0, 16.0),
        };
        made.effects.push(Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind,
            color_token: None,
        });
    }
    if random.chance(15) {
        let kind = EffectKind::LayerBlur {
            radius: random.between(2.0, 12.0),
        };
        made.effects.push(Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind,
            color_token: None,
        });
    }
    nodes[at] = made;
    id
}

#[test]
fn faded_turned_background_blur_stays_inside_backdrop_surface() {
    let mut ground = node("ground", NodeKind::Rectangle, [0.0, 0.0, 200.0, 160.0], &[]);
    ground.fills = vec![red(0.9)];
    let mut bar = node("bar", NodeKind::Rectangle, [40.0, 40.0, 24.0, 80.0], &[]);
    bar.fills = vec![red(0.15)];
    let mut glass = faded("glass", [0.0, 0.0, 50.0, 26.0], &[]);
    glass.transform = turned(35.0, 1.0, [58.0, 62.0]);
    glass.fills = vec![red(0.4)];
    glass.effects = vec![Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::BackgroundBlur { radius: 8.0 },
        color_token: None,
    }];
    let root = node(
        "root",
        NodeKind::Frame,
        [0.0, 0.0, 200.0, 160.0],
        &["ground", "bar", "glass"],
    );
    let scenes = [TENT, GAUSSIAN].map(|look| {
        let dl = record_root(
            vec![root.clone(), ground.clone(), bar.clone(), glass.clone()],
            &ResolvedView::default(),
            "root",
        );
        (format!("{look:?}"), dl, look)
    });
    assert_boxes_change_nothing(
        "faded_turned_background_blur_stays_inside_backdrop_surface",
        scenes.into_iter(),
    );

    #[cfg(feature = "gpu")]
    if let Some(mut rig) =
        crate::raster::gpu::replay::tests::Rig::new("faded_turned_background_blur_cpu_gpu_parity")
    {
        let dl = record_root(
            vec![root, ground, bar, glass],
            &ResolvedView::default(),
            "root",
        );
        let [w, h] = [200_u32, 160_u32];
        let (ss_w, ss_h) = (w * 2, h * 2);
        for look in [TENT, GAUSSIAN] {
            let mut out = Pixmap::new(w, h).unwrap();
            let mut backend =
                CpuTinySkiaBackend::new(&NoAssets, RequestMemoryBudget::new(64 << 20));
            backend.supersample = 2;
            backend.look = look;
            let whole_ts = Transform::from_scale(2.0, 2.0);
            let mut scratch = Pixmap::new(ss_w, ss_h).unwrap();
            let mut order =
                [(crate::raster::exact::PASS_COUNT - 1, 255_u8); crate::raster::exact::PASS_COUNT];
            for (at, step) in crate::raster::exact::PASS_BLEND_STEPS.iter().enumerate() {
                order[at + 1] = (step.pass, step.weight);
            }
            for (pass, weight) in order {
                crate::raster::paint::fill_background(&mut scratch, None);
                let params = CpuReplayParams {
                    viewport_ts: whole_ts,
                    eff_scale: 2.0,
                    passes: Passes::One(pass),
                    band_cull_active: false,
                    band_cull_pad_px: 0.0,
                };
                backend
                    .replay_band_into_pixmap(&dl, &mut scratch, params, 0..ss_h, &mut Vec::new())
                    .unwrap();
                crate::raster::supersample::downsample_2x_band_into_canvas(
                    &scratch,
                    &mut out,
                    [0, 0, h],
                    crate::ir::FigmaRounding::DEFAULT,
                    weight,
                );
            }
            let mut cpu_rgba = out.data().to_vec();
            crate::raster::exact::unpremultiply_pixels(
                &mut cpu_rgba,
                crate::ir::FigmaRounding::DEFAULT,
            );
            let (gpu_rgba, _) = on_gpu::draw(&mut rig, &dl, look, (on_gpu::Frame::SMALL, [1, 1]));
            assert_eq!(gpu_rgba, cpu_rgba, "{look:?}: CPU and GPU must match");
        }
    }
}

#[test]
fn no_box_of_a_random_document_cuts_what_it_draws() {
    const SCENES: u32 = 120;
    let mut random = Random(0x0DD_5EED);
    let scenes = (0..SCENES).map(|index| {
        let mut nodes = Vec::new();
        let root = random_node(&mut random, 2, &mut nodes);
        let dl = record_root(nodes, &ResolvedView::default(), &root);
        (format!("scene {index}"), dl, random.look())
    });
    assert_boxes_change_nothing("no_box_of_a_random_document_cuts_what_it_draws", scenes);
}
