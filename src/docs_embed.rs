//! The Markdown of `docs/`, compiled in and served by `akort-design docs` and the MCP tool `get_authoring_docs`.
//!
//! [`lookup`] answers three questions: the index, whole topics, and a search. A topic is a list of
//! `##` sections of the Markdown, so its text has one source.

use std::fmt::Write as _;
use std::ops::Range;

use serde::Serialize;

use crate::error::{DesignError, DesignResult};

const README: &str = "README.md";
const LANGUAGE: &str = "language.md";
const CLI: &str = "cli.md";
const PATTERNS: &str = "patterns.md";
const TROUBLESHOOTING: &str = "troubleshooting.md";
const CHEAT_SHEET: &str = "Cheat sheet";

const FILES: [(&str, &str); 5] = [
    (README, include_str!("../docs/README.md")),
    (LANGUAGE, include_str!("../docs/language.md")),
    (CLI, include_str!("../docs/cli.md")),
    (PATTERNS, include_str!("../docs/patterns.md")),
    (TROUBLESHOOTING, include_str!("../docs/troubleshooting.md")),
];

const MAX_SEARCH_SECTIONS: usize = 5;
const MAX_SEARCH_LINES: usize = 150;
/// A matching section up to this long is shown whole.
const SHORT_SECTION_LINES: usize = 30;
const CONTEXT_LINES: usize = 2;
/// Lines shown from the top of a long section whose heading matches.
const HEADING_CONTEXT_LINES: usize = 12;
/// Reserved in each piece of a section for the lines that close and reopen a code block cut in two.
const CUT_FENCE_LINES: usize = 3;
/// Header, blank line and a share of the closing notes for each section.
const SECTION_FRAME_LINES: usize = 3;

