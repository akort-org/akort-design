use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use akort_design::ir::{
    DerivedTextData, DerivedTextGlyph, NodeId, PreservedFigData, RawBlobRef, WireGuid,
};
use base64::Engine as _;
use serde_json::Value;
use tempfile::TempDir;

use super::{AKORT_BIN, CMD_TIMEOUT, run_akort_ok, run_bounded, write_file};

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

fn write_doc_with_text_and_emoji(root: &Path) {
    let src = r#"design "CliFontEmoji" version=1 {
  artboard "Card" id="card" w=160 h=80 fill=#ffffff {
    text "Hello" id="hello" x=8 y=8 w=120 h=24 font="Inter" size=16 color=#000000
    text "▶\uFE0F Play" id="play" x=8 y=40 w=80 h=28 font="Inter" size=18 color=#000000
  }
}
"#;
    write_file(root, "doc.akdesign", src.as_bytes());
    let guid = WireGuid::new(1, 42);
    let mut preserved = PreservedFigData::default();
    preserved.source_to_wire.insert(NodeId::new("play"), guid);
    preserved
        .extra_blobs
        .insert(PLACEHOLDER_BLOB, square_blob([0.0, -0.07, 1.0, 0.93]));
    preserved.derived_text.insert(
        guid,
        DerivedTextData {
            glyphs: vec![DerivedTextGlyph {
                commands_blob: PLACEHOLDER_BLOB,
                position_x: Some(0.5),
                position_y: Some(20.0),
                rotation: 0.0,
                font_size: 18.0,
                first_character: Some(0),
                style_id: None,
                emoji_code_points: PLAY.to_vec(),
            }],
            glyph_blobs: vec![PLACEHOLDER_BLOB],
            ..DerivedTextData::default()
        },
    );
    let env_json = serde_json::to_vec_pretty(&preserved).expect("serialize envelope");
    write_file(root, "doc.akdesign.fig-envelope.json", &env_json);
}

fn noto_font_file() -> Option<PathBuf> {
    [
        "/usr/share/fonts/noto/NotoColorEmoji.ttf",
        "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf",
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|p| p.is_file())
}

