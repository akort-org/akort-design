use tiny_skia::{Mask, Pixmap, Transform};

use crate::error::DesignResult;
use crate::ir::{BlurKernel, CapabilityDiagnostic, ColorRgba, Transform2D};
use crate::limits::{MAX_RENDER_EDGE, RequestMemoryBudget};

use super::display_list::{DisplayList, PaintCmd, ProgressiveBlurSpec};
use super::exact::lattice::{Lattice, TurnedAxes};
use super::exact::progressive_blur::{
    ProgressiveAxis, progressive_bg_border_pad_canvas_px, sharp_read_range,
};
use super::exact::tent::{TentCaster, TentKind, TentShadow};
use super::exact::tinted;
use super::layer_bounds::{self, Extent};
use super::paint;

/// Skew, and difference between two scales, relative to the scale; twice what the recorder leaves in the transform of an upright node.
pub(super) const UPRIGHT_SLACK: f64 = 2e-6;
/// The same for a turned node, whose sines and cosines are rounded one by one.
const TURN_SLACK: f64 = 1e-5;

pub(super) fn tint_alpha_mask_into_pixmap(mask: &Mask, color: ColorRgba, out: &mut Pixmap) {
    let texels: [[u8; 4]; 256] = std::array::from_fn(|coverage| tinted(color, coverage as u8));
    let pixels = out.data_mut().as_chunks_mut::<4>().0.iter_mut();
    for (pixel, coverage) in pixels.zip(mask.data()) {
        *pixel = texels[usize::from(*coverage)];
    }
}

pub(super) fn scaled_effect_i64(value: f32, scale: f32, limit: i64) -> i64 {
    if !value.is_finite() || !scale.is_finite() {
        return 0;
    }
    let lim = limit.max(0) as f64;
    (f64::from(value) * f64::from(scale))
        .round()
        .clamp(-lim, lim) as i64
}

pub(super) fn clamp_effect_sigma(radius: f32, scale: f32) -> f32 {
    if !radius.is_finite() || !scale.is_finite() || radius <= 0.0 || scale <= 0.0 {
        return 0.0;
    }
    (f64::from(radius) * f64::from(scale) * 0.5).clamp(0.0, 4096.0) as f32
}

/// Most canvas texels by which an effect is moved along either axis.
pub(super) const MAX_OFFSET_PX: i64 = 1_000_000;

/// How far a closed-form shadow reaches beyond its caster, in canvas texels.
pub(super) fn tent_reach_px(radius: f32, eff_scale: f32) -> f64 {
    let reach = f64::from(radius) * f64::from(eff_scale);
    if reach.is_finite() {
        reach.max(0.0).ceil()
    } else {
        0.0
    }
}

/// How far a blur from `exact::lattice` reads or reaches, in canvas texels.
pub(super) fn lattice_blur_px(kernel: BlurKernel, radius: f32, eff_scale: f32) -> f64 {
    // Two cells more, which are a 32nd of the reach or up to about three texels wide.
    tent_reach_px(kernel.reach(radius), eff_scale) * (1.0 + 3.0 / 32.0) + 8.0
}

/// Canvas texels around the bounds of a faded layer, because a list does not know how wide the cells of its blurs will be at least.
pub(super) const FADED_LAYER_PAD: u32 = 8;

/// Blurs of a sigma up to this many canvas texels change nothing.
pub(super) const LEAST_SIGMA: f32 = 0.05;

/// How far a layer blur reaches in whole canvas texels, or 0 for one that changes nothing.
pub(super) fn layer_blur_px(kernel: BlurKernel, radius: f32, eff_scale: f32) -> u32 {
    if clamp_effect_sigma(radius, eff_scale) <= LEAST_SIGMA {
        return 0;
    }
    lattice_blur_px(kernel, radius, eff_scale)
        .ceil()
        .min(f64::from(1 << 24)) as u32
}

