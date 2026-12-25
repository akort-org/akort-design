//! Clips, masks, Booleans, shadows and blurs, plus the GPU work cap that bounds clips and blurs.

use akort_design::error::DesignError;
use akort_design::ir::{
    BlendMode, BooleanOp, ColorRgba, CornerRadii, Effect, EffectKind, GradientStop, MaskKind,
    NodeId, NodeKind, NodeRecord, PageMeta, PaintKind, Stroke, StrokeAlign, Transform2D,
};
use akort_design::raster::display_list::{
    DisplayList, DisplayListBuilder, EffectSource, PaintCmd, PathData, PathFillRule, PathId,
    ResolvedPaint,
};
use akort_design::raster::exact::{FigmaRounding, masked, unpremultiply};
use akort_design::raster::gpu::flatten::{
    FlattenedPath, FrameFlattenTracker, WindingRoute, flatten_path,
};
use akort_design::raster::gpu::replay_state::{FrameArea, clip_sync_cost, fan_cost};
use akort_design::raster::gpu::{MAX_GPU_TEXEL_OPS, NATIVE_VRAM_BUDGET_BYTES};
use akort_design::raster::{RenderBackend, RequestMemoryBudget};
use tiny_skia::{Path, PathBuilder, Rect};

use crate::{
    Scene, assert_parity, effect, filled, has_diag, node, pixel_at, render_list,
    require_gpu_or_skip, solid,
};

use PathFillRule::{EvenOdd, NonZero};

const WHITE: [f32; 4] = [1.0; 4];
const BACKENDS: [RenderBackend; 2] = [RenderBackend::Cpu, RenderBackend::Gpu];
const MASK_KINDS: [MaskKind; 3] = [MaskKind::Vector, MaskKind::Alpha, MaskKind::Luminance];
const BOOLEAN_OPS: [BooleanOp; 4] = [
    BooleanOp::Union,
    BooleanOp::Subtract,
    BooleanOp::Intersect,
    BooleanOp::Exclude,
];
const ALIGNS: [StrokeAlign; 3] = [
    StrokeAlign::Inside,
    StrokeAlign::Center,
    StrokeAlign::Outside,
];

/// Large target of the work cap tests, which never render it on the CPU.
const CANVAS: [u32; 2] = [2560, 1600];
const NESTED_CLIPS: usize = 512;

fn unit(bytes: [u8; 4]) -> [f32; 4] {
    bytes.map(|byte| f32::from(byte) / 255.0)
}

fn color([r, g, b, a]: [f32; 4]) -> ColorRgba {
    ColorRgba::new(r, g, b, a)
}

fn rect_path(rects: &[[f32; 4]]) -> Path {
    let mut path = PathBuilder::new();
    for &[x, y, w, h] in rects {
        path.push_rect(Rect::from_xywh(x, y, w, h).unwrap());
    }
    path.finish().unwrap()
}

/// `commands` refer to `paths` by index.
fn list(paths: &[Path], commands: Vec<PaintCmd>) -> DisplayList {
    let budget = RequestMemoryBudget::default();
    let mut builder = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
    for path in paths {
        builder.push_tiny_skia_path(path).unwrap();
    }
    for command in commands {
        builder.push_cmd(command).unwrap();
    }
    builder.finish()
}

