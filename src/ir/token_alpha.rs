//! The alpha of a colour reference: `$brand/20%` in the language, `brand{20%}` in every stored string.
use std::borrow::Cow;
use std::fmt;

use thiserror::Error;

use crate::error::DesignError;
use crate::ir::{ColorRgba, normalize_f32};

/// Decimal places of a factor; a percentage has two fewer.
const FACTOR_PLACES: usize = 18;
const PERCENT_PLACES: usize = FACTOR_PLACES - 2;
const FULL: u64 = 10_u64.pow(FACTOR_PLACES as u32);
const ONE_PERCENT: u64 = FULL / 100;

/// A factor from 0 to 1, held as an exact decimal so that `0.07` prints as `7%`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TokenAlpha {
    /// Units of 10^-18.
    units: u64,
}

/// Why the text after the `/` of a token reference is no alpha.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TokenAlphaError {
    #[error("the alpha after `/` is missing")]
    Empty,
    #[error("alpha `{0}` is not a number")]
    NotANumber(String),
    #[error("alpha `{0}` is not finite")]
    NotFinite(String),
    #[error("alpha `{0}` has an exponent")]
    Exponent(String),
    #[error("alpha `{0}` is negative")]
    Negative(String),
    #[error("alpha `{0}` is above 100%")]
    PercentOutOfRange(String),
    #[error("alpha `{0}` is above 1, the largest plain number")]
    NumberOutOfRange(String),
    #[error("alpha `{0}` has too many decimal places")]
    TooPrecise(String),
}

impl TokenAlphaError {
    /// What to write instead.
    pub(crate) fn hint(&self) -> String {
        match self {
            Self::NumberOutOfRange(text)
                if TokenAlpha::parse_modifier(&format!("{text}%")).is_ok() =>
            {
                format!("write `{text}%` for a percentage")
            }
            Self::TooPrecise(_) => format!(
                "use at most {PERCENT_PLACES} decimal places in a percentage, or {FACTOR_PLACES} in a plain number"
            ),
            _ => "write a percentage from `0%` to `100%` or a number from 0 to 1 right after the `/`, as in `$brand/20%`"
                .to_owned(),
        }
    }
}

/// A stored reference whose `{N%}` stands behind nothing or behind another one; no token can have that name.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("malformed alpha in the stored token reference `{0}`")]
pub struct MalformedTokenRef(pub String);

impl From<MalformedTokenRef> for DesignError {
    fn from(error: MalformedTokenRef) -> Self {
        Self::Validation(error.to_string())
    }
}

impl TokenAlpha {
    /// Reads the authored text after the `/`: `20%`, `12.5%` or `0.2`.
    pub fn parse_modifier(text: &str) -> Result<Self, TokenAlphaError> {
        if text.is_empty() {
            return Err(TokenAlphaError::Empty);
        }
        let owned = || text.to_owned();
        let (number, places) = match text.strip_suffix('%') {
            Some(number) => (number, PERCENT_PLACES),
            None => (text, FACTOR_PLACES),
        };
        let Some((whole, fraction)) = decimal_parts(number) else {
            return Err(match number.parse::<f64>() {
                Ok(_) if number.contains(|c: char| c.is_ascii_digit()) => {
                    if number.contains(['e', 'E']) {
                        TokenAlphaError::Exponent(owned())
                    } else if number.starts_with('-') {
                        TokenAlphaError::Negative(owned())
                    } else {
                        TokenAlphaError::NotANumber(owned())
                    }
                }
                Ok(_) => TokenAlphaError::NotFinite(owned()),
                Err(_) => TokenAlphaError::NotANumber(owned()),
            });
        };
        let fraction = fraction.trim_end_matches('0');
        let above = || {
            if places == PERCENT_PLACES {
                TokenAlphaError::PercentOutOfRange(owned())
            } else {
                TokenAlphaError::NumberOutOfRange(owned())
            }
        };
        let limit = FULL / 10_u64.pow(places as u32);
        let whole = match whole.trim_start_matches('0') {
            "" => 0,
            digits => digits.parse::<u64>().map_err(|_| above())?,
        };
        if whole > limit || (whole == limit && !fraction.is_empty()) {
            return Err(above());
        }
        if fraction.len() > places {
            return Err(TokenAlphaError::TooPrecise(owned()));
        }
        let units = format!("{whole}{fraction:0<places$}");
        let units = units.parse().map_err(|_| above())?;
        Ok(Self { units })
    }

