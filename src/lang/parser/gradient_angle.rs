//! `angle=` of a gradient paint, and `transform=`, which it cannot be combined with.

use crate::error::DesignResult;
use crate::ir::gradient_angle::AngledGradient;
use crate::ir::{Paint, PaintKind};
use crate::lang::lexer::{Token, TokenKind};

use super::Parser;
use super::primitives::token_desc;

const FORMS_HINT: &str = "expected degrees like `angle=180deg` or `angle=180`";
/// Units that are named even after a space, where they cannot start anything else.
const DETACHED_UNITS: [&str; 4] = ["deg", "rad", "grad", "turn"];

/// Which of the two attributes turned the gradient of one paint so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GradientTurn {
    Angle,
    Transform,
}

impl Parser<'_> {
    /// Notes that `key_tok` turns the gradient; the other attribute may not have done so before.
    pub(super) fn claim_gradient_turn(
        &self,
        turned_by: &mut Option<GradientTurn>,
        own: GradientTurn,
        key_tok: &Token,
    ) -> DesignResult<()> {
        if turned_by.is_some_and(|other| other != own) {
            return Err(self.error_at(
                key_tok,
                "`angle` and `transform` cannot be combined on one gradient",
                Some("keep one of them: both set the direction"),
            ));
        }
        *turned_by = Some(own);
        Ok(())
    }

    pub(super) fn apply_gradient_angle(
        &mut self,
        paint: &mut Paint,
        turned_by: &mut Option<GradientTurn>,
        key_tok: &Token,
    ) -> DesignResult<()> {
        let kind = AngledGradient::of(&paint.kind);
        let (
            Some(kind),
            PaintKind::GradientLinear { transform, .. }
            | PaintKind::GradientAngular { transform, .. }
            | PaintKind::GradientDiamond { transform, .. },
        ) = (kind, &mut paint.kind)
        else {
            let (message, hint) = if matches!(paint.kind, PaintKind::GradientRadial { .. }) {
                (
                    "`angle` has no effect on a radial gradient",
                    "remove it; a radial gradient looks the same at every angle",
                )
            } else {
                (
                    "`angle` is only valid on gradients",
                    "use it with `linear(...)`, `angular(...)` or `diamond(...)`",
                )
            };
            return Err(self.error_at(key_tok, message, Some(hint)));
        };
        self.claim_gradient_turn(turned_by, GradientTurn::Angle, key_tok)?;
        *transform = kind.transform_at(self.expect_degrees()?);
        Ok(())
    }

    fn expect_degrees(&mut self) -> DesignResult<f32> {
        let degrees = self.expect_f32("gradient angle")?;
        let unit = self.peek().clone();
        let is_attached = unit.start_byte == self.prev_end_byte();
        let is_unit = match &unit.kind {
            TokenKind::Ident(own) if is_attached && own == "deg" => {
                self.advance();
                return Ok(degrees);
            }
            TokenKind::Ident(own) => {
                is_attached || (DETACHED_UNITS.contains(&own.as_str()) && !self.is_attr_start())
            }
            TokenKind::Percent => true,
            _ => false,
        };
        if !is_unit {
            return Ok(degrees);
        }
        let name = token_desc(&unit.kind);
        let message = if name == "deg" {
            "`deg` has to follow the number of a gradient angle without a space".to_owned()
        } else {
            format!("unknown unit `{name}` for a gradient angle")
        };
        Err(self.error_at(&unit, message, Some(FORMS_HINT)))
    }
}

#[cfg(test)]
mod tests {
    use crate::error::{DesignError, ParseDiagnostic};
    use crate::ir::gradient_angle::AngledGradient;
    use crate::ir::{NodeId, NodeRecord, PaintKind, ParseMode, Transform2D};
    use crate::lang::AkDesignFormatter;
    use crate::lang::parser::parse_source;
    use crate::limits::DesignLimits;

    fn source(body: &str) -> String {
        format!("design \"D\" version=1 {{\n  rect \"R\" id=\"r\" {{\n    {body}\n  }}\n}}\n")
    }

    fn node(body: &str) -> NodeRecord {
        let parsed = parse_source(&source(body), None, ParseMode::Strict)
            .unwrap_or_else(|error| panic!("{body}: {error}"));
        parsed.document.nodes[&NodeId::new("r")].clone()
    }

