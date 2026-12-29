//! Provenance, skippable details, catalogue icon, and wire-limit unit tests.

use std::collections::BTreeMap;

use tiny_skia::{PathBuilder, Rect};

use super::nodes::decode_nodes_with_mode;
use super::tests::encode_to_vec;
use super::{
    ListDecodeError, ListEncodeError, Reader, Writer, decode_list, decode_nodes, encode_list,
    encode_nodes,
};
use crate::ir::{
    BlendMode, ColorRgba, ComponentRef, CornerRadii, EffectDetails, EffectKindDetails,
    GradientShape, ImageScaleMode, LetterSpacing, LineHeight, MaskKind, NodeDetails, NodeId,
    NodeKind, OccurrenceId, PaintDetails, PaintKindDetails, SourceSpan, StopDetails, StrokeAlign,
    StrokeCap, StrokeDetails, StrokeJoin, TextAlign, TextAlignVertical, Transform2D,
    TypographyDetails,
};
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::provenance::{MarkedNode, NodeFacts, NodeMarks};
use crate::raster::display_list::{
    DisplayListBuilder, MAX_FRAME_METADATA_BYTES, PaintCmd, PathFillRule,
};
use crate::text_icons::LucideIconResolver;
use crate::traits::IconResolver;

const MIB: usize = 1024 * 1024;
const BIG_LIMIT: usize = 64 * MIB;

