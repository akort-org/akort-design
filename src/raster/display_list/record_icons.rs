use std::collections::BTreeSet;
use std::io::Cursor;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use image::ImageReader;
use tiny_skia::{Rect, Transform};
use usvg::fontdb;

use crate::error::{DesignError, DesignResult};
use crate::fixtures::{INTER_FONT_TTF, JETBRAINS_MONO_FONT_TTF};
use crate::ir::{
    BlendMode, ColorRgba, NodeRecord, StrokeAlign, StrokeCap, StrokeJoin, Transform2D,
};
use crate::raster::transforms::{skia_to_transform2d, transform2d_to_skia};
use crate::raster::{first_solid_fill_color, tint_svg_current_color};

use super::record_ctx::RecordContext;
use super::{
    PackedGradientStop, PaintCmd, PathData, PathFillRule, PathId, ResolvedPaint, StrokeSpec,
};

const SANS_FAMILY: &str = "Inter";
const MONO_FAMILY: &str = "JetBrains Mono";
// tiny-skia switches to its hairline rasteriser at 1 device px; the margin absorbs transform rounding.
const HAIRLINE_MAX_WIDTH: f32 = 1.05;
const MAX_REPORTED_MIME_CHARS: usize = 64;

#[derive(Debug, Default)]
struct IconParseEvents {
    fallbacks: BTreeSet<(String, String)>,
    missing_glyphs: BTreeSet<String>,
    unsupported_images: BTreeSet<String>,
}

#[derive(Debug)]
enum NativePaint {
    Solid(ColorRgba),
    Linear(Vec<PackedGradientStop>, Transform2D),
    Radial(Vec<PackedGradientStop>, Transform2D),
}

struct ClipShape<'t> {
    path: &'t usvg::Path,
    fill_rule: usvg::FillRule,
    transform: Transform,
}

pub(crate) fn record_icon_node(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    w: f32,
    h: f32,
    world_ts: Transform2D,
) -> DesignResult<()> {
    let node_id = node.id.as_str();
    let Some(name) = node.icon_name.as_deref().filter(|n| !n.is_empty()) else {
        return ctx.emit_diag(
            "UnknownIconName",
            node_id,
            "icon node has no icon_name".to_owned(),
        );
    };
    let Some(raw_svg) = ctx.icons.resolve_svg(name) else {
        return ctx.emit_diag("UnknownIconName", node_id, format!("unknown icon `{name}`"));
    };
    let tint = first_solid_fill_color(node).unwrap_or_default();
    let tinted_svg = tint_svg_current_color(raw_svg, tint);

    let (parsed, mut events) = parse_icon_svg(&tinted_svg);
    let native = parsed
        .as_ref()
        .is_ok_and(|tree| scan_group(tree.root(), svg_size(tree), &mut events.missing_glyphs));
    for (family, substitute) in &events.fallbacks {
        ctx.emit_diag(
            "SvgIconFontFallback",
            node_id,
            format!("font family `{family}` unavailable in icon `{name}`; using `{substitute}`"),
        )?;
    }
    for text in &events.missing_glyphs {
        ctx.emit_diag(
            "SvgIconMissingGlyph",
            node_id,
            format!(
                "no loaded font has a glyph for `{}` in icon `{name}`",
                text.escape_debug()
            ),
        )?;
    }
    for reason in &events.unsupported_images {
        ctx.emit_diag(
            "SvgIconImageUnsupported",
            node_id,
            format!("image in icon `{name}` cannot be drawn: {reason}"),
        )?;
    }
    let tree = match parsed {
        Ok(tree) => tree,
        Err(err) => {
            return ctx.emit_diag(
                "IconRenderFallback",
                node_id,
                format!("failed to parse SVG for icon `{name}`: {err}"),
            );
        }
    };

    let size = svg_size(&tree);
    let node_size = [w.max(1.0), h.max(1.0)];
    let scale_to_box = Transform::from_scale(node_size[0] / size[0], node_size[1] / size[1]);
    let full_ts = transform2d_to_skia(world_ts).pre_concat(scale_to_box);
    if !native || has_hairline_stroke(tree.root(), full_ts) {
        ctx.builder.push_cmd(PaintCmd::DrawSvgIcon {
            tinted_svg,
            transform: world_ts,
            svg_size: size,
            node_size,
        })?;
        return Ok(());
    }
    // Unclipped icons stay unwrapped because draw_svg_icon only uses a scratch layer when a clip is active.
    if !ctx.builder.has_active_clip() || count_paint_ops(tree.root()) < 2 {
        return record_children(ctx, tree.root(), full_ts, size);
    }
    let root = tree.root();
    let bounds = root
        .abs_stroke_bounding_box()
        .or_else(|| root.abs_bounding_box());
    ctx.builder.push_cmd(PaintCmd::PushIsolatedLayer {
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        layer_blur_radius: None,
        bg_blurs: Vec::new(),
        bounds_hint: bounds.and_then(|rect| mapped_bounds(rect, full_ts)),
    })?;
    record_children(ctx, root, full_ts, size)?;
    ctx.builder.push_cmd(PaintCmd::PopIsolatedLayer)?;
    Ok(())
}