fn fill(path: u32, rgba: [f32; 4]) -> PaintCmd {
    PaintCmd::FillPath {
        path: PathId(path),
        fill_rule: NonZero,
        transform: Transform2D::identity(),
        node_size: [1.0; 2],
        paint: ResolvedPaint::Solid(color(rgba)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    }
}

fn clip(path: u32, fill_rule: PathFillRule, inverted: bool) -> PaintCmd {
    PaintCmd::PushClip {
        path: PathId(path),
        fill_rule,
        transform: Transform2D::identity(),
        inverted,
    }
}

fn flatten(path: &Path, rule: PathFillRule, size: [u32; 2]) -> FlattenedPath {
    let (budget, mut frame) = (
        RequestMemoryBudget::default(),
        FrameFlattenTracker::default(),
    );
    let (path, ts) = (PathData::from_tiny_skia_path(path), Transform2D::identity());
    flatten_path(&path, rule, &ts.into(), size, &budget, &mut frame).unwrap()
}

fn drop_shadow(rgba: [f32; 4], offset: [f32; 2], radius: f32, spread: f32, behind: bool) -> Effect {
    effect(EffectKind::DropShadow {
        color: color(rgba),
        offset_x: offset[0],
        offset_y: offset[1],
        radius,
        spread,
        show_shadow_behind_node: behind,
    })
}

fn inner_shadow(rgba: [f32; 4], offset: [f32; 2], radius: f32, spread: f32) -> Effect {
    effect(EffectKind::InnerShadow {
        color: color(rgba),
        offset_x: offset[0],
        offset_y: offset[1],
        radius,
        spread,
    })
}

fn stroke(align: StrokeAlign, rgba: [f32; 4]) -> Stroke {
    Stroke {
        paint: solid(rgba),
        weight: 3.0,
        align,
        ..Stroke::default()
    }
}

fn parent(mut record: NodeRecord, children: &[NodeRecord]) -> NodeRecord {
    record.children = children.iter().map(|child| child.id.clone()).collect();
    record
}

fn rect(id: &str, xywh: [f32; 4], rgba: [f32; 4]) -> NodeRecord {
    filled(id, NodeKind::Rectangle, xywh, rgba)
}

/// Opaque whole-pixel stripes, so that blurs of the backdrop change something.
fn stripes(height: f32) -> Vec<NodeRecord> {
    vec![
        rect("stripe-a", [0.0, 0.0, 26.0, height], [0.9, 0.1, 0.1, 1.0]),
        rect("stripe-b", [26.0, 0.0, 10.0, height], [0.1, 0.8, 0.2, 1.0]),
    ]
}

fn clip_frame(id: &str, xywh: [f32; 4], radius: f32, children: &[NodeRecord]) -> NodeRecord {
    let mut frame = parent(node(id, NodeKind::Frame, xywh), children);
    frame.corner_radii = CornerRadii::uniform(radius);
    frame.clips_content = true;
    frame
}

/// No two curved edges share a pixel, where the CPU multiplies coverages that the GPU intersects.
#[test]
fn rounded_nested_clips_and_aligned_strokes_match_the_cpu() {
    let test = "rounded_nested_clips_and_aligned_strokes_match_the_cpu";
    if !require_gpu_or_skip(test) {
        return;
    }
    // A pass-through frame nests its clips in one surface, a normal one opens a layer for each.
    for blend_mode in [BlendMode::Normal, BlendMode::PassThrough] {
        let render = |name: String, children: Vec<NodeRecord>, grandchildren: Vec<NodeRecord>| {
            let mut outer = clip_frame("outer", [6.0, 5.0, 60.0, 48.0], 12.0, &children);
            outer.blend_mode = blend_mode;
            let scene = Scene::board(72.0, 60.0, vec![outer])
                .with_nodes(children)
                .with_nodes(grandchildren);
            assert_parity(&format!("{name}, {blend_mode:?}"), &scene);
        };

        let inside = vec![
            rect("inner-field", [0.0, 0.0, 60.0, 20.0], [0.1, 0.3, 0.8, 1.0]),
            rect("inner-bar", [20.0, 4.0, 14.0, 9.0], [0.95, 0.9, 0.2, 0.7]),
        ];
        let mut inner = clip_frame("inner", [14.0, 14.0, 60.0, 20.0], 8.0, &inside);
        inner.blend_mode = blend_mode;
        let field = rect("field", [0.0, 0.0, 60.0, 48.0], [0.85, 0.3, 0.2, 1.0]);
        render(
            "nested rounded clips".to_owned(),
            vec![field, inner],
            inside,
        );

        for align in ALIGNS {
            // Without a fill, whose edge would blend with the stroke's in the same pixels.
            let mut ring = node("ring", NodeKind::Rectangle, [-14.0, 12.0, 40.0, 24.0]);
            ring.corner_radii = CornerRadii::uniform(10.0);
            ring.strokes = vec![stroke(align, [0.1, 0.4, 0.3, 1.0])];
            render(
                format!("{align:?} stroke in a clip"),
                vec![ring],
                Vec::new(),
            );
        }
    }
}

#[test]
fn clips_keep_exactly_the_pixels_of_their_fill_rule() {
    use WindingRoute::{HighWindingR16Float, HighWindingRg16FloatChunked, Stencil8};

    const SIZE: [u32; 2] = [40, 24];
    const LEFT: [f32; 4] = [0.0, 0.0, 30.0, 24.0];
    const OUTER: [f32; 4] = [4.0, 4.0, 32.0, 16.0];
    const INNER: [f32; 4] = [10.0, 8.0, 12.0, 6.0];
    const COLOR: [u8; 4] = [230, 90, 25, 255];
    if !require_gpu_or_skip("clips_keep_exactly_the_pixels_of_their_fill_rule") {
        return;
    }
    let inside = |[x, y, w, h]: [f32; 4], (px, py): (u32, u32)| {
        let (cx, cy) = (px as f32 + 0.5, py as f32 + 0.5);
        cx > x && cx < x + w && cy > y && cy < y + h
    };
    // 256 and 1280 windings are 0 modulo 256, so an 8-bit stencil would lose them.
    let cases = [
        (vec![OUTER, INNER], NonZero, Stencil8),
        (vec![OUTER, INNER], EvenOdd, Stencil8),
        (vec![INNER; 256], EvenOdd, Stencil8),
        (vec![INNER; 256], NonZero, HighWindingR16Float),
        (vec![INNER; 1280], NonZero, HighWindingRg16FloatChunked),
    ];
    for (rects, rule, route) in cases {
        let shape = rect_path(&rects);
        assert_eq!(flatten(&shape, rule, SIZE).route, route);
        let paths = [shape, rect_path(&[[0.0, 0.0, 40.0, 24.0], LEFT])];
        for inverted in [false, true] {
            let commands = vec![
                // Keeps `LEFT`, the only part that the path covers an even number of times.
                clip(1, EvenOdd, true),
                clip(0, rule, inverted),
                fill(1, unit(COLOR)),
                PaintCmd::PopClip,
                PaintCmd::PopClip,
            ];
            let dl = list(&paths, commands);
            // Supersampled and plain.
            for eff_scale in [1.0, 4.0] {
                let name = format!(
                    "{} rects, {rule:?}, inverted {inverted}, scale {eff_scale}",
                    rects.len()
                );
                let (image, _) = render_list(&dl, SIZE, eff_scale).unwrap();
                for at in (0..SIZE[1]).flat_map(|y| (0..SIZE[0]).map(move |x| (x, y))) {
                    let windings = rects.iter().filter(|rect| inside(**rect, at)).count();
                    let covered = match rule {
                        NonZero => windings > 0,
                        EvenOdd => windings % 2 == 1,
                    };
                    let painted = inside(LEFT, at) && covered != inverted;
                    let expected = if painted { COLOR } else { [0; 4] };
                    assert_eq!(pixel_at(&image, at.0, at.1), expected, "{name} at {at:?}");
                }
            }
        }
    }
}

/// Whole-pixel shape: its outline, its rule, and the rectangles whose windings it adds up.
struct PixelShape {
    outline: Path,
    rule: PathFillRule,
    rects: Vec<[u32; 4]>,
}

impl PixelShape {
    /// A rectangle, a rectangle with an even-odd hole, or a concave corner in a single contour.
    fn random(random: &mut impl FnMut(u32) -> u32, [width, height]: [u32; 2]) -> Self {
        let (w, h) = (4 + random(width - 4), 4 + random(height - 4));
        let (x, y) = (random(width - w + 1), random(height - h + 1));
        let (arm, bar) = (1 + random(w - 1), 1 + random(h - 1));
        let (rule, rects) = match random(4) {
            0 => (EvenOdd, vec![[x, y, w, h], [x + 1, y + 1, w - 2, h - 2]]),
            1 => (NonZero, vec![[x, y, w, bar], [x, y + bar, arm, h - bar]]),
            _ => (NonZero, vec![[x, y, w, h]]),
        };
        let outline = if let (NonZero, 2) = (rule, rects.len()) {
            let corner = [
                [x + w, y],
                [x + w, y + bar],
                [x + arm, y + bar],
                [x + arm, y + h],
                [x, y + h],
            ];
            let mut path = PathBuilder::new();
            path.move_to(x as f32, y as f32);
            for [x, y] in corner {
                path.line_to(x as f32, y as f32);
            }
            path.close();
            path.finish().unwrap()
        } else {
            let rects: Vec<_> = rects.iter().map(|r| r.map(|v| v as f32)).collect();
            rect_path(&rects)
        };
        Self {
            outline,
            rule,
            rects,
        }
    }

    fn covers(&self, (px, py): (u32, u32)) -> bool {
        let holds =
            |&&[x, y, w, h]: &&[u32; 4]| (x..x + w).contains(&px) && (y..y + h).contains(&py);
        let windings = self.rects.iter().filter(holds).count();
        match self.rule {
            NonZero => windings > 0,
            EvenOdd => windings % 2 == 1,
        }
    }
}

/// Each pixel shows the last fill that covers it and that every clip open at the time lets through.
#[test]
fn random_clip_stacks_show_exactly_the_pixels_every_clip_accepts() {
    const SIZE: [u32; 2] = [48, 32];
    const LISTS: u64 = 40;
    if !require_gpu_or_skip("random_clip_stacks_show_exactly_the_pixels") {
        return;
    }
    for seed in 0..LISTS {
        let mut state = seed;
        let mut random = |below: u32| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((state >> 33) % u64::from(below)) as u32
        };
        let (mut shapes, mut commands) = (Vec::new(), Vec::new());
        let mut open: Vec<(usize, bool)> = Vec::new();
        let mut expected = vec![[0_u8; 4]; (SIZE[0] * SIZE[1]) as usize];
        for _ in 0..60 {
            let action = random(10);
            if action < 3 && !open.is_empty() {
                open.pop();
                commands.push(PaintCmd::PopClip);
                continue;
            }
            let shape = PixelShape::random(&mut random, SIZE);
            let index = shapes.len() as u32;
            if action < 6 && open.len() < 5 {
                let inverted = random(3) == 0;
                open.push((shapes.len(), inverted));
                commands.push(clip(index, shape.rule, inverted));
                shapes.push(shape);
                continue;
            }
            let rgba = [random(256), random(256), random(256), 255].map(|v| v as u8);
            let mut paint = fill(index, unit(rgba));
            if let PaintCmd::FillPath { fill_rule, .. } = &mut paint {
                *fill_rule = shape.rule;
            }
            commands.push(paint);
            shapes.push(shape);
            for (at, pixel) in (0..).zip(&mut expected) {
                let at = (at % SIZE[0], at / SIZE[0]);
                let accepts = |&(clip, inverted): &(usize, bool)| {
                    let clip: &PixelShape = &shapes[clip];
                    clip.covers(at) != inverted
                };
                if shapes[index as usize].covers(at) && open.iter().all(accepts) {
                    *pixel = rgba;
                }
            }
        }
        commands.extend(open.iter().map(|_| PaintCmd::PopClip));
        let outlines: Vec<_> = shapes.iter().map(|shape| shape.outline.clone()).collect();
        let dl = list(&outlines, commands);
        // Supersampled and plain.
        for eff_scale in [1.0, 4.0] {
            let (image, _) = render_list(&dl, SIZE, eff_scale).unwrap();
            let wrong = (0..)
                .zip(&expected)
                .find(|&(at, pixel)| pixel_at(&image, at % SIZE[0], at / SIZE[0]) != *pixel);
            assert_eq!(wrong, None, "seed {seed}, scale {eff_scale}");
        }
    }
}

