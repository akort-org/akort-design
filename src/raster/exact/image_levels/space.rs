//! Which texel of an image lies under a sample.
//!
//! On an upright node the place is an exact fraction, because the node's edges lie on the 1/256
//! grid. Only a sample exactly on the edge between two texels leaves a choice, see [`takes_lower`].
//! Moving every place by half of the smallest step between two places makes that choice and keeps
//! all samples off the edges, so the 64-bit fixed point of [`AxisMap`] always finds the right texel.

use kurbo::Affine;

use super::card::{CardQuad, TILE_TEXELS, TileStarts};
use super::{Adjustments, CubicKernel, ImageLevels, ImageSampling, QuarterTurns};
use crate::raster::exact::blend::read_unit;
use crate::raster::exact::curve::UNITS_PER_TEXEL;
use crate::raster::exact::paint_space::{NodeBox, PaintSpace};
use crate::raster::exact::{FigmaRounding, SAMPLE_OFFSETS_SIXTEENTHS, store};

/// Units of a sample offset, which is given in 1/16 texel.
const UNITS_PER_SIXTEENTH: i32 = UNITS_PER_TEXEL / 16;

/// Node sizes, tile scales and crops become fractions with this denominator.
const FRACTION_ONE: f64 = (1_u64 << 32) as f64;

/// Bits behind the point that a nearest sampler keeps of a place on the image, from 0 to 1.
const PLACE_BITS: u32 = 21;

/// Bound of the numbers that become fractions; with it no product of a map leaves i128.
const MAX_NUMBER: f64 = (1 << 20) as f64;

/// Bound of the numbers of a settled line, which are added and doubled.
const MAX_PRODUCT: i128 = 1 << 124;

/// Farthest corner that a shader's i32 can measure from.
const MAX_CORNER: i64 = 1 << 30;

/// How a paint places its image in the node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ImagePlacement {
    /// Covers the node, centred.
    Fill,
    /// Lies inside the node, centred; the rest stays empty.
    Fit,
    /// Takes the shape of the node.
    Stretch,
    /// Maps the unit box of the node to the unit box of the image.
    Crop(Affine),
    /// Repeats from the node's corner at this many node units per texel of the image.
    Tile(f32),
}

/// Where the samples of a node read its image.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageSpace {
    pub position: ImagePosition,
    pub level: u32,
    /// Size of that level.
    pub size: [u32; 2],
    pub repeats: bool,
    /// Whether samples beside the image paint nothing instead of the nearest texel.
    pub is_empty_outside: bool,
    /// Filters the image instead of reading single texels; its position is then [`ImagePosition::Turned`].
    pub cubic: Option<CubicKernel>,
    /// Changes the mean of `cubic`; an image that is not filtered has them in its texels.
    pub adjustments: Option<Adjustments>,
    /// Where the samples of an upright image begin in each tile of the canvas, in place of [`AxisMap::start`].
    pub card: Option<CardQuad>,
    /// Canvas texel that the texels of [`Self::texel`] count from.
    pub origin: [i32; 2],
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ImagePosition {
    Upright([AxisMap; 2]),
    /// A rotated or skewed node or crop, or a turned image, which no golden shows unfiltered: f32, and the upper texel on an edge.
    Turned(PaintSpace),
}

/// One axis of an upright image, with distances in 1/256 canvas texel from `corner`.
///
/// `start + step * distance` in wrapping 64-bit integers is the fraction of the image, and its
/// product with the size of the level has the texel in the bits above 64. A shader holds each
/// 64-bit number as two u32.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AxisMap {
    pub corner: i32,
    pub step: u64,
    pub start: u64,
    /// The first distance on the image and the first one behind it.
    pub inside: [i32; 2],
    /// Whether the image runs against the axis.
    pub is_mirrored: bool,
}

/// The fraction of an image at a distance: `(slope * distance + offset) / denominator`.
#[derive(Debug, Clone, Copy)]
struct Line {
    slope: i128,
    offset: i128,
    denominator: i128,
}

impl ImageSpace {
    /// `None` when node, image or placement have no area, are not finite or lie beyond any canvas.
    pub fn new(
        node_to_canvas: Affine,
        node_size: [f32; 2],
        image: ImageLevels,
        placement: ImagePlacement,
    ) -> Option<Self> {
        let level = |reduction| image.level_for(reduction);
        let placed = (placement, QuarterTurns::default());
        Self::nearest(node_to_canvas, node_size, image, placed, level, true)
    }

