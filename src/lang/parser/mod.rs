mod color_refs;
mod documentation;
mod effect_words;
mod export_presets;
mod gradient_angle;
mod guides;
mod layout_text;
mod line_height;
mod links;
mod nodes;
mod outline;
mod paints_effects;
mod primitives;
mod proportions;
mod props_overrides;
mod stroke_looks;
pub mod syntax;
mod tokens_styles;
mod vectors;

use std::collections::{BTreeMap, BTreeSet};

use self::links::LinkWords;
use self::syntax::{ModuleSyntax, StatementKind};
use crate::error::DesignResult;
use crate::ir::{
    AkDesignDocument, DocumentColorProfile, INTERNAL_COMPONENTS_PAGE_ID, ModuleKind, NodeId,
    NodeKind, PageMeta, ParseMode, ParsedModule, SlotDecl, SlotFill, SourceId, SourceSpan, UseDecl,
    is_file_reference, is_valid_source_id,
};
use crate::lang::formatter::{
    IMPLICIT_PAGE_ID, IMPLICIT_PAGE_NAME, MISSING_ID_PREFIX, assign_missing_ids_for_targets,
    is_synthetic_default_page_id,
};
use crate::lang::lexer::{Token, TokenKind, lex_with_limits};
use crate::limits::DesignLimits;
use crate::source_path::strip_source_ext;

use self::primitives::{is_node_keyword, parse_node_keyword, token_desc};

/// Parses `.akd` source text into a normalized [`ParsedModule`] using [`DesignLimits::default`].
///
/// `file` is recorded on `ParsedModule::rel_path`, source spans, and parse diagnostics.
///
/// # Errors
/// Returns [`crate::error::DesignError::Parse`] on syntax, duplicate-ID, or strict-ID errors,
/// or [`crate::error::DesignError::LimitExceeded`] when source bytes, AST depth, nodes, or
/// artboards exceed default limits.
pub fn parse_source(
    source: &str,
    file: Option<&str>,
    mode: ParseMode,
) -> DesignResult<ParsedModule> {
    parse_source_with_limits(source, file, mode, &DesignLimits::default())
}

/// Parses `.akd` source text into a normalized [`ParsedModule`] under `limits` clamped to hard ceilings.
///
/// In [`ParseMode::Strict`], every page and node must specify a unique dot-kebab-case `id`.
/// In [`ParseMode::DraftAssignIds`] and [`ParseMode::LosslessImport`], omitted IDs are synthesized
/// deterministically from node names and recorded in `ParsedModule::made_ids`.
///
/// # Errors
/// Returns [`crate::error::DesignError::Parse`] on syntax or ID violations, or
/// [`crate::error::DesignError::LimitExceeded`] when `max_source_bytes`, `max_ast_depth`,
/// `max_nodes`, or `max_artboards` is exceeded.
pub fn parse_source_with_limits(
    source: &str,
    file: Option<&str>,
    mode: ParseMode,
    limits: &DesignLimits,
) -> DesignResult<ParsedModule> {
    let (module, _) = parse_source_inner(source, file, mode, limits, false)?;
    Ok(module)
}

pub(super) fn parse_source_inner(
    source: &str,
    file: Option<&str>,
    mode: ParseMode,
    limits: &DesignLimits,
    with_syntax: bool,
) -> DesignResult<(ParsedModule, Option<ModuleSyntax>)> {
    let _span = crate::perf::span(crate::perf::Stage::AkdParse);
    let limits = limits.clamped_to_hard_ceilings();
    let tokens = lex_with_limits(source, file, &limits)?;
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
        limits,
        depth: 0,
        node_count: 0,
        list_entries: 0,
        link_words: LinkWords::default(),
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
        syntax: with_syntax.then(ModuleSyntax::default),
        open_statements: Vec::new(),
        preservation_ref: None,
        has_design_wrapper: false,
        has_theme_override: false,
        has_explicit_page: false,
        loose_root_children: Vec::new(),
        top_level_kinds: Vec::new(),
        internal_roots: Vec::new(),
        has_internal_components: false,
    };
    parser.parse_file()
}

