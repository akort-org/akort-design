//! Puts the comments of a source back into what the printer made of it.
//!
//! The printer works on the IR, which holds no comments. Both the source and the printed text are
//! parsed to an outline of statements, each comment is bound to a statement of the source, and the
//! same statement of the printed text gets it. What comes out is checked before it is returned.

mod placement;
mod tree;
mod weave;

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use crate::error::{DesignError, DesignResult};
use crate::ir::{AkDesignDocument, NodeId, NodeKind, NodeRecord, ParseMode, ParsedModule, UseDecl};
use crate::lang::lexer::comment_spans;
use crate::lang::parser::parse_source_with_limits;
use crate::lang::parser::syntax::parse_with_syntax;
use crate::limits::DesignLimits;

use self::placement::place_comments;
use self::tree::StatementTree;
use self::weave::weave;
use super::paint_order::PaintOrder;
use super::{AkDesignFormatter, print_module};

/// A printed module and what it says when it is read again.
pub(crate) struct Formatted {
    pub(crate) text: String,
    pub(crate) module: ParsedModule,
}

impl AkDesignFormatter {
    /// Formats `module` with every comment of `source`, the text it was parsed from under `mode`.
    ///
    /// # Errors
    /// Returns [`DesignError::Validation`] with file and line if a comment would get lost or the
    /// text would no longer say what `module` says, and parse or limit errors.
    pub fn format_source(
        &self,
        source: &str,
        module: &ParsedModule,
        mode: ParseMode,
        limits: &DesignLimits,
    ) -> DesignResult<String> {
        let formatted = format_checked(source, module, mode, limits, &BTreeSet::new())?;
        Ok(formatted.text)
    }
}

/// As [`AkDesignFormatter::format_source`]; the nodes `as_written` keep the form of their slot children.
pub(crate) fn format_checked(
    source: &str,
    module: &ParsedModule,
    mode: ParseMode,
    limits: &DesignLimits,
    as_written: &BTreeSet<NodeId>,
) -> DesignResult<Formatted> {
    let file = Some(module.rel_path.as_str());
    let printed = print_module(module, as_written);
    let comments = comment_spans(source, file, limits)?;
    if comments.is_empty() {
        let reparsed = parse_source_with_limits(&printed, file, mode, limits)?;
        check_same_meaning(module, &reparsed)?;
        return Ok(Formatted {
            text: printed,
            module: reparsed,
        });
    }
    let (_, source_syntax) = parse_with_syntax(source, file, mode, limits)?;
    let (printed_module, printed_syntax) = parse_with_syntax(&printed, file, mode, limits)?;
    let from = StatementTree::new(source_syntax.statements);
    let to = StatementTree::new(printed_syntax.statements);
    let placed = place_comments(source, &comments, &from, &to).map_err(|at| {
        let line = source[..at].matches('\n').count() + 1;
        let reason = "a later declaration replaces the one that this comment belongs to";
        refusal(module, line, reason)
    })?;
    let text = weave(&printed, &to, placed);

    check_same_comments(source, &comments, &text, module, limits)?;
    let reparsed = parse_source_with_limits(&text, file, mode, limits)?;
    check_same_meaning(module, &reparsed)?;
    if reparsed.document != printed_module.document
        || reparsed.slots != printed_module.slots
        || reparsed.slot_fills != printed_module.slot_fills
    {
        return Err(refusal(module, 1, "a comment would change the design"));
    }
    Ok(Formatted {
        text,
        module: reparsed,
    })
}

/// The text of a comment as it is printed; only white space at the end of a line comment goes.
fn comment_text(comment: &str) -> &str {
    if is_line_comment(comment) {
        comment.trim_end()
    } else {
        comment
    }
}

fn is_line_comment(comment: &str) -> bool {
    comment.starts_with("//")
}

