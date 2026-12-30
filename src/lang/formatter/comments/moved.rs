//! Shares the comments of one source between the two files that an extraction makes of it.

use std::collections::{BTreeMap, BTreeSet};

use crate::error::{DesignError, DesignResult};
use crate::ir::{NodeId, ParseMode, ParsedModule};
use crate::lang::lexer::comment_spans;
use crate::lang::parser::parse_source_with_limits;
use crate::lang::parser::syntax::{StatementKind, parse_with_syntax};
use crate::limits::DesignLimits;

use super::placement::{Place, Target, place_comments};
use super::tree::{Names, StatementTree, connected_node};
use super::weave::weave;
use super::{CHANGES_DESIGN, REPLACED, check_same_comments, is_same_design, line_of, print_module};

const OWNER: usize = 0;
const COMPONENT: usize = 1;

/// What became of the nodes and pages of a source, from the id in it to the id in the printed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MovedNodes {
    /// The id in the source of the extracted node, which is in both maps.
    pub(crate) root: NodeId,
    pub(crate) in_owner: BTreeMap<NodeId, NodeId>,
    pub(crate) in_component: BTreeMap<NodeId, NodeId>,
}

pub(crate) struct MovedTexts {
    pub(crate) owner: String,
    pub(crate) component: String,
}

/// Prints `owner` and `component` with each comment of `source`, the text of the owner before.
///
/// The comments above the extracted node stay in the owner; those in it and behind it move.
///
/// # Errors
/// Returns [`DesignError::Validation`] with file and line if a comment would get lost or would
/// change a design, and parse or limit errors.
pub(crate) fn print_moved(
    source: &str,
    owner: &ParsedModule,
    component: &ParsedModule,
    nodes: &MovedNodes,
    mode: ParseMode,
    limits: &DesignLimits,
) -> DesignResult<MovedTexts> {
    let refusal = |line: usize, reason: &str| {
        DesignError::Validation(format!(
            "{}:{line}: cannot extract from this file, {reason}; nothing was written",
            owner.rel_path
        ))
    };
    let print = |module| print_module(module, &BTreeSet::new());
    let (bare_owner, bare_component) = (print(owner), print(component));
    let comments = comment_spans(source, Some(&owner.rel_path), limits)?;
    if comments.is_empty() {
        return Ok(MovedTexts {
            owner: bare_owner,
            component: bare_component,
        });
    }

    let parse = |text: &str, file: &str| {
        let (module, syntax) = parse_with_syntax(text, Some(file), mode, limits)?;
        Ok::<_, DesignError>((module, StatementTree::new(syntax.statements)))
    };
    let (_, from) = parse(source, &owner.rel_path)?;
    let (owner_module, owner_tree) = parse(&bare_owner, &owner.rel_path)?;
    let (component_module, component_tree) = parse(&bare_component, &component.rel_path)?;
    let target = |tree, ids| Target {
        tree,
        names: Names::Mapped {
            ids,
            rel_path: &owner.rel_path,
        },
    };
    let targets = [
        target(&owner_tree, &nodes.in_owner),
        target(&component_tree, &nodes.in_component),
    ];
    let moved = moved_statements(&from, nodes, &owner.rel_path)?;
    let target_of = |place: Place| match place {
        Place::Above(own) if is_root(&from, own, nodes) => OWNER,
        _ if place.statement().is_some_and(|own| moved[own]) => COMPONENT,
        _ => OWNER,
    };
    let placed = place_comments(source, &comments, &from, &targets, target_of)
        .map_err(|at| refusal(line_of(source, at), REPLACED))?;
    let [in_owner, in_component] = <[_; 2]>::try_from(placed)
        .map_err(|_| DesignError::Internal("two files need two sets of comments".to_owned()))?;
    let texts = MovedTexts {
        owner: weave(&bare_owner, &owner_tree, in_owner),
        component: weave(&bare_component, &component_tree, in_component),
    };

    let files = [
        (owner.rel_path.as_str(), texts.owner.as_str(), &owner_module),
        (&component.rel_path, &texts.component, &component_module),
    ];
    let written = files.map(|(file, text, _)| (file, text));
    check_same_comments(source, &comments, &written, limits)?
        .map_err(|(line, reason)| refusal(line, reason))?;
    for (file, text, bare) in files {
        let woven = parse_source_with_limits(text, Some(file), mode, limits)?;
        if !is_same_design(bare, &woven) {
            return Err(refusal(1, CHANGES_DESIGN));
        }
    }
    Ok(texts)
}

fn is_root(from: &StatementTree, idx: usize, nodes: &MovedNodes) -> bool {
    let own = &from.statements[idx];
    own.kind == StatementKind::Node && own.name == nodes.root.as_str()
}

/// The extracted node with all that is in it, and each `code-connect` of a node in it.
fn moved_statements(
    from: &StatementTree,
    nodes: &MovedNodes,
    rel_path: &str,
) -> DesignResult<Vec<bool>> {
    let mut moved: Vec<bool> = Vec::with_capacity(from.statements.len());
    let mut has_root = false;
    for (idx, own) in from.statements.iter().enumerate() {
        let is_connect = || {
            let id = connected_node(&own.name, rel_path);
            nodes.in_component.contains_key(&id) && !nodes.in_owner.contains_key(&id)
        };
        let is_root = is_root(from, idx, nodes);
        has_root |= is_root;
        moved.push(
            is_root
                || own.parent.is_some_and(|parent| moved[parent])
                || own.kind == StatementKind::CodeConnect && is_connect(),
        );
    }
    if !has_root {
        return Err(DesignError::Internal(format!(
            "node `{}` is not in the source of `{rel_path}`",
            nodes.root
        )));
    }
    Ok(moved)
}