    /// Nearest-neighbor space over the full base image without card-tile shifts, for silhouette pictures sampled at texel centers.
    pub fn nearest_whole_center(
        node_to_canvas: Affine,
        node_size: [f32; 2],
        image: ImageLevels,
        placed: (ImagePlacement, QuarterTurns),
    ) -> Option<Self> {
        let level = image.finest();
        let whole = Self::nearest(node_to_canvas, node_size, image, placed, |_| level, false)?;
        let is_empty_outside = matches!(placed.0, ImagePlacement::Fit | ImagePlacement::Crop(_));
        Some(Self {
            is_empty_outside,
            ..whole
        })
    }

    /// As an export with `sampling` reads the image; `origin` is the root texel of the canvas texel 0.
    ///
    /// The image is turned first and placed afterwards, like an image of the turned size.
    pub fn sampled(
        node_to_canvas: Affine,
        node_size: [f32; 2],
        image: ImageLevels,
        (placement, turns): (ImagePlacement, QuarterTurns),
        (sampling, origin): (ImageSampling, [i32; 2]),
    ) -> Option<Self> {
        let texels_per_px = match sampling {
            ImageSampling::Nearest => {
                let level = |reduction| image.level_for(reduction);
                return Self::nearest(
                    node_to_canvas,
                    node_size,
                    image,
                    (placement, turns),
                    level,
                    true,
                );
            }
            ImageSampling::NearestOfWhole => None,
            ImageSampling::Cubic { texels_per_px } => Some(texels_per_px),
        };
        // Such exports never read a reduced image.
        let level = image.finest();
        let placed = (placement, turns);
        let whole = Self::nearest(node_to_canvas, node_size, image, placed, |_| level, true)?;
        let unit = unit_placement(node_size, turns.size(image.size(0)), placement)?;
        let size = image.size(level);
        let is_empty_outside = matches!(placement, ImagePlacement::Fit | ImagePlacement::Crop(_));
        let nearest = Self {
            is_empty_outside,
            ..whole
        };
        let filtered = texels_per_px.and_then(|per_px| {
            let node = NodeBox::on_pixels(node_to_canvas, node_size, per_px);
            let space = node.paint_space(turns.undone() * unit);
            let image_to_canvas =
                NodeBox::new(node_to_canvas, node_size).node_to_canvas([1.0; 2]) * unit.inverse();
            let [.., c, d, _, _] = image_to_canvas.as_coeffs();
            let kernel = CubicKernel::new(per_px, turns.size(size)[1], c.hypot(d))?;
            space.is_finite().then_some(Self {
                position: ImagePosition::Turned(space),
                cubic: Some(CubicKernel {
                    origin,
                    node: node.upright_corners(),
                    ..kernel
                }),
                card: None,
                ..nearest
            })
        });
        Some(filtered.unwrap_or(nearest))
    }

    fn nearest(
        node_to_canvas: Affine,
        node_size: [f32; 2],
        image: ImageLevels,
        (placement, turns): (ImagePlacement, QuarterTurns),
        level_for: impl Fn(f64) -> u32,
        use_card: bool,
    ) -> Option<Self> {
        let node = NodeBox::snapped(node_to_canvas, node_size);
        let full = image.size(0);
        let is_turned_crop = matches!(placement, ImagePlacement::Crop(crop) if is_turned(crop));
        let is_upright = !is_turned_crop && turns.is_none();
        let upright = node.upright_units().filter(|_| is_upright);
        let (level, position, card) = match upright {
            Some(axes) => {
                let lines = lines(axes.map(|[_, side]| side), node_size, full, placement)?;
                let reduction = [0, 1].map(|axis: usize| lines[axis].texels_per_texel(full[axis]));
                let level = level_for(reduction[0].max(reduction[1]));
                let size = image.size(level);
                let map = |axis: usize| AxisMap::new(axes[axis][0], lines[axis], size[axis]);
                let mut maps = [map(0)?, map(1)?];
                let ends = [0, 1].map(|axis: usize| lines[axis].ends(axes[axis][1]));
                // On which quad Figma draws a fitted image is not known: neither the node nor the image in it fits all exports.
                let card = CardQuad::new(axes, ends)
                    .filter(|_| use_card && placement != ImagePlacement::Fit);
                for (map, step) in maps.iter_mut().zip(card.iter().flat_map(CardQuad::steps)) {
                    map.step = step;
                }
                (level, ImagePosition::Upright(maps), card)
            }
            None => {
                let unit = unit_placement(node_size, turns.size(full), placement)?;
                let space = node.paint_space(turns.undone() * unit);
                let level = level_for(turned_reduction(&space, full)?);
                (level, ImagePosition::Turned(space), None)
            }
        };
        Some(Self {
            position,
            level,
            size: image.size(level),
            repeats: matches!(placement, ImagePlacement::Tile(_)),
            is_empty_outside: placement == ImagePlacement::Fit,
            cubic: None,
            adjustments: None,
            card,
            origin: [0; 2],
        })
    }

