use std::fs;
use std::path::Path;

use akort_design::fixtures;
use akort_design::ir::ParseMode;
use akort_design::lang::lexer::{TokenKind, comment_spans, lex};
use akort_design::lang::{AkDesignFormatter, parse_source};
use akort_design::limits::DesignLimits;
use akort_design::traits::DesignFormatter;

const MODE: ParseMode = ParseMode::LosslessImport;

/// What `fmt` makes of `source`, after a second run that must change nothing.
fn fmt(source: &str) -> String {
    let once = |text: &str| {
        let module = parse_source(text, Some("card.akd"), MODE)
            .unwrap_or_else(|err| panic!("{err}\n{text}"));
        AkDesignFormatter::new()
            .format_source(text, &module, MODE, &DesignLimits::default())
            .unwrap_or_else(|err| panic!("{err}\n{text}"))
    };
    let formatted = once(source);
    assert_eq!(once(&formatted), formatted, "a second run changes {source}");
    formatted
}

fn plain(source: &str) -> String {
    let module = parse_source(source, Some("card.akd"), MODE).unwrap();
    AkDesignFormatter::new().format_module(&module).unwrap()
}

fn comments(source: &str) -> Vec<String> {
    let spans = comment_spans(source, None, &DesignLimits::default()).unwrap();
    let mut own: Vec<String> = spans
        .into_iter()
        .map(|span| source[span].trim_end().to_owned())
        .collect();
    own.sort();
    own
}

#[test]
fn comments_stay_at_the_statement_they_were_written_at() {
    let source = r#"// Copyright

// The card
design "Card" version=1 { // opens
  /* Colours */
  tokens "Theme" modes=[light] {
    // Brand
    color zebra = #ff0000 // red
    color apple = #00ff00 /* green */
    // no more tokens
  }
  page "P" id="p" {
    /* a block
       over two lines */
    frame "Card" id="card" w=10 h=10 { // the body
      fill #ff0000 // base
      fill linear(#000000 0, #ffffff 1) // sheen
      // before the text

      // right before the text
      text "http://x /* no */ // no" id="t" // says it
      // last in the card
    } // card ends
    // last on the page
  }
  // last in the design
} // design ends
// end of file
"#;
    let expected = r#"// Copyright

// The card
design "Card" version=1 { // opens
  /* Colours */
  tokens "Theme" modes=[light] {
    color apple = #00ff00 /* green */
    // Brand
    color zebra = #ff0000 // red
    // no more tokens
  }

  page "P" id="p" {
    /* a block
       over two lines */
    frame "Card" id="card" w=10 h=10 { // the body
      fill #ff0000 // base
      fill linear(#000000 0, #ffffff 1) // sheen
      // before the text

      // right before the text
      text "http://x /* no */ // no" id="t" font="Inter" // says it
      // last in the card
    } // card ends
    // last on the page
  }
  // last in the design
} // design ends
// end of file
"#;
    assert_eq!(fmt(source), expected);
}

#[test]
fn comments_in_a_header_go_above_it() {
    let source = "page \"P\" id=\"p\" {\n// lead\nrect \"R\" // name\n  id=\"r\"\n  // size\n  w=10 /* wide */ h=20\n}\n";
    let expected = "page \"P\" id=\"p\" {\n  // lead\n  // name\n  // size\n  /* wide */\n  rect \"R\" id=\"r\" w=10 h=20\n}\n";
    assert!(fmt(source).contains(expected), "{}", fmt(source));
}

#[test]
fn comments_of_a_line_that_joins_the_header_go_above_the_node() {
    let source = "rect \"R\" id=\"r\" w=1 h=1 {\n  // brand\n  fill #ff0000 // red\n}\n";
    let expected = "  // brand\n  // red\n  rect \"R\" id=\"r\" w=1 h=1 fill=#ff0000\n";
    assert!(fmt(source).contains(expected), "{}", fmt(source));
}

#[test]
fn comments_in_empty_blocks_stay_in_them() {
    let source = "page \"P\" id=\"p\" {\n  // nothing yet\n}\npage \"Q\" id=\"q\" {\n  frame \"F\" id=\"f\" { /* todo */ }\n  instance \"I\" id=\"i\" component=\"c\" {\n    slot \"s\" {\n      // fill me\n    }\n  }\n}\n";
    let out = fmt(source);
    for expected in [
        "page \"P\" id=\"p\" {\n  // nothing yet\n}\n",
        "  frame \"F\" id=\"f\" {\n    /* todo */\n  }\n",
        "    slot \"s\" {\n      // fill me\n    }\n",
    ] {
        assert!(out.contains(expected), "{expected}\n{out}");
    }
}

#[test]
fn comments_move_with_statements_that_are_sorted() {
    let source = "// License\n\n// second\nuse \"b.akd\" as b // b\n// first\nuse \"a.akd\" as a // a\ntokens \"T\" {\n  color x = #fff\n}\n";
    let expected =
        "// License\n\n// first\nuse \"a.akd\" as a // a\n// second\nuse \"b.akd\" as b // b\n";
    assert!(fmt(source).starts_with(expected), "{}", fmt(source));
}

#[test]
fn comments_of_dropped_and_joined_blocks_are_kept() {
    let source = "// none\nstyles {\n  // no style\n}\n// one\ntokens \"T\" {\n  color a = #fff // white\n  // end one\n}\n// two\ntokens \"T\" { // open two\n  color b = #000 // black\n  // end two\n}\n";
    let out = fmt(source);
    assert_eq!(comments(source), comments(&out));
    assert!(out.contains("color a = #ffffff // white\n"), "{out}");
    assert!(out.contains("color b = #000000 // black\n"), "{out}");
}

#[test]
fn a_file_of_comments_keeps_them() {
    let out = fmt("// one\n\n/* two */");
    assert!(out.starts_with("// one\n\n/* two */\n"), "{out}");
}

#[test]
fn windows_line_ends_do_not_change_comments() {
    let source = "// top\r\nrect \"R\" id=\"r\" w=1 h=1 // side\r\n";
    let out = fmt(source);
    assert!(out.contains("  // top\n  rect \"R\" id=\"r\" w=1 h=1 // side\n"));
}

#[test]
fn a_changed_design_is_refused_with_its_place() {
    let source = "// top\nrect \"R\" id=\"r\" w=1 h=1\n";
    let mut module = parse_source(source, Some("card.akd"), MODE).unwrap();
    // NaN equals nothing, so no text can say what this node says.
    module.document.nodes.values_mut().next().unwrap().width = f32::NAN;
    let err = AkDesignFormatter::new()
        .format_source(source, &module, MODE, &DesignLimits::default())
        .unwrap_err()
        .to_string();
    assert!(err.contains("card.akd:"), "{err}");
}

/// Every example in the docs, and every source among the fixtures.
fn samples() -> Vec<String> {
    let mut sources = vec![
        fixtures::minimal_akdesign_source().to_owned(),
        EVERYTHING.to_owned(),
    ];
    let mut dirs = vec![Path::new("tests/fixtures").to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|ext| ext == "akdesign") {
                sources.push(fs::read_to_string(path).unwrap());
            }
        }
    }
    let mut in_docs = 0;
    for entry in fs::read_dir("docs").unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|ext| ext != "md") {
            continue;
        }
        let text = fs::read_to_string(path).unwrap();
        for block in text.split("```akd").skip(1) {
            // Attributes such as `expect-error=` may follow; `akd-fragment` is another language.
            let Some((attributes, block)) = block.split_once('\n') else {
                continue;
            };
            if !attributes.is_empty() && !attributes.starts_with(' ') {
                continue;
            }
            let block = block.split("```").next().unwrap();
            // Some blocks show only a part of a file.
            if parse_source(block, None, MODE).is_ok() {
                in_docs += 1;
                sources.push(block.to_owned());
            }
        }
    }
    assert!(in_docs > 10, "only {in_docs} examples of the docs parse");
    sources
}

