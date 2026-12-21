use std::io::{self, Write};

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::error::{DesignError, DesignResult};
use crate::ir::property::to_property_value;

/// Computes lowercase 64-character hex SHA-256 of raw bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

struct Sha256Writer(Sha256);

impl Sha256Writer {
    fn new() -> Self {
        Self(Sha256::new())
    }

    fn finalize_hex(self) -> String {
        hex::encode(self.0.finalize())
    }
}

impl Write for Sha256Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Canonical sorted-key JSON serializer for deterministic baseline hashing.
pub struct CanonicalJsonSerializer;

impl CanonicalJsonSerializer {
    /// Serializes `value` with lexicographically sorted object keys and `-0.0 -> 0.0` normalization into `writer`.
    pub fn write_canonical_json<T: Serialize + ?Sized, W: Write>(
        writer: &mut W,
        value: &T,
    ) -> DesignResult<()> {
        let prop = to_property_value(value)?;
        serde_json::to_writer(writer, &prop)
            .map_err(|err| DesignError::Codec(format!("failed to write canonical JSON: {err}")))
    }

    /// Serializes `value` into a compact, sorted-key canonical JSON string.
    pub fn to_canonical_json_string<T: Serialize + ?Sized>(value: &T) -> DesignResult<String> {
        let prop = to_property_value(value)?;
        serde_json::to_string(&prop)
            .map_err(|err| DesignError::Codec(format!("failed to serialize canonical JSON: {err}")))
    }
}

/// Computes the sorted-key canonical JSON SHA-256 digest of `value`, streaming directly into SHA-256.
pub fn try_sha256_canonical_json<T: Serialize + ?Sized>(value: &T) -> DesignResult<String> {
    let mut writer = Sha256Writer::new();
    CanonicalJsonSerializer::write_canonical_json(&mut writer, value)?;
    Ok(writer.finalize_hex())
}

/// Computes the sorted-key canonical JSON SHA-256 digest of `value` with deterministic fallback on serialization error.
pub fn sha256_canonical_json<T: Serialize + ?Sized>(value: &T) -> String {
    match try_sha256_canonical_json(value) {
        Ok(digest) => digest,
        Err(err) => sha256_hex(err.to_string().as_bytes()),
    }
}
