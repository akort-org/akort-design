use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::PathBuf;
use std::str::FromStr;

use akort_design::engine::DesignEngineConfig;
use akort_design::error::{DesignError, DesignResult, ErrorCode};
use akort_design::ir::{
    BlurKernel, BlurLook, EmojiSource, FigmaRounding, RenderBackend, ThemeOverlay, ViewportSpec,
};
use akort_design::limits::DesignLimits;
use akort_design::parity::parse_size_spec;
use akort_design::raster::PngCompression;
use akort_design::variables::parse_token_override_value;
use serde::Serialize;

#[derive(Debug, Clone, Default)]
pub struct ThemeFlags {
    pub modes: Vec<String>,
    pub theme: Option<String>,
    pub sets: Vec<String>,
    pub viewport: Option<String>,
    pub all_modes: bool,
    pub all_viewports: bool,
    pub max_matrix: Option<usize>,
}

impl ThemeFlags {
    pub fn is_matrix(&self) -> bool {
        self.all_modes || self.all_viewports
    }

    pub fn has_overrides(&self) -> bool {
        !self.modes.is_empty()
            || self.theme.is_some()
            || !self.sets.is_empty()
            || self.viewport.is_some()
    }

    pub fn to_overlay(&self) -> DesignResult<Option<ThemeOverlay>> {
        if self.modes.is_empty() && self.theme.is_none() && self.sets.is_empty() {
            return Ok(None);
        }
        let mut active_modes = BTreeMap::new();
        for raw in &self.modes {
            for seg in raw.split(',') {
                let entry = seg.trim();
                if entry.is_empty() {
                    return Err(invalid_param(format!("invalid --mode `{raw}`")));
                }
                if let Some((col, val)) = entry.split_once('=') {
                    let (col, val) = (col.trim(), val.trim());
                    if col.is_empty() || val.is_empty() || val.contains('=') {
                        return Err(invalid_param(format!("invalid --mode `{entry}`")));
                    }
                    active_modes.insert(col.to_owned(), val.to_owned());
                } else {
                    active_modes.insert("Theme".to_owned(), entry.to_owned());
                }
            }
        }
        let mut token_overrides = BTreeMap::new();
        for raw in &self.sets {
            let Some((k, v)) = raw.split_once('=') else {
                return Err(invalid_param(format!("invalid --set `{raw}`")));
            };
            let k = k.trim();
            if k.is_empty() {
                return Err(invalid_param(format!("invalid --set `{raw}`: empty key")));
            }
            token_overrides.insert(k.to_owned(), parse_token_override_value(v.trim(), None)?);
        }
        let theme_file = self
            .theme
            .as_deref()
            .map(|r| {
                let t = r.trim();
                if t.is_empty() {
                    Err(invalid_param("--theme path must not be empty"))
                } else {
                    Ok(t.to_owned())
                }
            })
            .transpose()?;
        let mut ov = ThemeOverlay {
            active_modes,
            token_overrides,
            theme_file,
        };
        ov.normalize();
        Ok(Some(ov))
    }

    pub fn to_viewport(&self) -> DesignResult<Option<ViewportSpec>> {
        self.viewport
            .as_deref()
            .map(|raw| {
                parse_size_spec(&raw.trim().to_ascii_lowercase(), 1.0)
                    .map_err(|e| invalid_param(e.to_string()))
            })
            .transpose()
    }
}

#[derive(Debug, Clone)]
pub enum CliAction {
    Help(Option<String>),
    Version,
    Run(Box<ParsedCmd>),
}

#[derive(Debug, Clone)]
pub struct ParsedCmd {
    pub name: &'static str,
    pub root: Option<String>,
    pub json: bool,
    pub large_file: bool,
    pub pos: Vec<String>,
    pub vals: BTreeMap<String, Vec<String>>,
    pub bools: BTreeSet<String>,
    pub theme: ThemeFlags,
}

impl ParsedCmd {
    pub fn engine_config(&self) -> DesignResult<DesignEngineConfig> {
        let mut cfg = DesignEngineConfig::default();
        if self.large_file {
            cfg.limits = DesignLimits::large_file();
        }
        cfg.font_dirs = self.font_dirs();
        if let Some(emoji) = self.opt_emoji()? {
            cfg.emoji = emoji;
        }
        Ok(cfg)
    }

