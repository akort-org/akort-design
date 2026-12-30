use std::collections::BTreeMap;

use crate::error::DesignResult;
use crate::ir::{
    CODE_PLATFORMS, CodeConnectEntry, CodeConnectLabel, NumberSemantic, SharedStyle,
    SharedStyleKind, TextStyle, VariableCollection, VariableDef, VariableMode, VariableType,
    VariableUsage, VariableValue,
};
use crate::lang::lexer::TokenKind;

use super::Parser;
use super::primitives::token_desc;
use super::syntax::{StatementKind, TokenSyntax};

struct ThemeOverrideEntry {
    var_type: Option<VariableType>,
    semantic: Option<NumberSemantic>,
    name: String,
    value: VariableValue,
    description: Option<String>,
    usage: Option<Box<VariableUsage>>,
}

impl<'a> Parser<'a> {
    pub(super) fn parse_tokens_block(&mut self) -> DesignResult<()> {
        self.open_statement(StatementKind::Collection);
        self.advance();
        let name = self.expect_ident_or_string("token collection name")?;
        self.name_statement(&name);
        let mut modes: Vec<VariableMode> = Vec::new();
        let mut explicit_default: Option<String> = None;

        while self.is_attr_start() {
            let key_tok = self.advance().clone();
            let key = self.expect_ident_str(&key_tok)?;
            self.expect_token(TokenKind::Eq, "`=`")?;
            match key.as_str() {
                "modes" => {
                    self.expect_token(TokenKind::LBracket, "`[`")?;
                    while !self.is_eof() && self.peek().kind != TokenKind::RBracket {
                        let m = self.expect_ident_or_string("mode name")?;
                        modes.push(VariableMode {
                            id: m.clone(),
                            name: m,
                        });
                        if self.peek().kind == TokenKind::Comma {
                            self.advance();
                        } else {
                            break;
                        }
                    }
                    self.expect_token(TokenKind::RBracket, "`]`")?;
                }
                "default" => {
                    explicit_default = Some(self.expect_ident_or_string("default mode name")?);
                }
                _ => {
                    return Err(self.error_at(
                        &key_tok,
                        format!("unknown `tokens` attribute `{key}`"),
                        Some("supported attributes: modes, default"),
                    ));
                }
            }
        }

        let default_mode = explicit_default
            .or_else(|| modes.first().map(|m| m.name.clone()))
            .unwrap_or_else(|| "default".to_owned());

        if modes.is_empty() {
            modes.push(VariableMode {
                id: default_mode.clone(),
                name: default_mode.clone(),
            });
        } else if !modes.iter().any(|m| m.name == default_mode) {
            modes.insert(
                0,
                VariableMode {
                    id: default_mode.clone(),
                    name: default_mode.clone(),
                },
            );
        }

        self.open_statement_block();
        self.expect_token(TokenKind::LBrace, "`{`")?;
        self.enter_depth()?;

        let mut variables: BTreeMap<String, VariableDef> = BTreeMap::new();
        while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
            self.open_statement(StatementKind::Token);
            let type_tok = self.peek().clone();
            let type_kw = self.expect_ident("token type")?;
            let (var_type, semantic) = parse_token_type(&type_kw).ok_or_else(|| {
                self.error_at(
                    &type_tok,
                    format!("unknown token type `{type_kw}`"),
                    Some("expected color, float, space, radius, size, number, string, or bool"),
                )
            })?;
            let var_name = self.expect_ident_or_string("token name")?;
            self.name_statement(&var_name);

            let mut values_by_mode = BTreeMap::new();
            let mut default_range = None;
            let mut mode_ranges = BTreeMap::new();
            if self.peek().kind == TokenKind::Eq {
                self.advance();
                if self.syntax.is_some() {
                    let val_start = self.peek().start_byte;
                    let default_val = self.parse_variable_value(var_type, &name)?;
                    default_range = Some(val_start..self.prev_end_byte());
                    values_by_mode.insert(default_mode.clone(), default_val);
                } else {
                    let default_val = self.parse_variable_value(var_type, &name)?;
                    values_by_mode.insert(default_mode.clone(), default_val);
                }
            }
            let mut description = None;
            let mut usage = None;

            while self.is_ident_or_string_attr_start() {
                let mode_key = self.expect_ident_or_string("mode name")?;
                self.expect_token(TokenKind::Eq, "`=`")?;
                if mode_key == "description" && !modes.iter().any(|m| m.name == "description") {
                    description = Some(self.expect_string("token description")?);
                } else if modes.iter().any(|m| m.name == mode_key)
                    || !self.apply_usage_attr(&mut usage, &mode_key)?
                {
                    if !modes.iter().any(|m| m.name == mode_key) {
                        modes.push(VariableMode {
                            id: mode_key.clone(),
                            name: mode_key.clone(),
                        });
                    }
                    if self.syntax.is_some() {
                        let val_start = self.peek().start_byte;
                        let val = self.parse_variable_value(var_type, &name)?;
                        mode_ranges.insert(mode_key.clone(), val_start..self.prev_end_byte());
                        values_by_mode.insert(mode_key, val);
                    } else {
                        let val = self.parse_variable_value(var_type, &name)?;
                        values_by_mode.insert(mode_key, val);
                    }
                }
            }

            if self.syntax.is_some() {
                let end = self.prev_end_byte();
                if let Some(syntax) = &mut self.syntax {
                    syntax.tokens.push(TokenSyntax {
                        collection: name.clone(),
                        name: var_name.clone(),
                        default: default_range,
                        modes: mode_ranges,
                        end,
                    });
                }
            }

            self.close_statement();
            variables.insert(
                var_name.clone(),
                VariableDef {
                    name: var_name,
                    var_type,
                    values_by_mode,
                    description,
                    semantic,
                    usage,
                },
            );
        }

