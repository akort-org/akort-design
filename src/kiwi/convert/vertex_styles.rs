//! `vectorData.styleOverrideTable`: what single vertices of a vector have instead of the values of their node.

use std::collections::{BTreeMap, HashMap};

use crate::error::DesignResult;
use crate::ir::{
    ImportDiagnostics, NodeId, StrokeCap, StrokeJoin, VectorData, VertexStyle, normalize_f32,
};
use crate::kiwi::schema_table::KiwiValue;
use crate::kiwi::wire::reserve_additional;
use crate::limits::{MemoryReservation, RequestMemoryBudget};

use super::geometry::corner_radii_from_kiwi;
use super::utf::{
    stroke_cap_from_wire, stroke_cap_to_wire, stroke_join_from_wire, stroke_join_to_wire,
    vector_from_kiwi,
};

/// Values of the node, which a vertex without a style of its own has.
#[derive(Debug, Clone, Copy)]
struct NodeLook {
    cap: StrokeCap,
    join: StrokeJoin,
    radius: f32,
}

/// The outline of a network as paths, and what its vertices change.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct VertexData {
    pub(super) outline: Vec<String>,
    pub(super) styles: Vec<VertexStyle>,
}

/// The rows of the table with the number of each vertex's row; row ids start at 1.
pub(super) fn to_wire(styles: &[VertexStyle]) -> (KiwiValue, Vec<(u32, u32)>) {
    let mut rows: Vec<VertexStyle> = Vec::new();
    let mut known = HashMap::new();
    let mut ids = Vec::with_capacity(styles.len());
    for style in styles {
        let row = VertexStyle {
            vertex: 0,
            ..*style
        };
        let radius = row.radius.map(|radius| normalize_f32(radius).to_bits());
        let id = *known.entry((row.cap, row.join, radius)).or_insert_with(|| {
            rows.push(row);
            rows.len() as u32
        });
        ids.push((style.vertex, id));
    }
    let table = rows.iter().zip(1_u32..).map(|(row, id)| {
        let fields = [
            ("styleID", Some(KiwiValue::Uint(id))),
            (
                "strokeCap",
                row.cap
                    .map(|cap| KiwiValue::enum_named(stroke_cap_to_wire(cap))),
            ),
            (
                "strokeJoin",
                row.join
                    .map(|join| KiwiValue::enum_named(stroke_join_to_wire(join))),
            ),
            ("cornerRadius", row.radius.map(KiwiValue::Float)),
        ];
        let fields = fields.into_iter();
        let stated = fields.filter_map(|(name, value)| Some((name.to_owned(), value?)));
        KiwiValue::Object(stated.collect())
    });
    (KiwiValue::Array(table.collect()), ids)
}

struct Row {
    cap: Option<StrokeCap>,
    join: Option<StrokeJoin>,
    radius: Option<f32>,
}

/// The rows by their number, the first of each.
fn rows(vector_data: &KiwiValue) -> BTreeMap<u32, Row> {
    let table = vector_data
        .field("styleOverrideTable")
        .and_then(KiwiValue::as_array);
    let row = |row: &KiwiValue| {
        let name = |field: &str| row.field(field).and_then(KiwiValue::as_str);
        let id = row.field("styleID").and_then(KiwiValue::as_u32)?;
        let own = Row {
            cap: name("strokeCap").map(|cap| stroke_cap_from_wire(Some(cap))),
            join: name("strokeJoin").map(|join| stroke_join_from_wire(Some(join))),
            radius: row
                .field("cornerRadius")
                .and_then(KiwiValue::as_f32)
                .filter(|radius| radius.is_finite()),
        };
        Some((id, own))
    };
    let mut all = BTreeMap::new();
    for (id, own) in table.into_iter().flatten().filter_map(row) {
        all.entry(id).or_insert(own);
    }
    all
}

#[derive(Debug, Clone, Copy)]
struct NetVertex {
    style: u32,
    at: [f32; 2],
}

#[derive(Debug, Clone, Copy)]
struct NetSegment {
    ends: [usize; 2],
    tangents: [[f32; 2]; 2],
}

