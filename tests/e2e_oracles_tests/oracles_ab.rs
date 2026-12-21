use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use akort_design::ir::{
    BlendMode, ColorRgba, InstanceOverride, ModuleKind, NodeId, NodeKind, OverrideValue, Paint,
    PaintKind, ParseMode, RgbaImage,
};
use akort_design::lang::{AkDesignFormatter, parse_source};
use akort_design::limits::RequestMemoryBudget;
use akort_design::parity::decode_png_to_rgba;
use akort_design::traits::DesignFormatter as _;
use tempfile::TempDir;

use crate::{Layout, ManifestTarget, PassBudget, build_ws, import_and_build, load_env};

fn changed_rgba(a: &RgbaImage, b: &RgbaImage) -> u64 {
    assert_eq!(
        (a.width, a.height),
        (b.width, b.height),
        "RGBA dims mismatch"
    );
    a.pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.pixels.as_chunks::<4>().0.iter())
        .filter(|(x, y)| x != y)
        .count() as u64
}

fn assert_zero_rgba(actual: &[u8], expected: &[u8], lbl: &str) {
    let mem = RequestMemoryBudget::default();
    let a = decode_png_to_rgba(actual, &mem).expect("decode actual");
    let b = decode_png_to_rgba(expected, &mem).expect("decode expected");
    let diff = changed_rgba(&a, &b);
    assert_eq!(diff, 0, "Oracle A `{lbl}`: {diff} changed RGBA pixels");
    assert_eq!(a.pixels, b.pixels, "Oracle A `{lbl}`: exact RGBA mismatch");
}

fn copy_ws(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("mkdir copy");
    for e in fs::read_dir(src).expect("readdir") {
        let e = e.expect("entry");
        if e.file_name() == ".akort" {
            continue;
        }
        let (from, to) = (e.path(), dst.join(e.file_name()));
        if from.is_dir() {
            copy_ws(&from, &to);
        } else {
            fs::copy(&from, &to).expect("copy file");
        }
    }
}

fn collect_tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, cur: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in fs::read_dir(cur).expect("readdir") {
            let p = e.expect("entry").path();
            let rel = p
                .strip_prefix(base)
                .expect("strip")
                .to_string_lossy()
                .replace('\\', "/");
            if rel == ".akort" || rel.starts_with(".akort/") {
                continue;
            }
            if p.is_dir() {
                walk(base, &p, out);
            } else {
                out.insert(rel, fs::read(&p).expect("read file"));
            }
        }
    }
    let mut map = BTreeMap::new();
    walk(root, root, &mut map);
    map
}

fn kind_for(rel: &str, layout: Layout) -> ModuleKind {
    if layout == Layout::Single {
        ModuleKind::SingleFile
    } else if rel.starts_with("screens/") {
        ModuleKind::Screen
    } else if rel.starts_with("components/") {
        ModuleKind::Component
    } else if rel.starts_with("tokens/") {
        ModuleKind::Token
    } else {
        ModuleKind::Page
    }
}

