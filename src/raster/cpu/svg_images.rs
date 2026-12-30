//! Draws icon SVGs with raster `<image>` nodes, which this build of resvg skips.

use tiny_skia::{
    BlendMode as SkiaBlendMode, Color, FillRule, FilterQuality, GradientStop, IntRect,
    LinearGradient, Paint, Pattern, Pixmap, PixmapPaint, RadialGradient, Rect, Shader, SpreadMode,
    Transform,
};

use crate::error::{DesignError, DesignResult};
use crate::limits::MemoryReservation;

use super::CpuTinySkiaBackend;
use super::images::ImageRejection;

const UNSUPPORTED_IMAGE_CODE: &str = "SvgIconImageUnsupported";

impl CpuTinySkiaBackend<'_> {
    pub(super) fn render_icon_tree(
        &mut self,
        tree: &usvg::Tree,
        ts: Transform,
        target: &mut Pixmap,
    ) -> DesignResult<()> {
        if group_has_raster(tree.root()) {
            return self.draw_svg_children(tree.root(), ts, target);
        }
        resvg::render(tree, ts, &mut target.as_mut());
        Ok(())
    }

    fn draw_svg_children(
        &mut self,
        parent: &usvg::Group,
        ts: Transform,
        target: &mut Pixmap,
    ) -> DesignResult<()> {
        for node in parent.children() {
            self.draw_svg_node(node, ts, target)?;
        }
        Ok(())
    }

    fn draw_svg_node(
        &mut self,
        node: &usvg::Node,
        ts: Transform,
        target: &mut Pixmap,
    ) -> DesignResult<()> {
        if !node_has_raster(node) {
            return self.draw_resvg_node(node, ts, target);
        }
        match node {
            usvg::Node::Group(group) => match unsupported_composition(group) {
                Some(via) => {
                    self.push_composition_diag(via);
                    self.draw_resvg_node(node, ts, target)
                }
                None => self.draw_svg_group(group, ts, target),
            },
            usvg::Node::Text(text) => self.draw_svg_group(text.flattened(), ts, target),
            usvg::Node::Path(_) => {
                self.push_composition_diag("pattern");
                self.draw_resvg_node(node, ts, target)
            }
            usvg::Node::Image(image) => match image.kind() {
                usvg::ImageKind::SVG(tree) => {
                    let paint = PixmapPaint::default();
                    self.draw_svg_layer(tree.root(), None, &paint, ts, target)
                }
                usvg::ImageKind::JPEG(data)
                | usvg::ImageKind::PNG(data)
                | usvg::ImageKind::GIF(data)
                | usvg::ImageKind::WEBP(data) => self.draw_raster_image(image, data, ts, target),
            },
        }
    }

    fn draw_svg_group(
        &mut self,
        group: &usvg::Group,
        ts: Transform,
        target: &mut Pixmap,
    ) -> DesignResult<()> {
        let ts = ts.pre_concat(group.transform());
        if !group.should_isolate() {
            return self.draw_svg_children(group, ts, target);
        }
        let paint = PixmapPaint {
            opacity: group.opacity().get(),
            blend_mode: skia_blend_mode(group.blend_mode()),
            quality: FilterQuality::Nearest,
        };
        self.draw_svg_layer(group, group.clip_path(), &paint, ts, target)
    }

    /// Draws the children of `group` into a cropped layer and composites it.
    fn draw_svg_layer(
        &mut self,
        group: &usvg::Group,
        clip: Option<&usvg::ClipPath>,
        paint: &PixmapPaint,
        ts: Transform,
        target: &mut Pixmap,
    ) -> DesignResult<()> {
        let Some(bounds) = group
            .layer_bounding_box()
            .and_then(|bbox| visible_bounds(bbox.to_rect(), ts, target))
        else {
            return Ok(());
        };
        let (mut layer, _res) = self.alloc_pixmap_evicting(bounds.width(), bounds.height())?;
        let layer_ts = ts.post_translate(-(bounds.x() as f32), -(bounds.y() as f32));
        self.draw_svg_children(group, layer_ts, &mut layer)?;
        if let Some(clip) = clip {
            self.apply_svg_clip(clip, layer_ts, &mut layer)?;
        }
        target.draw_pixmap(
            bounds.x(),
            bounds.y(),
            layer.as_ref(),
            paint,
            Transform::identity(),
            None,
        );
        Ok(())
    }

    fn apply_svg_clip(
        &mut self,
        clip: &usvg::ClipPath,
        ts: Transform,
        layer: &mut Pixmap,
    ) -> DesignResult<()> {
        if let Some(parent) = clip.clip_path() {
            self.apply_svg_clip(parent, ts, layer)?;
        }
        let (w, h) = (layer.width(), layer.height());
        let (mut cutout, _cutout_res) = self.alloc_pixmap_evicting(w, h)?;
        cutout.fill(Color::BLACK);
        let clip_ts = ts.pre_concat(clip.transform());
        self.draw_clip_children(clip.root(), SkiaBlendMode::Clear, clip_ts, &mut cutout)?;

        let (mut mask, _mask_res) = self.alloc_mask_evicting(w, h)?;
        for (coverage, px) in mask.data_mut().iter_mut().zip(cutout.pixels()) {
            *coverage = 255 - px.alpha();
        }
        layer.apply_mask(&mask);
        Ok(())
    }

    fn draw_clip_children(
        &mut self,
        parent: &usvg::Group,
        mode: SkiaBlendMode,
        ts: Transform,
        target: &mut Pixmap,
    ) -> DesignResult<()> {
        for child in parent.children() {
            match child {
                usvg::Node::Path(path) => fill_clip_path(path, mode, ts, target),
                usvg::Node::Text(text) => {
                    self.draw_clip_children(text.flattened(), mode, ts, target)?;
                }
                usvg::Node::Group(group) => {
                    let ts = ts.pre_concat(group.transform());
                    match group.clip_path() {
                        Some(clip) => self.draw_clipped_clip_group(group, clip, ts, target)?,
                        None => self.draw_clip_children(group, mode, ts, target)?,
                    }
                }
                // SVG gives images inside a clipPath no effect.
                usvg::Node::Image(_) => {}
            }
        }
        Ok(())
    }

    fn draw_clipped_clip_group(
        &mut self,
        group: &usvg::Group,
        clip: &usvg::ClipPath,
        ts: Transform,
        target: &mut Pixmap,
    ) -> DesignResult<()> {
        let (mut scratch, _res) = self.alloc_pixmap_evicting(target.width(), target.height())?;
        self.draw_clip_children(group, SkiaBlendMode::SourceOver, ts, &mut scratch)?;
        self.apply_svg_clip(clip, ts, &mut scratch)?;
        let paint = PixmapPaint {
            blend_mode: SkiaBlendMode::Xor,
            ..PixmapPaint::default()
        };
        target.draw_pixmap(0, 0, scratch.as_ref(), &paint, Transform::identity(), None);
        Ok(())
    }

    fn draw_raster_image(
        &mut self,
        image: &usvg::Image,
        encoded: &[u8],
        ts: Transform,
        target: &mut Pixmap,
    ) -> DesignResult<()> {
        if visible_bounds(image.bounding_box(), ts, target).is_none() {
            return Ok(());
        }
        let decoded = match self.decode_image(encoded) {
            Ok(Ok(decoded)) => Ok(decoded),
            Ok(Err(rejection)) => Err(rejection_reason(rejection)),
            Err(err) => Err(image_failure_reason(err)?),
        };
        let (pixmap, _res) = match decoded {
            Ok(decoded) => decoded,
            Err(reason) => {
                self.push_image_diag(&reason);
                return Ok(());
            }
        };
        let (w, h) = (pixmap.width() as f32, pixmap.height() as f32);
        let Some(rect) = Rect::from_xywh(0.0, 0.0, w, h) else {
            self.push_image_diag("image has invalid dimensions");
            return Ok(());
        };
        let paint = Paint {
            shader: Pattern::new(
                pixmap.as_ref(),
                SpreadMode::Pad,
                filter_quality(image.rendering_mode()),
                1.0,
                Transform::identity(),
            ),
            ..Paint::default()
        };
        target.fill_rect(rect, &paint, ts, None);
        Ok(())
    }

    /// Draws a node through resvg, which leaves any raster image below it out.
    fn draw_resvg_node(
        &mut self,
        node: &usvg::Node,
        ts: Transform,
        target: &mut Pixmap,
    ) -> DesignResult<()> {
        // `render_node` shifts the node to its layer origin, so shift it back first.
        let drawn = node.abs_layer_bounding_box().and_then(|bbox| {
            let node_ts = ts.pre_translate(bbox.x(), bbox.y());
            resvg::render_node(node, node_ts, &mut target.as_mut())
        });
        match (drawn, node) {
            (None, usvg::Node::Path(path)) => self.draw_flat_stroke(path, ts, target),
            _ => Ok(()),
        }
    }

    /// Strokes an axis-aligned line, whose empty bounding box makes `render_node` skip it.
    fn draw_flat_stroke(
        &mut self,
        path: &usvg::Path,
        ts: Transform,
        target: &mut Pixmap,
    ) -> DesignResult<()> {
        let Some(stroke) = path.stroke().filter(|_| path.is_visible()) else {
            return Ok(());
        };
        let opacity = stroke.opacity();
        let tile;
        let shader = match stroke.paint() {
            usvg::Paint::Color(c) => Some(Shader::SolidColor(Color::from_rgba8(
                c.red,
                c.green,
                c.blue,
                opacity.to_u8(),
            ))),
            usvg::Paint::LinearGradient(lg) => LinearGradient::new(
                (lg.x1(), lg.y1()).into(),
                (lg.x2(), lg.y2()).into(),
                gradient_stops(lg, opacity),
                gradient_spread(lg),
                lg.transform(),
            ),
            usvg::Paint::RadialGradient(rg) => RadialGradient::new(
                (rg.fx(), rg.fy()).into(),
                rg.fr().get(),
                (rg.cx(), rg.cy()).into(),
                rg.r().get(),
                gradient_stops(rg, opacity),
                gradient_spread(rg),
                rg.transform(),
            ),
            usvg::Paint::Pattern(pattern) => {
                tile = self.render_pattern_tile(pattern, ts)?;
                tile.as_ref().map(|(pixmap, tile_ts, _)| {
                    Pattern::new(
                        pixmap.as_ref(),
                        SpreadMode::Repeat,
                        FilterQuality::Bicubic,
                        opacity.get(),
                        *tile_ts,
                    )
                })
            }
        };
        let Some(shader) = shader else {
            return Ok(());
        };
        let paint = Paint {
            shader,
            anti_alias: path.rendering_mode().use_shape_antialiasing(),
            ..Paint::default()
        };
        target.stroke_path(path.data(), &paint, &stroke.to_tiny_skia(), ts, None);
        Ok(())
    }

    fn render_pattern_tile(
        &mut self,
        pattern: &usvg::Pattern,
        ts: Transform,
    ) -> DesignResult<Option<(Pixmap, Transform, MemoryReservation)>> {
        let rect = pattern.rect();
        let (sx, sy) = ts.pre_concat(pattern.transform()).get_scale();
        let w = (rect.width() * sx).round() as u32;
        let h = (rect.height() * sy).round() as u32;
        if w == 0 || h == 0 {
            return Ok(None);
        }
        let (mut tile, res) = self.alloc_pixmap_evicting(w, h)?;
        let (sx, sy) = (w as f32 / rect.width(), h as f32 / rect.height());
        for child in pattern.root().children() {
            self.draw_resvg_node(child, Transform::from_scale(sx, sy), &mut tile)?;
        }
        let tile_ts = pattern
            .transform()
            .pre_translate(rect.x(), rect.y())
            .pre_scale(1.0 / sx, 1.0 / sy);
        Ok(Some((tile, tile_ts, res)))
    }

    fn push_composition_diag(&mut self, via: &str) {
        self.push_image_diag(&format!("raster images under a {via} are not supported"));
    }

    fn push_image_diag(&mut self, reason: &str) {
        let message = format!("raster image in icon SVG was not drawn: {reason}");
        self.push_diag(UNSUPPORTED_IMAGE_CODE, None, message);
    }
}