fn check_same_comments(
    source: &str,
    comments: &[Range<usize>],
    text: &str,
    module: &ParsedModule,
    limits: &DesignLimits,
) -> DesignResult<()> {
    let mut left: BTreeMap<&str, usize> = BTreeMap::new();
    let written = comment_spans(text, Some(&module.rel_path), limits)?;
    for span in &written {
        *left.entry(comment_text(&text[span.clone()])).or_default() += 1;
    }
    for span in comments {
        match left.get_mut(comment_text(&source[span.clone()])) {
            Some(count) if *count > 0 => *count -= 1,
            _ => {
                let line = source[..span.start].matches('\n').count() + 1;
                return Err(refusal(module, line, "this comment would get lost"));
            }
        }
    }
    if written.len() != comments.len() {
        return Err(refusal(module, 1, "a comment would be written twice"));
    }
    Ok(())
}

fn check_same_meaning(module: &ParsedModule, reparsed: &ParsedModule) -> DesignResult<()> {
    let (old, new) = (&module.document, &reparsed.document);
    for (id, node) in &old.nodes {
        let is_kept = new.nodes.get(id).is_some_and(|other| {
            node == other || without_slot_order(node, old) == without_slot_order(other, new)
        });
        if !is_kept {
            let line = module.spans.get(id).map_or(1, |span| span.line as usize);
            return Err(refusal(module, line, &format!("node `{id}` would change")));
        }
        let is_drawn_alike = new.nodes.get(id).is_some_and(|other| {
            PaintOrder::of_module(old, &module.slots, &module.slot_fills, node)
                == PaintOrder::of_module(new, &reparsed.slots, &reparsed.slot_fills, other)
        });
        if !is_drawn_alike {
            let line = module.spans.get(id).map_or(1, |span| span.line as usize);
            let reason = format!("the children of `{id}` would be drawn in another order");
            return Err(refusal(module, line, &reason));
        }
    }
    let uses = |module: &ParsedModule| {
        let mut uses: Vec<_> = module.uses.iter().map(use_words).collect();
        uses.sort_unstable();
        uses
    };
    let is_same = old.nodes.len() == new.nodes.len()
        && (old == new || without_nodes(old) == without_nodes(new))
        && uses(module) == uses(reparsed)
        && slot_names(module) == slot_names(reparsed)
        && module.preservation_ref == reparsed.preservation_ref;
    if !is_same {
        return Err(refusal(module, 1, "the design would change"));
    }
    Ok(())
}

/// The printer may join the children of a slot in an instance; [`PaintOrder`] says if it can.
fn without_slot_order(node: &NodeRecord, doc: &AkDesignDocument) -> NodeRecord {
    let slot = |id: &NodeId| {
        doc.nodes
            .get(id)
            .and_then(|child| child.slot_name.as_deref())
    };
    let mut node = node.clone();
    if node.kind == NodeKind::Instance {
        node.children.sort_unstable();
    }
    let parent = node.parent.as_ref().and_then(|id| doc.nodes.get(id));
    if parent.is_some_and(|parent| {
        parent.kind == NodeKind::Instance && parent.children.iter().any(|id| slot(id).is_some())
    }) {
        node.order_key.clear();
    }
    node
}

fn without_nodes(doc: &AkDesignDocument) -> AkDesignDocument {
    AkDesignDocument {
        nodes: BTreeMap::new(),
        ..doc.clone()
    }
}

/// Which slots each node has; what is in them stands in the `slot_name` of the children.
fn slot_names(module: &ParsedModule) -> BTreeSet<(&NodeId, &str)> {
    let declared = module.slots.iter().flat_map(|(id, slots)| {
        let names = slots.iter().map(|slot| slot.name.as_str());
        names.map(move |name| (id, name))
    });
    let filled = module.slot_fills.iter().flat_map(|(id, fills)| {
        let names = fills.iter().map(|fill| fill.slot_name.as_str());
        names.map(move |name| (id, name))
    });
    let loose = module.document.nodes.values().filter_map(|node| {
        let parent = node.parent.as_ref()?;
        Some((parent, node.slot_name.as_deref()?))
    });
    declared.chain(filled).chain(loose).collect()
}

fn use_words(decl: &UseDecl) -> (String, String) {
    (decl.alias.clone(), decl.module_path.clone())
}

fn refusal(module: &ParsedModule, line: usize, reason: &str) -> DesignError {
    DesignError::Validation(format!(
        "{}:{line}: cannot format this file, {reason}; nothing was written",
        module.rel_path
    ))
}