// Rect::transform yields None for non-finite results, which replay treats as the full surface.
fn mapped_bounds(rect: Rect, ts: Transform) -> Option<[f32; 4]> {
    rect.transform(ts)
        .map(|r| [r.left(), r.top(), r.right(), r.bottom()])
}

fn max_axis_scale(ts: Transform) -> f32 {
    ts.sx.hypot(ts.ky).max(ts.kx.hypot(ts.sy))
}

fn has_hairline_stroke(group: &usvg::Group, ts: Transform) -> bool {
    group.children().iter().any(|node| match node {
        usvg::Node::Group(child) => has_hairline_stroke(child, ts.pre_concat(child.transform())),
        usvg::Node::Text(text) => {
            let flattened = text.flattened();
            has_hairline_stroke(flattened, ts.pre_concat(flattened.transform()))
        }
        usvg::Node::Path(path) => {
            path.is_visible()
                && path.stroke().is_some_and(|stroke| {
                    stroke.width().get() * max_axis_scale(ts) <= HAIRLINE_MAX_WIDTH
                })
        }
        usvg::Node::Image(_) => false,
    })
}

fn count_paint_ops(group: &usvg::Group) -> usize {
    group
        .children()
        .iter()
        .map(|node| match node {
            usvg::Node::Group(child) => count_paint_ops(child),
            usvg::Node::Text(text) => count_paint_ops(text.flattened()),
            usvg::Node::Path(path) if path.is_visible() => {
                usize::from(path.fill().is_some() && has_fill_area(path))
                    + usize::from(path.stroke().is_some())
            }
            usvg::Node::Path(_) | usvg::Node::Image(_) => 0,
        })
        .sum()
}

pub(crate) fn icon_usvg_options() -> usvg::Options<'static> {
    usvg::Options {
        font_family: SANS_FAMILY.to_owned(),
        fontdb: icon_font_database(),
        ..usvg::Options::default()
    }
}

fn icon_font_database() -> Arc<fontdb::Database> {
    static DATABASE: OnceLock<Arc<fontdb::Database>> = OnceLock::new();
    let shared = DATABASE.get_or_init(|| {
        let mut db = fontdb::Database::new();
        for bytes in [INTER_FONT_TTF, JETBRAINS_MONO_FONT_TTF] {
            db.load_font_source(fontdb::Source::Binary(Arc::new(bytes)));
        }
        db.set_sans_serif_family(SANS_FAMILY);
        db.set_serif_family(SANS_FAMILY);
        db.set_cursive_family(SANS_FAMILY);
        db.set_fantasy_family(SANS_FAMILY);
        db.set_monospace_family(MONO_FAMILY);
        Arc::new(db)
    });
    Arc::clone(shared)
}

fn lock_events(events: &Mutex<IconParseEvents>) -> MutexGuard<'_, IconParseEvents> {
    events.lock().unwrap_or_else(PoisonError::into_inner)
}

