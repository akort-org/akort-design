use tiny_skia::Path;

use super::charge::{
    push_charged, release_freed, reserve_charged, roll_back, shrink_arena, slot_bytes,
};
use super::provenance::{ListNodes, MAX_FRAME_METADATA_BYTES, NodeMark, NodeMarks};
use super::{
    BooleanExpr, BooleanId, DisplayList, EffectSource, FadingFill, GlyphRun, PackedGradientStop,
    PaintCmd, PathData, PathId, ProgressiveBlurSpec, RoundedOutline, StopRange, TextureSpec,
    record_text,
};
use crate::error::{DesignError, DesignResult};
use crate::ir::{CapabilityDiagnostic, ColorRgba, DiagnosticIndex};
use crate::limits::{MemoryReservation, RequestMemoryBudget, ReservationHandle};

#[derive(Debug)]
pub struct DisplayListBuilder {
    pub(super) crop_bounds: [f32; 4],
    pub(super) page_origin: Option<[f32; 2]>,
    pub(super) background: Option<ColorRgba>,
    pub(super) underlay: Option<Box<DisplayList>>,
    pub(super) is_bicubic: bool,
    pub(super) paths: Vec<PathData>,
    pub(super) gradient_stops: Vec<PackedGradientStop>,
    pub(super) booleans: Vec<BooleanExpr>,
    pub(super) boolean_anchors: Vec<(BooleanId, [f32; 2])>,
    pub(super) commands: Vec<PaintCmd>,
    pub(super) glyph_runs: Vec<GlyphRun>,
    /// Glyphs of the text being recorded that several fills cover.
    pub(super) fill_stack: Option<record_text::FillStack>,
    pub(super) rounded_rects: Vec<(PathId, RoundedOutline)>,
    pub(super) fading_fills: Vec<(PathId, FadingFill)>,
    pub(super) progressive_layer_blurs: Vec<(u32, ProgressiveBlurSpec)>,
    pub(super) progressive_bg_blurs: Vec<((u32, u32), ProgressiveBlurSpec)>,
    pub(super) texture_layers: Vec<(u32, TextureSpec)>,
    pub(super) diagnostics: Vec<CapabilityDiagnostic>,
    pub(super) known_diagnostics: DiagnosticIndex,
    pub(super) uses_emoji_fonts: bool,
    pub(super) marks: NodeMarks,
    pub(super) open_clips: usize,
    pub(super) saved_open_clips: Vec<usize>,
    pub(super) budget: RequestMemoryBudget,
    pub(super) reservation: MemoryReservation,
}

impl DisplayListBuilder {
    pub fn new(
        crop_bounds: [f32; 4],
        background: Option<ColorRgba>,
        budget: RequestMemoryBudget,
    ) -> DesignResult<Self> {
        let reservation = budget.try_reserve(0)?;
        Ok(Self {
            crop_bounds,
            page_origin: None,
            background,
            underlay: None,
            is_bicubic: false,
            paths: Vec::new(),
            gradient_stops: Vec::new(),
            booleans: Vec::new(),
            boolean_anchors: Vec::new(),
            commands: Vec::new(),
            glyph_runs: Vec::new(),
            fill_stack: None,
            rounded_rects: Vec::new(),
            fading_fills: Vec::new(),
            progressive_layer_blurs: Vec::new(),
            progressive_bg_blurs: Vec::new(),
            texture_layers: Vec::new(),
            diagnostics: Vec::new(),
            known_diagnostics: DiagnosticIndex::default(),
            uses_emoji_fonts: false,
            marks: NodeMarks::new(&RequestMemoryBudget::new(MAX_FRAME_METADATA_BYTES)),
            open_clips: 0,
            saved_open_clips: Vec::new(),
            budget,
            reservation,
        })
    }

    pub fn budget(&self) -> &RequestMemoryBudget {
        &self.budget
    }

    pub fn reserved_bytes(&self) -> usize {
        self.reservation.bytes()
    }

