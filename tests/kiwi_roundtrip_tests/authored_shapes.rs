//! Authored shape Kiwi round-trip tests.

use std::collections::BTreeSet;

use akort_design::assets::WorkspaceAssetStore;
use akort_design::engine::DesignEngine;
use akort_design::error::{DesignError, DesignResult};
use akort_design::ir::{
    AkDesignDocument, AssetStore, BlendMode, ColorRgba, CompiledGeometry, FontSpec, LayoutBox,
    NodeId, NodeKind, NodeRecord, OccurrenceId, PageMeta, Paint, PaintKind, PreparedRenderData,
    RgbaImage, SourceId, Stroke, StrokeAlign, StrokeCap, StrokeJoin, TextData, TextStyle,
    VectorData,
};
use akort_design::kiwi::{KiwiFigCompiler, decode_commands_blob};
use akort_design::raster::{RasterOptions, Rasterizer};
use akort_design::text_icons::CosmicTextShaper;
use akort_design::traits::{FigCompiler, TextShaper};
use tempfile::TempDir;

use crate::common::decode_fig_message_parts;

/// Path data that must be refused. Most entries start with a drawable prefix.
const MALFORMED_PATHS: &[&str] = &[
    "garbage",
    "L 10 10",
    "M 0 0 L 10 10 garbage",
    "M 0 0 L 10 0 L 10 10 Z X 4 4",
    "M 0 0 L 10 0 L 10",
    "M 0 0 L 10 0 L 10 10 Z 5",
    "M 0 0 L 10 0 L NaN 10 Z",
    "M 0 0 L 10 0 L inf 10 Z",
    "M 0 0 L 10 0 L 1e39 10 Z",
    "M0 0H30V30Z!!",
    "M0 0H30V",
    "M0 0H30V30,",
    "M0,0,L10,10",
    "M0 0L10,,10",
    "M0 0A5 5 0 2 1 10 10",
    "M3e38 0l3e38 0l0 10z",
];

fn black() -> Paint {
    Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
            token_ref: None,
        },
    }
}

fn doc_with_node(mut node: NodeRecord) -> AkDesignDocument {
    let page_id = NodeId::new("page-1");
    let sid = SourceId::new("shape.node").expect("sid");
    let node_id = NodeId::from(sid.clone());
    node.id = node_id.clone();
    node.source_id = Some(sid);
    node.parent = Some(page_id.clone());
    node.name = "Shape".to_owned();
    let mut doc = AkDesignDocument {
        name: "Authored Shapes".to_owned(),
        version: 1,
        pages: vec![PageMeta {
            id: page_id,
            name: "Page 1".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![node_id.clone()],
        }],
        ..Default::default()
    };
    doc.nodes.insert(node_id, node);
    doc
}

fn vector_doc(vector: VectorData, strokes: Vec<Stroke>) -> AkDesignDocument {
    doc_with_node(NodeRecord {
        kind: NodeKind::Vector,
        width: 30.0,
        height: 30.0,
        fills: vec![black()],
        strokes,
        vector: Some(vector),
        ..Default::default()
    })
}

fn fill_doc(path: &str) -> AkDesignDocument {
    vector_doc(
        VectorData {
            path_commands: vec![path.to_owned()],
            ..Default::default()
        },
        Vec::new(),
    )
}

fn outline_doc(path: &str) -> AkDesignDocument {
    vector_doc(
        VectorData {
            baked_stroke_paths: vec![path.to_owned()],
            ..Default::default()
        },
        vec![stroke()],
    )
}

fn centerline_doc(path: &str) -> AkDesignDocument {
    vector_doc(
        VectorData {
            stroke_path_commands: vec![path.to_owned()],
            ..Default::default()
        },
        vec![stroke()],
    )
}

fn stroke() -> Stroke {
    Stroke {
        paint: black(),
        weight: 2.0,
        align: StrokeAlign::Center,
        cap: StrokeCap::None,
        join: StrokeJoin::Miter,
        miter_limit: 4.0,
        dash_pattern: Vec::new(),
    }
}