fn rejection_reason(rejection: ImageRejection) -> String {
    match rejection {
        ImageRejection::UnsupportedFormat(f) => format!("unsupported image format `{f:?}`"),
        ImageRejection::UnrecognizedFormat => "unrecognized image format".to_owned(),
        ImageRejection::ZeroDimensions => "image has zero dimensions (0x0)".to_owned(),
    }
}

/// Describes a failure of the image itself; any other error is passed on.
fn image_failure_reason(err: DesignError) -> DesignResult<String> {
    match err {
        DesignError::Render(message) => Ok(message),
        DesignError::LimitExceeded {
            limit: "MAX_IMAGE_EDGE" | "MAX_IMAGE_DECODED_BYTES",
            ..
        } => Ok(err.to_string()),
        other => Err(other),
    }
}

fn unsupported_composition(group: &usvg::Group) -> Option<&'static str> {
    if !group.filters().is_empty() {
        Some("filter")
    } else if group.mask().is_some() {
        Some("mask")
    } else {
        None
    }
}

/// Whether a visible raster image is reachable; images inside clip paths never count.
fn group_has_raster(group: &usvg::Group) -> bool {
    group.children().iter().any(node_has_raster)
        || std::iter::successors(group.mask(), |mask| mask.mask())
            .any(|mask| group_has_raster(mask.root()))
        || group.filters().iter().any(|filter| {
            filter.primitives().iter().any(|primitive| {
                matches!(
                    primitive.kind(),
                    usvg::filter::Kind::Image(image) if group_has_raster(image.root())
                )
            })
        })
}