    pub fn font_dirs(&self) -> Vec<PathBuf> {
        self.list("--font-dir")
            .into_iter()
            .map(PathBuf::from)
            .collect()
    }

    pub fn opt_emoji(&self) -> DesignResult<Option<EmojiSource>> {
        self.opt("--emoji")
            .map(str::parse::<EmojiSource>)
            .transpose()
    }

    pub fn pos(&self, idx: usize) -> &str {
        self.pos.get(idx).map_or("", String::as_str)
    }

    pub fn has(&self, key: &str) -> bool {
        self.bools.contains(key)
    }

    pub fn opt(&self, key: &str) -> Option<&str> {
        self.vals
            .get(key)
            .and_then(|v| v.last())
            .map(String::as_str)
    }

    pub fn list(&self, key: &str) -> Vec<String> {
        self.vals.get(key).cloned().unwrap_or_default()
    }

    pub fn opt_num<T: FromStr>(&self, key: &str) -> DesignResult<Option<T>> {
        self.opt(key)
            .map(|r| {
                r.parse::<T>()
                    .map_err(|_| invalid_param(format!("invalid `{key}`: `{r}`")))
            })
            .transpose()
    }

    pub fn opt_f32(&self, key: &str) -> DesignResult<Option<f32>> {
        let v: Option<f32> = self.opt_num(key)?;
        if v.is_some_and(|n| !n.is_finite()) {
            return Err(invalid_param(format!("non-finite `{key}`")));
        }
        Ok(v)
    }

    pub fn opt_f64(&self, key: &str) -> DesignResult<Option<f64>> {
        let v: Option<f64> = self.opt_num(key)?;
        if v.is_some_and(|n| !n.is_finite()) {
            return Err(invalid_param(format!("non-finite `{key}`")));
        }
        Ok(v)
    }

    pub fn opt_bool(&self, key: &str) -> DesignResult<Option<bool>> {
        self.opt(key)
            .map(|r| match r.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" => Ok(true),
                "false" | "0" | "no" => Ok(false),
                _ => Err(invalid_param(format!("invalid boolean `{key}`: `{r}`"))),
            })
            .transpose()
    }

    pub fn opt_backend(&self) -> DesignResult<Option<RenderBackend>> {
        self.opt("--backend")
            .map(str::parse::<RenderBackend>)
            .transpose()
    }

    /// The look that `--blur-kernel` and `--dither` ask for; `None` without either.
    pub fn opt_look(&self) -> DesignResult<Option<BlurLook>> {
        let kernel = self.opt("--blur-kernel");
        let kernel = kernel.map(str::parse::<BlurKernel>).transpose()?;
        let dither = match self.opt("--dither").map(str::trim) {
            None => None,
            Some(value) if value.eq_ignore_ascii_case("on") => Some(true),
            Some(value) if value.eq_ignore_ascii_case("off") => Some(false),
            Some(value) => {
                return Err(invalid_param(format!(
                    "invalid dither `{value}`: expected `on` or `off`"
                )));
            }
        };
        Ok((kernel.is_some() || dither.is_some()).then(|| BlurLook {
            kernel: kernel.unwrap_or_default(),
            dither: dither.unwrap_or(BlurLook::DEFAULT.dither),
        }))
    }

    pub fn opt_png_compression(&self) -> DesignResult<Option<PngCompression>> {
        self.opt("--png-compression")
            .map(str::parse::<PngCompression>)
            .transpose()
    }

    pub fn opt_rounding(&self) -> DesignResult<Option<FigmaRounding>> {
        self.opt("--rounding")
            .map(str::parse::<FigmaRounding>)
            .transpose()
    }
}

// Tuple fields: (name, aliases, allow_theme, min_pos, max_pos, pos_hint, val_flags, bool_flags).
type SpecRow = (
    &'static str,
    &'static str,
    bool,
    usize,
    usize,
    &'static str,
    &'static str,
    &'static str,
);

