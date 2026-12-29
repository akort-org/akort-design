//! Where the parts of a parsed module lie in its source.

use std::collections::BTreeMap;
use std::ops::Range;

use crate::error::{DesignError, DesignResult};
use crate::ir::{NodeId, ParseMode, ParsedModule};
use crate::limits::DesignLimits;

/// Byte-range syntax map for a parsed `.akdesign` module.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModuleSyntax {
    pub nodes: BTreeMap<NodeId, NodeSyntax>,
    pub tokens: Vec<TokenSyntax>,
}

/// Source byte ranges for one node declaration and its editable parts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeSyntax {
    pub span: Range<usize>,
    /// Behind the last word of the header.
    pub header_end: usize,
    pub attrs: Vec<AttrSyntax>,
    /// With both braces.
    pub body: Option<Range<usize>>,
    /// In source order, the order of `NodeRecord::fills`.
    pub fills: Vec<FillSyntax>,
    pub overrides: Vec<OverrideSyntax>,
}

impl NodeSyntax {
    pub(super) fn new(start: usize) -> Self {
        Self {
            span: start..start,
            header_end: start,
            attrs: Vec::new(),
            body: None,
            fills: Vec::new(),
            overrides: Vec::new(),
        }
    }
}

/// Source byte range of an attribute value or `bind` directive value.
///
/// `bind` directives are recorded with key `bind:<field>` and `is_token = true`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttrSyntax {
    pub key: String,
    pub value: Range<usize>,
    pub is_token: bool,
}

/// Source byte range of a node fill in `NodeRecord::fills` order.
///
/// `color` is `None` unless the fill is one plain colour or token.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FillSyntax {
    /// The whole paint with its attributes: behind the keyword `fill` in a body, behind `fill=` or
    /// `color=` in a header, up to the end of its last word. Comments can stand between its words.
    pub paint: Range<usize>,
    pub color: Option<Range<usize>>,
    pub is_token: bool,
}

/// Source byte range of an `override` directive inside an instance.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OverrideSyntax {
    pub target_path: String,
    pub key: Option<String>,
    pub value: Option<Range<usize>>,
}

/// Source byte ranges for one token declaration or theme override entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenSyntax {
    pub collection: String,
    pub name: String,
    pub default: Option<Range<usize>>,
    pub modes: BTreeMap<String, Range<usize>>,
    pub end: usize,
}

/// Parses `.akdesign` source text into a normalized [`ParsedModule`] together with
/// its byte-range [`ModuleSyntax`] map.
///
/// # Errors
/// Returns [`DesignError::Parse`] on syntax or ID violations, or
/// [`DesignError::LimitExceeded`] when `max_source_bytes`, `max_ast_depth`,
/// `max_nodes`, or `max_artboards` is exceeded.
pub fn parse_with_syntax(
    source: &str,
    file: Option<&str>,
    mode: ParseMode,
    limits: &DesignLimits,
) -> DesignResult<(ParsedModule, ModuleSyntax)> {
    let (module, syntax) = super::parse_source_inner(source, file, mode, limits, true)?;
    let Some(syntax) = syntax else {
        return Err(DesignError::Internal(
            "parse_with_syntax produced no syntax map".to_owned(),
        ));
    };
    Ok((module, syntax))
}