fn node_has_raster(node: &usvg::Node) -> bool {
    match node {
        usvg::Node::Group(group) => group_has_raster(group),
        usvg::Node::Text(text) => group_has_raster(text.flattened()),
        usvg::Node::Path(path) => {
            path.is_visible()
                && (path.fill().is_some_and(|f| paint_has_raster(f.paint()))
                    || path.stroke().is_some_and(|s| paint_has_raster(s.paint())))
        }
        usvg::Node::Image(image) => {
            image.is_visible()
                && match image.kind() {
                    usvg::ImageKind::SVG(tree) => group_has_raster(tree.root()),
                    _ => true,
                }
        }
    }
}

fn paint_has_raster(paint: &usvg::Paint) -> bool {
    matches!(paint, usvg::Paint::Pattern(pattern) if group_has_raster(pattern.root()))
}

/// Pixel bounds of `bbox` under `ts`, padded by 2px like a resvg layer and cropped to `target`.
fn visible_bounds(bbox: Rect, ts: Transform, target: &Pixmap) -> Option<IntRect> {
    let bbox = bbox.transform(ts)?;
    let (left, top) = (bbox.x().floor(), bbox.y().floor());
    let right = (left + bbox.width().ceil() + 2.0).min(target.width() as f32);
    let bottom = (top + bbox.height().ceil() + 2.0).min(target.height() as f32);
    IntRect::from_ltrb(
        (left - 2.0).max(0.0) as i32,
        (top - 2.0).max(0.0) as i32,
        right as i32,
        bottom as i32,
    )
}

