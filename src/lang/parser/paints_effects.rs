use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;

use crate::error::DesignResult;
use crate::ir::{
    BlendMode, ColorRgba, Effect, EffectKind, GradientStop, HUE_METHODS, INTERPOLATION_SPACES,
    ImageFilters, ImageScaleMode, NodeKind, NodeRecord, PATTERN_ALIGNMENTS, PATTERN_TILES, Paint,
    PaintKind, PatternWords, PropertyValue, Stroke, TextData, Transform2D, UnknownEffectRaw,
    UnknownPaintRaw,
};
use crate::lang::lexer::{Token, TokenKind};

use super::Parser;
use super::gradient_angle::GradientTurn;
use super::primitives::{parse_blend_mode, token_desc};
use super::syntax::FillSyntax;

fn bind_solid_token(node: &mut NodeRecord, paint: &Paint, field: &str) {
    if let PaintKind::Solid {
        token_ref: Some(tok),
        ..
    } = &paint.kind
    {
        node.variable_bindings
            .fields
            .insert(field.to_owned(), tok.clone());
    }
}

fn with_first_stroke(node: &mut NodeRecord, f: impl FnOnce(&mut Stroke)) {
    if let Some(stroke) = node.strokes.first_mut() {
        f(stroke);
    } else {
        let mut stroke = Stroke::default();
        f(&mut stroke);
        node.strokes.push(stroke);
    }
}

