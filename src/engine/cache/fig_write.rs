//! Cache-directory error classification and `.fig` persistence with optional in-memory fallback.

use std::io::{BufWriter, Write as _};

use crate::assets::WorkspaceAssetStore;
use crate::engine::cache::{
    DESIGN_CACHE_DIR, artifact_bytes_len, cache_rel_path, write_cached_diagnostics,
};
use crate::error::{DesignError, DesignResult};
use crate::fs::JailedFs;
use crate::fs_section::STREAM_CHUNK_BYTES;
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, CompiledFigArtifact, PreparedRenderData,
    extend_diagnostics_dedup,
};
use crate::kiwi::convert::{compile_fig_to_writer_with_diagnostics, compile_fig_with_diagnostics};
use crate::limits::{DesignLimits, MemoryReservation, RequestMemoryBudget};
use crate::linker::sha256_hex;

/// True when `err` indicates `.akort/design-cache` cannot be accessed or written by the filesystem.
pub(crate) fn is_cache_fs_error(err: &DesignError) -> bool {
    match err {
        DesignError::Io(io_err) => is_cache_io_error(io_err),
        DesignError::PathOutsideRoot { path, .. } => {
            path == DESIGN_CACHE_DIR
                || path
                    .strip_prefix(DESIGN_CACHE_DIR)
                    .is_some_and(|rest| rest.starts_with('/'))
        }
        _ => false,
    }
}

pub(crate) fn is_cache_io_error(err: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    if matches!(
        err.kind(),
        ErrorKind::PermissionDenied
            | ErrorKind::ReadOnlyFilesystem
            | ErrorKind::StorageFull
            | ErrorKind::NotADirectory
            | ErrorKind::IsADirectory
            | ErrorKind::AlreadyExists
    ) {
        return true;
    }
    #[cfg(unix)]
    if let Some(errno) = rustix::io::Errno::from_io_error(err) {
        return matches!(
            errno,
            rustix::io::Errno::ACCESS
                | rustix::io::Errno::PERM
                | rustix::io::Errno::ROFS
                | rustix::io::Errno::NOSPC
                | rustix::io::Errno::DQUOT
                | rustix::io::Errno::NOTDIR
                | rustix::io::Errno::ISDIR
                | rustix::io::Errno::EXIST
        );
    }
    false
}

/// Records whether an I/O error originated while writing to the cache stream rather than reading inputs.
struct CacheWriteTracker<'a, W> {
    inner: W,
    write_err: &'a mut Option<bool>,
}

impl<W: std::io::Write> std::io::Write for CacheWriteTracker<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.inner.write(buf).inspect_err(|err| {
            self.write_err.get_or_insert(is_cache_io_error(err));
        })
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush().inspect_err(|err| {
            self.write_err.get_or_insert(is_cache_io_error(err));
        })
    }
}

pub(in crate::engine) enum WrittenFig {
    OnDisk {
        artifact: CompiledFigArtifact,
        diagnostics: Vec<CapabilityDiagnostic>,
    },
    InMemory {
        artifact: CompiledFigArtifact,
        fig_bytes: Vec<u8>,
        guard: MemoryReservation,
        diagnostics: Vec<CapabilityDiagnostic>,
        fallback_reason: String,
    },
}

pub(in crate::engine) enum CacheLookupStep {
    Hit {
        artifact: CompiledFigArtifact,
        diagnostics: Vec<CapabilityDiagnostic>,
    },
    Miss {
        fallback_reason: Option<String>,
    },
}