/// Vertices, segments and the loops of regions with their winding code.
struct Network {
    vertices: Vec<NetVertex>,
    segments: Vec<NetSegment>,
    regions: Vec<Vec<Vec<usize>>>,
}

fn read_network(blob: &[u8], [scale_x, scale_y]: [f32; 2]) -> Option<Network> {
    let mut words = blob.as_chunks::<4>().0.iter().copied();
    let counts: [usize; 3] = {
        let mut next = || words.next().map(|word| u32::from_le_bytes(word) as usize);
        [next()?, next()?, next()?]
    };
    let needed = counts[0]
        .checked_mul(3)?
        .checked_add(counts[1].checked_mul(7)?)?;
    if needed > blob.len() / 4 {
        return None;
    }
    let mut number = || words.next().map(u32::from_le_bytes);
    let mut vertices = Vec::with_capacity(counts[0]);
    for _ in 0..counts[0] {
        let style = number()?;
        let at = [
            f32::from_bits(number()?) * scale_x,
            f32::from_bits(number()?) * scale_y,
        ];
        vertices.push(NetVertex { style, at });
    }
    let mut segments = Vec::with_capacity(counts[1]);
    for _ in 0..counts[1] {
        number()?;
        let mut end = || {
            let vertex = number()? as usize;
            let tangent = [
                f32::from_bits(number()?) * scale_x,
                f32::from_bits(number()?) * scale_y,
            ];
            (vertex < counts[0]).then_some((vertex, tangent))
        };
        let (from, to) = (end()?, end()?);
        segments.push(NetSegment {
            ends: [from.0, to.0],
            tangents: [from.1, to.1],
        });
    }
    let mut regions = Vec::new();
    for _ in 0..counts[2] {
        number()?;
        let mut loops = Vec::new();
        for _ in 0..number()? {
            let length = number()?;
            let ids: Option<Vec<usize>> = (0..length)
                .map(|_| number().map(|id| id as usize).filter(|id| *id < counts[1]))
                .collect();
            loops.push(ids?);
        }
        regions.push(loops);
    }
    Some(Network {
        vertices,
        segments,
        regions,
    })
}

impl Network {
    /// Whether every vertex joins at most two segments, so that paths can say it.
    fn is_plain(&self) -> bool {
        let mut degrees = vec![0_u8; self.vertices.len()];
        for end in self.segments.iter().flat_map(|segment| segment.ends) {
            degrees[end] = degrees[end].saturating_add(1);
        }
        degrees.iter().all(|degree| *degree <= 2)
    }

    /// The segments as chains, each with its first vertex and whether it returns there; those of one region together.
    fn chains(&self) -> Vec<Vec<(usize, Vec<usize>, bool)>> {
        let mut used = vec![false; self.segments.len()];
        let mut paths = Vec::new();
        for region in &self.regions {
            let chains: Vec<_> = region
                .iter()
                .filter_map(|ids| {
                    let first = self.segments[*ids.first()?];
                    let next = ids.get(1).map(|id| self.segments[*id].ends);
                    // The first segment runs towards the second one.
                    let is_forward = next.is_none_or(|ends| ends.contains(&first.ends[1]));
                    for id in ids {
                        used[*id] = true;
                    }
                    let start = first.ends[usize::from(!is_forward)];
                    let end = ids.iter().fold(start, |at, id| {
                        let ends = self.segments[*id].ends;
                        ends[usize::from(ends[0] == at)]
                    });
                    Some((start, ids.clone(), end == start))
                })
                .collect();
            paths.push(chains);
        }
        // The segments of each vertex, the last one first; those in use are taken off when they are met.
        let mut open: Vec<Vec<usize>> = vec![Vec::new(); self.vertices.len()];
        for (id, segment) in self.segments.iter().enumerate().rev() {
            let [start, end] = segment.ends;
            open[start].push(id);
            if end != start {
                open[end].push(id);
            }
        }
        for seed in 0..self.segments.len() {
            if used[seed] {
                continue;
            }
            used[seed] = true;
            let [start, end] = self.segments[seed].ends;
            let (mut chain, mut first, mut last) = (vec![seed], start, end);
            let mut next_at = |vertex: usize| {
                let id = std::iter::from_fn(|| open[vertex].pop()).find(|id| !used[*id])?;
                used[id] = true;
                let ends = self.segments[id].ends;
                Some((id, ends[usize::from(ends[0] == vertex)]))
            };
            while first != last
                && let Some((id, vertex)) = next_at(last)
            {
                chain.push(id);
                last = vertex;
            }
            chain.reverse();
            while first != last
                && let Some((id, vertex)) = next_at(first)
            {
                chain.push(id);
                first = vertex;
            }
            chain.reverse();
            paths.push(vec![(first, chain, first == last)]);
        }
        paths
    }
}