pub(super) struct Parser<'a> {
    pub(super) source: &'a str,
    pub(super) tokens: Vec<Token>,
    pub(super) pos: usize,
    pub(super) file: Option<String>,
    pub(super) mode: ParseMode,
    pub(super) limits: DesignLimits,
    pub(super) depth: usize,
    pub(super) node_count: usize,
    /// Lines that the `list` of the node being read speaks of.
    pub(super) list_entries: usize,
    /// What the attributes read last say about a link.
    pub(in crate::lang::parser) link_words: LinkWords,
    pub(super) artboard_count: usize,
    pub(super) missing_counter: usize,
    pub(super) reserved_literals: BTreeSet<String>,
    pub(super) missing_node_ids: BTreeSet<NodeId>,
    pub(super) missing_page_ids: BTreeSet<NodeId>,
    pub(super) seen_ids: BTreeSet<String>,
    pub(super) doc: AkDesignDocument,
    pub(super) uses: Vec<UseDecl>,
    pub(super) slots: BTreeMap<NodeId, Vec<SlotDecl>>,
    pub(super) slot_fills: BTreeMap<NodeId, Vec<SlotFill>>,
    pub(super) spans: BTreeMap<NodeId, SourceSpan>,
    pub(super) syntax: Option<ModuleSyntax>,
    /// The statements being read, outermost first, as indexes into `syntax`.
    pub(super) open_statements: Vec<usize>,
    pub(super) preservation_ref: Option<String>,
    pub(super) has_design_wrapper: bool,
    pub(super) has_theme_override: bool,
    pub(super) has_explicit_page: bool,
    pub(super) loose_root_children: Vec<NodeId>,
    pub(super) top_level_kinds: Vec<(NodeKind, bool)>,
    pub(super) internal_roots: Vec<NodeId>,
    pub(super) has_internal_components: bool,
}

