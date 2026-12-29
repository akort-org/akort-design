//! Display lists and their node tables as bytes, for the cache.

mod commands;
mod node_details;
mod nodes;
mod specs;
mod tables;
mod validate;
mod wire;

use std::collections::BTreeSet;
use std::fmt;

use commands::{decode_cmd, encode_cmd};
use specs::{DecodeTables, EncodeTables};
use tables::{
    collect_tables, decode_boolean_anchors, decode_booleans, decode_diagnostics,
    decode_inline_images, decode_paths, decode_pattern_cells, decode_side_tables, decode_stops,
    encode_boolean_anchors, encode_booleans, encode_diagnostics, encode_inline_images,
    encode_paths, encode_pattern_cells, encode_side_tables, encode_stops,
};
use validate::{crop_bounds_ok, replay_depth, validate_builder};
use wire::{read_color, write_color};

pub(crate) use nodes::{decode_nodes, encode_nodes};
pub(crate) use wire::{Reader, Writer};

use super::provenance::NodeMarks;
use super::{DisplayList, DisplayListBuilder, NodesLost};
use crate::error::DesignError;
use crate::limits::RequestMemoryBudget;

/// Raise it with every change of the bytes or of what a recorded list means.
pub(crate) const DL_CACHE_FORMAT_VERSION: u32 = 2;

pub(crate) const MAX_LIST_NESTING: usize = 32;
pub(crate) const MAX_BOOLEAN_DEPTH: usize = 256;
// Measured 2 MiB stack limit for nested blurred layers: 122 in debug, 307 in release; 60 keeps <= half of debug.
pub(crate) const MAX_REPLAY_DEPTH: usize = 60;

#[derive(Debug)]
pub(crate) enum ListDecodeError {
    Truncated { at: usize },
    Invalid { what: &'static str, at: usize },
    TooDeep { limit: usize, at: usize },
    Limit(DesignError),
}

impl fmt::Display for ListDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated { at } => write!(f, "display list bytes truncated at offset {at}"),
            Self::Invalid { what, at } => {
                write!(f, "invalid display list data ({what}) at offset {at}")
            }
            Self::TooDeep { limit, at } => {
                write!(
                    f,
                    "display list exceeds maximum nesting depth of {limit} at offset {at}"
                )
            }
            Self::Limit(err) => write!(f, "display list decode exceeded limit: {err}"),
        }
    }
}

impl std::error::Error for ListDecodeError {}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ListEncodeError {
    TooDeep { limit: usize },
    TooLarge { limit: usize },
    ReadsFiles { icon: String },
    BadScale { node: String },
    NoNodes(NodesLost),
}

impl fmt::Display for ListEncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooDeep { limit } => {
                write!(f, "display list exceeds maximum nesting depth of {limit}")
            }
            Self::TooLarge { limit } => {
                write!(f, "encoded display list exceeds limit of {limit} bytes")
            }
            Self::ReadsFiles { icon } => {
                write!(f, "SVG icon references external href `{icon}`")
            }
            Self::BadScale { node } => {
                write!(f, "pattern cell on node `{node}` has out-of-range scale")
            }
            Self::NoNodes(lost) => write!(f, "display list has no node table ({lost:?})"),
        }
    }
}

impl std::error::Error for ListEncodeError {}

/// Returns every image that a paint names, in the list, its underlay and its cells at any depth.
pub(crate) fn encode_list(
    list: &DisplayList,
    out: &mut Writer<'_>,
) -> Result<BTreeSet<String>, ListEncodeError> {
    if replay_depth(list, MAX_REPLAY_DEPTH).is_none() {
        return Err(ListEncodeError::TooDeep {
            limit: MAX_REPLAY_DEPTH,
        });
    }
    let mut images = BTreeSet::new();
    encode_list_at(list, 0, out, &mut images)?;
    Ok(images)
}