    /// The same space for texels that are counted from `origin`.
    pub fn seen_from(self, origin: [i32; 2]) -> Self {
        let position = match self.position {
            ImagePosition::Upright(maps) => {
                let moved = |axis: usize| AxisMap {
                    corner: maps[axis]
                        .corner
                        .saturating_sub(origin[axis].saturating_mul(UNITS_PER_TEXEL)),
                    ..maps[axis]
                };
                ImagePosition::Upright([moved(0), moved(1)])
            }
            ImagePosition::Turned(space) => ImagePosition::Turned(space.seen_from(origin)),
        };
        let cubic = self.cubic.map(|kernel| CubicKernel {
            origin: [0, 1].map(|axis: usize| kernel.origin[axis].saturating_add(origin[axis])),
            node: kernel.node.map(|corners| {
                corners.map(|corner| {
                    let moved = |axis: usize| origin[axis].saturating_mul(UNITS_PER_TEXEL);
                    [0, 1].map(|axis: usize| corner[axis].saturating_sub(moved(axis)))
                })
            }),
            ..kernel
        });
        Self {
            position,
            cubic,
            origin: [0, 1].map(|axis: usize| self.origin[axis].saturating_add(origin[axis])),
            ..self
        }
    }

    /// The tile of the canvas that a texel lies in.
    pub fn tile(&self, texel: [i32; 2]) -> [i32; 2] {
        [0, 1].map(|axis: usize| {
            let root = texel[axis].saturating_add(self.origin[axis]);
            root.div_euclid(TILE_TEXELS)
        })
    }

    /// The filtered colour that a pass takes for a canvas texel, premultiplied and in units; `texel` gives the straight bytes of one. `None` paints nothing.
    pub fn filtered(
        &self,
        kernel: &CubicKernel,
        (canvas_texel, pass): ([i32; 2], usize),
        texel: impl Fn(u32, u32) -> [u8; 4],
    ) -> Option<[f32; 4]> {
        let ImagePosition::Turned(space) = &self.position else {
            return None;
        };
        let point = kernel.point(canvas_texel, pass);
        if kernel.cuts(point) {
            return None;
        }
        let place = space.at(point);
        if self.is_empty_outside && !place.iter().all(|at| (0.0..1.0).contains(at)) {
            return None;
        }
        let [across, down] = [0, 1].map(|axis: usize| {
            let at = if self.repeats {
                place[axis] - place[axis].floor()
            } else {
                place[axis]
            };
            kernel.weights(at * self.size[axis] as f32, self.size[axis])
        });
        // Added in the order of the shader and divided once, because single floats round at every step.
        let (mut sums, mut weight) = ([0.0_f32; 4], 0.0_f32);
        for (y, down) in down {
            for (x, across) in across.clone() {
                let both = across * down;
                for (sum, byte) in sums.iter_mut().zip(texel(x, y)) {
                    *sum += read_unit(byte, FigmaRounding::Export) * both;
                }
                weight += both;
            }
        }
        // Beside an image the farther texels can weigh less than nothing.
        if weight <= 0.0 {
            return Some([0.0; 4]);
        }
        // Figma stores the mean, and the next draw reads it like an image that nothing filtered.
        let [red, green, blue, alpha] = sums.map(|sum| sum.clamp(0.0, weight) / weight);
        let color = [red, green, blue];
        let color = self.adjustments.map_or(color, |adjust| adjust.color(color));
        let mean = [color[0], color[1], color[2], alpha].map(store);
        let [red, green, blue, alpha] = mean.map(|byte| read_unit(byte, FigmaRounding::Export));
        Some([red * alpha, green * alpha, blue * alpha, alpha])
    }

