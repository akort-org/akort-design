//! Shadows of rounded rects at single samples, from the Rust functions of `raster::exact` and integer outlines.

use akort_design::ir::{BlendMode, ColorRgba, Transform2D};
use akort_design::raster::display_list::{
    DisplayListBuilder, EffectSource, PaintCmd, PathData, PathFillRule, PathId,
};
use akort_design::raster::exact::noise::NoiseTile;
use akort_design::raster::exact::tent::{TentCaster, TentKind, TentShadow, TentTables};
use akort_design::raster::exact::{
    FigmaRounding, SAMPLE_OFFSETS_SIXTEENTHS, blend, dithered, store,
};

use super::curve_reference::{Placed, Region};
use super::effect_sources::outline;
use super::harness::{Canvas, View};

/// One shadow and the node that casts it; lengths are in output pixels before the view's effect scale.
#[derive(Debug, Clone, Copy)]
pub struct Shadow {
    pub inner: bool,
    /// The node's outline, `[x0, y0, x1, y1]` and its corner radius.
    pub node: ([f32; 4], f32),
    /// What casts the shadow: the node with its spread.
    pub caster: ([f32; 4], f32),
    /// The spread as the effect states it; only sizes regions.
    pub spread: f32,
    pub offset: [f32; 2],
    pub blur: f32,
    pub color: ColorRgba,
    pub behind_node: bool,
    pub blend_mode: BlendMode,
    /// Scales and then moves both rects.
    pub scale: [f32; 2],
    pub shift: [f32; 2],
}

impl Shadow {
    /// A drop shadow without spread, offset by fractions of a texel.
    pub fn drop(node: ([f32; 4], f32), blur: f32, color: ColorRgba) -> Self {
        Self {
            inner: false,
            node,
            caster: node,
            spread: 0.0,
            offset: [2.3, -3.7],
            blur,
            color,
            behind_node: false,
            blend_mode: BlendMode::Normal,
            scale: [1.0; 2],
            shift: [0.0; 2],
        }
    }

    /// The rect that `spread` makes of the node, which it shrinks for the opening of an inner shadow.
    pub fn spread_by(mut self, spread: f32) -> Self {
        let ([x0, y0, x1, y1], radius) = self.node;
        let by = if self.inner { -spread } else { spread };
        let radius = if radius > 0.0 {
            (radius + by).max(0.0)
        } else {
            0.0
        };
        self.caster = ([x0 - by, y0 - by, x1 + by, y1 + by], radius);
        self.spread = spread;
        self
    }

    fn transform(&self) -> Transform2D {
        Transform2D {
            m00: self.scale[0],
            m02: self.shift[0],
            m11: self.scale[1],
            m12: self.shift[1],
            ..Transform2D::identity()
        }
    }

    pub fn command(&self, b: &mut DisplayListBuilder) -> PaintCmd {
        let (rect, radius) = self.caster;
        let source = EffectSource::RoundRect {
            path: push_outline(b, self.node),
            rect,
            radius,
            fill_rule: PathFillRule::NonZero,
            transform: self.transform(),
            is_circle: false,
        };
        let (color, offset, blur, spread) = (self.color, self.offset, self.blur, self.spread);
        if self.inner {
            return PaintCmd::InnerShadow {
                source,
                color,
                offset,
                radius: blur,
                spread,
                blend_mode: self.blend_mode,
            };
        }
        PaintCmd::DropShadow {
            source,
            color,
            offset,
            radius: blur,
            spread,
            show_behind_node: self.behind_node,
            blend_mode: self.blend_mode,
            is_layered: false,
        }
    }
}

pub fn push_outline(b: &mut DisplayListBuilder, (rect, radius): ([f32; 4], f32)) -> PathId {
    b.push_tiny_skia_path(&outline(rect, radius)).unwrap()
}

/// Texels per output pixel and the scale of effects.
fn scales(view: View) -> (u32, f64) {
    match view.canvas {
        Canvas::Double => (2, 2.0),
        Canvas::Single => (1, 3.0),
    }
}

