//! Byte-range planner for token values and modes.

use std::ops::Range;

use crate::ir::AkDesignDocument;
use crate::lang::lexer::{TokenKind, lex_with_limits};
use crate::lang::parser::syntax::{ModuleSyntax, TokenSyntax};
use crate::limits::DesignLimits;

use super::op::{
    EditRefusal, TextChange, format_ident_or_string, format_variable_value, validate_token_value,
};
use super::plan::{OpPlan, plain_plan};

#[allow(clippy::too_many_arguments)]
pub(super) fn plan_token(
    source: &str,
    file: Option<&str>,
    collection: &str,
    name: &str,
    mode: Option<&str>,
    value: &crate::ir::VariableValue,
    doc: &AkDesignDocument,
    syntax: &ModuleSyntax,
    limits: &DesignLimits,
) -> Result<OpPlan, EditRefusal> {
    let col = doc
        .collections
        .get(collection)
        .ok_or(EditRefusal::TokenNotFound)?;
    let var = col.variables.get(name).ok_or(EditRefusal::TokenNotFound)?;
    let effective_mode = mode.unwrap_or(col.default_mode.as_str());
    // A later `tokens` block may have another default than the collection; its bare value is then for that mode.
    let has_default_value =
        effective_mode == col.default_mode && var.values_by_mode.contains_key(effective_mode);
    validate_token_value(var.var_type, value)?;

    let entries: Vec<&TokenSyntax> = syntax
        .tokens
        .iter()
        .filter(|t| t.collection == collection && t.name == name)
        .collect();
    if entries.is_empty() {
        return Err(EditRefusal::TokenNotFound);
    }

    let formatted = format_variable_value(value, collection);
    let file_label = file.unwrap_or_default().to_owned();
    let matching_existing: Vec<Range<usize>> = entries
        .iter()
        .filter_map(|t| {
            t.modes
                .get(effective_mode)
                .cloned()
                .or_else(|| has_default_value.then(|| t.default.clone()).flatten())
        })
        .collect();

    if matching_existing.len() > 1 {
        return Err(EditRefusal::SeveralDeclarations {
            files: vec![file_label; matching_existing.len()],
        });
    }
    if let Some(range) = matching_existing.into_iter().next() {
        return Ok(plain_plan(vec![TextChange {
            range,
            inserted: formatted,
        }]));
    }

    let theme_blocks = scan_theme_override_blocks(source, file, limits);
    let declarations: Vec<&TokenSyntax> = entries
        .iter()
        .copied()
        .filter(|t| {
            t.default.is_some() || !theme_blocks.iter().any(|(range, _)| range.contains(&t.end))
        })
        .collect();
    if declarations.is_empty() {
        return Err(EditRefusal::InvalidValue(
            "cannot add a new mode to a theme-override entry".to_owned(),
        ));
    }
    if declarations.len() > 1 {
        return Err(EditRefusal::SeveralDeclarations {
            files: vec![file_label; declarations.len()],
        });
    }
    let decl = declarations[0];
    let mode_key = format_ident_or_string(effective_mode);
    Ok(plain_plan(vec![TextChange {
        range: decl.end..decl.end,
        inserted: format!(" {mode_key}={formatted}"),
    }]))
}

fn scan_theme_override_blocks(
    source: &str,
    file: Option<&str>,
    limits: &DesignLimits,
) -> Vec<(Range<usize>, Option<String>)> {
    let Ok(tokens) = lex_with_limits(source, file, limits) else {
        return Vec::new();
    };
    let mut blocks = Vec::new();
    let mut stack: Vec<Option<(usize, Option<String>)>> = Vec::new();
    let mut pending: Option<Option<String>> = None;
    let mut i = 0usize;
    while i < tokens.len() {
        let tok = &tokens[i];
        match &tok.kind {
            TokenKind::Ident(s) if stack.len() <= 1 && (s == "theme-override" || s == "theme") => {
                let mut j = i + 1;
                let mut target = match tokens.get(j).map(|t| &t.kind) {
                    Some(TokenKind::Ident(n) | TokenKind::StringLit(n)) => {
                        j += 1;
                        Some(n.clone())
                    }
                    _ => None,
                };
                while let Some(t) = tokens.get(j) {
                    if matches!(t.kind, TokenKind::LBrace | TokenKind::Eof) {
                        break;
                    }
                    if matches!(&t.kind, TokenKind::Ident(k) if k == "base" || k == "collection")
                        && matches!(tokens.get(j + 1).map(|t| &t.kind), Some(TokenKind::Eq))
                        && let Some(TokenKind::Ident(n) | TokenKind::StringLit(n)) =
                            tokens.get(j + 2).map(|t| &t.kind)
                    {
                        target = Some(n.clone());
                        j += 3;
                        continue;
                    }
                    j += 1;
                }
                pending = Some(target);
                i = j;
                continue;
            }
            TokenKind::Ident(s)
                if stack.len() <= 1
                    && matches!(
                        s.as_str(),
                        "design"
                            | "tokens"
                            | "styles"
                            | "code-connect"
                            | "page"
                            | "internal-components"
                    ) =>
            {
                pending = None;
            }
            TokenKind::LBrace => {
                stack.push(pending.take().map(|target| (tok.start_byte, target)));
            }
            TokenKind::RBrace => {
                if let Some(Some((start, target))) = stack.pop() {
                    blocks.push((start..tok.end_byte, target));
                }
                pending = None;
            }
            _ => {}
        }
        i += 1;
    }
    blocks
}
