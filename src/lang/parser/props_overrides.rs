use std::collections::BTreeMap;

use crate::error::DesignResult;
use crate::ir::{
    ComponentPropDef, ComponentPropType, InstanceOverride, NodeId, OverrideValue, PropertyValue,
};
use crate::lang::lexer::TokenKind;

use super::Parser;
use super::primitives::token_desc;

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

    pub(super) fn parse_instance_override(&mut self) -> DesignResult<InstanceOverride> {
        let start_tok = self.peek().clone();
        let target_path = self.expect_ident_or_string("override target path")?;

        if self.peek().kind == TokenKind::Eq {
            self.advance();
            let val = self.parse_property_value()?;
            return Ok(InstanceOverride {
                target_path,
                value: OverrideValue::Property(val),
            });
        }

        if self.peek().kind == TokenKind::LBrace {
            self.advance();
            self.enter_depth()?;
            let mut paints = Vec::new();
            while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
                let dtok = self.peek().clone();
                let dkw = self.expect_ident("override directive")?;
                if dkw != "fill" {
                    return Err(self.error_at(
                        &dtok,
                        format!("expected `fill` in override block, found `{dkw}`"),
                        None,
                    ));
                }
                paints.push(self.parse_paint_body()?);
            }
            self.leave_depth();
            self.expect_token(TokenKind::RBrace, "`}`")?;
            return Ok(InstanceOverride {
                target_path,
                value: OverrideValue::Fills(paints),
            });
        }

        if matches!(&self.peek().kind, TokenKind::Ident(s) if s == "stroke-paints")
            && self.peek_at(1).kind == TokenKind::LBrace
        {
            self.advance();
            self.advance();
            self.enter_depth()?;
            let mut paints = Vec::new();
            while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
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
                paints.push(self.parse_paint_body()?);
            }
            self.leave_depth();
            self.expect_token(TokenKind::RBrace, "`}`")?;
            return Ok(InstanceOverride {
                target_path,
                value: OverrideValue::StrokePaints(paints),
            });
        }

        if !self.is_attr_start() {
            return Err(self.error_at(
                &start_tok,
                "expected override value (`text=`, `icon=`, `image=`, `visible=`, `fill=`, `stroke=`, `stroke-paints=`, `component=`, `opacity=`, `size=`, `prop=`, `{ ... }`, or `stroke-paints { ... }`)",
                None,
            ));
        }

        let key_tok = self.advance().clone();
        let key = self.expect_ident_str(&key_tok)?;
        self.expect_token(TokenKind::Eq, "`=`")?;
        let value = match key.as_str() {
            "text" => OverrideValue::Text(self.expect_string("override text")?),
            "icon" => OverrideValue::Icon(self.expect_string("override icon")?),
            "image" => OverrideValue::ImageAsset(self.expect_string("override image")?),
            "visible" => OverrideValue::Visible(self.expect_bool("override visible")?),
            "fill" => OverrideValue::Fills(vec![self.parse_inline_fill_value()?]),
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
                        "expected text, icon, image, visible, fill, stroke, stroke-paints, component, opacity, size, or prop",
                    ),
                ));
            }
        };

        Ok(InstanceOverride { target_path, value })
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