fn apply_override_edit(dir: &Path, layout: Layout, in_id: &str, tgt: &str, fill: &str, text: &str) {
    let mut mods = BTreeMap::new();
    for (rel, bytes) in collect_tree(dir) {
        if !rel.ends_with(".akdesign") {
            continue;
        }
        let src = std::str::from_utf8(&bytes).expect("utf8");
        let mut p = parse_source(src, Some(&rel), ParseMode::LosslessImport).expect("parse");
        p.kind = kind_for(&rel, layout);
        mods.insert(rel, p);
    }
    let (t_rel, iid, comp_raw) = mods
        .iter()
        .find_map(|(rel, m)| {
            let p = m.document.nodes.get(&NodeId::new(in_id))?;
            let id = p.children.iter().find(|c| {
                m.document
                    .nodes
                    .get(*c)
                    .is_some_and(|n| n.kind == NodeKind::Instance && n.name == tgt)
            })?;
            Some((
                rel.clone(),
                id.clone(),
                m.document.nodes.get(id)?.component_id.clone()?,
            ))
        })
        .unwrap_or_else(|| panic!("instance `{tgt}` under `{in_id}` not found"));

    let comp_id = comp_raw
        .as_str()
        .rsplit_once('.')
        .map_or(comp_raw.as_str(), |(_, id)| id);
    let txt_id = mods
        .values()
        .find_map(|m| {
            let c = m.document.nodes.get(&NodeId::new(comp_id))?;
            c.children.iter().find(|id| {
                m.document
                    .nodes
                    .get(*id)
                    .is_some_and(|n| n.kind == NodeKind::Text)
            })
        })
        .cloned()
        .unwrap_or_else(|| panic!("text child of `{comp_id}` not found"));

    let color = ColorRgba::from_hex(fill).expect("hex color");
    let m = mods.get_mut(&t_rel).expect("target module");
    let inst = m.document.nodes.get_mut(&iid).expect("instance");
    inst.fills = vec![Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        kind: PaintKind::Solid {
            color,
            token_ref: None,
        },
    }];
    inst.instance_overrides
        .retain(|ov| ov.target_path != txt_id.as_str());
    inst.instance_overrides.push(InstanceOverride {
        target_path: txt_id.as_str().to_owned(),
        value: OverrideValue::Text(text.to_owned()),
    });
    let out = AkDesignFormatter::new().format_module(m).expect("format");
    fs::write(dir.join(&t_rel), out).expect("write");
}

fn mutate_one_px(dir: &Path, entry: &str, root_id: &str) {
    let path = dir.join(entry);
    let src = fs::read_to_string(&path).expect("read");
    let mut m = parse_source(&src, Some(entry), ParseMode::LosslessImport).expect("parse");
    m.kind = ModuleKind::SingleFile;
    let mut stack = vec![NodeId::new(root_id)];
    let mut hit = None;
    while let Some(id) = stack.pop() {
        let Some(n) = m.document.nodes.get(&id) else {
            continue;
        };
        if n.kind == NodeKind::Rectangle && !n.fills.is_empty() && id.as_str() != root_id {
            hit = Some(id);
            break;
        }
        stack.extend(n.children.iter().rev().cloned());
    }
    let id = hit.unwrap_or_else(|| panic!("no painted rect under `{root_id}`"));
    m.document.nodes.get_mut(&id).expect("node").transform.m02 += 1.0;
    let out = AkDesignFormatter::new().format_module(&m).expect("format");
    fs::write(&path, out).expect("write");
}