    /// The texel of the level at picture texel center `(texel + 0.5)`; `None` paints nothing.
    pub fn texel_center(&self, texel: [i64; 2]) -> Option<[u32; 2]> {
        let found = match &self.position {
            ImagePosition::Upright(maps) => {
                let half = i64::from(UNITS_PER_TEXEL / 2);
                let distance = [0, 1].map(|axis: usize| {
                    let place = texel[axis]
                        .saturating_mul(i64::from(UNITS_PER_TEXEL))
                        .saturating_add(half);
                    place
                        .saturating_sub(i64::from(maps[axis].corner))
                        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
                });
                [0, 1].map(|axis: usize| {
                    maps[axis].texel(
                        maps[axis].start,
                        distance[axis],
                        self.size[axis],
                        self.repeats,
                    )
                })
            }
            ImagePosition::Turned(space) => {
                let point = [texel[0] as f32 + 0.5, texel[1] as f32 + 0.5];
                let place = space.at(point);
                [0, 1].map(|axis: usize| turned_texel(place[axis], self.size[axis], self.repeats))
            }
        };
        let [x, y] = found;
        let is_outside = self.is_empty_outside && !(x.is_inside && y.is_inside);
        (!is_outside).then_some([x.texel, y.texel])
    }

    /// The texel of the level that a pass reads for a canvas texel; `None` paints nothing. [`ImageReader`] is faster for many.
    pub fn texel(&self, canvas_texel: [i32; 2], pass: usize) -> Option<[u32; 2]> {
        let starts = self.card.map(|card| card.starts(self.tile(canvas_texel)));
        self.texel_from(starts.as_ref(), canvas_texel, pass)
    }

    /// [`Self::texel`] with the starts of its tile.
    fn texel_from(
        &self,
        starts: Option<&TileStarts>,
        canvas_texel: [i32; 2],
        pass: usize,
    ) -> Option<[u32; 2]> {
        let offset = SAMPLE_OFFSETS_SIXTEENTHS[pass];
        let found = match &self.position {
            ImagePosition::Upright(maps) => {
                let distance = [0, 1].map(|axis: usize| {
                    let units = i32::from(offset[axis]) * UNITS_PER_SIXTEENTH;
                    let place = canvas_texel[axis]
                        .saturating_mul(UNITS_PER_TEXEL)
                        .saturating_add(units);
                    place.saturating_sub(maps[axis].corner)
                });
                let card = self.card.as_ref().zip(starts).map(|(card, starts)| {
                    let triangle = card.triangle(distance.map(i64::from));
                    starts[pass].map(|axis| axis[triangle])
                });
                [0, 1].map(|axis: usize| {
                    let start = card.map_or(maps[axis].start, |starts| starts[axis]);
                    maps[axis].texel(start, distance[axis], self.size[axis], self.repeats)
                })
            }
            ImagePosition::Turned(space) => {
                let point = [0, 1].map(|axis: usize| {
                    canvas_texel[axis] as f32 + f32::from(offset[axis]) * (1.0 / 16.0)
                });
                let place = space.at(point);
                [0, 1].map(|axis: usize| turned_texel(place[axis], self.size[axis], self.repeats))
            }
        };
        let [x, y] = found;
        let is_outside = self.is_empty_outside && !(x.is_inside && y.is_inside);
        (!is_outside).then_some([x.texel, y.texel])
    }
}

/// Reads an image for canvas texels one after the other, and keeps what the tile of the last one needs.
#[derive(Debug)]
pub struct ImageReader<'s> {
    space: &'s ImageSpace,
    /// By column of tiles, for one row of them.
    tiles: Vec<([i32; 2], TileStarts)>,
}

impl<'s> ImageReader<'s> {
    pub fn new(space: &'s ImageSpace) -> Self {
        Self {
            space,
            tiles: Vec::new(),
        }
    }

