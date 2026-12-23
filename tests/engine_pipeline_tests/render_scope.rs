//! A scoped import draws the same as a full import (lane p0-b4).
use std::collections::BTreeMap;

use akort_design::engine::{DesignEngine, RenderRequest};
use akort_design::kiwi::{
    FigContainerKind, ZipWriteEntry, decode_fig_container, encode_fig_container,
    is_zstd_compressed, read_zip_archive, write_zip_archive,
};
use akort_design::raster::{RasterOutput, RenderBackend};
use tempfile::TempDir;

use crate::common::{make_pattern_png, write_workspace_file};

const CANVAS: &str = "canvas.fig";
const UNPLACED: &str = "RenderTargetUnplaced";
/// `home.icon` is a layer, the last one is a layer inside an instance, and the rest are page roots.
const TARGETS: [&str; 6] = [
    "home",
    "home.icon",
    "list",
    "plain",
    "chip",
    "list/list.a/chip.label",
];

/// Components used across pages, resized strokes, shared text, an image and a root without bindings.
fn compiled_fig() -> Vec<u8> {
    let dir = TempDir::new().expect("tempdir");
    let png = make_pattern_png(48, 32);
    let hash = akort_design::linker::sha256_hex(&png);
    write_workspace_file(dir.path(), &format!("assets/{hash}.png"), &png);
    let source = format!(
        r##"design "Scope" version=1 {{
  tokens "Theme" modes=[light, dark] {{
    color ink = #203040 dark=#f0f0f0
  }}
  page "Library" id="lib" {{
    component "Chip" id="chip" w=80 h=30 {{
      rect "Dot" id="chip.dot" x=4 y=10 w=10 h=10 fill=$ink radius=5
      text "Chip" id="chip.label" x=20 y=6 w=56 h=18 size=13 fill=#101010
    }}
    component "Icon" id="icon" w=40 h=40 {{
      vector "Line" id="icon.line" x=5 y=5 w=30 h=30 path="M0 0 L30 0 L30 30" constraints=[scale, scale] {{
        stroke #c02020 weight=3
      }}
    }}
  }}
  page "Screens" id="screens" {{
    artboard "Home" id="home" x=0 w=200 h=120 fill=#ffffff {{
      instance id="home.chip" component="chip" x=10 y=10
      instance id="home.icon" component="icon" x=110 y=10 w=80 h=60
      frame "Photo" id="home.photo" x=10 y=60 w=48 h=32 {{
        fill image "{hash}"
      }}
    }}
    artboard "List" id="list" x=300 w=120 h=90 fill=$ink {{
      instance id="list.a" component="chip" x=10 y=10
      instance id="list.b" component="chip" x=10 y=50
    }}
    artboard "Plain" id="plain" x=600 w=60 h=60 fill=#eeeeee {{
      vector "Wave" id="plain.wave" x=5 y=5 w=50 h=50 path="M0 25 C10 0 40 50 50 25" {{
        stroke #2020c0 weight=2
      }}
    }}
  }}
}}
"##
    );
    write_workspace_file(dir.path(), "src.akdesign", source.as_bytes());
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let compiled = engine
        .compile_to_fig("src.akdesign", None, None)
        .expect("compile");
    std::fs::read(dir.path().join(&compiled.path)).expect("read .fig")
}

/// A zstd frame with a 1 MiB window that stores `message` uncompressed.
fn zstd_frame(message: &[u8]) -> Vec<u8> {
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x50];
    let mut blocks = message.chunks(128 * 1024).peekable();
    while let Some(block) = blocks.next() {
        let is_last = u32::from(blocks.peek().is_none());
        let header = is_last | ((block.len() as u32) << 3);
        frame.extend_from_slice(&header.to_le_bytes()[..3]);
        frame.extend_from_slice(block);
    }
    frame
}

/// The same file with its message compressed as Figma's own exports are, or as ours.
fn with_message_codec(fig: &[u8], zstd: bool) -> Vec<u8> {
    let mut entries = read_zip_archive(fig).expect("archive");
    let container = decode_fig_container(&entries[CANVAS]).expect("container");
    let mut canvas = encode_fig_container(
        FigContainerKind::Design,
        container.version,
        &container.schema_raw,
        &container.data_raw,
    )
    .expect("deflate container");
    let schema_len = u32::from_le_bytes(canvas[12..16].try_into().expect("four bytes")) as usize;
    let data_at = 16 + schema_len;
    if zstd {
        let frame = zstd_frame(&container.data_raw);
        canvas.truncate(data_at);
        canvas.extend_from_slice(&(frame.len() as u32).to_le_bytes());
        canvas.extend_from_slice(&frame);
    }
    assert_eq!(is_zstd_compressed(&canvas[data_at + 4..]), zstd);
    entries.insert(CANVAS.to_owned(), canvas);
    let entries: BTreeMap<_, _> = entries
        .into_iter()
        .map(|(name, data)| {
            let deflate = false;
            (name, ZipWriteEntry { data, deflate })
        })
        .collect();
    write_zip_archive(&entries).expect("write archive")
}

fn has_unplaced(output: &RasterOutput) -> bool {
    output.diagnostics.iter().any(|d| d.code == UNPLACED)
}

#[test]
fn a_scoped_import_draws_like_a_full_one_from_zstd_and_deflate() {
    let fig = compiled_fig();
    let dir = TempDir::new().expect("tempdir");
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let req = RenderRequest {
        backend: RenderBackend::Cpu,
        ..RenderRequest::default()
    };
    let files = [("deflate.fig", false), ("zstd.fig", true)];
    for (file, zstd) in files {
        write_workspace_file(dir.path(), file, &with_message_codec(&fig, zstd));
    }
    let open = |file, targets: Option<&[&str]>| {
        engine
            .open_render_session(file, targets, &req, false)
            .expect("session")
    };
    let full = open("deflate.fig", None);
    let expected = TARGETS.map(|target| full.render(Some(target)).expect(target).output);
    assert!(
        expected.iter().all(|output| {
            let (pixels, _) = output.image.pixels.as_chunks::<4>();
            pixels.iter().any(|pixel| *pixel != pixels[0])
        }),
        "every target draws something"
    );

    for (file, _) in files {
        let union = open(file, Some(&TARGETS));
        for (target, expected) in TARGETS.iter().zip(&expected) {
            for session in [&open(file, None), &union, &open(file, Some(&[target]))] {
                let output = session.render(Some(target)).expect(target).output;
                assert!(output.image == expected.image, "{file} {target}");
                assert!(!has_unplaced(&output), "{file} {target}");
            }
        }
    }
}

#[test]
fn a_target_outside_every_page_loads_the_whole_file_and_says_so() {
    let dir = TempDir::new().expect("tempdir");
    write_workspace_file(dir.path(), "src.fig", &compiled_fig());
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let req = RenderRequest {
        backend: RenderBackend::Cpu,
        ..RenderRequest::default()
    };
    let session = engine
        .open_render_session("src.fig", Some(&["home", "nowhere"]), &req, false)
        .expect("session");
    // `list` was not asked for and is there only because the whole file was imported.
    for target in ["home", "list"] {
        let output = session.render(Some(target)).expect(target).output;
        let mut found = output.diagnostics.iter().filter(|d| d.code == UNPLACED);
        let diagnostic = found.next().expect("one diagnostic");
        assert_eq!(diagnostic.node_id.as_deref(), Some("nowhere"));
        assert!(found.next().is_none());
    }
}
