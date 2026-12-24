use tiny_skia::{FilterQuality, Mask, Pixmap, PixmapPaint, PremultipliedColorU8, Transform};

use crate::ir::{BlendMode, CapabilityDiagnostic, ColorRgba, Transform2D};

use super::display_list::DisplayList;
use super::exact::tent::{TentCaster, TentKind, TentShadow};
use super::paint;

/// Skew, and difference between two scales, relative to the scale; twice what the recorder leaves in the transform of an upright node.
pub(super) const UPRIGHT_SLACK: f64 = 2e-6;

pub(super) fn tint_alpha_mask_into_pixmap(mask: &Mask, color: ColorRgba, out: &mut Pixmap) {
    let r = color.r.clamp(0.0, 1.0);
    let g = color.g.clamp(0.0, 1.0);
    let b = color.b.clamp(0.0, 1.0);
    let ca = color.a.clamp(0.0, 1.0);
    for (dst, &ma) in out.pixels_mut().iter_mut().zip(mask.data().iter()) {
        if ma == 0 {
            *dst = PremultipliedColorU8::TRANSPARENT;
            continue;
        }
        let eff_a = (f32::from(ma) / 255.0) * ca;
        let a_u8 = (eff_a * 255.0).round().clamp(0.0, 255.0) as u8;
        let r_u8 = (r * f32::from(a_u8)).round().clamp(0.0, f32::from(a_u8)) as u8;
        let g_u8 = (g * f32::from(a_u8)).round().clamp(0.0, f32::from(a_u8)) as u8;
        let b_u8 = (b * f32::from(a_u8)).round().clamp(0.0, f32::from(a_u8)) as u8;
        *dst = PremultipliedColorU8::from_rgba(r_u8, g_u8, b_u8, a_u8)
            .unwrap_or(PremultipliedColorU8::TRANSPARENT);
    }
}

pub(super) fn composite_effect_pixmap(
    target: &mut Pixmap,
    effect_pix: &Pixmap,
    x: i32,
    y: i32,
    blend_mode: BlendMode,
    clip_mask: Option<&Mask>,
) {
    if paint::is_custom_blend_mode(blend_mode) {
        paint::composite_custom_blend(target, effect_pix, x, y, 1.0, blend_mode, clip_mask);
    } else {
        let pp = PixmapPaint {
            opacity: 1.0,
            blend_mode: paint::map_blend_mode(blend_mode),
            quality: FilterQuality::Nearest,
        };
        target.draw_pixmap(
            x,
            y,
            effect_pix.as_ref(),
            &pp,
            Transform::identity(),
            clip_mask,
        );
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

/// How far a closed-form shadow reaches beyond its caster, in canvas texels.
pub(super) fn tent_reach_px(radius: f32, eff_scale: f32) -> f64 {
    let reach = f64::from(radius) * f64::from(eff_scale);
    if reach.is_finite() {
        reach.max(0.0).ceil()
    } else {
        0.0
    }
}

/// `rect` and `radius` of an `EffectSource::RoundRect`, which hold the spread already.
#[derive(Debug, Clone, Copy)]
pub(super) struct RoundRectCaster {
    pub(super) rect: [f32; 4],
    pub(super) radius: f32,
    pub(super) transform: Transform2D,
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
type Tent = (Option<TentShadow>, [f64; 4]);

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

/// What becomes of the pixels that a background blur sees nothing in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CanvasHoles {
    None,
    /// Closed with the colours around them, a guess until lane 8b: Figma may leave them out or repeat the edge.
    Closed,
    /// [`Self::Closed`], and what is left of them after the blur is made opaque, because the page is opaque and only clips cut it.
    ClosedOverPage,
    /// Closing them would make a glass over a translucent page opaque.
    LeftOpen,
}

impl CanvasHoles {
    pub(super) fn of(underlay: Option<&DisplayList>, is_cut: bool) -> Self {
        let page = underlay.and_then(|page| page.background);
        match page.map(|color| paint::background_bytes(Some(color))[3]) {
            None => Self::Closed,
            Some(255) if is_cut => Self::ClosedOverPage,
            Some(_) if is_cut => Self::LeftOpen,
            Some(_) => Self::None,
        }
    }
}

pub(super) fn thin_glass_diagnostic() -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: "BlurBackdropIncomplete".to_owned(),
        node_id: None,
        message:
            "a clip cuts a background blur over a translucent page, so it fades out towards the cut"
                .to_owned(),
    }
}

/// The error says why this shadow has no closed form, so that its path is drawn instead.
pub(super) fn tent_shadow(
    kind: TentKind,
    caster: RoundRectCaster,
    scale: CanvasScale,
    offset_px: [f64; 2],
    blur_radius: f32,
    blend_mode: BlendMode,
) -> Result<Tent, &'static str> {
    let blur = f64::from(blur_radius) * f64::from(scale.eff_scale);
    if !blur.is_finite() || blur <= 0.0 {
        return Err("its blur radius is not above 0");
    }
    if blend_mode != BlendMode::Normal {
        return Err("its blend mode is not Normal");
    }
    let RoundRectCaster {
        rect,
        radius,
        transform,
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
        return Err("its transform turns or skews the shape");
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
    let tent = TentShadow::new(kind, caster, 0.0, blur)?;
    let is_visible = kind == TentKind::Inner || !is_empty;
    let reach = [x[0] - blur, y[0] - blur, x[1] + blur, y[1] + blur];
    Ok((is_visible.then_some(tent), reach))
}