    /// [`ImageSpace::texel`]
    pub fn texel(&mut self, canvas_texel: [i32; 2], pass: usize) -> Option<[u32; 2]> {
        let Some(card) = &self.space.card else {
            return self.space.texel_from(None, canvas_texel, pass);
        };
        let tile = self.space.tile(canvas_texel);
        let known = self.tiles.iter().position(|(known, _)| *known == tile);
        let index = known.unwrap_or_else(|| {
            self.tiles.retain(|(known, _)| known[1] == tile[1]);
            self.tiles.push((tile, card.starts(tile)));
            self.tiles.len() - 1
        });
        let starts = &self.tiles[index].1;
        self.space.texel_from(Some(starts), canvas_texel, pass)
    }
}

/// A texel on one axis; beside the image it is the nearest one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Found {
    texel: u32,
    is_inside: bool,
}

impl AxisMap {
    fn new(corner: i64, line: Line, size: u32) -> Option<Self> {
        let near = corner.clamp(-MAX_CORNER, MAX_CORNER);
        let line = line.seen_from(near - corner)?.settled(size)?;
        Some(Self {
            corner: near as i32,
            step: fixed_fraction(line.slope, line.denominator),
            start: fixed_fraction(line.offset, line.denominator),
            inside: line.inside(),
            is_mirrored: line.slope < 0,
        })
    }

    /// The texel at a distance from the corner, on a line that has the place `start` there.
    fn texel(&self, start: u64, distance: i32, size: u32, repeats: bool) -> Found {
        let [first, end] = self.inside;
        if !repeats && (distance < first || distance >= end) {
            let is_low = (distance < first) != self.is_mirrored;
            return Found {
                texel: if is_low { 0 } else { size - 1 },
                is_inside: false,
            };
        }
        let steps = i64::from(distance).cast_unsigned();
        let fraction = start.wrapping_add(self.step.wrapping_mul(steps));
        let texel = sampled_texel((fraction >> (u64::BITS - PLACE_BITS)) as u32, size);
        // Rounding can put a place at an end of the image a hair beside it, which reads the texel there.
        let is_low = (i64::from(distance) - i64::from(first)
            < i64::from(end) - i64::from(distance))
            != self.is_mirrored;
        let quarter = fraction >> (u64::BITS - 2);
        let texel = match (repeats, is_low, quarter) {
            (false, true, 3) => 0,
            (false, false, 0) => size - 1,
            _ => texel,
        };
        Found {
            texel,
            is_inside: true,
        }
    }
}

/// Which side a sample takes that lies exactly on the edge between two texels.
///
/// The card interpolates the place of a sample as `factor * x + c` and cuts every result off, the
/// factor included. If f32 cannot hold the factor, the place ends just below the edge and the
/// sample reads the lower texel; an exact factor, such as a power of two, gives the upper one.
/// The rule was chosen on sds 9762:1103, 348:13474, 348:13517, 348:15098 and 348:15101. Calibration
/// nodes I3 to I7 will decide; until then [`EDGE_RULE`] is the only place that knows it.
fn takes_lower(factor: Line, rule: EdgeRule) -> bool {
    match rule {
        EdgeRule::Upper => false,
        EdgeRule::LowerUnlessExact => !factor.has_f32_slope(),
    }
}

const EDGE_RULE: EdgeRule = EdgeRule::LowerUnlessExact;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EdgeRule {
    /// What factors rounded to nearest give on nearly every edge.
    #[cfg_attr(not(test), expect(dead_code, reason = "kept for calibration I3 to I7"))]
    Upper,
    LowerUnlessExact,
}

impl Line {
    fn new(slope: i128, offset: i128, denominator: i128) -> Option<Self> {
        if slope == 0 || denominator == 0 {
            return None;
        }
        let shared = gcd(gcd(slope, offset), denominator) * denominator.signum();
        Some(Self {
            slope: slope / shared,
            offset: offset / shared,
            denominator: denominator / shared,
        })
    }

    /// The same line for distances that are measured from a point `moved` units further on.
    fn seen_from(self, moved: i64) -> Option<Self> {
        let shift = self.slope.checked_mul(i128::from(moved))?;
        Line::new(
            self.slope,
            self.offset.checked_add(shift)?,
            self.denominator,
        )
    }