const SPECS: &[SpecRow] = &[
    (
        "check",
        "",
        false,
        1,
        1,
        "<file>",
        "--font-dir --trace-out",
        "--lossless --profile",
    ),
    (
        "build",
        "compile",
        true,
        1,
        1,
        "<file>",
        "-o=--out --out --font-dir --trace-out",
        "--profile",
    ),
    (
        "import",
        "",
        false,
        1,
        1,
        "<file.fig>",
        "-o=--out --out",
        "--split",
    ),
    ("sync-back", "", false, 1, 1, "<file.fig>", "", ""),
    (
        "extract",
        "",
        false,
        1,
        1,
        "<node-id>",
        "--to -o=--to --out=--to --name",
        "",
    ),
    (
        "tokens",
        "",
        true,
        1,
        1,
        "<file>",
        "-f=--format --format -o=--out --out",
        "",
    ),
    ("fmt", "", false, 1, 1, "<file>", "", "--check --assign-ids"),
    (
        "lint",
        "",
        true,
        1,
        1,
        "<file>",
        "--preset --font-dir",
        "--fix --all",
    ),
    (
        "render",
        "export",
        true,
        1,
        1,
        "<file>",
        "--node -f=--format --format -s=--scale --scale --max-edge --backend --rounding --blur-kernel --dither --png-compression --font-dir --emoji -o=--out --out --trace-out",
        "--direct --no-cache --profile",
    ),
    (
        "inspect-at",
        "",
        true,
        1,
        1,
        "<file>",
        "--x --y --node --depth --pad -s=--scale --scale --max-edge --backend --rounding --blur-kernel --dither --png-compression --font-dir --emoji -o=--out --out --trace-out",
        "--no-cache --profile",
    ),
    (
        "diff",
        "",
        true,
        2,
        2,
        "<base> <head>",
        "--node --threshold --ignore-aa -f=--format --format --backend --blur-kernel --dither --font-dir --emoji",
        "--visual --no-ignore-aa",
    ),
    (
        "watch",
        "",
        true,
        1,
        1,
        "<file>",
        "--interval-ms --max-ticks --font-dir",
        "--once",
    ),
    ("icons", "", false, 0, 1, "[query]", "", ""),
    (
        "docs",
        "",
        false,
        0,
        usize::MAX,
        "[topic]...",
        "--search",
        "",
    ),
    ("mcp", "", false, 0, 0, "", "--font-dir --emoji", ""),
    (
        "parity",
        "",
        false,
        0,
        1,
        "[manifest]",
        "--manifest --engine --target --scale --max-diff-pct --threshold --color-threshold=--threshold --min-ssim --ignore-aa --openpencil-bin --font-dir --font-policy --timeout-secs --backend --rounding --blur-kernel --dither --emoji",
        "--fail-fast --keep-going --no-ignore-aa",
    ),
    ("vcs textconv", "", false, 1, 1, "<path>", "", ""),
    (
        "vcs merge",
        "",
        false,
        3,
        3,
        "<base> <ours> <theirs>",
        "--path -o=--out --out",
        "",
    ),
    ("vcs recover", "", false, 0, 0, "", "", ""),
    ("vcs install-git-drivers", "", false, 0, 0, "", "--bin", ""),
];

struct Cursor {
    items: Vec<String>,
    pos: usize,
    pending: Option<String>,
}

impl Cursor {
    fn new(raw: impl IntoIterator<Item = String>) -> Self {
        Self {
            items: raw.into_iter().collect(),
            pos: 0,
            pending: None,
        }
    }

    fn next_raw(&mut self) -> Option<String> {
        if let Some(v) = self.pending.take() {
            return Some(v);
        }
        let item = self.items.get(self.pos)?.clone();
        self.pos += 1;
        Some(item)
    }

    fn next_tok(&mut self) -> Option<String> {
        let tok = self.next_raw()?;
        if tok.starts_with("--")
            && let Some((flag, val)) = tok.split_once('=')
        {
            self.pending = Some(val.to_owned());
            return Some(flag.to_owned());
        }
        Some(tok)
    }

    fn val(&mut self, flag: &str) -> DesignResult<String> {
        self.next_raw()
            .ok_or_else(|| invalid_param(format!("flag `{flag}` requires a value")))
    }
}

pub fn invalid_param(msg: impl Into<String>) -> DesignError {
    DesignError::InvalidParams(msg.into())
}