/// Worst-case reach of a progressive blur with maximum radius `max_r` (including 45-degree slant).
pub(super) fn progressive_max_reach_px(kernel: BlurKernel, max_r: f32, eff_scale: f32) -> u32 {
    if clamp_effect_sigma(max_r, eff_scale) <= LEAST_SIGMA {
        return 0;
    }
    let reach = tent_reach_px(kernel.reach(max_r), eff_scale) * std::f64::consts::SQRT_2;
    (reach * (1.0 + 3.0 / 64.0) + 8.0)
        .ceil()
        .min(f64::from(1 << 24)) as u32
}

/// How far a progressive blur reaches in whole canvas texels, or 0 when both radii vanish.
pub(super) fn progressive_blur_px(
    kernel: BlurKernel,
    spec: ProgressiveBlurSpec,
    eff_scale: f32,
) -> u32 {
    let max_r = spec.max_radius();
    if clamp_effect_sigma(max_r, eff_scale) <= LEAST_SIGMA {
        return 0;
    }
    let reach = tent_reach_px(kernel.reach(max_r), eff_scale) * spec.s_theta();
    (reach * (1.0 + 3.0 / 64.0) + 8.0)
        .ceil()
        .min(f64::from(1 << 24)) as u32
}

/// Reach in canvas texels for an isolated layer's blur (even or progressive).
pub(super) fn isolated_layer_blur_px(
    kernel: BlurKernel,
    even: Option<f32>,
    progressive: Option<ProgressiveBlurSpec>,
    eff_scale: f32,
) -> u32 {
    if let Some(spec) = progressive {
        progressive_blur_px(kernel, spec, eff_scale)
    } else {
        even.map_or(0, |r| layer_blur_px(kernel, r, eff_scale))
    }
}

/// Extra canvas-texel border one child command reads around itself inside a sharp progressive surface.
pub(super) fn sharp_command_read_pad_px(
    dl: &DisplayList,
    idx: usize,
    viewport_ts: Transform2D,
    eff_scale: f32,
    kernel: BlurKernel,
) -> [u32; 2] {
    let bg_reach = |slot: usize, radius: f32, ts: Transform2D| -> u32 {
        if let Some(pspec) = dl.progressive_bg_blur(idx, slot) {
            progressive_blur_px(kernel, pspec, eff_scale).saturating_add(1)
        } else if clamp_effect_sigma(radius, eff_scale) > LEAST_SIGMA {
            (bg_blur_read_reach_px(kernel, radius, eff_scale, ts)
                .ceil()
                .clamp(0.0, f64::from(1 << 24)) as u32)
                .saturating_add(1)
        } else {
            0
        }
    };
    match &dl.commands[idx] {
        PaintCmd::Glass { spec, .. } => spec
            .params
            .backdrop_reach_canvas_axes(eff_scale, viewport_ts, spec.transform)
            .map(|r| (r.ceil().clamp(0.0, f64::from(1 << 24)) as u32).saturating_add(1)),
        PaintCmd::BackgroundBlur { spec, .. } => {
            let r = bg_reach(0, spec.radius, spec.transform);
            [r, r]
        }
        PaintCmd::PushIsolatedLayer {
            layer_blur_radius,
            bg_blurs,
            ..
        } => {
            let bg = bg_blurs
                .iter()
                .enumerate()
                .map(|(slot, spec)| bg_reach(slot, spec.radius, spec.transform))
                .max()
                .unwrap_or(0);
            let tex = dl.texture_layer(idx).map_or([0, 0], |spec| {
                spec.read_reach_xy_px(viewport_ts)
                    .map(|r| r.saturating_add(2))
            });
            let blur = isolated_layer_blur_px(
                kernel,
                *layer_blur_radius,
                dl.progressive_layer_blur(idx),
                eff_scale,
            );
            let blur = if blur > 0 { blur.saturating_add(1) } else { 0 };
            let extra = bg.saturating_add(blur);
            [tex[0].saturating_add(extra), tex[1].saturating_add(extra)]
        }
        _ => [0, 0],
    }
}

