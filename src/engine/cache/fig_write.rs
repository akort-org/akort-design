//! Cache-directory error classification, and the one way in which a compiled `.fig` is written.

use std::borrow::Cow;
use std::io::{BufWriter, Error, Write};

use crate::assets::WorkspaceAssetStore;
use crate::engine::CompiledFig;
use crate::engine::cache::{
    DESIGN_CACHE_DIR, artifact_bytes_len, cache_rel_path, write_cached_diagnostics,
};
use crate::error::{DesignError, DesignResult};
use crate::fs::JailedFs;
use crate::fs_section::scratch::{MemoryFile, temp_folder, unnamed_file_in};
use crate::fs_section::{FileSection, STREAM_CHUNK_BYTES, design_from_io};
use crate::ir::{
    AkDesignDocument, CapabilityDiagnostic, CompiledFigArtifact, PreparedRenderData,
    extend_diagnostics_dedup,
};
use crate::kiwi::convert::{CompiledFigStream, compile_fig_to_writer_with_diagnostics};
use crate::limits::{DesignLimits, RequestMemoryBudget};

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

/// Records whether an I/O error came from the file that is written rather than from an input that is read.
struct WriteTracker<'a, W> {
    inner: W,
    /// Whether the first such error says that the cache folder cannot be used.
    write_err: &'a mut Option<bool>,
}

impl<W: std::io::Write> std::io::Write for WriteTracker<'_, W> {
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

/// A compiled `.fig` that the design cache could not take; it exists as long as `section` does.
pub(in crate::engine) struct UnkeptFig {
    pub(in crate::engine) section: FileSection,
    /// Why the cache could not take it, and why the temporary folder could not either if it is in memory.
    pub(in crate::engine) reason: String,
}

pub(in crate::engine) struct WrittenFig {
    /// Its `path` is empty when the file is `unkept`.
    pub(in crate::engine) artifact: CompiledFigArtifact,
    pub(in crate::engine) diagnostics: Vec<CapabilityDiagnostic>,
    pub(in crate::engine) unkept: Option<UnkeptFig>,
}

impl WrittenFig {
    /// For callers that asked for a file in the cache.
    pub(in crate::engine) fn into_kept(self) -> DesignResult<CompiledFig> {
        if self.unkept.is_some() {
            return Err(DesignError::Internal(
                "a compiled file was not kept although its caller needs it in the cache".to_owned(),
            ));
        }
        Ok(CompiledFig {
            artifact: self.artifact,
            diagnostics: self.diagnostics,
        })
    }
}

pub(in crate::engine) enum CacheLookupStep {
    Hit {
        artifact: CompiledFigArtifact,
        diagnostics: Vec<CapabilityDiagnostic>,
    },
    Miss {
        /// Set when the cache folder cannot be read, so there is no use in writing to it.
        unusable: Option<String>,
    },
}

pub(in crate::engine) fn lookup_cached_fig_step(
    fs: &JailedFs,
    cache_key: &str,
    budget: &RequestMemoryBudget,
    may_stay_unkept: bool,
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
        Ok(None) => Ok(CacheLookupStep::Miss { unusable: None }),
        Err(err) if may_stay_unkept && is_cache_fs_error(&err) => Ok(CacheLookupStep::Miss {
            unusable: Some(err.to_string()),
        }),
        Err(err) => Err(err),
    }
}

/// What the streamed encoder reads, and the memory and limits it runs under.
pub(in crate::engine) struct FigEncoder<'a> {
    pub(in crate::engine) doc: Cow<'a, AkDesignDocument>,
    pub(in crate::engine) assets: WorkspaceAssetStore,
    pub(in crate::engine) prepared: Option<PreparedRenderData>,
    /// About the document, before what the encoder adds.
    pub(in crate::engine) diagnostics: Vec<CapabilityDiagnostic>,
    pub(in crate::engine) budget: &'a RequestMemoryBudget,
    pub(in crate::engine) limits: &'a DesignLimits,
}

type EncodedFig = (CompiledFigStream, Vec<CapabilityDiagnostic>);