    /// The alpha of an `opacity=` value, by its shortest decimal; digits past the 18th place are rounded.
    pub(crate) fn from_factor(factor: f32) -> Result<Self, TokenAlphaError> {
        let text = normalize_f32(factor).to_string();
        let places = text.split_once('.').map_or(0, |(_, places)| places.len());
        if (0.0..=1.0).contains(&factor) && places > FACTOR_PLACES {
            let units = (f64::from(factor) * FULL as f64).round() as u64;
            return Ok(Self { units });
        }
        Self::parse_modifier(&text)
    }

    pub fn factor(self) -> f32 {
        (self.units as f64 / FULL as f64) as f32
    }

    /// The canonical percentage without its sign, such as `12.5`.
    pub(crate) fn percent_text(self) -> String {
        let (whole, rest) = (self.units / ONE_PERCENT, self.units % ONE_PERCENT);
        let text = format!("{whole}.{rest:0PERCENT_PLACES$}");
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    }

    /// The product, rounded to 18 decimal places.
    pub(crate) fn multiply(self, other: Self) -> Self {
        let full = u128::from(FULL);
        let product = (u128::from(self.units) * u128::from(other.units) + full / 2) / full;
        Self {
            units: u64::try_from(product).unwrap_or(FULL),
        }
    }

    /// The colour with its alpha multiplied and clamped to 0..=1.
    pub(crate) fn apply(self, color: ColorRgba) -> ColorRgba {
        let alpha = (color.a * self.factor()).clamp(0.0, 1.0);
        ColorRgba::new(color.r, color.g, color.b, alpha)
    }

    /// The authored form of a bare name with this alpha: `$brand/20%`.
    pub(crate) fn authored(self, base: &str) -> String {
        format!("${base}/{self}")
    }
}

/// The canonical percentage: `20%`.
impl fmt::Display for TokenAlpha {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}%", self.percent_text())
    }
}

/// The digits before and after the point of an unsigned decimal, which needs digits on both sides.
fn decimal_parts(text: &str) -> Option<(&str, &str)> {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    match text.split_once('.') {
        Some((whole, fraction)) => (digits(whole) && digits(fraction)).then_some((whole, fraction)),
        None => digits(text).then_some((text, "")),
    }
}

/// The stored form of a bare reference with an alpha: `brand{20%}`.
pub(crate) fn encode_ref(base: &str, alpha: TokenAlpha) -> String {
    format!("{base}{{{alpha}}}")
}

/// Puts back together what [`split_ref`] took apart.
pub(crate) fn join_ref(base: &str, alpha: Option<TokenAlpha>) -> String {
    alpha.map_or_else(|| base.to_owned(), |alpha| encode_ref(base, alpha))
}

/// What stands before a `{N%}` at the end of `text`, spelled as [`encode_ref`] writes it, and its alpha.
fn strip_alpha(text: &str) -> Option<(&str, TokenAlpha)> {
    let (base, percent) = text.strip_suffix('}')?.rsplit_once('{')?;
    let alpha = TokenAlpha::parse_modifier(percent).ok()?;
    (alpha.to_string() == percent).then_some((base, alpha))
}

/// The base and alpha of a stored reference; any brace outside one canonical `{N%}` at the end is part of the name.
pub(crate) fn split_ref(reference: &str) -> Result<(&str, Option<TokenAlpha>), MalformedTokenRef> {
    match strip_alpha(reference) {
        None => Ok((reference, None)),
        Some((base, _)) if base.is_empty() || strip_alpha(base).is_some() => {
            Err(MalformedTokenRef(reference.to_owned()))
        }
        Some((base, alpha)) => Ok((base, Some(alpha))),
    }
}

/// Whether `name` ends like a faded reference, so that no reference could name it.
pub(crate) fn is_reserved_name(name: &str) -> bool {
    strip_alpha(name.trim_end()).is_some()
}

/// Whether `name` is reserved, or would be without the `_` at its end.
fn is_escapable(name: &str) -> bool {
    is_reserved_name(name.trim_end_matches('_'))
}

/// The name in the language of a variable that a Figma file calls `name`: `x{20%}` becomes `x{20%}_`, and `x{20%}_` one `_` more.
pub fn token_name_from_fig(name: &str) -> Cow<'_, str> {
    if is_escapable(name) {
        Cow::Owned(format!("{name}_"))
    } else {
        Cow::Borrowed(name)
    }
}

/// Undoes [`token_name_from_fig`], for an export.
pub fn token_name_for_fig(name: &str) -> &str {
    name.strip_suffix('_')
        .filter(|own| is_escapable(own))
        .unwrap_or(name)
}