/// Corner-to-corner sliver, one pixel wide at its far end, whose bounding box is the whole canvas.
fn skinny_triangle() -> Path {
    let mut path = PathBuilder::new();
    path.move_to(0.0, 0.0);
    path.line_to(2560.0, 1600.0);
    path.line_to(2559.0, 1600.0);
    path.close();
    path.finish().unwrap()
}

fn rounded_rect([w, h]: [f32; 2], radius: f32) -> Path {
    let handle = radius * (1.0 - 0.552_284_8);
    let mut path = PathBuilder::new();
    path.move_to(radius, 0.0);
    path.line_to(w - radius, 0.0);
    path.cubic_to(w - handle, 0.0, w, handle, w, radius);
    path.line_to(w, h - radius);
    path.cubic_to(w, h - handle, w - handle, h, w - radius, h);
    path.line_to(radius, h);
    path.cubic_to(handle, h, 0.0, h - handle, 0.0, h - radius);
    path.line_to(0.0, radius);
    path.cubic_to(0.0, handle, handle, 0.0, radius, 0.0);
    path.close();
    path.finish().unwrap()
}

/// Needs no GPU.
#[test]
fn clip_work_follows_the_fan_area_and_many_clips_exceed_the_cap() {
    let [width, height] = CANVAS.map(u64::from);
    let area = width * height;
    // Also the cost of either cover quad, because both shapes span the canvas.
    let fullscreen = 4 * area;

    let triangle = flatten(&skinny_triangle(), NonZero, CANVAS);
    assert_eq!(triangle.cover_bbox, [0.0, 0.0, 2560.0, 1600.0]);
    let fan = triangle.estimated_msaa_sample_ops - fullscreen;
    // 4 samples of area 800, perimeter 6037.9 rounded up, and 4 pixels of slack.
    assert_eq!(fan, 4 * (800 + 6038 + 4));
    assert!(100 * fan < fullscreen);

    let rounded = flatten(
        &rounded_rect(CANVAS.map(|side| side as f32), 32.0),
        NonZero,
        CANVAS,
    );
    assert_eq!(rounded.cover_bbox, [0.0, 0.0, 2560.0, 1600.0]);
    let fan = rounded.estimated_msaa_sample_ops - fullscreen;
    // The triangles partition the outline, and none is longer around than the canvas; 6 is rounding and slack.
    let around = rounded.fan_triangles() as u64 * (2 * (width + height) + 6);
    let bounds = 4 * (area - 4 * 32 * 32)..=4 * (area + around);
    assert!(bounds.contains(&fan), "{fan} is outside {bounds:?}");
    assert!(fan < 2 * fullscreen, "{fan}");

    for flat in [&triangle, &rounded] {
        let full = [FrameArea::full(CANVAS)];
        let cost = |rebuild: bool, clips| {
            let clears = if rebuild { &full[..] } else { &[] };
            let clips = std::iter::repeat_n((flat, &full[..]), clips);
            clip_sync_cost(clears, clips, CANVAS).texels
        };
        let per_clip = fullscreen + fan_cost(flat, CANVAS).texels;
        assert_eq!(cost(false, 1), per_clip);
        assert_eq!(cost(true, 1), per_clip + fullscreen);

        let fitting = (MAX_GPU_TEXEL_OPS / per_clip) as usize;
        assert!((30..NESTED_CLIPS).contains(&fitting), "{fitting}");
        assert!(cost(false, fitting) <= MAX_GPU_TEXEL_OPS);
        assert!(cost(false, fitting + 1) > MAX_GPU_TEXEL_OPS);
        assert!(cost(false, NESTED_CLIPS) > MAX_GPU_TEXEL_OPS);
    }
}

