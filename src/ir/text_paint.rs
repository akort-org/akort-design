use crate::ir::binding::{BindingField, effective_binding};
use crate::ir::node::{NodeKind, NodeRecord};
use crate::ir::paint::{ColorRgba, Paint, PaintKind};
use crate::ir::variable::{SharedStyle, SharedStyleKind};
use crate::ir::{AkDesignDocument, CapabilityDiagnostic, TextStyle, is_file_reference};
use crate::scene::tree::is_stroke_style_key;
use crate::variables::resolve::{normalize_token_key, resolve_alias_target};

use super::token_alpha::{TokenAlpha, authored_ref, split_ref};

const FILL_STYLE_SLOTS: [&str; 5] = ["fill", "fills", "fill_style", "fillStyle", "paint"];
const TEXT_STYLE_SLOTS: [&str; 4] = ["text", "text_style", "textStyle", "style"];
const CHANNEL_EPSILON: f32 = 1e-3;

/// Where a text node's default paint comes from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TextPaintSource<'a> {
    /// `node.fills` is non-empty, even if every paint is invisible.
    Fills(&'a [Paint]),
    /// A shared fill style supplies `paints` (doc-aware helper only); a `Fill(0)` binding still recolours the first solid.
    FillStyle {
        style_ref: &'a str,
        paints: &'a [Paint],
    },
    /// `bind fill $token` on a node without fills.
    FillToken(&'a str),
    Color(ColorRgba),
    ColorToken(&'a str),
    ColorWithToken {
        color: ColorRgba,
        token: &'a str,
    },
    /// A shared text style supplies the colour; holds the stored ref (doc-aware helper only).
    StyleRef(&'a str),
    /// `fill=none` and no other paint.
    NoFill,
    DefaultBlack,
}

/// Paint source of a node whose shared styles are already materialized (renderers); ignores `style_refs`.
pub fn node_text_paint_source(node: &NodeRecord) -> TextPaintSource<'_> {
    if !node.fills.is_empty() {
        return TextPaintSource::Fills(&node.fills);
    }
    if let Some(token) = fill_binding(node) {
        return TextPaintSource::FillToken(token);
    }
    match node_text_color(node) {
        (Some(color), Some(token)) => TextPaintSource::ColorWithToken { color, token },
        (None, Some(token)) => TextPaintSource::ColorToken(token),
        (Some(color), None) => TextPaintSource::Color(color),
        (None, None) if node.text.as_ref().is_some_and(|text| text.no_fill) => {
            TextPaintSource::NoFill
        }
        (None, None) => TextPaintSource::DefaultBlack,
    }
}

/// Whether an outline shows; such a text is hollow and not black if it states no paint.
pub(crate) fn has_visible_stroke(node: &NodeRecord) -> bool {
    let shows = |paint: &Paint| paint.visible && paint.opacity > 0.0;
    let mut strokes = node.strokes.iter();
    strokes.any(|stroke| shows(&stroke.paint) && stroke.weight > 0.0)
}

/// Paint source of a raw node; an unresolved style ref falls through because `variables::resolve` already rejects it.
pub fn text_paint_source<'a>(
    doc: &'a AkDesignDocument,
    node: &'a NodeRecord,
) -> TextPaintSource<'a> {
    if let Some((style_ref, paints)) = fill_style(doc, node) {
        return TextPaintSource::FillStyle { style_ref, paints };
    }
    let own = node_text_paint_source(node);
    match own {
        TextPaintSource::DefaultBlack if node.text.is_some() => {
            text_color_style_ref(doc, node).map_or(own, TextPaintSource::StyleRef)
        }
        _ => own,
    }
}

