mod gpui;
mod mobile;
mod react;
mod resolve;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::codegen::code_connect::collect_subtree_code_connect;
use crate::error::{DesignError, DesignResult};
use crate::ir::{
    AkDesignDocument, CodeConnectEntry, ColorRgba, LayoutBox, McpDesignContextContent,
    McpStructuredContent, McpToolResult, NodeId, NodeRecord, OccurrenceId, ResolvedTokenValue,
    ResolvedView, TokenAlpha, VariableValue, normalize_f32,
};
use crate::variables::export::tailwind_css_var_name;

use self::gpui::{emit_gpui, format_token_ref};
use self::mobile::{emit_kotlin_compose, emit_swiftui};
use self::react::emit_react_tailwind;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum TargetFramework {
    #[default]
    Gpui,
    ReactTailwind,
    SwiftUi,
    KotlinCompose,
}

impl TargetFramework {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gpui => "gpui",
            Self::ReactTailwind => "react-tailwind",
            Self::SwiftUi => "swiftui",
            Self::KotlinCompose => "kotlin-compose",
        }
    }

    pub fn wire_name(self) -> &'static str {
        match self {
            Self::Gpui => "Gpui",
            Self::ReactTailwind => "ReactTailwind",
            Self::SwiftUi => "SwiftUi",
            Self::KotlinCompose => "KotlinCompose",
        }
    }

    pub fn language(self) -> &'static str {
        match self {
            Self::Gpui => "rust",
            Self::ReactTailwind => "tsx",
            Self::SwiftUi => "swift",
            Self::KotlinCompose => "kotlin",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesignContextOutput {
    pub node_id: String,
    pub framework: TargetFramework,
    pub language: String,
    pub code: String,
    pub layout_boxes: BTreeMap<String, LayoutBox>,
    pub resolved_tokens: BTreeMap<String, ResolvedTokenValue>,
    pub code_connect_hints: BTreeMap<String, CodeConnectEntry>,
    pub diagnostics: Vec<String>,
}

pub fn select_framework(
    client_frameworks: Option<&str>,
    client_languages: Option<&str>,
) -> TargetFramework {
    if let Some(frameworks) = client_frameworks {
        for raw in frameworks.split(',') {
            let normalized = raw.trim().to_ascii_lowercase().replace(' ', "-");
            match normalized.as_str() {
                "gpui" => return TargetFramework::Gpui,
                "react" | "react-tailwind" | "react_tailwind" | "reacttailwind" | "tailwind"
                | "tailwindcss" | "tsx" | "jsx" | "next" | "nextjs" => {
                    return TargetFramework::ReactTailwind;
                }
                "swiftui" | "swift-ui" | "swift_ui" => return TargetFramework::SwiftUi,
                "kotlin-compose" | "kotlin_compose" | "kotlincompose" | "compose"
                | "jetpack-compose" | "jetpack_compose" => {
                    return TargetFramework::KotlinCompose;
                }
                _ => {}
            }
        }
    }

    if let Some(languages) = client_languages {
        for raw in languages.split(',') {
            let normalized = raw.trim().to_ascii_lowercase();
            match normalized.as_str() {
                "rust" | "rs" => return TargetFramework::Gpui,
                "typescript" | "ts" | "tsx" | "javascript" | "js" | "jsx" => {
                    return TargetFramework::ReactTailwind;
                }
                "swift" => return TargetFramework::SwiftUi,
                "kotlin" | "kt" => return TargetFramework::KotlinCompose,
                _ => {}
            }
        }
    }

    TargetFramework::Gpui
}

pub(super) struct RenderNode {
    pub(super) key: String,
    pub(super) source_node_id: String,
    pub(super) component_id: Option<String>,
    pub(super) node: NodeRecord,
    pub(super) layout: LayoutBox,
    pub(super) children: Vec<RenderNode>,
}

pub(super) struct EmitCtx<'a> {
    pub(super) framework: TargetFramework,
    pub(super) doc: &'a AkDesignDocument,
    pub(super) resolved: &'a ResolvedView,
    pub(super) code_connect_hints: &'a BTreeMap<String, CodeConnectEntry>,
    referenced_tokens: BTreeSet<String>,
    occurrence_token_values: BTreeMap<String, VariableValue>,
    diagnostics: Vec<String>,
}