/// Extra canvas-texel border around a sharp progressive surface needed by children in `range`.
pub(super) fn sharp_children_read_pad_px(
    dl: &DisplayList,
    range: std::ops::Range<usize>,
    viewport_ts: Transform2D,
    eff_scale: f32,
    kernel: BlurKernel,
) -> [u32; 2] {
    let mut pad = [0_u32; 2];
    for idx in range {
        let [rx, ry] = sharp_command_read_pad_px(dl, idx, viewport_ts, eff_scale, kernel);
        pad[0] = pad[0].saturating_add(rx);
        pad[1] = pad[1].saturating_add(ry);
    }
    pad
}

/// Texels around drawn bounds of a sharp progressive surface: 2 for AA/rounding plus 1 guaranteed transparent border texel.
const SHARP_DRAWN_MARGIN_PX: f64 = 3.0;

/// Root-canvas-texel bounds where commands in a sharp progressive layer can draw non-transparent pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SharpDrawnBounds {
    /// Bounds could not be determined; keep the unlimited sharp surface rectangle.
    Unknown,
    /// Nothing in the layer draws any pixels; the sharp surface is entirely transparent.
    Empty,
    /// Inclusive-exclusive `[min_x, min_y, max_x, max_y]` in root canvas texels, including a transparent border.
    Known([i64; 4]),
}

/// Computes canvas-texel drawn bounds for `range` inside a progressive layer, shared by CPU, GPU, and slicer.
pub(super) fn sharp_drawn_bounds(
    dl: &DisplayList,
    range: std::ops::Range<usize>,
    viewport_ts: Transform2D,
    blur_scale: (f32, BlurKernel),
    budget: &RequestMemoryBudget,
) -> DesignResult<SharpDrawnBounds> {
    let extent = layer_bounds::drawn_extent(
        dl,
        range,
        viewport_ts,
        blur_scale,
        [MAX_RENDER_EDGE; 2],
        budget,
    )?;
    let Extent::Known([x0, y0, x1, y1]) = extent else {
        return Ok(match extent {
            Extent::Empty => SharpDrawnBounds::Empty,
            Extent::Unknown | Extent::Known(_) => SharpDrawnBounds::Unknown,
        });
    };
    let corners = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)].map(|(px, py)| {
        [
            f64::from(viewport_ts.m00) * px
                + f64::from(viewport_ts.m01) * py
                + f64::from(viewport_ts.m02),
            f64::from(viewport_ts.m10) * px
                + f64::from(viewport_ts.m11) * py
                + f64::from(viewport_ts.m12),
        ]
    });
    if !corners.iter().flatten().all(|v| v.is_finite()) {
        return Ok(SharpDrawnBounds::Unknown);
    }
    let min_x = corners.iter().map(|c| c[0]).fold(f64::INFINITY, f64::min);
    let min_y = corners.iter().map(|c| c[1]).fold(f64::INFINITY, f64::min);
    let max_x = corners
        .iter()
        .map(|c| c[0])
        .fold(f64::NEG_INFINITY, f64::max);
    let max_y = corners
        .iter()
        .map(|c| c[1])
        .fold(f64::NEG_INFINITY, f64::max);
    let bx0 = min_x.floor() - SHARP_DRAWN_MARGIN_PX;
    let by0 = min_y.floor() - SHARP_DRAWN_MARGIN_PX;
    let bx1 = max_x.ceil() + SHARP_DRAWN_MARGIN_PX;
    let by1 = max_y.ceil() + SHARP_DRAWN_MARGIN_PX;
    let limit = f64::from(i32::MAX / 2);
    if [bx0, by0, bx1, by1]
        .iter()
        .any(|v| !v.is_finite() || v.abs() > limit)
    {
        return Ok(SharpDrawnBounds::Unknown);
    }
    Ok(SharpDrawnBounds::Known([
        bx0 as i64, by0 as i64, bx1 as i64, by1 as i64,
    ]))
}

