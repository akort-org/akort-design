use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult, ParseDiagnostic};
use crate::ir::{
    AkDesignDocument, Align, AutoLayout, BlendMode, BooleanOp, CodeConnectEntry, CodeConnectLabel,
    ColorRgba, ComponentPropDef, ComponentPropType, ConstraintAxis, CornerRadii,
    DocumentColorProfile, Effect, EffectKind, EllipseArc, GradientStop, GridPlacement, GridTrack,
    ImageFilters, ImageScaleMode, InstanceOverride, Justify, LayoutMode, LetterSpacing, LineHeight,
    ListStyle, MaskKind, ModuleKind, NodeId, NodeKind, NodeRecord, OverrideValue, PageMeta, Paint,
    PaintKind, ParseMode, ParsedModule, SharedStyle, SharedStyleKind, SizingMode, SlotDecl,
    SlotFill, SourceId, SourceSpan, Stroke, StrokeAlign, StrokeCap, StrokeJoin, StrokeWeights,
    TextAlign, TextAlignVertical, TextAutoResize, TextCase, TextData, TextDecoration, TextRun,
    TextStyle, Transform2D, UseDecl, VariableCollection, VariableDef, VariableMode, VariableType,
    VariableValue, VectorData, is_valid_source_id, normalize_f32,
};
use crate::lang::formatter::{
    IMPLICIT_PAGE_ID, IMPLICIT_PAGE_NAME, MISSING_ID_PREFIX, assign_missing_ids_for_targets,
    is_synthetic_default_page_id,
};
use crate::lang::lexer::{Token, TokenKind, lex};
use crate::limits::{MAX_ARTBOARDS, MAX_AST_DEPTH, MAX_NODES, MAX_POLYGON_SIDES};

pub fn parse_source(
    source: &str,
    file: Option<&str>,
    mode: ParseMode,
) -> DesignResult<ParsedModule> {
    let tokens = lex(source, file)?;
    let reserved_literals: BTreeSet<String> = tokens
        .iter()
        .filter_map(|t| match &t.kind {
            TokenKind::StringLit(s) => Some(s.clone()),
            TokenKind::Ident(s)
                if s.starts_with(MISSING_ID_PREFIX) || is_synthetic_default_page_id(s) =>
            {
                Some(s.clone())
            }
            _ => None,
        })
        .collect();
    let parser = Parser {
        source,
        tokens,
        pos: 0,
        file: file.map(ToOwned::to_owned),
        mode,
        depth: 0,
        node_count: 0,
        artboard_count: 0,
        missing_counter: 0,
        reserved_literals,
        missing_node_ids: BTreeSet::new(),
        missing_page_ids: BTreeSet::new(),
        seen_ids: BTreeSet::new(),
        doc: AkDesignDocument::default(),
        uses: Vec::new(),
        slots: BTreeMap::new(),
        slot_fills: BTreeMap::new(),
        spans: BTreeMap::new(),
        preservation_ref: None,
        has_design_wrapper: false,
        has_theme_override: false,
        has_explicit_page: false,
        loose_root_children: Vec::new(),
        top_level_kinds: Vec::new(),
    };
    parser.parse_file()
}

struct Parser<'a> {
    source: &'a str,
    tokens: Vec<Token>,
    pos: usize,
    file: Option<String>,
    mode: ParseMode,
    depth: usize,
    node_count: usize,
    artboard_count: usize,
    missing_counter: usize,
    reserved_literals: BTreeSet<String>,
    missing_node_ids: BTreeSet<NodeId>,
    missing_page_ids: BTreeSet<NodeId>,
    seen_ids: BTreeSet<String>,
    doc: AkDesignDocument,
    uses: Vec<UseDecl>,
    slots: BTreeMap<NodeId, Vec<SlotDecl>>,
    slot_fills: BTreeMap<NodeId, Vec<SlotFill>>,
    spans: BTreeMap<NodeId, SourceSpan>,
    preservation_ref: Option<String>,
    has_design_wrapper: bool,
    has_theme_override: bool,
    has_explicit_page: bool,
    loose_root_children: Vec<NodeId>,
    top_level_kinds: Vec<(NodeKind, bool)>,
}

impl<'a> Parser<'a> {
    fn parse_file(mut self) -> DesignResult<ParsedModule> {
        while !self.is_eof() {
            let tok = self.peek().clone();
            match &tok.kind {
                TokenKind::Ident(kw) if kw == "use" => {
                    let decl = self.parse_use()?;
                    self.uses.push(decl);
                }
                TokenKind::Ident(kw) if kw == "preservation" => {
                    self.parse_preservation()?;
                }
                TokenKind::Ident(kw) if kw == "design" => {
                    if self.has_design_wrapper {
                        return Err(self.error_at(
                            &tok,
                            "duplicate `design` block in single file",
                            None,
                        ));
                    }
                    self.has_design_wrapper = true;
                    self.parse_design_block()?;
                }
                TokenKind::Ident(_) => {
                    self.parse_top_level_item()?;
                }
                _ => {
                    return Err(self.error_at(
                        &tok,
                        format!("unexpected token `{}` at top level", token_desc(&tok.kind)),
                        Some("expected `design`, `use`, `tokens`, `styles`, `page`, `artboard`, or a node declaration"),
                    ));
                }
            }
        }

        if !self.loose_root_children.is_empty() {
            let root_children = std::mem::take(&mut self.loose_root_children);
            let page_id = if !self.reserved_literals.contains(IMPLICIT_PAGE_ID)
                && self.seen_ids.insert(IMPLICIT_PAGE_ID.to_owned())
            {
                NodeId::new(IMPLICIT_PAGE_ID)
            } else {
                let mut idx = 2usize;
                let assigned = loop {
                    let candidate = format!("{IMPLICIT_PAGE_ID}-{idx}");
                    idx += 1;
                    if !self.reserved_literals.contains(&candidate)
                        && self.seen_ids.insert(candidate.clone())
                    {
                        break candidate;
                    }
                };
                NodeId::new(assigned)
            };
            self.doc.pages.push(PageMeta {
                id: page_id,
                name: IMPLICIT_PAGE_NAME.to_owned(),
                background: None,
                root_children,
            });
        }

        if !self.missing_node_ids.is_empty() || !self.missing_page_ids.is_empty() {
            let remap = assign_missing_ids_for_targets(
                &mut self.doc,
                &self.missing_node_ids,
                &self.missing_page_ids,
            );
            if !remap.is_empty() {
                self.apply_id_remap(&remap);
            }
        }

        self.doc.normalize();
        let kind = self.infer_module_kind();

        Ok(ParsedModule {
            kind,
            rel_path: self.file.unwrap_or_default(),
            uses: self.uses,
            slots: self.slots,
            slot_fills: self.slot_fills,
            document: self.doc,
            spans: self.spans,
            preservation_ref: self.preservation_ref,
        })
    }

    fn infer_module_kind(&self) -> ModuleKind {
        if self.has_design_wrapper {
            return ModuleKind::SingleFile;
        }
        if self.has_theme_override && self.doc.nodes.is_empty() && self.doc.pages.is_empty() {
            return ModuleKind::Theme;
        }
        if (!self.doc.collections.is_empty() || !self.doc.styles.is_empty())
            && self.doc.nodes.is_empty()
            && self.doc.pages.is_empty()
        {
            return ModuleKind::Token;
        }
        if self.has_explicit_page {
            return ModuleKind::Page;
        }
        if !self.top_level_kinds.is_empty() {
            if self
                .top_level_kinds
                .iter()
                .all(|(k, _)| matches!(k, NodeKind::Component | NodeKind::ComponentSet))
            {
                return ModuleKind::Component;
            }
            if self.top_level_kinds.iter().all(|(_, is_ab)| *is_ab) {
                return ModuleKind::Screen;
            }
        }
        ModuleKind::SingleFile
    }

    fn apply_id_remap(&mut self, remap: &BTreeMap<NodeId, NodeId>) {
        let old_spans = std::mem::take(&mut self.spans);
        for (k, v) in old_spans {
            let new_k = remap.get(&k).cloned().unwrap_or(k);
            self.spans.insert(new_k, v);
        }

        let old_slots = std::mem::take(&mut self.slots);
        for (k, mut decls) in old_slots {
            let new_k = remap.get(&k).cloned().unwrap_or(k);
            for decl in &mut decls {
                for cid in &mut decl.default_children {
                    if let Some(mapped) = remap.get(cid) {
                        *cid = mapped.clone();
                    }
                }
            }
            self.slots.insert(new_k, decls);
        }

        let old_fills = std::mem::take(&mut self.slot_fills);
        for (k, mut fills) in old_fills {
            let new_k = remap.get(&k).cloned().unwrap_or(k);
            for fill in &mut fills {
                for cid in &mut fill.children {
                    if let Some(mapped) = remap.get(cid) {
                        *cid = mapped.clone();
                    }
                }
            }
            self.slot_fills.insert(new_k, fills);
        }
    }

