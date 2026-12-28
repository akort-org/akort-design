use akort_design::error::DesignResult;
use akort_design::text_icons::{LucideIconResolver, suggest_icon_names};
use akort_design::traits::IconResolver;
use serde::Serialize;

use crate::args::{ParsedCmd, print_json};

const MAX_SUGGESTIONS: usize = 5;

#[derive(Serialize)]
struct IconsOutput<'a> {
    query: Option<&'a str>,
    count: usize,
    icons: Vec<&'static str>,
    suggestions: Vec<&'static str>,
}

pub(crate) fn run_icons(cmd: &ParsedCmd) -> DesignResult<u8> {
    let query = Some(cmd.pos(0).trim()).filter(|query| !query.is_empty());
    let mut icons = LucideIconResolver::new().list_icons();
    if let Some(query) = query {
        let needle = query.to_ascii_lowercase();
        icons.retain(|name| name.contains(&needle));
    }
    let suggestions = match query {
        Some(query) if icons.is_empty() => suggest_icon_names(query, MAX_SUGGESTIONS),
        _ => Vec::new(),
    };

    if cmd.json {
        print_json(&IconsOutput {
            query,
            count: icons.len(),
            icons,
            suggestions,
        })?;
    } else if let Some(query) = query.filter(|_| icons.is_empty()) {
        let closest = suggestions.join(", ");
        eprintln!("note: no bundled icon matches `{query}`; closest names: {closest}");
    } else {
        println!("{}", icons.join("\n"));
    }
    Ok(0)
}