/// Origin and `[width, height]` of the sharp progressive surface for `seen`, bounded per side by `drawn`.
///
/// Returns `None` when nothing in the layer can draw any texel read for `seen`.
pub(super) fn sharp_surface_rect(
    seen: &[std::ops::Range<i32>; 2],
    sharp_pad: [u32; 2],
    drawn: SharpDrawnBounds,
) -> Option<([i32; 2], [u64; 2])> {
    if seen[0].is_empty() || seen[1].is_empty() {
        return None;
    }
    let [read_x0, read_x1] = sharp_read_range(&seen[0]);
    let [read_y0, read_y1] = sharp_read_range(&seen[1]);
    let u_min = [
        read_x0.saturating_sub(i64::from(sharp_pad[0])),
        read_y0.saturating_sub(i64::from(sharp_pad[1])),
    ];
    let u_max = [
        read_x1.saturating_add(i64::from(sharp_pad[0])),
        read_y1.saturating_add(i64::from(sharp_pad[1])),
    ];
    let (min, max) = match drawn {
        SharpDrawnBounds::Unknown => (u_min, u_max),
        SharpDrawnBounds::Empty => return None,
        SharpDrawnBounds::Known([dx0, dy0, dx1, dy1]) => {
            if read_x0 >= dx1 || read_x1 <= dx0 || read_y0 >= dy1 || read_y1 <= dy0 {
                return None;
            }
            let min = [u_min[0].max(dx0), u_min[1].max(dy0)];
            let max = [u_max[0].min(dx1), u_max[1].min(dy1)];
            if min[0] >= max[0] || min[1] >= max[1] {
                return None;
            }
            (min, max)
        }
    };
    let origin = [
        min[0].clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        min[1].clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
    ];
    let size = [
        max[0].saturating_sub(min[0]).max(0) as u64,
        max[1].saturating_sub(min[1]).max(0) as u64,
    ];
    Some((origin, size))
}

/// Maps a scene point to root canvas texel coordinates through `vp`.
pub(super) fn map_scene_point(vp: Transform2D, p: [f32; 2]) -> [f64; 2] {
    let (x, y) = (f64::from(p[0]), f64::from(p[1]));
    [
        f64::from(vp.m00) * x + f64::from(vp.m01) * y + f64::from(vp.m02),
        f64::from(vp.m10) * x + f64::from(vp.m11) * y + f64::from(vp.m12),
    ]
}

/// Builds a canvas-space [`ProgressiveAxis`] from a scene-space spec and viewport.
pub(super) fn progressive_axis_from_spec(
    vp: Transform2D,
    spec: ProgressiveBlurSpec,
    eff_scale: f32,
    kernel: BlurKernel,
) -> ProgressiveAxis {
    let start = map_scene_point(vp, spec.start);
    let end = map_scene_point(vp, spec.end);
    let s = f64::from(eff_scale);
    ProgressiveAxis::new(
        start,
        end,
        f64::from(spec.start_radius.max(0.0)) * s,
        f64::from(spec.end_radius.max(0.0)) * s,
        kernel,
    )
}

/// `rect` and `radius` of an `EffectSource::RoundRect`, which hold the spread already.
#[derive(Debug, Clone, Copy)]
pub(super) struct RoundRectCaster {
    pub(super) rect: [f32; 4],
    pub(super) radius: f32,
    pub(super) transform: Transform2D,
    pub(super) is_circle: bool,
}

/// The way from the scene to the texels of the whole canvas.
#[derive(Debug, Clone, Copy)]
pub(super) struct CanvasScale {
    pub(super) viewport: Transform,
    /// Replaces the translation of `viewport`.
    pub(super) shift: [f64; 2],
    pub(super) eff_scale: f32,
}

/// The closed form (`None` if it draws nothing) and the box it can reach, in canvas texels.
pub(super) type Tent = (Option<TentShadow>, [f64; 4]);