/// The vertices of the nodeChange `nc` when an instance gives it `size`, as they matter for its stroke.
pub(crate) fn vertices_at_size(
    nc: &KiwiValue,
    blob: &[u8],
    size: [f32; 2],
    id: &NodeId,
    budget: &RequestMemoryBudget,
) -> DesignResult<VectorData> {
    let mut retained = budget.try_reserve(0)?;
    // The import has reported what a network with branches cannot say.
    let mut diagnostics = ImportDiagnostics::default();
    let found = of_node(
        nc,
        blob,
        Some(size),
        false,
        id,
        budget,
        &mut retained,
        &mut diagnostics,
    )?;
    Ok(VectorData {
        outline: found.outline,
        vertex_styles: found.styles,
        ..VectorData::default()
    })
}

/// [`from_wire`] of the nodeChange `nc`, whose network is `blob`; `needs_line` if no other path says the line.
///
/// `at_size` replaces the size of the node itself.
#[allow(clippy::too_many_arguments)]
pub(super) fn of_node(
    nc: &KiwiValue,
    blob: &[u8],
    at_size: Option<[f32; 2]>,
    needs_line: bool,
    id: &NodeId,
    budget: &RequestMemoryBudget,
    retained: &mut MemoryReservation,
    diagnostics: &mut ImportDiagnostics,
) -> DesignResult<VertexData> {
    let Some(data) = nc.field("vectorData") else {
        return Ok(VertexData::default());
    };
    let size = |value: Option<&KiwiValue>| value.and_then(vector_from_kiwi);
    // A straight line has no width or no height, and still a scale along itself.
    let ratio = |own: f32, normal: f32| {
        let ratio = own / normal;
        let is_usable = own > 0.0 && normal > 0.0 && ratio.is_finite();
        if is_usable { ratio } else { 1.0 }
    };
    let own_size = at_size
        .map(|[w, h]| (w, h))
        .or_else(|| size(nc.field("size")));
    let scale = own_size
        .zip(size(data.field("normalizedSize")))
        .map(|((w, h), (nx, ny))| [ratio(w, nx), ratio(h, ny)]);
    let name = |field: &str| nc.field(field).and_then(KiwiValue::as_str);
    let node = NodeLook {
        cap: stroke_cap_from_wire(name("strokeCap")),
        join: stroke_join_from_wire(name("strokeJoin")),
        radius: corner_radii_from_kiwi(nc).top_left,
    };
    let paints = nc.field("strokePaints").and_then(KiwiValue::as_array);
    let is_stroked = paints.is_some_and(|paints| !paints.is_empty());
    from_wire(
        data,
        blob,
        scale.unwrap_or([1.0; 2]),
        (node, is_stroked),
        needs_line,
        id,
        budget,
        retained,
        diagnostics,
    )
}