fn capturing_font_resolver(events: &Mutex<IconParseEvents>) -> usvg::FontResolver<'_> {
    let select_font = usvg::FontResolver::default_font_selector();
    let select_fallback = usvg::FontResolver::default_fallback_selector();
    usvg::FontResolver {
        select_font: Box::new(
            move |font: &usvg::Font, db: &mut Arc<fontdb::Database>| -> Option<fontdb::ID> {
                let selected = select_font(font, db);
                let substitute = selected
                    .and_then(|id| db.face(id))
                    .and_then(|face| face.families.first())
                    .map_or("no font", |(family, _)| family.as_str());
                for family in font.families() {
                    let usvg::FontFamily::Named(name) = family else {
                        break;
                    };
                    if db
                        .faces()
                        .any(|face| face.families.iter().any(|(known, _)| known == name))
                    {
                        break;
                    }
                    lock_events(events)
                        .fallbacks
                        .insert((name.clone(), substitute.to_owned()));
                }
                selected
            },
        ),
        select_fallback: Box::new(
            move |c: char,
                  used: &[fontdb::ID],
                  db: &mut Arc<fontdb::Database>|
                  -> Option<fontdb::ID> {
                let selected = select_fallback(c, used, db);
                if selected.is_none() && !c.is_whitespace() {
                    lock_events(events).missing_glyphs.insert(c.to_string());
                }
                selected
            },
        ),
    }
}

fn unreadable_image_reason(kind: &usvg::ImageKind) -> Option<String> {
    let (format, data) = match kind {
        usvg::ImageKind::PNG(data) => ("PNG", data),
        usvg::ImageKind::JPEG(data) => ("JPEG", data),
        usvg::ImageKind::WEBP(data) => ("WebP", data),
        // Replay reports readable GIFs; usvg drops the rest before replay can see them.
        usvg::ImageKind::GIF(data) => {
            let sized = matches!(data.get(6..10), Some(&[w0, w1, h0, h1]) if (w0 | w1) != 0 && (h0 | h1) != 0);
            return (!sized || !data.starts_with(b"GIF8"))
                .then(|| "GIF data has no readable dimensions".to_owned());
        }
        // Nested SVGs report their own images through the same resolver.
        usvg::ImageKind::SVG(_) => return None,
    };
    ImageReader::new(Cursor::new(data.as_slice()))
        .with_guessed_format()
        .map_err(image::ImageError::IoError)
        .and_then(ImageReader::into_dimensions)
        .err()
        .map(|err| format!("{format} data has no readable dimensions: {err}"))
}

fn unresolved_data_reason(mime: &str) -> String {
    match mime {
        "image/svg+xml" => "nested SVG data failed to parse".to_owned(),
        "text/plain" => "untyped data is neither a supported image nor a valid SVG".to_owned(),
        _ => {
            let shown: String = mime.chars().take(MAX_REPORTED_MIME_CHARS).collect();
            format!("unsupported data type `{shown}`")
        }
    }
}

fn capturing_image_resolver(events: &Mutex<IconParseEvents>) -> usvg::ImageHrefResolver<'_> {
    let resolve_data = usvg::ImageHrefResolver::default_data_resolver();
    let resolve_string = usvg::ImageHrefResolver::default_string_resolver();
    let report = move |reason: Option<String>| {
        lock_events(events).unsupported_images.extend(reason);
    };
    usvg::ImageHrefResolver {
        resolve_data: Box::new(
            move |mime: &str,
                  data: Arc<Vec<u8>>,
                  opts: &usvg::Options<'_>|
                  -> Option<usvg::ImageKind> {
                let resolved = resolve_data(mime, data, opts);
                report(match &resolved {
                    Some(kind) => unreadable_image_reason(kind),
                    None => Some(unresolved_data_reason(mime)),
                });
                resolved
            },
        ),
        resolve_string: Box::new(
            move |href: &str, opts: &usvg::Options<'_>| -> Option<usvg::ImageKind> {
                let resolved = resolve_string(href, opts);
                report(match &resolved {
                    Some(kind) => unreadable_image_reason(kind),
                    None => Some("external reference is not a readable image file".to_owned()),
                });
                resolved
            },
        ),
    }
}

fn parse_icon_svg(svg: &str) -> (Result<usvg::Tree, usvg::Error>, IconParseEvents) {
    let events = Mutex::new(IconParseEvents::default());
    let parsed = {
        let options = usvg::Options {
            font_resolver: capturing_font_resolver(&events),
            image_href_resolver: capturing_image_resolver(&events),
            ..icon_usvg_options()
        };
        usvg::Tree::from_str(svg, &options)
    };
    let events = events.into_inner().unwrap_or_else(PoisonError::into_inner);
    (parsed, events)
}

fn svg_size(tree: &usvg::Tree) -> [f32; 2] {
    [tree.size().width(), tree.size().height()]
}

