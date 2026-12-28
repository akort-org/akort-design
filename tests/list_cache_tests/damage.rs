//! Damaged and unusable caches: the picture stays, and the status and diagnostic say what happened.

use std::fs;
use std::path::{Path, PathBuf};

use akort_design::engine::{ListCacheStatus, RenderRequest, RenderResult};
use sha2::{Digest as _, Sha256};
use tempfile::TempDir;

use crate::common::{
    brief, cache_diag_codes, clear_entries, engine, entries, off, picture_difference,
    without_cache_diags, write_file,
};

const FILE: &str = "kitchen_sink.fig";
const NODE: &str = "100:30";
const FLIP_NODE: &str = "100:7";
const CORRUPT: &str = "DisplayListCacheCorrupt";
const UNAVAILABLE: &str = "DisplayListCacheUnavailable";

fn workspace() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/kitchen_sink.fig");
    fs::copy(fixture, dir.path().join(FILE)).expect("copy");
    dir
}

fn render(root: &Path, node: &str) -> RenderResult {
    engine(root)
        .render(FILE, Some(node), &RenderRequest::default())
        .expect("render")
}

fn uncached(root: &Path, node: &str) -> RenderResult {
    engine(root)
        .render(FILE, Some(node), &off(&RenderRequest::default()))
        .expect("render")
}

fn stored_entry(root: &Path) -> (PathBuf, Vec<u8>) {
    stored_entry_for(root, NODE)
}

fn stored_entry_for(root: &Path, node: &str) -> (PathBuf, Vec<u8>) {
    clear_entries(root);
    assert_eq!(render(root, node).list_cache, ListCacheStatus::Stored);
    let path = entries(root).pop().expect("one entry");
    let bytes = fs::read(&path).expect("entry");
    (path, bytes)
}

/// Returns what was wrong with the run over a damaged entry and the run after it.
fn check_damaged(root: &Path, baseline: &RenderResult, label: &str) -> Option<String> {
    check_damaged_for(root, NODE, baseline, label)
}

fn check_damaged_for(
    root: &Path,
    node: &str,
    baseline: &RenderResult,
    label: &str,
) -> Option<String> {
    let res = render(root, node);
    let next = render(root, node);
    let mut wrong = Vec::new();
    if res.list_cache != ListCacheStatus::Rebuilt {
        wrong.push(format!("{:?}", res.list_cache));
    }
    if cache_diag_codes(&res) != [CORRUPT] {
        wrong.push(format!("{:?}", brief(&res.output.diagnostics)));
    }
    if !picture_difference(baseline, &res).is_empty()
        || without_cache_diags(&res.output.diagnostics) != baseline.output.diagnostics
    {
        wrong.push("another result".to_owned());
    }
    if next.list_cache != ListCacheStatus::Hit || !picture_difference(baseline, &next).is_empty() {
        wrong.push(format!("next run {:?}", next.list_cache));
    }
    (!wrong.is_empty()).then(|| format!("{label}: {}", wrong.join(", ")))
}

