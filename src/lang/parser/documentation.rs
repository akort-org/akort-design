use crate::error::DesignResult;
use crate::ir::{CODE_PLATFORMS, Documentation, VARIABLE_SCOPES, VariableUsage};
use crate::lang::lexer::TokenKind;

use super::Parser;

impl Parser<'_> {
    /// The value of `description`, `description-html` or `docs`; `false` for any other key.
    pub(super) fn apply_documentation_attr(
        &mut self,
        own: &mut Option<Box<Documentation>>,
        key: &str,
    ) -> DesignResult<bool> {
        match key {
            "description" => {
                own.get_or_insert_default().text = Some(self.expect_string("description")?);
            }
            "description-html" => {
                own.get_or_insert_default().html = Some(self.expect_string("description-html")?);
            }
            "docs" => {
                let links = if self.peek().kind == TokenKind::LBracket {
                    self.parse_items("docs", |parser| parser.expect_string("docs"))?
                } else {
                    vec![self.expect_string("docs")?]
                };
                own.get_or_insert_default().links = Some(links);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// The value of `scopes`, `code-web`, `code-android` or `code-ios`; `false` for any other key.
    pub(super) fn apply_usage_attr(
        &mut self,
        own: &mut Option<Box<VariableUsage>>,
        key: &str,
    ) -> DesignResult<bool> {
        if key == "scopes" {
            let scopes = self.parse_items("scopes", Self::parse_scope)?;
            // The first word is what a variable without scopes is.
            if scopes != [VARIABLE_SCOPES[0].1] {
                own.get_or_insert_default().scopes = Some(scopes);
            }
            return Ok(true);
        }
        let platform = CODE_PLATFORMS.iter().find(|(word, _)| *word == key);
        let Some((_, platform)) = platform else {
            return Ok(false);
        };
        let name = self.expect_string(key)?;
        let code = &mut own.get_or_insert_default().code;
        code.insert((*platform).to_owned(), name);
        Ok(true)
    }

    fn parse_scope(&mut self) -> DesignResult<String> {
        let tok = self.peek().clone();
        if matches!(tok.kind, TokenKind::StringLit(_)) {
            return self.expect_string("scope");
        }
        let word = self.expect_ident("scope")?;
        let scope = VARIABLE_SCOPES.iter().find(|(own, _)| *own == word);
        let scope = scope.map(|(_, name)| (*name).to_owned());
        scope.ok_or_else(|| {
            let words: Vec<&str> = VARIABLE_SCOPES.iter().map(|(word, _)| *word).collect();
            let hint = format!("expected one of {}", words.join(", "));
            self.error_at(&tok, format!("unknown scope `{word}`"), Some(&hint))
        })
    }

    fn parse_items<T>(
        &mut self,
        label: &str,
        mut item: impl FnMut(&mut Self) -> DesignResult<T>,
    ) -> DesignResult<Vec<T>> {
        self.expect_token(TokenKind::LBracket, "`[`")?;
        let mut items = Vec::new();
        while self.peek().kind != TokenKind::RBracket {
            items.push(item(self)?);
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else if self.peek().kind != TokenKind::RBracket {
                let tok = self.peek().clone();
                let message = format!("expected `,` or `]` in `{label}`");
                return Err(self.error_at(&tok, message, None));
            }
        }
        self.expect_token(TokenKind::RBracket, "`]`")?;
        Ok(items)
    }
}