    pub fn path(&self, id: PathId) -> Option<&PathData> {
        usize::try_from(id.0)
            .ok()
            .and_then(|idx| self.paths.get(idx))
    }

    pub(crate) fn boolean(&self, id: BooleanId) -> Option<&BooleanExpr> {
        usize::try_from(id.0)
            .ok()
            .and_then(|idx| self.booleans.get(idx))
    }

    pub fn diagnostics(&self) -> &[CapabilityDiagnostic] {
        &self.diagnostics
    }

    /// Must describe the same scene space; its bytes stay charged to its own reservation.
    pub fn set_underlay(&mut self, underlay: DisplayList) {
        self.underlay = Some(Box::new(underlay));
    }

    pub fn push_path(&mut self, path: PathData) -> DesignResult<PathId> {
        let raw_id = u32::try_from(self.paths.len()).map_err(|_| DesignError::LimitExceeded {
            limit: "DISPLAY_LIST_MAX_PATHS",
            actual: self.paths.len() as u64,
            max: u64::from(u32::MAX),
        })?;
        push_charged(&mut self.paths, path, &self.budget, &mut self.reservation)?;
        Ok(PathId(raw_id))
    }

    pub fn push_tiny_skia_path(&mut self, path: &Path) -> DesignResult<PathId> {
        self.push_path(PathData::from_tiny_skia_path(path))
    }

    pub fn push_stops(&mut self, mut stops: Vec<PackedGradientStop>) -> DesignResult<StopRange> {
        let start =
            u32::try_from(self.gradient_stops.len()).map_err(|_| DesignError::LimitExceeded {
                limit: "DISPLAY_LIST_MAX_GRADIENT_STOPS",
                actual: self.gradient_stops.len() as u64,
                max: u64::from(u32::MAX),
            })?;
        let len = u32::try_from(stops.len()).map_err(|_| DesignError::LimitExceeded {
            limit: "DISPLAY_LIST_MAX_GRADIENT_STOPS",
            actual: stops.len() as u64,
            max: u64::from(u32::MAX),
        })?;
        let total_len = self
            .gradient_stops
            .len()
            .checked_add(stops.len())
            .ok_or_else(|| DesignError::LimitExceeded {
                limit: "DISPLAY_LIST_MAX_GRADIENT_STOPS",
                actual: u64::MAX,
                max: u64::from(u32::MAX),
            })?;
        let _ = u32::try_from(total_len).map_err(|_| DesignError::LimitExceeded {
            limit: "DISPLAY_LIST_MAX_GRADIENT_STOPS",
            actual: total_len as u64,
            max: u64::from(u32::MAX),
        })?;
        reserve_charged(
            &mut self.gradient_stops,
            stops.len(),
            0,
            &self.budget,
            &mut self.reservation,
        )?;
        for stop in &mut stops {
            stop.position = if stop.position.is_finite() {
                stop.position.clamp(0.0, 1.0)
            } else {
                0.0
            };
        }
        stops.sort_by(|a, b| a.position.total_cmp(&b.position));
        self.gradient_stops.extend(stops);
        Ok(StopRange { start, len })
    }

    pub fn push_boolean(&mut self, expr: BooleanExpr) -> DesignResult<BooleanId> {
        let raw_id =
            u32::try_from(self.booleans.len()).map_err(|_| DesignError::LimitExceeded {
                limit: "DISPLAY_LIST_MAX_BOOLEANS",
                actual: self.booleans.len() as u64,
                max: u64::from(u32::MAX),
            })?;
        push_charged(
            &mut self.booleans,
            expr,
            &self.budget,
            &mut self.reservation,
        )?;
        Ok(BooleanId(raw_id))
    }

    /// Records a Boolean whose operands stay relative to `anchor` in scene space.
    pub fn push_boolean_at(
        &mut self,
        expr: BooleanExpr,
        anchor: [f32; 2],
    ) -> DesignResult<BooleanId> {
        let id = self.push_boolean(expr)?;
        push_charged(
            &mut self.boolean_anchors,
            (id, anchor),
            &self.budget,
            &mut self.reservation,
        )?;
        Ok(id)
    }

