use super::*;

/// The ids that `text` states after `word`, in order.
fn ids<'a>(text: &'a str, word: &str) -> Vec<&'a str> {
    let lines = text.lines().filter(|line| line.trim().starts_with(word));
    let id = |line: &'a str| line.split(" id=\"").nth(1)?.split('"').next();
    lines.filter_map(id).collect()
}

#[test]
fn pages_and_nodes_keep_the_ids_of_the_text() {
    let source = r##"design "D" version=1 {
  page "First" id="first.page" {
    rect "A" id="a" x=0 y=0 w=10 h=10 fill=#ff0000
  }
  page "Second" id="second" {
    rect "B" id="b" x=0 y=0 w=10 h=10 fill=#ff0000
  }
}
"##;
    let text = text_of(&compile(source));
    assert_eq!(ids(&text, "page "), ["first.page", "second"]);
    assert_eq!(ids(&text, "rect "), ["a", "b"]);
    assert_eq!(text_of(&compile(&text)), text);
}

#[test]
fn a_design_without_a_page_stays_the_same() {
    let text = text_of(&compile(
        "design \"D\" version=1 {\n  rect \"A\" id=\"a\" x=0 y=0 w=10 h=10 fill=#ff0000\n}\n",
    ));
    assert_eq!(text_of(&compile(&text)), text);
}

#[test]
fn numbers_of_an_import_stay_without_its_envelope() {
    let source = r##"design "D" version=1 {
  page "First" id="7:1" {
    rect "A" id="7:42" x=0 y=0 w=10 h=10 fill=#ff0000
  }
}
"##;
    let text = text_of(&compile(source));
    assert_eq!(ids(&text, "page "), ["7:1"]);
    assert_eq!(ids(&text, "rect "), ["7:42"]);
}
