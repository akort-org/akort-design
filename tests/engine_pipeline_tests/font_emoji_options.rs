use std::fs;
use std::path::{Path, PathBuf};

use akort_design::engine::{DesignEngine, DesignEngineConfig, RenderRequest};
use akort_design::ir::{
    DerivedTextData, DerivedTextGlyph, EmojiSource, NodeId, PreservedFigData, RawBlobRef,
    RenderBackend, WireGuid,
};
use base64::Engine as _;
use tempfile::TempDir;

use crate::common::write_workspace_file;

const PLACEHOLDER_BLOB: u32 = 1658;
const PLAY: [u32; 2] = [0x25B6, 0xFE0F];

fn square_blob([x0, y0, x1, y1]: [f32; 4]) -> RawBlobRef {
    let mut bytes = Vec::new();
    for (command, x, y) in [(1_u8, x0, y0), (2, x1, y0), (2, x1, y1), (2, x0, y1)] {
        bytes.push(command);
        bytes.extend(x.to_le_bytes());
        bytes.extend(y.to_le_bytes());
    }
    bytes.push(0);
    RawBlobRef {
        bytes_b64: base64::engine::general_purpose::STANDARD.encode(&bytes),
        ..RawBlobRef::default()
    }
}

fn write_text_and_emoji_doc(root: &Path) {
    let src = r#"design "FontEmoji" version=1 {
  artboard "Card" id="card" w=160 h=80 fill=#ffffff {
    text "Hello" id="hello" x=8 y=8 w=120 h=24 font="Inter" size=16 color=#000000
    text "▶\uFE0F ▶\uFE0F" id="play" x=8 y=40 w=80 h=28 font="Inter" size=18 color=#000000
  }
}
"#;
    write_workspace_file(root, "doc.akdesign", src.as_bytes());
    let guid = WireGuid::new(1, 42);
    let mut preserved = PreservedFigData::default();
    preserved.source_to_wire.insert(NodeId::new("play"), guid);
    preserved
        .extra_blobs
        .insert(PLACEHOLDER_BLOB, square_blob([0.0, -0.07, 1.0, 0.93]));
    let mk_glyph = |x: f32, fc: u32| DerivedTextGlyph {
        commands_blob: PLACEHOLDER_BLOB,
        position_x: Some(x),
        position_y: Some(20.0),
        rotation: 0.0,
        font_size: 18.0,
        first_character: Some(fc),
        style_id: None,
        emoji_code_points: PLAY.to_vec(),
    };
    preserved.derived_text.insert(
        guid,
        DerivedTextData {
            glyphs: vec![mk_glyph(0.5, 0), mk_glyph(24.5, 3)],
            glyph_blobs: vec![PLACEHOLDER_BLOB],
            ..DerivedTextData::default()
        },
    );
    let envelope = serde_json::to_vec_pretty(&preserved).expect("serialize envelope");
    write_workspace_file(root, "doc.akdesign.fig-envelope.json", &envelope);
}

