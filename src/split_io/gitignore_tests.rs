use super::*;

#[test]
fn appends_one_line_and_keeps_every_byte() {
    let cases: [(&[u8], &[u8]); 8] = [
        (b"", b".akort/\n"),
        (b"target\n", b"target\n.akort/\n"),
        (b"target", b"target\n.akort/\n"),
        (b"a\r\nb\r\n", b"a\r\nb\r\n.akort/\r\n"),
        (b"a\r\nb", b"a\r\nb\r\n.akort/\r\n"),
        (b"\xff\xfe\n", b"\xff\xfe\n.akort/\n"),
        (
            b"# .akort/\nx/.akort\n.akort/cache\n",
            b"# .akort/\nx/.akort\n.akort/cache\n.akort/\n",
        ),
        (b"  .akort/\n", b"  .akort/\n.akort/\n"),
    ];
    for (existing, expected) in cases {
        assert_eq!(
            classify_work_dir_ignore(existing),
            WorkDirIgnoreState::NotMatched,
            "{existing:?}"
        );
        assert_eq!(append_work_dir_ignore(existing), expected);
    }
}

#[test]
fn git_whitespace_escapes_and_last_match_rules() {
    for spelling in [".akort", ".akort/", "/.akort", "/.akort/", "\\.akort/"] {
        for line in [spelling.to_owned(), format!("{spelling}   \r")] {
            let text = format!("target\n{line}\nnode_modules\n");
            assert_eq!(
                classify_work_dir_ignore(text.as_bytes()),
                WorkDirIgnoreState::Ignored,
                "{line:?}"
            );
        }
        let negated = format!("target\n!{spelling}\nnode_modules\n");
        assert_eq!(
            classify_work_dir_ignore(negated.as_bytes()),
            WorkDirIgnoreState::Negated,
            "negated {spelling:?}"
        );
    }

    assert_eq!(
        classify_work_dir_ignore(b".akort/\n!.akort/\n"),
        WorkDirIgnoreState::Negated
    );
    assert_eq!(
        classify_work_dir_ignore(b"!.akort/\n.akort/\n"),
        WorkDirIgnoreState::Ignored
    );
    assert_eq!(
        classify_work_dir_ignore(b"\xef\xbb\xbf.akort/\n"),
        WorkDirIgnoreState::Ignored
    );

    for non_matching in [
        b" .akort/\n".as_slice(),
        b"  .akort/\n",
        b".akort/\t\n",
        b".akort/\\ \n",
        b".akort/  \\ \n",
        b".akort/   \\\n",
        b".akort\\\\\n",
        b"/.akort//\n",
        b"\\!.akort/\n",
    ] {
        assert_eq!(
            classify_work_dir_ignore(non_matching),
            WorkDirIgnoreState::NotMatched,
            "{non_matching:?}"
        );
    }
}

/// Every pattern decides the same as Git for the directory and for files below it.
const PATTERNS: [&str; 62] = [
    ".akort",
    ".akort/",
    "/.akort",
    "/.akort/",
    ".akort/*",
    ".akort/**",
    "/.akort/*",
    "/.akort/**",
    ".akort/file",
    "/.akort/file",
    ".akort/file/",
    "file",
    "/file",
    "file/",
    ".akor?",
    ".akor?/",
    "/.akor?/",
    "?akort",
    ".akort?",
    ".ak*",
    "*akort",
    "*",
    "**",
    "*/",
    "**/",
    "/*",
    "/**",
    "*/*",
    "**/file",
    "**/.akort",
    "**/.akort/",
    "**/.akort/**",
    ".akort/**/file",
    "/**/file",
    "a/**",
    ".akort**",
    "/.akort**",
    ".a**t/file",
    "/.ako**/file",
    ".akort/f**",
    "*/file",
    ".akort/f?le",
    ".[a-c]kort/",
    ".[!a-c]kort",
    ".[!b-z]kort",
    ".[^b-z]kort",
    ".ak[no-q]rt",
    ".ak[]o]rt",
    ".ak[!]]rt",
    ".ak[o-",
    ".ak[o",
    ".ak[[:lower:]]rt",
    ".ak[[:digit:]]rt",
    ".ak[[:bad:]o]rt",
    ".ak[\\o]rt",
    ".ak[a\\-z]rt",
    "\\.akort/",
    ".akort\\/",
    ".akort\\",
    ".akort[/]file",
    ".akort?file",
    "\\!.akort",
];

struct Git {
    dir: tempfile::TempDir,
}

impl Git {
    /// `None`, with a note, where Git is not installed.
    fn new() -> Option<Self> {
        let dir = tempfile::tempdir().expect("tempdir");
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status();
        if let Err(err) = init {
            eprintln!("not compared with git: {err}");
            return None;
        }
        assert!(init.expect("git init").success());
        for file in WORK_FILES {
            let file = dir.path().join(file);
            std::fs::create_dir_all(file.parent().expect("parent")).expect("create directory");
            std::fs::write(file, b"").expect("write file");
        }
        let asked = format!("{WORK_DIR}\0{}\0", WORK_FILES.join("\0"));
        std::fs::write(dir.path().join("asked"), asked).expect("write asked paths");
        Some(Self { dir })
    }

