use akort_design::ir::{DocumentColorProfile, NodeId, ParseMode};
use akort_design::lang::{AkDesignFormatter, AkDesignParser};
use akort_design::traits::{DesignFormatter, DesignParser};

#[test]
fn format_module_preserves_uses_slots_slot_fills_and_preservation_ref() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let src = r#"
use "components/button" as btn
use "tokens/theme" as theme

design "Modular App" version=1 color-profile=display-p3 {
  preservation ".akdesign/preserved.json"

  component "Card" id="card" w=320 h=200 {
    prop "elevated" type=boolean default=true
    slot "header"
    slot "body" {
      text "Default body" id="card.default-body"
    }
  }

  artboard "Screen" id="screen" w=1440 h=900 {
    instance "Card" id="screen.card" component="card" {
      override "card.default-body" text="Custom"
      slot "body" {
        text "Injected content" id="screen.card.injected"
      }
    }
  }
}
"#;

    let parsed = parser
        .parse(src, ParseMode::Strict)
        .expect("modular file must parse");
    assert_eq!(
        parsed.document.color_profile,
        DocumentColorProfile::DisplayP3
    );
    assert_eq!(
        parsed.preservation_ref.as_deref(),
        Some(".akdesign/preserved.json")
    );
    assert_eq!(parsed.uses.len(), 2);
    assert_eq!(parsed.uses[0].alias, "btn");
    assert_eq!(parsed.uses[1].alias, "theme");

    let card_slots = parsed.slots.get(&NodeId::new("card")).expect("card slots");
    assert_eq!(card_slots.len(), 2);
    assert_eq!(card_slots[0].name, "header");
    assert!(card_slots[0].default_children.is_empty());
    assert_eq!(card_slots[1].name, "body");
    assert_eq!(
        card_slots[1].default_children,
        vec![NodeId::new("card.default-body")]
    );

    let inst_fills = parsed
        .slot_fills
        .get(&NodeId::new("screen.card"))
        .expect("instance slot_fills");
    assert_eq!(inst_fills.len(), 1);
    assert_eq!(inst_fills[0].slot_name, "body");
    assert_eq!(
        inst_fills[0].children,
        vec![NodeId::new("screen.card.injected")]
    );

    let formatted = formatter.format_module(&parsed).unwrap();
    let reparsed = parser
        .parse(&formatted, ParseMode::Strict)
        .expect("formatted module must re-parse");

    assert_eq!(reparsed.document, parsed.document);
    assert_eq!(reparsed.preservation_ref, parsed.preservation_ref);
    assert_eq!(reparsed.slots, parsed.slots);
    assert_eq!(reparsed.slot_fills, parsed.slot_fills);
    assert_eq!(reparsed.uses.len(), parsed.uses.len());
    for (a, b) in reparsed.uses.iter().zip(parsed.uses.iter()) {
        assert_eq!(a.module_path, b.module_path);
        assert_eq!(a.alias, b.alias);
    }
    assert_eq!(formatter.format_module(&reparsed).unwrap(), formatted);
}