    fn parse_design_block(&mut self) -> DesignResult<()> {
        let _kw = self.advance().clone();
        self.doc.name = self.expect_string("design name")?;
        self.doc.version = 1;

        while self.is_attr_start() {
            let key_tok = self.advance().clone();
            let key = self.expect_ident_str(&key_tok)?;
            self.expect_token(TokenKind::Eq, "`=`")?;
            match key.as_str() {
                "version" => {
                    let num = self.expect_u32("design version")?;
                    self.doc.version = num;
                }
                "color-profile" => {
                    let val_tok = self.peek().clone();
                    let val = self.expect_ident_or_string("color-profile")?;
                    self.doc.color_profile = match val.as_str() {
                        "srgb" => DocumentColorProfile::Srgb,
                        "display-p3" => DocumentColorProfile::DisplayP3,
                        _ => {
                            return Err(self.error_at(
                                &val_tok,
                                format!("unknown color-profile `{val}`"),
                                Some("expected `srgb` or `display-p3`"),
                            ));
                        }
                    };
                }
                "preservation" => {
                    let path = self.expect_string("preservation path")?;
                    self.preservation_ref = Some(path);
                }
                _ => {
                    return Err(self.error_at(
                        &key_tok,
                        format!("unknown `design` attribute `{key}`"),
                        Some("supported attributes: version, color-profile, preservation"),
                    ));
                }
            }
        }

        self.expect_token(TokenKind::LBrace, "`{`")?;
        while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
            self.parse_top_level_item()?;
        }
        self.expect_token(TokenKind::RBrace, "`}`")?;
        Ok(())
    }

    fn parse_top_level_item(&mut self) -> DesignResult<()> {
        let tok = self.peek().clone();
        let kw = match &tok.kind {
            TokenKind::Ident(s) => s.as_str(),
            _ => {
                return Err(self.error_at(
                    &tok,
                    format!("unexpected token `{}`", token_desc(&tok.kind)),
                    None,
                ));
            }
        };
        match kw {
            "use" => {
                let decl = self.parse_use()?;
                self.uses.push(decl);
            }
            "preservation" => {
                self.parse_preservation()?;
            }
            "tokens" => {
                self.parse_tokens_block()?;
            }
            "theme" | "theme-override" => {
                self.has_theme_override = true;
                self.parse_theme_override_block()?;
            }
            "styles" => {
                self.parse_styles_block()?;
            }
            "code-connect" => {
                self.parse_code_connect()?;
            }
            "page" => {
                self.has_explicit_page = true;
                self.parse_page_block()?;
            }
            _ if is_node_keyword(kw) => {
                let idx = self.loose_root_children.len();
                let node_id = self.parse_node(None, idx, None)?;
                if let Some(node) = self.doc.nodes.get(&node_id) {
                    self.top_level_kinds.push((node.kind, node.is_artboard));
                }
                self.loose_root_children.push(node_id);
            }
            _ => {
                return Err(self.error_at(
                    &tok,
                    format!("unexpected top-level keyword `{kw}`"),
                    Some("expected `tokens`, `styles`, `theme-override`, `code-connect`, `page`, `artboard`, or a node keyword"),
                ));
            }
        }
        Ok(())
    }

    fn parse_use(&mut self) -> DesignResult<UseDecl> {
        let start_tok = self.advance().clone();
        let module_path = self.expect_string("module path after `use`")?;
        let alias = if matches!(&self.peek().kind, TokenKind::Ident(s) if s == "as") {
            self.advance();
            self.expect_ident_or_string("module alias after `as`")?
        } else {
            derive_alias_from_path(&module_path)
        };
        let end_byte = self.prev_end_byte();
        Ok(UseDecl {
            module_path,
            alias,
            span: Some(SourceSpan {
                file: self.file.clone().unwrap_or_default(),
                start_byte: start_tok.start_byte,
                end_byte,
                line: start_tok.line,
                col: start_tok.col,
            }),
        })
    }

    fn parse_preservation(&mut self) -> DesignResult<()> {
        self.advance();
        let path = self.expect_string("preservation file path")?;
        self.preservation_ref = Some(path);
        Ok(())
    }

    fn parse_tokens_block(&mut self) -> DesignResult<()> {
        self.advance();
        let name = self.expect_ident_or_string("token collection name")?;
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

        self.expect_token(TokenKind::LBrace, "`{`")?;
        self.enter_depth()?;

        let mut variables: BTreeMap<String, VariableDef> = BTreeMap::new();
        while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
            let type_tok = self.peek().clone();
            let type_kw = self.expect_ident("token type")?;
            let var_type = parse_token_type(&type_kw).ok_or_else(|| {
                self.error_at(
                    &type_tok,
                    format!("unknown token type `{type_kw}`"),
                    Some("expected color, float, space, radius, size, number, string, or bool"),
                )
            })?;
            let var_name = self.expect_ident_or_string("token name")?;

            let mut values_by_mode = BTreeMap::new();
            if self.peek().kind == TokenKind::Eq {
                self.advance();
                let default_val = self.parse_variable_value(var_type, &name)?;
                values_by_mode.insert(default_mode.clone(), default_val);
            }
            let mut description = None;

            while self.is_ident_or_string_attr_start() {
                let mode_key = self.expect_ident_or_string("mode name")?;
                self.expect_token(TokenKind::Eq, "`=`")?;
                if mode_key == "description" && !modes.iter().any(|m| m.name == "description") {
                    description = Some(self.expect_string("token description")?);
                } else {
                    if !modes.iter().any(|m| m.name == mode_key) {
                        modes.push(VariableMode {
                            id: mode_key.clone(),
                            name: mode_key.clone(),
                        });
                    }
                    let val = self.parse_variable_value(var_type, &name)?;
                    values_by_mode.insert(mode_key, val);
                }
            }

            variables.insert(
                var_name.clone(),
                VariableDef {
                    name: var_name,
                    var_type,
                    values_by_mode,
                    description,
                },
            );
        }

        self.leave_depth();
        self.expect_token(TokenKind::RBrace, "`}`")?;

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

    fn parse_theme_override_block(&mut self) -> DesignResult<()> {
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

        self.expect_token(TokenKind::LBrace, "`{`")?;
        self.enter_depth()?;

        let mut entries: Vec<(Option<VariableType>, String, VariableValue, Option<String>)> =
            Vec::new();
        while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
            if self.is_ident_or_string_attr_start() {
                let name = self.expect_ident_or_string("token name")?;
                self.expect_token(TokenKind::Eq, "`=`")?;
                let val = self.parse_untyped_variable_value(&col_name)?;
                let description = self.parse_optional_theme_description()?;
                entries.push((None, name, val, description));
            } else {
                let type_tok = self.peek().clone();
                let type_kw = self.expect_ident("token type")?;
                let var_type = parse_token_type(&type_kw).ok_or_else(|| {
                    self.error_at(
                        &type_tok,
                        format!("unknown token type `{type_kw}` in `theme-override`"),
                        None,
                    )
                })?;
                let name = self.expect_ident_or_string("token name")?;
                self.expect_token(TokenKind::Eq, "`=`")?;
                let val = self.parse_variable_value(var_type, &col_name)?;
                let description = self.parse_optional_theme_description()?;
                entries.push((Some(var_type), name, val, description));
            }
        }

        self.leave_depth();
        self.expect_token(TokenKind::RBrace, "`}`")?;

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
        for (maybe_ty, var_name, val, description) in entries {
            let inferred_ty = maybe_ty.unwrap_or(match &val {
                VariableValue::Color(_) => VariableType::Color,
                VariableValue::Float(_) => VariableType::Float,
                VariableValue::String(_) => VariableType::String,
                VariableValue::Boolean(_) => VariableType::Boolean,
                VariableValue::Alias { .. } => VariableType::Color,
            });
            let var_def = col
                .variables
                .entry(var_name.clone())
                .or_insert_with(|| VariableDef {
                    name: var_name,
                    var_type: inferred_ty,
                    values_by_mode: BTreeMap::new(),
                    description: None,
                });
            var_def.values_by_mode.insert(mode_name.clone(), val);
            if let Some(desc) = description {
                var_def.description = Some(desc);
            }
        }
        Ok(())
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

    fn parse_styles_block(&mut self) -> DesignResult<()> {
        self.advance();
        self.expect_token(TokenKind::LBrace, "`{`")?;
        self.enter_depth()?;

        while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
            let kw_tok = self.peek().clone();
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
            let mut style = SharedStyle {
                name: name.clone(),
                kind,
                paints: Vec::new(),
                text_style: None,
                effects: Vec::new(),
            };

            match kind {
                SharedStyleKind::Paint => {
                    while self.is_attr_start() {
                        let attr_tok = self.advance().clone();
                        let attr = self.expect_ident_str(&attr_tok)?;
                        self.expect_token(TokenKind::Eq, "`=`")?;
                        if attr == "fill" {
                            style.paints.push(self.parse_inline_fill_value()?);
                        } else {
                            return Err(self.error_at(
                                &attr_tok,
                                format!("unknown paint style attribute `{attr}`"),
                                None,
                            ));
                        }
                    }
                    if self.peek().kind == TokenKind::LBrace {
                        self.advance();
                        self.enter_depth()?;
                        while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
                            let dtok = self.peek().clone();
                            let dkw = self.expect_ident("paint directive")?;
                            if dkw != "fill" {
                                return Err(self.error_at(
                                    &dtok,
                                    format!("expected `fill` inside paint style, found `{dkw}`"),
                                    None,
                                ));
                            }
                            style.paints.push(self.parse_paint_body()?);
                        }
                        self.leave_depth();
                        self.expect_token(TokenKind::RBrace, "`}`")?;
                    }
                }
                SharedStyleKind::Text => {
                    let mut ts = TextStyle::default();
                    while self.is_attr_start() {
                        let attr_tok = self.advance().clone();
                        let attr = self.expect_ident_str(&attr_tok)?;
                        self.expect_token(TokenKind::Eq, "`=`")?;
                        if !self.apply_text_style_attr(&mut ts, &attr)? {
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
                    if self.peek().kind == TokenKind::LBrace {
                        self.advance();
                        self.enter_depth()?;
                        while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
                            let dtok = self.peek().clone();
                            let dkw = self.expect_ident("effect directive")?;
                            let eff = self.parse_effect_directive(&dkw, &dtok)?;
                            style.effects.push(eff);
                        }
                        self.leave_depth();
                        self.expect_token(TokenKind::RBrace, "`}`")?;
                    }
                }
                SharedStyleKind::Grid => {
                    if self.peek().kind == TokenKind::LBrace {
                        self.advance();
                        self.expect_token(TokenKind::RBrace, "`}`")?;
                    }
                }
            }

            self.doc.styles.insert(name, style);
        }

        self.leave_depth();
        self.expect_token(TokenKind::RBrace, "`}`")?;
        Ok(())
    }

    fn parse_code_connect(&mut self) -> DesignResult<()> {
        let start_tok = self.advance().clone();
        let node_id = self.expect_ident_or_string("code-connect node id")?;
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
            self.advance();
            self.enter_depth()?;
            while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
                if matches!(&self.peek().kind, TokenKind::Ident(s) if s == "prop") {
                    self.advance();
                }
                let k = self.expect_ident_or_string("code-connect prop name")?;
                if matches!(self.peek().kind, TokenKind::Eq | TokenKind::Colon) {
                    self.advance();
                }
                let v = self.expect_ident_or_string("code-connect prop target")?;
                prop_map.insert(k, v);
            }
            self.leave_depth();
            self.expect_token(TokenKind::RBrace, "`}`")?;
        }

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

    fn parse_page_block(&mut self) -> DesignResult<()> {
        let start_tok = self.advance().clone();
        let name = self.expect_string("page name")?;
        let mut explicit_id: Option<(String, Token)> = None;
        let mut background: Option<ColorRgba> = None;

        while self.is_attr_start() {
            let key_tok = self.advance().clone();
            let key = self.expect_ident_str(&key_tok)?;
            self.expect_token(TokenKind::Eq, "`=`")?;
            match key.as_str() {
                "id" => {
                    let id_tok = self.peek().clone();
                    let val = self.expect_string("page id")?;
                    explicit_id = Some((val, id_tok));
                }
                "bg" | "background" | "fill" => {
                    background = Some(self.expect_color()?);
                }
                _ => {
                    return Err(self.error_at(
                        &key_tok,
                        format!("unknown `page` attribute `{key}`"),
                        Some("supported attributes: id, bg"),
                    ));
                }
            }
        }

        let (page_id, _) = self.resolve_id("page", &start_tok, explicit_id, true)?;
        let mut root_children = Vec::new();

        if self.peek().kind == TokenKind::LBrace {
            self.advance();
            self.enter_depth()?;
            while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
                let idx = root_children.len();
                let child_id = self.parse_node(None, idx, None)?;
                root_children.push(child_id);
            }
            self.leave_depth();
            self.expect_token(TokenKind::RBrace, "`}`")?;
        }

        let end_byte = self.prev_end_byte();
        self.spans.insert(
            page_id.clone(),
            SourceSpan {
                file: self.file.clone().unwrap_or_default(),
                start_byte: start_tok.start_byte,
                end_byte,
                line: start_tok.line,
                col: start_tok.col,
            },
        );
        self.doc.pages.push(PageMeta {
            id: page_id,
            name,
            background,
            root_children,
        });
        Ok(())
    }

    fn parse_node(
        &mut self,
        parent: Option<NodeId>,
        order_idx: usize,
        slot_name: Option<String>,
    ) -> DesignResult<NodeId> {
        self.enter_depth()?;
        let res = (|| {
            let (mut node, start_tok) = self.parse_node_header(parent, order_idx, slot_name)?;

            if self.peek().kind == TokenKind::LBrace {
                self.advance();
                self.parse_node_body(&mut node)?;
                self.expect_token(TokenKind::RBrace, "`}`")?;
            }

            Ok(self.finish_node(node, start_tok))
        })();
        self.leave_depth();
        res
    }

    #[inline(never)]
    fn parse_node_header(
        &mut self,
        parent: Option<NodeId>,
        order_idx: usize,
        slot_name: Option<String>,
    ) -> DesignResult<(Box<NodeRecord>, Token)> {
        let start_tok = self.peek().clone();
        let kw = self.expect_ident("node keyword")?;
        let (kind, is_artboard) = parse_node_keyword(&kw).ok_or_else(|| {
            self.error_at(&start_tok, format!("unknown node keyword `{kw}`"), None)
        })?;

        self.node_count += 1;
        if self.node_count > MAX_NODES {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_NODES",
                actual: self.node_count as u64,
                max: MAX_NODES as u64,
            });
        }
        if is_artboard {
            self.artboard_count += 1;
            if self.artboard_count > MAX_ARTBOARDS {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_ARTBOARDS",
                    actual: self.artboard_count as u64,
                    max: MAX_ARTBOARDS as u64,
                });
            }
        }

        let positional = if matches!(self.peek().kind, TokenKind::StringLit(_)) {
            self.expect_string("node name")?
        } else {
            String::new()
        };

        let mut node = Box::new(NodeRecord::default());
        node.parent = parent;
        node.order_key = format!("{order_idx:06}");
        node.kind = kind;
        node.is_artboard = is_artboard;
        node.name = positional.clone();
        node.slot_name = slot_name;

        match kind {
            NodeKind::Text | NodeKind::TextPath => {
                node.text = Some(TextData {
                    content: positional,
                    ..TextData::default()
                });
            }
            NodeKind::Icon if !positional.is_empty() => {
                node.icon_name = Some(positional);
            }
            NodeKind::Image if !positional.is_empty() => {
                node.image_asset = Some(positional);
            }
            NodeKind::Instance if !positional.is_empty() => {
                node.component_id = Some(NodeId::new(positional));
            }
            _ => {}
        }

        let mut explicit_id: Option<(String, Token)> = None;

        loop {
            if let TokenKind::StyleRef(ref_name) = &self.peek().kind {
                let ref_name = ref_name.clone();
                self.advance();
                let key = if matches!(kind, NodeKind::Text | NodeKind::TextPath) {
                    "text"
                } else {
                    "fill"
                };
                node.style_refs.insert(key.to_owned(), ref_name);
                continue;
            }
            if !self.is_attr_start() {
                break;
            }
            let key_tok = self.advance().clone();
            let key = self.expect_ident_str(&key_tok)?;
            self.expect_token(TokenKind::Eq, "`=`")?;
            if key == "id" {
                let id_tok = self.peek().clone();
                let val = self.expect_string("node id")?;
                explicit_id = Some((val, id_tok));
            } else {
                self.apply_node_attr(&mut node, &key, &key_tok)?;
            }
        }

        let (node_id, source_id) = self.resolve_id(&kw, &start_tok, explicit_id, false)?;
        node.id = node_id;
        node.source_id = source_id;

        Ok((node, start_tok))
    }

    #[inline(never)]
    fn finish_node(&mut self, node: Box<NodeRecord>, start_tok: Token) -> NodeId {
        let node_id = node.id.clone();
        let end_byte = self.prev_end_byte();
        self.spans.insert(
            node_id.clone(),
            SourceSpan {
                file: self.file.clone().unwrap_or_default(),
                start_byte: start_tok.start_byte,
                end_byte,
                line: start_tok.line,
                col: start_tok.col,
            },
        );
        self.doc.nodes.insert(node_id.clone(), *node);
        node_id
    }

    fn parse_node_body(&mut self, node: &mut NodeRecord) -> DesignResult<()> {
        let node_id = node.id.clone();
        while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
            let dtok = self.peek().clone();
            let kw = match &dtok.kind {
                TokenKind::Ident(s) => s.clone(),
                _ => {
                    return Err(self.error_at(
                        &dtok,
                        format!(
                            "unexpected token `{}` inside node body",
                            token_desc(&dtok.kind)
                        ),
                        None,
                    ));
                }
            };
            if kw == "slot" {
                self.advance();
                let sname = self.expect_string("slot name")?;
                let mut slot_children = Vec::new();
                if self.peek().kind == TokenKind::LBrace {
                    self.advance();
                    while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
                        let idx = node.children.len();
                        let child_id =
                            self.parse_node(Some(node_id.clone()), idx, Some(sname.clone()))?;
                        node.children.push(child_id.clone());
                        slot_children.push(child_id);
                    }
                    self.expect_token(TokenKind::RBrace, "`}`")?;
                }
                if node.kind == NodeKind::Instance {
                    self.slot_fills
                        .entry(node_id.clone())
                        .or_default()
                        .push(SlotFill {
                            slot_name: sname,
                            children: slot_children,
                        });
                } else {
                    self.slots
                        .entry(node_id.clone())
                        .or_default()
                        .push(SlotDecl {
                            name: sname,
                            default_children: slot_children,
                        });
                }
            } else if is_node_keyword(&kw) {
                let idx = node.children.len();
                let child_id = self.parse_node(Some(node_id.clone()), idx, None)?;
                node.children.push(child_id);
            } else {
                self.parse_node_directive(node, &kw, &dtok)?;
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn parse_node_directive(
        &mut self,
        node: &mut NodeRecord,
        kw: &str,
        dtok: &Token,
    ) -> DesignResult<()> {
        match kw {
            "fill" => {
                self.advance();
                let paint = self.parse_paint_body()?;
                node.fills.push(paint);
            }
            "stroke" => {
                self.advance();
                let stroke = self.parse_stroke_directive()?;
                node.strokes.push(stroke);
            }
            "shadow" | "inner-shadow" | "blur" | "backdrop-blur" | "effect-exotic" => {
                self.advance();
                let eff = self.parse_effect_directive(kw, dtok)?;
                node.effects.push(eff);
            }
            "mask" => {
                self.advance();
                node.is_mask = true;
                if let TokenKind::Ident(mk) = &self.peek().kind
                    && !matches!(self.peek_at(1).kind, TokenKind::Eq)
                    && let Some(parsed) = parse_mask_kind(mk)
                {
                    self.advance();
                    node.mask_kind = Some(parsed);
                } else {
                    node.mask_kind = Some(MaskKind::Alpha);
                }
            }
            "mode" => {
                self.advance();
                let col = self.expect_ident_or_string("mode collection name")?;
                if self.peek().kind == TokenKind::Eq {
                    self.advance();
                }
                let mode_name = self.expect_ident_or_string("mode value")?;
                node.pinned_modes.insert(col, mode_name);
            }
            "bind" => {
                self.advance();
                let field = self.expect_ident_or_string("binding field name")?;
                if self.peek().kind == TokenKind::Eq {
                    self.advance();
                }
                let tok_name = match &self.peek().kind {
                    TokenKind::TokenRef(t) => {
                        let t = t.clone();
                        self.advance();
                        t
                    }
                    TokenKind::StringLit(s) => {
                        let s = s.clone();
                        self.advance();
                        s
                    }
                    _ => {
                        let t = self.peek().clone();
                        return Err(self.error_at(
                            &t,
                            "expected `$token` reference after `bind`",
                            None,
                        ));
                    }
                };
                if field == "text.color"
                    && let Some(text) = &mut node.text
                    && text.default_style.color_token.is_none()
                {
                    text.default_style.color_token = Some(tok_name.clone());
                }
                node.variable_bindings.fields.insert(field, tok_name);
            }
            "style" => {
                self.advance();
                let style_key = self.expect_ident_or_string("style key")?;
                if self.peek().kind == TokenKind::Eq {
                    self.advance();
                }
                let style_ref = match &self.peek().kind {
                    TokenKind::StyleRef(r) => {
                        let r = r.clone();
                        self.advance();
                        r
                    }
                    TokenKind::StringLit(s) => {
                        let s = s.clone();
                        self.advance();
                        s
                    }
                    _ => {
                        let t = self.peek().clone();
                        return Err(self.error_at(
                            &t,
                            "expected `@style` reference after `style`",
                            None,
                        ));
                    }
                };
                node.style_refs.insert(style_key, style_ref);
            }
            "prop" => {
                self.advance();
                let prop = self.parse_component_prop()?;
                node.component_props.insert(prop.name.clone(), prop);
            }
            "override" => {
                self.advance();
                let ov = self.parse_instance_override()?;
                node.instance_overrides.push(ov);
            }
            "span" => {
                self.advance();
                let text = node.text.get_or_insert_with(TextData::default);
                self.parse_text_span(text, dtok)?;
            }
            _ => {
                return Err(self.error_at(
                    dtok,
                    format!("unexpected keyword `{kw}` inside node body"),
                    None,
                ));
            }
        }
        Ok(())
    }

    fn apply_node_attr(
        &mut self,
        node: &mut NodeRecord,
        key: &str,
        key_tok: &Token,
    ) -> DesignResult<()> {
        match key {
            "name" => {
                node.name = self.expect_string("node name")?;
            }
            "content" => {
                let s = self.expect_string("text content")?;
                let text = node.text.get_or_insert_with(TextData::default);
                text.content = s;
            }
            "component" => {
                let cid = self.expect_ident_or_string("component id")?;
                node.component_id = Some(NodeId::new(cid));
            }
            "asset" | "src" => {
                node.image_asset = Some(self.expect_string("image asset")?);
            }
            "icon" => {
                node.icon_name = Some(self.expect_string("icon name")?);
            }
            "slot" => {
                node.slot_name = Some(self.expect_string("slot name")?);
            }
            "visible" => {
                node.visible = self.expect_bool("visible")?;
            }
            "locked" => {
                node.locked = self.expect_bool("locked")?;
            }
            "opacity" => {
                if let TokenKind::TokenRef(tok) = &self.peek().kind {
                    let tok = tok.clone();
                    self.advance();
                    node.variable_bindings
                        .fields
                        .insert("opacity".to_owned(), tok);
                } else {
                    node.opacity = self.expect_f32("opacity")?;
                }
            }
            "blend" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("blend mode")?;
                node.blend_mode = parse_blend_mode(&s).ok_or_else(|| {
                    self.error_at(&tok, format!("unknown blend mode `{s}`"), None)
                })?;
            }
            "clip" | "clips" => {
                node.clips_content = self.expect_bool("clip")?;
            }
            "mask" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("mask mode")?;
                match s.as_str() {
                    "false" => {
                        node.is_mask = false;
                        node.mask_kind = None;
                    }
                    "true" => {
                        node.is_mask = true;
                        node.mask_kind = Some(MaskKind::Alpha);
                    }
                    _ => {
                        let mk = parse_mask_kind(&s).ok_or_else(|| {
                            self.error_at(
                                &tok,
                                format!("unknown mask kind `{s}`"),
                                Some("expected alpha, vector, luminance, true, or false"),
                            )
                        })?;
                        node.is_mask = true;
                        node.mask_kind = Some(mk);
                    }
                }
            }
            "x" => {
                node.transform.m02 = self.expect_f32("x")?;
            }
            "y" => {
                node.transform.m12 = self.expect_f32("y")?;
            }
            "transform" => {
                node.transform = self.parse_transform2d()?;
            }
            "w" => match &self.peek().kind {
                TokenKind::Ident(s) if s == "fill" => {
                    self.advance();
                    node.layout_sizing_h = SizingMode::Fill;
                }
                TokenKind::Ident(s) if s == "hug" => {
                    self.advance();
                    node.layout_sizing_h = SizingMode::Hug;
                }
                TokenKind::TokenRef(tok) => {
                    let tok = tok.clone();
                    self.advance();
                    node.variable_bindings
                        .fields
                        .insert("width".to_owned(), tok);
                }
                _ => {
                    node.layout_sizing_h = SizingMode::Fixed;
                    node.width = self.expect_f32("width")?;
                }
            },
            "h" => match &self.peek().kind {
                TokenKind::Ident(s) if s == "fill" => {
                    self.advance();
                    node.layout_sizing_v = SizingMode::Fill;
                }
                TokenKind::Ident(s) if s == "hug" => {
                    self.advance();
                    node.layout_sizing_v = SizingMode::Hug;
                }
                TokenKind::TokenRef(tok) => {
                    let tok = tok.clone();
                    self.advance();
                    node.variable_bindings
                        .fields
                        .insert("height".to_owned(), tok);
                }
                _ => {
                    node.layout_sizing_v = SizingMode::Fixed;
                    node.height = self.expect_f32("height")?;
                }
            },
            "width" => {
                node.width = self.expect_f32("width")?;
            }
            "height" => {
                node.height = self.expect_f32("height")?;
            }
            "size" => {
                if matches!(node.kind, NodeKind::Text | NodeKind::TextPath) {
                    if let TokenKind::TokenRef(tok) = &self.peek().kind {
                        let tok = tok.clone();
                        self.advance();
                        node.variable_bindings
                            .fields
                            .insert("font_size".to_owned(), tok);
                    } else {
                        let sz = self.expect_f32("font size")?;
                        let text = node.text.get_or_insert_with(TextData::default);
                        text.default_style.font_size = sz;
                    }
                } else if let TokenKind::TokenRef(tok) = &self.peek().kind {
                    let tok = tok.clone();
                    self.advance();
                    node.variable_bindings.fields.insert("size".to_owned(), tok);
                } else {
                    let sz = self.expect_f32("size")?;
                    node.width = sz;
                    node.height = sz;
                }
            }
            "rotation" | "rotate" => {
                node.rotation = self.expect_f32("rotation")?;
            }
            "flip-x" => {
                node.flip_x = self.expect_bool("flip-x")?;
            }
            "flip-y" => {
                node.flip_y = self.expect_bool("flip-y")?;
            }
            "min-w" => {
                node.min_width = Some(self.expect_f32("min-w")?);
            }
            "max-w" => {
                node.max_width = Some(self.expect_f32("max-w")?);
            }
            "min-h" => {
                node.min_height = Some(self.expect_f32("min-h")?);
            }
            "max-h" => {
                node.max_height = Some(self.expect_f32("max-h")?);
            }
            "constraints-h" => {
                node.constraints.horizontal = self.parse_constraint_axis()?;
            }
            "constraints-v" => {
                node.constraints.vertical = self.parse_constraint_axis()?;
            }
            "constraints" => {
                self.expect_token(TokenKind::LBracket, "`[`")?;
                node.constraints.horizontal = self.parse_constraint_axis()?;
                self.expect_token(TokenKind::Comma, "`,`")?;
                node.constraints.vertical = self.parse_constraint_axis()?;
                self.expect_token(TokenKind::RBracket, "`]`")?;
            }
            "grow" => {
                node.layout_grow = self.expect_f32("grow")?;
            }
            "align-self" => {
                node.align_self = Some(self.parse_align()?);
            }
            "position" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("position")?;
                match s.as_str() {
                    "absolute" => node.layout_positioning_absolute = true,
                    "auto" | "relative" => node.layout_positioning_absolute = false,
                    _ => {
                        return Err(self.error_at(
                            &tok,
                            format!("unknown position `{s}`"),
                            Some("expected `absolute` or `auto`"),
                        ));
                    }
                }
            }
            "absolute" => {
                node.layout_positioning_absolute = self.expect_bool("absolute")?;
            }
            "grid-row" => {
                let gp = node
                    .grid_placement
                    .get_or_insert_with(GridPlacement::default);
                gp.row = Some(self.expect_u32("grid-row")?);
            }
            "grid-col" => {
                let gp = node
                    .grid_placement
                    .get_or_insert_with(GridPlacement::default);
                gp.col = Some(self.expect_u32("grid-col")?);
            }
            "row-span" => {
                let gp = node
                    .grid_placement
                    .get_or_insert_with(GridPlacement::default);
                gp.row_span = self.expect_u32("row-span")?;
            }
            "col-span" => {
                let gp = node
                    .grid_placement
                    .get_or_insert_with(GridPlacement::default);
                gp.col_span = self.expect_u32("col-span")?;
            }
            "layout" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("layout mode")?;
                let mode = match s.as_str() {
                    "none" => LayoutMode::None,
                    "row" | "horizontal" => LayoutMode::Horizontal,
                    "column" | "col" | "vertical" => LayoutMode::Vertical,
                    "grid" => LayoutMode::Grid,
                    _ => {
                        return Err(self.error_at(
                            &tok,
                            format!("unknown layout mode `{s}`"),
                            Some("expected row, column, grid, or none"),
                        ));
                    }
                };
                let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                al.mode = mode;
            }
            "wrap" => {
                let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                al.wrap = self.expect_bool("wrap")?;
            }
            "justify" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("justify")?;
                let j = match s.as_str() {
                    "start" => Justify::Start,
                    "center" => Justify::Center,
                    "end" => Justify::End,
                    "between" | "space-between" => Justify::SpaceBetween,
                    "around" | "space-around" => Justify::SpaceAround,
                    "evenly" | "space-evenly" => Justify::SpaceEvenly,
                    _ => {
                        return Err(self.error_at(
                            &tok,
                            format!("unknown justify `{s}`"),
                            Some("expected start, center, end, between, around, or evenly"),
                        ));
                    }
                };
                let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                al.justify = j;
            }
            "items" | "align-items" => {
                let a = self.parse_align()?;
                let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                al.align_items = a;
            }
            "align-content" => {
                let a = self.parse_align()?;
                let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                al.align_content = Some(a);
            }
            "gap" => {
                if let TokenKind::TokenRef(tok) = &self.peek().kind {
                    let tok = tok.clone();
                    self.advance();
                    node.variable_bindings.fields.insert("gap".to_owned(), tok);
                } else {
                    let g = self.expect_f32("gap")?;
                    let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                    al.gap = g;
                }
            }
            "row-gap" | "counter-gap" => {
                let g = self.expect_f32("row-gap")?;
                let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                al.counter_axis_spacing = Some(g);
            }
            "p" => {
                if let TokenKind::TokenRef(tok) = &self.peek().kind {
                    let tok = tok.clone();
                    self.advance();
                    node.variable_bindings
                        .fields
                        .insert("padding".to_owned(), tok);
                } else {
                    let v = self.expect_f32("padding")?;
                    let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                    al.padding = crate::ir::Padding::uniform(v);
                }
            }
            "px" => {
                if let TokenKind::TokenRef(tok) = &self.peek().kind {
                    let tok = tok.clone();
                    self.advance();
                    node.variable_bindings
                        .fields
                        .insert("padding_x".to_owned(), tok);
                } else {
                    let v = self.expect_f32("horizontal padding")?;
                    let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                    al.padding.left = v;
                    al.padding.right = v;
                }
            }
            "py" => {
                if let TokenKind::TokenRef(tok) = &self.peek().kind {
                    let tok = tok.clone();
                    self.advance();
                    node.variable_bindings
                        .fields
                        .insert("padding_y".to_owned(), tok);
                } else {
                    let v = self.expect_f32("vertical padding")?;
                    let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                    al.padding.top = v;
                    al.padding.bottom = v;
                }
            }
            "pt" => {
                let v = self.expect_f32("padding top")?;
                let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                al.padding.top = v;
            }
            "pr" => {
                let v = self.expect_f32("padding right")?;
                let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                al.padding.right = v;
            }
            "pb" => {
                let v = self.expect_f32("padding bottom")?;
                let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                al.padding.bottom = v;
            }
            "pl" => {
                let v = self.expect_f32("padding left")?;
                let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                al.padding.left = v;
            }
            "padding" => {
                let vals = self.parse_f32_array(4, "padding")?;
                let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                al.padding.top = vals[0];
                al.padding.right = vals[1];
                al.padding.bottom = vals[2];
                al.padding.left = vals[3];
            }
            "reverse-z" => {
                let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                al.reverse_z_index = self.expect_bool("reverse-z")?;
            }
            "strokes-in-layout" => {
                let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                al.strokes_included_in_layout = self.expect_bool("strokes-in-layout")?;
            }
            "cols" | "grid-cols" => {
                let tracks = self.parse_grid_track_list()?;
                let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                al.grid_columns = tracks;
            }
            "rows" | "grid-rows" => {
                let tracks = self.parse_grid_track_list()?;
                let al = node.auto_layout.get_or_insert_with(AutoLayout::default);
                al.grid_rows = tracks;
            }
            "fill" => {
                if let TokenKind::StyleRef(sref) = &self.peek().kind {
                    let sref = sref.clone();
                    self.advance();
                    node.style_refs.insert("fill".to_owned(), sref);
                } else {
                    let paint = self.parse_inline_fill_value()?;
                    if let PaintKind::Solid {
                        token_ref: Some(tok),
                        ..
                    } = &paint.kind
                    {
                        node.variable_bindings
                            .fields
                            .insert("fill".to_owned(), tok.clone());
                    }
                    node.fills.push(paint);
                }
            }
            "color" => {
                if matches!(node.kind, NodeKind::Text | NodeKind::TextPath) {
                    let text = node.text.get_or_insert_with(TextData::default);
                    if let TokenKind::TokenRef(tok) = &self.peek().kind {
                        let tok = tok.clone();
                        self.advance();
                        text.default_style.color_token = Some(tok.clone());
                        node.variable_bindings
                            .fields
                            .insert("text.color".to_owned(), tok);
                    } else {
                        text.default_style.color = Some(self.expect_color()?);
                    }
                } else {
                    let paint = self.parse_inline_fill_value()?;
                    if let PaintKind::Solid {
                        token_ref: Some(tok),
                        ..
                    } = &paint.kind
                    {
                        node.variable_bindings
                            .fields
                            .insert("fill".to_owned(), tok.clone());
                    }
                    node.fills.push(paint);
                }
            }
            "radius" => {
                if let TokenKind::TokenRef(tok) = &self.peek().kind {
                    let tok = tok.clone();
                    self.advance();
                    node.variable_bindings
                        .fields
                        .insert("corner_radii".to_owned(), tok);
                } else if self.peek().kind == TokenKind::LBracket {
                    let vals = self.parse_f32_array(4, "radius")?;
                    node.corner_radii = CornerRadii {
                        top_left: vals[0],
                        top_right: vals[1],
                        bottom_right: vals[2],
                        bottom_left: vals[3],
                    };
                } else {
                    node.corner_radii = CornerRadii::uniform(self.expect_f32("radius")?);
                }
            }
            "corner-smoothing" => {
                node.corner_smoothing = self.expect_f32("corner-smoothing")?;
            }
            "stroke" => {
                if let TokenKind::StyleRef(sref) = &self.peek().kind {
                    let sref = sref.clone();
                    self.advance();
                    node.style_refs.insert("stroke".to_owned(), sref);
                } else {
                    let paint = self.parse_inline_fill_value()?;
                    if let PaintKind::Solid {
                        token_ref: Some(tok),
                        ..
                    } = &paint.kind
                    {
                        node.variable_bindings
                            .fields
                            .insert("stroke".to_owned(), tok.clone());
                    }
                    if let Some(existing) = node.strokes.first_mut() {
                        existing.paint = paint;
                    } else {
                        node.strokes.push(Stroke {
                            paint,
                            ..Stroke::default()
                        });
                    }
                }
            }
            "stroke-width" | "stroke-weight" => {
                if let TokenKind::TokenRef(tok) = &self.peek().kind {
                    let tok = tok.clone();
                    self.advance();
                    node.variable_bindings
                        .fields
                        .insert("stroke_weight".to_owned(), tok);
                } else {
                    let w = self.expect_f32("stroke-width")?;
                    if let Some(existing) = node.strokes.first_mut() {
                        existing.weight = w;
                    } else {
                        node.strokes.push(Stroke {
                            weight: w,
                            ..Stroke::default()
                        });
                    }
                }
            }
            "stroke-align" => {
                let align = self.parse_stroke_align()?;
                if let Some(existing) = node.strokes.first_mut() {
                    existing.align = align;
                } else {
                    node.strokes.push(Stroke {
                        align,
                        ..Stroke::default()
                    });
                }
            }
            "stroke-weights" => {
                let vals = self.parse_f32_array(4, "stroke-weights")?;
                node.stroke_weights = Some(StrokeWeights {
                    top: vals[0],
                    right: vals[1],
                    bottom: vals[2],
                    left: vals[3],
                });
            }
            "text-style" => {
                let sref = self.expect_style_ref()?;
                node.style_refs.insert("text".to_owned(), sref);
            }
            "effect" => {
                let sref = self.expect_style_ref()?;
                node.style_refs.insert("effect".to_owned(), sref);
            }
            "grid" => {
                let sref = self.expect_style_ref()?;
                node.style_refs.insert("grid".to_owned(), sref);
            }
            "style" => {
                let sref = self.expect_style_ref()?;
                node.style_refs.insert("style".to_owned(), sref);
            }
            "op" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("boolean op")?;
                node.boolean_op = Some(match s.as_str() {
                    "union" => BooleanOp::Union,
                    "subtract" => BooleanOp::Subtract,
                    "intersect" => BooleanOp::Intersect,
                    "exclude" => BooleanOp::Exclude,
                    _ => {
                        return Err(self.error_at(
                            &tok,
                            format!("unknown boolean op `{s}`"),
                            Some("expected union, subtract, intersect, or exclude"),
                        ));
                    }
                });
            }
            "sides" | "points" => {
                let sides = self.expect_u32(key)?;
                if sides > MAX_POLYGON_SIDES {
                    return Err(DesignError::LimitExceeded {
                        limit: "MAX_POLYGON_SIDES",
                        actual: u64::from(sides),
                        max: u64::from(MAX_POLYGON_SIDES),
                    });
                }
                node.polygon_sides = Some(sides);
            }
            "inner-radius" => {
                node.star_inner_radius = Some(self.expect_f32("inner-radius")?);
            }
            "arc" => {
                let vals = self.parse_f32_array(3, "arc")?;
                node.ellipse_arc = Some(EllipseArc {
                    start_angle: vals[0],
                    end_angle: vals[1],
                    inner_radius: vals[2],
                });
            }
            "path" => {
                let cmd = self.expect_string("vector path")?;
                let v = node.vector.get_or_insert_with(VectorData::default);
                v.path_commands.push(cmd);
            }
            "paths" => {
                let cmds = self.parse_string_array("vector paths")?;
                let v = node.vector.get_or_insert_with(VectorData::default);
                v.path_commands = cmds;
            }
            "path-windings" => {
                let rules = self.parse_string_array("vector path windings")?;
                let v = node.vector.get_or_insert_with(VectorData::default);
                v.path_winding_rules = rules;
            }
            "stroke-path" => {
                let cmd = self.expect_string("vector stroke path")?;
                let v = node.vector.get_or_insert_with(VectorData::default);
                v.stroke_path_commands.push(cmd);
            }
            "stroke-paths" => {
                let cmds = self.parse_string_array("vector stroke paths")?;
                let v = node.vector.get_or_insert_with(VectorData::default);
                v.stroke_path_commands = cmds;
            }
            "baked-stroke-path" => {
                let cmd = self.expect_string("vector baked stroke path")?;
                let v = node.vector.get_or_insert_with(VectorData::default);
                v.baked_stroke_paths.push(cmd);
            }
            "baked-stroke-paths" => {
                let cmds = self.parse_string_array("vector baked stroke paths")?;
                let v = node.vector.get_or_insert_with(VectorData::default);
                v.baked_stroke_paths = cmds;
            }
            "baked-stroke-windings" => {
                let rules = self.parse_string_array("vector baked stroke windings")?;
                let v = node.vector.get_or_insert_with(VectorData::default);
                v.baked_stroke_windings = rules;
            }
            "winding" => {
                let w = self.expect_ident_or_string("winding rule")?;
                let v = node.vector.get_or_insert_with(VectorData::default);
                v.winding_rule = Some(w);
            }
            "vector-network-blob" => {
                let idx = self.expect_u32("vector-network-blob")?;
                let v = node.vector.get_or_insert_with(VectorData::default);
                v.network_blob_index = Some(idx);
            }
            "fill-geometry-blobs" => {
                let blobs = self.parse_u32_array("fill-geometry-blobs")?;
                let v = node.vector.get_or_insert_with(VectorData::default);
                v.fill_geometry_blobs = blobs;
            }
            "stroke-geometry-blobs" => {
                let blobs = self.parse_u32_array("stroke-geometry-blobs")?;
                let v = node.vector.get_or_insert_with(VectorData::default);
                v.stroke_geometry_blobs = blobs;
            }
            "mode" => {
                let raw = self.expect_string("mode pin")?;
                if let Some((col, m)) = raw.split_once(':') {
                    node.pinned_modes.insert(col.to_owned(), m.to_owned());
                } else {
                    return Err(self.error_at(
                        key_tok,
                        format!("invalid inline mode `{raw}`"),
                        Some("use `mode=\"Collection:mode\"` or a `mode Collection = mode` block directive"),
                    ));
                }
            }
            "align" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("text align")?;
                let a = match s.as_str() {
                    "left" => TextAlign::Left,
                    "center" => TextAlign::Center,
                    "right" => TextAlign::Right,
                    "justified" | "justify" => TextAlign::Justified,
                    _ => {
                        return Err(self.error_at(&tok, format!("unknown text align `{s}`"), None));
                    }
                };
                let text = node.text.get_or_insert_with(TextData::default);
                text.align = a;
            }
            "align-v" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("vertical text align")?;
                let a = match s.as_str() {
                    "top" => TextAlignVertical::Top,
                    "center" => TextAlignVertical::Center,
                    "bottom" => TextAlignVertical::Bottom,
                    _ => {
                        return Err(self.error_at(
                            &tok,
                            format!("unknown vertical text align `{s}`"),
                            None,
                        ));
                    }
                };
                let text = node.text.get_or_insert_with(TextData::default);
                text.align_vertical = a;
            }
            "auto-resize" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("text auto-resize")?;
                let r = match s.as_str() {
                    "none" => TextAutoResize::None,
                    "width-and-height" => TextAutoResize::WidthAndHeight,
                    "height" => TextAutoResize::Height,
                    "truncate" => TextAutoResize::Truncate,
                    _ => {
                        return Err(self.error_at(
                            &tok,
                            format!("unknown auto-resize `{s}`"),
                            None,
                        ));
                    }
                };
                let text = node.text.get_or_insert_with(TextData::default);
                text.auto_resize = r;
            }
            "paragraph-spacing" => {
                let v = self.expect_f32("paragraph-spacing")?;
                let text = node.text.get_or_insert_with(TextData::default);
                text.paragraph_spacing = v;
            }
            "paragraph-indent" => {
                let v = self.expect_f32("paragraph-indent")?;
                let text = node.text.get_or_insert_with(TextData::default);
                text.paragraph_indent = v;
            }
            "list" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("list style")?;
                let l = match s.as_str() {
                    "none" => ListStyle::None,
                    "ordered" => ListStyle::Ordered,
                    "unordered" => ListStyle::Unordered,
                    _ => {
                        return Err(self.error_at(&tok, format!("unknown list style `{s}`"), None));
                    }
                };
                let text = node.text.get_or_insert_with(TextData::default);
                text.list_style = l;
            }
            "max-lines" => {
                let v = self.expect_u32("max-lines")?;
                let text = node.text.get_or_insert_with(TextData::default);
                text.max_lines = Some(v);
            }
            _ => {
                let text = node.text.get_or_insert_with(TextData::default);
                if !self.apply_text_style_attr(&mut text.default_style, key)? {
                    if !matches!(node.kind, NodeKind::Text | NodeKind::TextPath) {
                        node.text = None;
                    }
                    return Err(self.error_at(key_tok, format!("unknown attribute `{key}`"), None));
                }
            }
        }
        Ok(())
    }

    fn apply_text_style_attr(&mut self, ts: &mut TextStyle, key: &str) -> DesignResult<bool> {
        match key {
            "font" => {
                ts.font.family = self.expect_string("font family")?;
            }
            "font-style" => {
                ts.font.style = self.expect_string("font style")?;
            }
            "weight" => {
                let w = self.expect_u32("font weight")?;
                ts.font.weight = u16::try_from(w).unwrap_or(u16::MAX);
            }
            "italic" => {
                ts.font.italic = self.expect_bool("italic")?;
            }
            "size" => {
                ts.font_size = self.expect_f32("font size")?;
            }
            "line-height" => {
                if matches!(&self.peek().kind, TokenKind::Ident(s) if s == "auto") {
                    self.advance();
                    ts.line_height = LineHeight::Auto;
                } else {
                    let v = self.expect_f32("line-height")?;
                    if self.peek().kind == TokenKind::Percent {
                        self.advance();
                        ts.line_height = LineHeight::Percent(v);
                    } else {
                        ts.line_height = LineHeight::Pixels(v);
                    }
                }
            }
            "letter-spacing" => {
                let v = self.expect_f32("letter-spacing")?;
                if self.peek().kind == TokenKind::Percent {
                    self.advance();
                    ts.letter_spacing = LetterSpacing::Percent(v);
                } else {
                    ts.letter_spacing = LetterSpacing::Pixels(v);
                }
            }
            "color" => {
                if let TokenKind::TokenRef(tok) = &self.peek().kind {
                    let tok = tok.clone();
                    self.advance();
                    ts.color_token = Some(tok);
                } else {
                    ts.color = Some(self.expect_color()?);
                }
            }
            "color-token" => {
                if let TokenKind::TokenRef(tok) = &self.peek().kind {
                    let tok = tok.clone();
                    self.advance();
                    ts.color_token = Some(tok);
                } else {
                    ts.color_token = Some(self.expect_string("color token")?);
                }
            }
            "case" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("text case")?;
                ts.text_case = match s.as_str() {
                    "original" => TextCase::Original,
                    "upper" => TextCase::Upper,
                    "lower" => TextCase::Lower,
                    "title" => TextCase::Title,
                    "small-caps" => TextCase::SmallCaps,
                    "small-caps-forced" => TextCase::SmallCapsForced,
                    _ => {
                        return Err(self.error_at(&tok, format!("unknown text case `{s}`"), None));
                    }
                };
            }
            "decoration" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("text decoration")?;
                ts.decoration = match s.as_str() {
                    "none" => TextDecoration::None,
                    "underline" => TextDecoration::Underline,
                    "strikethrough" => TextDecoration::Strikethrough,
                    _ => {
                        return Err(self.error_at(
                            &tok,
                            format!("unknown text decoration `{s}`"),
                            None,
                        ));
                    }
                };
            }
            "opentype" => {
                self.expect_token(TokenKind::LBrace, "`{`")?;
                while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
                    let tag = self.expect_ident_or_string("opentype feature tag")?;
                    if matches!(self.peek().kind, TokenKind::Eq | TokenKind::Colon) {
                        self.advance();
                    }
                    let val = self.expect_u32("opentype feature value")?;
                    ts.opentype_features.insert(tag, val);
                    if self.peek().kind == TokenKind::Comma {
                        self.advance();
                    }
                }
                self.expect_token(TokenKind::RBrace, "`}`")?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn parse_text_span(&mut self, text: &mut TextData, span_tok: &Token) -> DesignResult<()> {
        let mut start_opt: Option<usize> = None;
        let mut end_opt: Option<usize> = None;
        let mut style = if matches!(self.peek().kind, TokenKind::StringLit(_)) {
            let chunk = self.expect_string("span text")?;
            let start = text.content.len();
            text.content.push_str(&chunk);
            let end = text.content.len();
            start_opt = Some(start);
            end_opt = Some(end);
            text.default_style.clone()
        } else {
            TextStyle::default()
        };

        while self.is_attr_start() {
            let key_tok = self.advance().clone();
            let key = self.expect_ident_str(&key_tok)?;
            self.expect_token(TokenKind::Eq, "`=`")?;
            match key.as_str() {
                "start" => start_opt = Some(self.expect_u32("span start")? as usize),
                "end" => end_opt = Some(self.expect_u32("span end")? as usize),
                _ => {
                    if !self.apply_text_style_attr(&mut style, &key)? {
                        return Err(self.error_at(
                            &key_tok,
                            format!("unknown `span` attribute `{key}`"),
                            None,
                        ));
                    }
                }
            }
        }

        let start = start_opt.ok_or_else(|| {
            self.error_at(
                span_tok,
                "`span` requires either inline text or `start=...` and `end=...`",
                None,
            )
        })?;
        let end =
            end_opt.ok_or_else(|| self.error_at(span_tok, "`span` requires `end=...`", None))?;

        if start > end
            || end > text.content.len()
            || !text.content.is_char_boundary(start)
            || !text.content.is_char_boundary(end)
        {
            return Err(self.error_at(
                span_tok,
                format!(
                    "invalid span byte range [{start}..{end}] for text of length {}",
                    text.content.len()
                ),
                None,
            ));
        }

        text.runs.push(TextRun { start, end, style });
        Ok(())
    }

    fn parse_inline_fill_value(&mut self) -> DesignResult<Paint> {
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
        let tok = self.peek().clone();
        match &tok.kind {
            TokenKind::TokenRef(name) => {
                let name = name.clone();
                self.advance();
                Ok(Paint {
                    kind: PaintKind::Solid {
                        color: ColorRgba::default(),
                        token_ref: Some(name),
                    },
                    ..Paint::default()
                })
            }
            _ => Err(self.error_at(
                &tok,
                format!(
                    "expected color or `$token` for fill, found `{}`",
                    token_desc(&tok.kind)
                ),
                None,
            )),
        }
    }

    fn parse_paint_head(&mut self) -> DesignResult<Paint> {
        let mut paint = Paint::default();
        if self.is_color_start() {
            let color = self.expect_color()?;
            paint.kind = PaintKind::Solid {
                color,
                token_ref: None,
            };
            return Ok(paint);
        }
        let tok = self.peek().clone();

        match &tok.kind {
            TokenKind::TokenRef(name) => {
                let name = name.clone();
                self.advance();
                paint.kind = PaintKind::Solid {
                    color: ColorRgba::default(),
                    token_ref: Some(name),
                };
            }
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
                    },
                    "radial" => PaintKind::GradientRadial {
                        stops,
                        transform: Transform2D::identity(),
                    },
                    "angular" => PaintKind::GradientAngular {
                        stops,
                        transform: Transform2D::identity(),
                    },
                    _ => PaintKind::GradientDiamond {
                        stops,
                        transform: Transform2D::identity(),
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
                let raw = self.parse_json_value()?;
                paint.kind = PaintKind::Pattern { raw };
            }
            TokenKind::Ident(s) if s == "custom" => {
                self.advance();
                let kind = self.expect_string("custom paint kind")?;
                let raw = self.parse_json_value()?;
                paint.kind = PaintKind::Custom { kind, raw };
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

    fn parse_paint_body(&mut self) -> DesignResult<Paint> {
        let mut paint = self.parse_paint_head()?;
        while self.is_attr_start() {
            let key_tok = self.advance().clone();
            let key = self.expect_ident_str(&key_tok)?;
            self.expect_token(TokenKind::Eq, "`=`")?;
            if !self.apply_paint_attr(&mut paint, &key, &key_tok)? {
                return Err(self.error_at(
                    &key_tok,
                    format!("unknown paint attribute `{key}`"),
                    None,
                ));
            }
        }
        Ok(paint)
    }

    fn apply_paint_attr(
        &mut self,
        paint: &mut Paint,
        key: &str,
        key_tok: &Token,
    ) -> DesignResult<bool> {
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
                    if let TokenKind::TokenRef(tok) = &self.peek().kind {
                        let tok = tok.clone();
                        self.advance();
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
                    *token_ref = Some(self.expect_string("paint token")?);
                } else {
                    return Err(self.error_at(
                        key_tok,
                        "`token` is only valid on solid paints",
                        None,
                    ));
                }
            }
            "transform" => {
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
            } else if let TokenKind::TokenRef(t) = &self.peek().kind {
                token_ref = Some(t.clone());
                self.advance();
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

    fn parse_stroke_directive(&mut self) -> DesignResult<Stroke> {
        let mut stroke = Stroke::default();
        if !self.is_attr_start() {
            if self.is_color_start() {
                let color = self.expect_color()?;
                stroke.paint.kind = PaintKind::Solid {
                    color,
                    token_ref: None,
                };
            } else {
                let tok = self.peek().clone();
                match &tok.kind {
                    TokenKind::TokenRef(name) => {
                        let name = name.clone();
                        self.advance();
                        stroke.paint.kind = PaintKind::Solid {
                            color: ColorRgba::default(),
                            token_ref: Some(name),
                        };
                    }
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
                        stroke.paint = self.parse_paint_head()?;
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
                "cap" => {
                    let tok = self.peek().clone();
                    let s = self.expect_ident("stroke cap")?;
                    stroke.cap = match s.as_str() {
                        "none" => StrokeCap::None,
                        "round" => StrokeCap::Round,
                        "square" => StrokeCap::Square,
                        "line-arrow" => StrokeCap::LineArrow,
                        "triangle-arrow" => StrokeCap::TriangleArrow,
                        _ => {
                            return Err(self.error_at(
                                &tok,
                                format!("unknown stroke cap `{s}`"),
                                None,
                            ));
                        }
                    };
                }
                "join" => {
                    let tok = self.peek().clone();
                    let s = self.expect_ident("stroke join")?;
                    stroke.join = match s.as_str() {
                        "miter" => StrokeJoin::Miter,
                        "bevel" => StrokeJoin::Bevel,
                        "round" => StrokeJoin::Round,
                        _ => {
                            return Err(self.error_at(
                                &tok,
                                format!("unknown stroke join `{s}`"),
                                None,
                            ));
                        }
                    };
                }
                "miter" => stroke.miter_limit = self.expect_f32("stroke miter limit")?,
                "dash" => stroke.dash_pattern = self.parse_f32_list("stroke dash")?,
                _ => {
                    if !self.apply_paint_attr(&mut stroke.paint, &key, &key_tok)? {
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

    fn parse_effect_directive(&mut self, kw: &str, kw_tok: &Token) -> DesignResult<Effect> {
        let mut visible = true;
        let mut blend_mode = BlendMode::Normal;

        match kw {
            "shadow" | "inner-shadow" => {
                let mut color = ColorRgba::default();
                let mut offset_x = 0.0f32;
                let mut offset_y = 0.0f32;
                let mut radius = 0.0f32;
                let mut spread = 0.0f32;
                let mut behind = false;

                while self.is_attr_start() {
                    let key_tok = self.advance().clone();
                    let key = self.expect_ident_str(&key_tok)?;
                    self.expect_token(TokenKind::Eq, "`=`")?;
                    match key.as_str() {
                        "x" => offset_x = self.expect_f32("shadow x")?,
                        "y" => offset_y = self.expect_f32("shadow y")?,
                        "blur" | "radius" => radius = self.expect_f32("shadow blur")?,
                        "spread" => spread = self.expect_f32("shadow spread")?,
                        "color" => color = self.expect_color()?,
                        "behind" => behind = self.expect_bool("shadow behind")?,
                        "visible" => visible = self.expect_bool("effect visible")?,
                        "blend" => {
                            let tok = self.peek().clone();
                            let s = self.expect_ident("effect blend")?;
                            blend_mode = parse_blend_mode(&s).ok_or_else(|| {
                                self.error_at(&tok, format!("unknown blend mode `{s}`"), None)
                            })?;
                        }
                        _ => {
                            return Err(self.error_at(
                                &key_tok,
                                format!("unknown `{kw}` attribute `{key}`"),
                                None,
                            ));
                        }
                    }
                }

                let kind = if kw == "shadow" {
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
                };
                Ok(Effect {
                    visible,
                    blend_mode,
                    kind,
                })
            }
            "blur" | "backdrop-blur" => {
                let mut radius = if matches!(self.peek().kind, TokenKind::Number(_)) {
                    self.expect_f32("blur radius")?
                } else {
                    0.0
                };
                while self.is_attr_start() {
                    let key_tok = self.advance().clone();
                    let key = self.expect_ident_str(&key_tok)?;
                    self.expect_token(TokenKind::Eq, "`=`")?;
                    match key.as_str() {
                        "radius" => radius = self.expect_f32("blur radius")?,
                        "visible" => visible = self.expect_bool("effect visible")?,
                        "blend" => {
                            let tok = self.peek().clone();
                            let s = self.expect_ident("effect blend")?;
                            blend_mode = parse_blend_mode(&s).ok_or_else(|| {
                                self.error_at(&tok, format!("unknown blend mode `{s}`"), None)
                            })?;
                        }
                        _ => {
                            return Err(self.error_at(
                                &key_tok,
                                format!("unknown `{kw}` attribute `{key}`"),
                                None,
                            ));
                        }
                    }
                }
                let kind = if kw == "blur" {
                    EffectKind::LayerBlur { radius }
                } else {
                    EffectKind::BackgroundBlur { radius }
                };
                Ok(Effect {
                    visible,
                    blend_mode,
                    kind,
                })
            }
            "effect-exotic" => {
                let kind_name = self.expect_string("exotic effect kind")?;
                let raw = self.parse_json_value()?;
                while self.is_attr_start() {
                    let key_tok = self.advance().clone();
                    let key = self.expect_ident_str(&key_tok)?;
                    self.expect_token(TokenKind::Eq, "`=`")?;
                    match key.as_str() {
                        "visible" => visible = self.expect_bool("effect visible")?,
                        "blend" => {
                            let tok = self.peek().clone();
                            let s = self.expect_ident("effect blend")?;
                            blend_mode = parse_blend_mode(&s).ok_or_else(|| {
                                self.error_at(&tok, format!("unknown blend mode `{s}`"), None)
                            })?;
                        }
                        _ => {
                            return Err(self.error_at(
                                &key_tok,
                                format!("unknown `effect-exotic` attribute `{key}`"),
                                None,
                            ));
                        }
                    }
                }
                Ok(Effect {
                    visible,
                    blend_mode,
                    kind: EffectKind::Exotic {
                        kind: kind_name,
                        raw,
                    },
                })
            }
            _ => Err(self.error_at(kw_tok, format!("unknown effect `{kw}`"), None)),
        }
    }

    fn parse_component_prop(&mut self) -> DesignResult<ComponentPropDef> {
        let name = self.expect_ident_or_string("component prop name")?;
        let mut prop_type = ComponentPropType::Boolean;
        let mut default_value = serde_json::Value::Null;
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
                    default_value = self.parse_json_value()?;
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

    fn parse_instance_override(&mut self) -> DesignResult<InstanceOverride> {
        let start_tok = self.peek().clone();
        let target_path = self.expect_ident_or_string("override target path")?;

        if self.peek().kind == TokenKind::Eq {
            self.advance();
            let val = self.parse_json_value()?;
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

        if !self.is_attr_start() {
            return Err(self.error_at(
                &start_tok,
                "expected override value (`text=`, `icon=`, `image=`, `visible=`, `fill=`, `prop=`, or `{ ... }`)",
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
            "prop" => OverrideValue::Property(self.parse_json_value()?),
            _ => {
                return Err(self.error_at(
                    &key_tok,
                    format!("unknown `override` attribute `{key}`"),
                    Some("expected text, icon, image, visible, fill, or prop"),
                ));
            }
        };

        Ok(InstanceOverride { target_path, value })
    }

    fn resolve_id(
        &mut self,
        kw: &str,
        start_tok: &Token,
        explicit: Option<(String, Token)>,
        is_page: bool,
    ) -> DesignResult<(NodeId, Option<SourceId>)> {
        match explicit {
            Some((id_str, id_tok)) => {
                if !self.seen_ids.insert(id_str.clone()) {
                    return Err(self.error_at(
                        &id_tok,
                        format!("duplicate node id `{id_str}`"),
                        Some("every node and page in a module must have a unique id"),
                    ));
                }
                match self.mode {
                    ParseMode::Strict | ParseMode::DraftAssignIds => {
                        if !is_valid_source_id(&id_str) {
                            return Err(self.error_at(
                                &id_tok,
                                format!("invalid SourceId `{id_str}`"),
                                Some("expected dot-kebab-case like `header.title`"),
                            ));
                        }
                        Ok((
                            NodeId::new(id_str.clone()),
                            Some(SourceId::new_unchecked(id_str)),
                        ))
                    }
                    ParseMode::LosslessImport => {
                        let source_id = is_valid_source_id(&id_str)
                            .then(|| SourceId::new_unchecked(id_str.clone()));
                        Ok((NodeId::new(id_str), source_id))
                    }
                }
            }
            None => match self.mode {
                ParseMode::Strict => Err(self.error_at(
                    start_tok,
                    format!("missing required `id` attribute on `{kw}`"),
                    Some("add an explicit `id=\"...\"` in strict mode"),
                )),
                ParseMode::DraftAssignIds | ParseMode::LosslessImport => {
                    let placeholder = loop {
                        let candidate = format!("{MISSING_ID_PREFIX}{}", self.missing_counter);
                        self.missing_counter += 1;
                        if !self.reserved_literals.contains(&candidate)
                            && self.seen_ids.insert(candidate.clone())
                        {
                            break candidate;
                        }
                    };
                    let id = NodeId::new(placeholder);
                    if is_page {
                        self.missing_page_ids.insert(id.clone());
                    } else {
                        self.missing_node_ids.insert(id.clone());
                    }
                    Ok((id, None))
                }
            },
        }
    }

    fn parse_json_value(&mut self) -> DesignResult<serde_json::Value> {
        let tok = self.peek().clone();
        match &tok.kind {
            TokenKind::StringLit(s) => {
                let s = s.clone();
                self.advance();
                Ok(serde_json::Value::String(s))
            }
            TokenKind::Number(n) => {
                let n = *n;
                self.advance();
                let raw = &self.source[tok.start_byte..tok.end_byte];
                if !raw.contains(['.', 'e', 'E']) {
                    if let Ok(i) = raw.parse::<i64>() {
                        return Ok(serde_json::Value::Number(i.into()));
                    }
                    if let Ok(u) = raw.parse::<u64>() {
                        return Ok(serde_json::Value::Number(u.into()));
                    }
                }
                let num = serde_json::Number::from_f64(n)
                    .ok_or_else(|| self.error_at(&tok, "non-finite JSON number", None))?;
                Ok(serde_json::Value::Number(num))
            }
            TokenKind::Ident(s) if s == "true" => {
                self.advance();
                Ok(serde_json::Value::Bool(true))
            }
            TokenKind::Ident(s) if s == "false" => {
                self.advance();
                Ok(serde_json::Value::Bool(false))
            }
            TokenKind::Ident(s) if s == "null" => {
                self.advance();
                Ok(serde_json::Value::Null)
            }
            TokenKind::LBracket => {
                self.advance();
                self.enter_depth()?;
                let mut items = Vec::new();
                while !self.is_eof() && self.peek().kind != TokenKind::RBracket {
                    items.push(self.parse_json_value()?);
                    if self.peek().kind == TokenKind::Comma {
                        self.advance();
                    } else {
                        break;
                    }
                }
                self.leave_depth();
                self.expect_token(TokenKind::RBracket, "`]`")?;
                Ok(serde_json::Value::Array(items))
            }
            TokenKind::LBrace => {
                self.advance();
                self.enter_depth()?;
                let mut map = serde_json::Map::new();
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
                    let v = self.parse_json_value()?;
                    map.insert(k, v);
                    if self.peek().kind == TokenKind::Comma {
                        self.advance();
                    } else {
                        break;
                    }
                }
                self.leave_depth();
                self.expect_token(TokenKind::RBrace, "`}`")?;
                Ok(serde_json::Value::Object(map))
            }
            _ => Err(self.error_at(
                &tok,
                format!("expected JSON value, found `{}`", token_desc(&tok.kind)),
                None,
            )),
        }
    }

    fn parse_transform2d(&mut self) -> DesignResult<Transform2D> {
        let vals = self.parse_f32_array(6, "transform")?;
        Ok(Transform2D {
            m00: vals[0],
            m01: vals[1],
            m02: vals[2],
            m10: vals[3],
            m11: vals[4],
            m12: vals[5],
        })
    }

    fn parse_f32_array(&mut self, expected_len: usize, label: &str) -> DesignResult<Vec<f32>> {
        let start = self.peek().clone();
        let vals = self.parse_f32_list(label)?;
        if vals.len() != expected_len {
            return Err(self.error_at(
                &start,
                format!(
                    "`{label}` expects {expected_len} numbers, found {}",
                    vals.len()
                ),
                None,
            ));
        }
        Ok(vals)
    }

    fn parse_f32_list(&mut self, label: &str) -> DesignResult<Vec<f32>> {
        self.expect_token(TokenKind::LBracket, "`[`")?;
        let mut vals = Vec::new();
        while !self.is_eof() && self.peek().kind != TokenKind::RBracket {
            vals.push(self.expect_f32(label)?);
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect_token(TokenKind::RBracket, "`]`")?;
        Ok(vals)
    }

    fn parse_string_array(&mut self, label: &str) -> DesignResult<Vec<String>> {
        self.expect_token(TokenKind::LBracket, "`[`")?;
        let mut vals = Vec::new();
        while !self.is_eof() && self.peek().kind != TokenKind::RBracket {
            vals.push(self.expect_string(label)?);
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect_token(TokenKind::RBracket, "`]`")?;
        Ok(vals)
    }

    fn parse_u32_array(&mut self, label: &str) -> DesignResult<Vec<u32>> {
        self.expect_token(TokenKind::LBracket, "`[`")?;
        let mut vals = Vec::new();
        while !self.is_eof() && self.peek().kind != TokenKind::RBracket {
            vals.push(self.expect_u32(label)?);
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect_token(TokenKind::RBracket, "`]`")?;
        Ok(vals)
    }

    fn parse_grid_track_list(&mut self) -> DesignResult<Vec<GridTrack>> {
        self.expect_token(TokenKind::LBracket, "`[`")?;
        let mut tracks = Vec::new();
        while !self.is_eof() && self.peek().kind != TokenKind::RBracket {
            let tok = self.peek().clone();
            match &tok.kind {
                TokenKind::Ident(s) if s == "auto" => {
                    self.advance();
                    tracks.push(GridTrack::Auto);
                }
                TokenKind::Ident(s) if s == "hug" => {
                    self.advance();
                    tracks.push(GridTrack::Hug);
                }
                TokenKind::Number(_) => {
                    let v = self.expect_f32("grid track")?;
                    if matches!(&self.peek().kind, TokenKind::Ident(u) if u == "fr") {
                        self.advance();
                        tracks.push(GridTrack::Fr(v));
                    } else {
                        if matches!(&self.peek().kind, TokenKind::Ident(u) if u == "px") {
                            self.advance();
                        }
                        tracks.push(GridTrack::Fixed(v));
                    }
                }
                _ => {
                    return Err(self.error_at(
                        &tok,
                        format!("expected grid track, found `{}`", token_desc(&tok.kind)),
                        Some("expected a number, `<n>fr`, `auto`, or `hug`"),
                    ));
                }
            }
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect_token(TokenKind::RBracket, "`]`")?;
        Ok(tracks)
    }

    fn parse_constraint_axis(&mut self) -> DesignResult<ConstraintAxis> {
        let tok = self.peek().clone();
        let s = self.expect_ident("constraint axis")?;
        match s.as_str() {
            "min" => Ok(ConstraintAxis::Min),
            "center" => Ok(ConstraintAxis::Center),
            "max" => Ok(ConstraintAxis::Max),
            "stretch" => Ok(ConstraintAxis::Stretch),
            "scale" => Ok(ConstraintAxis::Scale),
            _ => Err(self.error_at(
                &tok,
                format!("unknown constraint `{s}`"),
                Some("expected min, center, max, stretch, or scale"),
            )),
        }
    }

    fn parse_align(&mut self) -> DesignResult<Align> {
        let tok = self.peek().clone();
        let s = self.expect_ident("align")?;
        match s.as_str() {
            "start" => Ok(Align::Start),
            "center" => Ok(Align::Center),
            "end" => Ok(Align::End),
            "stretch" => Ok(Align::Stretch),
            "baseline" => Ok(Align::Baseline),
            "between" | "space-between" => Ok(Align::SpaceBetween),
            _ => Err(self.error_at(
                &tok,
                format!("unknown alignment `{s}`"),
                Some("expected start, center, end, stretch, baseline, or between"),
            )),
        }
    }

    fn parse_stroke_align(&mut self) -> DesignResult<StrokeAlign> {
        let tok = self.peek().clone();
        let s = self.expect_ident("stroke align")?;
        match s.as_str() {
            "inside" => Ok(StrokeAlign::Inside),
            "center" => Ok(StrokeAlign::Center),
            "outside" => Ok(StrokeAlign::Outside),
            _ => Err(self.error_at(
                &tok,
                format!("unknown stroke align `{s}`"),
                Some("expected inside, center, or outside"),
            )),
        }
    }

    fn expect_token(&mut self, expected: TokenKind, label: &str) -> DesignResult<Token> {
        let tok = self.peek().clone();
        if tok.kind == expected {
            self.advance();
            Ok(tok)
        } else {
            Err(self.error_at(
                &tok,
                format!("expected {label}, found `{}`", token_desc(&tok.kind)),
                None,
            ))
        }
    }

    fn expect_ident(&mut self, label: &str) -> DesignResult<String> {
        let tok = self.peek().clone();
        match &tok.kind {
            TokenKind::Ident(s) => {
                let s = s.clone();
                self.advance();
                Ok(s)
            }
            _ => Err(self.error_at(
                &tok,
                format!("expected {label}, found `{}`", token_desc(&tok.kind)),
                None,
            )),
        }
    }

    fn expect_string(&mut self, label: &str) -> DesignResult<String> {
        let tok = self.peek().clone();
        match &tok.kind {
            TokenKind::StringLit(s) => {
                let s = s.clone();
                self.advance();
                Ok(s)
            }
            _ => Err(self.error_at(
                &tok,
                format!(
                    "expected string literal for {label}, found `{}`",
                    token_desc(&tok.kind)
                ),
                None,
            )),
        }
    }

    fn expect_ident_or_string(&mut self, label: &str) -> DesignResult<String> {
        let tok = self.peek().clone();
        match &tok.kind {
            TokenKind::Ident(s) | TokenKind::StringLit(s) => {
                let s = s.clone();
                self.advance();
                Ok(s)
            }
            _ => Err(self.error_at(
                &tok,
                format!("expected {label}, found `{}`", token_desc(&tok.kind)),
                None,
            )),
        }
    }

    fn expect_style_ref(&mut self) -> DesignResult<String> {
        let tok = self.peek().clone();
        match &tok.kind {
            TokenKind::StyleRef(s) => {
                let s = s.clone();
                self.advance();
                Ok(s)
            }
            _ => Err(self.error_at(
                &tok,
                format!(
                    "expected `@style` reference, found `{}`",
                    token_desc(&tok.kind)
                ),
                None,
            )),
        }
    }

    fn is_color_start(&self) -> bool {
        matches!(self.peek().kind, TokenKind::HexColor(_))
            || (matches!(&self.peek().kind, TokenKind::Ident(s) if s == "rgba")
                && self.peek_at(1).kind == TokenKind::LParen)
    }

    fn expect_color(&mut self) -> DesignResult<ColorRgba> {
        let tok = self.peek().clone();
        match &tok.kind {
            TokenKind::HexColor(hex) => {
                let hex = hex.clone();
                self.advance();
                ColorRgba::from_hex(&hex)
                    .ok_or_else(|| self.error_at(&tok, format!("invalid hex color `{hex}`"), None))
            }
            TokenKind::Ident(s) if s == "rgba" && self.peek_at(1).kind == TokenKind::LParen => {
                self.advance();
                self.expect_token(TokenKind::LParen, "`(`")?;
                let r = self.expect_f32("rgba red channel")?;
                self.expect_token(TokenKind::Comma, "`,`")?;
                let g = self.expect_f32("rgba green channel")?;
                self.expect_token(TokenKind::Comma, "`,`")?;
                let b = self.expect_f32("rgba blue channel")?;
                self.expect_token(TokenKind::Comma, "`,`")?;
                let a = self.expect_f32("rgba alpha channel")?;
                self.expect_token(TokenKind::RParen, "`)`")?;
                Ok(ColorRgba::new(r, g, b, a))
            }
            _ => Err(self.error_at(
                &tok,
                format!("expected color, found `{}`", token_desc(&tok.kind)),
                Some("use #rgb, #rgba, #rrggbb, #rrggbbaa, or rgba(r, g, b, a)"),
            )),
        }
    }

    fn expect_f32(&mut self, label: &str) -> DesignResult<f32> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Number(n) => {
                self.advance();
                let raw = &self.source[tok.start_byte..tok.end_byte];
                let v = raw.parse::<f32>().unwrap_or(n as f32);
                if !v.is_finite() {
                    return Err(self.error_at(
                        &tok,
                        format!("non-finite f32 value for {label}"),
                        None,
                    ));
                }
                Ok(normalize_f32(v))
            }
            _ => Err(self.error_at(
                &tok,
                format!(
                    "expected number for {label}, found `{}`",
                    token_desc(&tok.kind)
                ),
                None,
            )),
        }
    }

    fn expect_u32(&mut self, label: &str) -> DesignResult<u32> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Number(n)
                if (0.0..=f64::from(u32::MAX)).contains(&n) && n.fract() == 0.0 =>
            {
                self.advance();
                Ok(n as u32)
            }
            _ => Err(self.error_at(
                &tok,
                format!(
                    "expected non-negative integer for {label}, found `{}`",
                    token_desc(&tok.kind)
                ),
                None,
            )),
        }
    }

    fn expect_bool(&mut self, label: &str) -> DesignResult<bool> {
        let tok = self.peek().clone();
        match &tok.kind {
            TokenKind::Ident(s) if s == "true" => {
                self.advance();
                Ok(true)
            }
            TokenKind::Ident(s) if s == "false" => {
                self.advance();
                Ok(false)
            }
            _ => Err(self.error_at(
                &tok,
                format!(
                    "expected `true` or `false` for {label}, found `{}`",
                    token_desc(&tok.kind)
                ),
                None,
            )),
        }
    }

    fn enter_depth(&mut self) -> DesignResult<()> {
        self.depth += 1;
        if self.depth > MAX_AST_DEPTH {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_AST_DEPTH",
                actual: self.depth as u64,
                max: MAX_AST_DEPTH as u64,
            });
        }
        Ok(())
    }

    fn leave_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn is_attr_start(&self) -> bool {
        matches!(self.peek().kind, TokenKind::Ident(_))
            && matches!(self.peek_at(1).kind, TokenKind::Eq)
    }

    fn is_ident_or_string_attr_start(&self) -> bool {
        matches!(
            self.peek().kind,
            TokenKind::Ident(_) | TokenKind::StringLit(_)
        ) && matches!(self.peek_at(1).kind, TokenKind::Eq)
    }

    fn is_eof(&self) -> bool {
        self.peek().kind == TokenKind::Eof
    }

    fn peek(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().expect("tokens always ends with Eof"))
    }

    fn peek_at(&self, offset: usize) -> &Token {
        self.tokens
            .get(self.pos + offset)
            .unwrap_or_else(|| self.tokens.last().expect("tokens always ends with Eof"))
    }

    fn advance(&mut self) -> &Token {
        let idx = self.pos.min(self.tokens.len().saturating_sub(1));
        if self.pos < self.tokens.len() {
            self.pos += 1;
        }
        &self.tokens[idx]
    }

    fn prev_end_byte(&self) -> usize {
        if self.pos > 0 {
            self.tokens[self.pos - 1].end_byte
        } else {
            0
        }
    }

    fn prev_line(&self) -> u32 {
        if self.pos > 0 {
            self.tokens[self.pos - 1].line
        } else {
            0
        }
    }

    fn expect_ident_str(&self, tok: &Token) -> DesignResult<String> {
        match &tok.kind {
            TokenKind::Ident(s) => Ok(s.clone()),
            _ => Err(self.error_at(
                tok,
                format!("expected identifier, found `{}`", token_desc(&tok.kind)),
                None,
            )),
        }
    }

    fn error_at(&self, tok: &Token, message: impl Into<String>, hint: Option<&str>) -> DesignError {
        DesignError::Parse(Box::new(ParseDiagnostic {
            file: self.file.clone(),
            line: tok.line,
            col: tok.col,
            span: (tok.start_byte, tok.end_byte),
            message: message.into(),
            hint: hint.map(ToOwned::to_owned),
        }))
    }
}

fn is_node_keyword(kw: &str) -> bool {
    parse_node_keyword(kw).is_some()
}

fn parse_node_keyword(kw: &str) -> Option<(NodeKind, bool)> {
    match kw {
        "section" => Some((NodeKind::Section, false)),
        "component" => Some((NodeKind::Component, false)),
        "component-set" => Some((NodeKind::ComponentSet, false)),
        "artboard" => Some((NodeKind::Frame, true)),
        "frame" => Some((NodeKind::Frame, false)),
        "group" => Some((NodeKind::Group, false)),
        "boolean" => Some((NodeKind::BooleanOperation, false)),
        "rect" => Some((NodeKind::Rectangle, false)),
        "rounded-rect" => Some((NodeKind::RoundedRectangle, false)),
        "ellipse" => Some((NodeKind::Ellipse, false)),
        "line" => Some((NodeKind::Line, false)),
        "polygon" => Some((NodeKind::Polygon, false)),
        "star" => Some((NodeKind::Star, false)),
        "vector" => Some((NodeKind::Vector, false)),
        "text" => Some((NodeKind::Text, false)),
        "text-path" => Some((NodeKind::TextPath, false)),
        "icon" => Some((NodeKind::Icon, false)),
        "image" => Some((NodeKind::Image, false)),
        "instance" => Some((NodeKind::Instance, false)),
        _ => None,
    }
}

fn parse_token_type(kw: &str) -> Option<VariableType> {
    match kw {
        "color" => Some(VariableType::Color),
        "float" | "space" | "radius" | "size" | "number" => Some(VariableType::Float),
        "string" | "text" => Some(VariableType::String),
        "bool" | "boolean" => Some(VariableType::Boolean),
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

fn parse_mask_kind(s: &str) -> Option<MaskKind> {
    match s {
        "alpha" => Some(MaskKind::Alpha),
        "vector" => Some(MaskKind::Vector),
        "luminance" => Some(MaskKind::Luminance),
        _ => None,
    }
}

fn parse_blend_mode(s: &str) -> Option<BlendMode> {
    match s {
        "pass-through" => Some(BlendMode::PassThrough),
        "normal" => Some(BlendMode::Normal),
        "darken" => Some(BlendMode::Darken),
        "multiply" => Some(BlendMode::Multiply),
        "linear-burn" => Some(BlendMode::LinearBurn),
        "color-burn" => Some(BlendMode::ColorBurn),
        "lighten" => Some(BlendMode::Lighten),
        "screen" => Some(BlendMode::Screen),
        "linear-dodge" => Some(BlendMode::LinearDodge),
        "color-dodge" => Some(BlendMode::ColorDodge),
        "overlay" => Some(BlendMode::Overlay),
        "soft-light" => Some(BlendMode::SoftLight),
        "hard-light" => Some(BlendMode::HardLight),
        "difference" => Some(BlendMode::Difference),
        "exclusion" => Some(BlendMode::Exclusion),
        "hue" => Some(BlendMode::Hue),
        "saturation" => Some(BlendMode::Saturation),
        "color" => Some(BlendMode::Color),
        "luminosity" => Some(BlendMode::Luminosity),
        _ => None,
    }
}

fn derive_alias_from_path(path: &str) -> String {
    let base = path.rsplit('/').next().unwrap_or(path);
    let stem = base.strip_suffix(".akdesign").unwrap_or(base);
    if stem.is_empty() {
        "mod".to_owned()
    } else {
        stem.to_owned()
    }
}

fn token_desc(kind: &TokenKind) -> String {
    match kind {
        TokenKind::Ident(s) => s.clone(),
        TokenKind::StringLit(s) => format!("\"{s}\""),
        TokenKind::Number(n) => format!("{n}"),
        TokenKind::HexColor(h) => h.clone(),
        TokenKind::TokenRef(t) => format!("${t}"),
        TokenKind::StyleRef(s) => format!("@{s}"),
        TokenKind::LBrace => "{".to_owned(),
        TokenKind::RBrace => "}".to_owned(),
        TokenKind::LBracket => "[".to_owned(),
        TokenKind::RBracket => "]".to_owned(),
        TokenKind::LParen => "(".to_owned(),
        TokenKind::RParen => ")".to_owned(),
        TokenKind::Eq => "=".to_owned(),
        TokenKind::Comma => ",".to_owned(),
        TokenKind::Colon => ":".to_owned(),
        TokenKind::Percent => "%".to_owned(),
        TokenKind::Eof => "end of file".to_owned(),
    }
}