fn compile(doc: &AkDesignDocument) -> DesignResult<Vec<u8>> {
    KiwiFigCompiler::new().compile_fig(doc, &AssetStore::new(), None)
}

fn import(fig: &[u8]) -> AkDesignDocument {
    KiwiFigCompiler::new().import_fig(fig).expect("import").0
}

fn shape_node(doc: &AkDesignDocument) -> &NodeRecord {
    doc.nodes
        .values()
        .find(|n| n.name == "Shape")
        .expect("shape node")
}

fn shape_vector(doc: &AkDesignDocument) -> &VectorData {
    shape_node(doc).vector.as_ref().expect("vector data")
}

fn render_shape(doc: &AkDesignDocument) -> RgbaImage {
    let workspace = TempDir::new().expect("workspace");
    let engine = DesignEngine::new(workspace.path()).expect("engine");
    let resolved = engine.resolve_linked_view(doc, None, None).expect("view");
    let assets = WorkspaceAssetStore::new();
    let output = Rasterizer::new_with_cosmic_shaper(
        doc,
        &resolved,
        &assets,
        engine.shaper(),
        engine.icons(),
    )
    .render_node(&shape_node(doc).id, &RasterOptions::default())
    .expect("render");
    assert!(
        !output
            .diagnostics
            .iter()
            .any(|d| d.code == "InvalidVectorPathTruncated"),
        "path was truncated: {:?}",
        output.diagnostics
    );
    output.image
}

/// First and last inked column of every row that has ink, top to bottom.
fn ink_rows(image: &RgbaImage) -> Vec<(usize, usize)> {
    image
        .pixels
        .chunks_exact(image.width as usize * 4)
        .filter_map(|row| {
            let mut inked = row
                .as_chunks::<4>()
                .0
                .iter()
                .enumerate()
                .filter(|(_, px)| px[3] > 128)
                .map(|(x, _)| x);
            let first = inked.next()?;
            Some((first, inked.next_back().unwrap_or(first)))
        })
        .collect()
}

