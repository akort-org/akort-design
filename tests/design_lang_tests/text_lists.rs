//! The list of each line of a text.

use akort_design::error::DesignResult;
use akort_design::ir::{AkDesignDocument, LineList, ListStyle, NodeId, ParseMode};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::traits::{DesignFormatter, DesignParser};

fn try_parse(attrs: &str) -> DesignResult<AkDesignDocument> {
    let source = format!(
        "design \"T\" version=1 {{\n  page \"P\" id=\"p\" {{\n    text \"a\\nb\\u{{2028}}c\\nd\" id=\"t\" {attrs}\n  }}\n}}\n"
    );
    let module = AkDesignParser::new().parse(&source, ParseMode::Strict)?;
    Ok(module.document)
}

/// The list that `attrs` give, and how it is written.
fn read(attrs: &str) -> (Vec<LineList>, String) {
    let doc = try_parse(attrs).unwrap_or_else(|err| panic!("{attrs}: {err}"));
    let list = doc.nodes[&NodeId::new("t")].text.as_ref().expect("text");
    let text = AkDesignFormatter::new().format(&doc);
    let again = AkDesignParser::new().parse(&text, ParseMode::Strict);
    let again = again.expect("written text").document;
    assert_eq!(AkDesignFormatter::new().format(&again), text);
    let written = text.split_once(" list=").map_or("", |(_, rest)| rest);
    let end = written.find(if written.starts_with('[') { ']' } else { '\n' });
    let written = &written[..end.map_or(0, |end| end + usize::from(written.starts_with('[')))];
    let written = written.split(" max-lines").next().unwrap_or_default();
    (list.list.clone(), written.to_owned())
}

#[test]
fn a_list_is_one_word_or_one_entry_for_each_line() {
    let item = |style, level| LineList { style, level };
    let (bullet, plain) = (item(ListStyle::Unordered, 1), LineList::default());
    let second = item(ListStyle::Ordered, 2);
    for (attrs, list, written) in [
        ("", vec![], ""),
        ("list=none", vec![], ""),
        ("list=unordered", vec![bullet], "unordered"),
        (
            "list=[unordered, unordered, unordered]",
            vec![bullet],
            "unordered",
        ),
        (
            "list=[none, unordered]",
            vec![plain, bullet],
            "[none, unordered]",
        ),
        (
            "list=[none, unordered 1, unordered]",
            vec![plain, bullet],
            "[none, unordered]",
        ),
        ("list=[ordered 2]", vec![second], "[ordered 2]"),
        (
            "list=[unordered, ordered 2, none]",
            vec![bullet, second, plain],
            "[unordered, ordered 2, none]",
        ),
    ] {
        assert_eq!(read(attrs), (list, written.to_owned()), "{attrs}");
    }
}

#[test]
fn a_wrong_entry_names_its_line() {
    for (attrs, message) in [
        ("list=[none, dots]", "unknown list style `dots` for line 2"),
        ("list=[none, unordered 0]", "list level 0 of line 2"),
        ("list=[none, unordered 300]", "list level 300 of line 2"),
        (
            "list=[none, none, none, ordered]",
            "line 4, but the text has 3",
        ),
    ] {
        let err = try_parse(attrs).expect_err(attrs).to_string();
        assert!(err.contains(message), "{attrs}: {err}");
    }
}
