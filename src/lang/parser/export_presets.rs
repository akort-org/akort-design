use crate::error::DesignResult;
use crate::ir::{
    EXPORT_FORMATS, EXPORT_OPTIONS, EXPORT_UNSET, ExportOption, ExportPreset, ExportSize,
    ExportValue, ExportValueKind, export_word,
};
use crate::lang::lexer::{Token, TokenKind};

use super::Parser;

impl Parser<'_> {
    /// `export png scale=2 suffix="@2x"`, after the keyword.
    pub(super) fn parse_export_preset(&mut self) -> DesignResult<ExportPreset> {
        let format = self.expect_export_word("export format", &EXPORT_FORMATS)?;
        let mut preset = ExportPreset::new(format);
        let mut has_size = false;
        while self.is_attr_start() {
            let key_tok = self.advance().clone();
            let key = self.expect_ident_str(&key_tok)?;
            self.expect_token(TokenKind::Eq, "`=`")?;
            let is_unset =
                matches!(&self.peek().kind, TokenKind::Ident(word) if word == EXPORT_UNSET);
            if is_unset {
                self.advance();
            }
            match key.as_str() {
                "scale" if is_unset && !has_size => {
                    has_size = true;
                    preset.size = None;
                }
                "suffix" if is_unset => preset.suffix = None,
                "scale" | "width" | "height" => {
                    let value = self.expect_f32(&key)?;
                    if value <= 0.0 || has_size {
                        let message = if has_size {
                            "an export has one of `scale`, `width` and `height`".to_owned()
                        } else {
                            format!("export `{key}` must be above 0")
                        };
                        return Err(self.error_at(&key_tok, message, None));
                    }
                    has_size = true;
                    preset.size = Some(match key.as_str() {
                        "scale" => ExportSize::Scale(value),
                        "width" => ExportSize::Width(value),
                        _ => ExportSize::Height(value),
                    });
                }
                "suffix" => preset.suffix = Some(self.expect_string("export suffix")?),
                _ => {
                    let option = EXPORT_OPTIONS.iter().find(|option| option.name == key);
                    let Some(option) = option else {
                        let message = format!("unknown `export` attribute `{key}`");
                        return Err(self.error_at(&key_tok, message, None));
                    };
                    let value = if is_unset {
                        ExportValue::Unset
                    } else {
                        self.parse_export_value(option)?
                    };
                    preset.set(option, value);
                }
            }
        }
        Ok(preset)
    }

    fn parse_export_value(&mut self, option: &ExportOption) -> DesignResult<ExportValue> {
        Ok(match option.kind {
            ExportValueKind::Bool => ExportValue::Bool(self.expect_bool(option.name)?),
            ExportValueKind::Float => ExportValue::Float(self.expect_f32(option.name)?),
            ExportValueKind::Words(words) => {
                ExportValue::Word(self.expect_export_word(option.name, words)?)
            }
            ExportValueKind::Int => {
                let start = self.peek().clone();
                let value = self.expect_f32(option.name)?;
                let whole = value as i32;
                if whole as f32 != value {
                    return Err(self.not_whole(&start, option.name));
                }
                ExportValue::Int(whole)
            }
            ExportValueKind::Ratio => {
                let start = self.peek().clone();
                let values = self.parse_u32_array(option.name)?;
                let &[numerator, denominator] = values.as_slice() else {
                    let message = format!("`{}` expects 2 numbers", option.name);
                    return Err(self.error_at(&start, message, None));
                };
                ExportValue::Ratio(numerator, denominator)
            }
        })
    }

    fn not_whole(&self, start: &Token, name: &str) -> crate::error::DesignError {
        self.error_at(start, format!("`{name}` must be a whole number"), None)
    }

    /// One of `words`, which are given as in a `.fig`.
    fn expect_export_word(&mut self, label: &str, words: &[&str]) -> DesignResult<String> {
        let start = self.peek().clone();
        let found = self.expect_ident(label)?;
        let word = words.iter().find(|word| export_word(word) == found);
        word.map(|word| (*word).to_owned()).ok_or_else(|| {
            let known: Vec<_> = words.iter().map(|word| export_word(word)).collect();
            let message = format!("unknown {label} `{found}`");
            self.error_at(&start, message, Some(&format!("use {}", known.join(", "))))
        })
    }
}
