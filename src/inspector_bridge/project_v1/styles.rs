use std::borrow::Cow;

use crate::ir::{
    BindingField, ColorRgba, CornerRadii, NodeId, NodeKind, NodeRecord, Padding, Paint, PaintKind,
    TextPaintSource, effective_binding, node_text_paint_source, normalize_f64, text_paint_source,
};
use crate::vcs::token_refs::shown_ref;

use super::Projector;
use super::model::{
    DEFAULT_FONT_SIZE, LayerJson, MAX_ASSET_BYTES, MAX_COORD, MAX_FONT_SIZE, MAX_ID_BYTES,
    MAX_NAME_CHARS, MAX_TEXT_BYTES, TokenTable,
};

pub(super) fn is_container_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Frame
            | NodeKind::Group
            | NodeKind::Section
            | NodeKind::Component
            | NodeKind::ComponentSet
            | NodeKind::Instance
            | NodeKind::Document
            | NodeKind::Canvas
    )
}

pub(super) fn flatten_fills(fills: &[Paint], tokens: &TokenTable) -> Option<String> {
    // Figma and IR store fills bottom-to-top, so the last visible solid fill wins.
    for paint in fills.iter().rev() {
        if !paint.visible || !paint.opacity.is_finite() || paint.opacity <= 0.0 {
            continue;
        }
        if let PaintKind::Solid { color, token_ref } = &paint.kind {
            if let Some(tok) = token_ref.as_deref()
                && let Some((fill, resolved_alpha)) = tokens.lookup_fill(tok)
            {
                let effective_a = resolved_alpha.clamp(0.0, 1.0) * paint.opacity.clamp(0.0, 1.0);
                if !resolved_alpha.is_finite() || effective_a <= 0.0 {
                    continue;
                }
                return Some(fill);
            }
            if !color.r.is_finite()
                || !color.g.is_finite()
                || !color.b.is_finite()
                || !color.a.is_finite()
            {
                continue;
            }
            let combined_a = color.a.clamp(0.0, 1.0) * paint.opacity.clamp(0.0, 1.0);
            if combined_a <= 0.0 {
                continue;
            }
            let combined = ColorRgba::new(color.r, color.g, color.b, combined_a);
            return Some(combined.to_hex_string());
        }
    }
    None
}

/// Applies a `bind fill $token` the way layout does: it recolours the first solid paint.
fn bind_first_solid<'p>(paints: &'p [Paint], token: Option<&str>) -> Cow<'p, [Paint]> {
    let Some(token) = token else {
        return Cow::Borrowed(paints);
    };
    let mut bound = paints.to_vec();
    if let Some(token_ref) = bound.iter_mut().find_map(|paint| match &mut paint.kind {
        PaintKind::Solid { token_ref, .. } => Some(token_ref),
        _ => None,
    }) {
        *token_ref = Some(token.to_owned());
    }
    Cow::Owned(bound)
}

pub(super) fn color_to_valid_hex(color: ColorRgba) -> Option<String> {
    if !color.r.is_finite() || !color.g.is_finite() || !color.b.is_finite() || !color.a.is_finite()
    {
        return None;
    }
    Some(color.to_hex_string())
}

pub(super) fn uniform_padding_strict(p: &Padding) -> Option<f64> {
    let t = f64::from(p.top);
    let r = f64::from(p.right);
    let b = f64::from(p.bottom);
    let l = f64::from(p.left);
    if !t.is_finite() || !r.is_finite() || !b.is_finite() || !l.is_finite() {
        return None;
    }
    if t < 0.0 || r < 0.0 || b < 0.0 || l < 0.0 {
        return None;
    }
    if (t - r).abs() < 1e-4 && (t - b).abs() < 1e-4 && (t - l).abs() < 1e-4 {
        Some(clamp_extent(t))
    } else {
        None
    }
}

pub(super) fn extract_radius(radii: &CornerRadii) -> Option<f64> {
    let vals = [
        f64::from(radii.top_left),
        f64::from(radii.top_right),
        f64::from(radii.bottom_right),
        f64::from(radii.bottom_left),
    ];
    if vals.iter().any(|v| !v.is_finite()) {
        return None;
    }
    let avg = vals.iter().sum::<f64>() / 4.0;
    let clamped = clamp_extent(avg);
    if clamped > 0.0 { Some(clamped) } else { None }
}

