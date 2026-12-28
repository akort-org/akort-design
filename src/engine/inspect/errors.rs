//! Translates display-list codec, metadata, and entry-capture refusals into [`DesignError`].

use crate::error::DesignError;
use crate::raster::display_list::NodesLost;
use crate::raster::display_list::codec::{
    ListDecodeError, MAX_BOOLEAN_DEPTH, MAX_LIST_NESTING, MAX_REPLAY_DEPTH,
};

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
        ListDecodeError::Invalid { what, .. } if what.contains("depth") => {
            DesignError::LimitExceeded {
                limit: "MAX_REPLAY_DEPTH",
                actual: (MAX_REPLAY_DEPTH as u64).saturating_add(1),
                max: MAX_REPLAY_DEPTH as u64,
            }
        }
        other => DesignError::Codec(other.to_string()),
    }
}

pub(super) fn entry_error_to_limit(reason: Option<&str>) -> DesignError {
    let Some(msg) = reason else {
        return DesignError::LimitExceeded {
            limit: "INSPECT_ENTRY_UNAVAILABLE",
            actual: 1,
            max: 0,
        };
    };
    if let Some(rest) = msg.strip_prefix("display list exceeds maximum nesting depth of ")
        && let Ok(max) = rest.trim().parse::<u64>()
    {
        let limit = if max == MAX_LIST_NESTING as u64 {
            "MAX_LIST_NESTING"
        } else if max == MAX_BOOLEAN_DEPTH as u64 {
            "MAX_BOOLEAN_DEPTH"
        } else {
            "MAX_REPLAY_DEPTH"
        };
        return DesignError::LimitExceeded {
            limit,
            actual: max.saturating_add(1),
            max,
        };
    }
    if let Some(rest) = msg.strip_prefix("encoded display list exceeds limit of ")
        && let Some(num) = rest.strip_suffix(" bytes")
        && let Ok(max) = num.trim().parse::<u64>()
    {
        return DesignError::LimitExceeded {
            limit: "MAX_LIST_ENTRY_BYTES",
            actual: max.saturating_add(1),
            max,
        };
    }
    if let Some((actual, max)) = parse_over_limit(msg, "cache entry is ") {
        return DesignError::LimitExceeded {
            limit: "MAX_LIST_ENTRY_BYTES",
            actual,
            max,
        };
    }
    if let Some((actual, max)) = parse_over_limit(msg, "retained image ranges are ") {
        return DesignError::LimitExceeded {
            limit: "MAX_VERIFIED_IMAGE_BYTES",
            actual,
            max,
        };
    }
    if let Some(rest) = msg.strip_prefix("display list has no node table (TooMuchMemory { limit: ")
        && let Some(num) = rest.strip_suffix(" })")
        && let Ok(max) = num.trim().parse::<u64>()
    {
        return DesignError::LimitExceeded {
            limit: "MAX_FRAME_METADATA_BYTES",
            actual: max.saturating_add(1),
            max,
        };
    }
    if let Some(rest) = msg.strip_prefix("limit exceeded for ")
        && let Some((name, nums)) = rest.split_once(": actual ")
        && let Some((actual_str, max_str)) = nums.split_once(" > max ")
        && let (Ok(actual), Ok(max)) = (
            actual_str.trim().parse::<u64>(),
            max_str.trim().parse::<u64>(),
        )
    {
        let limit = match name.trim() {
            "MAX_LIST_ENTRY_BYTES" => "MAX_LIST_ENTRY_BYTES",
            "MAX_VERIFIED_IMAGE_BYTES" => "MAX_VERIFIED_IMAGE_BYTES",
            _ => "MAX_FRAME_METADATA_BYTES",
        };
        return DesignError::LimitExceeded { limit, actual, max };
    }
    if msg.starts_with("SVG icon references external href ") {
        return DesignError::LimitExceeded {
            limit: "INSPECT_ICON_EXTERNAL_HREF",
            actual: 1,
            max: 0,
        };
    }
    if msg.starts_with("pattern cell on node ") && msg.contains("out-of-range scale") {
        return DesignError::LimitExceeded {
            limit: "INSPECT_PATTERN_SCALE",
            actual: 1,
            max: 0,
        };
    }
    DesignError::LimitExceeded {
        limit: "INSPECT_ENTRY_UNAVAILABLE",
        actual: 1,
        max: 0,
    }
}

fn parse_over_limit(msg: &str, prefix: &str) -> Option<(u64, u64)> {
    let rest = msg.strip_prefix(prefix)?;
    let (actual_str, max_str) = rest.split_once(" bytes, over limit ")?;
    Some((
        actual_str.trim().parse().ok()?,
        max_str.trim().parse().ok()?,
    ))
}