/// Texel and pass of a position from `four_passes`.
pub fn texel_and_pass(view: View, at: [u32; 2]) -> ([i32; 2], usize) {
    let (per_px, _) = scales(view);
    let sixteenths = at.map(|v| v * per_px / 2);
    let offset = sixteenths.map(|v| v % 16);
    let pass = SAMPLE_OFFSETS_SIXTEENTHS
        .iter()
        .position(|passes| passes.map(u32::from) == offset)
        .unwrap();
    (sixteenths.map(|v| (v / 16) as i32), pass)
}

/// A node's outline with cubic corners, as [`push_outline`] records it.
pub struct Outline(Region);

impl Outline {
    pub fn new(view: View, shape: ([f32; 4], f32), transform: Transform2D) -> Self {
        let (per_px, _) = scales(view);
        let path = PathData::from_tiny_skia_path(&outline(shape.0, shape.1));
        let placed = Placed { transform, per_px };
        Self(Region::of_path(&path, PathFillRule::NonZero, placed))
    }

    pub fn contains(&self, texel: [i32; 2], pass: usize) -> bool {
        self.0.contains(texel, pass)
    }
}

/// What one shadow stores at every sample of a view.
pub struct ShadowSamples {
    /// `None` where the outline does not matter.
    outline: Option<Outline>,
    inner: bool,
    /// `None` when the caster is empty.
    tables: Option<TentTables>,
    /// Premultiplied.
    color: [f32; 4],
    blend_mode: BlendMode,
    rounding: FigmaRounding,
}

impl ShadowSamples {
    pub fn new(view: View, shadow: &Shadow) -> Self {
        let (per_px, effects) = scales(view);
        let ([x0, y0, x1, y1], radius) = shadow.caster;
        let span = |axis: usize, low: f32, high: f32| {
            let [scale, shift] = [shadow.scale[axis], shadow.shift[axis]].map(f64::from);
            let edge = |v: f32| {
                let on_canvas = (f64::from(v) * scale + shift) * f64::from(per_px);
                on_canvas + f64::from(shadow.offset[axis]) * effects
            };
            let (a, b) = (edge(low), edge(high));
            [a.min(b), a.max(b)]
        };
        let tables = (x0 < x1 && y0 < y1).then(|| {
            let caster = TentCaster {
                x: span(0, x0, x1),
                y: span(1, y0, y1),
                corner_radius: f64::from(radius)
                    * f64::from(shadow.scale[0].abs())
                    * f64::from(per_px),
            };
            let kind = if shadow.inner {
                TentKind::Inner
            } else {
                TentKind::Drop
            };
            let blur = f64::from(shadow.blur) * effects;
            let [width, height] = view.size.map(|side| (side * per_px) as i32);
            let tent = TentShadow::new(kind, caster, 0.0, blur).unwrap();
            tent.tables(0..width, 0..height)
        });
        let ColorRgba { r, g, b, a } = shadow.color;
        Self {
            outline: (shadow.inner || !shadow.behind_node)
                .then(|| Outline::new(view, shadow.node, shadow.transform())),
            inner: shadow.inner,
            tables,
            color: [r * a, g * a, b * a, a],
            blend_mode: shadow.blend_mode,
            rounding: view.rounding,
        }
    }

    /// Zero where nothing is drawn.
    pub fn source(&self, texel: [i32; 2], pass: usize) -> [u8; 4] {
        let outline = self.outline.as_ref();
        if outline.is_some_and(|outline| outline.contains(texel, pass) != self.inner) {
            return [0; 4];
        }
        let strength = match &self.tables {
            Some(tables) => tables.evaluate(texel[0], texel[1], pass),
            None => f32::from(u8::from(self.inner)),
        };
        if strength <= 0.0 {
            return [0; 4];
        }
        let offset = NoiseTile::get()
            .unwrap()
            .at(texel[0] as u32, texel[1] as u32);
        dithered(self.color.map(|channel| channel * strength), offset).map(store)
    }

    pub fn over(&self, below: [u8; 4], texel: [i32; 2], pass: usize) -> [u8; 4] {
        blend(
            self.blend_mode,
            self.source(texel, pass),
            below,
            self.rounding,
        )
    }
}
