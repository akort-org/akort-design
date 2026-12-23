use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use akort_design::assets::WorkspaceAssetStore;
use akort_design::ir::{NodeId, NodeKind, OccurrenceId};
use akort_design::kiwi::import_fig_with_budget_and_limits;
use akort_design::limits::DesignLimits;
use akort_design::parity::compare_png_bytes_with_budget;
use akort_design::raster::{RasterOptions, Rasterizer};
use akort_design::text_icons::{CosmicTextShaper, LucideIconResolver};

use crate::harness::{
    assert_zero_rgba, parity_target, pstr, read_valid_png, require_sunrise_fig, resolve_doc_pages,
    run_akort_render, sunrise_budget, sunrise_required,
};

const NOTES_GEOM_MAX_ERR_PX: f32 = 0.01;
const FIGMA_GOLDEN_MAX_DIFF: f64 = 2.0;
const FIGMA_GOLDEN_MIN_SSIM: f64 = 0.96;
const FIGMA_GOLDEN_MAX_TOTAL_CHANGED_PX: u64 = 19;
pub(crate) const FIGMA_GOLDEN_TOTAL_PIXELS: u64 = 9_981_806;

type FigmaGolden = (&'static str, &'static str, &'static str, (u32, u32));

const D1280: (u32, u32) = (1280, 800);

const FIGMA_1X_GOLDENS: &[FigmaGolden] = &[
    ("Foundations", "31:66", "Foundations_1x.png", (1194, 1499)),
    (
        "Collection page",
        "22:3716",
        "1x/Collection page.png",
        D1280,
    ),
    (
        "Settings · Appearance",
        "27:5351",
        "1x/Settings · Appearance.png",
        D1280,
    ),
    (
        "Settings · Storage",
        "27:5596",
        "1x/Settings · Storage.png",
        D1280,
    ),
    ("Profile · Logs", "20:1210", "1x/Profile · Logs.png", D1280),
    ("Profile · Mods", "17:46", "1x/Profile · Mods.png", D1280),
    (
        "Discover · Mods",
        "21:1704",
        "1x/Discover · Mods.png",
        D1280,
    ),
    (
        "Server · Overview",
        "25:4330",
        "1x/Server · Overview.png",
        D1280,
    ),
    ("Skins", "27:4701", "1x/Skins.png", D1280),
];

pub(crate) fn assert_notes_figma_ground_truth(
    orig: &Path,
    edited_rust_notes: &[u8],
    out_dir: &Path,
) {
    // OpenPencil 0.18.0 reads nc.strokesIncludedInLayout instead of nc.bordersTakeSpace (@open-pencil/fig/dist/node-change2.js:4533) and skips derived_text with online Geist, so verify Notes (31:2) against Figma saved_geometry, derived_text, and Akort self-RT.
    let fig_bytes = fs::read(orig).expect("read orig.fig");
    let limits = DesignLimits::large_file();
    let mem = sunrise_budget();
    let (doc, _assets) =
        import_fig_with_budget_and_limits(&fig_bytes, &mem, &limits).expect("import orig.fig");
    let pres = doc.preserved.as_deref().expect("preserved");
    let notes_pid = doc
        .pages
        .iter()
        .find(|p| p.root_children.iter().any(|c| c.as_str() == "31:2"))
        .expect("Notes page")
        .id
        .clone();
    let shaper = CosmicTextShaper::new();
    let resolved = resolve_doc_pages(&doc, &[notes_pid], &shaper, &limits);

    let occ_by_src: BTreeMap<&str, &OccurrenceId> = resolved
        .instances
        .iter()
        .filter_map(|(occ, inst)| {
            let s = inst.source_node_id.as_str();
            s.strip_prefix("31:")
                .and_then(|n| n.parse::<u32>().ok())
                .is_some_and(|n| (2..=27).contains(&n))
                .then_some((s, occ))
        })
        .collect();

    let check_saved = |id: &str| -> (f32, f32) {
        let occ = *occ_by_src
            .get(id)
            .unwrap_or_else(|| panic!("no occ `{id}`"));
        let inst = &resolved.instances[occ];
        let parent = inst.parent.as_ref().expect("Notes parent occ");
        let (bx, pbx) = (&resolved.layout[occ], &resolved.layout[parent]);
        let node = &doc.nodes[&inst.source_node_id];
        let guid = node
            .wire_guid
            .or_else(|| pres.source_to_wire.get(&node.id).copied())
            .unwrap_or_else(|| panic!("no WireGuid `{id}`"));
        let sg = pres
            .saved_geometry
            .get(&guid)
            .unwrap_or_else(|| panic!("no saved_geometry `{id}`"));
        let (lx, ly) = (bx.x - pbx.x, bx.y - pbx.y);
        let errs = [
            (lx - sg.transform.m02).abs(),
            (ly - sg.transform.m12).abs(),
            (bx.width - sg.size_x).abs(),
            (bx.height - sg.size_y).abs(),
        ];
        assert!(
            errs.into_iter().all(|e| e <= NOTES_GEOM_MAX_ERR_PX),
            "Notes `{id}` geom err > {NOTES_GEOM_MAX_ERR_PX}px: got=({lx:.3},{ly:.3},{:.3}x{:.3}) saved=({:.3},{:.3},{:.3}x{:.3})",
            bx.width,
            bx.height,
            sg.transform.m02,
            sg.transform.m12,
            sg.size_x,
            sg.size_y
        );
        (lx, ly)
    };

    for card_id in ["31:3", "31:11", "31:19"] {
        let _ = check_saved(card_id);
    }
    let (mut text_count, mut saw_31_4) = (0_usize, false);
    for n in 4..=27 {
        let id = format!("31:{n}");
        let Some(node) = doc.nodes.get(&NodeId::new(id.as_str())) else {
            continue;
        };
        if node.kind != NodeKind::Text {
            continue;
        }
        text_count += 1;
        let (lx, ly) = check_saved(&id);
        if id == "31:4" {
            saw_31_4 = true;
            assert!(
                (lx - 25.0).abs() <= NOTES_GEOM_MAX_ERR_PX
                    && (ly - 25.0).abs() <= NOTES_GEOM_MAX_ERR_PX,
                "Notes `31:4` expected (25, 25) from bordersTakeSpace, got ({lx:.3}, {ly:.3})"
            );
        }
        let guid = node
            .wire_guid
            .or_else(|| pres.source_to_wire.get(&node.id).copied())
            .unwrap_or_else(|| panic!("no WireGuid `{id}`"));
        let dt = pres
            .derived_text
            .get(&guid)
            .unwrap_or_else(|| panic!("no derived_text `{id}`"));
        assert!(!dt.glyphs.is_empty(), "empty derived_text glyphs `{id}`");
        assert!(
            dt.glyphs.iter().all(|g| pres.has_blob(g.commands_blob)),
            "missing glyph blob `{id}`"
        );
    }
    assert!(
        text_count > 0 && saw_31_4,
        "Notes text check incomplete: count={text_count} saw_31_4={saw_31_4}"
    );
    eprintln!(
        "SUNRISE_NOTES_GROUND_TRUTH cards=3 texts={text_count} max_err_px<={NOTES_GEOM_MAX_ERR_PX}"
    );

    let orig_notes_p = out_dir.join("orig_rust_notes.png");
    let (os, onp) = (pstr(orig), pstr(&orig_notes_p));
    run_akort_render(None, &os, "31:2", ("png", &onp), &[], "orig notes");
    let orig_notes = read_valid_png(&orig_notes_p, (1368, 484), "orig.fig notes");
    assert_zero_rgba(edited_rust_notes, &orig_notes, "notes akort self-rt");
}

#[test]
fn sunrise_official_figma_1x_goldens_parity() {
    let Some(orig) = require_sunrise_fig() else {
        return;
    };
    let raw_dir = std::env::var("AKORT_FIGMA_GOLDENS_DIR").unwrap_or_default();
    let trimmed = raw_dir.trim();
    if trimmed.is_empty() {
        assert!(
            !sunrise_required(),
            "AKORT_REQUIRE_SUNRISE=1 set but AKORT_FIGMA_GOLDENS_DIR is unset/empty"
        );
        eprintln!("skipping official Figma 1x goldens test: AKORT_FIGMA_GOLDENS_DIR unset/empty");
        return;
    }
    let goldens_dir = PathBuf::from(trimmed);
    assert!(
        goldens_dir.is_dir(),
        "AKORT_FIGMA_GOLDENS_DIR `{}` is not a directory",
        goldens_dir.display()
    );
    let expected_goldens: Vec<(FigmaGolden, Vec<u8>)> = FIGMA_1X_GOLDENS
        .iter()
        .map(|&spec| {
            let p = goldens_dir.join(spec.2);
            assert!(
                p.is_file(),
                "missing official Figma golden `{}` at `{}`",
                spec.0,
                p.display()
            );
            let png = fs::read(&p).unwrap_or_else(|e| panic!("read `{}`: {e}", p.display()));
            assert!(!png.is_empty(), "empty official golden `{}`", p.display());
            (spec, png)
        })
        .collect();

    let fig_bytes = fs::read(&orig).expect("read orig.fig");
    let limits = DesignLimits::large_file();
    let import_mem = sunrise_budget();
    let (doc, assets) =
        import_fig_with_budget_and_limits(&fig_bytes, &import_mem, &limits).expect("import");
    let (shaper, icons) = (CosmicTextShaper::new(), LucideIconResolver::new());
    let page_ids: Vec<NodeId> = doc.pages.iter().map(|p| p.id.clone()).collect();
    let resolved = resolve_doc_pages(&doc, &page_ids, &shaper, &limits);
    let asset_store = WorkspaceAssetStore::from_asset_store(assets);
    let rasterizer =
        Rasterizer::new_with_cosmic_shaper(&doc, &resolved, &asset_store, &shaper, &icons)
            .with_limits(limits);

    let mut failures = Vec::new();
    let (mut changed_px, mut total_px) = (0_u64, 0_u64);
    for ((name, node_id, _, dims), expected_png) in &expected_goldens {
        let (name, node_id, dims) = (*name, *node_id, *dims);
        let opts = RasterOptions {
            budget: sunrise_budget(),
            ..RasterOptions::default()
        };
        let out = rasterizer
            .render_node(&NodeId::new(node_id), &opts)
            .unwrap_or_else(|e| panic!("render `{name}` ({node_id}): {e}"));
        assert_eq!((out.image.width, out.image.height), dims, "dims `{name}`");
        let pt = parity_target(
            format!("figma_1x_{node_id}"),
            "orig.fig".to_owned(),
            node_id,
        );
        let rep = compare_png_bytes_with_budget(
            &out.png_bytes,
            expected_png,
            &pt,
            false,
            &sunrise_budget(),
        )
        .unwrap_or_else(|e| panic!("compare `{name}` ({node_id}): {e}"));
        let d = rep.diff.as_ref().expect("PixelDiffReport");
        assert_eq!((d.width, d.height), dims, "golden dims `{name}`");
        eprintln!(
            "FIGMA_GOLDEN {name} ({node_id}): changed_px={}/{} ssim={:.4}",
            d.changed_pixels, d.total_pixels, d.ssim
        );
        changed_px += d.changed_pixels;
        total_px += d.total_pixels;
        if !(d.diff_pct <= FIGMA_GOLDEN_MAX_DIFF && d.ssim >= FIGMA_GOLDEN_MIN_SSIM && rep.passed) {
            failures.push(format!(
                "{name} ({node_id}): changed_px={}/{} ssim={:.4} passed={} diag={:?}",
                d.changed_pixels, d.total_pixels, d.ssim, rep.passed, rep.diagnostics
            ));
        }
    }
    eprintln!(
        "FIGMA_GOLDEN_TOTAL goldens_checked={} changed_px={changed_px}/{total_px}",
        expected_goldens.len()
    );
    assert!(
        failures.is_empty(),
        "official Figma 1x goldens failed ({}/{}):\n{}",
        failures.len(),
        expected_goldens.len(),
        failures.join("\n")
    );
    assert_eq!(total_px, FIGMA_GOLDEN_TOTAL_PIXELS, "total golden pixels");
    assert!(
        changed_px <= FIGMA_GOLDEN_MAX_TOTAL_CHANGED_PX,
        "total changed_px={changed_px}/{total_px} exceeds {FIGMA_GOLDEN_MAX_TOTAL_CHANGED_PX}"
    );
}