#[test]
fn cli_font_dir_is_repeatable_precedes_env_and_works_on_render_svg_and_build() {
    let ws = TempDir::new().expect("ws");
    write_doc_with_text_and_emoji(ws.path());

    let built_in = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts");
    let cli_dir = TempDir::new().expect("cli_dir");
    let env_dir = TempDir::new().expect("env_dir");
    let mut cli_inter = fs::read(built_in.join("Inter-Regular.ttf")).expect("read inter");
    cli_inter.push(1);
    fs::write(cli_dir.path().join("CliInter.ttf"), cli_inter).expect("write cli inter");
    let mut env_inter = fs::read(built_in.join("Inter-Regular.ttf")).expect("read inter");
    env_inter.push(2);
    fs::write(env_dir.path().join("EnvInter.ttf"), env_inter).expect("write env inter");
    let missing_dir = ws.path().join("missing-fonts");

    let run = |args: &[&str]| {
        let mut cmd = Command::new(AKORT_BIN);
        cmd.current_dir(ws.path())
            .env("OPENPENCIL_FONT_DIRS", env_dir.path())
            .args(args);
        run_bounded(cmd, CMD_TIMEOUT, "akort-design font-dir")
    };

    let build_out = run(&[
        "build",
        "doc.akdesign",
        "--font-dir",
        cli_dir.path().to_str().unwrap(),
        "--font-dir",
        missing_dir.to_str().unwrap(),
        "--json",
    ]);
    assert!(build_out.status.success(), "stderr={}", build_out.stderr);
    let build_json: Value = serde_json::from_str(&build_out.stdout).expect("build json");
    let diags = build_json["diagnostics"].as_array().expect("diagnostics");
    assert!(
        diags.iter().any(|d| {
            d["code"] == "BuiltInFontReplaced"
                && d["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("CliInter.ttf"))
        }),
        "CLI --font-dir must precede OPENPENCIL_FONT_DIRS: {diags:?}"
    );
    assert!(
        diags.iter().any(|d| d["code"] == "FontDirUnusable"),
        "{diags:?}"
    );

    let svg_out = run(&[
        "render",
        "doc.akdesign",
        "--node",
        "card",
        "-f",
        "svg",
        "--font-dir",
        cli_dir.path().to_str().unwrap(),
        "--font-dir",
        missing_dir.to_str().unwrap(),
        "--json",
    ]);
    assert!(svg_out.status.success(), "stderr={}", svg_out.stderr);
    let svg_json: Value = serde_json::from_str(&svg_out.stdout).expect("svg json");
    let svg_diags = svg_json["diagnostics"].as_array().expect("svg diagnostics");
    assert!(
        svg_diags.iter().any(|d| d["code"] == "BuiltInFontReplaced"),
        "{svg_diags:?}"
    );
    assert!(
        svg_diags.iter().any(|d| d["code"] == "FontDirUnusable"),
        "{svg_diags:?}"
    );

    let png_out = run(&[
        "render",
        "doc.akdesign",
        "--direct",
        "--node",
        "card",
        "--backend",
        "cpu",
        "--font-dir",
        cli_dir.path().to_str().unwrap(),
        "-o",
        "out.png",
        "--json",
    ]);
    assert!(png_out.status.success(), "stderr={}", png_out.stderr);
    let png_json: Value = serde_json::from_str(&png_out.stdout).expect("png json");
    let png_diags = png_json["diagnostics"].as_array().expect("png diagnostics");
    assert!(
        png_diags.iter().any(|d| {
            d["code"] == "BuiltInFontReplaced"
                && d["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("CliInter.ttf"))
        }),
        "{png_diags:?}"
    );
}

#[test]
fn cli_emoji_flag_selects_source_reports_diagnostics_and_rejects_invalid_combos() {
    let noto = noto_font_file().expect("Noto Color Emoji installed");
    let ws = TempDir::new().expect("ws");
    write_doc_with_text_and_emoji(ws.path());

    let render_json = |extra: &[&str]| -> Value {
        let mut cmd = Command::new(AKORT_BIN);
        cmd.current_dir(ws.path())
            .args([
                "render",
                "doc.akdesign",
                "--direct",
                "--node",
                "card",
                "--backend",
                "cpu",
                "--json",
            ])
            .args(extra);
        let out = run_bounded(cmd, CMD_TIMEOUT, "akort-design render --emoji");
        assert!(out.status.success(), "stderr={}", out.stderr);
        serde_json::from_str(&out.stdout).expect("json")
    };

    let auto_j = render_json(&[]);
    let noto_j = render_json(&["--emoji", "noto"]);
    let file_j = render_json(&["--emoji", noto.to_str().unwrap()]);
    let apple_j = render_json(&["--emoji", "apple"]);
    let missing_j = render_json(&["--emoji", "/nonexistent/emoji-font.ttf"]);

    assert_eq!(auto_j["png_sha256"], noto_j["png_sha256"]);
    assert_eq!(file_j["png_sha256"], noto_j["png_sha256"]);
    assert_ne!(apple_j["png_sha256"], noto_j["png_sha256"]);
    assert_ne!(missing_j["png_sha256"], noto_j["png_sha256"]);

    assert!(
        auto_j["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["code"] == "EmojiFontNotFigma"),
        "{auto_j}"
    );
    assert!(
        apple_j["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["code"] == "EmojiGlyphUnavailable"),
        "{apple_j}"
    );
    assert!(
        missing_j["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["code"] == "EmojiGlyphUnavailable"
                && d["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("/nonexistent/emoji-font.ttf"))),
        "{missing_j}"
    );

    let svg_reject = Command::new(AKORT_BIN)
        .current_dir(ws.path())
        .args(["render", "doc.akdesign", "-f", "svg", "--emoji", "noto"])
        .output()
        .expect("svg reject");
    assert_eq!(svg_reject.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&svg_reject.stderr).contains("--emoji"),
        "{}",
        String::from_utf8_lossy(&svg_reject.stderr)
    );

    let diff_reject = Command::new(AKORT_BIN)
        .current_dir(ws.path())
        .args(["diff", "doc.akdesign", "doc.akdesign", "--emoji", "noto"])
        .output()
        .expect("diff reject");
    assert_eq!(diff_reject.status.code(), Some(2));
}

#[test]
fn cli_help_documents_font_dir_emoji_and_apple_redistribution_notice() {
    let top = run_akort_ok(&["--help"]).stdout;
    assert!(top.contains("--font-dir"), "{top}");
    assert!(top.contains("--emoji"), "{top}");
    assert!(
        top.contains("redistribut"),
        "help must note Apple Color Emoji may not be redistributed: {top}"
    );

    let render = run_akort_ok(&["render", "--help"]).stdout;
    assert!(render.contains("--font-dir"), "{render}");
    assert!(render.contains("--emoji"), "{render}");
    assert!(render.contains("redistribut"), "{render}");

    let diff = run_akort_ok(&["diff", "--help"]).stdout;
    assert!(diff.contains("--font-dir"), "{diff}");
    assert!(diff.contains("--emoji"), "{diff}");

    let parity = run_akort_ok(&["parity", "--help"]).stdout;
    assert!(parity.contains("--font-dir"), "{parity}");
    assert!(parity.contains("--emoji"), "{parity}");
}
