use crate::error::DesignResult;
use crate::ir::{BlendMode, EFFECT_WORDS, END_RADIUS, EffectKind, EffectValue, EffectWord};
use crate::lang::lexer::{Token, TokenKind};

use super::Parser;

impl Parser<'_> {
    /// `blur 10`, `blur 10 start-radius=0 start=[0.5, 0] end=[0.5, 1]`, `noise duo size=2 seed=2133`, `texture seed=2133`, `glass`: what follows the word.
    pub(super) fn parse_effect_in_words(
        &mut self,
        word: &str,
        word_tok: &Token,
        visible: &mut bool,
        blend_mode: &mut BlendMode,
    ) -> DesignResult<EffectKind> {
        let own = self.expect_effect_variant(word, word_tok)?;
        let is_blur = matches!(word, "blur" | "backdrop-blur");
        let mut stated: Vec<(&'static str, EffectValue)> = Vec::new();
        let mut radius = 0.0;
        if is_blur && matches!(self.peek().kind, TokenKind::Number(_)) {
            radius = self.expect_f32("blur radius")?;
        }
        while self.is_attr_start() {
            let key_tok = self.advance().clone();
            let key = self.expect_ident_str(&key_tok)?;
            self.expect_token(TokenKind::Eq, "`=`")?;
            if is_blur && key == END_RADIUS {
                radius = self.expect_f32("blur radius")?;
                continue;
            }
            if let Some(field) = own.fields.iter().find(|field| field.name == key) {
                let value = self.parse_effect_value(field.name, field.default)?;
                stated.push((field.name, value));
                continue;
            }
            if !self.apply_common_effect_attr(&key, visible, blend_mode)? {
                let message = format!("unknown `{word}` attribute `{key}`");
                return Err(self.error_at(&key_tok, message, None));
            }
        }
        Ok(match word {
            "blur" if stated.is_empty() => EffectKind::LayerBlur { radius },
            "backdrop-blur" if stated.is_empty() => EffectKind::BackgroundBlur { radius },
            _ => {
                if is_blur {
                    stated.push((END_RADIUS, EffectValue::Float(radius)));
                }
                own.effect(&stated)
            }
        })
    }

    fn expect_effect_variant(
        &mut self,
        word: &str,
        word_tok: &Token,
    ) -> DesignResult<&'static EffectWord> {
        let known: Vec<_> = EFFECT_WORDS.iter().filter(|own| own.word == word).collect();
        if let [only] = known.as_slice()
            && only.variant.is_none()
        {
            return Ok(only);
        }
        let tok = self.peek().clone();
        let found = match &tok.kind {
            TokenKind::Ident(found) if !self.is_attr_start() => found.as_str(),
            _ => "",
        };
        let Some(own) = known.iter().find(|own| own.variant == Some(found)) else {
            let variants: Vec<_> = known.iter().filter_map(|own| own.variant).collect();
            let message = format!("`{word}` needs its kind");
            let hint = format!("expected {}", variants.join(", "));
            return Err(self.error_at(word_tok, message, Some(&hint)));
        };
        self.advance();
        Ok(own)
    }

    fn parse_effect_value(
        &mut self,
        name: &str,
        default: EffectValue,
    ) -> DesignResult<EffectValue> {
        Ok(match default {
            EffectValue::Float(_) => EffectValue::Float(self.expect_f32(name)?),
            EffectValue::Uint(_) => EffectValue::Uint(self.expect_effect_u32(name)?),
            EffectValue::Bool(_) => EffectValue::Bool(self.expect_bool(name)?),
            EffectValue::Color(_) => EffectValue::Color(self.expect_color()?),
            // One number stands for both.
            EffectValue::Point(_) if matches!(self.peek().kind, TokenKind::Number(_)) => {
                EffectValue::Point([self.expect_f32(name)?; 2])
            }
            EffectValue::Point(_) => {
                let parts = self.parse_f32_array(2, name)?;
                EffectValue::Point([parts[0], parts[1]])
            }
        })
    }

    fn expect_effect_u32(&mut self, name: &str) -> DesignResult<u32> {
        let tok = self.peek().clone();
        let raw = &self.source[tok.start_byte..tok.end_byte];
        if let TokenKind::Number(_) = tok.kind
            && !raw.contains(['.', 'e', 'E', '-', '+'])
            && let Ok(val) = raw.parse::<u32>()
        {
            self.advance();
            return Ok(val);
        }
        let found = if raw.is_empty() { "end of input" } else { raw };
        Err(self.error_at(
            &tok,
            format!(
                "invalid `{name}` value `{found}`: expected whole number in 0..={}",
                u32::MAX
            ),
            None,
        ))
    }
}