impl<'a> EmitCtx<'a> {
    pub(super) fn lookup_occurrence_value(
        &self,
        occ_id: &OccurrenceId,
        prop_keys: &[&str],
        style_slot: Option<&str>,
        token: &str,
    ) -> Option<&VariableValue> {
        if let Some(node_vals) = self.resolved.bindings.node_values.get(occ_id) {
            for key in prop_keys {
                if let Some(val) = node_vals.get(*key) {
                    return Some(val);
                }
            }
            if let Some(val) = lookup_token_in_map(node_vals, token) {
                return Some(val);
            }
        }
        if let Some(styles) = self.resolved.bindings.resolved_styles.get(occ_id) {
            if let Some(slot) = style_slot
                && let Some(snap) = styles.get(slot)
                && let Some(val) = lookup_token_in_map(&snap.resolved_tokens, token)
            {
                return Some(val);
            }
            for (key, snap) in styles {
                if style_slot == Some(key.as_str()) {
                    continue;
                }
                if let Some(val) = lookup_token_in_map(&snap.resolved_tokens, token) {
                    return Some(val);
                }
            }
        }
        None
    }

    fn record_token_for_occ(
        &mut self,
        occ_id: &OccurrenceId,
        prop_keys: &[&str],
        style_slot: Option<&str>,
        token: &str,
    ) {
        self.referenced_tokens.insert(token.to_owned());
        if let Some(val) = self
            .lookup_occurrence_value(occ_id, prop_keys, style_slot, token)
            .cloned()
        {
            self.occurrence_token_values.insert(token.to_owned(), val);
        }
    }

    /// Records the bare token of a faded colour with its unfaded value.
    fn record_faded_token(
        &mut self,
        occ_id: &OccurrenceId,
        prop_keys: &[&str],
        style_slot: Option<&str>,
        token: &str,
        alpha: TokenAlpha,
    ) {
        self.referenced_tokens.insert(token.to_owned());
        let of_view = lookup_token_in_map(&self.resolved.tokens.values, token);
        // Styles list the plain colours of their tokens, and properties hold what is painted.
        let of_style = self.lookup_occurrence_value(occ_id, &[], style_slot, token);
        let own = of_style.cloned().or_else(|| {
            let painted = self.lookup_occurrence_value(occ_id, prop_keys, None, token)?;
            unfaded(painted, of_view, alpha)
        });
        if let Some(own) = own {
            self.occurrence_token_values.insert(token.to_owned(), own);
        } else if of_view.is_some() && alpha.factor() == 0.0 {
            self.diagnostics.push(format!(
                "`{}` at `{occ_id}` hides its color; resolved_tokens holds the one of the active modes",
                alpha.authored(token)
            ));
        }
    }

    pub(super) fn format_token_and_record(
        &mut self,
        occ_id: &OccurrenceId,
        prop_keys: &[&str],
        style_slot: Option<&str>,
        token: &str,
    ) -> String {
        self.record_token_for_occ(occ_id, prop_keys, style_slot, token);
        self.format_token(token)
    }

    fn format_token(&self, token: &str) -> String {
        if self.framework == TargetFramework::ReactTailwind {
            let var_name = tailwind_css_var_name(self.doc, &self.resolved.tokens, token);
            format!("var({var_name})")
        } else {
            format_token_ref(self.framework, token)
        }
    }