#[test]
fn nested_clips_over_the_cap_fail_and_leave_the_runtime_usable() {
    if !require_gpu_or_skip("nested_clips_over_the_cap_fail_and_leave_the_runtime_usable") {
        return;
    }
    let [width, height] = CANVAS.map(|side| side as f32);
    let nested = |path: Path, clips: usize| {
        let mut commands = vec![clip(0, NonZero, false); clips];
        commands.push(fill(1, WHITE));
        commands.extend(vec![PaintCmd::PopClip; clips]);
        list(&[path, rect_path(&[[0.0, 0.0, width, height]])], commands)
    };
    let rounded = || rounded_rect([width, height], 32.0);
    let page = Rect::from_xywh(0.0, 0.0, width, height).unwrap();
    for (name, path) in [
        ("skinny triangle", skinny_triangle()),
        ("ellipse", PathBuilder::from_oval(page).unwrap()),
    ] {
        // Too many even for the one texel per pixel that the last attempt has.
        let rendered = render_list(&nested(path, NESTED_CLIPS), CANVAS, 4.0);
        let Err(DesignError::LimitExceeded { limit, actual, max }) = rendered else {
            panic!("{name}: {NESTED_CLIPS} clips did not hit a limit");
        };
        assert_eq!(
            (limit, max),
            ("MAX_GPU_TEXEL_OPS", MAX_GPU_TEXEL_OPS),
            "{name}"
        );
        assert!(actual > max, "{name}: {actual}");

        // Rounded rects are marked only next to their corners, so any number of them stays cheap.
        let (image, _) = render_list(&nested(rounded(), NESTED_CLIPS), CANVAS, 4.0).unwrap();
        assert_eq!(pixel_at(&image, 1280, 800), [255; 4], "after {name}");
        for (x, y) in [(0, 0), (2559, 0), (0, 1599), (2559, 1599)] {
            assert_eq!(pixel_at(&image, x, y), [0; 4], "after {name} at ({x},{y})");
        }
    }
}

fn as_mask(mut record: NodeRecord, kind: MaskKind) -> NodeRecord {
    (record.is_mask, record.mask_kind) = (true, Some(kind));
    record
}