fn noto_font_file() -> Option<PathBuf> {
    let candidates = [
        "/usr/share/fonts/noto/NotoColorEmoji.ttf",
        "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf",
    ];
    candidates
        .into_iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

#[test]
fn engine_font_dirs_affect_cache_key_and_report_diagnostics_in_build_render_and_svg() {
    let ws = TempDir::new().expect("ws");
    write_text_and_emoji_doc(ws.path());

    let built_in = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts");
    let custom_dir = TempDir::new().expect("custom");
    let mut inter = fs::read(built_in.join("Inter-Regular.ttf")).expect("read inter");
    inter.push(0);
    fs::write(custom_dir.path().join("CustomInter.ttf"), inter).expect("write custom inter");
    let missing_dir = ws.path().join("does-not-exist");

    let default_engine = DesignEngine::new(ws.path()).expect("default engine");
    let (default_art, default_diags) = default_engine
        .compile_to_fig_reported("doc.akdesign", None, None)
        .expect("default compile");
    assert!(
        !default_diags
            .iter()
            .any(|d| d.code == "BuiltInFontReplaced" || d.code == "FontDirUnusable"),
        "{default_diags:?}"
    );

    let custom_cfg = DesignEngineConfig {
        font_dirs: vec![custom_dir.path().to_path_buf(), missing_dir.clone()],
        ..DesignEngineConfig::default()
    };
    let custom_engine = DesignEngine::with_config(ws.path(), custom_cfg).expect("custom engine");
    let (custom_art, custom_diags) = custom_engine
        .compile_to_fig_reported("doc.akdesign", None, None)
        .expect("custom compile");
    assert_ne!(
        default_art.path, custom_art.path,
        "custom font_dirs must use a distinct compile cache key"
    );
    assert!(
        custom_diags.iter().any(|d| d.code == "BuiltInFontReplaced"),
        "{custom_diags:?}"
    );
    assert!(
        custom_diags.iter().any(|d| d.code == "FontDirUnusable"),
        "{custom_diags:?}"
    );

    let svg = custom_engine
        .export_svg("doc.akdesign", Some("card"), None, None)
        .expect("export svg");
    assert!(
        svg.diagnostics
            .iter()
            .any(|d| d.code == "BuiltInFontReplaced"),
        "{:?}",
        svg.diagnostics
    );
    assert!(
        svg.diagnostics.iter().any(|d| d.code == "FontDirUnusable"),
        "{:?}",
        svg.diagnostics
    );

    let rendered = custom_engine
        .render_direct(
            "doc.akdesign",
            Some("card"),
            &RenderRequest {
                backend: RenderBackend::Cpu,
                ..RenderRequest::default()
            },
        )
        .expect("render direct");
    assert!(
        rendered
            .output
            .diagnostics
            .iter()
            .any(|d| d.code == "BuiltInFontReplaced"),
        "{:?}",
        rendered.output.diagnostics
    );
    assert!(
        rendered
            .output
            .diagnostics
            .iter()
            .any(|d| d.code == "FontDirUnusable"),
        "{:?}",
        rendered.output.diagnostics
    );
}

#[test]
fn engine_emoji_choices_never_mix_across_calls_in_same_process() {
    let Some(noto_path) = noto_font_file() else {
        panic!("Noto Color Emoji font file is required for this test");
    };
    let ws = TempDir::new().expect("ws");
    write_text_and_emoji_doc(ws.path());

    let engine = DesignEngine::new(ws.path()).expect("engine");
    let render_with = |emoji: EmojiSource| {
        engine
            .render_direct(
                "doc.akdesign",
                Some("card"),
                &RenderRequest {
                    backend: RenderBackend::Cpu,
                    emoji: Some(emoji),
                    ..RenderRequest::default()
                },
            )
            .expect("render")
    };

    let noto_first = render_with(EmojiSource::Noto);
    assert!(
        !noto_first
            .output
            .diagnostics
            .iter()
            .any(|d| d.code == "EmojiGlyphUnavailable"),
        "{:?}",
        noto_first.output.diagnostics
    );
    let non_apple: Vec<_> = noto_first
        .output
        .diagnostics
        .iter()
        .filter(|d| d.code == "EmojiFontNotFigma")
        .collect();
    assert_eq!(
        non_apple.len(),
        1,
        "non-Apple emoji font diagnostic must appear once per run even with two emoji: {:?}",
        noto_first.output.diagnostics
    );
    assert!(
        non_apple[0].message.contains("Noto Color Emoji"),
        "{:?}",
        non_apple[0]
    );

    let missing_file = ws.path().join("no-such-emoji.ttf");
    let missing_res = render_with(EmojiSource::FontFile(missing_file.clone()));
    assert_ne!(
        missing_res.output.png_sha256, noto_first.output.png_sha256,
        "missing emoji font must not reuse cached Noto output"
    );
    assert!(
        missing_res.output.diagnostics.iter().any(|d| {
            d.code == "EmojiGlyphUnavailable"
                && d.message.contains(&missing_file.display().to_string())
        }),
        "{:?}",
        missing_res.output.diagnostics
    );

    let file_res = render_with(EmojiSource::FontFile(noto_path.clone()));
    assert_eq!(
        file_res.output.png_sha256, noto_first.output.png_sha256,
        "explicit Noto font file should render identical pixels to --emoji noto"
    );
    assert!(
        file_res
            .output
            .diagnostics
            .iter()
            .any(|d| { d.code == "EmojiFontNotFigma" && d.message.contains("Noto Color Emoji") }),
        "{:?}",
        file_res.output.diagnostics
    );

    let apple_res = render_with(EmojiSource::Apple);
    assert_ne!(
        apple_res.output.png_sha256, noto_first.output.png_sha256,
        "missing Apple Color Emoji must not silently fall back to Noto"
    );
    assert!(
        apple_res
            .output
            .diagnostics
            .iter()
            .any(|d| { d.code == "EmojiGlyphUnavailable" && d.message.contains("apple") }),
        "{:?}",
        apple_res.output.diagnostics
    );
}

#[test]
fn authored_text_without_saved_glyphs_honors_emoji_in_direct_and_compiled_render() {
    let _noto_path = noto_font_file().expect("Noto Color Emoji font file required");
    let ws = TempDir::new().expect("ws");
    let src = r#"design "AuthoredEmoji" version=1 {
  artboard "Card" id="card" w=160 h=60 fill=#ffffff {
    text "Go 🚀 ▶\uFE0F" id="msg" x=8 y=16 w=140 h=28 font="Inter" size=18 color=#000000
  }
}
"#;
    write_workspace_file(ws.path(), "authored.akdesign", src.as_bytes());
    let engine = DesignEngine::new(ws.path()).expect("engine");

    for direct in [true, false] {
        let render = |emoji: EmojiSource| {
            let req = RenderRequest {
                backend: RenderBackend::Cpu,
                emoji: Some(emoji),
                ..RenderRequest::default()
            };
            if direct {
                engine
                    .render_direct("authored.akdesign", Some("card"), &req)
                    .expect("render direct")
            } else {
                engine
                    .render("authored.akdesign", Some("card"), &req)
                    .expect("render compiled")
            }
        };

        let noto = render(EmojiSource::Noto);
        assert!(
            !noto
                .output
                .diagnostics
                .iter()
                .any(|d| d.code == "EmojiGlyphUnavailable"),
            "direct={direct}: {:?}",
            noto.output.diagnostics
        );
        let non_figma: Vec<_> = noto
            .output
            .diagnostics
            .iter()
            .filter(|d| d.code == "EmojiFontNotFigma")
            .collect();
        assert_eq!(
            non_figma.len(),
            1,
            "direct={direct}: {:?}",
            noto.output.diagnostics
        );

        let apple = render(EmojiSource::Apple);
        assert_ne!(
            apple.output.png_sha256, noto.output.png_sha256,
            "direct={direct}: --emoji apple must differ from --emoji noto"
        );
        assert!(
            apple
                .output
                .diagnostics
                .iter()
                .any(|d| d.code == "EmojiGlyphUnavailable" && d.message.contains("apple")),
            "direct={direct}: {:?}",
            apple.output.diagnostics
        );
    }
}