pub(in crate::engine) fn lookup_cached_fig_or_fallback(
    fs: &JailedFs,
    cache_key: &str,
    budget: &RequestMemoryBudget,
    allow_in_memory_fallback: bool,
) -> DesignResult<CacheLookupStep> {
    let hash_buffer = budget.try_reserve(STREAM_CHUNK_BYTES)?;
    let lookup_res = crate::engine::cache::lookup_cached_fig(fs, cache_key);
    drop(hash_buffer);
    match lookup_res {
        Ok(Some(artifact)) => {
            let diagnostics = crate::engine::cache::read_cached_diagnostics(fs, cache_key, budget)?;
            Ok(CacheLookupStep::Hit {
                artifact,
                diagnostics,
            })
        }
        Ok(None) => Ok(CacheLookupStep::Miss {
            fallback_reason: None,
        }),
        Err(err) if allow_in_memory_fallback && is_cache_fs_error(&err) => {
            Ok(CacheLookupStep::Miss {
                fallback_reason: Some(err.to_string()),
            })
        }
        Err(err) => Err(err),
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::engine) fn write_or_compile_fig_in_memory(
    fs: &JailedFs,
    cache_key: &str,
    doc: std::borrow::Cow<'_, AkDesignDocument>,
    assets: WorkspaceAssetStore,
    prepared: Option<PreparedRenderData>,
    mut diagnostics: Vec<CapabilityDiagnostic>,
    budget: &RequestMemoryBudget,
    limits: &DesignLimits,
    mut fallback_reason: Option<String>,
    allow_in_memory_fallback: bool,
) -> DesignResult<WrittenFig> {
    if fallback_reason.is_none() {
        let cache_rel = cache_rel_path(cache_key);
        let write_buffer = budget.try_reserve(STREAM_CHUNK_BYTES)?;
        let mut encoded = None;
        let mut closure_entered = false;
        let mut stream_write_err: Option<bool> = None;
        let mut diag_write_fs_err = false;
        let mut streamed_diags = diagnostics.clone();
        let write_res = fs.write_atomic_stream(&cache_rel, &mut |file| {
            closure_entered = true;
            let mut out = CacheWriteTracker {
                inner: BufWriter::with_capacity(STREAM_CHUNK_BYTES, file),
                write_err: &mut stream_write_err,
            };
            let (stream, export_diagnostics) = compile_fig_to_writer_with_diagnostics(
                doc.as_ref(),
                assets.as_asset_store(),
                prepared.as_ref(),
                &mut out,
                budget,
                limits,
            )?;
            out.flush()?;
            encoded = Some(stream);
            extend_diagnostics_dedup(&mut streamed_diags, export_diagnostics);
            if let Err(err) = write_cached_diagnostics(fs, cache_key, &streamed_diags) {
                diag_write_fs_err = is_cache_fs_error(&err);
                return Err(err);
            }
            Ok(())
        });
        drop(write_buffer);
        match write_res {
            Ok(()) => {
                let encoded = encoded.ok_or_else(|| {
                    DesignError::Internal(format!(
                        "`{cache_rel}` was written without encoding a file"
                    ))
                })?;
                return Ok(WrittenFig::OnDisk {
                    artifact: CompiledFigArtifact {
                        path: cache_rel,
                        sha256: encoded.sha256,
                        bytes_len: artifact_bytes_len(encoded.bytes_len)?,
                        cache_hit: false,
                    },
                    diagnostics: streamed_diags,
                });
            }
            Err(err)
                if allow_in_memory_fallback
                    && (stream_write_err == Some(true)
                        || diag_write_fs_err
                        || (!closure_entered && is_cache_fs_error(&err))
                        || (encoded.is_some() && is_cache_fs_error(&err))) =>
            {
                fallback_reason = Some(err.to_string());
            }
            Err(err) => return Err(err),
        }
    }

    let (fig_bytes, export_diagnostics) = compile_fig_with_diagnostics(
        doc.as_ref(),
        assets.as_asset_store(),
        prepared.as_ref(),
        budget,
        limits,
    )?;
    extend_diagnostics_dedup(&mut diagnostics, export_diagnostics);
    drop((prepared, assets, doc));
    let artifact = CompiledFigArtifact {
        path: String::new(),
        sha256: sha256_hex(&fig_bytes),
        bytes_len: fig_bytes.len(),
        cache_hit: false,
    };
    let guard = budget.try_reserve(fig_bytes.len())?;
    Ok(WrittenFig::InMemory {
        artifact,
        fig_bytes,
        guard,
        diagnostics,
        fallback_reason: fallback_reason.unwrap_or_else(|| {
            "compiled `.fig` could not be stored in `.akort/design-cache`".to_owned()
        }),
    })
}