/// Reports a progressive blur whose canvas-texel radius exceeds the proven 512-texel (256 px @ 1x, 64 px @ 4x) limit.
pub(super) fn progressive_radius_cap_diagnostic() -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: crate::ir::PROGRESSIVE_APPROXIMATED.to_owned(),
        node_id: None,
        message: "progressive blur radius exceeds 512 canvas texels (256 px at 1x, 64 px at 4x); lattice downscaling below m = 64 is not proven against Figma".to_owned(),
    }
}

/// Reports a shadow that [`tent_shadow`] refused.
pub(super) fn tent_fallback_diagnostic(reason: &str) -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: "TentShadowFallback".to_owned(),
        node_id: None,
        message: format!(
            "a shadow recorded as a rounded rect is blurred from its path instead: {reason}"
        ),
    }
}

/// What lies at the bottom of the canvas behind a background blur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CanvasPage {
    Opaque,
    Translucent,
    /// A list that knows no page: what it leaves open weighs nothing in a blur, so that a gap takes the colours around it as far as the blur reaches.
    Unknown,
}

impl CanvasPage {
    pub(super) fn of(underlay: Option<&DisplayList>) -> Self {
        let page = underlay.and_then(|page| page.background);
        match page.map(|color| paint::background_bytes(Some(color))[3]) {
            None => Self::Unknown,
            Some(255) => Self::Opaque,
            Some(_) => Self::Translucent,
        }
    }

    /// What fills the backdrop of a glass over the page of `underlay`; `None` if that is not drawn again.
    ///
    /// An upright glass does not see the page: read from Figma's cells `ga-clip-same`, `ga-shorter4` and `ce2-child-same`. No cell shows a turned one, whose weights need an opaque ground.
    pub(super) fn behind_glass(
        underlay: &DisplayList,
        is_upright: bool,
    ) -> Option<Option<ColorRgba>> {
        let page = underlay.background?;
        match Self::of(Some(underlay)) {
            _ if is_upright => Some(None),
            Self::Opaque => Some(Some(ColorRgba { a: 1.0, ..page })),
            Self::Translucent | Self::Unknown => None,
        }
    }

    /// Whether the alpha of the canvas says what its colours weigh, and the blur is opaque where anything does.
    pub(super) fn is_weighed_by_alpha(self) -> bool {
        self != Self::Translucent
    }
}

/// The closed form for a shadow whose sides do not run along the canvas; `map` is the turn with its scale, by rows.
fn turned_shadow(
    kind: TentKind,
    caster: RoundRectCaster,
    [a, b, c, d]: [f64; 4],
    scale: CanvasScale,
    offset_px: [f64; 2],
    blur: f64,
) -> Result<Tent, &'static str> {
    let size = a.hypot(c);
    let slack = size * TURN_SLACK;
    let (keeps, mirrors) = (
        (a - d).abs().max((b + c).abs()),
        (a + d).abs().max((b - c).abs()),
    );
    if size <= 0.0 || !size.is_finite() || keeps.min(mirrors) > slack {
        return Err("its transform skews or stretches the shape");
    }
    let (ts, vp) = (caster.transform, scale.viewport);
    let through =
        |a: f32, b: f32, c: f32, d: f32| f64::from(a) * f64::from(b) + f64::from(c) * f64::from(d);
    let shift = [
        through(vp.sx, ts.m02, vp.kx, ts.m12) + scale.shift[0] + offset_px[0],
        through(vp.ky, ts.m02, vp.sy, ts.m12) + scale.shift[1] + offset_px[1],
    ];
    let [x0, y0, x1, y1] = caster.rect.map(f64::from);
    let (x, y) = (f64::midpoint(x0, x1), f64::midpoint(y0, y1));
    let middle = [a * x + b * y + shift[0], c * x + d * y + shift[1]];
    let half = [(x1 - x0) / 2.0, (y1 - y0) / 2.0].map(|half| half.max(0.0) * size);
    let around = |at: usize| [middle[at] - half[at], middle[at] + half[at]];
    let mut upright = TentCaster {
        x: around(0),
        y: around(1),
        corner_radius: f64::from(caster.radius) * size,
    };
    upright.corner_radius = upright.corner_radius.min(upright.half_short_side());
    let axis = [a / size, c / size];
    let tent = TentShadow::new(kind, upright, 0.0, blur)?
        .turned(axis)
        .of_circle(caster.is_circle);
    let [cos, sin] = axis.map(f64::abs);
    let reach_x = half[0] * cos + half[1] * sin + blur * (cos + sin);
    let reach_y = half[0] * sin + half[1] * cos + blur * (cos + sin);
    let reach = [
        middle[0] - reach_x,
        middle[1] - reach_y,
        middle[0] + reach_x,
        middle[1] + reach_y,
    ];
    let is_visible = kind == TentKind::Inner || (x0 < x1 && y0 < y1);
    Ok((is_visible.then_some(tent), reach))
}