#[test]
fn sources_without_comments_are_printed_as_before() {
    for source in samples() {
        let spans = comment_spans(&source, None, &DesignLimits::default()).unwrap();
        let mut bare = source.clone();
        for span in spans.into_iter().rev() {
            bare.replace_range(span, "");
        }
        assert_eq!(fmt(&bare), plain(&bare));
        assert_eq!(comments(&source), comments(&fmt(&source)));
    }
}

#[test]
fn a_comment_in_any_gap_is_kept() {
    for source in samples() {
        let tokens = lex(&source, None).unwrap();
        let meaning = plain(&source);
        let (mut kept, mut tried) = (0, 0);
        // A number and its unit are one value, which nothing can part.
        let is_unit = |idx: usize| {
            idx > 0
                && matches!(tokens[idx - 1].kind, TokenKind::Number(_))
                && tokens[idx - 1].end_byte == tokens[idx].start_byte
        };
        for (nth, comment) in ["/* c */", "// c\n", "\n// c\n\n", "/* c\n c */"]
            .iter()
            .enumerate()
        {
            let mut everywhere = source.clone();
            for (idx, token) in tokens.iter().enumerate().rev() {
                if is_unit(idx) {
                    continue;
                }
                let own = comment.replace('c', &format!("c{idx}"));
                everywhere.insert_str(token.start_byte, &format!(" {own} "));
                // One at a time costs a run each, so one sample and one form per place.
                if source != EVERYTHING || idx % 4 != nth {
                    continue;
                }
                let mut alone = source.clone();
                alone.insert_str(token.start_byte, &format!(" {own} "));
                tried += 1;
                kept += usize::from(is_kept(&alone, &meaning));
            }
            is_kept(&everywhere, &meaning);
        }
        assert!(kept * 100 >= tried * 95, "{kept} of {tried} in {source}");
    }
}

/// `false` if the comment itself changes what the source says.
fn is_kept(source: &str, meaning: &str) -> bool {
    // A theme token ends with its line, so a line break in it can change what is read.
    let is_same = parse_source(source, None, MODE).is_ok() && plain(source) == meaning;
    assert!(is_same || source.contains("theme-override"), "{source}");
    if is_same {
        assert_eq!(comments(source), comments(&fmt(source)), "{source}");
    }
    is_same
}