enum Source {
    Sections(&'static str, &'static [&'static str]),
    File(&'static str),
    AllFiles,
}

struct Topic {
    slug: &'static str,
    summary: &'static str,
    aliases: &'static [&'static str],
    source: Source,
}

/// Narrow topics come before the whole files that contain them; a search hit belongs to the first one.
const TOPICS: [Topic; 16] = [
    Topic {
        slug: "quickstart",
        summary: "first design, check, render",
        aliases: &["readme", "index", "start", "getting-started", "intro"],
        source: Source::Sections(README, &["Quickstart"]),
    },
    Topic {
        slug: "header",
        summary: "file header, projects, imports, limits",
        aliases: &[
            "file-header",
            "design",
            "project",
            "projects",
            "manifest",
            "imports",
            "limits",
        ],
        source: Source::Sections(LANGUAGE, &["File header", "Projects and imports", "Limits"]),
    },
    Topic {
        slug: "nodes",
        summary: "pages, shapes, icons, images, vectors",
        aliases: &[
            "node", "page", "pages", "shapes", "icon", "icons", "image", "images", "vector",
            "vectors", "boolean", "booleans",
        ],
        source: Source::Sections(
            LANGUAGE,
            &[
                "Pages and nodes",
                "Icons and images",
                "Vectors and booleans",
            ],
        ),
    },
    Topic {
        slug: "layout",
        summary: "auto-layout, grid, sizing, constraints",
        aliases: &[
            "sizing",
            "auto-layout",
            "autolayout",
            "flex",
            "grid",
            "constraints",
            "padding",
            "gap",
        ],
        source: Source::Sections(LANGUAGE, &["Layout and sizing"]),
    },
    Topic {
        slug: "typography",
        summary: "text, fonts, line height, spans, lists",
        aliases: &["text", "font", "line-height", "span", "spans"],
        source: Source::Sections(LANGUAGE, &["Text"]),
    },
    Topic {
        slug: "paints",
        summary: "fills, gradients, blend modes, masks",
        aliases: &[
            "paint",
            "fill",
            "fills",
            "gradient",
            "gradients",
            "color",
            "colors",
            "blend",
            "blend-modes",
            "mask",
            "masks",
        ],
        source: Source::Sections(LANGUAGE, &["Fills", "Blend modes and masks"]),
    },
    Topic {
        slug: "strokes",
        summary: "strokes, dashes, corner radius",
        aliases: &["stroke", "border", "borders", "corner", "corners", "radius"],
        source: Source::Sections(LANGUAGE, &["Strokes", "Corners"]),
    },
    Topic {
        slug: "effects",
        summary: "shadows, blurs, glass, noise, texture",
        aliases: &[
            "effect", "shadow", "shadows", "blur", "glass", "noise", "texture",
        ],
        source: Source::Sections(LANGUAGE, &["Effects"]),
    },
    Topic {
        slug: "tokens",
        summary: "variables, modes, themes, shared styles",
        aliases: &[
            "token",
            "variables",
            "mode",
            "modes",
            "theme",
            "themes",
            "style",
            "styles",
        ],
        source: Source::Sections(LANGUAGE, &["Tokens, modes and styles"]),
    },
    Topic {
        slug: "components",
        summary: "components, variants, overrides, slots",
        aliases: &[
            "component",
            "variant",
            "variants",
            "instance",
            "instances",
            "override",
            "overrides",
            "props",
            "slots",
        ],
        source: Source::Sections(LANGUAGE, &["Components, variants and instances"]),
    },
    Topic {
        slug: "exports",
        summary: "guides, export presets, annotations",
        aliases: &["export", "guides", "rulers", "annotations", "code-connect"],
        source: Source::Sections(LANGUAGE, &["Guides, exports and annotations"]),
    },
    Topic {
        slug: "cli",
        summary: "every command, flag and exit code, MCP",
        aliases: &[
            "commands",
            "command-line",
            "flags",
            "exit-codes",
            "cache",
            "caches",
            "fonts",
            "emoji",
            "mcp-server",
        ],
        source: Source::File(CLI),
    },
    Topic {
        slug: "patterns",
        summary: "complete designs to copy",
        aliases: &["recipes", "examples", "snippets"],
        source: Source::File(PATTERNS),
    },
    Topic {
        slug: "troubleshooting",
        summary: "errors and how to fix them",
        aliases: &["errors", "error", "debugging", "problems"],
        source: Source::File(TROUBLESHOOTING),
    },
    Topic {
        slug: "language",
        summary: "the whole .akd language, long",
        aliases: &["syntax", "reference", "akd", "dsl"],
        source: Source::File(LANGUAGE),
    },
    Topic {
        slug: "all",
        summary: "every document, very long",
        aliases: &["everything", "full"],
        source: Source::AllFiles,
    },
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TopicEntry {
    pub name: &'static str,
    pub summary: &'static str,
    pub lines: usize,
    pub aliases: &'static [&'static str],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DocEntry {
    pub topic: String,
    pub title: String,
    pub lines: usize,
    pub content: String,
}

/// Consecutive lines of one section; `line` is the 1-based place of the first one in its file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SearchHit {
    pub topic: &'static str,
    pub section: &'static str,
    pub line: usize,
    pub text: String,
    /// The text starts inside a code block.
    #[serde(skip)]
    opens_in_code: bool,
    /// The text ends inside a code block.
    #[serde(skip)]
    ends_in_code: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DocsResponse {
    Index {
        cheat_sheet: String,
        topics: Vec<TopicEntry>,
    },
    Docs {
        docs: Vec<DocEntry>,
    },
    Search {
        query: String,
        total_sections: usize,
        shown_sections: usize,
        /// Matching lines of the shown sections that did not fit.
        omitted_lines: usize,
        hits: Vec<SearchHit>,
        /// Topics of the matching sections that are not shown.
        more: Vec<&'static str>,
    },
}

/// The index without arguments, the named topics, or the best matches for `query`, within the named topics if any.
///
/// # Errors
/// [`DesignError::NotFound`] for an unknown topic, [`DesignError::InvalidParams`] for an empty query.
pub fn lookup(topics: &[String], query: Option<&str>) -> DesignResult<DocsResponse> {
    let files = parse_files();
    let mut units = Vec::with_capacity(topics.len());
    for name in topics {
        units.push(resolve(&files, name)?);
    }
    match query {
        Some(query) => search(&files, &units, query),
        None if units.is_empty() => index(&files),
        None => Ok(DocsResponse::Docs {
            docs: without_repeats(units)
                .iter()
                .map(|unit| unit.entry(&files))
                .collect(),
        }),
    }
}

#[derive(Debug, Clone, Copy)]
struct Heading {
    level: usize,
    title: &'static str,
    /// 0-based.
    line: usize,
}

struct DocFile {
    name: &'static str,
    lines: Vec<&'static str>,
    /// Levels 1 to 3, outside code fences.
    headings: Vec<Heading>,
    /// Code blocks, with both fences.
    fences: Vec<Range<usize>>,
}

impl DocFile {
    fn parse(name: &'static str, text: &'static str) -> Self {
        let lines: Vec<&'static str> = text.lines().collect();
        let mut headings = Vec::new();
        let mut fences = Vec::new();
        let mut fence: Option<(usize, &'static str)> = None;
        for (line, raw) in lines.iter().copied().enumerate() {
            let trimmed = raw.trim();
            let mark = fence_mark(trimmed);
            if let Some((start, open)) = fence {
                if mark == trimmed && mark.starts_with(open) {
                    fences.push(start..line + 1);
                    fence = None;
                }
            } else if !mark.is_empty() {
                fence = Some((line, mark));
            } else {
                let title = raw.trim_start_matches('#');
                let level = raw.len() - title.len();
                if (1..=3).contains(&level) && title.starts_with(' ') {
                    headings.push(Heading {
                        level,
                        title: title.trim(),
                        line,
                    });
                }
            }
        }
        Self {
            name,
            lines,
            headings,
            fences,
        }
    }

    /// Whether a cut in front of `line` goes through a code block.
    fn cuts_code(&self, line: usize) -> bool {
        let is_cut = |fence: &Range<usize>| fence.start < line && line < fence.end;
        self.fences.iter().any(is_cut)
    }

    /// From heading `at` to the next one of a level up to `level`, without blank lines at the end.
    fn extent(&self, at: usize, level: usize) -> Range<usize> {
        let start = self.headings[at].line;
        let next = self.headings[at + 1..].iter().find(|h| h.level <= level);
        let mut end = next.map_or(self.lines.len(), |heading| heading.line);
        while end > start && self.lines[end - 1].trim().is_empty() {
            end -= 1;
        }
        start..end
    }

    fn find(&self, level: usize, is_wanted: impl Fn(&str) -> bool) -> Option<Range<usize>> {
        let at = self
            .headings
            .iter()
            .position(|heading| heading.level == level && is_wanted(heading.title))?;
        Some(self.extent(at, level))
    }

    fn title(&self) -> &'static str {
        let first = self.headings.iter().find(|heading| heading.level == 1);
        first.map_or(self.name, |heading| heading.title)
    }
}

/// The run of three or more backticks or tildes that `line` starts with, or nothing.
fn fence_mark(line: &str) -> &str {
    ['`', '~']
        .into_iter()
        .map(|mark| &line[..line.len() - line.trim_start_matches(mark).len()])
        .find(|run| run.len() >= 3)
        .unwrap_or("")
}

fn parse_files() -> Vec<DocFile> {
    FILES
        .iter()
        .map(|&(name, text)| DocFile::parse(name, text))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Piece {
    file: usize,
    lines: Range<usize>,
}

impl Piece {
    fn contains(&self, other: &Self) -> bool {
        self.file == other.file
            && self.lines.start <= other.lines.start
            && self.lines.end >= other.lines.end
    }
}

/// The text that one asked name stands for.
struct Unit {
    slug: String,
    title: String,
    pieces: Vec<Piece>,
}

impl Unit {
    fn covers(&self, other: &Self) -> bool {
        let has = |piece| self.pieces.iter().any(|own| own.contains(piece));
        other.pieces.iter().all(has)
    }

    fn entry(&self, files: &[DocFile]) -> DocEntry {
        let texts: Vec<String> = self
            .pieces
            .iter()
            .map(|piece| files[piece.file].lines[piece.lines.clone()].join("\n"))
            .collect();
        let content = texts.join("\n\n");
        DocEntry {
            topic: self.slug.clone(),
            title: self.title.clone(),
            lines: content.lines().count(),
            content,
        }
    }
}

fn missing(what: &str) -> DesignError {
    DesignError::Internal(format!("the embedded documentation has no {what}"))
}

fn file_index(files: &[DocFile], name: &str) -> DesignResult<usize> {
    let at = files.iter().position(|file| file.name == name);
    at.ok_or_else(|| missing(name))
}

fn section(files: &[DocFile], file_name: &str, title: &str) -> DesignResult<Piece> {
    let file = file_index(files, file_name)?;
    let lines = files[file].find(2, |own| own == title);
    let lines = lines.ok_or_else(|| missing(&format!("`## {title}` in {file_name}")))?;
    Ok(Piece { file, lines })
}

fn whole(files: &[DocFile], file: usize) -> Piece {
    Piece {
        file,
        lines: 0..files[file].lines.len(),
    }
}

fn topic_unit(files: &[DocFile], topic: &Topic) -> DesignResult<Unit> {
    let (title, pieces) = match topic.source {
        Source::Sections(file, titles) => {
            let pieces = titles.iter().map(|title| section(files, file, title));
            (titles.join("; "), pieces.collect::<DesignResult<_>>()?)
        }
        Source::File(name) => {
            let file = file_index(files, name)?;
            (files[file].title().to_owned(), vec![whole(files, file)])
        }
        Source::AllFiles => {
            let pieces = (0..files.len()).map(|file| whole(files, file));
            ("All documents".to_owned(), pieces.collect())
        }
    };
    Ok(Unit {
        slug: topic.slug.to_owned(),
        title,
        pieces,
    })
}

/// `Exit codes`, `exit_codes` and `exit-codes` are one name.
fn normalized(name: &str) -> String {
    name.trim().to_ascii_lowercase().replace([' ', '_'], "-")
}

fn resolve(files: &[DocFile], name: &str) -> DesignResult<Unit> {
    let wanted = normalized(name);
    let is_named = |topic: &&Topic| topic.slug == wanted || topic.aliases.contains(&&*wanted);
    if let Some(topic) = TOPICS.iter().find(is_named) {
        return topic_unit(files, topic);
    }
    let file = file_index(files, CLI)?;
    let command = files[file].find(3, |title| normalized(title) == wanted);
    if let Some(lines) = command {
        return Ok(Unit {
            title: files[file].lines[lines.start]
                .trim_start_matches('#')
                .trim()
                .to_owned(),
            slug: wanted,
            pieces: vec![Piece { file, lines }],
        });
    }
    let known: Vec<&str> = TOPICS.iter().map(|topic| topic.slug).collect();
    Err(DesignError::NotFound(format!(
        "documentation topic `{}`; known topics: {}, or the name of a command",
        name.trim(),
        known.join(", ")
    )))
}

fn without_repeats(units: Vec<Unit>) -> Vec<Unit> {
    let is_repeat = |at: usize| {
        units.iter().enumerate().any(|(other, unit)| {
            other != at && unit.covers(&units[at]) && (other < at || !units[at].covers(unit))
        })
    };
    let repeats: Vec<bool> = (0..units.len()).map(is_repeat).collect();
    let pairs = units.into_iter().zip(repeats);
    pairs
        .filter_map(|(unit, repeat)| (!repeat).then_some(unit))
        .collect()
}

fn index(files: &[DocFile]) -> DesignResult<DocsResponse> {
    let sheet = section(files, README, CHEAT_SHEET)?;
    let topics = TOPICS.iter().map(|topic| {
        Ok(TopicEntry {
            name: topic.slug,
            summary: topic.summary,
            lines: topic_unit(files, topic)?.entry(files).lines,
            aliases: topic.aliases,
        })
    });
    Ok(DocsResponse::Index {
        cheat_sheet: files[sheet.file].lines[sheet.lines].join("\n"),
        topics: topics.collect::<DesignResult<_>>()?,
    })
}

struct Match {
    topic: &'static str,
    section: &'static str,
    piece: Piece,
    /// 0-based lines of the file.
    matching: Vec<usize>,
    in_heading: bool,
    count: usize,
}

fn search(files: &[DocFile], within: &[Unit], query: &str) -> DesignResult<DocsResponse> {
    let query = query.trim();
    if query.is_empty() {
        let message = "the search query must not be empty".to_owned();
        return Err(DesignError::InvalidParams(message));
    }
    let mut found = find_matches(files, within, &query.to_lowercase())?;
    found.sort_by_key(|own| (!own.in_heading, std::cmp::Reverse(own.count)));

    let total_sections = found.len();
    let rest = found.split_off(total_sections.min(MAX_SEARCH_SECTIONS));
    let frame = found.len() * SECTION_FRAME_LINES + 1;
    let cap = (MAX_SEARCH_LINES - frame) / found.len().max(1);
    let mut hits = Vec::new();
    let mut omitted_lines = 0;
    for own in &found {
        let (ranges, omitted) = excerpt(own, cap);
        omitted_lines += omitted;
        let file = &files[own.piece.file];
        hits.extend(ranges.into_iter().map(|lines| SearchHit {
            topic: own.topic,
            section: own.section,
            line: lines.start + 1,
            opens_in_code: file.cuts_code(lines.start),
            ends_in_code: file.cuts_code(lines.end),
            text: file.lines[lines].join("\n"),
        }));
    }
    let mut more: Vec<&'static str> = Vec::new();
    for own in &rest {
        if !more.contains(&own.topic) {
            more.push(own.topic);
        }
    }
    Ok(DocsResponse::Search {
        query: query.to_owned(),
        total_sections,
        shown_sections: found.len(),
        omitted_lines,
        hits,
        more,
    })
}

fn find_matches(files: &[DocFile], within: &[Unit], needle: &str) -> DesignResult<Vec<Match>> {
    let owners: Vec<(&'static str, Unit)> = TOPICS
        .iter()
        .filter(|topic| !matches!(topic.source, Source::AllFiles))
        .map(|topic| Ok((topic.slug, topic_unit(files, topic)?)))
        .collect::<DesignResult<_>>()?;
    let holds = |unit: &Unit, piece: &Piece| unit.pieces.iter().any(|own| own.contains(piece));
    let mut found = Vec::new();
    for (at, file) in files.iter().enumerate() {
        for (number, heading) in file.headings.iter().enumerate() {
            let piece = Piece {
                file: at,
                lines: file.extent(number, 3),
            };
            // Only the cheat sheet and the topic list of the README have no owner; they repeat the others.
            let Some((topic, _)) = owners.iter().find(|(_, unit)| holds(unit, &piece)) else {
                continue;
            };
            if !within.is_empty() && !within.iter().any(|unit| holds(unit, &piece)) {
                continue;
            }
            let count_in = |line: usize| file.lines[line].to_lowercase().matches(needle).count();
            let lines = piece.lines.clone().map(|line| (line, count_in(line)));
            let matching: Vec<(usize, usize)> = lines.filter(|(_, count)| *count > 0).collect();
            if matching.is_empty() {
                continue;
            }
            found.push(Match {
                topic,
                section: heading.title,
                in_heading: matching[0].0 == heading.line,
                count: matching.iter().map(|(_, count)| count).sum(),
                matching: matching.into_iter().map(|(line, _)| line).collect(),
                piece,
            });
        }
    }
    Ok(found)
}

/// The lines to show of a section, at most `cap` with the lines for gaps and cut code blocks, and how many matching lines are left out.
fn excerpt(own: &Match, cap: usize) -> (Vec<Range<usize>>, usize) {
    let all = own.piece.lines.clone();
    if all.len() <= cap.min(SHORT_SECTION_LINES) {
        return (vec![all], 0);
    }
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut room = cap.saturating_sub(CUT_FENCE_LINES);
    for &line in &own.matching {
        let after = if line == all.start {
            HEADING_CONTEXT_LINES
        } else {
            CONTEXT_LINES + 1
        };
        let start = line.saturating_sub(CONTEXT_LINES).max(all.start);
        let end = (line + after).min(all.end);
        match ranges.last_mut() {
            Some(last) if start <= last.end => {
                let added = end.saturating_sub(last.end).min(room);
                last.end += added;
                room -= added;
            }
            last => {
                let gap = if last.is_some() {
                    1 + CUT_FENCE_LINES
                } else {
                    0
                };
                if room <= gap {
                    break;
                }
                let end = end.min(start + room - gap);
                room -= end - start + gap;
                ranges.push(start..end);
            }
        }
    }
    let is_shown = |line: &&usize| ranges.iter().any(|range| range.contains(line));
    let shown = own.matching.iter().filter(is_shown).count();
    (ranges, own.matching.len() - shown)
}

impl DocsResponse {
    /// The answer as Markdown, for a terminal and for the text of an MCP result.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        match self {
            Self::Index {
                cheat_sheet,
                topics,
            } => {
                out.push_str(cheat_sheet);
                out.push_str("\n\n## Topics (ask for several at once, or search)\n\n");
                for topic in topics {
                    let TopicEntry {
                        name,
                        summary,
                        lines,
                        ..
                    } = topic;
                    let _ = writeln!(out, "- {name} ({lines} lines): {summary}");
                }
            }
            Self::Docs { docs } => {
                for (at, doc) in docs.iter().enumerate() {
                    let gap = if at == 0 { "" } else { "\n" };
                    let _ = writeln!(out, "{gap}===== {} =====\n{}", doc.topic, doc.content);
                }
            }
            Self::Search { .. } => self.write_search(&mut out),
        }
        out
    }

    fn write_search(&self, out: &mut String) {
        let Self::Search {
            query,
            total_sections,
            shown_sections,
            omitted_lines,
            hits,
            more,
        } = self
        else {
            return;
        };
        if hits.is_empty() {
            let _ = writeln!(out, "No section of the documentation matches `{query}`.");
            return;
        }
        let mut last: Option<&SearchHit> = None;
        for hit in hits {
            // A later piece of the same section starts further down.
            let is_same = last.is_some_and(|last| {
                (last.topic, last.section) == (hit.topic, hit.section) && last.line < hit.line
            });
            if is_same {
                out.push_str("...\n");
            } else {
                let gap = if last.is_some() { "\n" } else { "" };
                let (topic, section, line) = (hit.topic, hit.section, hit.line);
                let _ = writeln!(out, "{gap}===== {topic}: {section} (line {line}) =====");
            }
            if hit.opens_in_code {
                out.push_str("```akd-fragment\n");
            }
            let _ = writeln!(out, "{}", hit.text);
            if hit.ends_in_code {
                out.push_str("...\n```\n");
            }
            last = Some(hit);
        }
        if *omitted_lines > 0 {
            let _ = writeln!(
                out,
                "\n{omitted_lines} more matching lines in the sections above are not shown; ask for the topic."
            );
        }
        let rest = total_sections - shown_sections;
        if rest > 0 {
            let _ = writeln!(
                out,
                "\n{rest} more sections match, in: {}. Ask for a topic, or search within it.",
                more.join(", ")
            );
        }
    }
}
