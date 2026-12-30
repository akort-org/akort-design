use std::fs;
use std::path::{Component, Path, PathBuf};

use akort_design::engine::{CommitReport, DesignEngine, DesignEngineConfig};
use akort_design::error::{DesignError, DesignResult};
use akort_design::fs::{FileSection, WorkspaceFs};
use akort_design::ir::FilePrecondition;
use akort_design::kiwi::convert::{FigImportSource, import_fig_source_with_budget_and_limits};
use akort_design::lang::AkDesignFormatter;
use akort_design::limits::{HARD_MAX_PROJECT_TOTAL_BYTES, RequestMemoryBudget};
use akort_design::linker::MANIFEST_FILE;
use akort_design::source_path::strip_source_ext;
use akort_design::split_io::split_import::{
    plan_single_file_import_with_budget, split_import_with_budget,
};
use akort_design::split_io::{plan_project_gitignore, unreadable_texts};

use crate::args::{ParsedCmd, invalid_param};
use crate::{io_util, path_to_slash};

use super::{emit_commit, open_file};

const DIGEST_IGNORE_DIRS: &[&str] = &[".akort", ".git", "target", "node_modules"];

fn is_ignored_digest_path(rel_path: &str) -> bool {
    rel_path
        .split('/')
        .any(|seg| !seg.is_empty() && DIGEST_IGNORE_DIRS.contains(&seg))
}

/// Images stored directly in `assets/` do not count toward the project byte total.
fn is_workspace_image(rel_path: &str) -> bool {
    rel_path
        .strip_prefix("assets/")
        .filter(|name| !name.contains('/'))
        .and_then(|name| name.rsplit_once('.'))
        .is_some_and(|(_, ext)| {
            ["png", "jpg", "jpeg", "webp"]
                .iter()
                .any(|image_ext| ext.eq_ignore_ascii_case(image_ext))
        })
}