    /// Moves every place by half of the smallest step between places, away from the edges of `size` texels.
    fn settled(self, size: u32) -> Option<Self> {
        self.settled_by(size, EDGE_RULE)
    }

    fn settled_by(self, size: u32, rule: EdgeRule) -> Option<Self> {
        let steps = 2 * i128::from(size);
        let nudge = if takes_lower(self, rule) { -1 } else { 1 };
        let scaled = |v: i128| v.checked_mul(steps).filter(|v| v.abs() < MAX_PRODUCT);
        Some(Self {
            slope: scaled(self.slope)?,
            offset: scaled(self.offset)? + nudge,
            denominator: scaled(self.denominator)?,
        })
    }

    /// The places at the distances 0 and `side`, as fractions with a positive denominator.
    fn ends(self, side: i64) -> [(i128, i128); 2] {
        [0, side].map(|distance| {
            let place = self.slope * i128::from(distance) + self.offset;
            (place, self.denominator)
        })
    }

    /// The distances with a place from 0 to below 1, for a line that touches neither.
    fn inside(self) -> [i32; 2] {
        // Only whole numbers above the crossing count, so rounding up finds them in both directions.
        let crossing = |place: i128| ceil_div(place - self.offset, self.slope);
        let ends = [crossing(0), crossing(self.denominator)];
        let [first, end] = if self.slope > 0 {
            ends
        } else {
            [ends[1], ends[0]]
        };
        [first, end].map(|v| v.clamp(i32::MIN.into(), i32::MAX.into()) as i32)
    }

    /// Image texels per canvas texel, for an image of `size` texels.
    fn texels_per_texel(self, size: u32) -> f64 {
        let units = i128::from(UNITS_PER_TEXEL) * i128::from(size);
        let shared = gcd(self.slope * units, self.denominator);
        (self.slope * units / shared).unsigned_abs() as f64 / (self.denominator / shared) as f64
    }

    fn has_f32_slope(self) -> bool {
        let shared = gcd(self.slope, self.denominator);
        let slope = (self.slope / shared).unsigned_abs();
        let significant = slope >> slope.trailing_zeros();
        (self.denominator / shared).count_ones() == 1 && significant < 1 << f32::MANTISSA_DIGITS
    }
}

/// The exact line of each axis for a node with these sides in units.
fn lines(
    sides: [i64; 2],
    node_size: [f32; 2],
    image: [u32; 2],
    placement: ImagePlacement,
) -> Option<[Line; 2]> {
    let one = FRACTION_ONE as i128;
    let [width, height] = sides.map(|side| i128::from(side.abs()));
    let [image_w, image_h] = image.map(i128::from);
    let centred = |is_width_shared: bool| {
        let (shared_side, shared_texels) = if is_width_shared {
            (width, image_w)
        } else {
            (height, image_h)
        };
        [0, 1].map(|axis: usize| {
            let (side, texels) = (i128::from(sides[axis]), i128::from(image[axis]));
            let sign = side.signum();
            Line::new(
                2 * shared_texels * sign,
                shared_side * texels - side.abs() * shared_texels,
                2 * shared_side * texels,
            )
        })
    };
    let cropped = |axis: usize, scale: f64, offset: f64| {
        let side = i128::from(sides[axis]);
        Line::new(fraction(scale)?, fraction(offset)? * side, one * side)
    };
    let is_wider = width * image_h >= height * image_w;
    let [x, y] = match placement {
        ImagePlacement::Fill => centred(is_wider),
        ImagePlacement::Fit => centred(!is_wider),
        ImagePlacement::Stretch => [0, 1].map(|axis| cropped(axis, 1.0, 0.0)),
        ImagePlacement::Crop(crop) => {
            let [a, _, _, d, x, y] = crop.as_coeffs();
            [cropped(0, a, x), cropped(1, d, y)]
        }
        ImagePlacement::Tile(scale) => {
            let scale = fraction(f64::from(scale)).filter(|&scale| scale > 0)?;
            let tiled = |axis: usize| {
                let node = fraction(f64::from(node_size[axis]))?;
                let tile = scale * i128::from(image[axis]);
                Line::new(node, 0, tile.checked_mul(sides[axis].into())?)
            };
            [tiled(0), tiled(1)]
        }
    };
    Some([x?, y?])
}

