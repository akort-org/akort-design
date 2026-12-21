use std::fs;
use std::path::{Component, Path, PathBuf};

use akort_design::assets::enforce_budget_ceiling;
use akort_design::engine::{CommitReport, DesignEngine, DesignEngineConfig};
use akort_design::error::{DesignError, DesignResult};
use akort_design::fs::WorkspaceFs;
use akort_design::ir::FilePrecondition;
use akort_design::kiwi::convert::import_fig_with_budget_and_limits;
use akort_design::lang::AkDesignFormatter;
use akort_design::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};
use akort_design::linker::{MANIFEST_FILE, PeekedManifestSnapshot};
use akort_design::split_io::{plan_single_file_import_with_limits, split_import_with_limits};

use crate::args::{ParsedCmd, invalid_param};
use crate::{io_util, path_to_slash};

use super::{emit_commit, open_file};

const DIGEST_IGNORE_DIRS: &[&str] = &[".akort", ".git", "target", "node_modules"];

fn is_ignored_digest_path(rel_path: &str) -> bool {
    rel_path
        .split('/')
        .any(|seg| !seg.is_empty() && DIGEST_IGNORE_DIRS.contains(&seg))
}

pub(super) fn run_import(cmd: &ParsedCmd) -> DesignResult<u8> {
    let (fig, out) = (cmd.pos(0), cmd.opt("--out"));
    let split = cmd.has("--split")
        || out.is_some_and(|p| {
            let pp = Path::new(p);
            p.ends_with('/')
                || p.ends_with('\\')
                || match cmd.root.as_deref() {
                    Some(r) if !pp.is_absolute() => io_util::validate_jailed_rel_components(p)
                        .is_ok_and(|parts| io_util::is_existing_jailed_dir(Path::new(r), &parts)),
                    _ => pp.is_dir(),
                }
        });
    let commit = if let Some(r) = cmd.root.as_deref() {
        run_import_with_root(Path::new(r), fig, out, split, cmd.engine_config())?
    } else if split {
        let dir = out.map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        fs::create_dir_all(&dir)?;
        let engine = DesignEngine::with_config(&dir, cmd.engine_config())?;
        match try_rel_inside(&dir, Path::new(fig)) {
            Some(rel) => engine.split_import(&rel)?,
            None => import_external(&engine, Path::new(fig), None)?,
        }
    } else if let Some(out_s) = out {
        let out_p = Path::new(out_s);
        let dir = out_p
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(dir)?;
        let stem = derive_stem(out_p.file_name().and_then(|s| s.to_str()), fig)?;
        let engine = DesignEngine::with_config(dir, cmd.engine_config())?;
        match try_rel_inside(dir, Path::new(fig)) {
            Some(rel) => engine.import(&rel, &stem)?,
            None => import_external(&engine, Path::new(fig), Some(&stem))?,
        }
    } else {
        let (engine, rel) = open_file(cmd)?;
        engine.import(&rel, &derive_stem(None, fig)?)?
    };
    emit_commit(cmd.json, &format!("Imported `{fig}`"), &commit)?;
    Ok(0)
}

enum RootImportDest {
    Root,
    JailedSubdir(Vec<String>),
    ExternalDir(PathBuf),
}

fn dest_from_parts(parts: Vec<String>) -> RootImportDest {
    if parts.is_empty() {
        RootImportDest::Root
    } else {
        RootImportDest::JailedSubdir(parts)
    }
}

fn file_dest_from_parts(
    out_s: &str,
    parts: Vec<String>,
    fig: &str,
) -> DesignResult<(RootImportDest, Option<String>)> {
    let Some((file_part, parent_parts)) = parts.split_last() else {
        return Err(invalid_param(format!("invalid output path `{out_s}`")));
    };
    let stem = derive_stem(Some(file_part.as_str()), fig)?;
    Ok((dest_from_parts(parent_parts.to_vec()), Some(stem)))
}