#[test]
fn slot_formatting_preserves_interleaved_child_order() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let src = r#"
design "Slot Order" version=1 {
  component "Card" id="card" w=320 h=240 {
    text "Before" id="card.before"
    slot "header"
    slot "body" {
      text "In Slot" id="card.in-slot"
    }
    text "After" id="card.after"
    slot "footer"
  }

  artboard "Screen" id="screen" w=800 h=600 {
    instance "Card" id="screen.card" component="card" {
      text "Lead" id="inst.lead"
      slot "body" {
        text "Injected" id="inst.injected"
      }
      text "Trail" id="inst.trail"
    }
  }
}
"#;

    let parsed = parser
        .parse(src, ParseMode::Strict)
        .expect("interleaved slot document must parse");
    assert_eq!(
        parsed.document.nodes[&NodeId::new("card")].children,
        vec![
            NodeId::new("card.before"),
            NodeId::new("card.in-slot"),
            NodeId::new("card.after"),
        ]
    );
    assert_eq!(
        parsed.document.nodes[&NodeId::new("screen.card")].children,
        vec![
            NodeId::new("inst.lead"),
            NodeId::new("inst.injected"),
            NodeId::new("inst.trail"),
        ]
    );

    let fmt_mod = formatter.format_module(&parsed).unwrap();
    let reparsed_mod = parser
        .parse(&fmt_mod, ParseMode::Strict)
        .expect("format_module output must re-parse");
    assert_eq!(reparsed_mod.document, parsed.document);
    assert_eq!(reparsed_mod.slots, parsed.slots);
    assert_eq!(reparsed_mod.slot_fills, parsed.slot_fills);
    assert_eq!(formatter.format_module(&reparsed_mod).unwrap(), fmt_mod);

    let fmt_doc = formatter.format(&parsed.document);
    let reparsed_doc = parser
        .parse(&fmt_doc, ParseMode::Strict)
        .expect("format output must re-parse");
    assert_eq!(reparsed_doc.document, parsed.document);
    assert_eq!(formatter.format(&reparsed_doc.document), fmt_doc);
}

#[test]
fn slot_formatting_preserves_repeated_slot_boundaries_and_empty_slots() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let src = r#"
design "Repeated Slots" version=1 {
  component "Card" id="card" w=320 h=240 {
    slot "body" {
      text "First" id="card.first"
    }
    slot "mid"
    slot "body" {
      text "Second" id="card.second"
    }
  }

  artboard "Screen" id="screen" w=800 h=600 {
    instance "Card" id="screen.card" component="card" {
      slot "body" {
        text "Fill A" id="inst.first"
      }
      slot "mid"
      slot "body" {
        text "Fill B" id="inst.second"
      }
    }
  }
}
"#;

    let parsed = parser
        .parse(src, ParseMode::Strict)
        .expect("repeated slot blocks must parse");

    let card_slots = &parsed.slots[&NodeId::new("card")];
    assert_eq!(card_slots.len(), 3);
    assert_eq!(card_slots[0].name, "body");
    assert_eq!(
        card_slots[0].default_children,
        vec![NodeId::new("card.first")]
    );
    assert_eq!(card_slots[1].name, "mid");
    assert!(card_slots[1].default_children.is_empty());
    assert_eq!(card_slots[2].name, "body");
    assert_eq!(
        card_slots[2].default_children,
        vec![NodeId::new("card.second")]
    );

    let inst_fills = &parsed.slot_fills[&NodeId::new("screen.card")];
    assert_eq!(inst_fills.len(), 3);
    assert_eq!(inst_fills[0].slot_name, "body");
    assert_eq!(inst_fills[0].children, vec![NodeId::new("inst.first")]);
    assert_eq!(inst_fills[1].slot_name, "mid");
    assert!(inst_fills[1].children.is_empty());
    assert_eq!(inst_fills[2].slot_name, "body");
    assert_eq!(inst_fills[2].children, vec![NodeId::new("inst.second")]);

    let fmt_mod = formatter.format_module(&parsed).unwrap();
    let reparsed = parser
        .parse(&fmt_mod, ParseMode::Strict)
        .expect("formatted repeated slot module must re-parse");
    assert_eq!(reparsed.document, parsed.document);
    assert_eq!(reparsed.slots, parsed.slots);
    assert_eq!(reparsed.slot_fills, parsed.slot_fills);
    assert_eq!(formatter.format_module(&reparsed).unwrap(), fmt_mod);
}

