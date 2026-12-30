use crate::error::{DesignError, DesignResult};
use crate::ir::{
    BooleanOp, ColorRgba, CornerRadii, EllipseArc, MaskKind, NodeId, NodeKind, NodeRecord,
    PageMeta, ParseMode, SlotDecl, SlotFill, SourceSpan, StrokeWeights, TextData, VariableType,
    VectorData, binding_key,
};
use crate::lang::lexer::{Token, TokenKind};
use crate::limits::MAX_POLYGON_SIDES;

use super::Parser;
use super::primitives::{
    is_node_keyword, parse_blend_mode, parse_mask_kind, parse_node_keyword, token_desc,
};
use super::syntax::{AttrSyntax, FillSyntax, NodeSyntax, OverrideSyntax, StatementKind};

impl<'a> Parser<'a> {
    pub(super) fn parse_page_block(&mut self) -> DesignResult<()> {
        self.open_statement(StatementKind::Page);
        let start_tok = self.advance().clone();
        let name = self.expect_string("page name")?;
        let mut explicit_id: Option<(String, Token)> = None;
        let mut background: Option<ColorRgba> = None;
        let mut background_token = None;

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
                    if let Some(token) = self.take_color_token() {
                        background_token = Some(token);
                    } else {
                        background = Some(self.expect_color()?);
                    }
                }
                "bg-token" => {
                    background_token = Some(self.parse_color_token_attr("page background token")?);
                }
                _ => {
                    return Err(self.error_at(
                        &key_tok,
                        format!("unknown `page` attribute `{key}`"),
                        Some("supported attributes: id, bg, bg-token"),
                    ));
                }
            }
        }

        let (page_id, _) = self.resolve_id("page", &start_tok, explicit_id, true)?;
        self.name_statement(page_id.as_str());
        let mut root_children = Vec::new();

        if self.peek().kind == TokenKind::LBrace {
            self.open_statement_block();
            self.advance();
            self.enter_depth()?;
            while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
                let idx = root_children.len();
                let child_id = self.parse_node(None, idx, None)?;
                root_children.push(child_id);
            }
            self.leave_depth();
            self.expect_token(TokenKind::RBrace, "`}`")?;
            self.close_statement_block();
        }
        self.close_statement();

        self.spans
            .insert(page_id.clone(), self.span_from(&start_tok));
        self.doc.pages.push(PageMeta {
            id: page_id,
            name,
            background,
            background_token,
            root_children,
        });
        Ok(())
    }

    pub(super) fn parse_node(
        &mut self,
        parent: Option<NodeId>,
        order_idx: usize,
        slot_name: Option<String>,
    ) -> DesignResult<NodeId> {
        self.enter_depth()?;
        let res = (|| {
            self.open_statement(StatementKind::Node);
            let (mut node, start_tok, mut node_syntax) =
                self.parse_node_header(parent, order_idx, slot_name)?;
            self.name_statement(node.id.as_str());

            if self.peek().kind == TokenKind::LBrace {
                let body_start = self.peek().start_byte;
                self.open_statement_block();
                self.advance();
                self.parse_node_body(&mut node, node_syntax.as_mut())?;
                let rbrace_end = self.expect_token(TokenKind::RBrace, "`}`")?.end_byte;
                if let Some(ns) = &mut node_syntax {
                    ns.body = Some(body_start..rbrace_end);
                }
                self.close_statement_block();
            }
            self.close_statement();

            self.check_list(&node, &start_tok)?;
            self.check_slice(&node, &start_tok)?;
            Ok(self.finish_node(node, start_tok, node_syntax))
        })();
        self.leave_depth();
        res
    }

    fn check_slice(&self, node: &NodeRecord, start: &Token) -> DesignResult<()> {
        // An import keeps what a file has; the build says that it is not used.
        if node.kind != NodeKind::Slice || self.mode == ParseMode::LosslessImport {
            return Ok(());
        }
        let has_look = !(node.fills.is_empty()
            && node.strokes.is_empty()
            && node.effects.is_empty()
            && node.style_refs.is_empty());
        let message = if has_look {
            "a slice draws nothing, so it has no fill, stroke, effect or style"
        } else if !node.children.is_empty() {
            "a slice holds no layers; it marks what lies below it"
        } else {
            return Ok(());
        };
        Err(self.error_at(start, message.to_owned(), None))
    }

    /// A list cannot say more lines than its text has.
    fn check_list(&mut self, node: &NodeRecord, start: &Token) -> DesignResult<()> {
        let entries = std::mem::take(&mut self.list_entries);
        let text = node.text.as_ref();
        let lines = text.map_or(0, |text| text.content.split('\n').count());
        if entries > lines.max(1) {
            let message = format!(
                "`list` says something about line {}, but the text has {lines}",
                lines + 1
            );
            return Err(self.error_at(start, message, None));
        }
        Ok(())
    }

    #[inline(never)]
    fn parse_node_header(
        &mut self,
        parent: Option<NodeId>,
        order_idx: usize,
        slot_name: Option<String>,
    ) -> DesignResult<(Box<NodeRecord>, Token, Option<NodeSyntax>)> {
        let start_tok = self.peek().clone();
        let mut node_syntax = self
            .syntax
            .is_some()
            .then(|| NodeSyntax::new(start_tok.start_byte));
        let kw = self.expect_ident("node keyword")?;
        let (kind, is_artboard) = parse_node_keyword(&kw).ok_or_else(|| {
            self.error_at(&start_tok, format!("unknown node keyword `{kw}`"), None)
        })?;

        self.node_count += 1;
        if self.node_count > self.limits.max_nodes {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_NODES",
                actual: self.node_count as u64,
                max: self.limits.max_nodes as u64,
            });
        }
        if is_artboard {
            self.artboard_count += 1;
            if self.artboard_count > self.limits.max_artboards {
                return Err(DesignError::LimitExceeded {
                    limit: "MAX_ARTBOARDS",
                    actual: self.artboard_count as u64,
                    max: self.limits.max_artboards as u64,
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
                if let Some(ns) = &mut node_syntax {
                    ns.attrs.push(AttrSyntax {
                        key,
                        value: id_tok.start_byte..id_tok.end_byte,
                        is_token: false,
                    });
                }
                explicit_id = Some((val, id_tok));
            } else if let Some(ns) = &mut node_syntax {
                let val_start = self.peek().start_byte;
                let is_token = self.at_color_token();
                let fills_before = node.fills.len();
                self.apply_node_attr(&mut node, &key, &key_tok)?;
                let val_range = val_start..self.prev_end_byte();
                ns.attrs.push(AttrSyntax {
                    key,
                    value: val_range.clone(),
                    is_token,
                });
                if node.fills.len() > fills_before {
                    ns.fills.push(FillSyntax {
                        paint: val_range.clone(),
                        color: Some(val_range),
                        is_token,
                    });
                }
            } else {
                self.apply_node_attr(&mut node, &key, &key_tok)?;
            }
        }

        if let Some(ns) = &mut node_syntax {
            ns.header_end = self.prev_end_byte();
        }

        if let Some(link) = self.take_link(None)?
            && let Some(text) = &mut node.text
        {
            text.default_style.link = link.link().cloned();
        }

        let (node_id, source_id) = self.resolve_id(&kw, &start_tok, explicit_id, false)?;
        node.id = node_id;
        node.source_id = source_id;

        Ok((node, start_tok, node_syntax))
    }

    #[inline(never)]
    fn finish_node(
        &mut self,
        node: Box<NodeRecord>,
        start_tok: Token,
        node_syntax: Option<NodeSyntax>,
    ) -> NodeId {
        let node_id = node.id.clone();
        let end_byte = self.prev_end_byte();
        if let (Some(syntax), Some(mut ns)) = (&mut self.syntax, node_syntax) {
            ns.span = start_tok.start_byte..end_byte;
            syntax.nodes.insert(node_id.clone(), ns);
        }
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

    fn span_from(&self, start_tok: &Token) -> SourceSpan {
        SourceSpan {
            file: self.file.clone().unwrap_or_default(),
            start_byte: start_tok.start_byte,
            end_byte: self.prev_end_byte(),
            line: start_tok.line,
            col: start_tok.col,
        }
    }

    fn parse_node_body(
        &mut self,
        node: &mut NodeRecord,
        mut node_syntax: Option<&mut NodeSyntax>,
    ) -> DesignResult<()> {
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
                self.open_statement(StatementKind::Slot);
                self.advance();
                let sname = self.expect_string("slot name")?;
                self.name_statement(&sname);
                let mut slot_children = Vec::new();
                if self.peek().kind == TokenKind::LBrace {
                    self.open_statement_block();
                    self.advance();
                    while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
                        let idx = node.children.len();
                        let child_id =
                            self.parse_node(Some(node_id.clone()), idx, Some(sname.clone()))?;
                        node.children.push(child_id.clone());
                        slot_children.push(child_id);
                    }
                    self.expect_token(TokenKind::RBrace, "`}`")?;
                    self.close_statement_block();
                }
                self.close_statement();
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
                self.open_statement(StatementKind::Directive);
                self.parse_node_directive(node, &kw, &dtok, node_syntax.as_deref_mut())?;
                self.close_statement();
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
        node_syntax: Option<&mut NodeSyntax>,
    ) -> DesignResult<()> {
        match kw {
            "fill" => {
                self.number_statement(kw, node.fills.len());
                self.advance();
                if let Some(ns) = node_syntax {
                    let mut fill_syn = FillSyntax::default();
                    let paint = self.parse_paint_body(Some(&mut fill_syn))?;
                    ns.fills.push(fill_syn);
                    node.fills.push(paint);
                } else {
                    let paint = self.parse_paint_body(None)?;
                    node.fills.push(paint);
                }
            }
            "stroke" => {
                self.number_statement(kw, node.strokes.len());
                self.advance();
                let stroke = self.parse_stroke_directive()?;
                node.strokes.push(stroke);
            }
            "vertex" => {
                self.advance();
                self.parse_vertex_row(node)?;
            }
            "shadow" | "inner-shadow" | "blur" | "backdrop-blur" | "noise" | "texture"
            | "glass" | "effect-exotic" => {
                self.number_statement("effect", node.effects.len());
                self.advance();
                let eff = self.parse_effect_directive(kw, dtok)?;
                node.effects.push(eff);
            }
            "width-point" => {
                let points = node.stroke_look.as_ref();
                let index = points.map_or(0, |look| look.width_points.len());
                self.number_statement(kw, index);
                self.advance();
                self.parse_width_point(node)?;
            }
            "dynamic-stroke" => {
                self.name_statement(kw);
                self.advance();
                self.parse_dynamic_stroke(node)?;
            }
            "stroke-seed" => {
                self.name_statement(kw);
                self.advance();
                self.parse_stroke_seed(node)?;
            }
            "layout-guide" | "ruler" => {
                let index = node.guides.as_ref().map_or(0, |guides| match kw {
                    "ruler" => guides.rulers.len(),
                    _ => guides.layout.len(),
                });
                self.number_statement(kw, index);
                self.parse_guide_line(&mut node.guides)?;
            }
            "export" => {
                self.number_statement(kw, node.export_presets.len());
                self.advance();
                node.export_presets.push(self.parse_export_preset()?);
            }
            "mask" => {
                self.name_statement(kw);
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
                self.name_statement(&format!("{kw} {col}"));
                if self.peek().kind == TokenKind::Eq {
                    self.advance();
                }
                let mode_name = self.expect_ident_or_string("mode value")?;
                node.pinned_modes.insert(col, mode_name);
            }
            "bind" => {
                self.advance();
                let field = self.expect_ident_or_string("binding field name")?;
                self.name_statement(&format!("{kw} {field}"));
                if self.peek().kind == TokenKind::Eq {
                    self.advance();
                }
                let val_tok = self.peek().clone();
                let val_start = val_tok.start_byte;
                let takes_color = binding_key(&field)
                    .is_some_and(|target| target.value_type() == VariableType::Color);
                let tok_name = match &val_tok.kind {
                    TokenKind::StringLit(s) => {
                        self.advance();
                        self.check_ref(&val_tok, s, takes_color)?;
                        s.clone()
                    }
                    _ => match self.take_color_token() {
                        Some(reference) => {
                            self.check_ref(&val_tok, &reference, takes_color)?;
                            reference
                        }
                        None => {
                            return Err(self.error_at(
                                &val_tok,
                                "expected `$token` reference after `bind`",
                                None,
                            ));
                        }
                    },
                };
                let val_end = self.prev_end_byte();
                if let Some(ns) = node_syntax {
                    ns.attrs.push(AttrSyntax {
                        key: format!("bind:{field}"),
                        value: val_start..val_end,
                        is_token: true,
                    });
                }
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
                self.name_statement(&format!("{kw} {style_key}"));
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
                self.name_statement(&format!("{kw} {}", prop.name));
                node.component_props.insert(prop.name.clone(), prop);
            }
            "prop-ref" => {
                self.advance();
                let field = self.expect_ident_or_string("component prop ref field")?;
                self.name_statement(&format!("{kw} {field}"));
                self.expect_token(TokenKind::Eq, "`=`")?;
                let def_id = self.expect_string("component prop ref definition id")?;
                node.component_prop_refs.insert(field, def_id);
            }
            "override" => {
                self.number_statement(kw, node.instance_overrides.len());
                self.advance();
                if let Some(ns) = node_syntax {
                    let mut ov_syn = OverrideSyntax::default();
                    let ov = self.parse_instance_override(Some(&mut ov_syn))?;
                    ns.overrides.push(ov_syn);
                    node.instance_overrides.push(ov);
                } else {
                    let ov = self.parse_instance_override(None)?;
                    node.instance_overrides.push(ov);
                }
            }
            "span" => {
                self.advance();
                let text = node.text.get_or_insert_with(TextData::default);
                self.number_statement(kw, text.runs.len());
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
            "name" => node.name = self.expect_string("node name")?,
            "content" => {
                let s = self.expect_string("text content")?;
                node.text.get_or_insert_with(TextData::default).content = s;
            }
            "component" => {
                let cid = self.expect_ident_or_string("component id")?;
                node.component_id = Some(NodeId::new(cid));
            }
            "asset" | "src" => node.image_asset = Some(self.expect_string("image asset")?),
            "icon" => node.icon_name = Some(self.expect_string("icon name")?),
            "slot" => node.slot_name = Some(self.expect_string("slot name")?),
            "visible" => node.visible = self.expect_bool("visible")?,
            "locked" => node.locked = self.expect_bool("locked")?,
            "description" | "description-html" | "docs" => {
                self.apply_documentation_attr(&mut node.documentation, key)?;
            }
            "lock-ratio" => node.proportions.locked = self.expect_bool("lock-ratio")?,
            "aspect-ratio" => node.proportions.ratio = Some(self.parse_aspect_ratio()?),
            "opacity" => {
                if !self.take_token_binding(node, "opacity") {
                    let opacity = self.expect_f32("opacity")?;
                    node.state_opacity(opacity);
                }
            }
            "blend" => {
                let tok = self.peek().clone();
                let s = self.expect_ident("blend mode")?;
                node.blend_mode = parse_blend_mode(&s).ok_or_else(|| {
                    self.error_at(&tok, format!("unknown blend mode `{s}`"), None)
                })?;
            }
            "clip" | "clips" => node.clips_content = self.expect_bool("clip")?,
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
            "radius" => {
                if !self.take_token_binding(node, "corner_radii") {
                    let radii = if self.peek().kind == TokenKind::LBracket {
                        let vals = self.parse_f32_array(4, "radius")?;
                        CornerRadii {
                            top_left: vals[0],
                            top_right: vals[1],
                            bottom_right: vals[2],
                            bottom_left: vals[3],
                        }
                    } else {
                        CornerRadii::uniform(self.expect_f32("radius")?)
                    };
                    node.state_corner_radii(radii);
                }
            }
            "corner-smoothing" => node.corner_smoothing = self.expect_f32("corner-smoothing")?,
            "stroke-weights" => {
                let vals = self.parse_f32_array(4, "stroke-weights")?;
                node.stroke_weights = Some(StrokeWeights {
                    top: vals[0],
                    right: vals[1],
                    bottom: vals[2],
                    left: vals[3],
                });
            }
            "text-style" | "effect" | "grid" | "style" => {
                let sref = self.expect_style_ref()?;
                let slot = if key == "text-style" { "text" } else { key };
                node.style_refs.insert(slot.to_owned(), sref);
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
            "inner-radius" => node.star_inner_radius = Some(self.expect_f32("inner-radius")?),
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
                node.vector
                    .get_or_insert_with(VectorData::default)
                    .path_commands
                    .push(cmd);
            }
            "outline" => {
                let outline = self.expect_string("vector outline")?;
                let data = node.vector.get_or_insert_with(VectorData::default);
                data.outline = vec![outline];
            }
            "outlines" => {
                let outlines = self.parse_string_array("vector outlines")?;
                let data = node.vector.get_or_insert_with(VectorData::default);
                data.outline = outlines;
            }
            "paths" => {
                let cmds = self.parse_string_array("vector paths")?;
                node.vector
                    .get_or_insert_with(VectorData::default)
                    .path_commands = cmds;
            }
            "path-windings" => {
                let rules = self.parse_string_array("vector path windings")?;
                node.vector
                    .get_or_insert_with(VectorData::default)
                    .path_winding_rules = rules;
            }
            "stroke-path" => {
                let cmd = self.expect_string("vector stroke path")?;
                node.vector
                    .get_or_insert_with(VectorData::default)
                    .stroke_path_commands
                    .push(cmd);
            }
            "stroke-paths" => {
                let cmds = self.parse_string_array("vector stroke paths")?;
                node.vector
                    .get_or_insert_with(VectorData::default)
                    .stroke_path_commands = cmds;
            }
            "baked-stroke-path" => {
                let cmd = self.expect_string("vector baked stroke path")?;
                node.vector
                    .get_or_insert_with(VectorData::default)
                    .baked_stroke_paths
                    .push(cmd);
            }
            "baked-stroke-paths" => {
                let cmds = self.parse_string_array("vector baked stroke paths")?;
                node.vector
                    .get_or_insert_with(VectorData::default)
                    .baked_stroke_paths = cmds;
            }
            "baked-stroke-windings" => {
                let rules = self.parse_string_array("vector baked stroke windings")?;
                node.vector
                    .get_or_insert_with(VectorData::default)
                    .baked_stroke_windings = rules;
            }
            "winding" => {
                let w = self.expect_ident_or_string("winding rule")?;
                node.vector
                    .get_or_insert_with(VectorData::default)
                    .winding_rule = Some(w);
            }
            "vector-network-blob" => {
                let idx = self.expect_u32("vector-network-blob")?;
                node.vector
                    .get_or_insert_with(VectorData::default)
                    .network_blob_index = Some(idx);
            }
            "fill-geometry-blobs" => {
                let blobs = self.parse_u32_array("fill-geometry-blobs")?;
                node.vector
                    .get_or_insert_with(VectorData::default)
                    .fill_geometry_blobs = blobs;
            }
            "stroke-geometry-blobs" => {
                let blobs = self.parse_u32_array("stroke-geometry-blobs")?;
                node.vector
                    .get_or_insert_with(VectorData::default)
                    .stroke_geometry_blobs = blobs;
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
            _ => {
                if !self.apply_layout_node_attr(node, key)?
                    && !self.apply_paint_stroke_node_attr(node, key)?
                {
                    self.apply_text_node_attr(node, key, key_tok)?;
                }
            }
        }
        Ok(())
    }
}
