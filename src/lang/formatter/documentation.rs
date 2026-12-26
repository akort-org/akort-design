use std::fmt::Write as _;

use crate::ir::{CODE_PLATFORMS, Documentation, VARIABLE_SCOPES, VariableUsage};

use super::escape_str;

pub(super) fn format_documentation(out: &mut String, own: Option<&Documentation>) {
    let Some(own) = own else {
        return;
    };
    for (key, words) in [("description", &own.text), ("description-html", &own.html)] {
        if let Some(words) = words {
            let _ = write!(out, " {key}=\"{}\"", escape_str(words));
        }
    }
    match own.links.as_deref() {
        None => {}
        Some([only]) => {
            let _ = write!(out, " docs=\"{}\"", escape_str(only));
        }
        Some(links) => {
            let links = links.iter().map(|link| format!("\"{}\"", escape_str(link)));
            let _ = write!(out, " docs=[{}]", links.collect::<Vec<_>>().join(", "));
        }
    }
}

pub(super) fn format_usage(out: &mut String, own: Option<&VariableUsage>) {
    let Some(own) = own else {
        return;
    };
    if let Some(scopes) = &own.scopes {
        let words = scopes.iter().map(|name| {
            let known = VARIABLE_SCOPES.iter().find(|(_, own)| own == name);
            // A name from a newer file has no word and stays as the file has it.
            known.map_or_else(
                || format!("\"{}\"", escape_str(name)),
                |(word, _)| (*word).to_owned(),
            )
        });
        let words: Vec<String> = words.collect();
        let _ = write!(out, " scopes=[{}]", words.join(", "));
    }
    for (key, platform) in CODE_PLATFORMS {
        if let Some(name) = own.code.get(platform) {
            let _ = write!(out, " {key}=\"{}\"", escape_str(name));
        }
    }
}
