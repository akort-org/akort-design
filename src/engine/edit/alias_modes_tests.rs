use std::fmt::Write as _;

use super::*;
use crate::ir::{ParseMode, ThemeOverlay};
use crate::lang::parse_source;
use crate::variables::resolve::{enumerate_mode_matrices, resolve_tokens};

const COLLECTIONS: usize = 3;
const TOKENS: usize = 2;
const MODES: [&str; 3] = ["m0", "m1", "m2"];

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }
}

/// `values[token][mode]`: a mode without a value falls back to the first one.
type Values = Vec<Vec<Option<String>>>;

fn random_value(rng: &mut Rng) -> String {
    match rng.below(80) {
        0..=47 => "#102030".to_owned(),
        48 => format!("alias(\"C{}\", \"size\")", rng.below(COLLECTIONS)),
        49 => "alias(\"C0\", \"missing\")".to_owned(),
        _ => format!(
            "alias(\"C{}\", \"t{}\")",
            rng.below(COLLECTIONS),
            rng.below(TOKENS)
        ),
    }
}

fn document(values: &Values) -> AkDesignDocument {
    let mut source = String::from("design \"D\" version=1 {\n");
    for col in 0..COLLECTIONS {
        let _ = writeln!(
            source,
            "tokens C{col} modes=[m0, m1, m2] {{\nfloat size = 1"
        );
        for token in 0..TOKENS {
            let _ = write!(source, "color t{token}");
            for (mode, value) in MODES.iter().zip(&values[col * TOKENS + token]) {
                if let Some(value) = value {
                    let _ = write!(source, " {mode}={value}");
                }
            }
            source.push('\n');
        }
        source.push_str("}\n");
    }
    source.push_str("}\n");
    parse_source(&source, None, ParseMode::LosslessImport)
        .unwrap_or_else(|err| panic!("{err}\n{source}"))
        .document
}

fn renders(doc: &AkDesignDocument, active_modes: &BTreeMap<String, String>) -> bool {
    let overlay = ThemeOverlay {
        active_modes: active_modes.clone(),
        ..ThemeOverlay::default()
    };
    resolve_tokens(doc, Some(&overlay)).is_ok()
}

#[test]
fn agrees_with_resolving_every_combination() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let (mut refused, mut already_broken, mut allowed, mut broken_before) = (0, 0, 0, 0);
    for case in 0..3000 {
        let mut values: Values = (0..COLLECTIONS * TOKENS)
            .map(|_| {
                let mut own = vec![Some(random_value(&mut rng))];
                own.extend(
                    (1..MODES.len()).map(|_| (rng.below(2) == 0).then(|| random_value(&mut rng))),
                );
                own
            })
            .collect();
        let before = document(&values);
        let (token, mode) = (rng.below(values.len()), rng.below(MODES.len()));
        values[token][mode] = Some(random_value(&mut rng));
        let after = document(&values);

        let result = check_changed_aliases(&before, &after, MAX_ALIAS_STEPS);
        let combinations = enumerate_mode_matrices(&after, 27).expect("27 combinations");
        let newly_broken = combinations
            .iter()
            .any(|modes| renders(&before, modes) && !renders(&after, modes));
        let any_broken = combinations.iter().any(|modes| !renders(&after, modes));
        if newly_broken {
            assert!(result.is_err(), "case {case}: {values:?}");
        }
        match result {
            Err(reason) => {
                assert!(any_broken, "case {case}: {reason}\n{values:?}");
                refused += 1;
                already_broken += usize::from(!newly_broken);
            }
            Ok(()) if any_broken => broken_before += 1,
            Ok(()) => allowed += 1,
        }
    }
    println!(
        "refused {refused} ({already_broken} in combinations broken before), allowed {allowed}, broken elsewhere and allowed {broken_before}"
    );
    assert!(refused > 200 && allowed > 200 && broken_before > 200);
}

#[test]
fn a_chain_may_be_as_long_as_the_resolver_allows() {
    for (tokens, ok) in [(MAX_ALIAS_HOPS, true), (MAX_ALIAS_HOPS + 1, false)] {
        let chain = |cut: Option<usize>| {
            let mut source = String::from("design \"D\" version=1 { tokens P {\n");
            for at in 0..tokens {
                if at + 1 == tokens || cut == Some(at) {
                    let _ = writeln!(source, "color t{at} = #ffffff");
                } else {
                    let _ = writeln!(source, "color t{at} = $t{}", at + 1);
                }
            }
            source.push_str("} }");
            parse_source(&source, None, ParseMode::LosslessImport)
                .expect("chain parses")
                .document
        };
        let after = chain(None);
        assert_eq!(resolve_tokens(&after, None).is_ok(), ok);
        for cut in [0, tokens / 2, tokens - 2] {
            let result = check_changed_aliases(&chain(Some(cut)), &after, MAX_ALIAS_STEPS);
            assert_eq!(result.is_ok(), ok, "cut at {cut}: {result:?}");
        }
    }
}

#[test]
fn stops_at_the_step_limit_and_says_so() {
    let source = |head: &str| {
        let text = format!(
            "design \"D\" version=1 {{ tokens P {{ color a = {head} color b = $c color c = $d color d = #ffffff }} }}"
        );
        parse_source(&text, None, ParseMode::LosslessImport)
            .expect("source parses")
            .document
    };
    let (before, after) = (source("#000000"), source("$b"));
    assert_eq!(check_changed_aliases(&before, &after, 3), Ok(()));
    let reason = check_changed_aliases(&before, &after, 2).expect_err("limit");
    assert!(
        reason.contains("not verified") && reason.contains("2 steps"),
        "{reason}"
    );
}
