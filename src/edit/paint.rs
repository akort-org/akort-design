//! Rewrites the one value that decides the colour of a solid paint, wherever the paint stands.

use std::ops::Range;

use crate::lang::formatter::escape_str;
use crate::lang::lexer::{Token, TokenKind, lex_with_limits};
use crate::limits::DesignLimits;

use super::op::{EditRefusal, FillValue, TextChange, format_fill_value};

/// The paint behind the only `fill` of an override block `{ ... }`; `None` if the block is empty.
pub(super) fn find_block_paint(
    source: &str,
    file: Option<&str>,
    block: &Range<usize>,
    limits: &DesignLimits,
) -> Result<Option<Range<usize>>, EditRefusal> {
    let tokens = lex_range(source, file, block, limits)?;
    match tokens.as_slice() {
        [_, _] => Ok(None),
        [_, keyword, paint @ .., _] if is_word(keyword, "fill") && !paint.is_empty() => Ok(Some(
            block.start + paint[0].start_byte..block.start + paint[paint.len() - 1].end_byte,
        )),
        _ => Err(EditRefusal::NoSolidFill),
    }
}

enum Setter {
    /// `#hex`, `rgba(...)` or `$token` as the first word of the paint.
    Head,
    /// `color=` with a colour or a `$token`.
    Color,
    /// `token="..."`.
    TokenName,
}

/// Makes the solid paint at `paint` say `value` and keeps its other attributes.
///
/// The parser lets the last token win over any colour, and the last colour over earlier ones; a
/// colour stays stored beside a token. The caller has refused a colour for a paint with a token.
pub(super) fn plan_solid_paint(
    source: &str,
    file: Option<&str>,
    paint: &Range<usize>,
    value: &FillValue,
    limits: &DesignLimits,
) -> Result<Vec<TextChange>, EditRefusal> {
    let tokens = lex_range(source, file, paint, limits)?;
    let setters = find_setters(&tokens).ok_or(EditRefusal::NoSolidFill)?;
    let at = |range: &Range<usize>| paint.start + range.start..paint.start + range.end;
    let formatted = format_fill_value(value);

    let Some(((last_kind, last), earlier)) = setters.split_last() else {
        let behind_solid = paint.start + tokens[0].end_byte;
        return Ok(vec![TextChange {
            range: behind_solid..behind_solid,
            inserted: format!(" color={formatted}"),
        }]);
    };
    let FillValue::Token(name) = value else {
        return Ok(vec![TextChange {
            range: at(last),
            inserted: formatted,
        }]);
    };
    // Every setter is rewritten, so no old colour or token stays behind the new one.
    let say_token = |kind: &Setter| match kind {
        Setter::Head | Setter::Color => formatted.clone(),
        Setter::TokenName => format!("\"{}\"", escape_str(name)),
    };
    let mut edits: Vec<TextChange> = earlier
        .iter()
        .map(|(kind, range)| TextChange {
            range: at(range),
            inserted: match kind {
                Setter::Head => "solid".to_owned(),
                _ => say_token(kind),
            },
        })
        .collect();
    edits.push(TextChange {
        range: at(last),
        inserted: say_token(last_kind),
    });
    Ok(edits)
}

fn lex_range(
    source: &str,
    file: Option<&str>,
    range: &Range<usize>,
    limits: &DesignLimits,
) -> Result<Vec<Token>, EditRefusal> {
    let mut tokens = lex_with_limits(&source[range.clone()], file, limits)
        .map_err(|err| EditRefusal::InvalidValue(err.to_string()))?;
    tokens.pop_if(|token| token.kind == TokenKind::Eof);
    Ok(tokens)
}

fn is_word(token: &Token, word: &str) -> bool {
    matches!(&token.kind, TokenKind::Ident(own) if own == word)
}

/// All values that set the colour or token of a solid paint, in source order; `None` for any other paint.
fn find_setters(tokens: &[Token]) -> Option<Vec<(Setter, Range<usize>)>> {
    let mut setters = Vec::new();
    let mut rest = tokens;
    if is_word(tokens.first()?, "solid") {
        rest = &rest[1..];
    } else {
        let len = color_len(rest)?;
        setters.push((Setter::Head, rest[0].start_byte..rest[len - 1].end_byte));
        rest = &rest[len..];
    }
    while let [key, equals, value @ ..] = rest {
        if equals.kind != TokenKind::Eq || value.is_empty() {
            return None;
        }
        let len = color_len(value).unwrap_or(1);
        let range = value[0].start_byte..value[len - 1].end_byte;
        if is_word(key, "color") {
            setters.push((Setter::Color, range));
        } else if is_word(key, "token") {
            setters.push((Setter::TokenName, range));
        }
        rest = &value[len..];
    }
    rest.is_empty().then_some(setters)
}

/// How many tokens the colour or `$token` at the start of `tokens` takes.
fn color_len(tokens: &[Token]) -> Option<usize> {
    match &tokens.first()?.kind {
        TokenKind::HexColor(_) | TokenKind::TokenRef(_) | TokenKind::FadedTokenRef { .. } => {
            Some(1)
        }
        TokenKind::Ident(name) if name == "rgba" => tokens
            .iter()
            .position(|token| token.kind == TokenKind::RParen)
            .map(|end| end + 1),
        _ => None,
    }
}