#[test]
fn non_consecutive_and_mixed_loose_slot_children_merge_into_one_block() {
    let parser = AkDesignParser::new();
    let formatter = AkDesignFormatter::new();
    let src = r#"
design "Loose Slots" version=1 {
  component "Card" id="card" w=320 h=240 {
    slot "body"
  }

  artboard "Screen" id="screen" w=800 h=600 {
    instance "Card" id="screen.card" component="card" {
      text "First" id="inst.a" slot="body"
      rect "Sep" id="inst.sep" w=10 h=10
      text "Second" id="inst.b" slot="body"
    }
  }
}
"#;

    let parsed = parser
        .parse(src, ParseMode::Strict)
        .expect("instance with non-consecutive loose slot children must parse");

    let fmt_mod = formatter.format_module(&parsed).unwrap();
    assert_eq!(
        fmt_mod.matches("slot \"body\" {").count(),
        1,
        "format_module must merge loose slot children into one block:\n{fmt_mod}"
    );
    let reparsed_mod = parser
        .parse(&fmt_mod, ParseMode::Strict)
        .expect("formatted loose slot module must strict-reparse");
    let fills = &reparsed_mod.slot_fills[&NodeId::new("screen.card")];
    assert_eq!(fills.len(), 1);
    assert_eq!(fills[0].slot_name, "body");
    assert_eq!(
        fills[0].children,
        vec![NodeId::new("inst.a"), NodeId::new("inst.b")]
    );
    assert_eq!(formatter.format_module(&reparsed_mod).unwrap(), fmt_mod);

    let fmt_doc = formatter.format(&parsed.document);
    assert_eq!(
        fmt_doc.matches("slot \"body\" {").count(),
        1,
        "format(&doc) must merge loose slot children into one block:\n{fmt_doc}"
    );
    let reparsed_doc = parser
        .parse(&fmt_doc, ParseMode::Strict)
        .expect("format(&doc) output must strict-reparse");
    let doc_fills = &reparsed_doc.slot_fills[&NodeId::new("screen.card")];
    assert_eq!(doc_fills.len(), 1);
    assert_eq!(doc_fills[0].slot_name, "body");
    assert_eq!(
        doc_fills[0].children,
        vec![NodeId::new("inst.a"), NodeId::new("inst.b")]
    );
    assert_eq!(formatter.format(&reparsed_doc.document), fmt_doc);

    let mixed_after_src = r#"
design "Mixed Slot After" version=1 {
  component "Card" id="card" w=320 h=240 {
    slot "body"
  }

  artboard "Screen" id="screen" w=800 h=600 {
    instance "Card" id="screen.card" component="card" {
      slot "body" {
        text "Explicit" id="inst.exp"
      }
      rect "Sep" id="inst.sep" w=10 h=10
      text "Loose" id="inst.loose" slot="body"
    }
  }
}
"#;
    let mixed_after = parser
        .parse(mixed_after_src, ParseMode::Strict)
        .expect("mixed explicit + loose slot must parse");
    let mixed_after_fmt = formatter.format_module(&mixed_after).unwrap();
    assert_eq!(
        mixed_after_fmt.matches("slot \"body\" {").count(),
        1,
        "mixed explicit + loose slot must emit one block:\n{mixed_after_fmt}"
    );
    let mixed_after_reparsed = parser
        .parse(&mixed_after_fmt, ParseMode::Strict)
        .expect("formatted mixed explicit + loose slot must strict-reparse");
    let mixed_fills = &mixed_after_reparsed.slot_fills[&NodeId::new("screen.card")];
    assert_eq!(mixed_fills.len(), 1);
    assert_eq!(mixed_fills[0].slot_name, "body");
    assert_eq!(
        mixed_fills[0].children,
        vec![NodeId::new("inst.exp"), NodeId::new("inst.loose")]
    );
    assert_eq!(
        formatter.format_module(&mixed_after_reparsed).unwrap(),
        mixed_after_fmt
    );

    let mixed_before_src = r#"
design "Mixed Slot Before" version=1 {
  component "Card" id="card" w=320 h=240 {
    slot "body"
  }

  artboard "Screen" id="screen" w=800 h=600 {
    instance "Card" id="screen.card" component="card" {
      text "Loose" id="inst.loose" slot="body"
      rect "Sep" id="inst.sep" w=10 h=10
      slot "body" {
        text "Explicit" id="inst.exp"
      }
    }
  }
}
"#;
    let mixed_before = parser
        .parse(mixed_before_src, ParseMode::Strict)
        .expect("mixed loose-then-explicit slot must parse");
    let mixed_before_fmt = formatter.format_module(&mixed_before).unwrap();
    assert_eq!(
        mixed_before_fmt.matches("slot \"body\" {").count(),
        1,
        "mixed loose-then-explicit slot must emit one block:\n{mixed_before_fmt}"
    );
    let mixed_before_reparsed = parser
        .parse(&mixed_before_fmt, ParseMode::Strict)
        .expect("formatted mixed loose-then-explicit slot must strict-reparse");
    let before_fills = &mixed_before_reparsed.slot_fills[&NodeId::new("screen.card")];
    assert_eq!(before_fills.len(), 1);
    assert_eq!(before_fills[0].slot_name, "body");
    assert_eq!(
        before_fills[0].children,
        vec![NodeId::new("inst.loose"), NodeId::new("inst.exp")]
    );
    assert_eq!(
        formatter.format_module(&mixed_before_reparsed).unwrap(),
        mixed_before_fmt
    );

    let empty_then_loose_src = r#"
design "Empty Then Loose" version=1 {
  component "Card" id="card" w=320 h=240 {
    slot "body"
  }

  artboard "Screen" id="screen" w=800 h=600 {
    instance "Card" id="screen.card" component="card" {
      slot "body"
      text "Loose" id="inst.loose" slot="body"
    }
  }
}
"#;
    let empty_then_loose = parser
        .parse(empty_then_loose_src, ParseMode::Strict)
        .expect("empty explicit slot + loose child must parse");
    let empty_then_loose_fmt = formatter.format_module(&empty_then_loose).unwrap();
    let instance_section = empty_then_loose_fmt
        .split("instance \"Card\"")
        .nth(1)
        .expect("formatted output must contain instance Card section");
    assert_eq!(
        instance_section.matches("slot \"body\"").count(),
        1,
        "empty explicit slot + loose child must emit one body slot directive inside instance:\n{instance_section}"
    );
    let empty_then_loose_reparsed = parser
        .parse(&empty_then_loose_fmt, ParseMode::Strict)
        .expect("formatted empty-then-loose slot must strict-reparse");
    let el_fills = &empty_then_loose_reparsed.slot_fills[&NodeId::new("screen.card")];
    assert_eq!(el_fills.len(), 1);
    assert_eq!(el_fills[0].slot_name, "body");
    assert_eq!(el_fills[0].children, vec![NodeId::new("inst.loose")]);
    assert_eq!(
        formatter.format_module(&empty_then_loose_reparsed).unwrap(),
        empty_then_loose_fmt
    );

    let mut mismatched_fill_mod = parser
        .parse(
            r#"
design "Mismatched Explicit Fill Child" version=1 {
  component "Card" id="card" w=320 h=240 {
    slot "body"
  }

  artboard "Screen" id="screen" w=800 h=600 {
    instance "Card" id="screen.card" component="card" {
      text "Loose" id="inst.loose" slot="body"
      text "Other" id="inst.other" slot="other"
    }
  }
}
"#,
            ParseMode::Strict,
        )
        .expect("mismatched fill fixture must parse");
    mismatched_fill_mod.slot_fills.insert(
        NodeId::new("screen.card"),
        vec![akort_design::ir::SlotFill {
            slot_name: "body".to_owned(),
            children: vec![NodeId::new("inst.other")],
        }],
    );
    let mismatched_fmt = formatter.format_module(&mismatched_fill_mod).unwrap();
    let mismatched_inst = mismatched_fmt
        .split("instance \"Card\"")
        .nth(1)
        .expect("instance section present");
    assert_eq!(
        mismatched_inst.matches("slot \"body\" {").count(),
        1,
        "deferred loose child must merge into explicit fill even when explicit child has different slot_name:\n{mismatched_inst}"
    );
    assert!(mismatched_inst.contains("id=\"inst.loose\""));
    assert!(mismatched_inst.contains("id=\"inst.other\""));
    assert!(
        mismatched_inst.contains("slot=\"other\""),
        "child slot_name differing from enclosing fill must be preserved:\n{mismatched_inst}"
    );
    let mismatched_reparsed = parser
        .parse(&mismatched_fmt, ParseMode::Strict)
        .expect("formatted mismatched explicit fill must strict-reparse");
    let mm_fills = &mismatched_reparsed.slot_fills[&NodeId::new("screen.card")];
    assert_eq!(mm_fills.len(), 1);
    assert_eq!(mm_fills[0].slot_name, "body");
    assert_eq!(
        mm_fills[0].children,
        vec![NodeId::new("inst.loose"), NodeId::new("inst.other")]
    );
    assert_eq!(
        mismatched_reparsed.document.nodes[&NodeId::new("inst.other")]
            .slot_name
            .as_deref(),
        Some("other")
    );

    let comp_order_src = r#"
design "Component Loose Order" version=1 {
  component "Card" id="card" w=320 h=240 {
    text "A" id="card.a" slot="body"
    rect "Separator" id="card.sep" w=10 h=10
    text "B" id="card.b" slot="body"
  }
}
"#;
    let comp_order = parser
        .parse(comp_order_src, ParseMode::Strict)
        .expect("component with separated loose slot children must parse");
    for fmt in [
        formatter.format_module(&comp_order).unwrap(),
        formatter.format(&comp_order.document),
    ] {
        let reparsed = parser
            .parse(&fmt, ParseMode::Strict)
            .expect("formatted component loose order must strict-reparse");
        assert_eq!(
            reparsed.document.nodes[&NodeId::new("card")].children,
            vec![
                NodeId::new("card.a"),
                NodeId::new("card.sep"),
                NodeId::new("card.b"),
            ],
            "non-instance component child order must be preserved:\n{fmt}"
        );
    }

    let trailing_empty_plus_loose_src = r#"
design "Trailing Empty Explicit Fill Plus Loose" version=1 {
  component "Card" id="card" w=320 h=240 {
    slot "body"
  }

  artboard "Screen" id="screen" w=800 h=600 {
    instance "Card" id="screen.card" component="card" {
      slot "body" {
        text "First" id="inst.first"
      }
      slot "mid"
      slot "body"
      text "Loose" id="inst.loose" slot="body"
    }
  }
}
"#;
    let trailing_empty = parser
        .parse(trailing_empty_plus_loose_src, ParseMode::Strict)
        .expect("two explicit body fills ending empty plus loose child must parse");
    let trailing_fmt = formatter.format_module(&trailing_empty).unwrap();
    let trailing_inst = trailing_fmt
        .split("instance \"Card\"")
        .nth(1)
        .expect("instance section present");
    assert_eq!(
        trailing_inst.matches("slot \"body\"").count(),
        2,
        "must not emit a 3rd slot \"body\" directive:\n{trailing_inst}"
    );
    assert!(trailing_inst.contains("id=\"inst.first\""));
    assert!(trailing_inst.contains("id=\"inst.loose\""));
    let trailing_reparsed = parser
        .parse(&trailing_fmt, ParseMode::Strict)
        .expect("formatted trailing empty fill + loose must strict-reparse");
    let trailing_fills = &trailing_reparsed.slot_fills[&NodeId::new("screen.card")];
    assert_eq!(trailing_fills.len(), 3);
    assert_eq!(
        trailing_fills[0].children,
        vec![NodeId::new("inst.first"), NodeId::new("inst.loose")]
    );
    assert_eq!(trailing_fills[1].slot_name, "mid");
    assert!(trailing_fills[1].children.is_empty());
    assert_eq!(trailing_fills[2].slot_name, "body");
    assert!(trailing_fills[2].children.is_empty());
}
