use std::collections::BTreeMap;

use crate::error::DesignResult;
use crate::ir::{
    ComponentPropDef, ComponentPropType, EllipseArc, InstanceOverride, LayerFontOverride,
    LayerOverride, LayerPaddingOverride, LayerSizingOverride, LayerSpacingOverride,
    LayerTextBoxOverride, NodeId, OverrideValue, PropertyValue, SizingMode, TextGrowth,
};
use crate::lang::lexer::TokenKind;

use super::Parser;
use super::primitives::token_desc;
use super::syntax::{OverrideSyntax, StatementKind};

const LAYER_KEYS_HINT: &str = "supported attributes: name, locked, lock-ratio, aspect-ratio, layout-guides, export, arc, stroke-weight, pt, pr, pb, pl, gap, row-gap, w, h, font, font-style, font-weight, italic, font-size, line-height, letter-spacing, auto-resize, truncate, max-lines, align, align-v, list, link, link-to, link-new-tab";

impl<'a> Parser<'a> {
    pub(super) fn parse_component_prop(&mut self) -> DesignResult<ComponentPropDef> {
        let name = self.expect_ident_or_string("component prop name")?;
        let mut prop_type = ComponentPropType::Boolean;
        let mut default_value = PropertyValue::Null;
        let mut variant_options = Vec::new();

        while self.is_attr_start() {
            let key_tok = self.advance().clone();
            let key = self.expect_ident_str(&key_tok)?;
            self.expect_token(TokenKind::Eq, "`=`")?;
            match key.as_str() {
                "type" => {
                    let tok = self.peek().clone();
                    let s = self.expect_ident("prop type")?;
                    prop_type = match s.as_str() {
                        "boolean" | "bool" => ComponentPropType::Boolean,
                        "text" | "string" => ComponentPropType::Text,
                        "instance-swap" => ComponentPropType::InstanceSwap,
                        "variant" => ComponentPropType::Variant,
                        _ => {
                            return Err(self.error_at(
                                &tok,
                                format!("unknown component prop type `{s}`"),
                                Some("expected boolean, text, instance-swap, or variant"),
                            ));
                        }
                    };
                }
                "default" => {
                    default_value = self.parse_property_value()?;
                }
                "options" => {
                    variant_options = self.parse_string_array("variant options")?;
                }
                _ => {
                    return Err(self.error_at(
                        &key_tok,
                        format!("unknown `prop` attribute `{key}`"),
                        Some("supported attributes: type, default, options"),
                    ));
                }
            }
        }

        Ok(ComponentPropDef {
            name,
            prop_type,
            default_value,
            variant_options,
        })
    }

    pub(super) fn parse_instance_override(
        &mut self,
        override_syntax: Option<&mut OverrideSyntax>,
    ) -> DesignResult<InstanceOverride> {
        let start_tok = self.peek().clone();
        let target_path = self.expect_ident_or_string("override target path")?;

        if self.peek().kind == TokenKind::Eq {
            self.advance();
            let val_start = self.peek().start_byte;
            let val = self.parse_property_value()?;
            if let Some(ov_syn) = override_syntax {
                ov_syn.target_path = target_path.clone();
                ov_syn.key = None;
                ov_syn.value = Some(val_start..self.prev_end_byte());
            }
            return Ok(InstanceOverride {
                target_path,
                value: OverrideValue::Property(val),
            });
        }

        if self.peek().kind == TokenKind::LBrace {
            let block_start = self.peek().start_byte;
            self.open_statement_block();
            self.advance();
            self.enter_depth()?;
            let mut paints = Vec::new();
            while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
                self.open_statement(StatementKind::Directive);
                self.number_statement("fill", paints.len());
                let dtok = self.peek().clone();
                let dkw = self.expect_ident("override directive")?;
                if dkw != "fill" {
                    return Err(self.error_at(
                        &dtok,
                        format!("expected `fill` in override block, found `{dkw}`"),
                        None,
                    ));
                }
                paints.push(self.parse_paint_body(None)?);
                self.close_statement();
            }
            self.leave_depth();
            let rbrace_end = self.expect_token(TokenKind::RBrace, "`}`")?.end_byte;
            self.close_statement_block();
            if let Some(ov_syn) = override_syntax {
                ov_syn.target_path = target_path.clone();
                ov_syn.key = None;
                ov_syn.value = Some(block_start..rbrace_end);
            }
            return Ok(InstanceOverride {
                target_path,
                value: OverrideValue::Fills(paints),
            });
        }