    pub fn push_cmd(&mut self, cmd: PaintCmd) -> DesignResult<usize> {
        let idx = self.commands.len();
        let saved_cap = self.saved_open_clips.capacity();
        let saved_bytes = self.reservation.bytes();
        let mark = NodeMark::of(&cmd);
        if opens_surface(&cmd) {
            reserve_charged(
                &mut self.saved_open_clips,
                1,
                0,
                &self.budget,
                &mut self.reservation,
            )?;
        }
        if let Err(err) = push_charged(&mut self.commands, cmd, &self.budget, &mut self.reservation)
        {
            roll_back(
                &mut self.saved_open_clips,
                saved_cap,
                saved_bytes,
                &mut self.reservation,
            )?;
            return Err(err);
        }
        if let Some(mark) = mark {
            self.marks.push(mark);
        }
        self.track_open_clips();
        Ok(idx)
    }

    /// Names what casts the shadow at `idx`, which was recorded before it was known.
    pub(super) fn set_shadow_source(&mut self, idx: usize, new: EffectSource) -> DesignResult<()> {
        match self.commands.get_mut(idx) {
            Some(PaintCmd::DropShadow { source, .. } | PaintCmd::InnerShadow { source, .. }) => {
                *source = new;
                Ok(())
            }
            _ => Err(DesignError::Internal(format!(
                "command index {idx} is not a shadow"
            ))),
        }
    }

    pub(super) fn set_shadow_spread(&mut self, idx: usize, new: f32) -> DesignResult<()> {
        match self.commands.get_mut(idx) {
            Some(PaintCmd::DropShadow { spread, .. } | PaintCmd::InnerShadow { spread, .. }) => {
                *spread = new;
                Ok(())
            }
            _ => Err(DesignError::Internal(format!(
                "command index {idx} is not a shadow"
            ))),
        }
    }

    /// Says that a picture casts the shadow at `idx`.
    pub(super) fn mark_layered_shadow(&mut self, idx: usize) {
        if let Some(PaintCmd::DropShadow { is_layered, .. }) = self.commands.get_mut(idx) {
            *is_layered = true;
        }
    }

    /// Like [`Self::set_shadow_source`], for a drop shadow whose outlines may hold its spread and whose node may be cut out by a clip.
    pub(super) fn set_drop_shadow(
        &mut self,
        idx: usize,
        new: EffectSource,
        new_spread: f32,
        is_cut_by_clip: bool,
    ) -> DesignResult<()> {
        let Some(PaintCmd::DropShadow {
            source,
            spread,
            show_behind_node,
            ..
        }) = self.commands.get_mut(idx)
        else {
            return Err(DesignError::Internal(format!(
                "command index {idx} is not a drop shadow"
            )));
        };
        (*source, *spread) = (new, new_spread);
        *show_behind_node |= is_cut_by_clip;
        Ok(())
    }

    /// Marks the `PushIsolatedLayer` at `cmd` as using a progressive layer blur.
    pub(crate) fn mark_progressive_layer_blur(
        &mut self,
        cmd: usize,
        spec: ProgressiveBlurSpec,
    ) -> DesignResult<()> {
        let key = u32::try_from(cmd).map_err(|_| DesignError::LimitExceeded {
            limit: "DISPLAY_LIST_MAX_COMMANDS",
            actual: cmd as u64,
            max: u64::from(u32::MAX),
        })?;
        push_charged(
            &mut self.progressive_layer_blurs,
            (key, spec),
            &self.budget,
            &mut self.reservation,
        )
    }