    pub(super) fn format_dim_token_and_record(
        &mut self,
        occ_id: &OccurrenceId,
        binding_key: &str,
        token: &str,
    ) -> String {
        let raw = self.format_token_and_record(occ_id, &[binding_key], None, token);
        if self.framework == TargetFramework::Gpui {
            format!("gpui::px({raw})")
        } else {
            raw
        }
    }

    pub(super) fn node_code_connect(&self, rnode: &RenderNode) -> Option<&'a CodeConnectEntry> {
        self.code_connect_hints
            .get(&rnode.key)
            .or_else(|| self.code_connect_hints.get(&rnode.source_node_id))
            .or_else(|| {
                rnode
                    .component_id
                    .as_deref()
                    .and_then(|cid| self.code_connect_hints.get(cid))
            })
    }

    fn finalize_tokens(&mut self) -> BTreeMap<String, ResolvedTokenValue> {
        let mut out = BTreeMap::new();
        for token in &self.referenced_tokens {
            let found = lookup_token_in_map(&self.occurrence_token_values, token)
                .or_else(|| lookup_token_in_map(&self.resolved.tokens.values, token));
            if let Some(val) = found {
                out.insert(token.clone(), ResolvedTokenValue::from(val));
            } else {
                out.insert(token.clone(), ResolvedTokenValue::Null);
                self.diagnostics
                    .push(format!("unresolved token reference: {token}"));
            }
        }
        out
    }
}

/// The colour that `alpha` faded to `painted`: that of the view where it fits, else the quotient.
fn unfaded(
    painted: &VariableValue,
    of_view: Option<&VariableValue>,
    alpha: TokenAlpha,
) -> Option<VariableValue> {
    let VariableValue::Color(painted) = painted else {
        return None;
    };
    if let Some(VariableValue::Color(own)) = of_view
        && alpha.apply(*own) == *painted
    {
        return Some(VariableValue::Color(*own));
    }
    (alpha.factor() > 0.0).then(|| {
        let a = (painted.a / alpha.factor()).min(1.0);
        VariableValue::Color(ColorRgba { a, ..*painted })
    })
}

fn token_key_variants(token: &str) -> (String, String, String) {
    let trimmed = token.trim();
    let stripped = trimmed
        .strip_prefix('$')
        .or_else(|| trimmed.strip_prefix('@'))
        .unwrap_or(trimmed)
        .trim();
    let normalized = if let Some((col, rest)) = stripped.split_once('/')
        && !col.contains('.')
    {
        format!("{col}.{rest}")
    } else {
        stripped.to_owned()
    };
    let with_dollar = format!("${normalized}");
    (stripped.to_owned(), normalized, with_dollar)
}

pub(super) fn lookup_token_in_map<'a>(
    map: &'a BTreeMap<String, VariableValue>,
    token: &str,
) -> Option<&'a VariableValue> {
    let (stripped, normalized, with_dollar) = token_key_variants(token);
    map.get(token)
        .or_else(|| map.get(stripped.as_str()))
        .or_else(|| map.get(normalized.as_str()))
        .or_else(|| map.get(with_dollar.as_str()))
}

fn layout_from_node(node: &NodeRecord) -> LayoutBox {
    let x = normalize_f32(node.transform.m02);
    let y = normalize_f32(node.transform.m12);
    let width = normalize_f32(node.width);
    let height = normalize_f32(node.height);
    LayoutBox {
        x,
        y,
        width,
        height,
        render_x: x,
        render_y: y,
        render_width: width,
        render_height: height,
    }
}