#[test]
fn codec_nodes_and_skippable_details_round_trip() {
    let budget = RequestMemoryBudget::new(4 * MIB);
    let metadata = RequestMemoryBudget::new(MAX_FRAME_METADATA_BYTES);
    let mut b = DisplayListBuilder::new([0.0, 0.0, 20.0, 20.0], None, budget.clone()).unwrap();
    b.marks = NodeMarks::new(&metadata);

    let rect = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, 20.0, 20.0).unwrap());
    let path = b.push_tiny_skia_path(&rect).unwrap();

    let root = b.begin_subtree(Some([0.0, 0.0, 20.0, 20.0])).unwrap();
    let mut tokens = BTreeMap::new();
    tokens.insert("fills[0]".to_owned(), "color.primary".to_owned());
    let mut styles = BTreeMap::new();
    styles.insert("fill".to_owned(), "Brand/Blue".to_owned());
    let detail_root = NodeDetails {
        name: "Root Frame".to_owned(),
        kind: NodeKind::Frame,
        opacity: 0.9,
        blend_mode: BlendMode::Normal,
        clips_content: true,
        corner_radii: CornerRadii::uniform(4.0),
        corner_smoothing: 0.6,
        fills: vec![
            PaintDetails {
                visible: true,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                kind: PaintKindDetails::Solid {
                    color: ColorRgba::new(0.2, 0.4, 0.8, 1.0),
                    token: Some("color.primary".to_owned()),
                },
            },
            PaintDetails {
                visible: true,
                opacity: 0.5,
                blend_mode: BlendMode::Multiply,
                kind: PaintKindDetails::Gradient {
                    shape: GradientShape::Angular,
                    stops: vec![StopDetails {
                        position: 0.25,
                        color: ColorRgba::new(1.0, 1.0, 0.0, 1.0),
                        token: None,
                    }],
                    transform: Transform2D::identity(),
                },
            },
            PaintDetails {
                visible: true,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                kind: PaintKindDetails::Image {
                    asset: "abc123".to_owned(),
                    scale_mode: ImageScaleMode::Fill,
                },
            },
            PaintDetails {
                visible: false,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                kind: PaintKindDetails::Video {
                    poster: Some("poster1".to_owned()),
                },
            },
            PaintDetails {
                visible: true,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                kind: PaintKindDetails::Pattern,
            },
            PaintDetails {
                visible: true,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                kind: PaintKindDetails::Custom {
                    name: "NOISE".to_owned(),
                },
            },
        ],
        strokes: vec![StrokeDetails {
            paint: PaintDetails {
                visible: true,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                kind: PaintKindDetails::Solid {
                    color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
                    token: None,
                },
            },
            weight: 1.5,
            align: StrokeAlign::Inside,
            cap: StrokeCap::Diamond,
            join: StrokeJoin::Round,
            dash_pattern: vec![4.0, 2.0],
        }],
        effects: vec![
            EffectDetails {
                visible: true,
                blend_mode: BlendMode::Normal,
                kind: EffectKindDetails::DropShadow {
                    color: ColorRgba::new(0.0, 0.0, 0.0, 0.25),
                    offset: [0.0, 2.0],
                    radius: 4.0,
                    spread: 0.0,
                },
            },
            EffectDetails {
                visible: true,
                blend_mode: BlendMode::Normal,
                kind: EffectKindDetails::InnerShadow {
                    color: ColorRgba::new(1.0, 1.0, 1.0, 0.5),
                    offset: [1.0, 1.0],
                    radius: 2.0,
                    spread: 0.5,
                },
            },
            EffectDetails {
                visible: true,
                blend_mode: BlendMode::Normal,
                kind: EffectKindDetails::LayerBlur { radius: 3.0 },
            },
            EffectDetails {
                visible: true,
                blend_mode: BlendMode::Normal,
                kind: EffectKindDetails::BackgroundBlur { radius: 8.0 },
            },
            EffectDetails {
                visible: true,
                blend_mode: BlendMode::Normal,
                kind: EffectKindDetails::Other {
                    name: "GLASS".to_owned(),
                },
            },
        ],
        typography: Some(TypographyDetails {
            text: "Hello".to_owned(),
            family: "Inter".to_owned(),
            style: "Bold".to_owned(),
            weight: 700,
            italic: true,
            size: 16.0,
            line_height: LineHeight::Percent(120.0),
            letter_spacing: LetterSpacing::Pixels(0.5),
            align: TextAlign::Center,
            align_vertical: TextAlignVertical::Center,
            color: Some(ColorRgba::new(0.1, 0.1, 0.1, 1.0)),
            run_count: 2,
        }),
        tokens,
        styles,
        component: Some(ComponentRef {
            id: NodeId::new("comp.btn"),
            name: "Button".to_owned(),
        }),
        source: Some(SourceSpan {
            file: "ui/button.akdesign".to_owned(),
            start_byte: 10,
            end_byte: 42,
            line: 2,
            col: 5,
        }),
    };
    b.marks.note_node(|| MarkedNode {
        facts: NodeFacts {
            occurrence_id: OccurrenceId::new("root"),
            node_id: NodeId::new("1:1"),
            kind: NodeKind::Icon,
            transform: Transform2D::identity(),
            size: [20.0, 20.0],
            scene_bounds: [0.0, 0.0, 20.0, 20.0],
        },
        details: Some(Box::new(detail_root)),
    });
    b.marks.note_inlined_child(|| MarkedNode {
        facts: NodeFacts {
            occurrence_id: OccurrenceId::new("root/inlined"),
            node_id: NodeId::new("1:2"),
            kind: NodeKind::Rectangle,
            transform: Transform2D::identity(),
            size: [10.0, 10.0],
            scene_bounds: [5.0, 5.0, 15.0, 15.0],
        },
        details: Some(Box::new(NodeDetails {
            name: "Inlined".to_owned(),
            kind: NodeKind::Rectangle,
            ..NodeDetails::default()
        })),
    });
    b.push_cmd(PaintCmd::PushClip {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        inverted: false,
    })
    .unwrap();
    b.push_cmd(PaintCmd::PushMaskGroup {
        kind: MaskKind::Alpha,
        vector_mask: None,
    })
    .unwrap();
    b.marks
        .note_mask(|| (OccurrenceId::new("root/mask"), NodeId::new("1:3")));
    b.push_cmd(PaintCmd::BeginMaskContent).unwrap();
    b.push_cmd(PaintCmd::PopMaskGroup).unwrap();
    b.push_cmd(PaintCmd::PopClip).unwrap();
    b.end_subtree(root).unwrap();

    let original = b.finish();
    let (list_bytes, _) = encode_to_vec(&original);
    let mut node_bytes = Vec::new();
    encode_nodes(&original, &mut Writer::new(&mut node_bytes, BIG_LIMIT)).expect("encode_nodes");

    let mut decoded = decode_list(&list_bytes, &budget).expect("decode_list");
    assert!(decoded.nodes().is_empty());
    let decode_meta = RequestMemoryBudget::new(MAX_FRAME_METADATA_BYTES);
    decode_nodes(&mut decoded, &node_bytes, &decode_meta).expect("decode_nodes");
    assert_eq!(decoded.nodes(), original.nodes());
    assert_eq!(decoded.clip_scopes(), original.clip_scopes());
    assert_eq!(decoded.node_details(), original.node_details());

    // Reader can skip the details section while still recovering the full provenance table.
    let mut skipped = decode_list(&list_bytes, &budget).expect("decode_list");
    decode_nodes_with_mode(&mut skipped, &node_bytes, &decode_meta, false)
        .expect("decode_nodes skipping details");
    assert_eq!(skipped.nodes(), original.nodes());
    assert_eq!(skipped.clip_scopes(), original.clip_scopes());
    assert!(skipped.node_details().is_empty());

    // Tiny metadata budget must fail cleanly without corrupting the list.
    let mut tiny_target = decode_list(&list_bytes, &budget).expect("decode_list");
    let tiny_meta = RequestMemoryBudget::new(64);
    let err = decode_nodes(&mut tiny_target, &node_bytes, &tiny_meta)
        .expect_err("tiny metadata budget must fail");
    assert!(matches!(err, ListDecodeError::Limit(_)));
    assert!(tiny_target.nodes().is_empty());
    assert!(tiny_target.nodes_lost().is_none());
}