    /// Marks background blur `(cmd, slot)` as progressive.
    #[allow(dead_code)]
    pub(crate) fn mark_progressive_bg_blur(
        &mut self,
        cmd: usize,
        slot: usize,
        spec: ProgressiveBlurSpec,
    ) -> DesignResult<()> {
        let key = (
            u32::try_from(cmd).map_err(|_| DesignError::LimitExceeded {
                limit: "DISPLAY_LIST_MAX_COMMANDS",
                actual: cmd as u64,
                max: u64::from(u32::MAX),
            })?,
            u32::try_from(slot).map_err(|_| DesignError::LimitExceeded {
                limit: "DISPLAY_LIST_MAX_COMMANDS",
                actual: slot as u64,
                max: u64::from(u32::MAX),
            })?,
        );
        push_charged(
            &mut self.progressive_bg_blurs,
            (key, spec),
            &self.budget,
            &mut self.reservation,
        )
    }

    pub(crate) fn progressive_bg_blur(
        &self,
        cmd: usize,
        slot: usize,
    ) -> Option<ProgressiveBlurSpec> {
        let key = (u32::try_from(cmd).ok()?, u32::try_from(slot).ok()?);
        let at = self
            .progressive_bg_blurs
            .binary_search_by_key(&key, |&(k, _)| k)
            .ok()?;
        Some(self.progressive_bg_blurs[at].1)
    }

    /// Marks the `PushIsolatedLayer` at `cmd` as using a `TEXTURE` (`GRAIN`) displacement.
    pub fn mark_texture_layer(&mut self, cmd: usize, spec: TextureSpec) -> DesignResult<()> {
        let key = u32::try_from(cmd).map_err(|_| DesignError::LimitExceeded {
            limit: "DISPLAY_LIST_MAX_COMMANDS",
            actual: cmd as u64,
            max: u64::from(u32::MAX),
        })?;
        push_charged(
            &mut self.texture_layers,
            (key, spec),
            &self.budget,
            &mut self.reservation,
        )
    }

    /// `TEXTURE` (`GRAIN`) specification attached to `cmd`, if any.
    pub(crate) fn texture_layer(&self, cmd: usize) -> Option<TextureSpec> {
        let key = u32::try_from(cmd).ok()?;
        let at = self
            .texture_layers
            .binary_search_by_key(&key, |(idx, _)| *idx)
            .ok()?;
        Some(self.texture_layers[at].1)
    }

    /// Mirrors `SurfaceStack::has_active_clip`: is a clip open on the current surface?
    pub(crate) fn has_active_clip(&self) -> bool {
        self.open_clips > 0
    }

    pub(super) fn track_open_clips(&mut self) {
        match self.commands.last() {
            Some(PaintCmd::PushClip { .. }) => {
                self.open_clips = self.open_clips.saturating_add(1);
            }
            Some(PaintCmd::PopClip) => self.open_clips = self.open_clips.saturating_sub(1),
            Some(PaintCmd::BeginMaskContent) => self.open_clips = 0,
            Some(
                PaintCmd::PopIsolatedLayer | PaintCmd::PopPassThroughLayer | PaintCmd::PopMaskGroup,
            ) => self.open_clips = self.saved_open_clips.pop().unwrap_or(0),
            Some(cmd) if opens_surface(cmd) => {
                self.saved_open_clips.push(self.open_clips);
                self.open_clips = 0;
            }
            _ => {}
        }
    }

    pub fn begin_subtree(&mut self, cull_bounds: Option<[f32; 4]>) -> DesignResult<usize> {
        self.push_cmd(PaintCmd::BeginSubtree {
            cull_bounds,
            end_index: 0,
        })
    }

    pub fn end_subtree(&mut self, begin_index: usize) -> DesignResult<()> {
        let valid = matches!(
            self.commands.get(begin_index),
            Some(PaintCmd::BeginSubtree { .. })
        );
        if !valid {
            return Err(DesignError::Internal(format!(
                "end_subtree: command index {begin_index} is not a BeginSubtree"
            )));
        }
        let next_idx = self.commands.len();
        let end_u32 = u32::try_from(next_idx).map_err(|_| DesignError::LimitExceeded {
            limit: "DISPLAY_LIST_MAX_COMMANDS",
            actual: next_idx as u64,
            max: u64::from(u32::MAX),
        })?;
        self.push_cmd(PaintCmd::EndSubtree)?;
        if let Some(PaintCmd::BeginSubtree { end_index, .. }) = self.commands.get_mut(begin_index) {
            *end_index = end_u32;
        }
        Ok(())
    }