    fn verdicts(&self, gitignore: &[u8]) -> Vec<Option<Verdict>> {
        std::fs::write(self.dir.path().join(".gitignore"), gitignore).expect("write .gitignore");
        let output = std::process::Command::new("git")
            .args(["-c", "core.ignoreCase=false", "-c", "core.excludesFile="])
            .args(["check-ignore", "--no-index", "-v", "-n", "-z", "--stdin"])
            .stdin(std::fs::File::open(self.dir.path().join("asked")).expect("asked paths"))
            .current_dir(self.dir.path())
            .output()
            .expect("git check-ignore");
        let fields: Vec<&[u8]> = output.stdout.split(|byte| *byte == 0).collect();
        let found: Vec<Option<Verdict>> = fields
            .as_chunks::<4>()
            .0
            .iter()
            .map(|line| match line[2] {
                b"" => None,
                pattern if pattern.starts_with(b"!") => Some(Verdict::Negate),
                _ => Some(Verdict::Ignore),
            })
            .collect();
        assert_eq!(found.len(), 1 + WORK_FILES.len(), "{output:?}");
        found
    }
}

fn own_verdicts(gitignore: &[u8]) -> Vec<Option<Verdict>> {
    let rules = parse_rules(gitignore);
    let files = WORK_FILES.iter().map(|file| (*file, false));
    [(WORK_DIR, true)]
        .into_iter()
        .chain(files)
        .map(|(path, is_dir)| verdict_for(&rules, path, is_dir))
        .collect()
}

#[test]
fn patterns_decide_as_in_git() {
    let Some(git) = Git::new() else { return };
    for pattern in PATTERNS {
        for text in [
            format!("{pattern}\n"),
            format!(".akort/\n!{pattern}\n"),
            format!(".akort/*\n!{pattern}  \r\n"),
            format!("!{pattern}\n.akort/file"),
        ] {
            let text = text.as_bytes();
            let shown = String::from_utf8_lossy(text);
            assert_eq!(own_verdicts(text), git.verdicts(text), "{shown:?}");
        }
    }
}

#[test]
fn random_patterns_decide_as_in_git() {
    const PIECES: [&str; 30] = [
        ".akort",
        ".akort",
        "akort",
        ".ak",
        "ort",
        "file",
        "f",
        "tx",
        ".",
        "a",
        "/",
        "/",
        "/",
        "*",
        "*",
        "**",
        "**/",
        "?",
        "[a-o]",
        "[!f]",
        "[^.]",
        "[",
        "]",
        "-",
        "!",
        "\\",
        " ",
        "#",
        "\r",
        "[[:alpha:].]",
    ];
    let Some(git) = Git::new() else { return };
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut below = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as usize % n
    };
    let mut matched = 0;
    for _ in 0..1500 {
        let mut text = String::new();
        for _ in 0..1 + below(4) {
            if below(3) == 0 {
                text.push('!');
            }
            for _ in 0..1 + below(5) {
                text.push_str(PIECES[below(PIECES.len())]);
            }
            text.push('\n');
        }
        let expected = git.verdicts(text.as_bytes());
        matched += usize::from(expected.iter().any(Option::is_some));
        assert_eq!(own_verdicts(text.as_bytes()), expected, "{text:?}");
    }
    assert!(matched > 300, "only {matched} of the files said anything");
}

/// What the user finds after an import: either every work file is ignored, or a rule of theirs is about them.
#[test]
fn the_outcome_holds_in_git() {
    let Some(git) = Git::new() else { return };
    let negations = [
        "",
        "!.akort/\n",
        "!.akort/design.lock\n",
        "!*/\n",
        "!*.lock\n",
        "!file\n",
    ];
    for pattern in PATTERNS {
        for negation in negations {
            let text = format!("{pattern}\n{negation}").into_bytes();
            let text = match classify_work_dir_ignore(&text) {
                WorkDirIgnoreState::Negated => continue,
                WorkDirIgnoreState::Ignored => text,
                WorkDirIgnoreState::NotMatched => append_work_dir_ignore(&text),
            };
            let shown = String::from_utf8_lossy(&text);
            let verdicts = git.verdicts(&text);
            let mut files = verdicts[1..].iter();
            assert!(files.all(|v| *v == Some(Verdict::Ignore)), "{shown:?}");
        }
    }
}

#[test]
fn many_stars_take_no_time() {
    let pattern = "*a".repeat(100_000);
    assert!(!glob_matches(
        pattern.as_bytes(),
        b".akort/design-cache/dl/file"
    ));
}

#[test]
fn a_wildcard_decides_for_the_work_directory() {
    for (text, expected) in [
        (".akort/\n!.akor?/\n", WorkDirIgnoreState::Negated),
        (".akor?/\n", WorkDirIgnoreState::Ignored),
        (".akort/*\n", WorkDirIgnoreState::Ignored),
        (".akort/**\n!.akort/f*\n", WorkDirIgnoreState::Negated),
        // A list of what is wanted would also show the designs among the work files, so the line is added.
        ("*\n!*/\n!*.akdesign\n", WorkDirIgnoreState::NotMatched),
        // Exceptions for something inside are the user's, whether they take effect or not.
        (
            "*\n!.akort/\n!.akort/conflicts/\n!.akort/conflicts/*.akdesign\n",
            WorkDirIgnoreState::Negated,
        ),
        ("!.akort/design.lock\n", WorkDirIgnoreState::Negated),
        ("!/.akor?/tx/**\n", WorkDirIgnoreState::Negated),
        (
            ".akort/\n!.akort/design.lock\n",
            WorkDirIgnoreState::Ignored,
        ),
        (".akort/*\n!keep.txt\n", WorkDirIgnoreState::NotMatched),
        (".akort/tx/\n", WorkDirIgnoreState::NotMatched),
        // Meant for other files, so the line is added.
        ("*.lock\n!*.lock\n", WorkDirIgnoreState::NotMatched),
    ] {
        assert_eq!(
            classify_work_dir_ignore(text.as_bytes()),
            expected,
            "{text:?}"
        );
    }
}