#[test]
fn oracle_a_skia_exact_zero_rgba_single_split_overrides_and_mutation() {
    let env = load_env();
    let tmp = TempDir::new().expect("tempdir");
    let p = tmp.path();

    let ref_b = PassBudget::start("oracle-a-ref", env.pass_budget());
    let mut refs = BTreeMap::new();
    for (i, t) in env.targets.iter().enumerate() {
        let tb = ref_b.sub(env.target_slice());
        let fig = env.repo_root.join(&t.file);
        let out = p.join(format!("ref_{i}_{}.png", t.name));
        let lbl = format!("ref {}/{}", t.suite, t.name);
        let png = env.op_render(&fig, &t.node_id, (t.width, t.height), &out, &tb, &lbl);
        refs.insert((t.suite.clone(), t.name.clone()), png);
    }

    let mut compiled = BTreeMap::new();
    for (layout, plbl) in [
        (Layout::Single, "oracle-a-single"),
        (Layout::Split, "oracle-a-split"),
    ] {
        let b = PassBudget::start(plbl, env.pass_budget());
        for (suite, fig) in &env.suites {
            let dir = p.join(format!("{}_{suite}", layout.tag()));
            let out = p.join(format!("{}_{suite}.fig", layout.tag()));
            compiled.insert(
                (layout, suite.clone()),
                import_and_build(layout, fig, suite, &dir, &out, env.build_slice(), &b),
            );
        }
        for (i, t) in env.targets.iter().enumerate() {
            let tb = b.sub(env.target_slice());
            let cs = &compiled[&(layout, t.suite.clone())];
            let out = p.join(format!("{}_{i}_{}.png", layout.tag(), t.name));
            let lbl = format!("{} {}/{}", layout.tag(), t.suite, t.name);
            let got = env.op_render(&cs.fig, &t.node_id, (t.width, t.height), &out, &tb, &lbl);
            assert_zero_rgba(&got, &refs[&(t.suite.clone(), t.name.clone())], &lbl);
            tb.check(&format!("after compare {lbl}"));
        }
    }

    let mor: Vec<&ManifestTarget> = env
        .targets
        .iter()
        .filter(|t| t.suite == "mode_override_ref")
        .collect();
    assert!(!mor.is_empty(), "mode_override_ref has 0 targets");
    let app_b = PassBudget::start("oracle-a-applied", env.stage_budget(mor.len() * 2));
    for layout in [Layout::Single, Layout::Split] {
        let base = &compiled[&(layout, "mode_override_ref".to_owned())];
        for t in &mor {
            let tb = app_b.sub(env.target_slice());
            let in_id = t.input_node_id.as_deref().expect("input_node_id");
            assert_ne!(in_id, t.node_id);
            let out_fig = p.join(format!("app_{}_{}.fig", layout.tag(), t.name));
            let out_png = p.join(format!("app_{}_{}.png", layout.tag(), t.name));
            if let (Some(col), Some(mode)) = (t.mode_collection.as_deref(), t.mode.as_deref()) {
                let m_arg = format!("{col}={mode}");
                let lbl = format!("mode {} {} ({m_arg})", layout.tag(), t.name);
                build_ws(
                    &base.work_dir,
                    &base.entry,
                    &out_fig,
                    &["--mode", &m_arg],
                    env.build_slice(),
                    &tb,
                    &lbl,
                );
            } else if let (Some(ot), Some(of), Some(ox)) = (
                t.override_target.as_deref(),
                t.override_fill.as_deref(),
                t.override_text.as_deref(),
            ) {
                let edit = p.join(format!("ov_{}_{}", layout.tag(), t.name));
                copy_ws(&base.work_dir, &edit);
                apply_override_edit(&edit, layout, in_id, ot, of, ox);
                let lbl = format!("override {} {}", layout.tag(), t.name);
                build_ws(
                    &edit,
                    &base.entry,
                    &out_fig,
                    &[],
                    env.build_slice(),
                    &tb,
                    &lbl,
                );
            } else {
                panic!(
                    "mode_override_ref `{}` missing mode/override fields",
                    t.name
                );
            }
            let lbl = format!(
                "applied {} {} ({in_id} vs {})",
                layout.tag(),
                t.name,
                t.node_id
            );
            let got = env.op_render(&out_fig, in_id, (t.width, t.height), &out_png, &tb, &lbl);
            assert_zero_rgba(&got, &refs[&(t.suite.clone(), t.name.clone())], &lbl);
            tb.check(&format!("after compare {lbl}"));
        }
    }

    let mut_b = PassBudget::start("oracle-a-mutation", env.stage_budget(1));
    let tb = mut_b.sub(env.target_slice());
    let ks = env
        .targets
        .iter()
        .find(|t| t.suite == "kitchen_sink")
        .expect("ks target");
    let base_ks = &compiled[&(Layout::Single, "kitchen_sink".to_owned())];
    let mut_dir = p.join("mut_single_ks");
    copy_ws(&base_ks.work_dir, &mut_dir);
    mutate_one_px(&mut_dir, &base_ks.entry, &ks.node_id);
    let mut_fig = p.join("mut_ks.fig");
    build_ws(
        &mut_dir,
        &base_ks.entry,
        &mut_fig,
        &[],
        env.build_slice(),
        &tb,
        "build 1px mutation",
    );
    let out_p = p.join("mut_ks.png");
    let mut_png = env.op_render(
        &mut_fig,
        &ks.node_id,
        (ks.width, ks.height),
        &out_p,
        &tb,
        "mut",
    );
    let mem = RequestMemoryBudget::default();
    let a = decode_png_to_rgba(&mut_png, &mem).expect("decode mut");
    let b =
        decode_png_to_rgba(&refs[&(ks.suite.clone(), ks.name.clone())], &mem).expect("decode ref");
    assert!(
        changed_rgba(&a, &b) > 0,
        "1-px mutation must yield changed_pixels > 0"
    );
    tb.check("after compare mut");
}