#[test]
fn masks_of_every_kind_match_the_cpu() {
    if !require_gpu_or_skip("masks_of_every_kind_match_the_cpu") {
        return;
    }
    let board = |mask: NodeRecord| {
        let mut nodes = stripes(48.0);
        nodes.extend([
            mask,
            rect("content", [0.0, 0.0, 56.0, 48.0], [0.2, 0.3, 0.9, 1.0]),
            rect("overlay", [16.0, 10.0, 20.0, 20.0], [1.0, 0.9, 0.3, 0.6]),
        ]);
        Scene::board(56.0, 48.0, nodes)
    };
    for kind in MASK_KINDS {
        let ellipse = filled(
            "mask",
            NodeKind::Ellipse,
            [8.0, 6.0, 40.0, 36.0],
            [0.9, 0.6, 0.2, 0.8],
        );
        let scene = board(as_mask(ellipse, kind));
        assert_parity(&format!("{kind:?} ellipse mask"), &scene);

        let parts = vec![
            rect("part-a", [0.0, 0.0, 18.0, 30.0], [0.2, 0.5, 0.9, 1.0]),
            rect("part-b", [12.0, 6.0, 24.0, 18.0], [1.0, 1.0, 1.0, 0.5]),
        ];
        let group = parent(
            node("mask", NodeKind::Frame, [10.0, 8.0, 36.0, 30.0]),
            &parts,
        );
        let scene = board(as_mask(group, kind)).with_nodes(parts);
        assert_parity(&format!("{kind:?} group mask"), &scene);
    }
}

#[test]
fn luminance_masks_store_the_product_with_the_alpha() {
    const CONTENT: [u8; 4] = [255, 128, 40, 255];
    if !require_gpu_or_skip("luminance_masks_store_the_product_with_the_alpha") {
        return;
    }
    // Premultiplied mask pixels and what Figma leaves of them: texels of the photo in its cell `ma-luminance-image`,
    // then the cells `ml-colour`, `ml-99`, `ml-small` and `ma-luminance-grad`.
    for (mask, coverage) in [
        ([117_u8, 66, 63, 178], 59),
        ([117, 70, 69, 196], 67),
        ([111, 59, 58, 165], 51),
        ([105, 139, 88, 248], 121),
        ([94, 127, 84, 239], 106),
        ([211, 26, 126, 255], 125),
        ([127, 127, 127, 252], 126),
        ([128, 128, 128, 255], 128),
        ([1, 1, 1, 132], 0),
    ] {
        let expected = unpremultiply(masked(CONTENT, coverage), FigmaRounding::Export);

        let [r, g, b, a] = mask.map(f32::from);
        let straight = [r / a, g / a, b / a, a / 255.0];
        let full = [0.0, 0.0, 16.0, 16.0];
        let mut source = as_mask(rect("mask", full, straight), MaskKind::Luminance);
        // An opaque square rect would cut without its luminance.
        source.kind = NodeKind::Ellipse;
        let content = rect("content", full, unit(CONTENT));
        let mut scene = Scene::board(16.0, 16.0, vec![source, content]);
        scene.background = None;

        for backend in BACKENDS {
            let out = scene.render(backend);
            assert_eq!(
                pixel_at(&out.image, 8, 8),
                expected,
                "{mask:?} on {backend}"
            );
        }
    }
}

fn boolean_scene(
    op: BooleanOp,
    kind: NodeKind,
    operands: &[[f32; 4]],
    rgba: [f32; 4],
    (effects, strokes): (&[Effect], &[Stroke]),
) -> Scene {
    let operands: Vec<NodeRecord> = operands
        .iter()
        .enumerate()
        .map(|(index, xywh)| node(&format!("operand-{index}"), kind, *xywh))
        .collect();
    let boolean = filled(
        "boolean",
        NodeKind::BooleanOperation,
        [8.0, 8.0, 44.0, 36.0],
        rgba,
    );
    let mut boolean = parent(boolean, &operands);
    boolean.boolean_op = Some(op);
    boolean.effects = effects.to_vec();
    boolean.strokes = strokes.to_vec();
    Scene::board(64.0, 56.0, vec![boolean]).with_nodes(operands)
}

#[test]
fn whole_pixel_booleans_match_the_cpu() {
    const OPERANDS: [[f32; 4]; 3] = [
        [0.0, 4.0, 28.0, 20.0],
        [12.0, 10.0, 30.0, 16.0],
        [18.0, 0.0, 8.0, 36.0],
    ];
    const INK: [f32; 4] = [0.1, 0.2, 0.7, 0.5];
    if !require_gpu_or_skip("whole_pixel_booleans_match_the_cpu") {
        return;
    }
    let mut looks = vec![
        ("fill".to_owned(), Vec::new(), Vec::new()),
        (
            "drop shadow".to_owned(),
            vec![drop_shadow(INK, [4.0, -3.0], 6.0, 2.0, false)],
            Vec::new(),
        ),
        (
            "inner shadow".to_owned(),
            vec![inner_shadow(INK, [-2.0, 3.0], 6.0, 1.0)],
            Vec::new(),
        ),
    ];
    for align in ALIGNS {
        let name = format!("{align:?} stroke");
        looks.push((name, Vec::new(), vec![stroke(align, INK)]));
    }
    for op in BOOLEAN_OPS {
        for (look, effects, strokes) in &looks {
            let rgba = [0.95, 0.4, 0.15, 1.0];
            let look_of = (effects.as_slice(), strokes.as_slice());
            let scene = boolean_scene(op, NodeKind::Rectangle, &OPERANDS, rgba, look_of);
            assert_parity(&format!("{op:?} of rects, {look}"), &scene);
        }
    }
}