impl<'a> Parser<'a> {
    fn parse_file(mut self) -> DesignResult<(ParsedModule, Option<ModuleSyntax>)> {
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
                        Some("expected `design`, `use`, `tokens`, `styles`, `page`, `internal-components`, `artboard`, or a node declaration"),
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
                background_token: None,
                root_children,
            });
        }

        // Without a page, linking would place hidden-only masters on a visible default page.
        if self.doc.pages.is_empty() && !self.internal_roots.is_empty() {
            self.doc.pages.push(PageMeta {
                id: NodeId::new(INTERNAL_COMPONENTS_PAGE_ID),
                name: "Internal Components".to_owned(),
                background: None,
                background_token: None,
                root_children: std::mem::take(&mut self.internal_roots),
            });
        }

        let mut made_ids = Vec::new();
        if !self.missing_node_ids.is_empty() || !self.missing_page_ids.is_empty() {
            let remap = assign_missing_ids_for_targets(
                &mut self.doc,
                &self.missing_node_ids,
                &self.missing_page_ids,
            );
            if !remap.is_empty() {
                self.apply_id_remap(&remap);
            }
            made_ids = remap.into_values().collect();
        }

        for node in self.doc.nodes.values_mut() {
            node.state_bindings();
        }
        self.doc.normalize();
        let kind = self.infer_module_kind();

        Ok((
            ParsedModule {
                kind,
                rel_path: self.file.unwrap_or_default(),
                uses: self.uses,
                slots: self.slots,
                slot_fills: self.slot_fills,
                document: self.doc,
                spans: self.spans,
                preservation_ref: self.preservation_ref,
                made_ids,
            },
            self.syntax,
        ))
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

        if let Some(syntax) = &mut self.syntax {
            let old_nodes = std::mem::take(&mut syntax.nodes);
            for (k, v) in old_nodes {
                let new_k = remap.get(&k).cloned().unwrap_or(k);
                syntax.nodes.insert(new_k, v);
            }
            for statement in &mut syntax.statements {
                if matches!(statement.kind, StatementKind::Node | StatementKind::Page)
                    && let Some(id) = remap.get(&NodeId::new(statement.name.as_str()))
                {
                    statement.name.clone_from(&id.0);
                }
            }
        }
    }

    fn parse_design_block(&mut self) -> DesignResult<()> {
        self.open_statement(StatementKind::Design);
        self.advance();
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

        self.open_statement_block();
        self.expect_token(TokenKind::LBrace, "`{`")?;
        while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
            self.parse_top_level_item()?;
        }
        self.expect_token(TokenKind::RBrace, "`}`")?;
        self.close_statement_block();
        self.close_statement();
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
            "internal-components" => {
                self.parse_internal_components_block()?;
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
                    Some("expected `tokens`, `styles`, `theme-override`, `code-connect`, `page`, `internal-components`, `artboard`, or a node keyword"),
                ));
            }
        }
        Ok(())
    }

    fn parse_internal_components_block(&mut self) -> DesignResult<()> {
        self.open_statement(StatementKind::InternalComponents);
        let start_tok = self.advance().clone();
        if self.has_internal_components {
            return Err(self.error_at(
                &start_tok,
                "duplicate `internal-components` block in single file",
                Some("merge all hidden components into one `internal-components` block"),
            ));
        }
        self.has_internal_components = true;

        self.open_statement_block();
        self.expect_token(TokenKind::LBrace, "`{`")?;
        self.enter_depth()?;
        while !self.is_eof() && self.peek().kind != TokenKind::RBrace {
            let tok = self.peek().clone();
            let is_master = matches!(
                &tok.kind,
                TokenKind::Ident(kw) if matches!(
                    parse_node_keyword(kw),
                    Some((NodeKind::Component | NodeKind::ComponentSet, _))
                )
            );
            if !is_master {
                return Err(self.error_at(
                    &tok,
                    format!(
                        "unexpected `{}` inside `internal-components`",
                        token_desc(&tok.kind)
                    ),
                    Some("expected `component` or `component-set`"),
                ));
            }
            let idx = self.internal_roots.len();
            let node_id = self.parse_node(None, idx, None)?;
            self.internal_roots.push(node_id);
        }
        self.leave_depth();
        self.expect_token(TokenKind::RBrace, "`}`")?;
        self.close_statement_block();
        self.close_statement();
        Ok(())
    }

    fn parse_use(&mut self) -> DesignResult<UseDecl> {
        self.open_statement(StatementKind::Use);
        let start_tok = self.advance().clone();
        let module_path = self.expect_string("module path after `use`")?;
        let alias = if matches!(&self.peek().kind, TokenKind::Ident(s) if s == "as") {
            self.advance();
            self.expect_ident_or_string("module alias after `as`")?
        } else {
            derive_alias_from_path(&module_path)
        };
        let end_byte = self.prev_end_byte();
        self.name_statement(&format!("{alias} {module_path}"));
        self.close_statement();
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
        self.open_statement(StatementKind::Preservation);
        self.advance();
        let path = self.expect_string("preservation file path")?;
        self.name_statement(&path);
        self.close_statement();
        self.preservation_ref = Some(path);
        Ok(())
    }

    pub(super) fn resolve_id(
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
                                Some(if is_file_reference(&id_str) {
                                    "this is the id of a .fig file, which `check --lossless` and `build` accept; an id of your own is dot-kebab-case like `header.title`"
                                } else {
                                    "expected dot-kebab-case like `header.title`"
                                }),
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
}

fn derive_alias_from_path(path: &str) -> String {
    let base = path.rsplit('/').next().unwrap_or(path);
    let stem = strip_source_ext(base).unwrap_or(base);
    if stem.is_empty() {
        "mod".to_owned()
    } else {
        stem.to_owned()
    }
}