fn plan_root_import_dest(
    root_path: &Path,
    canon_root: &Path,
    fig: &str,
    out: Option<&str>,
    split: bool,
) -> DesignResult<(RootImportDest, Option<String>)> {
    let Some(out_s) = out else {
        let stem = (!split).then(|| derive_stem(None, fig)).transpose()?;
        return Ok((RootImportDest::Root, stem));
    };
    if split {
        let dest = if Path::new(out_s).is_absolute() {
            match try_rel_under_root(root_path, canon_root, Path::new(out_s)) {
                Some(rel) => dest_from_parts(io_util::validate_jailed_rel_components(&rel)?),
                None => RootImportDest::ExternalDir(PathBuf::from(out_s)),
            }
        } else {
            dest_from_parts(io_util::validate_jailed_rel_components(out_s)?)
        };
        return Ok((dest, None));
    }
    if Path::new(out_s).is_absolute() {
        if let Some(rel) = try_rel_under_root(root_path, canon_root, Path::new(out_s)) {
            return file_dest_from_parts(
                out_s,
                io_util::validate_jailed_rel_components(&rel)?,
                fig,
            );
        }
        let out_p = Path::new(out_s);
        let file_name = out_p
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| invalid_param(format!("invalid output path `{out_s}`")))?;
        let dir = out_p
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("/"))
            .to_path_buf();
        return Ok((
            RootImportDest::ExternalDir(dir),
            Some(derive_stem(Some(file_name), fig)?),
        ));
    }
    file_dest_from_parts(out_s, io_util::validate_jailed_rel_components(out_s)?, fig)
}

fn run_import_with_root(
    root_path: &Path,
    fig: &str,
    out: Option<&str>,
    split: bool,
    config: DesignEngineConfig,
) -> DesignResult<CommitReport> {
    let root_engine = DesignEngine::with_config(root_path, config)?;
    let canon_root = fs::canonicalize(root_path)?;
    let (dest_plan, stem) = plan_root_import_dest(root_path, &canon_root, fig, out, split)?;
    let fig_is_abs = Path::new(fig).is_absolute();
    let fig_rel = fig.strip_prefix("./").unwrap_or(fig);

    let root_effective = root_engine.peek_effective_limits()?;
    let budget = RequestMemoryBudget::new(root_effective.max_peak_request_bytes);
    // Single capped jailed read before creating any output dir avoids stat_digest double-read.
    let preloaded_fig = if !fig_is_abs {
        Some(read_jailed_fig_locked(&root_engine, fig_rel, &budget)?)
    } else {
        None
    };

    let (dest_dir, dest_engine) = match dest_plan {
        RootImportDest::Root => (root_path.to_path_buf(), None),
        RootImportDest::JailedSubdir(parts) => {
            #[cfg(unix)]
            {
                let v = io_util::ensure_jailed_subdir(
                    root_engine.fs().clone_root_fd()?,
                    &canon_root,
                    &parts,
                )?;
                let eng = DesignEngine::from_verified_root_fd(
                    v.path.display().to_string(),
                    v.fd,
                    root_engine.config().clone(),
                )?;
                (v.path, Some(eng))
            }
            #[cfg(not(unix))]
            {
                let v = io_util::ensure_jailed_subdir(&canon_root, &parts)?;
                (
                    v.path.clone(),
                    Some(DesignEngine::with_config(
                        &v.path,
                        root_engine.config().clone(),
                    )?),
                )
            }
        }
        RootImportDest::ExternalDir(dir) => {
            fs::create_dir_all(&dir)?;
            let is_root = fs::canonicalize(&dir).ok().as_deref() == Some(canon_root.as_path());
            let eng = (!is_root)
                .then(|| DesignEngine::with_config(&dir, root_engine.config().clone()))
                .transpose()?;
            (dir, eng)
        }
    };

    if let Some((fig_bytes, fig_res)) = preloaded_fig {
        let target = dest_engine.as_ref().unwrap_or(&root_engine);
        return commit_imported_fig_bytes(target, fig_bytes, fig_res, &budget, stem.as_deref());
    }

    let abs_fig = Path::new(fig);
    let Some(dest_engine) = dest_engine else {
        return match try_rel_inside(root_path, abs_fig) {
            Some(rel) => import_from_jailed_root(&root_engine, &rel, &root_engine, stem.as_deref()),
            None => import_external(&root_engine, abs_fig, stem.as_deref()),
        };
    };
    if let Some(rel) = try_rel_inside(&dest_dir, abs_fig) {
        import_from_jailed_root(&dest_engine, &rel, &dest_engine, stem.as_deref())
    } else if let Some(rel) = try_rel_inside(root_path, abs_fig) {
        import_from_jailed_root(&root_engine, &rel, &dest_engine, stem.as_deref())
    } else {
        import_external(&dest_engine, abs_fig, stem.as_deref())
    }
}

