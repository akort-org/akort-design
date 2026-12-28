//! Translates display-list codec, metadata, and entry-capture refusals into [`DesignError`].

use crate::engine::cache::list_entry::EntryBuildError;
use crate::engine::list_render::EntryCaptureError;
use crate::error::DesignError;
use crate::raster::display_list::NodesLost;
use crate::raster::display_list::codec::{
    ListDecodeError, ListEncodeError, MAX_BOOLEAN_DEPTH, MAX_LIST_NESTING,
};

fn depth_limit_name(limit: usize) -> &'static str {
    match limit {
        MAX_LIST_NESTING => "MAX_LIST_NESTING",
        MAX_BOOLEAN_DEPTH => "MAX_BOOLEAN_DEPTH",
        _ => "MAX_REPLAY_DEPTH",
    }
}

fn metadata_limit_to_design(err: DesignError) -> DesignError {
    match err {
        DesignError::LimitExceeded { actual, max, .. } => DesignError::LimitExceeded {
            limit: "MAX_FRAME_METADATA_BYTES",
            actual,
            max,
        },
        other => other,
    }
}

pub(super) fn nodes_lost_to_design(lost: &NodesLost) -> DesignError {
    match lost {
        NodesLost::TooMuchMemory { limit } => DesignError::LimitExceeded {
            limit: "MAX_FRAME_METADATA_BYTES",
            actual: (*limit as u64).saturating_add(1),
            max: *limit as u64,
        },
        NodesLost::DoesNotFit => {
            DesignError::Internal("display list node table does not fit its commands".to_owned())
        }
    }
}

pub(super) fn decode_error_to_design(err: ListDecodeError) -> DesignError {
    match err {
        ListDecodeError::Limit(limit_err) => limit_err,
        ListDecodeError::TooDeep { limit, .. } => DesignError::LimitExceeded {
            limit: depth_limit_name(limit),
            actual: (limit as u64).saturating_add(1),
            max: limit as u64,
        },
        other @ (ListDecodeError::Truncated { .. } | ListDecodeError::Invalid { .. }) => {
            DesignError::Codec(other.to_string())
        }
    }
}

fn encode_error_to_design(err: ListEncodeError) -> DesignError {
    match err {
        ListEncodeError::TooDeep { limit } => DesignError::LimitExceeded {
            limit: depth_limit_name(limit),
            actual: (limit as u64).saturating_add(1),
            max: limit as u64,
        },
        ListEncodeError::TooLarge { limit } => DesignError::LimitExceeded {
            limit: "MAX_LIST_ENTRY_BYTES",
            actual: (limit as u64).saturating_add(1),
            max: limit as u64,
        },
        ListEncodeError::ReadsFiles { .. } | ListEncodeError::BadScale { .. } => {
            DesignError::Render(err.to_string())
        }
        ListEncodeError::NoNodes(lost) => nodes_lost_to_design(&lost),
    }
}

fn build_error_to_design(err: EntryBuildError) -> DesignError {
    match err {
        EntryBuildError::Encode(inner) => encode_error_to_design(inner),
        EntryBuildError::TooLarge { actual, limit } => DesignError::LimitExceeded {
            limit: "MAX_LIST_ENTRY_BYTES",
            actual: actual as u64,
            max: limit as u64,
        },
        EntryBuildError::ImagesTooLarge { actual, limit } => DesignError::LimitExceeded {
            limit: "MAX_VERIFIED_IMAGE_BYTES",
            actual,
            max: limit as u64,
        },
        EntryBuildError::InvalidHead(what) => {
            DesignError::Internal(format!("invalid cache entry head ({what})"))
        }
        EntryBuildError::Limit(limit_err) => metadata_limit_to_design(limit_err),
    }
}

pub(super) fn entry_error_to_design(reason: Option<EntryCaptureError>) -> DesignError {
    let Some(err) = reason else {
        return DesignError::Internal("display list entry unavailable for inspection".to_owned());
    };
    match err {
        EntryCaptureError::NotRecorded | EntryCaptureError::NotCaptured => {
            DesignError::Internal(err.to_string())
        }
        EntryCaptureError::Encode(inner) => encode_error_to_design(inner),
        EntryCaptureError::Build(inner) => build_error_to_design(inner),
        EntryCaptureError::MetadataLimit(limit_err) => metadata_limit_to_design(limit_err),
        EntryCaptureError::InMemoryImageBlob { .. }
        | EntryCaptureError::NonArchiveImageSource { .. }
        | EntryCaptureError::ImageArchiveEntryRead { .. } => DesignError::Render(err.to_string()),
        EntryCaptureError::EmojiFingerprint(inner) => inner,
    }
}