/// Whether a glass under this transform has a box of its own that is upright on the canvas.
///
/// The backdrop of a turned one is cut to the turned box, and Figma draws it through a layer.
pub(super) fn is_upright_glass(ts: Transform2D) -> bool {
    let [a, b, c, d] = [ts.m00, ts.m01, ts.m10, ts.m11].map(|v| f64::from(v.abs()));
    // Turns by whole quarters are stored with the rounding of sine and cosine.
    let slack = TURN_SLACK * (a + b + c + d);
    b.max(c) <= slack || a.max(d) <= slack
}

/// Canvas-texel read reach around a background blur, including turned-blur cell reach and halo.
pub(super) fn bg_blur_read_reach_px(
    kernel: BlurKernel,
    radius: f32,
    eff_scale: f32,
    transform: Transform2D,
) -> f64 {
    let base = lattice_blur_px(kernel, radius, eff_scale);
    if is_upright_glass(transform) {
        return base;
    }
    let l1 = bg_blur_l1_scale(transform);
    let turned_radius = f64::from(radius) * f64::from(eff_scale);
    if !turned_radius.is_finite() || turned_radius <= 0.0 {
        return base * l1;
    }
    let lat = Lattice::of_turned_glass(kernel, turned_radius, l1);
    let cells = (lat.tent().reach() as f64 * l1).ceil() + 3.0;
    (base * l1).max(cells * lat.cell_texels())
}

/// Extra canvas texels around a background blur's outline that its canvas-fallback path reads.
pub(super) fn bg_blur_canvas_read_pad_px(
    kernel: BlurKernel,
    eff_scale: f32,
    viewport: Transform2D,
    transform: Transform2D,
    path_bounds: [f32; 4],
    radius: f32,
    progressive: Option<ProgressiveBlurSpec>,
) -> i64 {
    if let Some(pspec) = progressive {
        let rc_max = f64::from(kernel.reach(pspec.max_radius())) * f64::from(eff_scale);
        let border = progressive_bg_border_pad_canvas_px(rc_max, pspec.s_theta()).ceil();
        return (border.max(2.0).clamp(0.0, f64::from(1 << 24)) as i64) + 2;
    }
    if is_upright_glass(transform) {
        return 0;
    }
    let Some(turned) = TurnedAxes::from_transform(viewport, transform, path_bounds) else {
        return 0;
    };
    if turned.box_uv.is_none() {
        return 0;
    }
    let lattice =
        Lattice::of_turned_glass(kernel, f64::from(radius) * f64::from(eff_scale), turned.l1);
    ((3.0 * lattice.cell_texels())
        .ceil()
        .clamp(0.0, f64::from(1 << 24)) as i64)
        + 2
}