fn take_global(
    flag: &str,
    cur: &mut Cursor,
    root: &mut Option<String>,
    json: &mut bool,
    large_file: &mut bool,
) -> DesignResult<bool> {
    match flag {
        "--root" => {
            *root = Some(cur.val("--root")?);
            Ok(true)
        }
        "--json" => {
            *json = true;
            Ok(true)
        }
        "--large-file" => {
            *large_file = true;
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn match_val_flag<'a>(spec_str: &'a str, flag: &str) -> Option<&'a str> {
    for entry in spec_str.split_whitespace() {
        if let Some((alias, canon)) = entry.split_once('=') {
            if alias == flag {
                return Some(canon);
            }
        } else if entry == flag {
            return Some(entry);
        }
    }
    None
}

pub fn parse_args_os(raw: impl IntoIterator<Item = OsString>) -> DesignResult<CliAction> {
    let mut utf8 = Vec::new();
    for arg in raw {
        let s = arg.into_string().map_err(|os| {
            invalid_param(format!("non-UTF-8 argument `{}`", os.to_string_lossy()))
        })?;
        utf8.push(s);
    }
    parse_args(utf8)
}

pub fn parse_args(raw: impl IntoIterator<Item = String>) -> DesignResult<CliAction> {
    let mut cur = Cursor::new(raw);
    let (mut root, mut json, mut large_file, mut cmd_name) = (None, false, false, None);

    while let Some(tok) = cur.next_tok() {
        if take_global(&tok, &mut cur, &mut root, &mut json, &mut large_file)? {
            continue;
        }
        match tok.as_str() {
            "-h" | "--help" => return Ok(CliAction::Help(None)),
            "-V" | "--version" => return Ok(CliAction::Version),
            "help" => return Ok(CliAction::Help(cur.next_raw())),
            s if s.starts_with('-') => return Err(invalid_param(format!("unknown flag `{s}`"))),
            "vcs" => {
                let sub = loop {
                    let Some(t) = cur.next_tok() else {
                        return Err(invalid_param(
                            "`vcs` requires: textconv, merge, recover, install-git-drivers",
                        ));
                    };
                    if take_global(&t, &mut cur, &mut root, &mut json, &mut large_file)? {
                        continue;
                    }
                    if matches!(t.as_str(), "-h" | "--help") {
                        return Ok(CliAction::Help(Some("vcs".to_owned())));
                    }
                    if t.starts_with('-') {
                        return Err(invalid_param(format!("unknown flag `{t}` for `vcs`")));
                    }
                    break t;
                };
                cmd_name = Some(format!("vcs {sub}"));
                break;
            }
            other => {
                cmd_name = Some(other.to_owned());
                break;
            }
        }
    }

    let Some(name) = cmd_name else {
        return Ok(CliAction::Help(None));
    };
    let Some(&(spec_name, _, allow_theme, min_pos, max_pos, pos_hint, val_flags, bool_flags)) =
        SPECS
            .iter()
            .find(|s| s.0 == name || s.1.split_whitespace().any(|alias| alias == name))
    else {
        return Err(invalid_param(format!(
            "unknown command `{name}` (run `akort-design --help`)"
        )));
    };

    let (mut pos, mut vals, mut bools, mut theme) = (
        Vec::new(),
        BTreeMap::<String, Vec<String>>::new(),
        BTreeSet::new(),
        ThemeFlags::default(),
    );

    while let Some(tok) = cur.next_tok() {
        if take_global(&tok, &mut cur, &mut root, &mut json, &mut large_file)? {
            continue;
        }
        if matches!(tok.as_str(), "-h" | "--help") {
            return Ok(CliAction::Help(Some(spec_name.to_owned())));
        }
        if allow_theme && take_theme_flag(&tok, &mut cur, &mut theme)? {
            continue;
        }
        if let Some(canon) = match_val_flag(val_flags, &tok) {
            vals.entry(canon.to_owned())
                .or_default()
                .push(cur.val(&tok)?);
            continue;
        }
        if bool_flags.split_whitespace().any(|b| b == tok) {
            bools.insert(tok);
            continue;
        }
        if tok.starts_with('-') {
            return Err(invalid_param(format!(
                "unknown flag `{tok}` for `{spec_name}`"
            )));
        }
        pos.push(tok);
    }

    if pos.len() < min_pos {
        return Err(invalid_param(format!("`{spec_name}` requires {pos_hint}")));
    }
    if pos.len() > max_pos {
        return Err(invalid_param(format!(
            "`{spec_name}` received unexpected argument `{}`",
            pos[max_pos]
        )));
    }

    let has_matrix_flag = theme.all_modes || theme.all_viewports || theme.max_matrix.is_some();
    if has_matrix_flag {
        let matrix_allowed = matches!(spec_name, "build" | "render")
            || (spec_name == "lint" && !bools.contains("--fix"));
        if !matrix_allowed {
            let context = if spec_name == "lint" {
                "lint --fix"
            } else {
                spec_name
            };
            return Err(invalid_param(format!(
                "matrix flags (--all-modes, --all-viewports, --matrix, --max-matrix) are not supported by `{context}`"
            )));
        }
    }
    if theme.viewport.is_some() {
        if spec_name == "tokens" {
            return Err(invalid_param(
                "`--viewport`/`--size` is not supported by `tokens`",
            ));
        }
        if spec_name == "diff" && !bools.contains("--visual") {
            return Err(invalid_param(
                "`--viewport`/`--size` on `diff` requires `--visual`",
            ));
        }
    }
    if spec_name == "diff" && !bools.contains("--visual") {
        if !theme.modes.is_empty() || theme.theme.is_some() || !theme.sets.is_empty() {
            return Err(invalid_param(
                "`--mode`, `--theme`, and `--set` on `diff` require `--visual`",
            ));
        }
        if vals.contains_key("--backend") {
            return Err(invalid_param("`--backend` on `diff` requires `--visual`"));
        }
        if vals.contains_key("--emoji") {
            return Err(invalid_param("`--emoji` on `diff` requires `--visual`"));
        }
    }

    Ok(CliAction::Run(Box::new(ParsedCmd {
        name: spec_name,
        root,
        json,
        large_file,
        pos,
        vals,
        bools,
        theme,
    })))
}

fn take_theme_flag(tok: &str, cur: &mut Cursor, theme: &mut ThemeFlags) -> DesignResult<bool> {
    match tok {
        "--mode" => theme.modes.push(cur.val("--mode")?),
        "--theme" => theme.theme = Some(cur.val("--theme")?),
        "--set" => theme.sets.push(cur.val("--set")?),
        "--viewport" | "--size" => theme.viewport = Some(cur.val(tok)?),
        "--all-modes" => theme.all_modes = true,
        "--all-viewports" => theme.all_viewports = true,
        "--matrix" => {
            theme.all_modes = true;
            theme.all_viewports = true;
        }
        "--max-matrix" => {
            let raw = cur.val("--max-matrix")?;
            let n = raw
                .parse::<usize>()
                .map_err(|_| invalid_param(format!("invalid --max-matrix `{raw}`")))?;
            theme.max_matrix = Some(n);
        }
        _ => return Ok(false),
    }
    Ok(true)
}

pub fn exit_code_for_error(err: &DesignError) -> u8 {
    match err {
        DesignError::Validation(_) | DesignError::Merge(_) => 1,
        DesignError::InvalidParams(_) => 2,
        DesignError::Parse(_) | DesignError::Link(_) | DesignError::Codec(_) => 3,
        DesignError::NotFound(_) | DesignError::PathOutsideRoot { .. } => 4,
        DesignError::LimitExceeded { .. } | DesignError::ResponseTooLarge { .. } => 5,
        DesignError::InterruptedTransactionPending { .. } | DesignError::ReadOnlyViolation(_) => 6,
        DesignError::UnsupportedFeature(_)
        | DesignError::UnsupportedPlatformJail
        | DesignError::UnsupportedFilesystemAtomics(_) => 7,
        DesignError::Layout(_) | DesignError::Render(_) => 8,
        DesignError::Io(_) | DesignError::Internal(_) => 9,
    }
}

pub fn print_json<T: Serialize>(value: &T) -> DesignResult<()> {
    let out = serde_json::to_string_pretty(value)
        .map_err(|err| DesignError::Internal(format!("failed to serialize JSON: {err}")))?;
    println!("{out}");
    Ok(())
}

#[derive(Serialize)]
pub struct CliErrorDetail {
    pub code: ErrorCode,
    pub message: String,
}

impl CliErrorDetail {
    pub fn new(err: &DesignError) -> Self {
        Self {
            code: err.code(),
            message: err.to_string(),
        }
    }
}

#[derive(Serialize)]
struct CliErrorOutput {
    error: CliErrorDetail,
}

pub fn print_error(err: &DesignError, json_mode: bool, is_mcp: bool) {
    if json_mode && !is_mcp {
        let payload = CliErrorOutput {
            error: CliErrorDetail::new(err),
        };
        if let Ok(s) = serde_json::to_string_pretty(&payload) {
            eprintln!("{s}");
            return;
        }
    }
    eprintln!("error[{:?}]: {err}", err.code());
}

pub fn usage_text(topic: Option<&str>) -> &'static str {
    match topic {
        Some("check") => {
            "Usage: akort-design check <file> [--font-dir DIR]... [--lossless] [--profile] [--trace-out PATH]\n\
Repeat --font-dir to load extra font directories ahead of OPENPENCIL_FONT_DIRS.\n\
--profile prints a timing waterfall to stderr (and adds `profile` under --json); --trace-out writes a Chrome trace JSON.\n"
        }
        Some("build") => {
            "Usage: akort-design build <file> [--font-dir DIR]... [--profile] [--trace-out PATH] [-o|--out PATH]\n\
Repeat --font-dir to load extra font directories ahead of OPENPENCIL_FONT_DIRS.\n\
--profile prints a timing waterfall to stderr (and adds `profile` under --json); --trace-out writes a Chrome trace JSON.\n"
        }
        Some("render") => {
            "Usage: akort-design render <file> [--node ID] [-f|--format png|svg] [-s|--scale N] [--max-edge PX] [--backend <auto|cpu|gpu>] [--rounding <export|plugin>] [--blur-kernel <tent|gaussian>] [--dither <on|off>] [--png-compression <fast|compact>] [--font-dir DIR]... [--emoji <auto|apple|noto|PATH>] [--direct] [--no-cache] [--profile] [--trace-out PATH] [-o|--out PATH]\n\
       akort-design render <file> --node ID --node ID... [-o|--out DIR] [options]\n\
--no-cache disables only the display-list cache; --direct also bypasses the compiled .fig cache.\n\
Repeat --node to render many nodes as PNG while loading the file and the GPU once. Several --node\n\
values are drawn in one session without the display-list cache. Each PNG is written to DIR/<ID>.png,\n\
with `_` for characters other than letters, digits, `.`, `-` and `_`.\n\
A node that fails does not stop the others; the exit code is 1 when any node failed.\n\
With --json, `nodes` lists one `result` or `error` per node, in the order given.\n\
Repeat --font-dir to search extra font directories ahead of OPENPENCIL_FONT_DIRS (PNG and SVG).\n\
--png-compression picks quick encoding (fast, the default) or smaller files (compact); the pixels are the same.\n\
--emoji picks the color emoji font for PNG: auto (Apple, Noto, others), apple, noto, or a font file path.\n\
Apple Color Emoji is proprietary and may not be redistributed; install or point to your own copy.\n\
--profile prints a timing waterfall to stderr (and adds `profile` under --json); --trace-out writes a Chrome trace JSON.\n"
        }
        Some("inspect-at") => {
            "Usage: akort-design inspect-at <file> --x <f32> --y <f32> [--node ID] [--depth N|all] [--pad PX] [-s|--scale S] [--max-edge PX] [--backend <auto|cpu|gpu>] [--rounding <export|plugin>] [--blur-kernel <tent|gaussian>] [--dither <on|off>] [--png-compression <fast|compact>] [--font-dir DIR]... [--emoji <auto|apple|noto|PATH>] [--mode M] [--theme FILE] [--set K=V] [--viewport WxH] [--no-cache] [--profile] [--trace-out PATH] [-o|--out DIR] [--json]\n\
Inspect what lies at (x, y), in units of the target from the upper-left corner of its picture.\n\
--x and --y are required. A hit is a node whose own draw command (or a text or icon box) covers\n\
at least one of the pixel's 16 fixed samples (2x2 texels x 4 pass samples) that every enclosing\n\
clip and mask also covers. Mask layers themselves are never hits; closed-form blurred rectangles\n\
and inlined children hit via their sharp outline. Hits are listed front to back.\n\
--depth defaults to 1; 0 or `all` shows every hit. --pad defaults to 24 px around the point.\n\
--no-cache disables only the display-list cache.\n\
--font-dir and --emoji pick fonts as they do for render.\n\
--out DIR creates DIR and writes context.png and element_<idx>.png (indexed from 0 in hit order)\n\
atomically. Without --out, nothing is written except the cache.\n\
With --json, prints the full report without picture bytes, plus `files: { context, elements }` when --out is given.\n\
--profile prints a timing waterfall to stderr (and adds `profile` under --json); --trace-out writes a Chrome trace JSON.\n"
        }
        Some("diff") => {
            "Usage: akort-design diff <base> <head> [--node ID] [--visual] [--backend <auto|cpu|gpu>] [--blur-kernel <tent|gaussian>] [--dither <on|off>] [--font-dir DIR]... [--emoji <auto|apple|noto|PATH>] [--threshold N] [--ignore-aa BOOL|--no-ignore-aa] [-f|--format json|markdown|ansi]\n"
        }
        Some("parity") => {
            "Usage: akort-design parity [manifest] [--engine rust|openpencil] [--backend <auto|cpu|gpu>] [--rounding <export|plugin>] [--blur-kernel <tent|gaussian>] [--dither <on|off>] [--font-dir DIR]... [--emoji <auto|apple|noto|PATH>] [--target NAME] [--scale N] [--max-diff-pct N] [--min-ssim N] [--fail-fast] [--keep-going]\n"
        }
        Some("icons") => {
            "Usage: akort-design icons [query] [--json]\n\
List the names of the bundled icons, one per line, for `icon \"NAME\"` in a design.\n\
With a query, list only the names that contain it, in any case. Without a match, stdout stays\n\
empty, the closest names go to stderr, and the exit code is still 0.\n\
With --json, print `query`, `count`, `icons` and `suggestions`, the closest names without a match.\n"
        }
        Some("docs") => {
            "Usage: akort-design docs [topic]... [--search QUERY] [--json]\n\
Print the documentation of the .akd language and of this program, as Markdown.\n\
Without a topic, print a cheat sheet and the list of topics. Name several topics to get them all\n\
in one call; the name of a command, like `render`, gives its section of the command-line reference.\n\
--search lists the 5 best matching sections, 150 lines at most, and names the topics of the others;\n\
with topics, it searches only those. The cheat sheet itself is not searched.\n\
Without a match, stdout stays empty, a note goes to stderr, and the exit code is still 0.\n\
With --json, `kind` is `index`, `docs` or `search`.\n"
        }
        Some(t) if t.starts_with("vcs") => {
            "Usage: akort-design vcs <textconv|merge|recover|install-git-drivers> [options]\n"
        }
        _ => {
            "Usage: akort-design [--root DIR] [--json] [--large-file] <command> [options]\n\
Commands: check, build|compile, import, sync-back, extract, tokens, fmt, lint,\n\
          render|export, inspect-at, diff, watch, icons, docs, mcp, parity, vcs\n\
--large-file raises the limits to 100,000 nodes and a project of 256 MB. A file of 90,000 nodes takes\n\
about 1 GB of memory to import and up to 2.5 GB to build: MAX_PEAK_REQUEST_BYTES does not count the nodes.\n\
Commands that shape or draw text (render, build, check, lint, diff, watch, parity, mcp) accept\n\
repeatable --font-dir DIR, searched ahead of OPENPENCIL_FONT_DIRS.\n\
Raster commands accept --backend <auto|cpu|gpu> (render PNG, diff --visual, parity --engine rust)\n\
and --emoji <auto|apple|noto|PATH> (plus mcp); auto tries Apple Color Emoji, Noto Color Emoji, then others.\n\
Apple Color Emoji is proprietary and may not be redistributed; install or point to your own copy.\n\
render PNG and parity --engine rust accept --rounding <export|plugin>: whose rounding to reproduce,\n\
Figma's Export button (default) or a plugin's exportAsync.\n\
All three accept --blur-kernel <tent|gaussian> and --dither <on|off>, Figma's look being tent and on:\n\
gaussian, a smooth blur whose sigma is half the radius, and dither off do not match Figma's pixels.\n"
        }
    }
}