// Returns whether the subtree maps losslessly onto the IR; usvg stops asking for fallbacks early, so glyphs are re-checked here.
fn scan_group(group: &usvg::Group, size: [f32; 2], missing: &mut BTreeSet<String>) -> bool {
    let mut native = true;
    for node in group.children() {
        match node {
            usvg::Node::Group(child) => {
                native &= group_is_native(child);
                native &= scan_group(child, size, missing);
            }
            usvg::Node::Path(path) => native &= path_is_native(path, size),
            usvg::Node::Image(_) => native = false,
            usvg::Node::Text(text) => {
                for glyph in text.layouted().iter().flat_map(|s| &s.positioned_glyphs) {
                    let shown = glyph.text.trim();
                    let reported = shown
                        .chars()
                        .any(|c| missing.contains(c.to_string().as_str()));
                    if glyph.id.0 == 0 && !shown.is_empty() && !reported {
                        missing.insert(shown.to_owned());
                    }
                }
            }
        }
        node.subroots(|root| native &= scan_group(root, size, missing));
    }
    native
}

fn group_is_native(group: &usvg::Group) -> bool {
    group.mask().is_none()
        && group.filters().is_empty()
        && map_blend_mode(group.blend_mode()).is_some()
        && group
            .clip_path()
            .is_none_or(|clip| resolve_clip_chain(clip, Transform::identity()).is_some())
}

fn path_is_native(path: &usvg::Path, size: [f32; 2]) -> bool {
    if !path.is_visible() {
        return true;
    }
    path.rendering_mode().use_shape_antialiasing()
        && path
            .fill()
            .is_none_or(|f| native_paint(f.paint(), f.opacity(), size).is_some())
        && path.stroke().is_none_or(|s| {
            native_stroke(s).is_some() && native_paint(s.paint(), s.opacity(), size).is_some()
        })
}

fn map_blend_mode(mode: usvg::BlendMode) -> Option<BlendMode> {
    Some(match mode {
        usvg::BlendMode::Normal => BlendMode::Normal,
        usvg::BlendMode::Multiply => BlendMode::Multiply,
        usvg::BlendMode::Screen => BlendMode::Screen,
        usvg::BlendMode::Overlay => BlendMode::Overlay,
        usvg::BlendMode::Darken => BlendMode::Darken,
        usvg::BlendMode::Lighten => BlendMode::Lighten,
        usvg::BlendMode::ColorDodge => BlendMode::ColorDodge,
        usvg::BlendMode::ColorBurn => BlendMode::ColorBurn,
        usvg::BlendMode::HardLight => BlendMode::HardLight,
        usvg::BlendMode::SoftLight => BlendMode::SoftLight,
        usvg::BlendMode::Difference => BlendMode::Difference,
        usvg::BlendMode::Exclusion => BlendMode::Exclusion,
        usvg::BlendMode::Hue => BlendMode::Hue,
        usvg::BlendMode::Saturation => BlendMode::Saturation,
        usvg::BlendMode::Color => BlendMode::Color,
        usvg::BlendMode::Luminosity => BlendMode::Luminosity,
        usvg::BlendMode::PlusLighter => return None,
    })
}

fn has_fill_area(path: &usvg::Path) -> bool {
    let bounds = path.data().bounds();
    bounds.width() != 0.0 && bounds.height() != 0.0
}

// PushClip holds one path, so a clip whose union needs several paths is not representable and yields None.
fn resolve_clip_chain(clip: &usvg::ClipPath, ts: Transform) -> Option<Vec<Option<ClipShape<'_>>>> {
    let mut chain = Vec::new();
    let mut next = Some(clip);
    while let Some(current) = next {
        let mut shapes = Vec::new();
        let clip_ts = ts.pre_concat(current.transform());
        if !collect_clip_shapes(current.root(), clip_ts, &mut shapes) || shapes.len() > 1 {
            return None;
        }
        chain.push(shapes.pop());
        next = current.clip_path();
    }
    Some(chain)
}