#[test]
fn shadows_of_booleans_move_by_parts_of_a_texel() {
    const OPERANDS: [[f32; 4]; 2] = [[0.0, 4.0, 28.0, 20.0], [12.0, 10.0, 30.0, 16.0]];
    const SHADE: [f32; 4] = [0.1, 0.2, 0.7, 0.5];
    if !require_gpu_or_skip("shadows_of_booleans_move_by_parts_of_a_texel") {
        return;
    }
    let offset = [3.1, -2.3];
    for radius in [0.0, 4.0, 6.0] {
        for effect in [
            drop_shadow(SHADE, offset, radius, 0.0, false),
            drop_shadow(SHADE, offset, radius, 0.0, true),
            inner_shadow(SHADE, offset, radius, 0.0),
        ] {
            for op in [BooleanOp::Union, BooleanOp::Subtract] {
                let look: (&[Effect], &[Stroke]) = (std::slice::from_ref(&effect), &[]);
                let rgba = [0.95, 0.4, 0.15, 0.8];
                let scene = boolean_scene(op, NodeKind::Rectangle, &OPERANDS, rgba, look);
                assert_parity(&format!("{op:?}, {:?}", effect.kind), &scene);
            }
        }
    }
}

#[test]
fn ellipse_booleans_match_the_cpu() {
    const OPERANDS: [[f32; 4]; 2] = [[0.0, 2.0, 30.0, 30.0], [14.0, 6.0, 30.0, 24.0]];
    if !require_gpu_or_skip("ellipse_booleans_match_the_cpu") {
        return;
    }
    // Where two edges cross both coverage errors add up, so no channel is further than 0.35 from white.
    let rgba = [0.95, 0.65, 0.7, 1.0];
    // Spread and strokes take the extreme of a neighbourhood of coverages, which has no such bound.
    let shadows = [
        drop_shadow([0.65, 0.7, 0.95, 0.5], [3.0, 2.0], 6.0, 0.0, true),
        inner_shadow([0.7, 0.65, 0.9, 0.5], [2.0, 3.0], 6.0, 0.0),
    ];
    for op in BOOLEAN_OPS {
        for (look, effects) in [("fill", &shadows[..0]), ("shadows", &shadows[..])] {
            let scene = boolean_scene(op, NodeKind::Ellipse, &OPERANDS, rgba, (effects, &[]));
            assert_parity(&format!("{op:?} of ellipses, {look}"), &scene);
        }
    }
}

#[test]
fn shadows_match_the_cpu() {
    const SHADE: [f32; 4] = [0.1, 0.1, 0.5, 0.6];
    if !require_gpu_or_skip("shadows_match_the_cpu") {
        return;
    }
    let shadowed = |name: String, shadow: Effect| {
        // Translucent, so that a shadow behind the node shows through.
        let mut card = rect("card", [20.0, 18.0, 32.0, 28.0], [0.9, 0.4, 0.2, 0.6]);
        card.effects = vec![shadow];
        let scene = Scene::board(72.0, 64.0, vec![card]);
        assert_parity(&name, &scene)
    };
    for (offset, radius, spread) in [
        ([5.0, 4.0], 0.0, 3.0),
        ([-4.0, 3.0], 0.0, -2.0),
        ([-4.0, 3.0], 6.0, 2.0),
        ([3.0, -2.0], 6.0, -2.0),
        ([0.0, 0.0], 8.0, 0.0),
    ] {
        let name = format!("offset {offset:?}, radius {radius}, spread {spread}");
        let [hidden, shown] = [false, true].map(|behind| {
            let shadow = drop_shadow(SHADE, offset, radius, spread, behind);
            let (gpu, _) = shadowed(format!("drop shadow, {name}, behind {behind}"), shadow);
            pixel_at(&gpu.image, 36, 32)
        });
        assert_ne!(hidden, shown, "{name}: the knockout has no effect");
        let shadow = inner_shadow(SHADE, offset, radius, spread);
        shadowed(format!("inner shadow, {name}"), shadow);
    }
}

#[test]
fn background_and_layer_blurs_match_the_cpu() {
    if !require_gpu_or_skip("background_and_layer_blurs_match_the_cpu") {
        return;
    }
    for (blend_mode, opacity) in [
        (BlendMode::Normal, 1.0),
        (BlendMode::Normal, 0.5),
        (BlendMode::PassThrough, 1.0),
        (BlendMode::PassThrough, 0.6),
        (BlendMode::Multiply, 0.8),
    ] {
        let render = |name: &str, kind: EffectKind, rgba: [f32; 4]| {
            let parts = vec![rect("part", [10.0, 6.0, 18.0, 12.0], [0.2, 0.3, 0.9, 1.0])];
            let blurred = filled("blurred", NodeKind::Frame, [16.0, 14.0, 28.0, 24.0], rgba);
            let mut blurred = parent(blurred, &parts);
            (blurred.blend_mode, blurred.opacity) = (blend_mode, opacity);
            blurred.effects = vec![effect(kind)];
            let mut nodes = stripes(52.0);
            nodes.push(blurred);
            let scene = Scene::board(60.0, 52.0, nodes).with_nodes(parts);
            let name = format!("{name} blur, {blend_mode:?} at {opacity}");
            assert_parity(&name, &scene);
        };
        let radius = 6.0;
        let glass = [1.0, 1.0, 1.0, 0.2];
        render("background", EffectKind::BackgroundBlur { radius }, glass);
        render("layer", EffectKind::LayerBlur { radius }, [1.0; 4]);
    }
}