/// Rejects a text node whose explicit `fill=` and `color=` disagree; only the first paint counts, as in `.fig` import.
pub fn check_text_fill_color_conflict(
    doc: &AkDesignDocument,
    node: &NodeRecord,
) -> Result<(), String> {
    if !matches!(node.kind, NodeKind::Text | NodeKind::TextPath) {
        return Ok(());
    }
    let (color, color_token) = node_text_color(node);
    let color_desc = match (color, color_token) {
        (_, Some(token)) => token_label(token),
        (Some(color), None) => color.to_hex_string(),
        (None, None) => return Ok(()),
    };
    let fill = match explicit_fill(doc, node) {
        Ok(Some(fill)) => fill,
        Ok(None) => return Ok(()),
        Err(style_ref) => {
            let style = style_label(style_ref);
            return Err(format!(
                "text node `{}` references unknown fill style `{style}`; cannot verify `fill={style}` against `color={color_desc}`",
                node.id
            ));
        }
    };
    let agrees = match (fill.solid_color(), fill.token, color_token) {
        (FillColor::NotSolid, _, _) => false,
        (_, Some(fill_token), Some(color_token)) => tokens_equivalent(doc, fill_token, color_token),
        (
            FillColor::Literal {
                color: fill,
                opacity,
            },
            None,
            None,
        ) => color.is_some_and(|color| literals_agree(fill, opacity, color)),
        _ => false,
    };
    if agrees {
        return Ok(());
    }
    Err(format!(
        "text node `{}` has conflicting paint: {} vs `color={color_desc}`; remove one or make them match",
        node.id,
        fill.describe()
    ))
}

/// The same check for texts that came from a `.fig` file, as their ids show: Figma keeps the paint of a text beside a style that has changed since, so there it is no mistake.
pub(crate) fn stored_paint_conflict(
    doc: &AkDesignDocument,
    node: &NodeRecord,
) -> Option<CapabilityDiagnostic> {
    let conflict = check_text_fill_color_conflict(doc, node).err();
    let conflict = conflict.filter(|_| is_file_reference(node.id.as_str()))?;
    Some(CapabilityDiagnostic {
        code: "TextPaintDiffersFromStyle".to_owned(),
        node_id: Some(node.id.as_str().to_owned()),
        message: format!("{conflict}; the file states both, so both are kept and `fill` is drawn"),
    })
}

struct ExplicitFill<'a> {
    style_ref: Option<&'a str>,
    paint: Option<&'a Paint>,
    token: Option<&'a str>,
}

enum FillColor {
    Literal { color: ColorRgba, opacity: f32 },
    TokenOnly,
    NotSolid,
}

impl ExplicitFill<'_> {
    fn solid_color(&self) -> FillColor {
        match self.paint {
            None => FillColor::TokenOnly,
            Some(paint) => match &paint.kind {
                PaintKind::Solid { color, .. } => FillColor::Literal {
                    color: *color,
                    opacity: paint.opacity,
                },
                _ => FillColor::NotSolid,
            },
        }
    }

    fn describe(&self) -> String {
        let value = match (self.paint, self.token) {
            (Some(paint), token) => match (&paint.kind, token) {
                (PaintKind::Solid { .. }, Some(token)) => token_label(token),
                (PaintKind::Solid { color, .. }, None) => color.to_hex_string(),
                (kind, _) => paint_kind_label(kind).to_owned(),
            },
            (None, Some(token)) => token_label(token),
            (None, None) => "none".to_owned(),
        };
        match self.style_ref {
            Some(style_ref) => format!("`fill={}` ({value})", style_label(style_ref)),
            None => format!("`fill={value}`"),
        }
    }
}

fn explicit_fill<'a>(
    doc: &'a AkDesignDocument,
    node: &'a NodeRecord,
) -> Result<Option<ExplicitFill<'a>>, &'a str> {
    let binding = fill_binding(node);
    if let Some(unknown) = FILL_STYLE_SLOTS
        .iter()
        .filter_map(|slot| node.style_refs.get(*slot))
        .find(|style| find_style(doc, style).is_none() && !is_file_reference(style))
    {
        return Err(unknown);
    }
    // Shared fill styles overwrite `node.fills` when materialized, so check them before inline fills.
    if let Some((style_ref, paints)) = fill_style(doc, node)
        && let Some(paint) = paints.first()
    {
        // `apply_bindings_for_key` (resolve_occ.rs:519) applies bindings after styles, so a binding recolours the style's paint.
        return Ok(Some(ExplicitFill {
            style_ref: Some(style_ref),
            paint: Some(paint),
            token: binding.or_else(|| solid_token(paint)),
        }));
    }
    if let Some(paint) = node.fills.first() {
        return Ok(Some(ExplicitFill {
            style_ref: None,
            paint: Some(paint),
            token: solid_token(paint).or(binding),
        }));
    }
    Ok(binding.map(|token| ExplicitFill {
        style_ref: None,
        paint: None,
        token: Some(token),
    }))
}

fn fill_binding(node: &NodeRecord) -> Option<&str> {
    effective_binding(&node.variable_bindings.fields, BindingField::Fill(0))
}