#[test]
fn flipped_bytes_over_the_whole_entry_rebuild() {
    let dir = workspace();
    let baseline = uncached(dir.path(), FLIP_NODE);
    let (path, good) = stored_entry_for(dir.path(), FLIP_NODE);
    // Every byte of the header, the checksum's ends, and a fixed pseudo-random sample.
    let mut positions: Vec<usize> = (0..32).chain([good.len() - 32, good.len() - 1]).collect();
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    for _ in 0..64 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        positions.push((state % good.len() as u64) as usize);
    }
    let mut wrong = Vec::new();
    for &at in &positions {
        let mut bytes = good.clone();
        bytes[at] ^= 1 << (at % 8);
        fs::write(&path, bytes).expect("damage");
        wrong.extend(check_damaged_for(
            dir.path(),
            FLIP_NODE,
            &baseline,
            &format!("byte {at}"),
        ));
    }
    eprintln!("DAMAGE flips={} entry_len={}", positions.len(), good.len());
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn truncated_empty_wrong_version_and_foreign_entries_rebuild() {
    let dir = workspace();
    let baseline = uncached(dir.path(), NODE);
    let (path, good) = stored_entry(dir.path());

    let mut wrong_version = good[..good.len() - 32].to_vec();
    wrong_version[8] = wrong_version[8].wrapping_add(1);
    let checksum = Sha256::digest(&wrong_version);
    wrong_version.extend_from_slice(&checksum);

    clear_entries(dir.path());
    assert_eq!(
        render(dir.path(), "100:7").list_cache,
        ListCacheStatus::Stored
    );
    let foreign = fs::read(entries(dir.path()).pop().expect("entry")).expect("read");

    let cases: [(&str, Vec<u8>); 6] = [
        ("truncated by one", good[..good.len() - 1].to_vec()),
        ("truncated to half", good[..good.len() / 2].to_vec()),
        ("truncated to header", good[..12].to_vec()),
        ("empty", Vec::new()),
        ("wrong version", wrong_version),
        ("foreign entry", foreign),
    ];
    let mut wrong = Vec::new();
    for (label, bytes) in cases {
        fs::write(&path, bytes).expect("damage");
        wrong.extend(check_damaged(dir.path(), &baseline, label));
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn assert_unavailable(root: &Path, baseline: &RenderResult, label: &str) {
    for run in 0..2 {
        let res = render(root, NODE);
        assert_eq!(
            res.list_cache,
            ListCacheStatus::Unavailable,
            "{label} {run}"
        );
        assert_eq!(cache_diag_codes(&res), [UNAVAILABLE], "{label} {run}");
        assert_eq!(
            picture_difference(baseline, &res),
            Vec::<&str>::new(),
            "{label}"
        );
        assert_eq!(
            without_cache_diags(&res.output.diagnostics),
            baseline.output.diagnostics,
            "{label}"
        );
    }
}

#[test]
fn a_file_in_place_of_a_cache_folder_is_unavailable() {
    let mut wrong = Vec::new();
    for blocked in [".akort/design-cache/dl", ".akort/design-cache", ".akort"] {
        let dir = workspace();
        let baseline = uncached(dir.path(), NODE);
        write_file(dir.path(), blocked, b"in the way");
        let off = engine(dir.path()).render(FILE, Some(NODE), &off(&RenderRequest::default()));
        let on = engine(dir.path()).render(FILE, Some(NODE), &RenderRequest::default());
        match (off, on) {
            (Ok(_), Ok(res)) => {
                if res.list_cache != ListCacheStatus::Unavailable
                    || cache_diag_codes(&res) != [UNAVAILABLE]
                    || !picture_difference(&baseline, &res).is_empty()
                {
                    wrong.push(format!(
                        "{blocked}: {:?} {:?}",
                        res.list_cache,
                        brief(&res.output.diagnostics)
                    ));
                }
            }
            // The transaction lock lives below `.akort`, so nothing renders there, cache or not.
            (Err(a), Err(b)) if blocked == ".akort" && a.to_string() == b.to_string() => {}
            (off, on) => wrong.push(format!(
                "{blocked}: without the cache {:?}, with it {:?}",
                off.map(|r| r.list_cache).map_err(|e| e.to_string()),
                on.map(|r| r.list_cache).map_err(|e| e.to_string())
            )),
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[cfg(unix)]
#[test]
fn a_read_only_workspace_is_unavailable() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = workspace();
    let baseline = uncached(dir.path(), NODE);
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).expect("chmod");
    if fs::write(dir.path().join(".probe"), b"x").is_ok() {
        eprintln!("SKIP read-only: running with write access to mode 0555");
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).expect("restore");
        return;
    }
    let outcome = std::panic::catch_unwind(|| assert_unavailable(dir.path(), &baseline, "ro"));
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).expect("restore");
    outcome.expect("read-only workspace");
}

#[test]
fn the_cache_ignores_itself_and_leaves_the_gitignore_beside_a_fig() {
    let dir = workspace();
    let own = b"# mine\ntarget/\n";
    write_file(dir.path(), ".gitignore", own);
    assert_eq!(render(dir.path(), NODE).list_cache, ListCacheStatus::Stored);
    assert_eq!(render(dir.path(), NODE).list_cache, ListCacheStatus::Hit);
    let written = fs::read_to_string(dir.path().join(".akort/design-cache/.gitignore"))
        .expect("cache gitignore");
    assert_eq!(written.trim(), "*");
    assert_eq!(fs::read(dir.path().join(".gitignore")).expect("own"), own);
}