/// Reads the vertices that differ from their node, or have a radius at all; empty if there are none and no line is needed.
///
/// A network whose vertices join more than two segments has no paths that say the styles; losing them is reported.
#[allow(clippy::too_many_arguments)]
fn from_wire(
    vector_data: &KiwiValue,
    blob: &[u8],
    scale: [f32; 2],
    (node, is_stroked): (NodeLook, bool),
    needs_line: bool,
    id: &NodeId,
    budget: &RequestMemoryBudget,
    retained: &mut MemoryReservation,
    diagnostics: &mut ImportDiagnostics,
) -> DesignResult<VertexData> {
    let rows = rows(vector_data);
    if rows.is_empty() && node.radius <= 0.0 && !needs_line {
        return Ok(VertexData::default());
    }
    let _scratch = budget.try_reserve(blob.len().saturating_mul(4))?;
    let Some(network) = read_network(blob, scale) else {
        return Ok(VertexData::default());
    };
    let style_of = |vertex: &NetVertex, is_end: bool| {
        let row = rows.get(&vertex.style).filter(|_| vertex.style != 0);
        VertexStyle {
            vertex: 0,
            cap: row
                .and_then(|row| row.cap)
                .filter(|cap| is_stroked && is_end && *cap != node.cap),
            join: row
                .and_then(|row| row.join)
                .filter(|join| is_stroked && !is_end && *join != node.join),
            radius: row
                .and_then(|row| row.radius)
                .filter(|radius| *radius != node.radius),
        }
    };
    let plain = VertexStyle::default();
    let is_plain = network.is_plain();
    if !is_plain {
        let differs = |vertex: &NetVertex| {
            style_of(vertex, true) != plain || style_of(vertex, false) != plain
        };
        if network.vertices.iter().any(differs) {
            diagnostics.record(
                "VertexStylesOfBranchedVector",
                "a vector whose lines branch has caps, joins or radii of single vertices; only the preserved file data keeps them",
                Some(id.as_str()),
            );
        }
        if !needs_line {
            return Ok(VertexData::default());
        }
    }
    let mut found = VertexData::default();
    let mut has_radius = node.radius > 0.0;
    let mut count = 0_u32;
    for chains in network.chains() {
        let mut path = String::new();
        for (first, segments, is_closed) in chains {
            write_chain(&mut path, &network, first, &segments, is_closed);
            let mut at = first;
            let points = segments.len() + usize::from(!is_closed);
            for index in 0..points {
                let is_end = !is_closed && (index == 0 || index + 1 == points);
                let style = style_of(&network.vertices[at], is_end);
                if is_plain && style != plain {
                    has_radius |= style.radius.is_some();
                    found.styles.push(VertexStyle {
                        vertex: count,
                        ..style
                    });
                }
                count += 1;
                if let Some(id) = segments.get(index) {
                    let ends = network.segments[*id].ends;
                    at = ends[usize::from(ends[0] == at)];
                }
            }
        }
        found.outline.push(path);
    }
    if found.styles.is_empty() && !has_radius && !needs_line {
        return Ok(VertexData::default());
    }
    let text: usize = found.outline.iter().map(String::capacity).sum();
    let bytes = text
        + found.outline.capacity() * size_of::<String>()
        + found.styles.capacity() * size_of::<VertexStyle>();
    reserve_additional(budget, retained, bytes)?;
    Ok(found)
}

