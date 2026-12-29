//! The picture of one cell of a pattern, which both renderers fill with.

use std::sync::{Mutex, PoisonError};

use tiny_skia::Transform;

use crate::error::{DesignError, DesignResult};
use crate::ir::{BlurLook, CapabilityDiagnostic, FigmaRounding};
use crate::limits::{RequestMemoryBudget, ReservationHandle};
use crate::raster::coverage::Passes;
use crate::raster::cpu::{CpuReplayParams, CpuTinySkiaBackend};
use crate::raster::display_list::{DisplayList, InlineImage};
use crate::raster::exact::SAMPLE_OFFSETS_SIXTEENTHS;
use crate::raster::exact::pattern::picture_scale;
use crate::raster::surface::alloc_budgeted_pixmap;
use crate::traits::AssetLookup;

/// Longest side and most texels of a picture; larger cells are drawn smaller and reported.
const MAX_SIDE: f64 = 8192.0;
const MAX_TEXELS: f64 = (4096 * 4096) as f64;

/// What a pattern repeats: its source and the gap beside it, or two lines of sources that are shifted against each other.
#[derive(Debug)]
pub struct PatternCell {
    /// One cell with its corner at the origin.
    list: DisplayList,
    /// Size of the cell in units of the filled node.
    pub size: [f64; 2],
    shorter_side: f64,
    node_id: String,
    /// The last picture, because slices and passes ask for the same one again.
    drawn: Mutex<Option<(Request, PatternPicture)>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Request {
    canvas_scale: f32,
    rounding: FigmaRounding,
    look: BlurLook,
}

#[derive(Debug, Clone)]
pub(crate) struct PatternPicture {
    pub(crate) image: InlineImage,
    /// Texels per unit of the node.
    pub(crate) scale: f64,
    pub(crate) diagnostics: Vec<CapabilityDiagnostic>,
    _charge: ReservationHandle,
}

/// Each recorded cell is its own.
impl PartialEq for PatternCell {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl PatternCell {
    /// `shorter_side` is that of the source in units of the node.
    pub(crate) fn new(
        list: DisplayList,
        size: [f64; 2],
        shorter_side: f64,
        node_id: String,
    ) -> Self {
        Self {
            list,
            size,
            shorter_side,
            node_id,
            drawn: Mutex::new(None),
        }
    }

    /// Commands that draw the cell.
    pub fn list(&self) -> &DisplayList {
        &self.list
    }

    pub(crate) fn shorter_side(&self) -> f64 {
        self.shorter_side
    }

    pub(crate) fn node_id(&self) -> &str {
        &self.node_id
    }

    /// The picture for a canvas with `canvas_scale` texels per unit.
    pub(crate) fn picture(
        &self,
        canvas_scale: f32,
        (rounding, look): (FigmaRounding, BlurLook),
        assets: &dyn AssetLookup,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<PatternPicture> {
        if !canvas_scale.is_finite() || canvas_scale <= 0.0 {
            return Err(DesignError::Render(format!(
                "pattern cell `{}` requires a finite positive canvas scale, got {canvas_scale}",
                self.node_id
            )));
        }
        if !self.shorter_side.is_finite()
            || self.shorter_side <= 0.0
            || self
                .size
                .iter()
                .any(|side| !side.is_finite() || *side <= 0.0)
        {
            return Err(DesignError::Render(format!(
                "pattern cell `{}` has non-positive or non-finite dimensions",
                self.node_id
            )));
        }
        let request = Request {
            canvas_scale,
            rounding,
            look,
        };
        let mut drawn = self.drawn.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, picture)) = drawn.as_ref().filter(|(known, _)| *known == request) {
            return Ok(picture.clone());
        }
        let picture = self.draw(request, assets, budget)?;
        *drawn = Some((request, picture.clone()));
        Ok(picture)
    }

    fn draw(
        &self,
        request: Request,
        assets: &dyn AssetLookup,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<PatternPicture> {
        let wanted = picture_scale(f64::from(request.canvas_scale), self.shorter_side);
        let mut diagnostics = Vec::new();
        let mut scale = wanted;
        let is_too_large = |scale: f64| {
            let [width, height] = self.size.map(|side| side * scale);
            width.max(height) > MAX_SIDE || width * height > MAX_TEXELS
        };
        while is_too_large(scale) {
            scale /= 2.0;
        }
        if scale < wanted {
            diagnostics.push(CapabilityDiagnostic {
                code: "PatternPictureReduced".to_owned(),
                node_id: Some(self.node_id.clone()),
                message: format!(
                    "a pattern of {} x {} units is drawn with {scale} instead of {wanted} texels per unit",
                    self.size[0], self.size[1]
                ),
            });
        }
        let [width, height] = self.size.map(|side| (side * scale).round().max(1.0) as u32);
        let (mut pixmap, charge) = alloc_budgeted_pixmap(budget, width, height)?;
        // One sample in the middle of each texel: the first pass, moved there.
        let [x, y] = SAMPLE_OFFSETS_SIXTEENTHS[0].map(|part| (f32::from(part) - 8.0) / 16.0);
        let scale_f32 = scale as f32;
        let params = CpuReplayParams {
            viewport_ts: Transform::from_translate(x, y)
                .pre_concat(Transform::from_scale(scale_f32, scale_f32)),
            eff_scale: scale_f32,
            passes: Passes::One(0),
            band_cull_active: false,
            band_cull_pad_px: 0.0,
        };
        let mut backend = CpuTinySkiaBackend::new(assets, budget.clone());
        backend.rounding = request.rounding;
        backend.look = request.look;
        backend.replay_into_pixmap(&self.list, &mut pixmap, params, &mut diagnostics)?;
        Ok(PatternPicture {
            image: InlineImage::new(width, height, pixmap.take())?,
            scale,
            diagnostics,
            _charge: ReservationHandle::from_reservation(charge),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::PatternCell;
    use crate::error::DesignError;
    use crate::ir::{BlurLook, FigmaRounding};
    use crate::limits::RequestMemoryBudget;
    use crate::raster::display_list::DisplayListBuilder;
    use crate::traits::AssetLookup;

    struct NoAssets;

    impl AssetLookup for NoAssets {
        fn get_asset(&self, _hash: &str) -> Option<&[u8]> {
            None
        }
    }

    #[test]
    fn pattern_picture_rejects_non_positive_and_non_finite_scale() {
        let budget = RequestMemoryBudget::new(1024 * 1024);
        let list = DisplayListBuilder::new([0.0, 0.0, 8.0, 8.0], None, budget.clone())
            .unwrap()
            .finish();
        let cell = PatternCell::new(list, [8.0, 8.0], 8.0, "pat-1".to_owned());
        assert_eq!(cell.shorter_side(), 8.0);
        assert_eq!(cell.node_id(), "pat-1");

        let style = (FigmaRounding::Export, BlurLook::default());
        for bad_scale in [
            0.0_f32,
            -0.0_f32,
            -1.0_f32,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
        ] {
            let err = cell
                .picture(bad_scale, style, &NoAssets, &budget)
                .expect_err("invalid scale must fail immediately");
            assert!(
                matches!(err, DesignError::Render(_)),
                "scale {bad_scale:?} gave {err:?}"
            );
        }
    }
}