pub(super) fn clamp_coord(v: f64) -> f64 {
    if !v.is_finite() {
        0.0
    } else {
        normalize_f64(v.clamp(-MAX_COORD, MAX_COORD))
    }
}

pub(super) fn clamp_extent(v: f64) -> f64 {
    if !v.is_finite() {
        0.0
    } else {
        normalize_f64(v.clamp(0.0, MAX_COORD))
    }
}

pub(super) fn clamp_positive_extent(
    v: f64,
    id: &str,
    field: &str,
    warnings: &mut Vec<String>,
) -> f64 {
    if v.is_finite() && v > 0.0 {
        normalize_f64(v.min(MAX_COORD))
    } else {
        warnings.push(format!(
            "artboard `{id}` had non-positive {field}; defaulted to 1.0"
        ));
        1.0
    }
}

pub(super) fn sanitize_id_base(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_ID_BYTES));
    for b in raw.bytes().take(MAX_ID_BYTES) {
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.') {
            out.push(b as char);
        } else {
            out.push('-');
        }
    }
    if out.is_empty() {
        "node".to_owned()
    } else {
        out
    }
}

pub(super) fn sanitize_name(raw: &str) -> (Option<String>, bool) {
    let mut out = String::with_capacity(raw.len().min(MAX_NAME_CHARS * 4));
    let mut modified = false;
    let mut chars_count = 0usize;
    let mut prev_was_cr = false;

    for c in raw.chars() {
        if chars_count >= MAX_NAME_CHARS {
            modified = true;
            break;
        }
        if c == '\r' {
            out.push(' ');
            chars_count += 1;
            modified = true;
            prev_was_cr = true;
            continue;
        }
        if c == '\n' {
            if prev_was_cr {
                prev_was_cr = false;
                modified = true;
                continue;
            }
            out.push(' ');
            chars_count += 1;
            modified = true;
            continue;
        }
        prev_was_cr = false;
        if c == '\t' {
            out.push(' ');
            chars_count += 1;
            modified = true;
            continue;
        }
        if is_forbidden_xml_char(c) {
            modified = true;
            continue;
        }
        out.push(c);
        chars_count += 1;
    }

    let trimmed = out.trim();
    if trimmed.is_empty() {
        (None, modified)
    } else {
        (Some(trimmed.to_owned()), modified)
    }
}