    fn transform(kind: &PaintKind) -> Transform2D {
        match kind {
            PaintKind::GradientLinear { transform, .. }
            | PaintKind::GradientRadial { transform, .. }
            | PaintKind::GradientAngular { transform, .. }
            | PaintKind::GradientDiamond { transform, .. } => *transform,
            other => panic!("no gradient: {other:?}"),
        }
    }

    fn fill(body: &str) -> Transform2D {
        transform(&node(body).fills[0].kind)
    }

    /// The error of `body`, which has to point at the `nth` `at`.
    fn error(body: &str, at: &str, nth: usize) -> ParseDiagnostic {
        let source = source(body);
        let DesignError::Parse(found) =
            parse_source(&source, None, ParseMode::Strict).expect_err(body)
        else {
            panic!("{body}: not a parse error");
        };
        let expected = source.match_indices(at).nth(nth).expect("place").0;
        assert_eq!(found.span.0, expected, "{body}: {found:?}");
        *found
    }

    fn fmt(body: &str) -> String {
        let source = source(body);
        let parsed = parse_source(&source, None, ParseMode::Strict).expect(body);
        let formatted = AkDesignFormatter::new()
            .format_source(
                &source,
                &parsed,
                ParseMode::Strict,
                &DesignLimits::default(),
            )
            .expect("format");
        formatted.lines().nth(2).expect("paint").trim().to_owned()
    }

    #[test]
    fn angle_reads_degrees_with_and_without_the_unit() {
        let down = AngledGradient::Linear.transform_at(180.0);
        for value in ["180deg", "180", "+180deg", "-180", "540deg", "180.0deg"] {
            let body = format!("fill linear(#fff 0, #000 1) angle={value} opacity=0.5");
            assert_eq!(fill(&body), down, "{value}");
            assert_eq!(node(&body).fills[0].opacity, 0.5);
        }
        assert_eq!(
            fill("fill linear(#fff 0, #000 1) angle=-12.5deg"),
            AngledGradient::Linear.transform_at(347.5)
        );
        for kind in ["angular", "diamond"] {
            assert_eq!(
                fill(&format!("fill {kind}(#fff 0, #000 1) angle=30deg")),
                AngledGradient::Centered.transform_at(30.0)
            );
        }
        assert_eq!(
            node("fill linear(#fff 0, #000 1) angle=180 fill #ff0000")
                .fills
                .len(),
            2
        );
    }

    #[test]
    fn angle_turns_a_stroke() {
        let node = node("stroke linear(#fff 0, #000 1) weight=2 angle=45deg align=center");
        assert_eq!(node.strokes[0].weight, 2.0);
        assert_eq!(
            transform(&node.strokes[0].paint.kind),
            AngledGradient::Linear.transform_at(45.0)
        );
    }

    #[test]
    fn wrong_units_and_values_are_errors_at_their_token() {
        for (value, at) in [
            ("180rad", "rad"),
            ("180 rad", "rad"),
            ("0.5turn", "turn"),
            ("180degrees", "degrees"),
            ("180DEG", "DEG"),
            ("50%", "%"),
        ] {
            let found = error(&format!("fill linear(#fff 0) angle={value}"), at, 0);
            assert!(found.message.contains("unknown unit"), "{found:?}");
            assert!(found.hint.is_some(), "{found:?}");
        }
        let found = error("fill linear(#fff 0) angle=180 deg", "deg", 0);
        assert!(found.message.contains("without a space"), "{found:?}");
        for (value, at) in [("deg", "deg"), ("\"180\"", "\"180\""), ("[180]", "[180]")] {
            let found = error(&format!("fill linear(#fff 0) angle={value}"), at, 0);
            assert!(found.message.contains("expected number"), "{found:?}");
        }
        let found = error("fill linear(#fff 0) angle=", "}", 0);
        assert!(found.message.contains("expected number"), "{found:?}");
        let found = error("fill linear(#fff 0) angle=1e39", "1e39", 0);
        assert!(found.message.contains("non-finite"), "{found:?}");
    }

