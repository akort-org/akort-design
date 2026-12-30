use crate::error::DesignResult;
use crate::ir::{GuideFrom, GuideKind, Guides, LayoutGuide, Ruler};
use crate::lang::lexer::TokenKind;

use super::Parser;

impl Parser<'_> {
    /// `layout-guide columns count=12 margin=16 gutter=24`, after the keyword.
    pub(super) fn parse_layout_guide(&mut self) -> DesignResult<LayoutGuide> {
        let kind_tok = self.peek().clone();
        let kind = match self.expect_ident("kind of layout guide")?.as_str() {
            "columns" => GuideKind::Columns,
            "rows" => GuideKind::Rows,
            "grid" => GuideKind::Grid,
            other => {
                let message = format!("unknown layout guide `{other}`");
                let hint = "expected `columns`, `rows` or `grid`";
                return Err(self.error_at(&kind_tok, message, Some(hint)));
            }
        };
        let mut guide = LayoutGuide::new(kind);
        let mut offset_tok = None;
        while self.is_attr_start() {
            let key_tok = self.advance().clone();
            let key = self.expect_ident_str(&key_tok)?;
            self.expect_token(TokenKind::Eq, "`=`")?;
            let number = key.strip_suffix("-token").unwrap_or(&key);
            if matches!(number, "margin" | "offset") {
                offset_tok = Some((key_tok.clone(), number.to_owned()));
            }
            let word = if number == "margin" { "offset" } else { number };
            if number != key && matches!(word, "count" | "offset" | "size" | "gutter") {
                let token = match &self.peek().kind {
                    TokenKind::TokenRef(token) => {
                        let token = token.clone();
                        self.advance();
                        token
                    }
                    _ => {
                        let tok = self.peek().clone();
                        let token = self.expect_string(&key)?;
                        self.check_ref(&tok, &token, false)?;
                        token
                    }
                };
                guide.tokens.insert(word.to_owned(), token);
                continue;
            }
            match key.as_str() {
                "from" => {
                    let tok = self.peek().clone();
                    let word = self.expect_ident("start of a layout guide")?;
                    let from = GuideFrom::WORDS.iter().find(|(_, own, _)| *own == word);
                    let Some((from, ..)) = from else {
                        let message = format!("unknown start `{word}` of a layout guide");
                        let hint = "expected `stretch`, `start`, `center` or `end`";
                        return Err(self.error_at(&tok, message, Some(hint)));
                    };
                    guide.from = *from;
                }
                "count" if matches!(&self.peek().kind, TokenKind::Ident(word) if word == "auto") => {
                    self.advance();
                    guide.count = None;
                }
                "count" => {
                    let tok = self.peek().clone();
                    let count = self.expect_u32("count")?;
                    if i32::try_from(count).is_err() {
                        let message = "`count` of a layout guide is too large".to_owned();
                        return Err(self.error_at(&tok, message, None));
                    }
                    guide.count = Some(count);
                }
                "margin" | "offset" => guide.offset = self.expect_f32(&key)?,
                "size" => guide.size = self.expect_f32("size")?,
                "gutter" => guide.gutter = self.expect_f32("gutter")?,
                "color" => guide.color = self.expect_color()?,
                "visible" => guide.visible = self.expect_bool("visible")?,
                _ => {
                    let message = format!("unknown `layout-guide` attribute `{key}`");
                    return Err(self.error_at(&key_tok, message, None));
                }
            }
        }
        if let Some((tok, word)) = offset_tok
            && word != guide.offset_word()
        {
            let message = format!(
                "this layout guide has `{}`, not `{word}`",
                guide.offset_word()
            );
            let hint = "a guide with `from=stretch` has a margin, all others have an offset";
            return Err(self.error_at(&tok, message, Some(hint)));
        }
        Ok(guide)
    }

    /// `ruler x=432`, after the keyword.
    pub(super) fn parse_ruler(&mut self) -> DesignResult<Ruler> {
        let tok = self.peek().clone();
        let axis = self.expect_ident("`x` or `y`")?;
        if !matches!(axis.as_str(), "x" | "y") {
            let message = format!("a ruler lies at `x` or at `y`, found `{axis}`");
            return Err(self.error_at(&tok, message, None));
        }
        self.expect_token(TokenKind::Eq, "`=`")?;
        let at = self.expect_f32("place of a ruler")?;
        Ok(if axis == "x" {
            Ruler::X(at)
        } else {
            Ruler::Y(at)
        })
    }

    /// One line of the guides of a frame, whose keyword is next.
    pub(super) fn parse_guide_line(&mut self, own: &mut Option<Box<Guides>>) -> DesignResult<()> {
        let is_ruler = matches!(&self.peek().kind, TokenKind::Ident(word) if word == "ruler");
        self.advance();
        let own = own.get_or_insert_default();
        if is_ruler {
            own.rulers.push(self.parse_ruler()?);
        } else {
            own.layout.push(self.parse_layout_guide()?);
        }
        Ok(())
    }
}