/// [`lines`] for a turned node or crop, as an affine from the unit node to the unit image.
fn unit_placement(
    node_size: [f32; 2],
    image: [u32; 2],
    placement: ImagePlacement,
) -> Option<Affine> {
    let [node_w, node_h] = node_size.map(f64::from);
    let [image_w, image_h] = image.map(f64::from);
    let (across, down) = (node_w / image_w, node_h / image_h);
    let centred = |scale: f64| {
        let (x, y) = (across / scale, down / scale);
        Affine::new([x, 0.0, 0.0, y, (1.0 - x) * 0.5, (1.0 - y) * 0.5])
    };
    let unit = match placement {
        ImagePlacement::Fill => centred(across.max(down)),
        ImagePlacement::Fit => centred(across.min(down)),
        ImagePlacement::Stretch => Affine::IDENTITY,
        ImagePlacement::Crop(crop) => crop,
        ImagePlacement::Tile(scale) if scale > 0.0 => {
            Affine::scale_non_uniform(across / f64::from(scale), down / f64::from(scale))
        }
        ImagePlacement::Tile(_) => return None,
    };
    unit.is_finite().then_some(unit)
}

fn is_turned(crop: Affine) -> bool {
    let [_, skew_y, skew_x, ..] = crop.as_coeffs();
    skew_y != 0.0 || skew_x != 0.0
}

/// Image texels per canvas texel along the canvas axis that skips the most.
fn turned_reduction(space: &PaintSpace, image: [u32; 2]) -> Option<f64> {
    let [x, y] = canvas_steps(space, image);
    let reduction = x.max(y);
    (space.is_finite() && reduction > 0.0).then_some(reduction)
}

/// Image texels per canvas texel along each canvas axis.
fn canvas_steps(space: &PaintSpace, image: [u32; 2]) -> [f64; 2] {
    [0, 1].map(|canvas_axis: usize| {
        let steps = [0, 1]
            .map(|axis: usize| f64::from(space.rows[axis][canvas_axis]) * f64::from(image[axis]));
        steps[0].hypot(steps[1])
    })
}

/// The texel that the card's nearest sampler reads: it cuts a place on the image to [`PLACE_BITS`] behind the point before it counts texels.
///
/// So a sample may lie up to `size` / 2^21 texel past an edge and still read the texel before it. Measured
/// on every edge of 15 sizes from 64 to 3,000 texels, and on 2,158 samples near an edge in Figma's exports.
fn sampled_texel(place: u32, size: u32) -> u32 {
    ((u64::from(place) * u64::from(size)) >> PLACE_BITS) as u32
}

fn turned_texel(place: f32, size: u32, repeats: bool) -> Found {
    let is_inside = repeats || (0.0..1.0).contains(&place);
    let place = if repeats {
        place - place.floor()
    } else {
        place
    };
    // The cast takes everything below 0 to 0.
    let texel = sampled_texel((place * (1_u32 << PLACE_BITS) as f32) as u32, size);
    Found {
        texel: texel.min(size - 1),
        is_inside,
    }
}

/// A number in 1/[`FRACTION_ONE`], for numbers that a design can hold.
fn fraction(value: f64) -> Option<i128> {
    (value.abs() < MAX_NUMBER).then(|| (value * FRACTION_ONE).round() as i128)
}

/// The part of a fraction behind the point, in 1/2^64, rounded to nearest.
fn fixed_fraction(numerator: i128, denominator: i128) -> u64 {
    let mut rest = numerator.rem_euclid(denominator);
    let mut bits = 0_u64;
    for _ in 0..u64::BITS {
        rest *= 2;
        bits <<= 1;
        if rest >= denominator {
            rest -= denominator;
            bits |= 1;
        }
    }
    bits.wrapping_add(u64::from(2 * rest >= denominator))
}

fn ceil_div(numerator: i128, denominator: i128) -> i128 {
    -(-numerator * denominator.signum()).div_euclid(denominator.abs())
}

fn gcd(a: i128, b: i128) -> i128 {
    let (mut a, mut b) = (a.abs(), b.abs());
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

#[cfg(test)]
mod tests;
