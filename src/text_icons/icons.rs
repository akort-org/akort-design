use crate::traits::IconResolver;

const LUCIDE_ICONS: &[(&str, &str)] = &[
    ("activity", include_str!("../../assets/icons/activity.svg")),
    ("archive", include_str!("../../assets/icons/archive.svg")),
    (
        "arrow-down",
        include_str!("../../assets/icons/arrow-down.svg"),
    ),
    (
        "arrow-left",
        include_str!("../../assets/icons/arrow-left.svg"),
    ),
    (
        "arrow-left-right",
        include_str!("../../assets/icons/arrow-left-right.svg"),
    ),
    (
        "arrow-right",
        include_str!("../../assets/icons/arrow-right.svg"),
    ),
    ("arrow-up", include_str!("../../assets/icons/arrow-up.svg")),
    (
        "arrow-up-right",
        include_str!("../../assets/icons/arrow-up-right.svg"),
    ),
    ("ban", include_str!("../../assets/icons/ban.svg")),
    (
        "battery-full",
        include_str!("../../assets/icons/battery-full.svg"),
    ),
    ("bell", include_str!("../../assets/icons/bell.svg")),
    ("blocks", include_str!("../../assets/icons/blocks.svg")),
    ("box", include_str!("../../assets/icons/box.svg")),
    (
        "brain-circuit",
        include_str!("../../assets/icons/brain-circuit.svg"),
    ),
    ("check", include_str!("../../assets/icons/check.svg")),
    (
        "chevron-down",
        include_str!("../../assets/icons/chevron-down.svg"),
    ),
    (
        "chevron-left",
        include_str!("../../assets/icons/chevron-left.svg"),
    ),
    (
        "chevron-right",
        include_str!("../../assets/icons/chevron-right.svg"),
    ),
    ("circle", include_str!("../../assets/icons/circle.svg")),
    (
        "circle-check",
        include_str!("../../assets/icons/circle-check.svg"),
    ),
    (
        "circle-dot",
        include_str!("../../assets/icons/circle-dot.svg"),
    ),
    ("circle-x", include_str!("../../assets/icons/circle-x.svg")),
    (
        "clipboard-check",
        include_str!("../../assets/icons/clipboard-check.svg"),
    ),
    ("code-xml", include_str!("../../assets/icons/code-xml.svg")),
    (
        "corner-down-left",
        include_str!("../../assets/icons/corner-down-left.svg"),
    ),
    ("cpu", include_str!("../../assets/icons/cpu.svg")),
    (
        "diamond-plus",
        include_str!("../../assets/icons/diamond-plus.svg"),
    ),
    (
        "drafting-compass",
        include_str!("../../assets/icons/drafting-compass.svg"),
    ),
    ("ellipsis", include_str!("../../assets/icons/ellipsis.svg")),
    (
        "external-link",
        include_str!("../../assets/icons/external-link.svg"),
    ),
    (
        "file-code",
        include_str!("../../assets/icons/file-code.svg"),
    ),
    (
        "file-diff",
        include_str!("../../assets/icons/file-diff.svg"),
    ),
    (
        "file-json",
        include_str!("../../assets/icons/file-json.svg"),
    ),
    (
        "file-plus",
        include_str!("../../assets/icons/file-plus.svg"),
    ),
    (
        "file-text",
        include_str!("../../assets/icons/file-text.svg"),
    ),
    ("film", include_str!("../../assets/icons/film.svg")),
    ("flag", include_str!("../../assets/icons/flag.svg")),
    (
        "flask-conical",
        include_str!("../../assets/icons/flask-conical.svg"),
    ),
    ("focus", include_str!("../../assets/icons/focus.svg")),
    ("folder", include_str!("../../assets/icons/folder.svg")),
    (
        "folder-git-2",
        include_str!("../../assets/icons/folder-git-2.svg"),
    ),
    (
        "git-branch",
        include_str!("../../assets/icons/git-branch.svg"),
    ),
    (
        "git-compare",
        include_str!("../../assets/icons/git-compare.svg"),
    ),
    ("git-fork", include_str!("../../assets/icons/git-fork.svg")),
    (
        "git-merge",
        include_str!("../../assets/icons/git-merge.svg"),
    ),
    (
        "git-pull-request",
        include_str!("../../assets/icons/git-pull-request.svg"),
    ),
    ("grid-2x2", include_str!("../../assets/icons/grid-2x2.svg")),
    (
        "grip-vertical",
        include_str!("../../assets/icons/grip-vertical.svg"),
    ),
    ("inbox", include_str!("../../assets/icons/inbox.svg")),
    ("info", include_str!("../../assets/icons/info.svg")),
    ("keyboard", include_str!("../../assets/icons/keyboard.svg")),
    ("layers", include_str!("../../assets/icons/layers.svg")),
    ("link", include_str!("../../assets/icons/link.svg")),
    (
        "list-checks",
        include_str!("../../assets/icons/list-checks.svg"),
    ),
    (
        "list-filter",
        include_str!("../../assets/icons/list-filter.svg"),
    ),
    (
        "list-ordered",
        include_str!("../../assets/icons/list-ordered.svg"),
    ),
    (
        "list-plus",
        include_str!("../../assets/icons/list-plus.svg"),
    ),
    ("loader", include_str!("../../assets/icons/loader.svg")),
    (
        "lock-open",
        include_str!("../../assets/icons/lock-open.svg"),
    ),
    ("logs", include_str!("../../assets/icons/logs.svg")),
    (
        "maximize-2",
        include_str!("../../assets/icons/maximize-2.svg"),
    ),
    (
        "message-square",
        include_str!("../../assets/icons/message-square.svg"),
    ),
    (
        "messages-square",
        include_str!("../../assets/icons/messages-square.svg"),
    ),
    ("minus", include_str!("../../assets/icons/minus.svg")),
    ("monitor", include_str!("../../assets/icons/monitor.svg")),
    (
        "monitor-dot",
        include_str!("../../assets/icons/monitor-dot.svg"),
    ),
    ("moon", include_str!("../../assets/icons/moon.svg")),
    ("network", include_str!("../../assets/icons/network.svg")),
    ("orbit", include_str!("../../assets/icons/orbit.svg")),
    (
        "panel-left",
        include_str!("../../assets/icons/panel-left.svg"),
    ),
    (
        "panel-right-open",
        include_str!("../../assets/icons/panel-right-open.svg"),
    ),
    (
        "paperclip",
        include_str!("../../assets/icons/paperclip.svg"),
    ),
    ("pause", include_str!("../../assets/icons/pause.svg")),
    ("pencil", include_str!("../../assets/icons/pencil.svg")),
    ("pin", include_str!("../../assets/icons/pin.svg")),
    ("play", include_str!("../../assets/icons/play.svg")),
    ("plus", include_str!("../../assets/icons/plus.svg")),
    ("power", include_str!("../../assets/icons/power.svg")),
    ("qr-code", include_str!("../../assets/icons/qr-code.svg")),
    ("quote", include_str!("../../assets/icons/quote.svg")),
    ("radar", include_str!("../../assets/icons/radar.svg")),
    (
        "rotate-ccw",
        include_str!("../../assets/icons/rotate-ccw.svg"),
    ),
    (
        "rotate-cw",
        include_str!("../../assets/icons/rotate-cw.svg"),
    ),
    ("scan", include_str!("../../assets/icons/scan.svg")),
    ("scan-eye", include_str!("../../assets/icons/scan-eye.svg")),
    ("search", include_str!("../../assets/icons/search.svg")),
    ("settings", include_str!("../../assets/icons/settings.svg")),
    ("shapes", include_str!("../../assets/icons/shapes.svg")),
    (
        "shield-check",
        include_str!("../../assets/icons/shield-check.svg"),
    ),
    ("shuffle", include_str!("../../assets/icons/shuffle.svg")),
    ("signal", include_str!("../../assets/icons/signal.svg")),
    (
        "sliders-horizontal",
        include_str!("../../assets/icons/sliders-horizontal.svg"),
    ),
    ("square", include_str!("../../assets/icons/square.svg")),
    (
        "square-check",
        include_str!("../../assets/icons/square-check.svg"),
    ),
    (
        "table-properties",
        include_str!("../../assets/icons/table-properties.svg"),
    ),
    (
        "telescope",
        include_str!("../../assets/icons/telescope.svg"),
    ),
    ("trash", include_str!("../../assets/icons/trash.svg")),
    ("triangle", include_str!("../../assets/icons/triangle.svg")),
    ("unplug", include_str!("../../assets/icons/unplug.svg")),
    (
        "user-round",
        include_str!("../../assets/icons/user-round.svg"),
    ),
    ("wifi", include_str!("../../assets/icons/wifi.svg")),
    ("workflow", include_str!("../../assets/icons/workflow.svg")),
    ("wrench", include_str!("../../assets/icons/wrench.svg")),
    ("x", include_str!("../../assets/icons/x.svg")),
    ("zap", include_str!("../../assets/icons/zap.svg")),
];