fn read_jailed_fig_once(
    engine: &DesignEngine,
    rel_path: &str,
    effective: &DesignLimits,
    max_bytes: usize,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    enforce_budget_ceiling(budget)?;
    let cap = max_bytes.min(budget.limit_bytes());
    let mut reservation = budget.try_reserve(cap)?;
    let bytes = engine.read_workspace_bytes_with_limits(rel_path, effective, cap)?;
    let resident = bytes.capacity().max(bytes.len());
    if resident != reservation.bytes() {
        reservation.resize(resident)?;
    }
    Ok((bytes, reservation))
}

fn verify_manifest_unchanged(
    engine: &DesignEngine,
    peeked: &PeekedManifestSnapshot,
) -> DesignResult<()> {
    let current_sha = match engine
        .fs()
        .stat_digest_with_limit(MANIFEST_FILE, peeked.effective_limits.max_source_bytes)
    {
        Ok(digest) => Some(digest.sha256),
        Err(DesignError::NotFound(_)) => None,
        Err(err) => return Err(err),
    };
    if current_sha.as_deref() != peeked.manifest_sha256.as_deref() {
        return Err(DesignError::Merge(
            "manifest `akdesign.toml` changed concurrently after limits peek".to_owned(),
        ));
    }
    Ok(())
}

fn commit_imported_fig_bytes(
    dest_engine: &DesignEngine,
    fig_bytes: Vec<u8>,
    fig_res: MemoryReservation,
    budget: &RequestMemoryBudget,
    stem: Option<&str>,
) -> DesignResult<CommitReport> {
    let peeked = dest_engine.peek_manifest_snapshot()?;
    let eff_budget = budget.with_effective_cap(peeked.effective_limits.max_peak_request_bytes);
    let (doc, assets) =
        import_fig_with_budget_and_limits(&fig_bytes, &eff_budget, &peeked.effective_limits)?;
    drop((fig_bytes, fig_res));
    let plan = dest_engine.tx().with_read_lock(|| {
        let existing_digests =
            dest_engine.collect_workspace_digests_for_limits(&peeked.effective_limits)?;
        if existing_digests
            .get(MANIFEST_FILE)
            .map(|d| d.sha256.as_str())
            != peeked.manifest_sha256.as_deref()
        {
            return Err(DesignError::Merge(
                "manifest `akdesign.toml` changed concurrently after limits peek".to_owned(),
            ));
        }
        let fmt = AkDesignFormatter::new();
        let mut plan = match stem {
            Some(s) => plan_single_file_import_with_limits(
                s,
                &doc,
                &assets,
                &existing_digests,
                &fmt,
                &peeked.effective_limits,
            )?,
            None => split_import_with_limits(
                &doc,
                &assets,
                &existing_digests,
                &fmt,
                &peeked.effective_limits,
            )?,
        };
        for write in &mut plan.writes {
            if !existing_digests.contains_key(&write.rel_path)
                && is_ignored_digest_path(&write.rel_path)
            {
                write.precondition = match dest_engine.fs().stat_digest_with_limit(
                    &write.rel_path,
                    peeked.effective_limits.max_project_total_bytes,
                ) {
                    Ok(digest) => FilePrecondition::from_digest(&digest),
                    Err(DesignError::NotFound(_)) => FilePrecondition::Absent,
                    Err(err) => return Err(err),
                };
            }
        }
        Ok(plan)
    })?;
    drop((doc, assets));
    dest_engine.tx().commit_edit_plan_with_limits(
        &plan,
        &peeked.effective_limits,
        Some(&peeked.manifest_precondition),
    )
}