#[test]
fn an_exported_glass_sees_its_page_and_sections_on_both_backends() {
    if !require_gpu_or_skip("an_exported_glass_sees_its_page_and_sections") {
        return;
    }
    let turn = Transform2D {
        m00: 0.8,
        m01: -0.6,
        m02: 20.0,
        m10: 0.6,
        m11: 0.8,
        m12: -10.0,
    };
    let ramp = PaintKind::GradientLinear {
        stops: [(0.0, [0.9, 0.2, 0.1, 1.0]), (1.0, [0.1, 0.3, 0.9, 1.0])]
            .map(|(position, rgba)| GradientStop {
                position,
                color: color(rgba),
                token_ref: None,
            })
            .into(),
        transform: Transform2D::identity(),
        interpolation: Default::default(),
    };
    let page = Some(ColorRgba::new(0.9, 0.8, 0.7, 1.0));
    let veil = Some(ColorRgba::new(0.9, 0.8, 0.7, 0.5));
    for (name, page, transform, paint, clips) in [
        ("solid", page, None, None, false),
        ("clipping", page, None, None, true),
        ("turned", page, Some(turn), None, false),
        ("gradient", page, None, Some(ramp.clone()), false),
        ("bare page", None, None, None, false),
        ("translucent page", veil, None, None, false),
        (
            "gradient, faded in a square clip",
            page,
            None,
            Some(ramp),
            false,
        ),
    ] {
        let is_faded = name.contains("faded");
        let mut pane = filled(
            "pane",
            NodeKind::Frame,
            [6.0, 5.0, 30.0, 20.0],
            [0.0, 0.0, 0.0, 0.4],
        );
        pane.effects = vec![effect(EffectKind::BackgroundBlur { radius: 5.0 })];
        pane.opacity = if is_faded { 0.7 } else { 1.0 };
        if name.contains("multiplied") {
            pane.blend_mode = BlendMode::Multiply;
        }
        let holder = clip_frame(
            "holder",
            [30.0, 20.0, 44.0, 32.0],
            if is_faded { 0.0 } else { 8.0 },
            std::slice::from_ref(&pane),
        );
        let section = [0.0, 0.0, 52.0, 60.0];
        let section = filled("section", NodeKind::Section, section, [0.1, 0.4, 0.3, 0.8]);
        let mut section = parent(section, std::slice::from_ref(&holder));
        section.clips_content = clips;
        section.transform = transform.unwrap_or(section.transform);
        if let Some(paint) = paint {
            section.fills[0].kind = paint;
        }
        let mut scene = Scene::board(80.0, 60.0, vec![section]).with_nodes(vec![holder, pane]);
        scene.doc.pages = vec![PageMeta {
            id: NodeId::new("page"),
            name: "page".to_owned(),
            background: page,
            root_children: vec![scene.root.clone()],
        }];
        (scene.root, scene.background) = (NodeId::new("holder"), None);
        let (gpu, _) = assert_parity(&format!("glass on a {name}"), &scene);
        assert!(!has_diag(&gpu, "BlurBackdropIncomplete"), "{name}");
    }
}

#[test]
fn blurs_up_to_sigma_24_are_exact() {
    if !require_gpu_or_skip("blurs_up_to_sigma_24_are_exact") {
        return;
    }
    // At scale 4 a unit has 8 texels, so sigma is four times the radius: 16 and 24.
    for radius in [4.0, 6.0] {
        for (name, blur) in [
            ("layer blur", effect(EffectKind::LayerBlur { radius })),
            (
                "drop shadow",
                drop_shadow([0.1, 0.1, 0.4, 0.8], [2.0, 3.0], radius, 0.0, true),
            ),
        ] {
            let mut card = rect("card", [28.0, 28.0, 24.0, 20.0], [0.9, 0.3, 0.2, 1.0]);
            card.effects = vec![blur];
            let mut scene = Scene::board(80.0, 80.0, vec![card]);
            scene.scale = 4.0;
            let (gpu, _) = assert_parity(&format!("{name} of radius {radius}"), &scene);
            assert!(!has_diag(&gpu, "GpuBlurApproximation"), "{name}, {radius}");
        }
    }
}

#[test]
fn a_blur_over_the_cap_is_approximated_and_reported() {
    const SIZE: [u32; 2] = [2048, 1024];
    /// Texels of the 2x canvas for each unit of an effect.
    const EFF_SCALE: f32 = 4.0;
    if !require_gpu_or_skip("a_blur_over_the_cap_is_approximated_and_reported") {
        return;
    }
    let pixels = 4 * u64::from(SIZE[0]) * u64::from(SIZE[1]);
    let two_passes = |pixels: u64, reach: u64| 2 * pixels * (2 * reach + 1);
    for (radius, approximated) in [(12.0_f32, false), (48.0, true)] {
        let sigma = radius * EFF_SCALE * 0.5;
        let reach = (sigma * 3.0).ceil().min(256.0) as u64;
        assert_eq!(
            two_passes(pixels, reach) > MAX_GPU_TEXEL_OPS,
            approximated,
            "sigma {sigma}"
        );
        if approximated {
            // Sigma 96 is halved twice; every clear, fill, resolve, resample and composite takes under 64 reads per pixel.
            let pyramid = two_passes(pixels / 16, reach.div_ceil(4)) + 64 * pixels;
            assert!(pyramid < MAX_GPU_TEXEL_OPS / 2, "{pyramid}");
        }
        // Two frames of 4x colour, 1x resolve and 4x depth-stencil, and four 1x blur textures.
        assert!(pixels * (2 * (4 * 4 + 4 + 4 * 8) + 4 * 4) < NATIVE_VRAM_BUDGET_BYTES);
        // Staging and output copies of the finished frame.
        assert!(2 * 4 * pixels < RequestMemoryBudget::default().limit_bytes() as u64);

        let commands = vec![
            // Its region is almost the whole frame, and the spread keeps it from the lattice.
            PaintCmd::DropShadow {
                source: EffectSource::Path {
                    path: PathId(0),
                    fill_rule: NonZero,
                    transform: Transform2D::identity(),
                },
                color: ColorRgba::new(1.0, 1.0, 1.0, 1.0),
                offset: [0.0; 2],
                radius,
                spread: 0.001,
                show_behind_node: true,
                blend_mode: BlendMode::Normal,
                is_layered: false,
            },
        ];
        let dl = list(&[rect_path(&[[256.0, 128.0, 1750.0, 875.0]])], commands);
        let (image, found) = render_list(&dl, SIZE, EFF_SCALE / 2.0).unwrap();
        let reported = found.iter().any(|d| d.code == "GpuBlurApproximation");
        assert_eq!(reported, approximated, "sigma {sigma}: {found:?}");

        // The shape is over 5.3 sigma wide on each side of its centre, and an edge blurs to one half.
        let alpha = |x, y| pixel_at(&image, x, y)[3];
        let (centre, edge, corner) = (alpha(1024, 512), alpha(256, 512), alpha(0, 0));
        assert!(centre >= 245, "sigma {sigma}: centre {centre}");
        assert!(edge.abs_diff(127) <= 8, "sigma {sigma}: edge {edge}");
        assert!(corner <= 2, "sigma {sigma}: corner {corner}");
    }
}