const MAX_DIAGNOSTIC_SUGGESTIONS: usize = 3;
const MIN_CONTAINED_CHARS: usize = 3;

#[derive(Debug, Default, Clone, Copy)]
pub struct LucideIconResolver;

impl LucideIconResolver {
    pub fn new() -> Self {
        Self
    }

    pub fn suggest(&self, unknown: &str, limit: usize) -> Vec<&'static str> {
        suggest_icon_names(unknown, limit)
    }
}

impl IconResolver for LucideIconResolver {
    fn resolve_svg(&self, name: &str) -> Option<&'static str> {
        let idx = LUCIDE_ICONS
            .binary_search_by_key(&name, |(entry_name, _)| *entry_name)
            .ok()?;
        LUCIDE_ICONS.get(idx).map(|(_, svg)| *svg)
    }

    fn list_icons(&self) -> Vec<&'static str> {
        LUCIDE_ICONS.iter().map(|(name, _)| *name).collect()
    }
}

pub fn tint_svg_current_color(svg: &str, color_hex: &str) -> String {
    svg.replace("currentColor", color_hex)
}

pub fn suggest_icon_names(unknown: &str, limit: usize) -> Vec<&'static str> {
    let query = normalize_query(unknown);
    if query.is_empty() {
        return Vec::new();
    }
    let names = LUCIDE_ICONS.iter().map(|(name, _)| *name);
    rank_icon_names(&query, names, limit)
}