fn collect_clip_shapes<'t>(
    group: &'t usvg::Group,
    ts: Transform,
    out: &mut Vec<ClipShape<'t>>,
) -> bool {
    group.children().iter().all(|child| match child {
        usvg::Node::Group(inner) => {
            inner.clip_path().is_none()
                && collect_clip_shapes(inner, ts.pre_concat(inner.transform()), out)
        }
        usvg::Node::Text(text) => collect_clip_shapes(text.flattened(), ts, out),
        usvg::Node::Image(_) => true,
        usvg::Node::Path(path) => {
            let Some(fill) = path
                .fill()
                .filter(|_| path.is_visible() && has_fill_area(path))
            else {
                return true;
            };
            out.push(ClipShape {
                path,
                fill_rule: fill.rule(),
                transform: ts,
            });
            path.rendering_mode().use_shape_antialiasing()
        }
    })
}

fn rgba8(color: usvg::Color, alpha: usvg::Opacity) -> ColorRgba {
    ColorRgba {
        r: f32::from(color.red) / 255.0,
        g: f32::from(color.green) / 255.0,
        b: f32::from(color.blue) / 255.0,
        a: f32::from(alpha.to_u8()) / 255.0,
    }
}

fn native_paint(
    paint: &usvg::Paint,
    opacity: usvg::Opacity,
    size: [f32; 2],
) -> Option<NativePaint> {
    match paint {
        usvg::Paint::Color(color) => Some(NativePaint::Solid(rgba8(*color, opacity))),
        usvg::Paint::LinearGradient(lg) => {
            let (dx, dy) = (lg.x2() - lg.x1(), lg.y2() - lg.y1());
            let (tx, ty) = (lg.x1() + dy * 0.5, lg.y1() - dx * 0.5);
            let axis = Transform::from_row(dx, dy, -dy, dx, tx, ty);
            let (stops, transform) = pad_gradient(lg, axis, opacity, size)?;
            Some(NativePaint::Linear(stops, transform))
        }
        usvg::Paint::RadialGradient(rg) => {
            let r = rg.r().get();
            if rg.fx() != rg.cx() || rg.fy() != rg.cy() || rg.fr().get() != 0.0 {
                return None;
            }
            let circle = Transform::from_row(r * 2.0, 0.0, 0.0, r * 2.0, rg.cx() - r, rg.cy() - r);
            let (stops, transform) = pad_gradient(rg, circle, opacity, size)?;
            Some(NativePaint::Radial(stops, transform))
        }
        usvg::Paint::Pattern(_) => None,
    }
}

// The IR stores the inverse mapping, from size-normalized local space to the unit gradient square.
fn pad_gradient(
    gradient: &usvg::BaseGradient,
    unit_to_gradient: Transform,
    opacity: usvg::Opacity,
    size: [f32; 2],
) -> Option<(Vec<PackedGradientStop>, Transform2D)> {
    if gradient.spread_method() != usvg::SpreadMethod::Pad {
        return None;
    }
    let uv_to_unit = gradient
        .transform()
        .pre_concat(unit_to_gradient)
        .invert()?
        .pre_concat(Transform::from_scale(size[0], size[1]));
    if !uv_to_unit.is_finite() {
        return None;
    }
    let stops = gradient
        .stops()
        .iter()
        .map(|stop| PackedGradientStop {
            position: stop.offset().get(),
            color: rgba8(stop.color(), stop.opacity() * opacity),
        })
        .collect();
    Some((stops, skia_to_transform2d(uv_to_unit)))
}

fn native_stroke(stroke: &usvg::Stroke) -> Option<StrokeSpec> {
    Some(StrokeSpec {
        weight: stroke.width().get(),
        align: StrokeAlign::Center,
        cap: match stroke.linecap() {
            usvg::LineCap::Butt => StrokeCap::None,
            usvg::LineCap::Round => StrokeCap::Round,
            usvg::LineCap::Square => StrokeCap::Square,
        },
        join: match stroke.linejoin() {
            usvg::LineJoin::Miter => StrokeJoin::Miter,
            usvg::LineJoin::Round => StrokeJoin::Round,
            usvg::LineJoin::Bevel => StrokeJoin::Bevel,
            usvg::LineJoin::MiterClip => return None,
        },
        miter_limit: stroke.miterlimit().get(),
        dash_pattern: stroke.dasharray().unwrap_or_default().to_vec(),
        dash_offset: stroke.dashoffset(),
        dashed_rrect: None,
        open_shape: false,
    })
}