/// L1 axis-aligned margin factor for a turned background blur (1.0 when upright).
pub(super) fn bg_blur_l1_scale(ts: Transform2D) -> f64 {
    if is_upright_glass(ts) {
        return 1.0;
    }
    let [a, b, c, d] = [ts.m00, ts.m01, ts.m10, ts.m11].map(f64::from);
    let (lu, lv) = (a.hypot(c), b.hypot(d));
    if !lu.is_finite() || !lv.is_finite() || lu <= 1e-9 || lv <= 1e-9 {
        return 1.0;
    }
    let lx = (a / lu).abs() + (b / lv).abs();
    let ly = (c / lu).abs() + (d / lv).abs();
    lx.max(ly).max(1.0)
}

/// The error says why this shadow has no closed form, so that its path is drawn instead.
pub(super) fn tent_shadow(
    kind: TentKind,
    caster: RoundRectCaster,
    scale: CanvasScale,
    offset_px: [f64; 2],
    blur_radius: f32,
) -> Result<Tent, &'static str> {
    let blur = f64::from(blur_radius) * f64::from(scale.eff_scale);
    if !blur.is_finite() || blur <= 0.0 {
        return Err("its blur radius is not above 0");
    }
    let RoundRectCaster {
        rect,
        radius,
        transform,
        is_circle,
    } = caster;
    let [x0, y0, x1, y1] = rect.map(f64::from);
    let radius = f64::from(radius);
    let (ts, vp) = (transform, scale.viewport);
    let through =
        |a: f32, b: f32, c: f32, d: f32| f64::from(a) * f64::from(b) + f64::from(c) * f64::from(d);
    let scale_x = through(vp.sx, ts.m00, vp.kx, ts.m10);
    let skew_x = through(vp.sx, ts.m01, vp.kx, ts.m11);
    let skew_y = through(vp.ky, ts.m00, vp.sy, ts.m10);
    let scale_y = through(vp.ky, ts.m01, vp.sy, ts.m11);
    let scales = [scale_x.abs(), scale_y.abs()];
    let least_scale = scales[0].min(scales[1]);
    let slack = least_scale * UPRIGHT_SLACK;
    if !rect.iter().chain([&caster.radius]).all(|v| v.is_finite()) || !slack.is_finite() {
        return Err("its rectangle is not finite");
    }
    if skew_x.abs().max(skew_y.abs()) > slack {
        let map = [scale_x, skew_x, skew_y, scale_y];
        return turned_shadow(kind, caster, map, scale, offset_px, blur);
    }
    if radius > 0.0 && scales[0].max(scales[1]) - least_scale > slack {
        return Err("its transform stretches round corners");
    }
    let shift_x = through(vp.sx, ts.m02, vp.kx, ts.m12) + scale.shift[0] + offset_px[0];
    let shift_y = through(vp.ky, ts.m02, vp.sy, ts.m12) + scale.shift[1] + offset_px[1];
    let side = |low: f64, high: f64, scale: f64, shift: f64| {
        let [a, b] = [low, high].map(|edge| edge * scale + shift);
        if scale < 0.0 { [b, a] } else { [a, b] }
    };
    let (mut x, mut y) = (
        side(x0, x1, scale_x, shift_x),
        side(y0, y1, scale_y, shift_y),
    );
    let is_empty = x0 >= x1 || y0 >= y1;
    if is_empty {
        // The spread left nothing: no drop shadow, and an inner shadow without a hole.
        [x, y] = [x, y].map(|[low, high]| [f64::midpoint(low, high); 2]);
    }
    let mut caster = TentCaster {
        x,
        y,
        corner_radius: radius * least_scale,
    };
    // The recorder rounds the rect and the radius to f32 one by one, so a full radius may come out too large.
    caster.corner_radius = caster.corner_radius.min(caster.half_short_side());
    let tent = TentShadow::new(kind, caster, 0.0, blur)?.of_circle(is_circle);
    let is_visible = kind == TentKind::Inner || !is_empty;
    let reach = [x[0] - blur, y[0] - blur, x[1] + blur, y[1] + blur];
    Ok((is_visible.then_some(tent), reach))
}