/// The `UnknownIconName` message; it only suggests icons that `icons` itself lists.
pub(crate) fn unknown_icon_message(name: &str, icons: &dyn IconResolver) -> String {
    let close = close_names(name, icons.list_icons(), MAX_DIAGNOSTIC_SUGGESTIONS);
    let hint = if close.is_empty() {
        ".".to_owned()
    } else {
        format!("; did you mean: `{}`?", close.join("`, `"))
    };
    format!("unknown icon `{name}`{hint} Run `akort-design icons` to list all bundled icons.")
}

fn normalize_query(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

/// Those of `names` that `unknown` may be a misspelling of, the closest first.
pub(crate) fn close_names<'n>(unknown: &str, names: Vec<&'n str>, limit: usize) -> Vec<&'n str> {
    let query = normalize_query(unknown);
    let close = names.into_iter().filter(|name| is_close(&query, name));
    rank_icon_names(&query, close, limit)
}

/// Close means that one name contains the other, or that at most a third of the characters differ.
fn is_close(query: &str, name: &str) -> bool {
    let name = &normalize_query(name);
    let (query_len, name_len) = (query.chars().count(), name.chars().count());
    let contained = query_len.min(name_len) >= MIN_CONTAINED_CHARS
        && (name.contains(query) || query.contains(name));
    let allowed = query_len.max(name_len) / 3;
    contained
        || query == name
        || (query_len.abs_diff(name_len) <= allowed && levenshtein(query, name) <= allowed)
}