    #[test]
    fn angle_is_an_error_where_it_does_nothing() {
        for body in [
            "fill radial(#fff 0, #000 1) angle=90deg",
            "stroke radial(#fff 0, #000 1) angle=90deg",
            "fill radial(#fff 0) transform=[1, 0, 0, 0, 1, 0] angle=90deg",
        ] {
            let found = error(body, "angle", 0);
            assert!(found.message.contains("radial"), "{found:?}");
        }
        for paint in [
            "#ff0000",
            "$brand",
            "solid color=#ff0000",
            "image \"abc\"",
            "video \"abc\"",
            "pattern \"tile\"",
            "pattern null",
            "custom \"X\" null",
        ] {
            for directive in ["fill", "stroke"] {
                let found = error(&format!("{directive} {paint} angle=90"), "angle", 0);
                assert!(
                    found.message.contains("only valid on gradients"),
                    "{found:?}"
                );
            }
        }
    }

    #[test]
    fn angle_and_transform_exclude_each_other_in_either_order() {
        for directive in ["fill", "stroke"] {
            for kind in ["linear", "angular", "diamond"] {
                for (keys, second) in [
                    ("angle=90deg transform=[1, 0, 0, 0, 1, 0]", "transform"),
                    ("transform=[1, 0, 0, 0, 1, 0] angle=90deg", "angle"),
                    (
                        "angle=10 opacity=0.5 transform=[0, 1, 0, -1, 0, 1]",
                        "transform",
                    ),
                ] {
                    let found = error(
                        &format!("{directive} {kind}(#fff 0) {keys}"),
                        &format!("{second}="),
                        0,
                    );
                    assert!(found.message.contains("cannot be combined"), "{found:?}");
                    assert!(found.hint.is_some_and(|own| own.contains("keep one")));
                }
            }
        }
    }

    #[test]
    fn a_repeated_key_still_takes_the_last_value() {
        assert_eq!(
            fill("fill linear(#fff 0) angle=10 angle=180"),
            AngledGradient::Linear.transform_at(180.0)
        );
        assert_eq!(
            fill("fill linear(#fff 0) transform=[1, 0, 0, 0, 1, 0] transform=[2, 0, 0, 0, 1, 0]")
                .m00,
            2.0
        );
        let two = node(
            "fill linear(#fff 0) angle=10\n    fill linear(#fff 0) transform=[2, 0, 0, 0, 1, 0]",
        );
        assert_eq!(two.fills.len(), 2);
    }

    #[test]
    fn fmt_writes_the_angle_where_one_fits() {
        for (written, formatted) in [
            (
                "linear(X) transform=[0, 1, 0, -1, 0, 1]",
                "linear(X) angle=180deg",
            ),
            ("linear(X) angle=90deg", "linear(X)"),
            ("linear(X) angle=-45", "linear(X) angle=315deg"),
            ("linear(X) angle=0", "linear(X) angle=0deg"),
            ("linear(X) angle=33.25deg", "linear(X) angle=33.25deg"),
            ("angular(X) angle=30", "angular(X) angle=30deg"),
            (
                "diamond(X) angle=45 opacity=0.5",
                "diamond(X) angle=45deg opacity=0.5",
            ),
            (
                "linear(X) transform=[0, 2, 0, -1, 0, 1]",
                "linear(X) transform=[0, 2, 0, -1, 0, 1]",
            ),
            (
                "radial(X) transform=[0, 1, 0, -1, 0, 1]",
                "radial(X) transform=[0, 1, 0, -1, 0, 1]",
            ),
        ] {
            let stops = "#ffffff 0, #000000 1";
            for directive in ["fill", "stroke"] {
                let written = format!("{directive} {}", written.replace('X', stops));
                let expected = format!("{directive} {}", formatted.replace('X', stops));
                assert_eq!(fmt(&written), expected);
                assert_eq!(fmt(&expected), expected);
            }
        }
    }

    #[test]
    fn fmt_keeps_every_matrix() {
        for kind in ["linear", "angular", "diamond"] {
            for step in -400..400 {
                let written = format!("fill {kind}(#ffffff 0) angle={}", step as f32 * 1.37);
                assert_eq!(fill(&fmt(&written)), fill(&written), "{written}");
            }
        }
    }
}