fn unscanned(what: &str) -> DesignError {
    DesignError::Internal(format!("icon {what} reached the native recorder unscanned"))
}

fn record_children(
    ctx: &mut RecordContext<'_>,
    group: &usvg::Group,
    ts: Transform,
    size: [f32; 2],
) -> DesignResult<()> {
    for node in group.children() {
        match node {
            usvg::Node::Group(child) => record_group(ctx, child, ts, size)?,
            usvg::Node::Path(path) => record_path(ctx, path, ts, size)?,
            usvg::Node::Text(text) => record_group(ctx, text.flattened(), ts, size)?,
            usvg::Node::Image(_) => return Err(unscanned("image")),
        }
    }
    Ok(())
}

fn record_group(
    ctx: &mut RecordContext<'_>,
    group: &usvg::Group,
    parent_ts: Transform,
    size: [f32; 2],
) -> DesignResult<()> {
    let ts = parent_ts.pre_concat(group.transform());
    if !group.should_isolate() {
        return record_children(ctx, group, ts, size);
    }
    let Some(layer_box) = group.layer_bounding_box() else {
        return Ok(());
    };
    let blend_mode = map_blend_mode(group.blend_mode()).ok_or_else(|| unscanned("blend mode"))?;
    let chain = match group.clip_path() {
        Some(clip) => resolve_clip_chain(clip, ts).ok_or_else(|| unscanned("clip path"))?,
        None => Vec::new(),
    };
    if chain.iter().any(Option::is_none) {
        return Ok(());
    }

    for shape in chain.iter().flatten() {
        let path = push_svg_path(ctx, shape.path)?;
        ctx.builder.push_cmd(PaintCmd::PushClip {
            path,
            fill_rule: map_fill_rule(shape.fill_rule),
            transform: skia_to_transform2d(shape.transform),
            inverted: false,
        })?;
    }
    ctx.builder.push_cmd(PaintCmd::PushIsolatedLayer {
        opacity: group.opacity().get(),
        blend_mode,
        layer_blur_radius: None,
        bg_blurs: Vec::new(),
        bounds_hint: mapped_bounds(layer_box.to_rect(), ts),
    })?;
    record_children(ctx, group, ts, size)?;
    ctx.builder.push_cmd(PaintCmd::PopIsolatedLayer)?;
    for _ in &chain {
        ctx.builder.push_cmd(PaintCmd::PopClip)?;
    }
    Ok(())
}

fn map_fill_rule(rule: usvg::FillRule) -> PathFillRule {
    match rule {
        usvg::FillRule::NonZero => PathFillRule::NonZero,
        usvg::FillRule::EvenOdd => PathFillRule::EvenOdd,
    }
}

fn push_svg_path(ctx: &mut RecordContext<'_>, path: &usvg::Path) -> DesignResult<PathId> {
    ctx.dedup_or_push_glyph_path(PathData::from_tiny_skia_path(path.data()))
}

fn push_paint(
    ctx: &mut RecordContext<'_>,
    paint: &usvg::Paint,
    opacity: usvg::Opacity,
    size: [f32; 2],
) -> DesignResult<ResolvedPaint> {
    Ok(
        match native_paint(paint, opacity, size).ok_or_else(|| unscanned("paint"))? {
            NativePaint::Solid(color) => ResolvedPaint::Solid(color),
            NativePaint::Linear(stops, transform) => ResolvedPaint::LinearGradient {
                stops: ctx.builder.push_stops(stops)?,
                transform,
            },
            NativePaint::Radial(stops, transform) => ResolvedPaint::RadialGradient {
                stops: ctx.builder.push_stops(stops)?,
                transform,
            },
        },
    )
}

fn record_path(
    ctx: &mut RecordContext<'_>,
    path: &usvg::Path,
    ts: Transform,
    size: [f32; 2],
) -> DesignResult<()> {
    if !path.is_visible() {
        return Ok(());
    }
    match path.paint_order() {
        usvg::PaintOrder::FillAndStroke => {
            record_fill(ctx, path, ts, size)?;
            record_stroke(ctx, path, ts, size)
        }
        usvg::PaintOrder::StrokeAndFill => {
            record_stroke(ctx, path, ts, size)?;
            record_fill(ctx, path, ts, size)
        }
    }
}