pub(super) fn sanitize_text(raw: &str) -> (String, bool) {
    let mut out = String::with_capacity(raw.len().min(MAX_TEXT_BYTES));
    let mut modified = false;
    let mut prev_was_cr = false;

    for c in raw.chars() {
        let replacement = if c == '\r' {
            modified = true;
            prev_was_cr = true;
            Some(' ')
        } else if c == '\n' {
            if prev_was_cr {
                prev_was_cr = false;
                modified = true;
                None
            } else {
                modified = true;
                Some(' ')
            }
        } else {
            prev_was_cr = false;
            if c == '\t' {
                modified = true;
                Some(' ')
            } else if is_forbidden_xml_char(c) {
                modified = true;
                None
            } else {
                Some(c)
            }
        };

        let Some(ch) = replacement else {
            continue;
        };
        if out.len() + ch.len_utf8() > MAX_TEXT_BYTES {
            modified = true;
            break;
        }
        out.push(ch);
    }

    (out, modified)
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(super) fn is_hex_color(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.first() == Some(&b'#')
        && matches!(bytes.len(), 4 | 7 | 9)
        && bytes[1..].iter().all(|b| hex_digit(*b).is_some())
}

pub(super) fn is_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_ID_BYTES
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

pub(super) fn is_forbidden_xml_char(c: char) -> bool {
    c.is_control() || matches!(c, '\u{FFFE}' | '\u{FFFF}')
}

pub(super) fn is_valid_name(s: &str) -> bool {
    s.chars().count() <= MAX_NAME_CHARS && !s.chars().any(is_forbidden_xml_char)
}

pub(super) fn is_valid_asset_path(asset: &str) -> bool {
    asset.len() <= MAX_ASSET_BYTES
        && asset.ends_with(".png")
        && asset.split('/').all(|segment| {
            !matches!(segment, "" | "." | "..")
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        })
}

impl<'a> Projector<'a> {
    fn project_text_fill(
        &mut self,
        node: &NodeRecord,
        source_node_id: &NodeId,
        id: &str,
    ) -> Option<String> {
        let doc = self.doc;
        // An instance fill override replaces the fill style and binding still stored on the node.
        let overridden = doc
            .nodes
            .get(source_node_id)
            .is_some_and(|raw| raw.fills != node.fills);
        let source = if overridden {
            node_text_paint_source(node)
        } else {
            text_paint_source(doc, node)
        };
        match source {
            TextPaintSource::Fills(paints) | TextPaintSource::FillStyle { paints, .. } => {
                let token =
                    effective_binding(&node.variable_bindings.fields, BindingField::Fill(0))
                        .filter(|_| !overridden);
                self.project_text_paints(&bind_first_solid(paints, token), id)
            }
            TextPaintSource::FillToken(token) | TextPaintSource::ColorToken(token) => {
                self.project_text_color(None, Some(token), id)
            }
            TextPaintSource::ColorWithToken { color, token } => {
                self.project_text_color(Some(color), Some(token), id)
            }
            TextPaintSource::Color(color) => self.project_text_color(Some(color), None, id),
            TextPaintSource::StyleRef(style_ref) => {
                let name = style_ref.strip_prefix('@').unwrap_or(style_ref);
                let style = doc
                    .styles
                    .get(name)
                    .or_else(|| doc.styles.values().find(|style| style.name == name))
                    .and_then(|style| style.text_style.as_ref())?;
                self.project_text_color(style.color, style.color_token.as_deref(), id)
            }
            TextPaintSource::NoFill | TextPaintSource::DefaultBlack => None,
        }
    }

    fn project_text_paints(&mut self, paints: &[Paint], id: &str) -> Option<String> {
        let fill = flatten_fills(paints, self.tokens);
        let has_unsupported = paints.iter().any(|paint| {
            paint.visible && paint.opacity > 0.0 && !matches!(paint.kind, PaintKind::Solid { .. })
        });
        if fill.is_none() && has_unsupported {
            self.warnings.push(format!(
                "text layer `{id}` has only non-solid fills, unsupported in v1; fill omitted"
            ));
        }
        fill
    }

    fn project_text_color(
        &mut self,
        color: Option<ColorRgba>,
        token: Option<&str>,
        id: &str,
    ) -> Option<String> {
        if let Some(token) = token {
            if let Some((fill, alpha)) = self.tokens.lookup_fill(token) {
                return (alpha.is_finite() && alpha > 0.0).then_some(fill);
            }
            let substitute = if color.is_some() {
                "used its literal color"
            } else {
                "fill omitted"
            };
            self.warnings.push(format!(
                "text layer `{id}` color token `{}` is not in the token table; {substitute}",
                shown_ref(token)
            ));
        }
        color
            .filter(|c| c.a.is_finite() && c.a > 0.0)
            .and_then(color_to_valid_hex)
    }

    pub(super) fn resolve_valid_fallback_asset(
        &self,
        node: &NodeRecord,
        source_node_id: &NodeId,
    ) -> Option<&str> {
        self.opts
            .fallback_png_assets
            .get(&node.id)
            .map(String::as_str)
            .filter(|path| is_valid_asset_path(path))
            .or_else(|| {
                self.opts
                    .fallback_png_assets
                    .get(source_node_id)
                    .map(String::as_str)
                    .filter(|path| is_valid_asset_path(path))
            })
            .or_else(|| {
                if crate::ir::split_scoped_id(node.id.as_str()).is_some() {
                    return None;
                }
                let sid = node.source_id.as_ref()?;
                let key = NodeId::new(sid.as_str());
                self.opts
                    .fallback_png_assets
                    .get(&key)
                    .map(String::as_str)
                    .filter(|path| is_valid_asset_path(path))
            })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn project_leaf_layer(
        &mut self,
        node: &NodeRecord,
        source_node_id: &NodeId,
        id: String,
        x: Option<f64>,
        y: Option<f64>,
        width: f64,
        height: f64,
    ) -> LayerJson {
        match node.kind {
            NodeKind::Rectangle | NodeKind::RoundedRectangle => LayerJson::Rect {
                id,
                x,
                y,
                width,
                height,
                fill: flatten_fills(&node.fills, self.tokens),
                radius: extract_radius(&node.corner_radii),
            },
            NodeKind::Text | NodeKind::TextPath => {
                if let Some(text_data) = &node.text {
                    let (text, text_modified) = sanitize_text(&text_data.content);
                    if text_modified {
                        self.warnings.push(format!(
                            "text layer `{id}` content was sanitized or truncated to fit v1 rules"
                        ));
                    }
                    let raw_fs = f64::from(text_data.default_style.font_size);
                    let font_size = if raw_fs.is_finite() && raw_fs > 0.0 {
                        normalize_f64(raw_fs.min(MAX_FONT_SIZE))
                    } else {
                        self.warnings.push(format!(
                            "text layer `{id}` had invalid font_size; defaulted to {DEFAULT_FONT_SIZE}"
                        ));
                        DEFAULT_FONT_SIZE
                    };
                    let fill = self.project_text_fill(node, source_node_id, &id);
                    LayerJson::Text {
                        id,
                        x,
                        y,
                        text,
                        font_size,
                        fill,
                    }
                } else {
                    self.warnings.push(format!(
                        "text layer `{id}` missing text payload; emitted rect fallback"
                    ));
                    LayerJson::Rect {
                        id,
                        x,
                        y,
                        width,
                        height,
                        fill: flatten_fills(&node.fills, self.tokens),
                        radius: extract_radius(&node.corner_radii),
                    }
                }
            }
            NodeKind::Image => {
                let valid_asset = node
                    .image_asset
                    .as_deref()
                    .filter(|path| is_valid_asset_path(path))
                    .or_else(|| self.resolve_valid_fallback_asset(node, source_node_id));
                if let Some(asset) = valid_asset {
                    LayerJson::Image {
                        id,
                        x,
                        y,
                        width,
                        height,
                        asset: asset.to_owned(),
                    }
                } else {
                    self.warnings.push(format!(
                        "image layer `{id}` has no valid relative .png asset path; emitted rect fallback"
                    ));
                    LayerJson::Rect {
                        id,
                        x,
                        y,
                        width,
                        height,
                        fill: flatten_fills(&node.fills, self.tokens),
                        radius: extract_radius(&node.corner_radii),
                    }
                }
            }
            NodeKind::Ellipse
            | NodeKind::Vector
            | NodeKind::Star
            | NodeKind::Polygon
            | NodeKind::Line
            | NodeKind::BooleanOperation
            | NodeKind::Slice
            | NodeKind::Icon => {
                if let Some(asset) = self.resolve_valid_fallback_asset(node, source_node_id) {
                    LayerJson::Image {
                        id,
                        x,
                        y,
                        width,
                        height,
                        asset: asset.to_owned(),
                    }
                } else {
                    let radius = if node.kind == NodeKind::Ellipse {
                        let r = clamp_extent(width.min(height) / 2.0);
                        if r > 0.0 { Some(r) } else { None }
                    } else {
                        extract_radius(&node.corner_radii)
                    };
                    self.warnings.push(format!(
                        "node `{id}` ({:?}) is unsupported in v1; emitted rect fallback",
                        node.kind
                    ));
                    LayerJson::Rect {
                        id,
                        x,
                        y,
                        width,
                        height,
                        fill: flatten_fills(&node.fills, self.tokens),
                        radius,
                    }
                }
            }
            NodeKind::Frame
            | NodeKind::Group
            | NodeKind::Section
            | NodeKind::Component
            | NodeKind::ComponentSet
            | NodeKind::Instance
            | NodeKind::Document
            | NodeKind::Canvas => {
                unreachable!("container kinds are handled before project_leaf_layer")
            }
        }
    }
}
