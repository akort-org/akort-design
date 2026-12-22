use tiny_skia::{FilterQuality, Mask, Pixmap, PixmapPaint, PremultipliedColorU8, Transform};

use crate::ir::{BlendMode, ColorRgba};

use super::paint;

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