fn node_text_color(node: &NodeRecord) -> (Option<ColorRgba>, Option<&str>) {
    let Some(text) = &node.text else {
        return (None, None);
    };
    // `resolve_node_bindings_with_diag` (variables/resolve/mod.rs:379) inserts bindings first, so they beat `color_token`.
    let token = effective_binding(&node.variable_bindings.fields, BindingField::TextColor)
        .or(text.default_style.color_token.as_deref());
    (text.default_style.color, token)
}

fn find_style<'a>(doc: &'a AkDesignDocument, style_ref: &str) -> Option<&'a SharedStyle> {
    let name = style_ref.strip_prefix('@').unwrap_or(style_ref);
    doc.styles
        .get(name)
        .or_else(|| doc.styles.values().find(|style| style.name == name))
}

fn fill_style<'a>(
    doc: &'a AkDesignDocument,
    node: &'a NodeRecord,
) -> Option<(&'a str, &'a [Paint])> {
    let with_paints = |style_ref: &'a String| -> Option<(&'a str, &'a SharedStyle)> {
        find_style(doc, style_ref)
            .filter(|style| !style.paints.is_empty())
            .map(|style| (style_ref.as_str(), style))
    };
    FILL_STYLE_SLOTS
        .iter()
        .filter_map(|slot| node.style_refs.get(*slot))
        .find_map(with_paints)
        .or_else(|| {
            // Any-slot paint style fallback, as in `apply_resolved_style_to_node` (resolve_occ.rs:221).
            node.style_refs
                .iter()
                .filter(|(slot, _)| !is_stroke_style_key(slot))
                .filter_map(|(_, style_ref)| with_paints(style_ref))
                .find(|(_, style)| style.kind == SharedStyleKind::Paint)
        })
        .map(|(style_ref, style)| (style_ref, style.paints.as_slice()))
}

fn text_color_style_ref<'a>(doc: &'a AkDesignDocument, node: &'a NodeRecord) -> Option<&'a str> {
    let with_text_style = |style_ref: &'a String| -> Option<(&'a str, &'a TextStyle)> {
        find_style(doc, style_ref)
            .and_then(|style| style.text_style.as_ref())
            .map(|text_style| (style_ref.as_str(), text_style))
    };
    // As in `apply_resolved_style_to_node` (resolve_occ.rs:293), the first text style is final even without a colour.
    let (style_ref, text_style) = TEXT_STYLE_SLOTS
        .iter()
        .filter_map(|slot| node.style_refs.get(*slot))
        .find_map(with_text_style)
        .or_else(|| node.style_refs.values().find_map(with_text_style))?;
    (text_style.color.is_some() || text_style.color_token.is_some()).then_some(style_ref)
}

fn solid_token(paint: &Paint) -> Option<&str> {
    match &paint.kind {
        PaintKind::Solid { token_ref, .. } => token_ref.as_deref(),
        _ => None,
    }
}

fn literals_agree(fill: ColorRgba, opacity: f32, color: ColorRgba) -> bool {
    let close = |a: f32, b: f32| (a - b).abs() <= CHANNEL_EPSILON;
    close(fill.r, color.r)
        && close(fill.g, color.g)
        && close(fill.b, color.b)
        && (close(fill.a, color.a) || close(fill.a * opacity, color.a))
}

fn lookup_variable_key<'a>(doc: &'a AkDesignDocument, raw: &str) -> Option<(&'a str, &'a str)> {
    let stripped = raw.trim().strip_prefix(['$', '@']).unwrap_or(raw.trim());
    if stripped.is_empty() {
        return None;
    }
    let norm = normalize_token_key(stripped);
    let mut best: Option<(usize, &str, &str)> = None;
    for (col_key, col) in &doc.collections {
        for prefix in [col_key.as_str(), col.name.as_str()] {
            if prefix.is_empty() {
                continue;
            }
            let Some(rest) = stripped
                .strip_prefix(prefix)
                .and_then(|s| s.strip_prefix('.').or_else(|| s.strip_prefix('/')))
            else {
                continue;
            };
            let rest_norm = normalize_token_key(rest);
            if let Some((vk, _)) = col.variables.iter().find(|(k, v)| {
                normalize_token_key(k) == rest_norm || normalize_token_key(&v.name) == rest_norm
            }) && best.is_none_or(|(len, _, _)| prefix.len() > len)
            {
                best = Some((prefix.len(), col_key.as_str(), vk.as_str()));
            }
        }
    }
    if let Some((_, ck, vk)) = best {
        return Some((ck, vk));
    }
    let mut bare: Option<(&str, &str)> = None;
    for (col_key, col) in &doc.collections {
        if let Some((vk, _)) = col
            .variables
            .iter()
            .find(|(k, v)| normalize_token_key(k) == norm || normalize_token_key(&v.name) == norm)
        {
            if bare.is_some() {
                return None;
            }
            bare = Some((col_key.as_str(), vk.as_str()));
        }
    }
    bare
}

