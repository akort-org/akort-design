use akort_design::engine::render_pool::run_ordered;
use akort_design::engine::{DesignEngine, ListCacheStatus, RenderRequest, RenderResult};
use akort_design::error::{DesignError, DesignResult};
use akort_design::ir::{BlurKernel, BlurLook, ThemeOverlay, ViewportSpec};
use akort_design::linker::sha256_hex;
use tempfile::TempDir;

use crate::common::{invert_png_rgb, make_pattern_png, write_workspace_file};

const NODES: [&str; 4] = ["b.text", "b.shadow", "b.image", "b.panel"];

/// Four boards with text, a shadow, an image and a themed fill, plus the same design as `src.fig`.
fn workspace() -> (TempDir, DesignEngine) {
    let dir = TempDir::new().expect("tempdir");
    let png = make_pattern_png(48, 32);
    let hash = sha256_hex(&png);
    write_workspace_file(dir.path(), &format!("assets/{hash}.png"), &png);
    let source = format!(
        r##"design "Boards" version=1 {{
  tokens "Theme" modes=[light, dark] {{
    color panel = #f0f0f0 dark=#202020
  }}
  page "p" id="p.main" {{
    artboard "Text" id="b.text" x=0 w=120 h=60 fill=#ffffff {{
      text "Hello batch" id="b.text.t" x=8 y=8 w=100 h=30 size=16 fill=#112233
    }}
    artboard "Shadow" id="b.shadow" x=200 w=90 h=90 fill=#eeeeee {{
      rect "Card" id="b.shadow.r" x=20 y=20 w=50 h=50 fill=#3b82f6 radius=8 {{
        shadow x=0 y=6 blur=12 spread=0 color=#00000066
      }}
    }}
    artboard "Image" id="b.image" x=400 w=48 h=32 {{
      fill image "{hash}"
    }}
    artboard "Panel" id="b.panel" x=600 w=40 h=40 fill=$panel {{
    }}
  }}
}}
"##
    );
    write_workspace_file(dir.path(), "src.akdesign", source.as_bytes());
    let engine = DesignEngine::new(dir.path()).expect("engine");
    let compiled = engine
        .compile_to_fig("src.akdesign", None, None)
        .expect("compile the .fig source");
    std::fs::copy(dir.path().join(&compiled.path), dir.path().join("src.fig")).expect("copy .fig");
    (dir, engine)
}

/// Everything of a render except cache flags, which depend on what ran before.
fn essence(result: DesignResult<RenderResult>) -> RenderResult {
    let mut result = result.expect("render");
    result.artifact.cache_hit = false;
    result.list_cache = ListCacheStatus::Off;
    result
}

fn single(
    engine: &DesignEngine,
    file: &str,
    node: &str,
    req: &RenderRequest,
    direct: bool,
) -> RenderResult {
    essence(if direct {
        engine.render_direct(file, Some(node), req)
    } else {
        engine.render(file, Some(node), req)
    })
}

#[test]
fn one_engine_keeps_the_looks_apart() {
    let (_dir, engine) = workspace();
    let looks = [
        BlurLook::DEFAULT,
        BlurLook {
            kernel: BlurKernel::Gaussian,
            ..BlurLook::DEFAULT
        },
        BlurLook {
            dither: false,
            ..BlurLook::DEFAULT
        },
        BlurLook::DEFAULT,
    ];
    let pictures = looks.map(|look| {
        let req = RenderRequest {
            look,
            ..RenderRequest::default()
        };
        single(&engine, "src.fig", "b.shadow", &req, false)
            .output
            .png_sha256
    });
    let [figma, smooth, plain, again] = &pictures;
    assert_eq!(figma, again);
    assert!(figma != smooth && figma != plain && smooth != plain);
}