#[test]
fn oracle_b_second_roundtrip_sha256_and_canonical_tree_determinism() {
    let env = load_env();
    let tmp = TempDir::new().expect("tempdir");
    let p = tmp.path();
    let run_pair = |layout: Layout, orig: &Path, suite: &str, pfx: &str, b: &PassBudget| {
        let first = import_and_build(
            layout,
            orig,
            suite,
            &p.join(format!("{pfx}1_{suite}")),
            &p.join(format!("{pfx}1_{suite}.fig")),
            env.build_slice(),
            b,
        );
        let second = import_and_build(
            layout,
            &first.fig,
            suite,
            &p.join(format!("{pfx}2_{suite}")),
            &p.join(format!("{pfx}2_{suite}.fig")),
            env.build_slice(),
            b,
        );
        (first, second)
    };

    let b_single = PassBudget::start("oracle-b-single", env.pass_budget());
    for (suite, orig) in &env.suites {
        let (s1, s2) = run_pair(Layout::Single, orig, suite, "s", &b_single);
        let src = format!("{suite}.akdesign");
        let env_f = format!("{suite}.akdesign.fig-envelope.json");
        let (t1, t2) = (collect_tree(&s1.work_dir), collect_tree(&s2.work_dir));
        assert!(
            t1.get(&src).is_some_and(|b| !b.is_empty()),
            "missing `{src}`"
        );
        assert!(
            t1.get(&env_f).is_some_and(|b| !b.is_empty()),
            "missing `{env_f}`"
        );
        assert_eq!(t1.get(&src), t2.get(&src), "single source drift `{suite}`");
        assert_eq!(
            t1.get(&env_f),
            t2.get(&env_f),
            "single envelope drift `{suite}`"
        );
        assert_eq!(t1, t2, "single tree drift `{suite}`");
        assert_eq!(s1.sha256, s2.sha256, "single .fig SHA-256 drift `{suite}`");
        b_single.check(&format!("after compare single {suite}"));
    }

    let b_split = PassBudget::start("oracle-b-split", env.pass_budget());
    for (suite, orig) in &env.suites {
        let (d1, d2) = run_pair(Layout::Split, orig, suite, "d", &b_split);
        let (dt1, dt2) = (collect_tree(&d1.work_dir), collect_tree(&d2.work_dir));
        assert!(
            dt1.get("akdesign.toml").is_some_and(|b| !b.is_empty()),
            "missing akdesign.toml"
        );
        assert!(
            dt1.get("preservation/fig-envelope.json")
                .is_some_and(|b| !b.is_empty())
        );
        assert!(
            dt1.keys().any(|k| k.starts_with("screens/")),
            "missing screens/*"
        );
        assert_eq!(
            dt1.keys().collect::<Vec<_>>(),
            dt2.keys().collect::<Vec<_>>(),
            "split paths drift"
        );
        assert_eq!(dt1, dt2, "split file bytes drift `{suite}`");
        assert_eq!(d1.sha256, d2.sha256, "split .fig SHA-256 drift `{suite}`");
        b_split.check(&format!("after compare split {suite}"));
    }
}