fn build_from_resolved(
    resolved: &ResolvedView,
    occ_id: &OccurrenceId,
    visited: &mut BTreeSet<OccurrenceId>,
    layout_boxes: &mut BTreeMap<String, LayoutBox>,
    diagnostics: &mut Vec<String>,
) -> Option<RenderNode> {
    if !visited.insert(occ_id.clone()) {
        diagnostics.push(format!("cycle detected at occurrence `{occ_id}`"));
        return None;
    }
    let inst = resolved.instances.get(occ_id)?;
    let layout = resolved
        .layout
        .get(occ_id)
        .copied()
        .unwrap_or_else(|| layout_from_node(&inst.effective_node));
    let key = inst.occurrence_id.as_str().to_owned();
    layout_boxes.insert(key.clone(), layout);

    let mut children = Vec::with_capacity(inst.children.len());
    for child_id in &inst.children {
        if let Some(child) =
            build_from_resolved(resolved, child_id, visited, layout_boxes, diagnostics)
        {
            children.push(child);
        }
    }
    visited.remove(occ_id);

    Some(RenderNode {
        key,
        source_node_id: inst.source_node_id.as_str().to_owned(),
        component_id: inst.component_id.as_ref().map(|id| id.as_str().to_owned()),
        node: inst.effective_node.clone(),
        layout,
        children,
    })
}

fn build_from_doc(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    node_id: &NodeId,
    visited: &mut BTreeSet<NodeId>,
    layout_boxes: &mut BTreeMap<String, LayoutBox>,
    diagnostics: &mut Vec<String>,
) -> Option<RenderNode> {
    if !visited.insert(node_id.clone()) {
        diagnostics.push(format!("cycle detected at node `{node_id}`"));
        return None;
    }
    let node = doc.nodes.get(node_id)?;
    let occ_key = OccurrenceId::new(node_id.as_str());
    let layout = resolved
        .layout
        .get(&occ_key)
        .copied()
        .unwrap_or_else(|| layout_from_node(node));
    let key = node_id.as_str().to_owned();
    layout_boxes.insert(key.clone(), layout);

    let mut children = Vec::with_capacity(node.children.len());
    for child_id in &node.children {
        if let Some(child) =
            build_from_doc(doc, resolved, child_id, visited, layout_boxes, diagnostics)
        {
            children.push(child);
        }
    }
    visited.remove(node_id);

    Some(RenderNode {
        key: key.clone(),
        source_node_id: key,
        component_id: node.component_id.as_ref().map(|id| id.as_str().to_owned()),
        node: node.clone(),
        layout,
        children,
    })
}

struct ResolvedTarget {
    root: RenderNode,
    root_occ: OccurrenceId,
    layout_boxes: BTreeMap<String, LayoutBox>,
    diagnostics: Vec<String>,
}

fn resolve_target_tree(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    node_id: &str,
) -> DesignResult<ResolvedTarget> {
    let mut layout_boxes = BTreeMap::new();
    let mut diagnostics = Vec::new();

    let resolved_id =
        match crate::ir::scoped_id::resolve_target_in_doc_or_view(doc, resolved, node_id) {
            crate::ir::FoundNode::One(id) => id,
            crate::ir::FoundNode::Many(addrs) => {
                return Err(DesignError::InvalidParams(
                    crate::ir::scoped_id::ambiguous_node_message(node_id, &addrs),
                ));
            }
            crate::ir::FoundNode::None => {
                return Err(DesignError::NotFound(format!("node `{node_id}`")));
            }
        };

    let exact_occ = OccurrenceId::new(resolved_id.as_str());
    if resolved.instances.contains_key(&exact_occ) {
        let mut visited = BTreeSet::new();
        let root = build_from_resolved(
            resolved,
            &exact_occ,
            &mut visited,
            &mut layout_boxes,
            &mut diagnostics,
        )
        .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}`")))?;
        return Ok(ResolvedTarget {
            root,
            root_occ: exact_occ,
            layout_boxes,
            diagnostics,
        });
    }

    let matching_occs: Vec<OccurrenceId> = resolved
        .instances
        .values()
        .filter(|inst| inst.source_node_id == resolved_id)
        .map(|inst| inst.occurrence_id.clone())
        .collect();
    if let Some(first_occ) = matching_occs.first() {
        if matching_occs.len() > 1 {
            diagnostics.push(format!(
                "multiple instances matched `{node_id}`; selected `{first_occ}`"
            ));
        }
        let mut visited = BTreeSet::new();
        let root = build_from_resolved(
            resolved,
            first_occ,
            &mut visited,
            &mut layout_boxes,
            &mut diagnostics,
        )
        .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}`")))?;
        return Ok(ResolvedTarget {
            root,
            root_occ: first_occ.clone(),
            layout_boxes,
            diagnostics,
        });
    }

    if doc.nodes.contains_key(&resolved_id) {
        let occ = OccurrenceId::new(resolved_id.as_str());
        let mut visited = BTreeSet::new();
        let root = build_from_doc(
            doc,
            resolved,
            &resolved_id,
            &mut visited,
            &mut layout_boxes,
            &mut diagnostics,
        )
        .ok_or_else(|| DesignError::NotFound(format!("node `{node_id}`")))?;
        return Ok(ResolvedTarget {
            root,
            root_occ: occ,
            layout_boxes,
            diagnostics,
        });
    }

    Err(DesignError::NotFound(format!("node `{node_id}`")))
}