fn rank_icon_names<'n>(
    query: &str,
    names: impl Iterator<Item = &'n str>,
    limit: usize,
) -> Vec<&'n str> {
    let mut ranked: Vec<(u8, usize, &'n str)> = names
        .map(|name| {
            let lower = normalize_query(name);
            let tier = if lower == query {
                0
            } else if lower.starts_with(query) {
                1
            } else if lower.contains(query) {
                2
            } else {
                3
            };
            (tier, levenshtein(query, &lower), name)
        })
        .collect();
    ranked.sort_unstable();
    ranked.truncate(limit);
    ranked.into_iter().map(|(_, _, name)| name).collect()
}

fn levenshtein(a: &str, b: &str) -> usize {
    let b_chars: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
    let mut curr = vec![0usize; b_chars.len() + 1];

    for (i, a_ch) in a.chars().enumerate() {
        curr[0] = i + 1;
        for (j, &b_ch) in b_chars.iter().enumerate() {
            let cost = usize::from(a_ch != b_ch);
            curr[j + 1] = (curr[j] + 1).min(prev[j + 1] + 1).min(prev[j] + cost);
        }
        core::mem::swap(&mut prev, &mut curr);
    }

    prev[b_chars.len()]
}

#[cfg(test)]
mod tests {
    use super::{LucideIconResolver, close_names, unknown_icon_message};
    use crate::traits::IconResolver;

    const LIST_HINT: &str = "Run `akort-design icons` to list all bundled icons.";

    struct OnlyBell;

    impl IconResolver for OnlyBell {
        fn resolve_svg(&self, _name: &str) -> Option<&'static str> {
            None
        }

        fn list_icons(&self) -> Vec<&'static str> {
            vec!["bell"]
        }
    }

    fn close(unknown: &str) -> Vec<&'static str> {
        close_names(unknown, LucideIconResolver.list_icons(), 3)
    }

    #[test]
    fn typos_case_and_containment_are_close() {
        for unknown in ["serch", "saerch", "Search", " search ", "search-icon"] {
            assert_eq!(close(unknown).first(), Some(&"search"), "{unknown}");
        }
        let chevrons = close("chevron");
        assert_eq!(chevrons.len(), 3);
        assert!(chevrons.iter().all(|name| name.starts_with("chevron-")));
    }

    #[test]
    fn nonsense_and_tiny_names_are_not_close() {
        for unknown in ["", "  ", "q", "xq", "qqqqqqqq", "does-not-exist"] {
            assert_eq!(close(unknown), Vec::<&str>::new(), "{unknown}");
        }
    }

    #[test]
    fn capitals_in_listed_names_do_not_hide_them() {
        let listed = vec!["Home", "Bell"];
        assert_eq!(close_names("Hom", listed.clone(), 3), ["Home"]);
        assert_eq!(close_names("home", listed, 3), ["Home"]);
    }

    #[test]
    fn message_suggests_only_icons_of_the_resolver_in_use() {
        assert_eq!(
            unknown_icon_message("serch", &LucideIconResolver),
            format!("unknown icon `serch`; did you mean: `search`? {LIST_HINT}")
        );
        assert_eq!(
            unknown_icon_message("bel", &OnlyBell),
            format!("unknown icon `bel`; did you mean: `bell`? {LIST_HINT}")
        );
        assert_eq!(
            unknown_icon_message("serch", &OnlyBell),
            format!("unknown icon `serch`. {LIST_HINT}")
        );
    }
}