/// Layer byte and its result at a sigma of one texel, which is a radius of 0.25 at scale 4, and opacity 0.5; fused multiply-adds would turn the last four into 5, 8, 10 and 14.
const DELTA_VECTORS: [(u8, u8); 6] = [(129, 65), (1, 0), (11, 6), (15, 7), (21, 11), (27, 13)];

#[test]
fn delta_blur_of_a_list_is_bit_exact() {
    if !require_gpu_or_skip("delta_blur_of_a_list_is_bit_exact") {
        return;
    }
    let paths = [rect_path(&[[4.0, 4.0, 32.0, 32.0]])];
    for (delta, expected) in DELTA_VECTORS {
        let paint = fill(0, unit([255, 255, 255, delta]));
        let layer = PaintCmd::PushPassThroughLayer {
            opacity: 0.5,
            layer_blur_radius: Some(0.25),
            max_bg_blur_radius: 0.0,
            roi_scene_bounds: None,
        };
        let blurred = vec![layer, paint.clone(), PaintCmd::PopPassThroughLayer];
        for (commands, expected) in [(vec![paint], delta), (blurred, expected)] {
            let (image, _) = render_list(&list(&paths, commands), [40, 40], 4.0).unwrap();
            // 16 pixels from every edge, far beyond the kernel's reach of 3.
            assert_eq!(pixel_at(&image, 20, 20)[3], expected, "delta {delta}");
        }
    }
}

#[test]
fn delta_blur_of_a_node_is_bit_exact_on_both_backends() {
    if !require_gpu_or_skip("delta_blur_of_a_node_is_bit_exact_on_both_backends") {
        return;
    }
    for (delta, expected) in DELTA_VECTORS {
        let plain = rect("veil", [8.0, 8.0, 24.0, 24.0], unit([255, 255, 255, delta]));
        let mut blurred = plain.clone();
        // Only what blends with the page is still blurred as the difference that it makes.
        blurred.fills[0].blend_mode = BlendMode::Multiply;
        blurred.kind = NodeKind::Ellipse;
        blurred.height -= 1.0;
        (blurred.blend_mode, blurred.opacity) = (BlendMode::PassThrough, 0.5);
        blurred.effects = vec![effect(EffectKind::LayerBlur { radius: 0.25 })];
        for (veil, expected) in [(plain, delta), (blurred, expected)] {
            let mut scene = Scene::board(40.0, 40.0, vec![veil]);
            (scene.scale, scene.background) = (4.0, None);
            for backend in BACKENDS {
                // `assert_parity` would reject the vector that rightly paints nothing.
                let out = scene.render(backend);
                assert_eq!((out.image.width, out.image.height), (160, 160));
                let alpha = pixel_at(&out.image, 80, 80)[3];
                assert_eq!(alpha, expected, "delta {delta} on {backend}");
            }
        }
    }
}

#[test]
fn a_faded_blurred_rect_is_stored_before_and_after_its_opacity() {
    if !require_gpu_or_skip("a_faded_blurred_rect_is_stored_before_and_after_its_opacity") {
        return;
    }
    // store(store(alpha) * opacity) for an opacity of 0.5, where an exact half goes down.
    for (alpha, expected) in [(129, 64), (1, 0), (11, 5), (15, 7), (21, 10), (27, 13)] {
        let mut veil = rect("veil", [8.0, 8.0, 24.0, 24.0], unit([255, 255, 255, alpha]));
        (veil.blend_mode, veil.opacity) = (BlendMode::PassThrough, 0.5);
        veil.effects = vec![effect(EffectKind::LayerBlur { radius: 0.5 })];
        let mut scene = Scene::board(40.0, 40.0, vec![veil]);
        (scene.scale, scene.background) = (4.0, None);
        let middle = |backend| pixel_at(&scene.render(backend).image, 80, 80)[3];
        assert_eq!(middle(RenderBackend::Gpu), expected, "alpha {alpha}");
        // Change 9 of the exact colour work makes the CPU exact too.
        let cpu = middle(RenderBackend::Cpu);
        assert!(
            cpu.abs_diff(expected) <= 1,
            "alpha {alpha}: {cpu} on the CPU"
        );
    }
}