pub fn get_design_context(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    node_id: &str,
    client_frameworks: Option<&str>,
    client_languages: Option<&str>,
) -> DesignResult<DesignContextOutput> {
    let framework = select_framework(client_frameworks, client_languages);
    let target = resolve_target_tree(doc, resolved, node_id)?;
    let code_connect_hints = collect_subtree_code_connect(doc, resolved, &target.root_occ)?;

    let mut ctx = EmitCtx {
        framework,
        doc,
        resolved,
        code_connect_hints: &code_connect_hints,
        referenced_tokens: BTreeSet::new(),
        occurrence_token_values: BTreeMap::new(),
        diagnostics: target.diagnostics,
    };

    let code = match framework {
        TargetFramework::Gpui => emit_gpui(&target.root, &mut ctx),
        TargetFramework::ReactTailwind => emit_react_tailwind(&target.root, &mut ctx),
        TargetFramework::SwiftUi => emit_swiftui(&target.root, &mut ctx),
        TargetFramework::KotlinCompose => emit_kotlin_compose(&target.root, &mut ctx),
    };

    let resolved_tokens = ctx.finalize_tokens();
    let diagnostics = ctx.diagnostics;

    Ok(DesignContextOutput {
        node_id: target.root.key,
        framework,
        language: framework.language().to_owned(),
        code,
        layout_boxes: target.layout_boxes,
        resolved_tokens,
        code_connect_hints,
        diagnostics,
    })
}

pub fn get_design_context_mcp(
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    node_id: &str,
    client_frameworks: Option<&str>,
    client_languages: Option<&str>,
) -> DesignResult<McpToolResult> {
    let output = get_design_context(doc, resolved, node_id, client_frameworks, client_languages)?;
    let mut text = String::new();
    let _ = writeln!(
        text,
        "Design context for `{}` ({}, {}):",
        output.node_id,
        output.framework.as_str(),
        output.language
    );
    let _ = writeln!(text, "```{}", output.language);
    let _ = writeln!(text, "{}", output.code);
    text.push_str("```");
    if !output.code_connect_hints.is_empty() {
        let _ = write!(
            text,
            "\nCode Connect hints: {}",
            output.code_connect_hints.len()
        );
    }
    if !output.diagnostics.is_empty() {
        let _ = write!(text, "\nDiagnostics: {}", output.diagnostics.join("; "));
    }
    let structured = McpStructuredContent::DesignContext(Box::new(McpDesignContextContent {
        node_id: output.node_id,
        framework: output.framework.wire_name().to_owned(),
        language: output.language,
        code: output.code,
        layout_boxes: output.layout_boxes,
        resolved_tokens: output.resolved_tokens,
        code_connect_hints: output.code_connect_hints,
        diagnostics: output.diagnostics,
    }));
    Ok(McpToolResult::ok(text, structured))
}