/// Whether two resolved text colours represent the same paint source: identical variable identity
/// when either side is token-bound, or identical RGBA when both are literals.
pub(crate) fn same_text_color_source(
    doc: &AkDesignDocument,
    a: (ColorRgba, Option<&str>),
    b: (ColorRgba, Option<&str>),
) -> bool {
    match (a.1, b.1) {
        (Some(ta), Some(tb)) => {
            let Some((ta, tb)) = equally_faded(ta, tb) else {
                return false;
            };
            match (lookup_variable_key(doc, ta), lookup_variable_key(doc, tb)) {
                (Some(ka), Some(kb)) => ka == kb,
                _ => normalize_token_key(ta) == normalize_token_key(tb),
            }
        }
        (None, None) => a.0 == b.0,
        _ => false,
    }
}

/// The references without their alphas if those are the same; no alpha is 100%.
fn equally_faded<'a>(a: &'a str, b: &'a str) -> Option<(&'a str, &'a str)> {
    let (Ok((base_a, alpha_a)), Ok((base_b, alpha_b))) = (split_ref(a), split_ref(b)) else {
        return (a == b).then_some((a, b));
    };
    let factor = |alpha: Option<TokenAlpha>| alpha.map_or(1.0, TokenAlpha::factor);
    (factor(alpha_a) == factor(alpha_b)).then_some((base_a, base_b))
}