fn commands_bytes(commands: &[(u8, &[f32])]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (cmd, values) in commands {
        bytes.push(*cmd);
        for value in *values {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
    }
    bytes
}

fn assert_malformed(result: DesignResult<Vec<u8>>, role: &str, path: &str) {
    match result {
        Err(DesignError::Validation(message)) => assert!(
            message.contains("malformed SVG path data"),
            "{role} {path:?}: unexpected message {message}"
        ),
        Err(other) => panic!("{role} {path:?}: unexpected error {other}"),
        Ok(_) => panic!("{role} {path:?}: malformed path was exported"),
    }
}

#[test]
fn exported_letter_a_glyph_is_y_up_and_renders_upright() {
    let text = TextData {
        content: "A".to_owned(),
        default_style: TextStyle {
            font: FontSpec {
                family: "Inter".to_owned(),
                style: "Regular".to_owned(),
                weight: 400,
                italic: false,
            },
            font_size: 64.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let shaper = CosmicTextShaper::new();
    let shaped = shaper.shape_text(&text, None, None).expect("shape");
    let (width, height) = (shaped.metrics.width, shaped.metrics.height);
    let doc = doc_with_node(NodeRecord {
        kind: NodeKind::Text,
        width,
        height,
        fills: vec![black()],
        text: Some(text),
        ..Default::default()
    });

    let node_id = shape_node(&doc).id.clone();
    let mut prepared = PreparedRenderData {
        invalidated_nodes: BTreeSet::from([node_id.clone()]),
        ..Default::default()
    };
    for run in &shaped.runs {
        let face = shaper.font_face(&run.face_id).expect("font face");
        prepared.font_faces.insert(run.face_id.clone(), face);
    }
    let occurrence = OccurrenceId::new(node_id.as_str());
    prepared.geometries.insert(
        occurrence.clone(),
        CompiledGeometry {
            node_id: occurrence,
            layout: LayoutBox {
                x: 0.0,
                y: 0.0,
                width,
                height,
                render_x: 0.0,
                render_y: 0.0,
                render_width: width,
                render_height: height,
            },
            derived_text: Some(shaped),
        },
    );
    let fig = KiwiFigCompiler::new()
        .compile_fig(&doc, &AssetStore::new(), Some(&prepared))
        .expect("compile");

    let (_, blobs) = decode_fig_message_parts(&fig);
    let outline = blobs
        .iter()
        .filter_map(|blob| decode_commands_blob(blob))
        .find(|commands| commands.contains(" L "))
        .expect("glyph outline blob");
    let ys: Vec<f32> = outline
        .split_whitespace()
        .filter_map(|token| token.parse::<f32>().ok())
        .skip(1)
        .step_by(2)
        .collect();
    let max_y = ys.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let min_y = ys.iter().copied().fold(f32::INFINITY, f32::min);
    assert!(max_y > 0.5, "cap height must be above baseline: {max_y}");
    assert!(min_y > -0.05, "'A' must not descend: {min_y}");

    // An upright "A" is narrow at its apex and wide at its feet.
    let rows = ink_rows(&render_shape(&import(&fig)));
    let (first, last) = (rows.first().expect("ink"), rows.last().expect("ink"));
    let (top, bottom) = (first.1 - first.0, last.1 - last.0);
    assert!(top * 2 < bottom, "top={top} bottom={bottom}");
}

#[test]
fn non_canonical_fill_paths_encode_exact_segments() {
    for (path, expected) in [
        ("M0 0H30V30Z", "M 0 0 L 30 0 L 30 30 Z"),
        ("M0,0 L30,0,30,30 Z", "M 0 0 L 30 0 L 30 30 Z"),
        ("m5 5l20 0l0 20z", "M 5 5 L 25 5 L 25 25 Z"),
        ("m 5 5 l 20 0 l 0 20 z", "M 5 5 L 25 5 L 25 25 Z"),
        ("M0 0 10 0 10 10z", "M 0 0 L 10 0 L 10 10 Z"),
        (
            "M0 0h20v20h-20zm5 5h10v10h-10z",
            "M 0 0 L 20 0 L 20 20 L 0 20 Z M 5 5 L 15 5 L 15 15 L 5 15 Z",
        ),
        (
            "M0 10Q10 0 20 10T30 10",
            "M 0 10 Q 10 0 20 10 Q 30 20 30 10",
        ),
        (
            "M0 10c0 10 10 10 10 0s10-10 10 0",
            "M 0 10 C 0 20 10 20 10 10 C 10 0 20 0 20 10",
        ),
    ] {
        let imported = import(&compile(&fill_doc(path)).expect("compile"));
        assert_eq!(shape_vector(&imported).path_commands, [expected], "{path}");
    }
}

#[test]
fn non_canonical_fill_paths_render_the_same_after_round_trip() {
    for path in [
        "M0 0H30V30Z",
        "M0,0,30,0,30,30Z",
        "m2 2l20 0l0 20z",
        "m2 2h20v20h-20z",
        "M0 15c0-10 10-10 15 0s10 10 15 0v15h-30z",
        "M0 15q7-15 15 0t15 0v15h-30z",
        "M0 15C0 5 10 5 15 15S25 25 30 15V30H0Z",
        "M0 15Q7 0 15 15T30 15V30H0Z",
        "M5 15A10 10 0 0 1 25 15Z",
        "M5 15a10 10 0 1 0 20 0a10 10 0 1 0-20 0z",
        "M0 0h10v10h-10zM15 15h10v10h-10z",
    ] {
        let doc = fill_doc(path);
        let direct = render_shape(&doc);
        let round_trip = render_shape(&import(&compile(&doc).expect("compile")));
        assert!(!ink_rows(&direct).is_empty(), "{path}: nothing drawn");
        assert_eq!(
            (direct.width, direct.height),
            (round_trip.width, round_trip.height),
            "{path}"
        );
        assert!(direct.pixels == round_trip.pixels, "{path}: pixels differ");
    }
}

#[test]
fn canonical_paths_encode_to_the_same_bytes() {
    let line_tri: &[(u8, &[f32])] = &[
        (1, &[0.0, -0.0]),
        (2, &[30.5, 0.1]),
        (2, &[1e-7, 30.0]),
        (0, &[]),
    ];
    let curves: &[(u8, &[f32])] = &[
        (1, &[1.0, 2.0]),
        (3, &[3.0, 4.0, 5.0, 6.0]),
        (4, &[7.0, 8.0, 9.0, 10.0, 11.0, 12.0]),
        (0, &[]),
        (1, &[13.0, 14.0]),
        (2, &[15.0, 16.0]),
    ];
    for (path, commands) in [
        ("M 0 -0 L 30.5 0.1 L 0.0000001 30 Z", line_tri),
        ("M 1 2 Q 3 4 5 6 C 7 8 9 10 11 12 Z M 13 14 L 15 16", curves),
    ] {
        let expected = commands_bytes(commands);
        for doc in [fill_doc(path), outline_doc(path)] {
            let (_, blobs) = decode_fig_message_parts(&compile(&doc).expect("compile"));
            assert!(blobs.contains(&expected), "{path}: bytes changed");
        }
    }
}

#[test]
fn compact_outline_and_centerline_match_their_canonical_form() {
    let baked = |doc: AkDesignDocument| {
        let imported = import(&compile(&doc).expect("compile"));
        shape_vector(&imported).baked_stroke_paths.clone()
    };
    let (compact, canonical) = ("M5 5h20v20", "M 5 5 L 25 5 L 25 25");
    assert_eq!(baked(outline_doc(compact)), [canonical]);

    let centerline = baked(centerline_doc(canonical));
    assert_eq!(centerline.len(), 1);
    assert_eq!(baked(centerline_doc(compact)), centerline);
}

#[test]
fn malformed_paths_are_rejected_for_every_geometry_role() {
    for path in MALFORMED_PATHS {
        assert_malformed(compile(&fill_doc(path)), "fill", path);
        assert_malformed(compile(&outline_doc(path)), "outline", path);
        assert_malformed(compile(&centerline_doc(path)), "centerline", path);
    }
}

#[test]
fn text_span_keeps_explicit_paint_when_node_fill_is_hidden_translucent_or_layered() {
    use akort_design::ir::TextRun;

    let red = ColorRgba::new(1.0, 0.0, 0.0, 1.0);
    let blue = ColorRgba::new(0.0, 0.0, 1.0, 1.0);
    let make_paint = |color: ColorRgba, visible: bool, opacity: f32| Paint {
        visible,
        opacity,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color,
            token_ref: None,
        },
    };

    for (label, fills) in [
        ("hidden", vec![make_paint(red, false, 1.0)]),
        ("translucent", vec![make_paint(red, true, 0.2)]),
        (
            "layered",
            vec![make_paint(red, true, 1.0), make_paint(blue, true, 0.5)],
        ),
    ] {
        for (color_tag, default_color) in [("none", None), ("same_color", Some(red))] {
            let case_label = format!("{label}/{color_tag}");
            let mut doc = AkDesignDocument {
                name: format!("Span-{label}-{color_tag}"),
                version: 1,
                pages: vec![PageMeta {
                    id: NodeId::new("page"),
                    name: "P".to_owned(),
                    background: None,
                    background_token: None,
                    root_children: vec![NodeId::new("art")],
                }],
                ..AkDesignDocument::default()
            };
            let art = NodeRecord {
                id: NodeId::new("art"),
                kind: NodeKind::Frame,
                is_artboard: true,
                name: "Art".to_owned(),
                width: 120.0,
                height: 40.0,
                fills: vec![make_paint(ColorRgba::new(1.0, 1.0, 1.0, 1.0), true, 1.0)],
                children: vec![NodeId::new("txt")],
                ..NodeRecord::default()
            };
            let txt = NodeRecord {
                id: NodeId::new("txt"),
                parent: Some(NodeId::new("art")),
                kind: NodeKind::Text,
                name: "Txt".to_owned(),
                width: 100.0,
                height: 30.0,
                fills: fills.clone(),
                text: Some(TextData {
                    content: "Hello".to_owned(),
                    default_style: TextStyle {
                        font: FontSpec::default(),
                        font_size: 20.0,
                        color: default_color,
                        ..TextStyle::default()
                    },
                    runs: vec![TextRun {
                        start: 0,
                        end: 5,
                        style: TextStyle {
                            font: FontSpec::default(),
                            font_size: 20.0,
                            color: Some(red),
                            ..TextStyle::default()
                        },
                    }],
                    ..TextData::default()
                }),
                ..NodeRecord::default()
            };
            doc.nodes.insert(art.id.clone(), art);
            doc.nodes.insert(txt.id.clone(), txt);

            let compiled = compile(&doc).expect("compile");
            let imported = import(&compiled);
            let imported_txt = imported
                .nodes
                .values()
                .find(|n| n.kind == NodeKind::Text)
                .expect("imported text");
            let run = imported_txt
                .text
                .as_ref()
                .and_then(|t| t.runs.first())
                .expect("imported span run");
            let expected_run_color = if default_color.is_none() {
                Some(red)
            } else {
                None
            };
            assert_eq!(
                run.style.color, expected_run_color,
                "{case_label}: unexpected span paint on .fig round-trip"
            );
            assert_eq!(
                imported_txt
                    .text
                    .as_ref()
                    .and_then(|t| t.default_style.color),
                None,
                "{case_label}: non-plain node fill must not mirror into default_style.color"
            );

            let render_art = |d: &AkDesignDocument| {
                let dir = TempDir::new().expect("tempdir");
                let engine = DesignEngine::new(dir.path()).expect("engine");
                let resolved = engine.resolve_linked_view(d, None, None).expect("resolve");
                let assets = WorkspaceAssetStore::new();
                let art_id = d
                    .nodes
                    .values()
                    .find(|n| n.name == "Art")
                    .expect("art")
                    .id
                    .clone();
                Rasterizer::new_with_cosmic_shaper(
                    d,
                    &resolved,
                    &assets,
                    engine.shaper(),
                    engine.icons(),
                )
                .render_node(&art_id, &RasterOptions::default())
                .expect("render")
                .image
            };
            let direct_img = render_art(&doc);
            let round_trip_img = render_art(&imported);
            let red_px = |img: &RgbaImage| {
                img.pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|px| px[0] > 180 && px[1] < 100 && px[2] < 100)
                    .count()
            };
            if default_color.is_none() {
                assert!(
                    red_px(&direct_img) > 0,
                    "{case_label}: direct render must draw visible red span ink"
                );
            } else if label == "hidden" {
                assert_eq!(
                    red_px(&direct_img),
                    0,
                    "{case_label}: span matching default_style.color inherits hidden node fill"
                );
            }
            let diff_px = direct_img
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .zip(round_trip_img.pixels.as_chunks::<4>().0.iter())
                .filter(|(a, b)| a != b)
                .count();
            assert_eq!(
                diff_px,
                0,
                "{case_label}: direct vs .fig round-trip span pixels differ (direct red={}, rt red={})",
                red_px(&direct_img),
                red_px(&round_trip_img)
            );
        }
    }

    // Token vs literal mismatch (and matching token pair) with hidden node fill must agree
    // between direct render and `.fig` round-trip.
    use akort_design::ir::{
        VariableCollection, VariableDef, VariableMode, VariableType, VariableValue,
    };
    use std::collections::BTreeMap;
    for (case_label, default_color, default_tok, span_color, span_tok, expect_visible) in [
        (
            "literal_default_vs_token_span",
            Some(red),
            None,
            None,
            Some("$T.ink"),
            true,
        ),
        (
            "token_default_vs_literal_span",
            None,
            Some("$T.ink"),
            Some(red),
            None,
            true,
        ),
        (
            "matching_token_default_and_span",
            None,
            Some("$T.ink"),
            None,
            Some("$ink"),
            false,
        ),
    ] {
        let mut doc = AkDesignDocument {
            name: format!("SpanTok-{case_label}"),
            version: 1,
            pages: vec![PageMeta {
                id: NodeId::new("page"),
                name: "P".to_owned(),
                background: None,
                background_token: None,
                root_children: vec![NodeId::new("art")],
            }],
            collections: BTreeMap::from([(
                "T".to_owned(),
                VariableCollection {
                    name: "T".to_owned(),
                    default_mode: "default".to_owned(),
                    modes: vec![VariableMode {
                        id: "default".to_owned(),
                        name: "Default".to_owned(),
                    }],
                    variables: BTreeMap::from([(
                        "ink".to_owned(),
                        VariableDef {
                            name: "ink".to_owned(),
                            var_type: VariableType::Color,
                            values_by_mode: BTreeMap::from([(
                                "default".to_owned(),
                                VariableValue::Color(red),
                            )]),
                            description: None,
                            semantic: None,
                            usage: None,
                        },
                    )]),
                },
            )]),
            ..AkDesignDocument::default()
        };
        let art = NodeRecord {
            id: NodeId::new("art"),
            kind: NodeKind::Frame,
            is_artboard: true,
            name: "Art".to_owned(),
            width: 120.0,
            height: 40.0,
            fills: vec![make_paint(ColorRgba::new(1.0, 1.0, 1.0, 1.0), true, 1.0)],
            children: vec![NodeId::new("txt")],
            ..NodeRecord::default()
        };
        let txt = NodeRecord {
            id: NodeId::new("txt"),
            parent: Some(NodeId::new("art")),
            kind: NodeKind::Text,
            name: "Txt".to_owned(),
            width: 100.0,
            height: 30.0,
            fills: vec![make_paint(red, false, 1.0)],
            text: Some(TextData {
                content: "Hello".to_owned(),
                default_style: TextStyle {
                    font: FontSpec::default(),
                    font_size: 20.0,
                    color: default_color,
                    color_token: default_tok.map(str::to_owned),
                    ..TextStyle::default()
                },
                runs: vec![TextRun {
                    start: 0,
                    end: 5,
                    style: TextStyle {
                        font: FontSpec::default(),
                        font_size: 20.0,
                        color: span_color,
                        color_token: span_tok.map(str::to_owned),
                        ..TextStyle::default()
                    },
                }],
                ..TextData::default()
            }),
            ..NodeRecord::default()
        };
        doc.nodes.insert(art.id.clone(), art);
        doc.nodes.insert(txt.id.clone(), txt);

        let imported = import(&compile(&doc).expect("compile"));
        let render_art = |d: &AkDesignDocument| {
            let dir = TempDir::new().expect("tempdir");
            let engine = DesignEngine::new(dir.path()).expect("engine");
            let resolved = engine.resolve_linked_view(d, None, None).expect("resolve");
            let assets = WorkspaceAssetStore::new();
            let art_id = d
                .nodes
                .values()
                .find(|n| n.name == "Art")
                .expect("art")
                .id
                .clone();
            Rasterizer::new_with_cosmic_shaper(
                d,
                &resolved,
                &assets,
                engine.shaper(),
                engine.icons(),
            )
            .render_node(&art_id, &RasterOptions::default())
            .expect("render")
            .image
        };
        let direct_img = render_art(&doc);
        let round_trip_img = render_art(&imported);
        let red_px = |img: &RgbaImage| {
            img.pixels
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[0] > 180 && px[1] < 100 && px[2] < 100)
                .count()
        };
        if expect_visible {
            assert!(
                red_px(&direct_img) > 0,
                "{case_label}: direct render must draw visible red span ink"
            );
        } else {
            assert_eq!(
                red_px(&direct_img),
                0,
                "{case_label}: matching token span must inherit hidden node fill"
            );
        }
        let diff_px = direct_img
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(round_trip_img.pixels.as_chunks::<4>().0.iter())
            .filter(|(a, b)| a != b)
            .count();
        assert_eq!(
            diff_px,
            0,
            "{case_label}: direct vs .fig round-trip span pixels differ (direct red={}, rt red={})",
            red_px(&direct_img),
            red_px(&round_trip_img)
        );
    }
}
