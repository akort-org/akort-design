//! References to colour tokens, plain or with an alpha, in the form that the document stores.

use crate::error::{DesignError, DesignResult};
use crate::ir::{VariableValue, authored_ref, encode_ref, is_reserved_name, split_ref};
use crate::lang::lexer::{Token, TokenKind};

use super::Parser;
use super::primitives::token_desc;

const COLORS_ONLY: &str = "`/alpha` works only on colours";

/// Says why a faded reference is refused; any other token keeps its message.
pub(super) fn explain_faded(kind: &TokenKind, message: String) -> String {
    if matches!(kind, TokenKind::FadedTokenRef { .. }) {
        format!("{message}; {COLORS_ONLY}")
    } else {
        message
    }
}

impl Parser<'_> {
    pub(super) fn at_color_token(&self) -> bool {
        matches!(
            self.peek().kind,
            TokenKind::TokenRef(_) | TokenKind::FadedTokenRef { .. }
        )
    }

    /// Takes `$name` or `$name/20%`.
    pub(super) fn take_color_token(&mut self) -> Option<String> {
        let reference = match &self.peek().kind {
            TokenKind::TokenRef(name) => name.clone(),
            TokenKind::FadedTokenRef { name, alpha } => encode_ref(name, *alpha),
            _ => return None,
        };
        self.advance();
        Some(reference)
    }

    /// A quoted reference to a colour token, for names that `$` cannot say.
    pub(super) fn expect_color_ref_string(&mut self, label: &str) -> DesignResult<String> {
        let tok = self.peek().clone();
        if matches!(tok.kind, TokenKind::FadedTokenRef { .. }) {
            let found = token_desc(&tok.kind);
            let message = format!("expected string literal for {label}, found `{found}`");
            return Err(self.diagnostic(&tok, message, None));
        }
        let reference = self.expect_string(label)?;
        self.check_ref(&tok, &reference, true)?;
        Ok(reference)
    }

    /// The value of `color-token` or `bg-token`: `$name`, `$name/20%` or a quoted reference.
    pub(super) fn parse_color_token_attr(&mut self, label: &str) -> DesignResult<String> {
        match self.take_color_token() {
            Some(reference) => Ok(reference),
            None => self.expect_color_ref_string(label),
        }
    }

    /// The name of a token that is declared or overridden; its end must not read as an alpha.
    pub(super) fn expect_token_name(&mut self) -> DesignResult<String> {
        let tok = self.peek().clone();
        let name = self.expect_ident_or_string("token name")?;
        if is_reserved_name(&name) {
            let hint = format!("choose another ending, such as `{}_`", name.trim_end());
            return Err(self.error_at(
                &tok,
                format!("token name `{name}` has a reserved ending: `{{N%}}` marks the alpha of a reference"),
                Some(&hint),
            ));
        }
        Ok(name)
    }

    /// Refuses a malformed alpha, and any alpha where no colour is wanted.
    pub(super) fn check_ref(
        &self,
        tok: &Token,
        reference: &str,
        takes_color: bool,
    ) -> DesignResult<()> {
        let (_, alpha) =
            split_ref(reference).map_err(|error| self.error_at(tok, error.to_string(), None))?;
        match alpha {
            Some(_) if !takes_color => Err(self.unwanted_alpha(tok, reference)),
            _ => Ok(()),
        }
    }

    pub(super) fn unwanted_alpha(&self, tok: &Token, reference: &str) -> DesignError {
        let authored = authored_ref(reference);
        self.diagnostic(
            tok,
            format!("unexpected alpha in `{authored}`; {COLORS_ONLY}"),
            None,
        )
    }

    /// Takes a token as the value of another: `$name`, `$name/20%` or `alias("collection", "name")`.
    pub(super) fn take_alias(
        &mut self,
        current_collection: &str,
        takes_color: bool,
    ) -> DesignResult<Option<VariableValue>> {
        let is_faded = matches!(self.peek().kind, TokenKind::FadedTokenRef { .. });
        if (takes_color || !is_faded)
            && let Some(name) = self.take_color_token()
        {
            return Ok(Some(VariableValue::Alias {
                collection: current_collection.to_owned(),
                name,
            }));
        }
        let is_alias = matches!(&self.peek().kind, TokenKind::Ident(word) if word == "alias");
        if !is_alias || self.peek_at(1).kind != TokenKind::LParen {
            return Ok(None);
        }
        self.advance();
        self.expect_token(TokenKind::LParen, "`(`")?;
        let collection = self.expect_string("alias collection name")?;
        self.expect_token(TokenKind::Comma, "`,`")?;
        let name_tok = self.peek().clone();
        let name = self.expect_string("alias token name")?;
        self.check_ref(&name_tok, &name, takes_color)?;
        self.expect_token(TokenKind::RParen, "`)`")?;
        Ok(Some(VariableValue::Alias { collection, name }))
    }
}