fn record_fill(
    ctx: &mut RecordContext<'_>,
    path: &usvg::Path,
    ts: Transform,
    size: [f32; 2],
) -> DesignResult<()> {
    let Some(fill) = path.fill().filter(|_| has_fill_area(path)) else {
        return Ok(());
    };
    let paint = push_paint(ctx, fill.paint(), fill.opacity(), size)?;
    let path = push_svg_path(ctx, path)?;
    ctx.builder.push_cmd(PaintCmd::FillPath {
        path,
        fill_rule: map_fill_rule(fill.rule()),
        transform: skia_to_transform2d(ts),
        node_size: size,
        paint,
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })?;
    Ok(())
}

fn record_stroke(
    ctx: &mut RecordContext<'_>,
    path: &usvg::Path,
    ts: Transform,
    size: [f32; 2],
) -> DesignResult<()> {
    let Some(stroke) = path.stroke() else {
        return Ok(());
    };
    let spec = native_stroke(stroke).ok_or_else(|| unscanned("stroke"))?;
    let paint = push_paint(ctx, stroke.paint(), stroke.opacity(), size)?;
    let path = push_svg_path(ctx, path)?;
    ctx.builder.push_cmd(PaintCmd::StrokePath {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: skia_to_transform2d(ts),
        node_size: size,
        stroke: spec,
        paint,
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    use super::*;

    const PIXEL_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

    fn parse(body: &str) -> (usvg::Tree, IconParseEvents) {
        let (parsed, events) = parse_icon_svg(&format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24">{body}</svg>"#
        ));
        (parsed.unwrap(), events)
    }

    fn scan(body: &str) -> (bool, IconParseEvents) {
        let (tree, mut events) = parse(body);
        let native = scan_group(tree.root(), svg_size(&tree), &mut events.missing_glyphs);
        (native, events)
    }

    fn gradient_rect(gradient: &str) -> bool {
        let stops = r#"<stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/>"#;
        let body = gradient.replace("STOPS", stops);
        scan(&format!(
            r#"{body}<rect width="20" height="10" fill="url(#g)"/>"#
        ))
        .0
    }

    #[test]
    fn generic_and_embedded_families_resolve_without_diagnostics() {
        for family in [
            "sans-serif",
            "serif",
            "cursive",
            "fantasy",
            "monospace",
            "Inter",
            "JetBrains Mono",
        ] {
            let (native, events) =
                scan(&format!(r#"<text y="12" font-family="{family}">Ab</text>"#));
            assert!(native, "{family}");
            assert!(events.fallbacks.is_empty(), "{family}: {events:?}");
            assert!(events.missing_glyphs.is_empty(), "{family}: {events:?}");
        }
        assert!(scan(r#"<text y="12">Ab</text>"#).1.fallbacks.is_empty());
    }

    #[test]
    fn css_and_inherited_font_misses_are_reported() {
        let css =
            r#"<style>.t { font-family: "Nope Sans" }</style><text class="t" y="12">A</text>"#;
        let inherited = r#"<g font-family="Nope Sans"><text y="12">A</text></g>"#;
        for body in [css, inherited] {
            let (_, events) = scan(body);
            let expected = ("Nope Sans".to_owned(), SANS_FAMILY.to_owned());
            assert_eq!(events.fallbacks, BTreeSet::from([expected]), "{body}");
        }
        let (_, events) = scan("<text y=\"12\">A\u{6f22}\u{5b57}</text>");
        let expected = ["\u{5b57}".to_owned(), "\u{6f22}".to_owned()];
        assert_eq!(events.missing_glyphs, BTreeSet::from(expected));
    }

    #[test]
    fn features_the_ir_cannot_express_route_to_resvg() {
        let rect = r#"<rect width="9" height="9""#;
        assert!(scan(&format!("{rect}/>")).0);
        for body in [
            format!(r#"<mask id="m">{rect} fill="white"/></mask>{rect} mask="url(#m)"/>"#),
            format!(
                r#"<filter id="f"><feGaussianBlur stdDeviation="1"/></filter>{rect} filter="url(#f)"/>"#
            ),
            format!(r#"{rect} shape-rendering="crispEdges"/>"#),
        ] {
            assert!(!scan(&body).0, "{body}");
        }
        assert!(gradient_rect(
            r#"<linearGradient id="g">STOPS</linearGradient>"#
        ));
        assert!(gradient_rect(
            r#"<radialGradient id="g">STOPS</radialGradient>"#
        ));
        for gradient in [
            r#"<linearGradient id="g" x2="0.5" spreadMethod="repeat">STOPS</linearGradient>"#,
            r#"<linearGradient id="g" x2="0.5" spreadMethod="reflect">STOPS</linearGradient>"#,
            r#"<radialGradient id="g" fx="0.3">STOPS</radialGradient>"#,
        ] {
            assert!(!gradient_rect(gradient), "{gradient}");
        }
    }

    #[test]
    fn strokes_at_hairline_width_route_to_resvg() {
        let line = |width: &str| {
            format!(r#"<path d="M2 2L20 9" fill="none" stroke="red" stroke-width="{width}"/>"#)
        };
        let hairline = |body: &str, ts| has_hairline_stroke(parse(body).0.root(), ts);
        let identity = Transform::identity();
        assert!(hairline(&line("0.5"), identity));
        assert!(!hairline(&line("2"), identity));
        assert!(hairline(&line("2"), Transform::from_scale(0.25, 0.25)));
        assert!(!hairline(&line("2"), Transform::from_scale(0.25, 1.0)));
        let scaled = format!(r#"<g transform="scale(0.25)">{}</g>"#, line("2"));
        assert!(hairline(&scaled, identity));
        let hidden = format!(r#"<g visibility="hidden">{}</g>"#, line("0.5"));
        assert!(!hairline(&hidden, identity));
        let text = r#"<text y="12" stroke="red" stroke-width="0.5">A</text>"#;
        assert!(hairline(text, identity));
    }

    #[test]
    fn paint_operations_count_fills_and_strokes_separately() {
        let rect = r#"<rect width="9" height="9""#;
        for (body, expected) in [
            (format!("{rect}/>"), 1),
            (format!(r#"{rect} stroke="red"/>"#), 2),
            (format!(r#"{rect} fill="none" stroke="red"/>"#), 1),
            (format!(r#"{rect} stroke="red" visibility="hidden"/>"#), 0),
            (r#"<path d="M2 2H20" stroke="red"/>"#.to_owned(), 1),
            (format!(r#"<g opacity="0.5">{rect}/>{rect}/></g>"#), 2),
        ] {
            assert_eq!(count_paint_ops(parse(&body).0.root()), expected, "{body}");
        }
    }

    #[test]
    fn mapped_bounds_cover_rotated_corners_and_reject_non_finite() {
        let rect = Rect::from_ltrb(0.0, 0.0, 4.0, 2.0).unwrap();
        let quarter_turn = Transform::from_row(0.0, 1.0, -1.0, 0.0, 10.0, 0.0);
        assert_eq!(
            mapped_bounds(rect, quarter_turn),
            Some([8.0, 0.0, 10.0, 4.0])
        );
        let infinite = Transform::from_scale(f32::INFINITY, 1.0);
        assert_eq!(mapped_bounds(rect, infinite), None);
    }

    #[test]
    fn images_dropped_while_parsing_are_reported_without_their_href() {
        let image = |href: &str| format!(r#"<image width="9" height="9" href="{href}"/>"#);
        let reasons = |body: &str| parse(body).1.unsupported_images;
        let readable = image(&format!("data:image/png;base64,{PIXEL_PNG}"));
        assert!(reasons(&readable).is_empty());

        let unreadable = image("data:image/png;base64,AAAA");
        let nested = STANDARD.encode(format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9">{unreadable}</svg>"#
        ));
        for body in [
            unreadable,
            image(&format!("data:image/svg+xml;base64,{nested}")),
        ] {
            let found = reasons(&body);
            assert_eq!(found.len(), 1, "{found:?}");
            assert!(found.iter().all(|r| r.starts_with("PNG data")), "{found:?}");
        }

        for (href, expected) in [
            ("data:image/bmp;base64,AAAA", "image/bmp"),
            ("data:image/svg+xml;base64,AAAA", "nested SVG"),
            ("/nonexistent/secret-name.png", "external reference"),
        ] {
            let found = reasons(&image(href));
            assert_eq!(found.len(), 1, "{href}: {found:?}");
            assert!(found.iter().all(|r| r.contains(expected)), "{found:?}");
            assert!(found.iter().all(|r| !r.contains("secret-name")));
        }
    }
}
