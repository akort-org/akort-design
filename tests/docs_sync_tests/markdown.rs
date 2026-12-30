//! A second, independent reading of the Markdown, so that the tests do not repeat a mistake of `docs_embed`.

#[derive(Debug, Clone, Default)]
pub(crate) struct Fence {
    /// What follows the backticks, like `akd file=tokens.akd`.
    pub(crate) info: String,
    pub(crate) body: String,
    /// 1-based line of the opening backticks.
    pub(crate) line: usize,
    /// Title of the `##` section around it.
    pub(crate) section: String,
}

impl Fence {
    pub(crate) fn lang(&self) -> &str {
        self.info.split_whitespace().next().unwrap_or("")
    }

    pub(crate) fn file(&self) -> Option<&str> {
        self.attribute("file=")
    }

    /// The rule whose error a design shows on purpose, as in `akd expect-error=wcag-contrast`.
    pub(crate) fn expected_error(&self) -> Option<&str> {
        self.attribute("expect-error=")
    }

    fn attribute(&self, prefix: &str) -> Option<&str> {
        self.info
            .split_whitespace()
            .find_map(|word| word.strip_prefix(prefix))
    }
}

#[derive(Debug, Default)]
pub(crate) struct Markdown {
    pub(crate) fences: Vec<Fence>,
    /// Level, title and 1-based line.
    pub(crate) headings: Vec<(usize, String, usize)>,
    /// Lines outside fences.
    pub(crate) prose: Vec<String>,
}

pub(crate) fn parse(text: &str) -> Markdown {
    let mut out = Markdown::default();
    let mut open: Option<(usize, Fence)> = None;
    let mut section = String::new();
    for (at, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        let ticks = trimmed.len() - trimmed.trim_start_matches('`').len();
        if let Some((width, mut fence)) = open.take() {
            if ticks >= width && ticks == trimmed.len() {
                out.fences.push(fence);
            } else {
                fence.body.push_str(line);
                fence.body.push('\n');
                open = Some((width, fence));
            }
            continue;
        }
        if ticks >= 3 {
            let fence = Fence {
                info: trimmed[ticks..].trim().to_owned(),
                line: at + 1,
                section: section.clone(),
                ..Fence::default()
            };
            open = Some((ticks, fence));
            continue;
        }
        if let Some((marks, title)) = line.split_once(' ')
            && !marks.is_empty()
            && marks.chars().all(|c| c == '#')
        {
            if marks.len() == 2 {
                section = title.trim().to_owned();
            }
            let heading = (marks.len(), title.trim().to_owned(), at + 1);
            out.headings.push(heading);
        }
        out.prose.push(line.to_owned());
    }
    assert!(open.is_none(), "unclosed code fence: {open:?}");
    out
}

impl Markdown {
    pub(crate) fn titles(&self, level: usize) -> Vec<&str> {
        let own = self.headings.iter().filter(|(own, ..)| *own == level);
        own.map(|(_, title, _)| title.as_str()).collect()
    }

    /// Everything in backticks or in a fence.
    pub(crate) fn code(&self) -> String {
        let mut code = String::new();
        for fence in &self.fences {
            code.push_str(&fence.body);
        }
        for line in &self.prose {
            let spans = line.split('`').skip(1).step_by(2);
            for span in spans {
                code.push_str(span);
                code.push('\n');
            }
        }
        code
    }
}

#[test]
fn hash_lines_in_a_fence_are_no_headings_and_belong_to_their_section() {
    let own = parse("# T\n## One\n```sh\n## not a heading\n```\n## Two\nsay `a b` and `c`\n");
    assert_eq!(own.titles(2), ["One", "Two"]);
    assert_eq!(own.fences[0].section, "One");
    assert_eq!(own.code(), "## not a heading\na b\nc\n");
}