fn request_budget(engine: &DesignEngine) -> DesignResult<RequestMemoryBudget> {
    let effective = engine.peek_effective_limits()?;
    Ok(RequestMemoryBudget::new(effective.max_peak_request_bytes))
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
        run_import_with_root(Path::new(r), fig, out, split, cmd.engine_config()?)?
    } else if split {
        let dir = out.map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        fs::create_dir_all(&dir)?;
        let engine = DesignEngine::with_config(&dir, cmd.engine_config()?)?;
        match try_rel_inside(&dir, Path::new(fig)) {
            Some(rel) => engine.split_import(&rel)?,
            None => import_external(&engine, Path::new(fig), &request_budget(&engine)?, None)?,
        }
    } else if let Some(out_s) = out {
        let out_p = Path::new(out_s);
        let dir = out_p
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(dir)?;
        let stem = derive_stem(out_p.file_name().and_then(|s| s.to_str()), fig)?;
        let engine = DesignEngine::with_config(dir, cmd.engine_config()?)?;
        match try_rel_inside(dir, Path::new(fig)) {
            Some(rel) => engine.import(&rel, &stem)?,
            None => import_external(
                &engine,
                Path::new(fig),
                &request_budget(&engine)?,
                Some(&stem),
            )?,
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

    let budget = request_budget(&root_engine)?;
    // Open and preflight the jailed file before creating any output dir.
    let jailed_fig = if !fig_is_abs {
        Some(open_jailed_fig_locked(&root_engine, fig_rel)?)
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

    if let Some(section) = jailed_fig {
        let target = dest_engine.as_ref().unwrap_or(&root_engine);
        return commit_imported_fig(target, &section, &budget, stem.as_deref());
    }

    let abs_fig = Path::new(fig);
    let target = dest_engine.as_ref().unwrap_or(&root_engine);
    let stem = stem.as_deref();
    if let Some(rel) = try_rel_inside(&dest_dir, abs_fig) {
        import_from_jailed_root(target, &rel, target, &budget, stem)
    } else if let Some(rel) = try_rel_inside(root_path, abs_fig) {
        import_from_jailed_root(&root_engine, &rel, target, &budget, stem)
    } else {
        import_external(target, abs_fig, &budget, stem)
    }
}

fn commit_imported_fig(
    dest_engine: &DesignEngine,
    section: &FileSection,
    budget: &RequestMemoryBudget,
    stem: Option<&str>,
) -> DesignResult<CommitReport> {
    let peeked = dest_engine.peek_manifest_snapshot()?;
    let eff_budget = budget.with_effective_cap(peeked.effective_limits.max_peak_request_bytes);
    let (doc, assets) = import_fig_source_with_budget_and_limits(
        FigImportSource::File(section),
        &eff_budget,
        &peeked.effective_limits,
    )?;
    let (budgeted, gitignore_diagnostic) = dest_engine.tx().with_read_lock(|| {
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
        let mut budgeted = match stem {
            Some(s) => plan_single_file_import_with_budget(
                s,
                &doc,
                &assets,
                &existing_digests,
                &fmt,
                &peeked.effective_limits,
                &eff_budget,
            )?,
            None => split_import_with_budget(
                &doc,
                &assets,
                &existing_digests,
                &fmt,
                &peeked.effective_limits,
                &eff_budget,
            )?,
        };
        for write in &mut budgeted.plan.writes {
            if !existing_digests.contains_key(&write.rel_path)
                && is_ignored_digest_path(&write.rel_path)
            {
                let max_bytes = if is_workspace_image(&write.rel_path) {
                    HARD_MAX_PROJECT_TOTAL_BYTES
                } else {
                    peeked.effective_limits.max_project_total_bytes
                };
                write.precondition = match dest_engine
                    .fs()
                    .stat_digest_with_limit(&write.rel_path, max_bytes)
                {
                    Ok(digest) => FilePrecondition::from_digest(&digest),
                    Err(DesignError::NotFound(_)) => FilePrecondition::Absent,
                    Err(err) => return Err(err),
                };
            }
        }
        let gitignore_diagnostic = plan_project_gitignore(
            dest_engine.fs(),
            &mut budgeted,
            &peeked.effective_limits,
            &eff_budget,
        )?;
        Ok((budgeted, gitignore_diagnostic))
    })?;
    let diagnostics = doc
        .preserved
        .as_ref()
        .map(|p| p.import_diagnostics().to_capability_diagnostics())
        .unwrap_or_default();
    drop((doc, assets));
    let mut report = dest_engine.tx().commit_edit_plan_with_budget(
        &budgeted.plan,
        &peeked.effective_limits,
        Some(&peeked.manifest_precondition),
        &eff_budget,
    )?;
    report.diagnostics = diagnostics;
    report.diagnostics.extend(budgeted.diagnostics);
    report.diagnostics.extend(gitignore_diagnostic);
    report.diagnostics.extend(peeked.raised_limits.clone());
    let unread = unreadable_texts(&budgeted.plan, &peeked.effective_limits);
    report.diagnostics.extend(unread);
    Ok(report)
}

fn open_jailed_fig_locked(engine: &DesignEngine, fig_rel: &str) -> DesignResult<FileSection> {
    engine.with_peeked_read_fence(|peeked| {
        let _digests = engine.collect_and_verify_workspace_digests(peeked)?;
        engine.open_fig_section(fig_rel, &peeked.effective_limits)
    })
}

fn import_from_jailed_root(
    root_engine: &DesignEngine,
    fig_rel: &str,
    dest_engine: &DesignEngine,
    budget: &RequestMemoryBudget,
    stem: Option<&str>,
) -> DesignResult<CommitReport> {
    let section = open_jailed_fig_locked(root_engine, fig_rel)?;
    commit_imported_fig(dest_engine, &section, budget, stem)
}

fn import_external(
    engine: &DesignEngine,
    fig: &Path,
    budget: &RequestMemoryBudget,
    stem: Option<&str>,
) -> DesignResult<CommitReport> {
    let effective = engine.peek_effective_limits()?;
    let section = FileSection::open_external(fig)?;
    section.preflight_fig(&effective)?;
    commit_imported_fig(engine, &section, budget, stem)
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

/// Keeps a source extension that `--out` names.
fn derive_stem(out: Option<&str>, fig: &str) -> DesignResult<String> {
    let raw = match out {
        Some(o) => o.to_owned(),
        None => Path::new(fig)
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| invalid_param(format!("invalid `{fig}`")))?
            .to_owned(),
    };
    if strip_source_ext(&raw).unwrap_or(&raw).trim().is_empty() {
        return Err(invalid_param("empty output stem"));
    }
    Ok(raw)
}