/// Rewrites the base of a stored reference and keeps its alpha.
pub(crate) fn map_ref_base(
    reference: &str,
    map: impl FnOnce(&str) -> String,
) -> Result<String, MalformedTokenRef> {
    let (base, alpha) = split_ref(reference)?;
    Ok(join_ref(&map(base), alpha))
}

/// A stored reference as its author writes it, for messages; a malformed one is shown as it is stored.
pub(crate) fn authored_ref(reference: &str) -> String {
    let bare = reference.strip_prefix('$').unwrap_or(reference);
    match split_ref(bare) {
        Ok((base, Some(alpha))) => alpha.authored(base),
        Ok((_, None)) | Err(_) => format!("${bare}"),
    }
}

/// The reference without its alpha; one that is malformed stays whole, so that no lookup finds it.
pub(crate) fn ref_base(reference: &str) -> &str {
    split_ref(reference).map_or(reference, |(base, _)| base)
}

/// A plain reference as it is stored, and a faded one as its author writes it.
pub(crate) fn shown_ref(reference: &str) -> String {
    match split_ref(reference) {
        Ok((_, Some(_))) => authored_ref(reference),
        Ok((_, None)) | Err(_) => reference.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha(text: &str) -> TokenAlpha {
        TokenAlpha::parse_modifier(text).unwrap()
    }

    #[test]
    fn a_modifier_prints_as_its_exact_percentage() {
        for (text, percent, factor) in [
            ("0.07", "7%", 0.07),
            ("7%", "7%", 0.07),
            ("12.5%", "12.5%", 0.125),
            ("0.125", "12.5%", 0.125),
            ("0.25", "25%", 0.25),
            ("0", "0%", 0.0),
            ("0%", "0%", 0.0),
            ("1", "100%", 1.0),
            ("1.000", "100%", 1.0),
            ("100%", "100%", 1.0),
            ("020.50%", "20.5%", 0.205),
            ("0.007", "0.7%", 0.007),
            ("0.0000000000000001%", "0.0000000000000001%", 1e-18),
            ("0.500000000000000000000000", "50%", 0.5),
        ] {
            let alpha = alpha(text);
            assert_eq!(alpha.to_string(), percent, "{text}");
            assert_eq!(alpha.factor(), factor, "{text}");
            assert_eq!(TokenAlpha::parse_modifier(percent), Ok(alpha));
        }
    }

    #[test]
    fn every_bad_modifier_has_its_own_error() {
        use TokenAlphaError as E;
        type Make = fn(String) -> TokenAlphaError;
        let cases: [(&str, Make); 25] = [
            ("%", E::NotANumber),
            ("abc", E::NotANumber),
            ("20%%", E::NotANumber),
            ("20%x", E::NotANumber),
            (".5", E::NotANumber),
            ("5.%", E::NotANumber),
            ("+20%", E::NotANumber),
            ("1.2.3", E::NotANumber),
            ("-", E::NotANumber),
            ("é", E::NotANumber),
            ("NaN", E::NotFinite),
            ("inf%", E::NotFinite),
            ("-infinity", E::NotFinite),
            ("1e-1", E::Exponent),
            ("2E1%", E::Exponent),
            ("1e999", E::Exponent),
            ("-0.2", E::Negative),
            ("-20%", E::Negative),
            ("100.1%", E::PercentOutOfRange),
            ("101%", E::PercentOutOfRange),
            ("99999999999999999999999%", E::PercentOutOfRange),
            ("1.01", E::NumberOutOfRange),
            ("20", E::NumberOutOfRange),
            ("0.00000000000000001%", E::TooPrecise),
            ("0.0000000000000000001", E::TooPrecise),
        ];
        for (text, make) in cases {
            let error = TokenAlpha::parse_modifier(text).unwrap_err();
            assert_eq!(error, make(text.to_owned()));
        }
        assert_eq!(TokenAlpha::parse_modifier(""), Err(E::Empty));
        assert!(
            E::NumberOutOfRange("20".to_owned())
                .hint()
                .contains("`20%`")
        );
        assert!(
            !E::NumberOutOfRange("200".to_owned())
                .hint()
                .contains("`200%`")
        );
    }

    #[test]
    fn an_opacity_becomes_the_alpha_that_its_decimal_says() {
        assert_eq!(TokenAlpha::from_factor(0.07).unwrap().to_string(), "7%");
        assert_eq!(TokenAlpha::from_factor(-0.0).unwrap().to_string(), "0%");
        assert_eq!(TokenAlpha::from_factor(1e-30).unwrap().to_string(), "0%");
        for step in 0..=10_000_u16 {
            let factor = f32::from(step) / 10_000.0;
            assert_eq!(TokenAlpha::from_factor(factor).unwrap().factor(), factor);
        }
        for bad in [-0.5, 1.5, f32::NAN, f32::INFINITY] {
            assert!(TokenAlpha::from_factor(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn alphas_multiply_exactly_and_fade_a_colour() {
        let product = |a, b| alpha(a).multiply(alpha(b)).to_string();
        assert_eq!(product("20%", "0.5"), "10%");
        assert_eq!(product("7%", "7%"), "0.49%");
        assert_eq!(product("100%", "33.3%"), "33.3%");
        assert_eq!(product("0%", "1"), "0%");

        let color = ColorRgba::new(0.1, 0.2, 0.3, 0.5);
        assert_eq!(
            alpha("50%").apply(color),
            ColorRgba::new(0.1, 0.2, 0.3, 0.25)
        );
        assert_eq!(alpha("1").apply(ColorRgba { a: 3.0, ..color }).a, 1.0);
        assert_eq!(alpha("1").apply(ColorRgba { a: -3.0, ..color }).a, 0.0);
    }

    #[test]
    fn a_reference_round_trips_and_keeps_its_alpha_when_its_base_changes() {
        for base in ["theme.brand", "T/brand", "T/brand/20%", "T/brand/0.2"] {
            assert_eq!(split_ref(base), Ok((base, None)));
            assert_eq!(join_ref(base, None), base);
            for text in ["0%", "12.5%", "20%", "100%"] {
                let stored = encode_ref(base, alpha(text));
                assert_eq!(stored, format!("{base}{{{text}}}"));
                assert_eq!(split_ref(&stored), Ok((base, Some(alpha(text)))));
                assert_eq!(authored_ref(&stored), format!("${base}/{text}"));
                assert_eq!(
                    map_ref_base(&stored, |base| format!("x.{base}")),
                    Ok(format!("x.{stored}"))
                );
            }
        }
        assert_eq!(map_ref_base("a", |_| "b".to_owned()), Ok("b".to_owned()));
        assert_eq!(authored_ref("brand"), "$brand");
        assert_eq!(authored_ref("$brand{20%}"), "$brand/20%");
    }

    #[test]
    fn a_brace_outside_one_canonical_suffix_is_part_of_the_name() {
        for reference in [
            "A{B}/brand",
            "T/has{brace}",
            "a{",
            "a}",
            "a{}",
            "a{20%",
            "a{20%}b",
            "a{20}",
            "a{0.2}",
            "a{20.0%}",
            "a{020%}",
            "a{120%}",
            "x{20%}_",
        ] {
            assert_eq!(split_ref(reference), Ok((reference, None)));
            assert_eq!(authored_ref(reference), format!("${reference}"));
            assert!(!is_reserved_name(reference), "{reference}");
            let faded = format!("{reference}{{20%}}");
            assert_eq!(split_ref(&faded), Ok((reference, Some(alpha("20%")))));
        }
    }

    #[test]
    fn an_alpha_behind_nothing_or_another_alpha_is_an_error() {
        for reference in ["{20%}", "a{20%}{10%}", "{20%}{10%}"] {
            let error = MalformedTokenRef(reference.to_owned());
            assert_eq!(split_ref(reference), Err(error.clone()));
            assert_eq!(map_ref_base(reference, str::to_owned), Err(error));
            assert!(is_reserved_name(reference));
        }
    }

    #[test]
    fn a_reserved_name_of_a_file_gets_a_name_of_its_own_and_comes_back() {
        for (raw, name) in [
            ("brand", "brand"),
            ("brand_", "brand_"),
            ("has{brace}", "has{brace}"),
            ("x{20%}", "x{20%}_"),
            ("x{20%}_", "x{20%}__"),
            ("x{20%} ", "x{20%} _"),
            ("{20%}", "{20%}_"),
            ("x{20%}{10%}", "x{20%}{10%}_"),
        ] {
            let own = token_name_from_fig(raw);
            assert_eq!(own, name);
            assert!(!is_reserved_name(&own), "{own}");
            assert_eq!(token_name_for_fig(&own), raw);
            let faded = encode_ref(&own, alpha("50%"));
            assert_eq!(split_ref(&faded), Ok((name, Some(alpha("50%")))));
        }
        assert_eq!(token_name_for_fig("x{20%}"), "x{20%}");
    }
}