fn fill_clip_path(path: &usvg::Path, mode: SkiaBlendMode, ts: Transform, target: &mut Pixmap) {
    let bounds = path.data().bounds();
    let Some(fill) = path
        .fill()
        .filter(|_| path.is_visible() && bounds.width() != 0.0 && bounds.height() != 0.0)
    else {
        return;
    };
    let rule = match fill.rule() {
        usvg::FillRule::NonZero => FillRule::Winding,
        usvg::FillRule::EvenOdd => FillRule::EvenOdd,
    };
    // usvg paints every clipPath child opaque black, which is the default paint.
    let paint = Paint {
        blend_mode: mode,
        anti_alias: path.rendering_mode().use_shape_antialiasing(),
        ..Paint::default()
    };
    target.fill_path(path.data(), &paint, rule, ts, None);
}

fn gradient_stops(gradient: &usvg::BaseGradient, opacity: usvg::Opacity) -> Vec<GradientStop> {
    gradient
        .stops()
        .iter()
        .map(|stop| {
            let color = stop.color();
            let alpha = (stop.opacity() * opacity).to_u8();
            GradientStop::new(
                stop.offset().get(),
                Color::from_rgba8(color.red, color.green, color.blue, alpha),
            )
        })
        .collect()
}

fn gradient_spread(gradient: &usvg::BaseGradient) -> SpreadMode {
    match gradient.spread_method() {
        usvg::SpreadMethod::Pad => SpreadMode::Pad,
        usvg::SpreadMethod::Reflect => SpreadMode::Reflect,
        usvg::SpreadMethod::Repeat => SpreadMode::Repeat,
    }
}

fn filter_quality(mode: usvg::ImageRendering) -> FilterQuality {
    match mode {
        usvg::ImageRendering::OptimizeQuality | usvg::ImageRendering::HighQuality => {
            FilterQuality::Bicubic
        }
        usvg::ImageRendering::Smooth => FilterQuality::Bilinear,
        usvg::ImageRendering::OptimizeSpeed
        | usvg::ImageRendering::CrispEdges
        | usvg::ImageRendering::Pixelated => FilterQuality::Nearest,
    }
}

