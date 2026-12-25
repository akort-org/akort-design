//! `link`, `link-to` and `link-new-tab`, which together make one link.

use crate::error::DesignResult;
use crate::ir::{LinkOverride, LinkTarget, NodeId, TextLink};
use crate::lang::lexer::{Token, TokenKind};

use super::Parser;

/// The words read so far, with the place of the last one.
#[derive(Debug, Default)]
pub(super) struct LinkWords {
    /// `Some(None)` for `link=none`.
    target: Option<Option<LinkTarget>>,
    new_tab: Option<bool>,
    at: Option<Token>,
}

impl Parser<'_> {
    /// Reads the value of `key` if it is a word for links.
    pub(super) fn parse_link_word(&mut self, key: &str, key_tok: &Token) -> DesignResult<bool> {
        let target = match key {
            "link" if matches!(&self.peek().kind, TokenKind::Ident(word) if word == "none") => {
                self.advance();
                None
            }
            "link" => Some(LinkTarget::Url(self.expect_string("link URL or none")?)),
            "link-to" => {
                let id = self.expect_string("id of a node or page")?;
                Some(LinkTarget::Node(NodeId::new(id)))
            }
            "link-new-tab" => {
                self.link_words.new_tab = Some(self.expect_bool("link-new-tab")?);
                self.link_words.at = Some(key_tok.clone());
                return Ok(true);
            }
            _ => return Ok(false),
        };
        if self.link_words.target.is_some() {
            let message = "a text has one link: state either `link` or `link-to`, and once";
            return Err(self.error_at(key_tok, message, None));
        }
        self.link_words.target = Some(target);
        self.link_words.at = Some(key_tok.clone());
        Ok(true)
    }

    /// The link that the words since the last call make, over the link that holds without them.
    pub(super) fn take_link(
        &mut self,
        inherited: Option<&TextLink>,
    ) -> DesignResult<Option<LinkOverride>> {
        let words = std::mem::take(&mut self.link_words);
        let Some(at) = words.at else {
            return Ok(None);
        };
        let target = match words.target {
            Some(target) => target,
            None => inherited.map(|link| link.target.clone()),
        };
        match (target, words.new_tab) {
            (Some(target), new_tab) => Ok(Some(LinkOverride::To(TextLink {
                target,
                new_tab: new_tab.unwrap_or(false),
            }))),
            (None, None) => Ok(Some(LinkOverride::None)),
            (None, Some(_)) => {
                Err(self.error_at(&at, "`link-new-tab` needs a `link` or a `link-to`", None))
            }
        }
    }
}
