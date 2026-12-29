//! Seeded random designs: each exact sample set of a probe equals the one drawn with the whole picture.

use std::fmt::Write;

use tempfile::TempDir;

use crate::engine::{DesignEngine, RenderRequest};
use crate::ir::RenderBackend;
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::MAX_FRAME_METADATA_BYTES;
use crate::raster::hit::{HitGrid, PartCounts, check_against_full_picture};

const WIDTH: u32 = 220;
const HEIGHT: u32 = 160;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, end: u64) -> u64 {
        (self.next() >> 16) % end
    }

    fn between(&mut self, low: i64, high: i64) -> i64 {
        low + self.below((high - low + 1) as u64) as i64
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.below(from.len() as u64) as usize]
    }
}

struct Design {
    rng: Rng,
    text: String,
    nodes: usize,
    /// Whether it has one, or shall have none.
    has_stroked_boolean: bool,
}

impl Design {
    fn new(seed: u64) -> Self {
        let mut design = Self {
            rng: Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1),
            text: String::new(),
            nodes: 0,
            has_stroked_boolean: !seed.is_multiple_of(12),
        };
        for _ in 0..8 {
            design.rng.next();
        }
        let _ = write!(
            design.text,
            "design \"Random\" version=1 {{\nartboard \"Board\" id=\"board\" x=0 y=0 w={WIDTH} h={HEIGHT} clip=true {{\n"
        );
        design.children(0);
        design.text.push_str("}\n}\n");
        design
    }

    fn children(&mut self, depth: usize) {
        for _ in 0..self.rng.between(2, 4) {
            if self.rng.one_in(3) {
                let kind = self
                    .rng
                    .pick(&["alpha", "luminance", "luminance", "vector"]);
                self.node(depth, Some(kind));
            }
            self.node(depth, None);
        }
    }

    fn node(&mut self, depth: usize, mask: Option<&str>) {
        let id = self.nodes;
        self.nodes += 1;
        let rng = &mut self.rng;
        let (x, y) = (rng.between(-20, 110), rng.between(-20, 80));
        let (w, h) = (rng.between(12, 140), rng.between(12, 110));
        let mut attrs = format!("id=\"n{id}\" x={x} y={y} w={w} h={h}");
        if let Some(kind) = mask {
            let _ = write!(attrs, " mask={kind}");
        }
        if rng.one_in(4) {
            let _ = write!(attrs, " rotation={}", rng.between(-60, 60));
        }
        if rng.one_in(5) {
            attrs.push_str(" opacity=0.6");
        }
        let fill = rng.pick(&["#ffffff", "#ff0000", "#00000080", "#ffffff40", "#2060c0"]);
        let shape = rng.below(if depth < 3 { 7 } else { 4 });
        match shape {
            0 | 1 => {
                let _ = writeln!(
                    self.text,
                    "rect \"R\" {attrs} radius={} fill={fill} {{",
                    id % 9
                );
            }
            // One of them takes longer than all else.
            3 if !self.has_stroked_boolean => self.stroked_boolean(&attrs, w, h),
            2 | 3 => {
                let _ = writeln!(self.text, "ellipse \"E\" {attrs} fill={fill} {{");
            }
            _ => {
                let clip = rng.one_in(2);
                let _ = writeln!(
                    self.text,
                    "frame \"F\" {attrs} clip={clip} radius={} {{",
                    id % 7
                );
            }
        }
        self.effects(shape >= 4, if mask.is_some() { 2 } else { 6 });
        if shape >= 4 {
            self.children(depth + 1);
        }
        self.text.push_str("}\n");
    }

    /// More edges than an exact Boolean takes, so that its stroke is drawn from a mask.
    fn stroked_boolean(&mut self, attrs: &str, w: i64, h: i64) {
        self.has_stroked_boolean = true;
        let rng = &mut self.rng;
        let (weight, align) = (
            rng.between(1, 14),
            rng.pick(&["inside", "outside", "center"]),
        );
        let (left, top) = (rng.between(0, w / 2), rng.between(0, h / 2));
        let square = format!("M{left} {top} L{w} {top} L{w} {h} L{left} {h} Z ");
        let path = square.repeat(2100);
        let _ = write!(
            self.text,
            "boolean \"B\" {attrs} op=union {{\nstroke #ffffff weight={weight} align={align}\nvector \"V\" id=\"v{}\" x=0 y=0 w={w} h={h} path=\"{path}\"\n",
            self.nodes
        );
        self.nodes += 1;
    }

    fn effects(&mut self, is_frame: bool, one_in: u64) {
        let rng = &mut self.rng;
        if rng.one_in(one_in) {
            let _ = writeln!(
                self.text,
                "{} x={} y={} blur={} spread={} color=#ffffffc0",
                rng.pick(&["shadow", "inner-shadow"]),
                rng.between(-15, 15),
                rng.between(-8, 8),
                rng.pick(&["0", "3", "6"]),
                rng.between(-3, 5),
            );
        }
        if rng.one_in(one_in * 2) {
            let _ = writeln!(self.text, "backdrop-blur {}", rng.between(1, 8));
        } else if !is_frame && rng.one_in(8) {
            self.text
                .push_str("glass depth=8 refraction=0.7 light=0.5 frost=2\n");
        }
        if rng.one_in(one_in) {
            let _ = writeln!(self.text, "blur {}", rng.between(1, 6));
        }
    }
}

#[test]
fn exact_answers_equal_samples_of_the_whole_picture() {
    let dir = TempDir::new().unwrap();
    let engine = DesignEngine::new(dir.path()).unwrap();
    let mut counts = PartCounts::default();
    let designs: u64 = 36;
    for seed in 0..designs {
        let design = Design::new(seed);
        let name = format!("random{seed}.akdesign");
        std::fs::write(dir.path().join(&name), &design.text).unwrap();
        let request = RenderRequest {
            backend: RenderBackend::Cpu,
            scale: if seed % 3 == 0 { 0.75 } else { 1.0 },
            ..RenderRequest::default()
        };
        let drawn = (engine.draw(&name, Some("board"), &request, None, true)).unwrap();
        let image = &drawn.result.output.image;
        let entry = drawn.entry.unwrap();
        let metadata = RequestMemoryBudget::new(MAX_FRAME_METADATA_BYTES);
        let list = entry.list_with_nodes(&drawn.budget, &metadata).unwrap();
        let mut rng = design.rng;
        let mut pixels = vec![[0, 0], [image.width - 1, image.height - 1]];
        pixels.extend((0..2).map(|_| {
            let [x, y] = [image.width, image.height].map(|side| rng.below(u64::from(side)));
            [x as u32, y as u32]
        }));
        let grid = HitGrid {
            pixel: [0, 0],
            size: [image.width, image.height],
            scale: drawn.result.output.scale_applied,
            rounding: request.rounding,
            look: request.look,
            halo_pad: entry.head().halo_pad,
        };
        check_against_full_picture(&list, grid, &drawn.assets, (&name, &pixels), &mut counts);
    }
    eprintln!("{designs} designs: {counts:?}");
    assert!(counts.exact > 500, "{counts:?}");
    assert!(counts.partly_covered_in_window > 200, "{counts:?}");
    assert!(counts.unproven > 0, "{counts:?}");
}