impl<'a> Parser<'a> {
    pub(super) fn apply_paint_stroke_node_attr(
        &mut self,
        node: &mut NodeRecord,
        key: &str,
    ) -> DesignResult<bool> {
        match key {
            "fill" => {
                if let TokenKind::StyleRef(sref) = &self.peek().kind {
                    let sref = sref.clone();
                    self.advance();
                    node.style_refs.insert("fill".to_owned(), sref);
                } else if matches!(node.kind, NodeKind::Text | NodeKind::TextPath)
                    && matches!(&self.peek().kind, TokenKind::Ident(s) if s == "none")
                {
                    self.advance();
                    node.text.get_or_insert_with(TextData::default).no_fill = true;
                } else {
                    let paint = self.parse_inline_fill_value()?;
                    bind_solid_token(node, &paint, "fill");
                    node.fills.push(paint);
                }
            }
            "color" => {
                if matches!(node.kind, NodeKind::Text | NodeKind::TextPath) {
                    let text = node.text.get_or_insert_with(TextData::default);
                    if let Some(tok) = self.take_color_token() {
                        text.default_style.color_token = Some(tok.clone());
                        node.variable_bindings
                            .fields
                            .insert("text.color".to_owned(), tok);
                    } else {
                        text.default_style.color = Some(self.expect_color()?);
                    }
                } else {
                    let paint = self.parse_inline_fill_value()?;
                    bind_solid_token(node, &paint, "fill");
                    node.fills.push(paint);
                }
            }
            "stroke" => {
                if let TokenKind::StyleRef(sref) = &self.peek().kind {
                    let sref = sref.clone();
                    self.advance();
                    node.style_refs.insert("stroke".to_owned(), sref);
                } else {
                    let paint = self.parse_inline_fill_value()?;
                    bind_solid_token(node, &paint, "stroke");
                    with_first_stroke(node, |stroke| stroke.paint = paint);
                }
            }
            "stroke-width" | "stroke-weight" => {
                if !self.take_token_binding(node, "stroke_weight") {
                    let weight = self.expect_f32("stroke-width")?;
                    with_first_stroke(node, |stroke| stroke.weight = weight);
                }
            }
            "stroke-align" => {
                let align = self.parse_stroke_align()?;
                with_first_stroke(node, |stroke| stroke.align = align);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub(super) fn parse_inline_fill_value(&mut self) -> DesignResult<Paint> {
        if self.is_color_start() {
            let color = self.expect_color()?;
            return Ok(Paint {
                kind: PaintKind::Solid {
                    color,
                    token_ref: None,
                },
                ..Paint::default()
            });
        }
        if let Some(name) = self.take_color_token() {
            return Ok(Paint {
                kind: PaintKind::Solid {
                    color: ColorRgba::default(),
                    token_ref: Some(name),
                },
                ..Paint::default()
            });
        }
        let tok = self.peek().clone();
        Err(self.error_at(
            &tok,
            format!(
                "expected color or `$token` for fill, found `{}`",
                token_desc(&tok.kind)
            ),
            None,
        ))
    }

    fn parse_paint_head(&mut self, fill_syntax: Option<&mut FillSyntax>) -> DesignResult<Paint> {
        let mut paint = Paint::default();
        if self.is_color_start() {
            let start = self.peek().start_byte;
            paint.kind = PaintKind::Solid {
                color: self.expect_color()?,
                token_ref: None,
            };
            if let Some(fs) = fill_syntax {
                fs.color = Some(start..self.prev_end_byte());
                fs.is_token = false;
            }
            return Ok(paint);
        }
        let tok = self.peek().clone();
        if let Some(name) = self.take_color_token() {
            paint.kind = PaintKind::Solid {
                color: ColorRgba::default(),
                token_ref: Some(name),
            };
            if let Some(fs) = fill_syntax {
                fs.color = Some(tok.start_byte..tok.end_byte);
                fs.is_token = true;
            }
            return Ok(paint);
        }

        match &tok.kind {
            TokenKind::Ident(s) if s == "solid" => {
                self.advance();
                paint.kind = PaintKind::Solid {
                    color: ColorRgba::default(),
                    token_ref: None,
                };
            }
            TokenKind::Ident(s)
                if matches!(s.as_str(), "linear" | "radial" | "angular" | "diamond")
                    && self.peek_at(1).kind == TokenKind::LParen =>
            {
                let grad_kind = s.clone();
                self.advance();
                let stops = self.parse_gradient_stops()?;
                paint.kind = match grad_kind.as_str() {
                    "linear" => PaintKind::GradientLinear {
                        stops,
                        transform: Transform2D::identity(),
                        interpolation: Default::default(),
                    },
                    "radial" => PaintKind::GradientRadial {
                        stops,
                        transform: Transform2D::identity(),
                        interpolation: Default::default(),
                    },
                    "angular" => PaintKind::GradientAngular {
                        stops,
                        transform: Transform2D::identity(),
                        interpolation: Default::default(),
                    },
                    _ => PaintKind::GradientDiamond {
                        stops,
                        transform: Transform2D::identity(),
                        interpolation: Default::default(),
                    },
                };
            }
            TokenKind::Ident(s) if s == "image" => {
                self.advance();
                let asset_hash = self.expect_string("image asset hash")?;
                paint.kind = PaintKind::Image {
                    asset_hash,
                    scale_mode: ImageScaleMode::Fill,
                    image_transform: None,
                    scaling_factor: 1.0,
                    filters: None,
                    rotation: 0.0,
                };
            }
            TokenKind::Ident(s) if s == "video" => {
                self.advance();
                let video_hash = self.expect_string("video hash")?;
                paint.kind = PaintKind::Video {
                    video_hash,
                    poster_hash: None,
                };
            }
            TokenKind::Ident(s) if s == "pattern" => {
                self.advance();
                let raw = if matches!(self.peek().kind, TokenKind::StringLit(_)) {
                    let source = self.expect_string("pattern source")?;
                    PatternWords::new(source).into_raw()
                } else {
                    let (kiwi_bytes, metadata) = self.parse_unknown_raw_payload()?;
                    UnknownPaintRaw {
                        kiwi_bytes,
                        metadata,
                    }
                };
                paint.kind = PaintKind::Pattern { raw };
            }
            TokenKind::Ident(s) if s == "custom" => {
                self.advance();
                let kind = self.expect_string("custom paint kind")?;
                let (kiwi_bytes, metadata) = self.parse_unknown_raw_payload()?;
                paint.kind = PaintKind::Custom {
                    kind,
                    raw: UnknownPaintRaw {
                        kiwi_bytes,
                        metadata,
                    },
                };
            }
            _ => {
                return Err(self.error_at(
                    &tok,
                    format!("expected paint specification, found `{}`", token_desc(&tok.kind)),
                    Some("expected #hex, $token, solid, linear(...), radial(...), angular(...), diamond(...), or image \"...\""),
                ));
            }
        }

        Ok(paint)
    }

    fn parse_unknown_raw_payload(&mut self) -> DesignResult<(Vec<u8>, Option<PropertyValue>)> {
        if matches!(&self.peek().kind, TokenKind::Ident(s) if s == "kiwi") {
            self.advance();
            self.expect_token(TokenKind::LParen, "`(`")?;
            let b64_tok = self.peek().clone();
            let b64 = self.expect_string("base64 kiwi payload")?;
            self.expect_token(TokenKind::RParen, "`)`")?;
            let bytes = BASE64_STANDARD.decode(&b64).map_err(|err| {
                self.error_at(
                    &b64_tok,
                    format!("invalid base64 in kiwi(...): {err}"),
                    None,
                )
            })?;
            Ok((bytes, None))
        } else {
            let val_tok = self.peek().clone();
            let meta = self.parse_property_value()?;
            match meta {
                PropertyValue::Object(_) | PropertyValue::Null => Ok((Vec::new(), Some(meta))),
                _ => Err(self.error_at(
                    &val_tok,
                    format!(
                        "expected `kiwi(\"...\")`, object literal `{{...}}`, or `null` for raw payload, found `{}`",
                        token_desc(&val_tok.kind)
                    ),
                    Some("use `kiwi(\"<base64>\")` or a legacy object `{ ... }` / `null`"),
                )),
            }
        }
    }

    pub(super) fn parse_paint_body(
        &mut self,
        mut fill_syntax: Option<&mut FillSyntax>,
    ) -> DesignResult<Paint> {
        let paint_start = self.peek().start_byte;
        let mut paint = self.parse_paint_head(fill_syntax.as_deref_mut())?;
        let mut turned_by = None;
        while self.is_attr_start() {
            let key_tok = self.advance().clone();
            let key = self.expect_ident_str(&key_tok)?;
            self.expect_token(TokenKind::Eq, "`=`")?;
            if let Some(fs) = fill_syntax.as_deref_mut() {
                let is_solid = matches!(&paint.kind, PaintKind::Solid { .. });
                let val_start = self.peek().start_byte;
                let val_is_token = self.at_color_token();
                if !self.apply_paint_attr(&mut paint, &mut turned_by, &key, &key_tok)? {
                    return Err(self.error_at(
                        &key_tok,
                        format!("unknown paint attribute `{key}`"),
                        None,
                    ));
                }
                if is_solid && key == "color" {
                    if fs.color.is_some() || fs.is_token {
                        fs.color = None;
                        fs.is_token = fs.is_token || val_is_token;
                    } else {
                        fs.color = Some(val_start..self.prev_end_byte());
                        fs.is_token = val_is_token;
                    }
                } else if is_solid && key == "token" {
                    fs.color = None;
                    fs.is_token = true;
                }
            } else if !self.apply_paint_attr(&mut paint, &mut turned_by, &key, &key_tok)? {
                return Err(self.error_at(
                    &key_tok,
                    format!("unknown paint attribute `{key}`"),
                    None,
                ));
            }
        }
        if let Some(fs) = fill_syntax {
            fs.paint = paint_start..self.prev_end_byte();
        }
        Ok(paint)
    }

    /// `tile`, `scale`, `spacing`, `align-x` and `align-y` of a pattern whose source is named.
    fn apply_pattern_attr(&mut self, paint: &mut Paint, key: &str) -> DesignResult<bool> {
        let PaintKind::Pattern { raw } = &mut paint.kind else {
            return Ok(false);
        };
        let Some(mut words) = PatternWords::from_raw(raw) else {
            return Ok(false);
        };
        match key {
            "tile" => words.tile = self.expect_word("pattern tile", &PATTERN_TILES)?,
            "scale" => words.scale = self.expect_f32("pattern scale")?,
            "spacing" => {
                let spacing = self.parse_f32_array(2, "pattern spacing")?;
                words.spacing = [spacing[0], spacing[1]];
            }
            "align-x" => words.alignment[0] = self.expect_word("align-x", &PATTERN_ALIGNMENTS)?,
            "align-y" => words.alignment[1] = self.expect_word("align-y", &PATTERN_ALIGNMENTS)?,
            _ => return Ok(false),
        }
        *raw = words.into_raw();
        Ok(true)
    }

    fn apply_paint_attr(
        &mut self,
        paint: &mut Paint,
        turned_by: &mut Option<GradientTurn>,
        key: &str,
        key_tok: &Token,
    ) -> DesignResult<bool> {
        if self.apply_pattern_attr(paint, key)? {
            return Ok(true);
        }
        match key {
            "visible" => paint.visible = self.expect_bool("paint visible")?,
            "opacity" => paint.opacity = self.expect_f32("paint opacity")?,
            "blend" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("paint blend")?;
                paint.blend_mode = parse_blend_mode(&s).ok_or_else(|| {
                    self.error_at(&tok, format!("unknown blend mode `{s}`"), None)
                })?;
            }
            "color" => {
                if let PaintKind::Solid { color, token_ref } = &mut paint.kind {
                    if let Some(tok) = self.take_color_token() {
                        *token_ref = Some(tok);
                    } else {
                        *color = self.expect_color()?;
                    }
                } else {
                    return Err(self.error_at(
                        key_tok,
                        "`color` is only valid on solid paints",
                        None,
                    ));
                }
            }
            "token" => {
                if let PaintKind::Solid { token_ref, .. } = &mut paint.kind {
                    *token_ref = Some(self.expect_color_ref_string("paint token")?);
                } else {
                    return Err(self.error_at(
                        key_tok,
                        "`token` is only valid on solid paints",
                        None,
                    ));
                }
            }
            "angle" => self.apply_gradient_angle(paint, turned_by, key_tok)?,
            "transform" => {
                if paint.kind.interpolation().is_some() {
                    self.claim_gradient_turn(turned_by, GradientTurn::Transform, key_tok)?;
                }
                let t = self.parse_transform2d()?;
                match &mut paint.kind {
                    PaintKind::GradientLinear { transform, .. }
                    | PaintKind::GradientRadial { transform, .. }
                    | PaintKind::GradientAngular { transform, .. }
                    | PaintKind::GradientDiamond { transform, .. } => *transform = t,
                    PaintKind::Image {
                        image_transform, ..
                    } => *image_transform = Some(t),
                    _ => {
                        return Err(self.error_at(
                            key_tok,
                            "`transform` is only valid on gradient or image paints",
                            None,
                        ));
                    }
                }
            }
            "scale" => {
                if let PaintKind::Image { scale_mode, .. } = &mut paint.kind {
                    let tok = self.peek().clone();
                    let s = self.expect_ident("image scale mode")?;
                    *scale_mode = match s.as_str() {
                        "fill" => ImageScaleMode::Fill,
                        "fit" => ImageScaleMode::Fit,
                        "crop" => ImageScaleMode::Crop,
                        "tile" => ImageScaleMode::Tile,
                        _ => {
                            return Err(self.error_at(
                                &tok,
                                format!("unknown image scale mode `{s}`"),
                                Some("expected fill, fit, crop, or tile"),
                            ));
                        }
                    };
                } else {
                    return Err(self.error_at(
                        key_tok,
                        "`scale` is only valid on image paints",
                        None,
                    ));
                }
            }
            "scaling-factor" => {
                if let PaintKind::Image { scaling_factor, .. } = &mut paint.kind {
                    *scaling_factor = self.expect_f32("scaling-factor")?;
                } else {
                    return Err(self.error_at(
                        key_tok,
                        "`scaling-factor` is only valid on image paints",
                        None,
                    ));
                }
            }
            "interpolation" | "hue" => {
                let Some(mut own) = paint.kind.interpolation() else {
                    let message = format!("`{key}` is only valid on gradients");
                    return Err(self.error_at(key_tok, message, None));
                };
                if key == "hue" {
                    own.hue = self.expect_word("hue", &HUE_METHODS)?;
                } else {
                    own.space = self.expect_word("interpolation", &INTERPOLATION_SPACES)?;
                }
                if let Some(interpolation) = paint.kind.interpolation_mut() {
                    *interpolation = own;
                }
            }
            "rotation" => {
                let PaintKind::Image { rotation, .. } = &mut paint.kind else {
                    let message = "`rotation` is only valid on image paints";
                    return Err(self.error_at(key_tok, message, None));
                };
                *rotation = self.expect_f32("image rotation")?;
            }
            "filters" => {
                if let PaintKind::Image { filters, .. } = &mut paint.kind {
                    let vals = self.parse_f32_array(7, "image filters")?;
                    *filters = Some(ImageFilters {
                        exposure: vals[0],
                        contrast: vals[1],
                        saturation: vals[2],
                        temperature: vals[3],
                        tint: vals[4],
                        highlights: vals[5],
                        shadows: vals[6],
                    });
                } else {
                    return Err(self.error_at(
                        key_tok,
                        "`filters` is only valid on image paints",
                        None,
                    ));
                }
            }
            "poster" => {
                if let PaintKind::Video { poster_hash, .. } = &mut paint.kind {
                    *poster_hash = Some(self.expect_string("video poster")?);
                } else {
                    return Err(self.error_at(
                        key_tok,
                        "`poster` is only valid on video paints",
                        None,
                    ));
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn parse_gradient_stops(&mut self) -> DesignResult<Vec<GradientStop>> {
        self.expect_token(TokenKind::LParen, "`(`")?;
        let mut stops = Vec::new();
        while !self.is_eof() && self.peek().kind != TokenKind::RParen {
            let mut color = ColorRgba::default();
            let mut token_ref = None;

            if self.is_color_start() {
                color = self.expect_color()?;
                if self.is_attr_start() {
                    let key = self.advance().clone();
                    if self.expect_ident_str(&key)? != "token" {
                        let message = "a gradient stop has a color, `token=\"..\"` and a position";
                        return Err(self.error_at(&key, message, None));
                    }
                    self.expect_token(TokenKind::Eq, "`=`")?;
                    token_ref = Some(self.expect_color_ref_string("gradient stop token")?);
                }
            } else if let Some(token) = self.take_color_token() {
                token_ref = Some(token);
                if self.is_color_start() {
                    color = self.expect_color()?;
                }
            } else {
                let tok = self.peek().clone();
                return Err(self.error_at(
                    &tok,
                    "expected color or `$token` in gradient stop",
                    None,
                ));
            }

            let position = self.expect_f32("gradient stop position")?;
            stops.push(GradientStop {
                position,
                color,
                token_ref,
            });
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect_token(TokenKind::RParen, "`)`")?;
        Ok(stops)
    }

    pub(super) fn parse_stroke_directive(&mut self) -> DesignResult<Stroke> {
        let mut stroke = Stroke::default();
        let mut turned_by = None;
        if !self.is_attr_start() {
            if self.is_color_start() {
                stroke.paint.kind = PaintKind::Solid {
                    color: self.expect_color()?,
                    token_ref: None,
                };
            } else if let Some(name) = self.take_color_token() {
                stroke.paint.kind = PaintKind::Solid {
                    color: ColorRgba::default(),
                    token_ref: Some(name),
                };
            } else {
                let tok = self.peek().clone();
                match &tok.kind {
                    TokenKind::Ident(s)
                        if matches!(
                            s.as_str(),
                            "solid"
                                | "linear"
                                | "radial"
                                | "angular"
                                | "diamond"
                                | "image"
                                | "video"
                                | "pattern"
                                | "custom"
                        ) =>
                    {
                        stroke.paint = self.parse_paint_head(None)?;
                    }
                    _ => {}
                }
            }
        }

        while self.is_attr_start() {
            let key_tok = self.advance().clone();
            let key = self.expect_ident_str(&key_tok)?;
            self.expect_token(TokenKind::Eq, "`=`")?;
            match key.as_str() {
                "weight" | "width" => stroke.weight = self.expect_f32("stroke weight")?,
                "align" => stroke.align = self.parse_stroke_align()?,
                "cap" => stroke.cap = self.parse_stroke_cap()?,
                "join" => stroke.join = self.parse_stroke_join()?,
                "miter" => stroke.miter_limit = self.expect_f32("stroke miter limit")?,
                "dash" => stroke.dash_pattern = self.parse_f32_list("stroke dash")?,
                _ => {
                    if !self.apply_paint_attr(&mut stroke.paint, &mut turned_by, &key, &key_tok)? {
                        return Err(self.error_at(
                            &key_tok,
                            format!("unknown `stroke` attribute `{key}`"),
                            None,
                        ));
                    }
                }
            }
        }
        Ok(stroke)
    }

    pub(super) fn parse_effect_directive(
        &mut self,
        kw: &str,
        kw_tok: &Token,
    ) -> DesignResult<Effect> {
        let mut visible = true;
        let mut blend_mode = BlendMode::Normal;
        let mut color_token = None;
        let kind = match kw {
            "shadow" | "inner-shadow" => {
                let (mut color, mut offset_x, mut offset_y, mut radius, mut spread, mut behind) =
                    (ColorRgba::default(), 0.0f32, 0.0f32, 0.0f32, 0.0f32, false);
                while self.is_attr_start() {
                    let key_tok = self.advance().clone();
                    let key = self.expect_ident_str(&key_tok)?;
                    self.expect_token(TokenKind::Eq, "`=`")?;
                    match key.as_str() {
                        "x" => offset_x = self.expect_f32("shadow x")?,
                        "y" => offset_y = self.expect_f32("shadow y")?,
                        "blur" | "radius" => radius = self.expect_f32("shadow blur")?,
                        "spread" => spread = self.expect_f32("shadow spread")?,
                        "color" => match self.take_color_token() {
                            Some(token) => color_token = Some(token),
                            None => color = self.expect_color()?,
                        },
                        "color-token" => {
                            color_token = Some(self.parse_color_token_attr("shadow color token")?);
                        }
                        "behind" => behind = self.expect_bool("shadow behind")?,
                        _ if self.apply_common_effect_attr(
                            &key,
                            &mut visible,
                            &mut blend_mode,
                        )? => {}
                        _ => {
                            return Err(self.error_at(
                                &key_tok,
                                format!("unknown `{kw}` attribute `{key}`"),
                                None,
                            ));
                        }
                    }
                }
                if kw == "shadow" {
                    EffectKind::DropShadow {
                        color,
                        offset_x,
                        offset_y,
                        radius,
                        spread,
                        show_shadow_behind_node: behind,
                    }
                } else {
                    EffectKind::InnerShadow {
                        color,
                        offset_x,
                        offset_y,
                        radius,
                        spread,
                    }
                }
            }
            "blur" | "backdrop-blur" | "noise" | "texture" | "glass" => {
                self.parse_effect_in_words(kw, kw_tok, &mut visible, &mut blend_mode)?
            }
            "effect-exotic" => {
                let kind_name = self.expect_string("exotic effect kind")?;
                let (kiwi_bytes, metadata) = self.parse_unknown_raw_payload()?;
                while self.is_attr_start() {
                    let key_tok = self.advance().clone();
                    let key = self.expect_ident_str(&key_tok)?;
                    self.expect_token(TokenKind::Eq, "`=`")?;
                    if !self.apply_common_effect_attr(&key, &mut visible, &mut blend_mode)? {
                        return Err(self.error_at(
                            &key_tok,
                            format!("unknown `effect-exotic` attribute `{key}`"),
                            None,
                        ));
                    }
                }
                EffectKind::Exotic {
                    kind: kind_name,
                    raw: UnknownEffectRaw {
                        kiwi_bytes,
                        metadata,
                    },
                }
            }
            _ => return Err(self.error_at(kw_tok, format!("unknown effect `{kw}`"), None)),
        };
        Ok(Effect {
            visible,
            blend_mode,
            kind,
            color_token,
        })
    }

    pub(super) fn apply_common_effect_attr(
        &mut self,
        key: &str,
        visible: &mut bool,
        blend_mode: &mut BlendMode,
    ) -> DesignResult<bool> {
        match key {
            "visible" => *visible = self.expect_bool("effect visible")?,
            "blend" => *blend_mode = self.expect_blend_mode("effect blend")?,
            _ => return Ok(false),
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use crate::error::DesignError;
    use crate::ir::{EffectKind, NodeId, PaintKind, ParseMode, PropertyValue, StrokeAlign};
    use crate::lang::parser::parse_source;

    #[test]
    fn legacy_raw_payload_rejects_non_object_literals_and_accepts_object_or_null() {
        for bad_src in [
            "design \"Bad\" version=1 {\n  rect \"R\" id=\"r\" {\n    fill pattern 42\n  }\n}\n",
            "design \"Bad\" version=1 {\n  rect \"R\" id=\"r\" {\n    fill custom \"X\" \"str\"\n  }\n}\n",
            "design \"Bad\" version=1 {\n  rect \"R\" id=\"r\" {\n    fill pattern true\n  }\n}\n",
            "design \"Bad\" version=1 {\n  rect \"R\" id=\"r\" {\n    fill pattern [1, 2]\n  }\n}\n",
            "design \"Bad\" version=1 {\n  rect \"R\" id=\"r\" {\n    effect-exotic \"GLASS\" 123\n  }\n}\n",
        ] {
            let err = parse_source(bad_src, None, ParseMode::Strict).unwrap_err();
            assert!(matches!(err, DesignError::Parse(_)), "unexpected: {err:?}");
        }

        let ok_src = r#"
design "Ok" version=1 {
  rect "R" id="r" stroke-width=2 stroke-align=outside stroke=#112233 {
    fill pattern {"scale": 2.0}
    fill custom "FOO" null
    effect-exotic "GLASS" null
  }
}
"#;
        let parsed = parse_source(ok_src, None, ParseMode::Strict).expect("valid raw payloads");
        let node = &parsed.document.nodes[&NodeId::new("r")];
        assert_eq!(node.strokes.len(), 1);
        assert_eq!(node.strokes[0].weight, 2.0);
        assert_eq!(node.strokes[0].align, StrokeAlign::Outside);
        assert!(matches!(
            &node.fills[0].kind,
            PaintKind::Pattern { raw } if matches!(raw.metadata, Some(PropertyValue::Object(_)))
        ));
        assert!(matches!(
            &node.fills[1].kind,
            PaintKind::Custom { raw, .. } if matches!(raw.metadata, Some(PropertyValue::Null))
        ));
        assert!(matches!(
            &node.effects[0].kind,
            EffectKind::Exotic { raw, .. } if matches!(raw.metadata, Some(PropertyValue::Null))
        ));
    }
}