fn write_chain(
    out: &mut String,
    network: &Network,
    first: usize,
    segments: &[usize],
    is_closed: bool,
) {
    use std::fmt::Write as _;
    let [x, y] = network.vertices[first].at;
    let gap = if out.is_empty() { "" } else { " " };
    let _ = write!(out, "{gap}M {x} {y}");
    let mut at = first;
    for (index, id) in segments.iter().enumerate() {
        let NetSegment { ends, tangents } = network.segments[*id];
        let is_forward = ends[0] == at;
        let [from, to] = if is_forward {
            tangents
        } else {
            [tangents[1], tangents[0]]
        };
        let start = network.vertices[at].at;
        at = ends[usize::from(is_forward)];
        let end = network.vertices[at].at;
        let is_line = [from, to].as_flattened().iter().all(|v| v.abs() < 1e-6);
        // `Z` draws the last line itself.
        if is_line && is_closed && index + 1 == segments.len() {
            break;
        }
        if is_line {
            let _ = write!(out, " L {} {}", end[0], end[1]);
        } else {
            let [a, b] = [[start, from], [end, to]].map(|[p, t]| [p[0] + t[0], p[1] + t[1]]);
            let _ = write!(
                out,
                " C {} {} {} {} {} {}",
                a[0], a[1], b[0], b[1], end[0], end[1]
            );
        }
    }
    if is_closed {
        out.push_str(" Z");
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn object<const N: usize>(fields: [(&str, KiwiValue); N]) -> KiwiValue {
        KiwiValue::Object(BTreeMap::from(
            fields.map(|(name, value)| (name.to_owned(), value)),
        ))
    }

    /// The paths of a node of `size` whose network joins `points` in a row; one region holds them all if `in_region`.
    fn lines(
        points: &[[f32; 2]],
        normal: [f32; 2],
        size: [f32; 2],
        in_region: bool,
    ) -> Vec<String> {
        let count = points.len() as u32;
        let mut words = vec![count, count - 1, u32::from(in_region)];
        for [x, y] in points {
            words.extend([0, x.to_bits(), y.to_bits()]);
        }
        for from in 0..count - 1 {
            words.extend([0, from, 0, 0, from + 1, 0, 0]);
        }
        if in_region {
            words.extend([1, 1, count - 1]);
            words.extend(0..count - 1);
        }
        let blob: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let vector =
            |[x, y]: [f32; 2]| object([("x", KiwiValue::Float(x)), ("y", KiwiValue::Float(y))]);
        let data = object([("normalizedSize", vector(normal))]);
        let nc = object([("size", vector(size)), ("vectorData", data)]);
        let budget = RequestMemoryBudget::default();
        let mut retained = budget.try_reserve(0).unwrap();
        let mut found = ImportDiagnostics::default();
        let id = NodeId::new("v");
        let read = of_node(
            &nc,
            &blob,
            None,
            true,
            &id,
            &budget,
            &mut retained,
            &mut found,
        );
        read.unwrap().outline
    }

    #[test]
    fn a_line_without_a_width_is_scaled_along_itself() {
        let points = [[0.0, 0.0], [0.0, 4.0]];
        assert_eq!(
            lines(&points, [0.0, 4.0], [0.0, 2.0], false),
            ["M 0 0 L 0 2"]
        );
    }

    #[test]
    fn an_open_line_in_a_region_stays_open() {
        let mut points = vec![[0.0, 6.0], [5.0, 4.0], [9.0, 0.0]];
        let size = [9.0, 6.0];
        assert_eq!(lines(&points, size, size, true), ["M 0 6 L 5 4 L 9 0"]);
        points.push([0.0, 6.0]);
        assert!(!lines(&points, size, size, false)[0].contains('Z'));
    }

    /// A small file may hold such a vector; its import took minutes.
    #[test]
    fn a_long_line_with_a_style_for_each_vertex_is_read_at_once() {
        const COUNT: u32 = 60_000;
        let mut words = vec![COUNT, COUNT - 1, 0];
        for vertex in 0..COUNT {
            words.extend([vertex + 1, (vertex as f32).to_bits(), 0]);
        }
        // The line starts in the middle, and the rest of it lies on both sides.
        let middle = COUNT / 2;
        for from in (middle..COUNT - 1).chain((0..middle).rev()) {
            words.extend([0, from, 0, 0, from + 1, 0, 0]);
        }
        let blob: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let row = |id: u32| {
            object([
                ("styleID", KiwiValue::Uint(id)),
                ("cornerRadius", KiwiValue::Float(id as f32)),
            ])
        };
        let rows = (1..=COUNT).rev().map(row).collect();
        let data = object([("styleOverrideTable", KiwiValue::Array(rows))]);
        let nc = object([("vectorData", data)]);
        let budget = RequestMemoryBudget::default();
        let mut retained = budget.try_reserve(0).unwrap();
        let mut found = ImportDiagnostics::default();
        let id = NodeId::new("v");
        let start = Instant::now();
        let read = of_node(
            &nc,
            &blob,
            None,
            true,
            &id,
            &budget,
            &mut retained,
            &mut found,
        );
        let read = read.unwrap();
        let (table, ids) = to_wire(&read.styles);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            start.elapsed()
        );
        assert!(read.outline[0].starts_with("M 0 0 L 1 0 L 2 0 "));
        assert_eq!(read.styles.len(), COUNT as usize);
        let radii = read.styles.iter().map(|style| style.radius);
        assert!(radii.eq((1..=COUNT).map(|id| Some(id as f32))));
        assert_eq!(
            table.as_array().map(<[KiwiValue]>::len),
            Some(COUNT as usize)
        );
        assert_eq!(ids.last(), Some(&(COUNT - 1, COUNT)));
    }
}