#[test]
fn codec_all_catalogue_icons_pass_and_external_href_is_refused() {
    let icons = LucideIconResolver.list_icons();
    assert!(icons.len() >= 105, "expected at least 105 bundled icons");
    let budget = RequestMemoryBudget::new(8 * MIB);

    let mut b = DisplayListBuilder::new([0.0, 0.0, 24.0, 24.0], None, budget.clone()).unwrap();
    for name in &icons {
        let svg = LucideIconResolver
            .resolve_svg(name)
            .expect("listed icon must resolve");
        b.push_cmd(PaintCmd::DrawSvgIcon {
            tinted_svg: svg.to_owned(),
            transform: Transform2D::identity(),
            svg_size: [24.0, 24.0],
            node_size: [24.0, 24.0],
        })
        .unwrap();
    }
    let list = b.finish();
    let (bytes, _) = encode_to_vec(&list);
    let decoded = decode_list(&bytes, &budget).expect("all catalogue icons must decode");
    assert_eq!(decoded.commands.len(), icons.len());

    let hostile_svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><image href="/etc/hostname" width="8" height="8"/></svg>"#;
    let mut hb = DisplayListBuilder::new([0.0, 0.0, 8.0, 8.0], None, budget.clone()).unwrap();
    hb.push_cmd(PaintCmd::DrawSvgIcon {
        tinted_svg: hostile_svg.to_owned(),
        transform: Transform2D::identity(),
        svg_size: [8.0, 8.0],
        node_size: [8.0, 8.0],
    })
    .unwrap();
    let hostile_list = hb.finish();
    let mut out = Vec::new();
    let err = encode_list(&hostile_list, &mut Writer::new(&mut out, BIG_LIMIT))
        .expect_err("external href must be refused by encoder");
    assert_eq!(
        err,
        ListEncodeError::ReadsFiles {
            icon: "/etc/hostname".to_owned()
        }
    );

    let mut safe_b = DisplayListBuilder::new([0.0, 0.0, 8.0, 8.0], None, budget.clone()).unwrap();
    let placeholder = " ".repeat(hostile_svg.len());
    let safe_svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><!--{}--></svg>"#,
        placeholder
    );
    safe_b
        .push_cmd(PaintCmd::DrawSvgIcon {
            tinted_svg: safe_svg.clone(),
            transform: Transform2D::identity(),
            svg_size: [8.0, 8.0],
            node_size: [8.0, 8.0],
        })
        .unwrap();
    let (mut wire, _) = encode_to_vec(&safe_b.finish());
    let pos = wire
        .windows(safe_svg.len())
        .position(|w| w == safe_svg.as_bytes())
        .expect("find svg bytes");
    let padded_hostile = format!(
        "{hostile_svg}{}",
        " ".repeat(safe_svg.len() - hostile_svg.len())
    );
    wire[pos..pos + safe_svg.len()].copy_from_slice(padded_hostile.as_bytes());
    let dec_err = decode_list(&wire, &budget).expect_err("decoder must refuse external href");
    assert!(matches!(dec_err, ListDecodeError::Invalid { .. }));
}

#[test]
fn codec_reader_writer_respects_byte_limit() {
    let mut buf = Vec::new();
    let mut writer = Writer::new(&mut buf, 4);
    writer.write_u32(123).unwrap();
    assert_eq!(
        writer.write_u8(1),
        Err(ListEncodeError::TooLarge { limit: 4 })
    );
    let mut reader = Reader::new(&buf);
    assert_eq!(reader.read_u32().unwrap(), 123);
    assert!(reader.finish().is_ok());
    assert!(matches!(
        reader.read_u8(),
        Err(ListDecodeError::Truncated { at: 4 })
    ));
}