fn read_jailed_fig_locked(
    engine: &DesignEngine,
    fig_rel: &str,
    budget: &RequestMemoryBudget,
) -> DesignResult<(Vec<u8>, MemoryReservation)> {
    let peeked = engine.peek_manifest_snapshot()?;
    let max_fig = peeked.effective_limits.max_fig_input_bytes;
    let eff_budget = budget.with_effective_cap(peeked.effective_limits.max_peak_request_bytes);
    engine.tx().with_read_lock(|| {
        verify_manifest_unchanged(engine, &peeked)?;
        read_jailed_fig_once(
            engine,
            fig_rel,
            &peeked.effective_limits,
            max_fig,
            &eff_budget,
        )
    })
}

fn import_from_jailed_root(
    root_engine: &DesignEngine,
    fig_rel: &str,
    dest_engine: &DesignEngine,
    stem: Option<&str>,
) -> DesignResult<CommitReport> {
    let root_effective = root_engine.peek_effective_limits()?;
    let dest_effective = dest_engine.peek_effective_limits()?;
    let cap = root_effective
        .max_peak_request_bytes
        .min(dest_effective.max_peak_request_bytes);
    let budget = RequestMemoryBudget::new(cap);
    let (bytes, bytes_res) = read_jailed_fig_locked(root_engine, fig_rel, &budget)?;
    commit_imported_fig_bytes(dest_engine, bytes, bytes_res, &budget, stem)
}

fn import_external(
    engine: &DesignEngine,
    fig: &Path,
    stem: Option<&str>,
) -> DesignResult<CommitReport> {
    let effective = engine.peek_effective_limits()?;
    let budget = RequestMemoryBudget::new(effective.max_peak_request_bytes);
    let (bytes, bytes_res) =
        io_util::read_regular_file_budgeted(fig, effective.max_fig_input_bytes, &budget)?;
    commit_imported_fig_bytes(engine, bytes, bytes_res, &budget, stem)
}

fn try_rel_under_root(root_path: &Path, canon_root: &Path, abs_path: &Path) -> Option<String> {
    let has_disallowed = |p: &Path| {
        p.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    };
    if let Some(rel) = abs_path
        .strip_prefix(root_path)
        .ok()
        .or_else(|| abs_path.strip_prefix(canon_root).ok())
        && !has_disallowed(rel)
    {
        return Some(path_to_slash(rel));
    }
    let mut tail = Vec::new();
    let mut cur = abs_path;
    loop {
        if let Ok(canon_cur) = fs::canonicalize(cur) {
            if let Ok(prefix_rel) = canon_cur.strip_prefix(canon_root) {
                let mut combined = prefix_rel.to_path_buf();
                for part in tail.into_iter().rev() {
                    combined.push(part);
                }
                if !has_disallowed(&combined) {
                    return Some(path_to_slash(&combined));
                }
            }
            return None;
        }
        tail.push(cur.file_name()?.to_os_string());
        cur = cur.parent()?;
    }
}

fn try_rel_inside(root: &Path, path: &Path) -> Option<String> {
    if fs::symlink_metadata(path)
        .ok()
        .is_some_and(|m| m.file_type().is_symlink())
    {
        return None;
    }
    let ar = fs::canonicalize(root).ok()?;
    let ap = if path.is_absolute() {
        fs::canonicalize(path).ok()?
    } else {
        fs::canonicalize(std::env::current_dir().ok()?.join(path)).ok()?
    };
    ap.strip_prefix(&ar).ok().map(path_to_slash)
}

fn derive_stem(out: Option<&str>, fig: &str) -> DesignResult<String> {
    let raw = match out {
        Some(o) => o.strip_suffix(".akdesign").unwrap_or(o).to_owned(),
        None => Path::new(fig)
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| invalid_param(format!("invalid `{fig}`")))?
            .to_owned(),
    };
    if raw.trim().is_empty() {
        return Err(invalid_param("empty output stem"));
    }
    Ok(raw)
}
