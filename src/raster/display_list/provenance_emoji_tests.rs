//! A list says that it asked for an emoji font, wherever in it the emoji lies.
use super::super::record_boolean::test_support::{node, solid};
use super::super::{RecordInputs, ResolvedPaint, record_node_display_list};
use super::*;
use crate::ir::{
    AkDesignDocument, BlendMode, DerivedTextData, DerivedTextGlyph, Effect, EffectKind, NodeKind,
    NodeRecord, PageMeta, Paint, PaintKind, PreservedFigData, PropertyValue, ResolvedView,
    TextData, UnknownPaintRaw, WireGuid,
};
use crate::limits::DesignLimits;
use crate::raster::resolve_standalone_target;
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};

const TEXT: WireGuid = WireGuid {
    session_id: 1,
    local_id: 7,
};
const BOX: [f32; 4] = [10.0, 20.0, 40.0, 30.0];

fn text() -> NodeRecord {
    let mut text = node("text", NodeKind::Text, [1.0, 0.0, 8.0, 8.0], &[]);
    text.wire_guid = Some(TEXT);
    text.fills = vec![solid(1.0)];
    text.text = Some(TextData {
        content: "l".to_owned(),
        ..TextData::default()
    });
    text
}

/// Exports `target` from a page with the first node, where `text` shows this code point as an emoji.
fn export(nodes: Vec<NodeRecord>, target: &str, emoji: Option<u32>) -> DisplayList {
    let glyph = DerivedTextGlyph {
        position_x: Some(1.0),
        position_y: Some(7.0),
        font_size: 6.0,
        first_character: Some(0),
        emoji_code_points: emoji.into_iter().collect(),
        ..DerivedTextGlyph::default()
    };
    let derived = DerivedTextData {
        glyphs: vec![glyph],
        ..DerivedTextData::default()
    };
    let mut preserved = PreservedFigData::default();
    preserved.derived_text.insert(TEXT, derived);
    let doc = AkDesignDocument {
        pages: vec![PageMeta {
            id: NodeId::new("page"),
            name: "page".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![nodes[0].id.clone()],
        }],
        nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
        preserved: Some(preserved.into()),
        ..AkDesignDocument::default()
    };
    let (shaper, icons) = (CosmicTextShaper::new(), LucideIconResolver::new());
    let resolved = ResolvedView {
        stored_geometry: [OccurrenceId::new("text")].into(),
        ..ResolvedView::default()
    };
    let inputs = RecordInputs {
        doc: &doc,
        resolved: &resolved,
        shaper: &shaper,
        icons: &icons,
        prepared: None,
        cosmic_shaper: None,
        limits: DesignLimits::default(),
        budget: RequestMemoryBudget::new(16 * 1024 * 1024),
        emoji: crate::ir::EmojiSource::Auto,
        font_dirs: &[],
    };
    let target = resolve_standalone_target(&doc, &resolved, &NodeId::new(target)).unwrap();
    let recorded = record_node_display_list(inputs, &target, None, Some(1.0));
    recorded.unwrap().0
}

/// One emoji that fonts may have, and a private code point that none has.
const EMOJI: [u32; 2] = [0x1F600, 0xE000];

#[test]
fn an_emoji_in_the_list_is_noted_even_without_a_font() {
    let scene = || {
        let root = node("root", NodeKind::Frame, BOX, &["text"]);
        vec![root, text()]
    };
    for emoji in EMOJI {
        let list = export(scene(), "root", Some(emoji));
        assert!(
            list.uses_emoji_fonts(),
            "{:?} {:?}",
            list.diagnostics,
            list.commands
        );
    }
    assert!(!export(scene(), "root", None).uses_emoji_fonts());
}

#[test]
fn an_emoji_in_a_pattern_cell_is_noted() {
    let object = |entries: Vec<(&str, PropertyValue)>| {
        let entries = entries.into_iter();
        PropertyValue::Object(
            entries
                .map(|(key, value)| (key.to_owned(), value))
                .collect(),
        )
    };
    let id = object(vec![
        ("sessionID", PropertyValue::Uint(1)),
        ("localID", PropertyValue::Uint(2)),
    ]);
    let raw = UnknownPaintRaw::from_metadata(object(vec![("sourceNodeId", id)]));
    let scene = || {
        let mut root = node("root", NodeKind::Rectangle, BOX, &[]);
        root.fills = vec![Paint {
            kind: PaintKind::Pattern { raw: raw.clone() },
            ..solid(0.0)
        }];
        let tile = node("1:2", NodeKind::Frame, [0.0, 0.0, 10.0, 10.0], &["text"]);
        vec![root, tile, text()]
    };
    for emoji in EMOJI {
        let list = export(scene(), "root", Some(emoji));
        assert!(list.uses_emoji_fonts());
        let cells = list.commands.iter().filter_map(|cmd| match cmd {
            PaintCmd::FillPath {
                paint: ResolvedPaint::Pattern { cell, .. },
                ..
            } => Some(cell),
            _ => None,
        });
        let [cell] = cells.collect::<Vec<_>>()[..] else {
            panic!("{:?}", list.commands);
        };
        assert!(cell.list().uses_emoji_fonts());
        assert_eq!(
            (cell.list().nodes(), cell.list().nodes_lost()),
            (&[][..], None)
        );
    }
    assert!(!export(scene(), "root", None).uses_emoji_fonts());
}

#[test]
fn an_emoji_in_the_underlay_is_noted() {
    let scene = || {
        let root = node("root", NodeKind::Frame, BOX, &["text", "glass"]);
        let mut glass = node("glass", NodeKind::Rectangle, [0.0, 0.0, 20.0, 10.0], &[]);
        glass.fills = vec![solid(1.0)];
        glass.effects = vec![Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::BackgroundBlur { radius: 6.0 },
            color_token: None,
        }];
        vec![root, text(), glass]
    };
    for emoji in EMOJI {
        assert!(export(scene(), "glass", Some(emoji)).uses_emoji_fonts());
    }
    assert!(!export(scene(), "glass", None).uses_emoji_fonts());
}