        self.leave_depth();
        self.expect_token(TokenKind::RBrace, "`}`")?;
        self.close_statement_block();
        self.close_statement();

        let entry =
            self.doc
                .collections
                .entry(name.clone())
                .or_insert_with(|| VariableCollection {
                    name: name.clone(),
                    default_mode: default_mode.clone(),
                    modes: Vec::new(),
                    variables: BTreeMap::new(),
                });
        if entry.default_mode.is_empty() {
            entry.default_mode = default_mode;
        }
        for m in modes {
            if !entry.modes.iter().any(|em| em.name == m.name) {
                entry.modes.push(m);
            }
        }
        for (k, v) in variables {
            entry.variables.insert(k, v);
        }
        Ok(())
    }

    pub(super) fn parse_theme_override_block(&mut self) -> DesignResult<()> {
        self.open_statement(StatementKind::Collection);
        self.advance();
        let raw_name = self.expect_ident_or_string("theme-override target")?;
        let mut base_collection: Option<String> = None;
        let mut mode_attr: Option<String> = None;

        while self.is_attr_start() {
            let key_tok = self.advance().clone();
            let key = self.expect_ident_str(&key_tok)?;
            self.expect_token(TokenKind::Eq, "`=`")?;
            match key.as_str() {
                "mode" => {
                    mode_attr = Some(self.expect_ident_or_string("override mode name")?);
                }
                "base" | "collection" => {
                    base_collection = Some(self.expect_ident_or_string("base collection name")?);
                }
                _ => {
                    return Err(self.error_at(
                        &key_tok,
                        format!("unknown `theme-override` attribute `{key}`"),
                        Some("supported attributes: mode, base"),
                    ));
                }
            }
        }

        let (col_name, mode_name) = match (base_collection, mode_attr) {
            (Some(base), Some(m)) => (base, m),
            (Some(base), None) => (base, raw_name),
            (None, Some(m)) => (raw_name, m),
            (None, None) => (raw_name, "override".to_owned()),
        };
        self.name_statement(&col_name);
        self.set_statement_mode(&mode_name);

        self.open_statement_block();
        self.expect_token(TokenKind::LBrace, "`{`")?;
        self.enter_depth()?;

        let mut entries: Vec<ThemeOverrideEntry> = Vec::new();
        while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
            self.open_statement(StatementKind::Token);
            if self.is_ident_or_string_attr_start() {
                let name = self.expect_ident_or_string("token name")?;
                self.name_statement(&name);
                self.expect_token(TokenKind::Eq, "`=`")?;
                let val_start = self.peek().start_byte;
                let value = self.parse_untyped_variable_value(&col_name)?;
                let val_end = self.prev_end_byte();
                let description = self.parse_optional_theme_description()?;
                let usage = self.parse_optional_theme_usage()?;
                if self.syntax.is_some() {
                    let end = self.prev_end_byte();
                    if let Some(syntax) = &mut self.syntax {
                        syntax.tokens.push(TokenSyntax {
                            collection: col_name.clone(),
                            name: name.clone(),
                            default: None,
                            modes: BTreeMap::from([(mode_name.clone(), val_start..val_end)]),
                            end,
                        });
                    }
                }
                entries.push(ThemeOverrideEntry {
                    var_type: None,
                    semantic: None,
                    name,
                    value,
                    description,
                    usage,
                });
            } else {
                let type_tok = self.peek().clone();
                let type_kw = self.expect_ident("token type")?;
                let (var_type, semantic) = parse_token_type(&type_kw).ok_or_else(|| {
                    self.error_at(
                        &type_tok,
                        format!("unknown token type `{type_kw}` in `theme-override`"),
                        None,
                    )
                })?;
                let name = self.expect_ident_or_string("token name")?;
                self.name_statement(&name);
                self.expect_token(TokenKind::Eq, "`=`")?;
                let val_start = self.peek().start_byte;
                let value = self.parse_variable_value(var_type, &col_name)?;
                let val_end = self.prev_end_byte();
                let description = self.parse_optional_theme_description()?;
                let usage = self.parse_optional_theme_usage()?;
                if self.syntax.is_some() {
                    let end = self.prev_end_byte();
                    if let Some(syntax) = &mut self.syntax {
                        syntax.tokens.push(TokenSyntax {
                            collection: col_name.clone(),
                            name: name.clone(),
                            default: None,
                            modes: BTreeMap::from([(mode_name.clone(), val_start..val_end)]),
                            end,
                        });
                    }
                }
                entries.push(ThemeOverrideEntry {
                    var_type: Some(var_type),
                    semantic,
                    name,
                    value,
                    description,
                    usage,
                });
            }
            self.close_statement();
        }

        self.leave_depth();
        self.expect_token(TokenKind::RBrace, "`}`")?;
        self.close_statement_block();
        self.close_statement();

        let col = self
            .doc
            .collections
            .entry(col_name.clone())
            .or_insert_with(|| VariableCollection {
                name: col_name.clone(),
                default_mode: mode_name.clone(),
                modes: vec![VariableMode {
                    id: mode_name.clone(),
                    name: mode_name.clone(),
                }],
                variables: BTreeMap::new(),
            });
        if !col.modes.iter().any(|m| m.name == mode_name) {
            col.modes.push(VariableMode {
                id: mode_name.clone(),
                name: mode_name.clone(),
            });
        }
        for entry in entries {
            let inferred_ty = entry.var_type.unwrap_or(match &entry.value {
                VariableValue::Color(_) => VariableType::Color,
                VariableValue::Float(_) => VariableType::Float,
                VariableValue::String(_) => VariableType::String,
                VariableValue::Boolean(_) => VariableType::Boolean,
                VariableValue::Alias { .. } => VariableType::Color,
            });
            let var_def = col
                .variables
                .entry(entry.name.clone())
                .or_insert_with(|| VariableDef {
                    name: entry.name,
                    var_type: inferred_ty,
                    values_by_mode: BTreeMap::new(),
                    description: None,
                    semantic: entry.semantic,
                    usage: None,
                });
            if var_def.semantic.is_none() && var_def.var_type == VariableType::Float {
                var_def.semantic = entry.semantic;
            }
            var_def
                .values_by_mode
                .insert(mode_name.clone(), entry.value);
            if let Some(desc) = entry.description {
                var_def.description = Some(desc);
            }
            if entry.usage.is_some() {
                var_def.usage = entry.usage;
            }
        }
        Ok(())
    }

    fn parse_optional_theme_usage(&mut self) -> DesignResult<Option<Box<VariableUsage>>> {
        let mut usage = None;
        while self.prev_line() == self.peek().line && self.peek_at(1).kind == TokenKind::Eq {
            let TokenKind::Ident(key) = &self.peek().kind else {
                break;
            };
            // `scopes` and the names in code are followed by a list or a text; a token by that name is not.
            let is_usage = match self.peek_at(2).kind {
                TokenKind::LBracket => key == "scopes",
                TokenKind::StringLit(_) => CODE_PLATFORMS.iter().any(|(word, _)| word == key),
                _ => false,
            };
            if !is_usage {
                break;
            }
            let key = key.clone();
            self.advance();
            self.advance();
            self.apply_usage_attr(&mut usage, &key)?;
        }
        Ok(usage)
    }

    fn parse_optional_theme_description(&mut self) -> DesignResult<Option<String>> {
        if self.prev_line() == self.peek().line
            && matches!(&self.peek().kind, TokenKind::Ident(s) if s == "description")
            && self.peek_at(1).kind == TokenKind::Eq
            && matches!(self.peek_at(2).kind, TokenKind::StringLit(_))
        {
            self.advance();
            self.advance();
            Ok(Some(self.expect_string("token description")?))
        } else {
            Ok(None)
        }
    }

    fn parse_variable_value(
        &mut self,
        var_type: VariableType,
        current_collection: &str,
    ) -> DesignResult<VariableValue> {
        let tok = self.peek().clone();
        match &tok.kind {
            TokenKind::TokenRef(name) => {
                let name = name.clone();
                self.advance();
                Ok(VariableValue::Alias {
                    collection: current_collection.to_owned(),
                    name,
                })
            }
            TokenKind::Ident(s) if s == "alias" && self.peek_at(1).kind == TokenKind::LParen => {
                self.advance();
                self.expect_token(TokenKind::LParen, "`(`")?;
                let col = self.expect_string("alias collection name")?;
                self.expect_token(TokenKind::Comma, "`,`")?;
                let name = self.expect_string("alias token name")?;
                self.expect_token(TokenKind::RParen, "`)`")?;
                Ok(VariableValue::Alias {
                    collection: col,
                    name,
                })
            }
            _ => match var_type {
                VariableType::Color => {
                    let c = self.expect_color()?;
                    Ok(VariableValue::Color(c))
                }
                VariableType::Float => {
                    let n = self.expect_f32("numeric token value")?;
                    Ok(VariableValue::Float(n))
                }
                VariableType::String => {
                    let s = self.expect_string("string token value")?;
                    Ok(VariableValue::String(s))
                }
                VariableType::Boolean => {
                    let b = self.expect_bool("boolean token value")?;
                    Ok(VariableValue::Boolean(b))
                }
            },
        }
    }

    fn parse_untyped_variable_value(
        &mut self,
        current_collection: &str,
    ) -> DesignResult<VariableValue> {
        if self.is_color_start() {
            return Ok(VariableValue::Color(self.expect_color()?));
        }
        let tok = self.peek().clone();
        match &tok.kind {
            TokenKind::Number(_) => Ok(VariableValue::Float(self.expect_f32("token value")?)),
            TokenKind::StringLit(_) => {
                Ok(VariableValue::String(self.expect_string("token value")?))
            }
            TokenKind::Ident(s) if s == "true" || s == "false" => {
                Ok(VariableValue::Boolean(self.expect_bool("token value")?))
            }
            TokenKind::TokenRef(name) => {
                let name = name.clone();
                self.advance();
                Ok(VariableValue::Alias {
                    collection: current_collection.to_owned(),
                    name,
                })
            }
            TokenKind::Ident(s) if s == "alias" && self.peek_at(1).kind == TokenKind::LParen => {
                self.advance();
                self.expect_token(TokenKind::LParen, "`(`")?;
                let col = self.expect_string("alias collection name")?;
                self.expect_token(TokenKind::Comma, "`,`")?;
                let name = self.expect_string("alias token name")?;
                self.expect_token(TokenKind::RParen, "`)`")?;
                Ok(VariableValue::Alias {
                    collection: col,
                    name,
                })
            }
            _ => Err(self.error_at(
                &tok,
                format!("expected token value, found `{}`", token_desc(&tok.kind)),
                None,
            )),
        }
    }

    fn parse_style_documentation(&mut self, style: &mut SharedStyle) -> DesignResult<()> {
        while self.is_attr_start() {
            let attr_tok = self.advance().clone();
            let attr = self.expect_ident_str(&attr_tok)?;
            self.expect_token(TokenKind::Eq, "`=`")?;
            if !self.apply_documentation_attr(&mut style.documentation, &attr)? {
                let message = format!("unknown style attribute `{attr}`");
                return Err(self.error_at(&attr_tok, message, None));
            }
        }
        Ok(())
    }

    pub(super) fn parse_styles_block(&mut self) -> DesignResult<()> {
        self.open_statement(StatementKind::Styles);
        self.advance();
        self.open_statement_block();
        self.expect_token(TokenKind::LBrace, "`{`")?;
        self.enter_depth()?;

        while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
            let kw_tok = self.peek().clone();
            self.open_statement(match &kw_tok.kind {
                TokenKind::Ident(kw) if kw == "text" => StatementKind::TextStyle,
                _ => StatementKind::Style,
            });
            let kw = self.expect_ident("style kind")?;
            let kind = match kw.as_str() {
                "paint" => SharedStyleKind::Paint,
                "text" => SharedStyleKind::Text,
                "effect" => SharedStyleKind::Effect,
                "grid" => SharedStyleKind::Grid,
                _ => {
                    return Err(self.error_at(
                        &kw_tok,
                        format!("unknown style kind `{kw}`"),
                        Some("expected `paint`, `text`, `effect`, or `grid`"),
                    ));
                }
            };
            let name = self.expect_ident_or_string("style name")?;
            self.name_statement(&name);
            let mut style = SharedStyle {
                name: name.clone(),
                kind,
                paints: Vec::new(),
                text_style: None,
                effects: Vec::new(),
                documentation: None,
                guides: Vec::new(),
            };

            match kind {
                SharedStyleKind::Paint => {
                    while self.is_attr_start() {
                        let attr_tok = self.advance().clone();
                        let attr = self.expect_ident_str(&attr_tok)?;
                        self.expect_token(TokenKind::Eq, "`=`")?;
                        if attr == "fill" {
                            style.paints.push(self.parse_inline_fill_value()?);
                        } else if !self.apply_documentation_attr(&mut style.documentation, &attr)? {
                            return Err(self.error_at(
                                &attr_tok,
                                format!("unknown paint style attribute `{attr}`"),
                                None,
                            ));
                        }
                    }
                    if self.peek().kind == TokenKind::LBrace {
                        self.open_statement_block();
                        self.advance();
                        self.enter_depth()?;
                        while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
                            self.open_statement(StatementKind::Directive);
                            self.number_statement("fill", style.paints.len());
                            let dtok = self.peek().clone();
                            let dkw = self.expect_ident("paint directive")?;
                            if dkw != "fill" {
                                return Err(self.error_at(
                                    &dtok,
                                    format!("expected `fill` inside paint style, found `{dkw}`"),
                                    None,
                                ));
                            }
                            style.paints.push(self.parse_paint_body(None)?);
                            self.close_statement();
                        }
                        self.leave_depth();
                        self.expect_token(TokenKind::RBrace, "`}`")?;
                        self.close_statement_block();
                    }
                }
                SharedStyleKind::Text => {
                    let mut ts = TextStyle::default();
                    while self.is_attr_start() {
                        let attr_tok = self.advance().clone();
                        let attr = self.expect_ident_str(&attr_tok)?;
                        self.expect_token(TokenKind::Eq, "`=`")?;
                        if !self.apply_text_style_attr(&mut ts, &attr)?
                            && !self.apply_documentation_attr(&mut style.documentation, &attr)?
                        {
                            return Err(self.error_at(
                                &attr_tok,
                                format!("unknown text style attribute `{attr}`"),
                                None,
                            ));
                        }
                    }
                    style.text_style = Some(ts);
                }
                SharedStyleKind::Effect => {
                    self.parse_style_documentation(&mut style)?;
                    if self.peek().kind == TokenKind::LBrace {
                        self.open_statement_block();
                        self.advance();
                        self.enter_depth()?;
                        while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
                            self.open_statement(StatementKind::Directive);
                            self.number_statement("effect", style.effects.len());
                            let dtok = self.peek().clone();
                            let dkw = self.expect_ident("effect directive")?;
                            let eff = self.parse_effect_directive(&dkw, &dtok)?;
                            style.effects.push(eff);
                            self.close_statement();
                        }
                        self.leave_depth();
                        self.expect_token(TokenKind::RBrace, "`}`")?;
                        self.close_statement_block();
                    }
                }
                SharedStyleKind::Grid => {
                    self.parse_style_documentation(&mut style)?;
                    if self.peek().kind == TokenKind::LBrace {
                        self.open_statement_block();
                        self.advance();
                        while self.peek().kind != TokenKind::RBrace {
                            self.open_statement(StatementKind::Directive);
                            self.number_statement("layout-guide", style.guides.len());
                            let tok = self.peek().clone();
                            let word = self.expect_ident("`layout-guide`")?;
                            if word != "layout-guide" {
                                let message = format!("expected `layout-guide`, found `{word}`");
                                return Err(self.error_at(&tok, message, None));
                            }
                            style.guides.push(self.parse_layout_guide()?);
                            self.close_statement();
                        }
                        self.expect_token(TokenKind::RBrace, "`}`")?;
                        self.close_statement_block();
                    }
                }
            }

            self.close_statement();
            self.doc.styles.insert(name, style);
        }

        self.leave_depth();
        self.expect_token(TokenKind::RBrace, "`}`")?;
        self.close_statement_block();
        self.close_statement();
        Ok(())
    }

    pub(super) fn parse_code_connect(&mut self) -> DesignResult<()> {
        self.open_statement(StatementKind::CodeConnect);
        let start_tok = self.advance().clone();
        let node_id = self.expect_ident_or_string("code-connect node id")?;
        self.name_statement(&node_id);
        let mut source = String::new();
        let mut component_name = String::new();
        let mut label = CodeConnectLabel::Gpui;
        let mut prop_map = BTreeMap::new();

        while self.is_attr_start() {
            let key_tok = self.advance().clone();
            let key = self.expect_ident_str(&key_tok)?;
            self.expect_token(TokenKind::Eq, "`=`")?;
            match key.as_str() {
                "source" => source = self.expect_string("code-connect source")?,
                "component" => component_name = self.expect_string("code-connect component")?,
                "label" => {
                    let raw = self.expect_ident_or_string("code-connect label")?;
                    label = parse_code_connect_label(&raw);
                }
                "props" => {
                    self.expect_token(TokenKind::LBrace, "`{`")?;
                    while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
                        let k = self.expect_ident_or_string("prop key")?;
                        if matches!(self.peek().kind, TokenKind::Eq | TokenKind::Colon) {
                            self.advance();
                        }
                        let v = self.expect_ident_or_string("prop value")?;
                        prop_map.insert(k, v);
                        if self.peek().kind == TokenKind::Comma {
                            self.advance();
                        }
                    }
                    self.expect_token(TokenKind::RBrace, "`}`")?;
                }
                _ => {
                    return Err(self.error_at(
                        &key_tok,
                        format!("unknown `code-connect` attribute `{key}`"),
                        Some("supported attributes: source, component, label, props"),
                    ));
                }
            }
        }

        if self.peek().kind == TokenKind::LBrace {
            self.open_statement_block();
            self.advance();
            self.enter_depth()?;
            while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
                self.open_statement(StatementKind::Directive);
                if matches!(&self.peek().kind, TokenKind::Ident(s) if s == "prop") {
                    self.advance();
                }
                let k = self.expect_ident_or_string("code-connect prop name")?;
                if matches!(self.peek().kind, TokenKind::Eq | TokenKind::Colon) {
                    self.advance();
                }
                let v = self.expect_ident_or_string("code-connect prop target")?;
                self.name_statement(&format!("prop {k}"));
                self.close_statement();
                prop_map.insert(k, v);
            }
            self.leave_depth();
            self.expect_token(TokenKind::RBrace, "`}`")?;
            self.close_statement_block();
        }
        self.close_statement();

        if source.is_empty() {
            return Err(self.error_at(
                &start_tok,
                "`code-connect` requires a `source=\"...\"` attribute",
                None,
            ));
        }

        self.doc.code_connect.insert(
            node_id.clone(),
            CodeConnectEntry {
                node_id,
                source,
                component_name,
                label,
                prop_map,
            },
        );
        Ok(())
    }
}

fn parse_token_type(kw: &str) -> Option<(VariableType, Option<NumberSemantic>)> {
    match kw {
        "color" => Some((VariableType::Color, None)),
        "float" | "number" => Some((VariableType::Float, None)),
        "space" => Some((VariableType::Float, Some(NumberSemantic::Space))),
        "radius" => Some((VariableType::Float, Some(NumberSemantic::Radius))),
        "size" => Some((VariableType::Float, Some(NumberSemantic::Size))),
        "string" | "text" => Some((VariableType::String, None)),
        "bool" | "boolean" => Some((VariableType::Boolean, None)),
        _ => None,
    }
}

fn parse_code_connect_label(raw: &str) -> CodeConnectLabel {
    match raw.to_ascii_lowercase().as_str() {
        "gpui" => CodeConnectLabel::Gpui,
        "react" => CodeConnectLabel::React,
        "swiftui" | "swift-ui" | "swift_ui" => CodeConnectLabel::SwiftUi,
        "kotlincompose" | "kotlin-compose" | "kotlin_compose" | "compose" => {
            CodeConnectLabel::KotlinCompose
        }
        _ => CodeConnectLabel::Custom(raw.to_owned()),
    }
}