#[test]
fn a_session_renders_every_node_like_a_single_render_in_any_order() {
    let (_dir, engine) = workspace();
    let dark = ThemeOverlay {
        active_modes: [("Theme".to_owned(), "dark".to_owned())].into(),
        ..ThemeOverlay::default()
    };
    let requests = [
        RenderRequest::default(),
        RenderRequest {
            overlay: Some(dark),
            viewport: Some(ViewportSpec {
                name: None,
                width: 300,
                height: 200,
                scale: 1.0,
            }),
            scale: 2.0,
            ..RenderRequest::default()
        },
    ];
    let sources = [
        ("src.fig", false),
        ("src.akdesign", false),
        ("src.akdesign", true),
    ];
    for req in &requests {
        for (file, direct) in sources {
            let expected = NODES.map(|node| single(&engine, file, node, req, direct));
            let whole = engine
                .open_render_session(file, None, req, direct)
                .expect("session for any node");
            let union = engine
                .open_render_session(file, Some(&NODES), req, direct)
                .expect("session for all nodes");
            for index in [2, 0, 3, 1, 2] {
                let node = NODES[index];
                let alone = engine
                    .open_render_session(file, Some(&[node]), req, direct)
                    .expect("session for one node");
                for session in [&whole, &union, &alone] {
                    let got = essence(session.render(Some(node)));
                    assert_eq!(got, expected[index], "{file} direct={direct} {node}");
                }
            }
            let parallel = run_ordered(
                &NODES,
                NODES.len(),
                |_, node| essence(union.render(Some(node))),
                |_| false,
            );
            assert_eq!(parallel, expected, "{file} direct={direct} in parallel");
            let first_page = essence(engine.render("src.fig", None, req));
            if file == "src.fig" {
                assert_eq!(essence(whole.render(None)), first_page);
            }
        }
    }
}

#[test]
fn a_failing_node_leaves_the_others_and_the_session_alone() {
    let (_dir, engine) = workspace();
    let req = RenderRequest::default();
    let nodes = ["b.text", "missing", "b.panel"];
    let session = engine
        .open_render_session("src.fig", Some(&nodes), &req, false)
        .expect("a missing node does not stop the session from opening");
    for _ in 0..2 {
        assert!(matches!(
            session.render(Some("missing")),
            Err(DesignError::NotFound(_))
        ));
        for node in ["b.text", "b.panel"] {
            let expected = single(&engine, "src.fig", node, &req, false);
            let mut got = essence(session.render(Some(node)));
            let diagnostics = &mut got.output.diagnostics;
            let at = diagnostics
                .iter()
                .position(|d| d.code == "RenderTargetUnplaced")
                .expect("the import of the whole file is reported");
            let unplaced = diagnostics.remove(at);
            assert_eq!(unplaced.node_id.as_deref(), Some("missing"));
            assert_eq!(got, expected);
        }
    }
}

#[test]
fn a_session_fails_once_a_file_it_was_loaded_from_changes() {
    let changed = |result: DesignResult<RenderResult>, file: &str| match result {
        Err(DesignError::Merge(message)) => assert!(message.contains(file), "{message}"),
        other => panic!("expected a changed `{file}`, got {other:?}"),
    };
    let req = RenderRequest::default();

    let (dir, engine) = workspace();
    let image = make_pattern_png(48, 32);
    let image_rel = format!("assets/{}.png", sha256_hex(&image));
    let source = std::fs::read_to_string(dir.path().join("src.akdesign")).expect("read source");
    let fig = std::fs::read(dir.path().join("src.fig")).expect("read .fig");
    let cases = [
        ("src.fig", "src.fig", [fig, vec![0]].concat()),
        (
            "src.akdesign",
            "src.akdesign",
            source.replace("Hello", "Bye").into_bytes(),
        ),
        ("src.akdesign", image_rel.as_str(), invert_png_rgb(&image)),
    ];
    for (file, touched, contents) in cases {
        let original = std::fs::read(dir.path().join(touched)).expect("read original");
        let session = engine
            .open_render_session(file, Some(&NODES), &req, false)
            .expect("open session");
        session.render(Some("b.text")).expect("unchanged source");
        write_workspace_file(dir.path(), "unrelated.png", b"not part of the source");
        session
            .render(Some("b.text"))
            .expect("other files do not matter");

        write_workspace_file(dir.path(), touched, &contents);
        changed(session.render(Some("b.text")), touched);
        std::fs::remove_file(dir.path().join(touched)).expect("remove");
        changed(session.render(Some("b.text")), touched);
        write_workspace_file(dir.path(), touched, &original);
    }

    let session = engine
        .open_render_session("src.fig", Some(&NODES), &req, false)
        .expect("open session");
    write_workspace_file(
        dir.path(),
        "akdesign.toml",
        b"name = \"late\"\nentrypoint = \"src.akdesign\"\n",
    );
    changed(session.render(Some("b.text")), "akdesign.toml");
}
