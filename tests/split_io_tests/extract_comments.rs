//! `extract` keeps every comment of the owner file: once, in one of the two files, at its own statement.

use std::collections::BTreeMap;
use std::path::Path;

use akort_design::engine::DesignEngine;
use akort_design::error::DesignError;
use akort_design::lang::lexer::{comment_spans, lex};
use akort_design::limits::DesignLimits;
use tempfile::TempDir;

const PAGE: &str = "pages/main.akd";
const PART: &str = "components/part.akd";
const MANIFEST: &str = "name = \"Comments\"\n";

const DESIGN: &str = r##"// Copyright

// The design
design "D" version=1 { // opens
  // about the connection
  code-connect "title" source="title.rs" component="Title" // connected
  page "Main" id="main" {
    // the board
    artboard "Board" id="board" w=400 h=300 { // the body
      // above the card
      frame "Card" id="card" x=10 y=20 w=200 h=100 { // card opens
        fill #ff0000 // base
        fill linear(#000000 0, #ffffff 1) /* sheen */
        // above the title

        /* right above
           the title */
        text "Title" id="title" fill=#111111 // says it
        rect "Dot" id="dot" /* wide */ w=4 h=4 fill=#222222
        // last in the card
      } // card closes
      // above the next one
      rect "Next" id="next" w=10 h=10 fill=#333333 // next
      // last on the board
    }
  }
  // last in the design
} // design closes
// end of file
"##;

struct Project {
    dir: TempDir,
    engine: DesignEngine,
}

impl Project {
    fn new(files: &[(&str, &str)]) -> Self {
        let dir = TempDir::new().expect("tempdir");
        for (rel, text) in files.iter().chain(&[("akdesign.toml", MANIFEST)]) {
            let path = dir.path().join(rel);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, text).expect("write");
        }
        let engine = DesignEngine::new(dir.path()).expect("engine");
        Self { dir, engine }
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.dir.path().join(rel)).expect("read")
    }

    /// The texts of the owner and of the new component.
    fn extract(&self, node: &str, owner: &str) -> (String, String) {
        let before = comments(&self.read(owner));
        let report = self.engine.extract(node, PART, "Part");
        assert_eq!(report.expect("extract").applied_writes, 2);
        let (owner, part) = (self.read(owner), self.read(PART));
        let mut after = comments(&owner);
        after.extend(comments(&part));
        after.sort();
        assert_eq!(before, after, "{owner}\n{part}");
        (owner, part)
    }

    fn files(&self) -> BTreeMap<String, Vec<u8>> {
        fn walk(dir: &Path, files: &mut BTreeMap<String, Vec<u8>>) {
            for entry in std::fs::read_dir(dir).expect("read dir") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    walk(&path, files);
                } else if path.extension().is_some_and(|ext| ext == "akd") {
                    let text = std::fs::read(&path).expect("read");
                    files.insert(path.display().to_string(), text);
                }
            }
        }
        let mut files = BTreeMap::new();
        walk(self.dir.path(), &mut files);
        files
    }
}

fn comments(text: &str) -> Vec<String> {
    let spans = comment_spans(text, None, &DesignLimits::default()).expect("comments");
    let own = spans.into_iter().map(|span| text[span].trim_end());
    let mut own: Vec<String> = own.map(str::to_owned).collect();
    own.sort();
    own
}