    pub fn push_diagnostic_dedup(&mut self, diag: CapabilityDiagnostic) -> DesignResult<()> {
        if !self.known_diagnostics.insert(&self.diagnostics, &diag) {
            return Ok(());
        }
        let count = self.diagnostics.len();
        let [held, needed] = [count, count + 1].map(DiagnosticIndex::heap_bytes);
        let grown = self.reservation.bytes().saturating_add(needed - held);
        self.reservation.resize(grown)?;
        push_charged(
            &mut self.diagnostics,
            diag,
            &self.budget,
            &mut self.reservation,
        )
    }

    pub fn finish(mut self) -> DisplayList {
        debug_assert!(self.glyph_runs_fit(), "a glyph run lost its commands");
        debug_assert!(self.rounded_rects_fit(), "a rounded rect lost its path");
        let index_bytes = DiagnosticIndex::heap_bytes(self.diagnostics.len());
        self.known_diagnostics = DiagnosticIndex::default();
        self.release(&[index_bytes.checked_sub(DiagnosticIndex::heap_bytes(0))]);
        let marks = std::mem::replace(&mut self.marks, NodeMarks::off());
        let nodes = marks.into_nodes(&self.commands);
        DisplayList {
            nodes,
            ..self.seal()
        }
    }

    /// The list without a node table; for a builder that never indexed its diagnostics.
    pub(super) fn seal(mut self) -> DisplayList {
        let scratch = std::mem::take(&mut self.saved_open_clips);
        let scratch_bytes = slot_bytes::<usize>(scratch.capacity());
        drop(scratch);
        let freed = [
            scratch_bytes,
            shrink_arena(&mut self.paths),
            shrink_arena(&mut self.gradient_stops),
            shrink_arena(&mut self.booleans),
            shrink_arena(&mut self.boolean_anchors),
            shrink_arena(&mut self.commands),
            shrink_arena(&mut self.glyph_runs),
            shrink_arena(&mut self.rounded_rects),
            shrink_arena(&mut self.fading_fills),
            shrink_arena(&mut self.progressive_layer_blurs),
            shrink_arena(&mut self.progressive_bg_blurs),
            shrink_arena(&mut self.texture_layers),
            shrink_arena(&mut self.diagnostics),
        ];
        self.release(&freed);
        DisplayList {
            crop_bounds: self.crop_bounds,
            page_origin: self.page_origin,
            background: self.background,
            underlay: self.underlay,
            is_bicubic: self.is_bicubic,
            paths: self.paths,
            gradient_stops: self.gradient_stops,
            booleans: self.booleans,
            boolean_anchors: self.boolean_anchors,
            commands: self.commands,
            glyph_runs: self.glyph_runs,
            rounded_rects: self.rounded_rects,
            fading_fills: self.fading_fills,
            progressive_layer_blurs: self.progressive_layer_blurs,
            progressive_bg_blurs: self.progressive_bg_blurs,
            texture_layers: self.texture_layers,
            uses_emoji_fonts: self.uses_emoji_fonts,
            nodes: ListNodes::default(),
            diagnostics: self.diagnostics,
            budget_guard: ReservationHandle::from_reservation(self.reservation),
        }
    }

    fn release(&mut self, freed: &[Option<usize>]) {
        // Unreachable for a shrink; on failure the larger reservation stays, which is the safe side.
        if let Err(err) = release_freed(freed, &self.budget, &mut self.reservation) {
            self.diagnostics.push(CapabilityDiagnostic {
                code: "DisplayListReservationNotReleased".to_owned(),
                node_id: None,
                message: format!("display list kept its growth reservation: {err}"),
            });
        }
    }
}

fn opens_surface(cmd: &PaintCmd) -> bool {
    matches!(
        cmd,
        PaintCmd::PushIsolatedLayer { .. }
            | PaintCmd::PushPassThroughLayer { .. }
            | PaintCmd::PushMaskGroup { .. }
    )
}