fn skia_blend_mode(mode: usvg::BlendMode) -> SkiaBlendMode {
    match mode {
        usvg::BlendMode::Normal => SkiaBlendMode::SourceOver,
        usvg::BlendMode::Multiply => SkiaBlendMode::Multiply,
        usvg::BlendMode::Screen => SkiaBlendMode::Screen,
        usvg::BlendMode::Overlay => SkiaBlendMode::Overlay,
        usvg::BlendMode::Darken => SkiaBlendMode::Darken,
        usvg::BlendMode::Lighten => SkiaBlendMode::Lighten,
        usvg::BlendMode::ColorDodge => SkiaBlendMode::ColorDodge,
        usvg::BlendMode::ColorBurn => SkiaBlendMode::ColorBurn,
        usvg::BlendMode::HardLight => SkiaBlendMode::HardLight,
        usvg::BlendMode::SoftLight => SkiaBlendMode::SoftLight,
        usvg::BlendMode::Difference => SkiaBlendMode::Difference,
        usvg::BlendMode::Exclusion => SkiaBlendMode::Exclusion,
        usvg::BlendMode::Hue => SkiaBlendMode::Hue,
        usvg::BlendMode::Saturation => SkiaBlendMode::Saturation,
        usvg::BlendMode::Color => SkiaBlendMode::Color,
        usvg::BlendMode::Luminosity => SkiaBlendMode::Luminosity,
        usvg::BlendMode::PlusLighter => SkiaBlendMode::Plus,
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    use super::*;
    use crate::ir::CapabilityDiagnostic;
    use crate::limits::RequestMemoryBudget;
    use crate::traits::AssetLookup;

    const RED: [u8; 4] = [255, 0, 0, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const CLEAR: [u8; 4] = [0; 4];
    const FULL: &str = "M0 0H20V20H0Z";

    struct NoAssets;
    impl AssetLookup for NoAssets {
        fn get_asset(&self, _: &str) -> Option<&[u8]> {
            None
        }
    }

    fn blue_png() -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(2, 2, image::Rgba(BLUE))
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    fn image_tag(mime: &str, bytes: &[u8]) -> String {
        format!(
            r#"<image x="4" y="4" width="12" height="12" image-rendering="optimizeSpeed" href="data:{mime};base64,{}"/>"#,
            STANDARD.encode(bytes)
        )
    }

    fn png_tag() -> String {
        image_tag("image/png", &blue_png())
    }

    fn svg(body: &str) -> String {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20">{body}</svg>"#
        )
    }

    fn render_at(body: &str, ts: Transform, height: u32) -> (Pixmap, Vec<CapabilityDiagnostic>) {
        let budget = RequestMemoryBudget::new(8 * 1024 * 1024);
        let mut backend = CpuTinySkiaBackend::new(&NoAssets, budget.clone());
        let mut target = Pixmap::new(20, height).unwrap();
        backend
            .draw_svg_icon(
                &mut target,
                None,
                &svg(body),
                ts,
                [20.0; 2],
                [20.0; 2],
                true,
            )
            .unwrap();
        assert_eq!(budget.current_bytes(), 0);
        (target, std::mem::take(&mut backend.diagnostics))
    }

    fn render(body: &str) -> (Pixmap, Vec<CapabilityDiagnostic>) {
        render_at(body, Transform::identity(), 20)
    }

    fn render_clean(body: &str) -> Pixmap {
        let (out, diagnostics) = render(body);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        out
    }

    fn rgba(pixmap: &Pixmap, x: u32, y: u32) -> [u8; 4] {
        let px = pixmap.pixel(x, y).unwrap();
        [px.red(), px.green(), px.blue(), px.alpha()]
    }

    #[test]
    fn image_keeps_its_z_order_between_paths() {
        let out = render_clean(&format!(
            r##"<path d="{FULL}" fill="#f00"/>{}<path d="M8 8H12V12H8Z" fill="#0f0"/>"##,
            png_tag()
        ));
        assert_eq!(rgba(&out, 1, 1), RED);
        assert_eq!(rgba(&out, 6, 6), BLUE);
        assert_eq!(rgba(&out, 10, 10), GREEN);
    }

    #[test]
    fn opacity_group_composites_image_and_path_as_one_layer() {
        let out = render_clean(&format!(
            r##"<g opacity="0.5">{}<path d="M8 8H12V12H8Z" fill="#0f0"/></g>"##,
            png_tag()
        ));
        let [r, g, b, a] = rgba(&out, 6, 6);
        assert_eq!((r, g, b), (0, 0, a));
        assert!((127..=128).contains(&a), "{a}");
        let [r, g, b, a] = rgba(&out, 10, 10);
        assert_eq!((r, g, b), (0, a, 0));
        assert!((127..=128).contains(&a), "{a}");
        assert_eq!(rgba(&out, 1, 1), CLEAR);
    }

    #[test]
    fn clip_path_limits_the_image() {
        let out = render_clean(&format!(
            r##"<clipPath id="c"><path d="M0 0H10V20H0Z"/></clipPath><g clip-path="url(#c)">{}</g>"##,
            png_tag()
        ));
        assert_eq!(rgba(&out, 6, 6), BLUE);
        assert_eq!(rgba(&out, 12, 6), CLEAR);
    }

    #[test]
    fn cropped_layers_match_between_bands_and_the_full_surface() {
        let body = format!(
            r##"<clipPath id="c"><path d="M10 5L15 10 10 15 5 10Z"/></clipPath><g opacity="0.5" clip-path="url(#c)">{}</g>"##,
            png_tag()
        );
        let whole = render_clean(&body);
        let band_ts = Transform::from_translate(0.0, -10.0);
        let (band, diagnostics) = render_at(&body, band_ts, 10);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_ne!(rgba(&band, 10, 2), CLEAR);
        let lower_half = &whole.data()[20 * 10 * 4..];
        assert_eq!(band.data().len(), lower_half.len());
        let mut pairs = band.data().iter().zip(lower_half);
        assert!(pairs.all(|(a, b)| a.abs_diff(*b) <= 2));
    }

    #[test]
    fn raster_inside_a_nested_svg_image_is_drawn() {
        let nested = svg(&png_tag());
        let out = render_clean(&format!(
            r#"<image width="20" height="20" href="data:image/svg+xml;base64,{}"/>"#,
            STANDARD.encode(nested)
        ));
        assert_eq!(rgba(&out, 6, 6), BLUE);
        assert_eq!(rgba(&out, 1, 1), CLEAR);
    }

    #[test]
    fn flat_stroked_line_survives_next_to_an_image() {
        let out = render_clean(&format!(
            r##"{}<path d="M0 10H20" stroke="#f00" stroke-width="4"/>"##,
            png_tag()
        ));
        assert_eq!(rgba(&out, 10, 10), RED);
        assert_eq!(rgba(&out, 6, 6), BLUE);
    }

    #[test]
    fn gif_is_reported_and_its_siblings_still_draw() {
        let gif = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xFF\xFF\xFF\
            \x2C\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00\x3B";
        let (out, diagnostics) = render(&format!(
            r##"<path d="{FULL}" fill="#f00"/>{}"##,
            image_tag("image/gif", gif)
        ));
        assert_eq!(rgba(&out, 10, 10), RED);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].code, UNSUPPORTED_IMAGE_CODE);
        assert_eq!(diagnostics[0].node_id, None);
        assert!(diagnostics[0].message.contains("Gif"));
    }

    #[test]
    fn corrupt_png_is_reported_instead_of_failing_the_render() {
        let mut png = blue_png();
        png.truncate(40);
        let (_, diagnostics) = render(&image_tag("image/png", &png));
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].code, UNSUPPORTED_IMAGE_CODE);
    }

    #[test]
    fn image_under_a_mask_or_pattern_is_reported() {
        let png = png_tag();
        let masked = format!(
            r##"<mask id="m"><path d="{FULL}" fill="#fff"/></mask><g mask="url(#m)">{png}</g>"##
        );
        let patterned = format!(
            r##"<pattern id="p" width="20" height="20" patternUnits="userSpaceOnUse">{png}</pattern><path d="{FULL}" fill="url(#p)"/>"##
        );
        for (body, via) in [(masked, "mask"), (patterned, "pattern")] {
            let (_, diagnostics) = render(&body);
            assert_eq!(diagnostics.len(), 1);
            assert_eq!(diagnostics[0].code, UNSUPPORTED_IMAGE_CODE);
            assert!(diagnostics[0].message.contains(via));
        }
    }
}