/// The words of `text` without its comments and white space.
fn words(text: &str) -> Vec<String> {
    let tokens = lex(text, None).expect("lex");
    let words = tokens.iter().map(|t| text[t.start_byte..t.end_byte].trim());
    words
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

fn assert_has(text: &str, expected: &[&str]) {
    for part in expected {
        assert!(text.contains(part), "missing:\n{part}\nin:\n{text}");
    }
}

#[test]
fn comments_in_a_container_move_and_all_others_stay() {
    let (owner, part) = Project::new(&[(PAGE, DESIGN)]).extract("card", PAGE);
    assert!(owner.starts_with("// Copyright\n\n"), "{owner}");
    assert_has(
        &owner,
        &[
            "// The design\ndesign \"D\" version=1 { // opens\n",
            "    // the board\n    artboard \"Board\"",
            "{ // the body\n      // above the card\n      instance \"Card\" id=\"card\"",
            "\n      // above the next one\n      rect \"Next\" id=\"next\"",
            " // next\n      // last on the board\n    }\n",
            "  // last in the design\n} // design closes\n// end of file\n",
        ],
    );
    assert_has(
        &part,
        &[
            "// about the connection\n  code-connect \"title\"",
            " // connected\n",
            "component \"Part\" id=\"part\"",
            " { // card opens\n    fill #ff0000 // base\n",
            " /* sheen */\n    // above the title\n\n    /* right above\n           the title */\n    text \"Title\" id=\"title\"",
            " // says it\n    /* wide */\n    rect \"Dot\" id=\"dot\"",
            "    // last in the card\n  } // card closes\n",
        ],
    );
}

#[test]
fn comments_of_a_wrapped_node_go_to_its_content() {
    let (owner, part) = Project::new(&[(PAGE, DESIGN)]).extract("title", PAGE);
    assert_has(
        &owner,
        &[
            "// about the connection\n",
            "        // above the title\n\n        /* right above\n           the title */\n        instance \"Title\" id=\"title\"",
            "// last in the card\n      } // card closes\n",
        ],
    );
    assert_eq!(comments(&part), ["// says it"]);
    let content = part
        .lines()
        .find(|line| line.contains("id=\"part.content\""));
    assert!(content.expect("content").ends_with(" // says it"), "{part}");

    let (_, part) = Project::new(&[(PAGE, DESIGN)]).extract("dot", PAGE);
    assert_eq!(comments(&part), ["/* wide */"]);
    assert_has(&part, &["/* wide */\n    rect \"Dot\" id=\"part.content\""]);
}

const TOKENS: &str = "tokens \"T\" {\n  color ink = #111111\n}\n";
const HOME: &str = r##"// Home file

// inks
use "tokens/tokens.akd" as tokens // all of them
/* top bar */
artboard "Home" id="home" w=400 h=300 {
  // the header
  frame "Header" id="header" w=400 h=40 {
    // the words
    text "Hi" id="title" fill=$tokens.ink // greets
  } // header ends
  // the footer
  rect "Footer" id="footer" w=10 h=10 fill=#333333 // foot
}
// Home ends
"##;
const OTHER: &str = r##"// Other file
artboard "Other" id="other" w=400 h=300 {
  // not this one
  frame "Header" id="header" w=400 h=40 {
    text "Yo" id="title" fill=#111111 // nor this
    rect "Foot" id="footer" w=1 h=1 fill=#111111
  }
}
"##;

#[test]
fn comments_follow_ids_that_several_files_share() {
    let files = [
        ("tokens/tokens.akd", TOKENS),
        ("screens/home.akd", HOME),
        ("screens/other.akd", OTHER),
        (
            "pages/main.akd",
            "use \"screens/home.akd\" as home\nuse \"screens/other.akd\" as other\npage \"Main\" id=\"main\" {}\n",
        ),
    ];
    for is_shared in [true, false] {
        let project = Project::new(if is_shared { &files } else { &files[..2] });
        let node = "screens/home.akd#header";
        let (home, part) = project.extract(node, "screens/home.akd");
        if is_shared {
            assert_eq!(project.read("screens/other.akd"), OTHER);
        }
        assert!(home.starts_with("// Home file\n\n"), "{home}");
        assert_has(
            &home,
            &[
                "// inks\nuse \"tokens/tokens.akd\" as tokens // all of them\n",
                "/* top bar */\nartboard \"Home\"",
                "  // the header\n  instance \"Header\" id=\"header\"",
                "  // the footer\n  rect \"Footer\" id=\"footer\"",
                " // foot\n}\n// Home ends\n",
            ],
        );
        assert_has(
            &part,
            &[
                "  // the words\n  text \"Hi\" id=\"title\"",
                " // greets\n} // header ends\n",
            ],
        );

        let project = Project::new(if is_shared { &files } else { &files[..2] });
        let (home, part) = project.extract("screens/home.akd#title", "screens/home.akd");
        assert_has(
            &home,
            &["    // the words\n    instance \"Hi\" id=\"title\""],
        );
        assert_eq!(comments(&part), ["// greets"]);
    }
}

#[test]
fn an_id_the_component_takes_over_does_not_attract_comments() {
    // The new component gets the id of a node that stays, as only ids in its own file count.
    let home = HOME.replace("id=\"footer\"", "id=\"part\"");
    let files = [
        ("tokens/tokens.akd", TOKENS),
        ("screens/home.akd", home.as_str()),
        ("screens/other.akd", OTHER),
    ];
    let node = "screens/home.akd#header";
    let (home, part) = Project::new(&files).extract(node, "screens/home.akd");
    assert_has(
        &home,
        &["// the footer\n  rect \"Footer\" id=\"part\"", " // foot\n"],
    );
    assert_has(
        &part,
        &["component \"Part\" id=\"part\"", "} // header ends\n"],
    );
}

#[test]
fn a_comment_without_a_place_is_refused_and_nothing_is_written() {
    let lost = "mode T = dark // lost\n        mode T = light\n        fill #ff0000 // base";
    let inside = DESIGN.replace("fill #ff0000 // base", lost);
    let outside = DESIGN.replace(
        "// last on the board\n",
        "frame \"Late\" id=\"late\" w=1 h=1 {\n        mode T = dark // lost\n        mode T = light\n      }\n",
    );
    for source in [inside, outside] {
        assert_ne!(source, DESIGN);
        let project = Project::new(&[(PAGE, &source)]);
        let before = project.files();
        let err = project.engine.extract("card", PART, "Part");
        let err = err.expect_err("a lost comment").to_string();
        let line = source[..source.find("// lost").expect("lost")]
            .lines()
            .count();
        assert!(err.contains(&format!("{PAGE}:{line}:")), "{err}");
        assert!(err.contains("nothing was written"), "{err}");
        assert_eq!(project.files(), before);
    }
}

#[test]
fn an_existing_target_is_refused_and_keeps_its_comments() {
    let part = "// mine\ncomponent \"Part\" id=\"part\" w=1 h=1\n";
    let project = Project::new(&[(PAGE, DESIGN), (PART, part)]);
    let before = project.files();
    let result = project.engine.extract("card", PART, "Part");
    assert!(matches!(result, Err(DesignError::Validation(_))));
    assert_eq!(project.files(), before);
}

#[test]
fn a_comment_in_any_gap_is_kept_and_changes_nothing_else() {
    let mut bare = DESIGN.to_owned();
    let spans = comment_spans(DESIGN, None, &DesignLimits::default()).expect("comments");
    for span in spans.into_iter().rev() {
        bare.replace_range(span, "");
    }
    for node in ["card", "title"] {
        let (bare_owner, bare_part) = Project::new(&[(PAGE, &bare)]).extract(node, PAGE);
        for comment in ["/* c */", "// c\n", "\n// c\n\n", "/* c\n c */"] {
            let mut source = bare.clone();
            for (idx, token) in lex(&bare, None).expect("lex").iter().enumerate().rev() {
                let own = comment.replace('c', &format!("c{idx}"));
                source.insert_str(token.start_byte, &format!(" {own} "));
            }
            let (owner, part) = Project::new(&[(PAGE, &source)]).extract(node, PAGE);
            assert_eq!(words(&owner), words(&bare_owner), "{owner}");
            assert_eq!(words(&part), words(&bare_part), "{part}");
        }
    }
}
