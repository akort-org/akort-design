//! Shadows of rounded rects at single samples, from the Rust functions of `raster::exact` and integer outlines.

use akort_design::ir::{BlendMode, ColorRgba, Transform2D};
use akort_design::raster::RequestMemoryBudget;
use akort_design::raster::display_list::{
    DisplayListBuilder, EffectSource, PaintCmd, PathFillRule, PathId,
};
use akort_design::raster::exact::noise::NoiseTile;
use akort_design::raster::exact::tent::{TentCaster, TentKind, TentShadow, TentTables};
use akort_design::raster::exact::{SAMPLE_OFFSETS_SIXTEENTHS, blend, dithered, store};
use akort_design::raster::gpu::flatten::{FrameFlattenTracker, flatten_path};

use super::effect_sources::outline;
use super::harness::{Canvas, View, list};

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

/// The edges of a path's fan in 1/256 texel, where the renderer puts its vertices.
pub struct Outline {
    edges: Vec<[[i64; 2]; 2]>,
    /// First and last corner of their box.
    bounds: [[i64; 2]; 2],
}

impl Outline {
    pub fn new(view: View, shape: ([f32; 4], f32), transform: Transform2D) -> Self {
        let (per_px, _) = scales(view);
        let factor = per_px as f32;
        let ts = Transform2D {
            m00: transform.m00 * factor,
            m01: transform.m01 * factor,
            m02: transform.m02 * factor,
            m10: transform.m10 * factor,
            m11: transform.m11 * factor,
            m12: transform.m12 * factor,
        };
        let mut path = None;
        let dl = list(|b| path = Some(push_outline(b, shape)));
        let flat = flatten_path(
            dl.path(path.unwrap()).unwrap(),
            PathFillRule::NonZero,
            &ts.into(),
            view.size.map(|side| side * per_px),
            &RequestMemoryBudget::default(),
            &mut FrameFlattenTracker::default(),
        )
        .unwrap();
        let triangles = flat.vertices().as_chunks::<3>().0.iter();
        let edges = triangles.flat_map(|corners| {
            let [a, b, c] = corners.map(|corner| corner.pos.map(|v| (v * 256.0) as i64));
            [[a, b], [b, c], [c, a]]
        });
        let edges: Vec<_> = edges.collect();
        let along = |axis: usize| edges.iter().flatten().map(move |at| at[axis]);
        let bounds = [
            [0, 1].map(|axis| along(axis).min().unwrap()),
            [0, 1].map(|axis| along(axis).max().unwrap()),
        ];
        Self { edges, bounds }
    }

    /// Winding of a sample; one on an edge belongs to the shape right of it, or else below it.
    pub fn contains(&self, texel: [i32; 2], pass: usize) -> bool {
        let sixteenths = SAMPLE_OFFSETS_SIXTEENTHS[pass];
        let at = |axis: usize| i64::from(texel[axis]) * 256 + i64::from(sixteenths[axis]) * 16;
        let (x, y) = (at(0), at(1));
        let [[left, top], [right, bottom]] = self.bounds;
        if x < left || x > right || y < top || y > bottom {
            return false;
        }
        let turns = self.edges.iter().map(|&[from, to]| {
            let (sign, [ax, ay], [bx, by]) = if from[1] < to[1] {
                (1, from, to)
            } else {
                (-1, to, from)
            };
            let crosses = ay <= y && y < by && (x - ax) * (by - ay) >= (bx - ax) * (y - ay);
            if crosses { sign } else { 0 }
        });
        turns.sum::<i32>() != 0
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
        self.color
            .map(|channel| store(dithered(channel * strength, offset)))
    }

    pub fn over(&self, below: [u8; 4], texel: [i32; 2], pass: usize) -> [u8; 4] {
        blend(self.blend_mode, self.source(texel, pass), below)
    }
}