pub(super) fn encode_list_at(
    list: &DisplayList,
    nesting: usize,
    out: &mut Writer<'_>,
    images: &mut BTreeSet<String>,
) -> Result<(), ListEncodeError> {
    let DisplayList {
        crop_bounds,
        page_origin,
        background,
        underlay,
        is_bicubic,
        paths,
        gradient_stops,
        booleans,
        boolean_anchors,
        commands,
        glyph_runs: _,
        rounded_rects: _,
        fading_fills: _,
        progressive_layer_blurs: _,
        progressive_bg_blurs: _,
        texture_layers: _,
        uses_emoji_fonts,
        nodes: _,
        diagnostics,
        budget_guard: _,
    } = list;

    out.write_f32_4(*crop_bounds)?;
    out.write_opt(page_origin.as_ref(), |out, pt| out.write_f32_2(*pt))?;
    out.write_opt(background.as_ref(), write_color)?;
    out.write_bool(*is_bicubic)?;
    out.write_bool(*uses_emoji_fonts)?;

    let collected = collect_tables(list)?;
    encode_inline_images(&collected.inline_images, out)?;
    encode_pattern_cells(&collected.pattern_cells, nesting, out, images)?;
    encode_paths(paths, out)?;
    encode_stops(gradient_stops, out)?;
    encode_booleans(booleans, out)?;
    encode_boolean_anchors(boolean_anchors, out)?;

    let mut enc_tables = EncodeTables {
        inline_index: &collected.inline_index,
        cell_index: &collected.cell_index,
        images,
    };
    out.write_len(commands.len())?;
    for cmd in commands {
        encode_cmd(cmd, out, &mut enc_tables)?;
    }

    encode_side_tables(list, out, &mut enc_tables)?;
    encode_diagnostics(diagnostics, out)?;

    match underlay {
        None => out.write_u8(0)?,
        Some(inner) => {
            if nesting >= MAX_LIST_NESTING {
                return Err(ListEncodeError::TooDeep {
                    limit: MAX_LIST_NESTING,
                });
            }
            out.write_u8(1)?;
            encode_list_at(inner, nesting + 1, out, images)?;
        }
    }
    Ok(())
}

pub(crate) fn decode_list(
    bytes: &[u8],
    budget: &RequestMemoryBudget,
) -> Result<DisplayList, ListDecodeError> {
    let mut r = Reader::new(bytes);
    let list = decode_list_at(&mut r, 0, budget)?;
    r.finish()?;
    if replay_depth(&list, MAX_REPLAY_DEPTH).is_none() {
        return Err(ListDecodeError::TooDeep {
            limit: MAX_REPLAY_DEPTH,
            at: bytes.len(),
        });
    }
    Ok(list)
}

pub(super) fn decode_list_at(
    r: &mut Reader<'_>,
    nesting: usize,
    budget: &RequestMemoryBudget,
) -> Result<DisplayList, ListDecodeError> {
    let crop_at = r.pos();
    let crop_bounds = r.read_f32_4()?;
    if !crop_bounds_ok(crop_bounds) {
        return Err(ListDecodeError::Invalid {
            what: "crop_bounds",
            at: crop_at,
        });
    }
    let page_origin = r.read_opt(Reader::read_f32_2)?;
    let background = r.read_opt(read_color)?;
    let is_bicubic = r.read_bool()?;
    let uses_emoji_fonts = r.read_bool()?;

    let mut builder = DisplayListBuilder::new(crop_bounds, background, budget.clone())
        .map_err(ListDecodeError::Limit)?;
    builder.marks = NodeMarks::off();
    builder.page_origin = page_origin;
    builder.is_bicubic = is_bicubic;
    builder.uses_emoji_fonts = uses_emoji_fonts;

    let (inline_images, mut inline_res) = decode_inline_images(r, budget)?;
    let pattern_cells = decode_pattern_cells(r, nesting, budget)?;
    decode_paths(r, &mut builder)?;
    decode_stops(r, &mut builder)?;
    decode_booleans(r, &mut builder)?;
    decode_boolean_anchors(r, &mut builder)?;

    let mut inline_used = vec![false; inline_images.len()];
    let mut cells_used = vec![false; pattern_cells.len()];
    let mut dec_tables = DecodeTables {
        inline_images: &inline_images,
        inline_used: &mut inline_used,
        inline_res: &mut inline_res,
        pattern_cells: &pattern_cells,
        cells_used: &mut cells_used,
        budget,
    };

    let cmd_count = r.read_count(1)?;
    for _ in 0..cmd_count {
        let (cmd, hold) = decode_cmd(r, &mut dec_tables)?;
        drop(hold);
        builder.push_cmd(cmd).map_err(ListDecodeError::Limit)?;
    }

    let table_at = r.pos();
    decode_side_tables(r, &mut builder, &mut dec_tables)?;
    drop(inline_res);
    if inline_used.iter().any(|&used| !used) {
        return Err(ListDecodeError::Invalid {
            what: "unreferenced inline image",
            at: table_at,
        });
    }
    if cells_used.iter().any(|&used| !used) {
        return Err(ListDecodeError::Invalid {
            what: "unreferenced pattern cell",
            at: table_at,
        });
    }

    decode_diagnostics(r, &mut builder)?;

    let underlay_at = r.pos();
    if r.read_bool()? {
        if nesting >= MAX_LIST_NESTING {
            return Err(ListDecodeError::TooDeep {
                limit: MAX_LIST_NESTING,
                at: underlay_at,
            });
        }
        let underlay = decode_list_at(r, nesting + 1, budget)?;
        builder.set_underlay(underlay);
    }

    validate_builder(&builder, r.pos())?;
    Ok(builder.seal())
}

#[cfg(test)]
mod damage_tests;
#[cfg(test)]
mod nodes_tests;
#[cfg(test)]
mod parity_tests;
#[cfg(test)]
mod tests;
