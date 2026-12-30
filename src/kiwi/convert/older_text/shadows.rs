//! The variables of shadows, which a text below level 14 states only as their colours.

use crate::ir::{CapabilityDiagnostic, ColorRgba, DiagnosticList, Effect, authored_ref};
use crate::variables::resolve::{normalize_token_key, shadow_color_mut};

use super::super::shadow_tokens::shadow_color;

/// All that an effect says but for its variable.
fn look(effect: &Effect) -> Effect {
    let mut look = Effect {
        color_token: None,
        ..effect.clone()
    };
    look.normalize();
    look
}

fn without_color(mut look: Effect) -> Effect {
    if let Some(color) = shadow_color_mut(&mut look.kind) {
        *color = ColorRgba::default();
    }
    look
}

/// Whether the effects that both lists have are in one order.
fn is_in_order(own: &[Effect], stored: &[Effect]) -> bool {
    let own_kept = own.iter().filter(|look| stored.contains(look));
    own_kept.eq(stored.iter().filter(|look| own.contains(look)))
}

/// The stored effect of each of `own`, where only one can be meant.
fn pairs(own: &[Effect], stored: &[Effect]) -> Vec<Option<usize>> {
    let looks: Vec<Effect> = own.iter().map(look).collect();
    let stored_looks: Vec<Effect> = stored.iter().map(look).collect();
    if looks == stored_looks {
        return (0..own.len()).map(Some).collect();
    }
    let mut pairs = vec![None; own.len()];
    let mut is_free = vec![true; stored.len()];
    // A variable that was written by hand since then names its stored effect.
    for (at, effect) in own.iter().enumerate() {
        let Some(token) = effect.color_token.as_deref().map(normalize_token_key) else {
            continue;
        };
        let shape = without_color(looks[at].clone());
        pairs[at] = (0..stored.len()).find(|&of| {
            let stored_token = stored[of].color_token.as_deref().map(normalize_token_key);
            is_free[of]
                && stored_token.as_ref() == Some(&token)
                && without_color(stored_looks[of].clone()) == shape
        });
        if let Some(of) = pairs[at] {
            is_free[of] = false;
        }
    }
    let in_order = is_in_order(&looks, &stored_looks);
    for first in 0..own.len() {
        let is_same = |at: &usize| looks[*at] == looks[first];
        if pairs[first].is_some() || (0..first).any(|at| is_same(&at)) {
            continue;
        }
        let mut open: Vec<usize> = (first..own.len())
            .filter(|at| own[*at].color_token.is_none() && is_same(at))
            .collect();
        let mut free: Vec<usize> = (0..stored.len())
            .filter(|of| is_free[*of] && stored_looks[*of] == looks[first])
            .collect();
        let is_one_token = free
            .windows(2)
            .all(|two| stored[two[0]].color_token == stored[two[1]].color_token);
        if is_one_token {
            open.retain(|at| {
                let Some(same) = free.iter().position(|of| of == at) else {
                    return true;
                };
                pairs[*at] = Some(free.remove(same));
                false
            });
        } else if !in_order || open.len() != free.len() {
            continue;
        }
        for (at, of) in open.into_iter().zip(free) {
            pairs[at] = Some(of);
        }
    }
    pairs
}

/// Gives the shadows of an older text the variables that the stored ones have, and says which got none.
pub(super) fn complete(
    own: &mut [Effect],
    stored: &[Effect],
    place: (Option<&str>, &str),
    diagnostics: &mut DiagnosticList,
) {
    if stored.iter().all(|effect| effect.color_token.is_none()) {
        return;
    }
    let pairs = pairs(own, stored);
    let lost: Vec<&Effect> = (0..stored.len())
        .filter(|of| stored[*of].color_token.is_some() && !pairs.contains(&Some(*of)))
        .map(|of| &stored[of])
        .collect();
    for (own, pair) in own.iter_mut().zip(pairs) {
        if own.color_token.is_some() {
            continue;
        }
        if let Some(of) = pair {
            own.color_token.clone_from(&stored[of].color_token);
            continue;
        }
        let Some(color) = shadow_color(&own.kind) else {
            continue;
        };
        let mut names: Vec<String> = lost
            .iter()
            .filter(|stored| shadow_color(&stored.kind) == Some(color))
            .filter_map(|stored| stored.color_token.as_deref())
            .map(|token| format!("`{}`", authored_ref(token)))
            .collect();
        names.sort();
        names.dedup();
        if names.is_empty() {
            continue;
        }
        let (node, name) = place;
        diagnostics.push(CapabilityDiagnostic {
            code: "ShadowTokenNotRecovered".to_owned(),
            node_id: node.map(str::to_owned),
            message: format!(
                "a shadow of {name} keeps its plain color: the text is older than variables on shadows, and after an edit it does not say whether the color is still that of {}; write the variable as the `color` to bind it",
                names.join(" or ")
            ),
        });
    }
}