const EVERYTHING: &str = r##"use "z.akd" as z
use "a.akd"
design "All" version=2 color-profile=display-p3 {
  tokens "T" modes=[light, dark] default=dark {
    color b = #fff dark=#000 description="B"
    space a = 4
  }
  tokens "T" { number c = 1 }
  theme-override "T" mode=dark { a = 8 color b = $x }
  styles {
    text "Body" font="Inter" size=12
    paint "Solid" { fill #fff }
    paint "Many" { fill #fff fill #000 opacity=0.5 }
    effect "Soft" { shadow x=0 y=1 blur=2 spread=0 color=#000 blur 3 }
    grid "Cols" { layout-guide columns count=12 }
  }
  styles {}
  code-connect "card" source="card.rs" component="Card" { prop b = "B" a = "A" }
  page "One" id="one" bg=#fff {
    component "C" id="c" w=10 h=10 {
      prop label type=text default="x"
      slot "body" { rect "Default" id="d" w=1 h=1 }
      slot "empty" {}
      text "Hi" id="hi" { span start=0 end=1 size=20 bind text.color = $b prop-ref characters="label" }
    }
    frame "F" id="f" w=10 h=10 layout=row {
      bind opacity = $a
      mode T = dark
      style custom = @Solid
      export png scale=2
      layout-guide grid size=8
      ruler x=4
      stroke #000 weight=2
      stroke #fff
      mask alpha
      blur 4
      fill #fff
      shadow x=0 y=1 blur=2 spread=0 color=#000
      rect "Loose"
      rect "Loose"
      vector "V" id="v" path="M 0 0 L 4 0 L 4 4" { vertex last cap=round vertex 0 cap=none width-point 0.5 stroke-seed 3 dynamic-stroke frequency=0.3 }
    }
    instance "I" id="i" component="c" {
      slot "body" { rect "Mine" id="m" w=1 h=1 }
      rect "Late" id="late" slot="body" w=1 h=1
      override "hi" text="Yo"
      override "d" { fill #fff }
      override "d" stroke-paints { fill #fff paint #000 }
      override "hi" layer { name="N" gap=2 }
      override "x" = { a: 1, b: [1, 2] }
    }
  }
  internal-components { component "H" id="h" w=1 h=1 }
}
"##;

#[test]
fn a_comment_never_moves_to_another_declaration() {
    let cases = [
        "styles {\n  paint alpha fill=#000 // first\n  paint alpha fill=#fff // last\n}\n",
        "styles {\n  text alpha size=9 // first\n  paint alpha fill=#fff\n}\n",
        "styles {\n  paint alpha {\n    // first\n    fill #000\n  }\n  paint alpha fill=#fff\n}\n",
        "tokens T {\n  color a = #000 // first\n  color a = #fff // last\n}\n",
        "theme-override T mode=dark {\n  color a = #000 // first\n}\ntokens T {\n  color a = #fff\n}\n",
        "rect \"R\" id=\"r\" {\n  bind opacity = $a // first\n  bind opacity = $b // last\n}\n",
        "rect \"R\" id=\"r\" {\n  mode T = dark // first\n  mode T = light\n}\n",
        "code-connect a source=\"a.rs\" // first\ncode-connect a source=\"b.rs\"\n",
        "preservation \"a.json\" // first\npreservation \"b.json\"\n",
    ];
    for source in cases {
        let module = parse_source(source, Some("card.akd"), MODE).unwrap();
        let line = source[..source.find("first").unwrap()].lines().count();
        let result =
            AkDesignFormatter::new().format_source(source, &module, MODE, &DesignLimits::default());
        let err = result.expect_err(source).to_string();
        assert!(err.contains(&format!("card.akd:{line}:")), "{err}");
        // Without its comment the dropped declaration changes nothing.
        let bare = source.replace("// first", "").replace("// last", "");
        assert_eq!(fmt(&bare), plain(&bare));
    }
    let last = "styles {\n  paint alpha fill=#000\n  paint alpha fill=#fff // last\n}\n";
    assert!(fmt(last).contains("paint \"alpha\" fill=#ffffff // last\n"));
    let joined = "tokens T {\n  color a = #000 // light\n}\ntheme-override T mode=dark {\n  color a = #fff /* dark */\n}\n";
    assert_eq!(comments(joined), comments(&fmt(joined)));
}

#[test]
fn a_comment_stays_at_its_own_slot_block() {
    let source = "component \"C\" id=\"c\" {\n  rect \"A\" id=\"a\" slot=\"x\"\n  rect \"M\" id=\"m\"\n  slot \"x\" { // mine\n    rect \"B\" id=\"b\"\n  }\n}\n";
    let out = fmt(source);
    assert!(
        out.contains("slot \"x\" { // mine\n    rect \"B\" id=\"b\""),
        "{out}"
    );
}