        if matches!(&self.peek().kind, TokenKind::Ident(s) if s == "stroke-paints")
            && self.peek_at(1).kind == TokenKind::LBrace
        {
            self.advance();
            let block_start = self.peek().start_byte;
            self.open_statement_block();
            self.advance();
            self.enter_depth()?;
            let mut paints = Vec::new();
            while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
                self.open_statement(StatementKind::Directive);
                self.number_statement("fill", paints.len());
                let dtok = self.peek().clone();
                let dkw = self.expect_ident("override stroke-paints directive")?;
                if dkw != "fill" && dkw != "paint" {
                    return Err(self.error_at(
                        &dtok,
                        format!(
                            "expected `fill` or `paint` in `stroke-paints` override block, found `{dkw}`"
                        ),
                        None,
                    ));
                }
                paints.push(self.parse_paint_body(None)?);
                self.close_statement();
            }
            self.leave_depth();
            let rbrace_end = self.expect_token(TokenKind::RBrace, "`}`")?.end_byte;
            self.close_statement_block();
            if let Some(ov_syn) = override_syntax {
                ov_syn.target_path = target_path.clone();
                ov_syn.key = Some("stroke-paints".to_owned());
                ov_syn.value = Some(block_start..rbrace_end);
            }
            return Ok(InstanceOverride {
                target_path,
                value: OverrideValue::StrokePaints(paints),
            });
        }

        if matches!(&self.peek().kind, TokenKind::Ident(s) if s == "layer")
            && self.peek_at(1).kind == TokenKind::LBrace
        {
            self.advance();
            let block_start = self.peek().start_byte;
            let layer = self.parse_layer_override()?;
            if let Some(ov_syn) = override_syntax {
                ov_syn.target_path = target_path.clone();
                ov_syn.key = Some("layer".to_owned());
                ov_syn.value = Some(block_start..self.prev_end_byte());
            }
            return Ok(InstanceOverride {
                target_path,
                value: OverrideValue::Layer(Box::new(layer)),
            });
        }

        if !self.is_attr_start() {
            return Err(self.error_at(
                &start_tok,
                "expected override value (`text=`, `icon=`, `image=`, `visible=`, `fill=`, `color=`, `stroke=`, `stroke-paints=`, `component=`, `opacity=`, `size=`, `prop=`, `{ ... }`, `stroke-paints { ... }`, or `layer { ... }`)",
                None,
            ));
        }

        let key_tok = self.advance().clone();
        let key = self.expect_ident_str(&key_tok)?;
        self.expect_token(TokenKind::Eq, "`=`")?;
        let val_start = self.peek().start_byte;
        let value = match key.as_str() {
            "text" => OverrideValue::Text(self.expect_string("override text")?),
            "icon" => OverrideValue::Icon(self.expect_string("override icon")?),
            "image" => OverrideValue::ImageAsset(self.expect_string("override image")?),
            "visible" => OverrideValue::Visible(self.expect_bool("override visible")?),
            "fill" => {
                if matches!(&self.peek().kind, TokenKind::Ident(s) if s == "none") {
                    self.advance();
                    OverrideValue::Fills(Vec::new())
                } else {
                    OverrideValue::Fills(vec![self.parse_inline_fill_value()?])
                }
            }
            // The colour of a text, which is its fill; `fmt` writes `fill=`.
            "color" => OverrideValue::Fills(vec![self.parse_inline_fill_value()?]),
            "component" => OverrideValue::ComponentSwap(NodeId::new(
                self.expect_ident_or_string("override component")?,
            )),
            "stroke" => OverrideValue::StrokePaints(vec![self.parse_inline_fill_value()?]),
            "stroke-paints" => {
                self.expect_token(TokenKind::LBracket, "`[`")?;
                self.expect_token(TokenKind::RBracket, "`]`")?;
                OverrideValue::StrokePaints(Vec::new())
            }
            "opacity" => OverrideValue::Opacity(self.expect_f32("override opacity")?),
            "size" => {
                let vals = self.parse_f32_array(2, "override size")?;
                OverrideValue::Size {
                    width: vals[0],
                    height: vals[1],
                }
            }
            "prop" => OverrideValue::Property(self.parse_property_value()?),
            _ => {
                return Err(self.error_at(
                    &key_tok,
                    format!("unknown `override` attribute `{key}`"),
                    Some(
                        "expected text, icon, image, visible, fill, color, stroke, stroke-paints, component, opacity, size, or prop",
                    ),
                ));
            }
        };

        if let Some(ov_syn) = override_syntax {
            ov_syn.target_path = target_path.clone();
            // An edit looks for the paint under `fill`, whichever word the text uses.
            ov_syn.key = Some(if key == "color" {
                "fill".to_owned()
            } else {
                key
            });
            ov_syn.value = Some(val_start..self.prev_end_byte());
        }

        Ok(InstanceOverride { target_path, value })
    }

    fn parse_layer_override(&mut self) -> DesignResult<LayerOverride> {
        self.expect_token(TokenKind::LBrace, "`{`")?;
        self.enter_depth()?;
        let mut layer = LayerOverride::default();
        while self.peek().kind != TokenKind::RBrace {
            let key_tok = self.peek().clone();
            let is_export = matches!(&key_tok.kind, TokenKind::Ident(word) if word == "export");
            if is_export && !self.is_attr_start() {
                self.advance();
                let preset = self.parse_export_preset()?;
                layer.exports.get_or_insert_default().push(preset);
                continue;
            }
            if !self.is_attr_start() {
                return Err(self.error_at(
                    &key_tok,
                    format!(
                        "expected `key=value` or `}}` in `layer` override block, found `{}`",
                        token_desc(&key_tok.kind)
                    ),
                    Some(LAYER_KEYS_HINT),
                ));
            }
            self.advance();
            let key = self.expect_ident_str(&key_tok)?;
            self.expect_token(TokenKind::Eq, "`=`")?;
            match key.as_str() {
                "name" => layer.name = Some(self.expect_string("layer name")?.into()),
                "locked" => layer.locked = Some(self.expect_bool("locked")?),
                "layout-guides" | "export" => {
                    let tok = self.peek().clone();
                    if self.expect_ident("`none`")? != "none" {
                        let message = format!("`{key}` can only be `none` in an override");
                        return Err(self.error_at(&tok, message, None));
                    }
                    if key == "export" {
                        layer.exports = Some(Vec::new());
                    } else {
                        layer.clears_guides = true;
                    }
                }
                "lock-ratio" => {
                    layer.proportions.get_or_insert_default().locked =
                        Some(self.expect_bool("lock-ratio")?);
                }
                "aspect-ratio" => {
                    layer.proportions.get_or_insert_default().ratio =
                        Some(self.parse_ratio_override()?);
                }
                "arc" => {
                    let vals = self.parse_f32_array(3, "arc")?;
                    layer.arc_data = Some(EllipseArc {
                        start_angle: vals[0],
                        end_angle: vals[1],
                        inner_radius: vals[2],
                    });
                }
                "stroke-weight" => layer.stroke_weight = Some(self.expect_f32("stroke-weight")?),
                "pt" => {
                    layer
                        .padding
                        .get_or_insert_with(LayerPaddingOverride::default)
                        .top = Some(self.expect_f32("padding top")?);
                }
                "pr" => {
                    layer
                        .padding
                        .get_or_insert_with(LayerPaddingOverride::default)
                        .right = Some(self.expect_f32("padding right")?);
                }
                "pb" => {
                    layer
                        .padding
                        .get_or_insert_with(LayerPaddingOverride::default)
                        .bottom = Some(self.expect_f32("padding bottom")?);
                }
                "pl" => {
                    layer
                        .padding
                        .get_or_insert_with(LayerPaddingOverride::default)
                        .left = Some(self.expect_f32("padding left")?);
                }
                "gap" => {
                    layer
                        .spacing
                        .get_or_insert_with(LayerSpacingOverride::default)
                        .gap = Some(self.expect_f32("gap")?);
                }
                "row-gap" => {
                    layer
                        .spacing
                        .get_or_insert_with(LayerSpacingOverride::default)
                        .counter_axis = Some(self.expect_f32("row-gap")?);
                }
                "w" => {
                    layer
                        .sizing
                        .get_or_insert_with(LayerSizingOverride::default)
                        .horizontal = Some(self.parse_layer_sizing_mode()?);
                }
                "h" => {
                    layer
                        .sizing
                        .get_or_insert_with(LayerSizingOverride::default)
                        .vertical = Some(self.parse_layer_sizing_mode()?);
                }
                "font" => {
                    layer
                        .font
                        .get_or_insert_with(LayerFontOverride::default)
                        .family = Some(self.expect_string("font family")?);
                }
                "font-style" => {
                    layer
                        .font
                        .get_or_insert_with(LayerFontOverride::default)
                        .style = Some(self.expect_string("font style")?);
                }
                "font-weight" => {
                    layer
                        .font
                        .get_or_insert_with(LayerFontOverride::default)
                        .weight = Some(self.parse_layer_font_weight()?);
                }
                "italic" => {
                    layer
                        .font
                        .get_or_insert_with(LayerFontOverride::default)
                        .italic = Some(self.expect_bool("italic")?);
                }
                "font-size" => {
                    layer
                        .font
                        .get_or_insert_with(LayerFontOverride::default)
                        .size = Some(self.expect_f32("font size")?);
                }
                "line-height" => {
                    layer
                        .font
                        .get_or_insert_with(LayerFontOverride::default)
                        .line_height = Some(self.parse_line_height()?);
                }
                "letter-spacing" => {
                    layer
                        .font
                        .get_or_insert_with(LayerFontOverride::default)
                        .letter_spacing = Some(self.parse_letter_spacing()?);
                }
                "auto-resize" | "truncate" | "max-lines" | "align" | "align-v" | "list" => {
                    self.parse_layer_text_box(&key, layer.text_box.get_or_insert_default())?;
                }
                "link" | "link-to" | "link-new-tab" => {
                    self.parse_link_word(&key, &key_tok)?;
                }
                _ => {
                    return Err(self.error_at(
                        &key_tok,
                        format!("unknown `layer` override attribute `{key}`"),
                        Some(LAYER_KEYS_HINT),
                    ));
                }
            }
        }
        layer.link = self.take_link(None)?;
        self.leave_depth();
        self.expect_token(TokenKind::RBrace, "`}`")?;
        Ok(layer)
    }

    fn parse_layer_text_box(
        &mut self,
        key: &str,
        text_box: &mut LayerTextBoxOverride,
    ) -> DesignResult<()> {
        match key {
            "truncate" => text_box.truncates = Some(self.expect_bool("truncate")?),
            "max-lines" => text_box.max_lines = Some(self.expect_u32("max-lines")?),
            "list" => {
                text_box.list = Some(self.parse_list()?);
                // The text belongs to the component; its lines are not known here.
                self.list_entries = 0;
            }
            "align" => text_box.align = Some(self.parse_text_align()?),
            "align-v" => text_box.align_vertical = Some(self.parse_text_align_vertical()?),
            _ => {
                let tok = self.peek().clone();
                let s = self.expect_ident("text auto-resize")?;
                text_box.growth = Some(match s.as_str() {
                    "none" => TextGrowth::None,
                    "width-and-height" => TextGrowth::WidthAndHeight,
                    "height" => TextGrowth::Height,
                    _ => {
                        return Err(self.error_at(
                            &tok,
                            format!("unknown auto-resize `{s}` in a `layer` override"),
                            Some("expected none, width-and-height or height; cut texts are stated with truncate"),
                        ));
                    }
                });
            }
        }
        Ok(())
    }

    fn parse_layer_sizing_mode(&mut self) -> DesignResult<SizingMode> {
        let tok = self.peek().clone();
        let s = self.expect_ident("sizing mode (fixed, hug, or fill)")?;
        match s.as_str() {
            "fixed" => Ok(SizingMode::Fixed),
            "hug" => Ok(SizingMode::Hug),
            "fill" => Ok(SizingMode::Fill),
            _ => Err(self.error_at(
                &tok,
                format!("unknown sizing mode `{s}`"),
                Some("expected fixed, hug, or fill"),
            )),
        }
    }

    fn parse_layer_font_weight(&mut self) -> DesignResult<u16> {
        let tok = self.peek().clone();
        let weight = self.expect_u32("font weight")?;
        u16::try_from(weight).map_err(|_| {
            self.error_at(
                &tok,
                format!("font weight `{weight}` is out of range"),
                Some("expected an integer from 0 to 65535"),
            )
        })
    }

    pub(super) fn parse_property_value(&mut self) -> DesignResult<PropertyValue> {
        let tok = self.peek().clone();
        match &tok.kind {
            TokenKind::StringLit(s) => {
                let s = s.clone();
                self.advance();
                Ok(PropertyValue::String(s))
            }
            TokenKind::Number(n) => {
                let n = *n;
                self.advance();
                let raw = &self.source[tok.start_byte..tok.end_byte];
                if !raw.contains(['.', 'e', 'E']) {
                    if let Ok(u) = raw.parse::<u64>() {
                        return Ok(PropertyValue::Uint(u));
                    }
                    if let Ok(i) = raw.parse::<i64>() {
                        return Ok(PropertyValue::Int(i));
                    }
                }
                if n.is_finite() {
                    Ok(PropertyValue::Float(n))
                } else {
                    Err(self.error_at(&tok, "non-finite JSON number", None))
                }
            }
            TokenKind::Ident(s) if s == "true" => {
                self.advance();
                Ok(PropertyValue::Bool(true))
            }
            TokenKind::Ident(s) if s == "false" => {
                self.advance();
                Ok(PropertyValue::Bool(false))
            }
            TokenKind::Ident(s) if s == "null" => {
                self.advance();
                Ok(PropertyValue::Null)
            }
            TokenKind::LBracket => {
                self.advance();
                self.enter_depth()?;
                let mut items = Vec::new();
                while !self.is_eof() && self.peek().kind != TokenKind::RBracket {
                    items.push(self.parse_property_value()?);
                    if self.peek().kind == TokenKind::Comma {
                        self.advance();
                    } else {
                        break;
                    }
                }
                self.leave_depth();
                self.expect_token(TokenKind::RBracket, "`]`")?;
                Ok(PropertyValue::Array(items))
            }
            TokenKind::LBrace => {
                self.advance();
                self.enter_depth()?;
                let mut map = BTreeMap::new();
                while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
                    let k = self.expect_ident_or_string("object key")?;
                    if matches!(self.peek().kind, TokenKind::Colon | TokenKind::Eq) {
                        self.advance();
                    } else {
                        let t = self.peek().clone();
                        return Err(self.error_at(
                            &t,
                            "expected `:` or `=` in object literal",
                            None,
                        ));
                    }
                    let v = self.parse_property_value()?;
                    map.insert(k, v);
                    if self.peek().kind == TokenKind::Comma {
                        self.advance();
                    } else {
                        break;
                    }
                }
                self.leave_depth();
                self.expect_token(TokenKind::RBrace, "`}`")?;
                Ok(PropertyValue::Object(map))
            }
            _ => Err(self.error_at(
                &tok,
                format!("expected JSON value, found `{}`", token_desc(&tok.kind)),
                None,
            )),
        }
    }
}