fn tokens_equivalent(doc: &AkDesignDocument, a: &str, b: &str) -> bool {
    let Some((a, b)) = equally_faded(a, b) else {
        return false;
    };
    if normalize_token_key(a) == normalize_token_key(b) {
        return true;
    }
    match (
        resolve_alias_target(doc, "", a),
        resolve_alias_target(doc, "", b),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn token_label(token: &str) -> String {
    authored_ref(token)
}

fn style_label(style_ref: &str) -> String {
    format!("@{}", style_ref.strip_prefix('@').unwrap_or(style_ref))
}

fn paint_kind_label(kind: &PaintKind) -> &'static str {
    match kind {
        PaintKind::Solid { .. } => "solid",
        PaintKind::GradientLinear { .. } => "linear gradient",
        PaintKind::GradientRadial { .. } => "radial gradient",
        PaintKind::GradientAngular { .. } => "angular gradient",
        PaintKind::GradientDiamond { .. } => "diamond gradient",
        PaintKind::Image { .. } => "image",
        PaintKind::Pattern { .. } => "pattern",
        PaintKind::Video { .. } => "video",
        PaintKind::Custom { .. } => "custom paint",
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::ir::{NodeId, TextData, Transform2D, VariableCollection, VariableDef};

    const RED: ColorRgba = rgba(1.0, 0.0, 0.0, 1.0);
    const BLUE: ColorRgba = rgba(0.0, 0.0, 1.0, 1.0);

    const fn rgba(r: f32, g: f32, b: f32, a: f32) -> ColorRgba {
        ColorRgba { r, g, b, a }
    }

    fn solid(color: ColorRgba) -> Paint {
        Paint {
            kind: PaintKind::Solid {
                color,
                token_ref: None,
            },
            ..Paint::default()
        }
    }

    fn token_paint(token: &str) -> Paint {
        Paint {
            kind: PaintKind::Solid {
                color: ColorRgba::default(),
                token_ref: Some(token.to_owned()),
            },
            ..Paint::default()
        }
    }

    fn gradient() -> Paint {
        Paint {
            kind: PaintKind::GradientLinear {
                stops: Vec::new(),
                transform: Transform2D::identity(),
                interpolation: Default::default(),
            },
            ..Paint::default()
        }
    }

    fn hidden(paint: Paint) -> Paint {
        Paint {
            visible: false,
            ..paint
        }
    }

    fn text_node(color: Option<ColorRgba>, token: Option<&str>, fills: Vec<Paint>) -> NodeRecord {
        let mut text = TextData::default();
        text.default_style.color = color;
        text.default_style.color_token = token.map(str::to_owned);
        NodeRecord {
            id: NodeId::new("label"),
            kind: NodeKind::Text,
            text: Some(text),
            fills,
            ..NodeRecord::default()
        }
    }

    fn with_binding(mut node: NodeRecord, field: &str, token: &str) -> NodeRecord {
        node.variable_bindings
            .fields
            .insert(field.to_owned(), token.to_owned());
        node
    }

    fn with_style(mut node: NodeRecord, slot: &str, style_ref: &str) -> NodeRecord {
        node.style_refs
            .insert(slot.to_owned(), style_ref.to_owned());
        node
    }

    fn paint_style(paints: Vec<Paint>) -> SharedStyle {
        SharedStyle {
            name: "Brand Paint".to_owned(),
            kind: SharedStyleKind::Paint,
            paints,
            ..SharedStyle::default()
        }
    }

    fn text_style(color: Option<ColorRgba>, token: Option<&str>) -> SharedStyle {
        SharedStyle {
            name: "Heading".to_owned(),
            kind: SharedStyleKind::Text,
            text_style: Some(TextStyle {
                color,
                color_token: token.map(str::to_owned),
                ..TextStyle::default()
            }),
            ..SharedStyle::default()
        }
    }

    fn doc_with(styles: Vec<(&str, SharedStyle)>) -> AkDesignDocument {
        let collection = VariableCollection {
            name: "Theme".to_owned(),
            variables: ["brand", "accent"]
                .into_iter()
                .map(|name| (name.to_owned(), VariableDef::default()))
                .collect(),
            ..VariableCollection::default()
        };
        AkDesignDocument {
            collections: BTreeMap::from([("theme".to_owned(), collection)]),
            styles: styles
                .into_iter()
                .map(|(key, style)| (key.to_owned(), style))
                .collect(),
            ..AkDesignDocument::default()
        }
    }

    fn check(node: &NodeRecord) -> Result<(), String> {
        check_text_fill_color_conflict(&doc_with(Vec::new()), node)
    }

    #[test]
    fn node_source_follows_precedence() {
        let bound = |node| with_binding(node, "fill", "brand");
        let fills = vec![solid(BLUE)];
        let node = bound(text_node(Some(RED), Some("accent"), fills.clone()));
        assert_eq!(
            node_text_paint_source(&node),
            TextPaintSource::Fills(&fills)
        );

        let node = bound(text_node(Some(RED), Some("accent"), Vec::new()));
        assert_eq!(
            node_text_paint_source(&node),
            TextPaintSource::FillToken("brand")
        );

        let node = text_node(Some(RED), Some("accent"), Vec::new());
        assert_eq!(
            node_text_paint_source(&node),
            TextPaintSource::ColorWithToken {
                color: RED,
                token: "accent"
            }
        );
        let node = text_node(None, Some("accent"), Vec::new());
        assert_eq!(
            node_text_paint_source(&node),
            TextPaintSource::ColorToken("accent")
        );
        let node = text_node(Some(RED), None, Vec::new());
        assert_eq!(node_text_paint_source(&node), TextPaintSource::Color(RED));
        let node = text_node(None, None, Vec::new());
        assert_eq!(node_text_paint_source(&node), TextPaintSource::DefaultBlack);
        assert_eq!(
            node_text_paint_source(&NodeRecord::default()),
            TextPaintSource::DefaultBlack
        );
    }

    #[test]
    fn no_fill_gives_way_to_every_stated_paint() {
        let unfilled = |mut node: NodeRecord| {
            node.text.get_or_insert_default().no_fill = true;
            node
        };
        let bare = unfilled(text_node(None, None, Vec::new()));
        assert_eq!(node_text_paint_source(&bare), TextPaintSource::NoFill);
        for painted in [
            text_node(Some(RED), None, Vec::new()),
            text_node(None, Some("brand"), Vec::new()),
            text_node(None, None, vec![solid(RED)]),
            with_binding(bare, "fill", "brand"),
        ] {
            let painted = unfilled(painted);
            assert_ne!(node_text_paint_source(&painted), TextPaintSource::NoFill);
        }
    }

    #[test]
    fn invisible_fills_stay_fills() {
        let fills = vec![hidden(solid(BLUE))];
        let node = text_node(Some(RED), None, fills.clone());
        assert_eq!(
            node_text_paint_source(&node),
            TextPaintSource::Fills(&fills)
        );
        assert_eq!(
            text_paint_source(&doc_with(Vec::new()), &node),
            TextPaintSource::Fills(&fills)
        );
    }

    #[test]
    fn text_color_binding_beats_differing_color_token() {
        let doc = doc_with(Vec::new());
        let node = with_binding(
            text_node(None, Some("accent"), Vec::new()),
            "text.color",
            "brand",
        );
        assert_eq!(
            node_text_paint_source(&node),
            TextPaintSource::ColorToken("brand")
        );
        assert_eq!(
            text_paint_source(&doc, &node),
            TextPaintSource::ColorToken("brand")
        );

        let node = with_binding(
            text_node(None, Some("accent"), vec![token_paint("brand")]),
            "text.color",
            "brand",
        );
        assert_eq!(check(&node), Ok(()));
    }

    #[test]
    fn node_source_ignores_style_refs() {
        let node = with_style(
            text_node(Some(RED), None, Vec::new()),
            "fill",
            "brand-paint",
        );
        assert_eq!(node_text_paint_source(&node), TextPaintSource::Color(RED));
    }

    #[test]
    fn fill_style_beats_everything_when_it_has_paints() {
        let paints = vec![solid(BLUE)];
        let doc = doc_with(vec![
            ("brand-paint", paint_style(paints.clone())),
            ("empty", paint_style(Vec::new())),
        ]);
        let raw = with_binding(
            text_node(Some(RED), Some("accent"), vec![solid(RED)]),
            "fill",
            "brand",
        );
        for style_ref in ["brand-paint", "@brand-paint", "Brand Paint"] {
            let node = with_style(raw.clone(), "fill", style_ref);
            assert_eq!(
                text_paint_source(&doc, &node),
                TextPaintSource::FillStyle {
                    style_ref,
                    paints: &paints
                }
            );
        }

        let own_fills = vec![solid(RED)];
        for style_ref in ["empty", "missing"] {
            let node = with_style(raw.clone(), "fill", style_ref);
            assert_eq!(
                text_paint_source(&doc, &node),
                TextPaintSource::Fills(&own_fills)
            );
        }

        let node = with_style(with_style(raw, "fill", "empty"), "paint", "brand-paint");
        assert_eq!(
            text_paint_source(&doc, &node),
            TextPaintSource::FillStyle {
                style_ref: "brand-paint",
                paints: &paints
            }
        );
    }

    #[test]
    fn paint_style_in_any_non_stroke_slot_is_a_fill_style() {
        let paints = vec![solid(BLUE)];
        let doc = doc_with(vec![("brand-paint", paint_style(paints.clone()))]);
        for slot in ["text", "style", "zz-custom"] {
            let node = with_style(text_node(Some(RED), None, Vec::new()), slot, "brand-paint");
            assert_eq!(
                text_paint_source(&doc, &node),
                TextPaintSource::FillStyle {
                    style_ref: "brand-paint",
                    paints: &paints
                }
            );
            assert!(check_text_fill_color_conflict(&doc, &node).is_err());
        }
        let node = with_style(
            text_node(Some(RED), None, Vec::new()),
            "stroke",
            "brand-paint",
        );
        assert_eq!(text_paint_source(&doc, &node), TextPaintSource::Color(RED));
        assert_eq!(check_text_fill_color_conflict(&doc, &node), Ok(()));
        let node = with_style(text_node(Some(RED), None, Vec::new()), "text", "missing");
        assert_eq!(check_text_fill_color_conflict(&doc, &node), Ok(()));
    }

    #[test]
    fn explicit_node_color_beats_text_style_colour() {
        let doc = doc_with(vec![
            ("heading", text_style(Some(BLUE), None)),
            ("tokened", text_style(None, Some("brand"))),
            ("plain", text_style(None, None)),
        ]);
        let styled = |color, token, slot, style_ref| {
            with_style(text_node(color, token, Vec::new()), slot, style_ref)
        };
        for style_ref in ["heading", "@heading", "tokened"] {
            let uncolored = styled(None, None, "text", style_ref);
            assert_eq!(
                text_paint_source(&doc, &uncolored),
                TextPaintSource::StyleRef(style_ref)
            );
            let colored = styled(Some(RED), None, "text", style_ref);
            assert_eq!(
                text_paint_source(&doc, &colored),
                TextPaintSource::Color(RED)
            );
        }
        let node = styled(None, None, "zz-custom", "heading");
        assert_eq!(
            text_paint_source(&doc, &node),
            TextPaintSource::StyleRef("heading")
        );
        let node = styled(Some(RED), None, "zz-custom", "heading");
        assert_eq!(text_paint_source(&doc, &node), TextPaintSource::Color(RED));

        let node = styled(None, Some("accent"), "text", "heading");
        assert_eq!(
            text_paint_source(&doc, &node),
            TextPaintSource::ColorToken("accent")
        );
        let node = styled(Some(RED), Some("accent"), "text", "heading");
        assert_eq!(
            text_paint_source(&doc, &node),
            TextPaintSource::ColorWithToken {
                color: RED,
                token: "accent"
            }
        );
        let node = with_binding(styled(Some(RED), None, "text", "heading"), "fill", "brand");
        assert_eq!(
            text_paint_source(&doc, &node),
            TextPaintSource::FillToken("brand")
        );

        for style_ref in ["plain", "missing"] {
            let node = styled(Some(RED), None, "text", style_ref);
            assert_eq!(text_paint_source(&doc, &node), TextPaintSource::Color(RED));
            let node = styled(None, None, "text", style_ref);
            assert_eq!(
                text_paint_source(&doc, &node),
                TextPaintSource::DefaultBlack
            );
        }
        let node = with_style(styled(Some(RED), None, "text", "plain"), "style", "heading");
        assert_eq!(text_paint_source(&doc, &node), TextPaintSource::Color(RED));
    }

    #[test]
    fn conflict_literals_compare_within_epsilon() {
        let near = rgba(0.9995, 0.0005, 0.0, 1.0);
        let far = rgba(0.99, 0.0, 0.0, 1.0);
        assert_eq!(check(&text_node(Some(RED), None, vec![solid(RED)])), Ok(()));
        assert_eq!(
            check(&text_node(Some(RED), None, vec![solid(near)])),
            Ok(())
        );
        assert!(check(&text_node(Some(RED), None, vec![solid(far)])).is_err());
        assert_eq!(
            check(&text_node(Some(RED), None, vec![solid(BLUE)])),
            Err("text node `label` has conflicting paint: `fill=#0000ff` vs `color=#ff0000`; remove one or make them match".to_owned())
        );
    }

    #[test]
    fn conflict_alpha_matches_raw_or_opacity_scaled() {
        let faded = Paint {
            opacity: 0.5,
            ..solid(RED)
        };
        for (alpha, ok) in [(1.0, true), (0.5, true), (0.75, false)] {
            let node = text_node(Some(rgba(1.0, 0.0, 0.0, alpha)), None, vec![faded.clone()]);
            assert_eq!(check(&node).is_ok(), ok, "alpha {alpha}");
        }
    }

    #[test]
    fn conflict_tokens_compare_by_identity() {
        for (fill, color) in [
            ("brand", "brand"),
            ("$brand", "brand"),
            ("theme.brand", "brand"),
            ("theme/brand", "$theme.brand"),
            ("Theme.brand", "brand"),
        ] {
            let node = text_node(Some(RED), Some(color), vec![token_paint(fill)]);
            assert_eq!(check(&node), Ok(()), "{fill} vs {color}");
        }
        let node = text_node(None, Some("accent"), vec![token_paint("brand")]);
        let err = check(&node).unwrap_err();
        assert!(err.contains("`fill=$brand` vs `color=$accent`"), "{err}");
    }

    #[test]
    fn conflict_one_sided_token_is_rejected() {
        let black = ColorRgba::default();
        let err = check(&text_node(Some(black), None, vec![token_paint("brand")])).unwrap_err();
        assert!(err.contains("`fill=$brand` vs `color=#000000`"), "{err}");
        let err = check(&text_node(None, Some("brand"), vec![solid(RED)])).unwrap_err();
        assert!(err.contains("`fill=#ff0000` vs `color=$brand`"), "{err}");
    }

    #[test]
    fn conflict_uses_fill_binding_as_the_fill_token() {
        let node =
            |color, token, fills| with_binding(text_node(color, token, fills), "fill", "brand");
        assert_eq!(check(&node(None, Some("brand"), vec![solid(RED)])), Ok(()));
        assert!(check(&node(Some(RED), None, vec![solid(RED)])).is_err());
        let own_token = vec![token_paint("accent")];
        assert_eq!(check(&node(None, Some("accent"), own_token)), Ok(()));
        assert_eq!(check(&node(None, Some("brand"), Vec::new())), Ok(()));
        assert!(check(&node(None, Some("accent"), Vec::new())).is_err());
        assert!(check(&node(Some(RED), None, Vec::new())).is_err());
    }

    #[test]
    fn conflict_fill_style_match_conflict_and_unknown() {
        let doc = doc_with(vec![
            ("red", paint_style(vec![solid(RED), gradient()])),
            ("tokened", paint_style(vec![token_paint("brand")])),
            ("empty", paint_style(Vec::new())),
        ]);
        let check_style = |color, token, style_ref| {
            let node = with_style(text_node(color, token, Vec::new()), "fill", style_ref);
            check_text_fill_color_conflict(&doc, &node)
        };
        assert_eq!(check_style(Some(RED), None, "red"), Ok(()));
        assert_eq!(check_style(None, Some("theme.brand"), "tokened"), Ok(()));
        assert_eq!(check_style(Some(RED), None, "empty"), Ok(()));
        let err = check_style(Some(BLUE), None, "red").unwrap_err();
        assert!(
            err.contains("`fill=@red` (#ff0000) vs `color=#0000ff`"),
            "{err}"
        );
        let err = check_style(Some(RED), None, "missing").unwrap_err();
        assert!(err.contains("unknown fill style `@missing`"), "{err}");
        assert_eq!(check_style(None, None, "missing"), Ok(()));
    }

    #[test]
    fn conflict_fill_binding_recolours_the_fill_style() {
        let doc = doc_with(vec![("red", paint_style(vec![solid(RED)]))]);
        let node = |color, token| {
            let node = with_style(text_node(color, token, Vec::new()), "fill", "red");
            with_binding(node, "fill", "brand")
        };
        assert_eq!(
            check_text_fill_color_conflict(&doc, &node(None, Some("brand"))),
            Ok(())
        );
        assert!(check_text_fill_color_conflict(&doc, &node(Some(RED), None)).is_err());
    }

    #[test]
    fn conflict_compares_only_the_first_paint() {
        let imported = vec![solid(RED), solid(BLUE), gradient()];
        assert_eq!(check(&text_node(Some(RED), None, imported)), Ok(()));
        let err = check(&text_node(Some(RED), None, vec![gradient(), solid(RED)])).unwrap_err();
        assert!(err.contains("`fill=linear gradient`"), "{err}");
        assert_eq!(
            check(&text_node(Some(RED), None, vec![hidden(solid(RED))])),
            Ok(())
        );
        assert!(check(&text_node(Some(RED), None, vec![hidden(solid(BLUE))])).is_err());
    }

    #[test]
    fn conflict_needs_an_explicit_color_on_a_text_node() {
        let doc = doc_with(vec![("heading", text_style(Some(RED), None))]);
        let node = with_style(text_node(None, None, vec![solid(BLUE)]), "text", "heading");
        assert_eq!(check_text_fill_color_conflict(&doc, &node), Ok(()));
        assert_eq!(check(&text_node(Some(RED), None, Vec::new())), Ok(()));

        let mut node = text_node(Some(RED), None, vec![solid(BLUE)]);
        node.kind = NodeKind::TextPath;
        assert!(check(&node).is_err());
        node.kind = NodeKind::Rectangle;
        assert_eq!(check(&node), Ok(()));
        node.kind = NodeKind::Text;
        node.text = None;
        assert_eq!(check(&node), Ok(()));
    }

    #[test]
    fn conflict_shared_fill_style_wins_over_shadowed_inline_fill() {
        let brand = ColorRgba::from_hex("#112288").expect("brand");
        let doc = doc_with(vec![("brand", paint_style(vec![solid(brand)]))]);
        let matching = with_style(
            text_node(Some(brand), None, vec![solid(RED)]),
            "fill",
            "brand",
        );
        assert_eq!(check_text_fill_color_conflict(&doc, &matching), Ok(()));

        let shadowed = with_style(
            text_node(Some(RED), None, vec![solid(RED)]),
            "fill",
            "brand",
        );
        let err = check_text_fill_color_conflict(&doc, &shadowed).unwrap_err();
        assert!(err.contains("`fill=@brand`"), "{err}");

        let unknown = with_style(
            text_node(Some(RED), None, vec![solid(RED)]),
            "fill",
            "missing",
        );
        let err = check_text_fill_color_conflict(&doc, &unknown).unwrap_err();
        assert!(err.contains("unknown fill style `@missing`"), "{err}");
    }
}