impl FigEncoder<'_> {
    /// Every file is written here, wherever it lies. The caller has reserved [`STREAM_CHUNK_BYTES`] before it opened `out`.
    fn encode_to(
        &self,
        out: &mut dyn Write,
        write_err: &mut Option<bool>,
    ) -> DesignResult<EncodedFig> {
        let mut out = WriteTracker {
            inner: BufWriter::with_capacity(STREAM_CHUNK_BYTES, out),
            write_err,
        };
        let (stream, exported) = compile_fig_to_writer_with_diagnostics(
            self.doc.as_ref(),
            self.assets.as_asset_store(),
            self.prepared.as_ref(),
            &mut out,
            self.budget,
            self.limits,
        )?;
        out.flush().map_err(design_from_io)?;
        let mut diagnostics = self.diagnostics.clone();
        extend_diagnostics_dedup(&mut diagnostics, exported);
        Ok((stream, diagnostics))
    }

    /// Writes the file into the design cache, or, if that cannot take it and `may_stay_unkept`, where only this request sees it.
    pub(in crate::engine) fn write(
        self,
        fs: &JailedFs,
        cache_key: &str,
        unusable: Option<String>,
        may_stay_unkept: bool,
    ) -> DesignResult<WrittenFig> {
        let reason = match unusable {
            Some(reason) => reason,
            None => match self.write_to_cache(fs, cache_key)? {
                Ok(written) => return Ok(written),
                Err(err) if may_stay_unkept => err.to_string(),
                Err(err) => return Err(err),
            },
        };
        self.write_unkept(reason)
    }

    /// The inner error is one of the cache folder; every other one would come back wherever the file is written.
    fn write_to_cache(
        &self,
        fs: &JailedFs,
        cache_key: &str,
    ) -> DesignResult<Result<WrittenFig, DesignError>> {
        let cache_rel = cache_rel_path(cache_key);
        // A request without this memory leaves no folder behind.
        let _buffer = self.budget.try_reserve(STREAM_CHUNK_BYTES)?;
        let mut encoded: Option<EncodedFig> = None;
        let mut has_started = false;
        let mut write_err = None;
        let mut is_sidecar_err = false;
        let result = fs.write_atomic_stream(&cache_rel, &mut |file| {
            has_started = true;
            let (stream, diagnostics) = self.encode_to(file, &mut write_err)?;
            if let Err(err) = write_cached_diagnostics(fs, cache_key, &diagnostics) {
                is_sidecar_err = is_cache_fs_error(&err);
                return Err(err);
            }
            encoded = Some((stream, diagnostics));
            Ok(())
        });
        if let Err(err) = result {
            let is_outside_encoder = !has_started || encoded.is_some();
            let is_of_folder = write_err == Some(true)
                || is_sidecar_err
                || (is_outside_encoder && is_cache_fs_error(&err));
            return if is_of_folder { Ok(Err(err)) } else { Err(err) };
        }
        let (stream, diagnostics) = encoded.ok_or_else(|| {
            DesignError::Internal(format!("`{cache_rel}` was written without encoding a file"))
        })?;
        Ok(Ok(WrittenFig {
            artifact: artifact_of(stream, cache_rel)?,
            diagnostics,
            unkept: None,
        }))
    }

    /// Into a file without a name in the temporary folder, or into charged memory if that folder cannot take it either.
    fn write_unkept(&self, cache_reason: String) -> DesignResult<WrittenFig> {
        let _buffer = self.budget.try_reserve(STREAM_CHUNK_BYTES)?;
        let (section, reason, (stream, diagnostics)) = match self.write_to_temp_folder()? {
            Ok((section, encoded)) => (section, cache_reason, encoded),
            Err(temp_reason) => {
                let mut file = MemoryFile::new(self.budget)?;
                let encoded = self.encode_to(&mut file, &mut None)?;
                let reason = format!(
                    "{cache_reason}; it is held in memory, because the temporary folder cannot be used either: {temp_reason}"
                );
                (
                    FileSection::from_memory(file, UNKEPT_LABEL),
                    reason,
                    encoded,
                )
            }
        };
        Ok(WrittenFig {
            artifact: artifact_of(stream, String::new())?,
            diagnostics,
            unkept: Some(UnkeptFig { section, reason }),
        })
    }

    /// The inner error says why the folder cannot be used.
    fn write_to_temp_folder(&self) -> DesignResult<Result<(FileSection, EncodedFig), String>> {
        let opened = temp_folder().and_then(|dir| match unnamed_file_in(&dir) {
            Ok(file) => Ok((dir, file)),
            Err(err) => Err(Error::new(
                err.kind(),
                format!("`{}`: {err}", dir.display()),
            )),
        });
        let (dir, mut file) = match opened {
            Ok(opened) => opened,
            Err(err) => return Ok(Err(err.to_string())),
        };
        let mut write_err = None;
        match self.encode_to(&mut file, &mut write_err) {
            Ok(encoded) => {
                let section = FileSection::from_file(file, UNKEPT_LABEL)?;
                Ok(Ok((section, encoded)))
            }
            Err(err) if write_err.is_some() => Ok(Err(format!("`{}`: {err}", dir.display()))),
            Err(err) => Err(err),
        }
    }
}

const UNKEPT_LABEL: &str = "compiled .fig outside the design cache";

fn artifact_of(stream: CompiledFigStream, path: String) -> DesignResult<CompiledFigArtifact> {
    Ok(CompiledFigArtifact {
        path,
        sha256: stream.sha256,
        bytes_len: artifact_bytes_len(stream.bytes_len)?,
        cache_hit: false,
    })
}
