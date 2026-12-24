//! No size, position, radius, spread or scale makes the tent refuse a rect that the recorder gave it.

use tiny_skia::Transform;

use super::closed_form::{ClosedForm, ShadowShape, ShadowSide, closed_form_rect};
use super::*;
use crate::ir::{ColorRgba, CornerRadii};
use crate::raster::effects::{CanvasScale, RoundRectCaster, tent_shadow};
use crate::raster::exact::tent::TentKind;

const ROUNDS: u32 = 400_000;
const SIDES: [ShadowSide; 2] = [ShadowSide::Drop, ShadowSide::Inner];
const SCALES: [f32; 7] = [1.0, 2.0, 4.0, 0.5, 1.37, 0.333, 7.3];

/// xorshift64*
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32
    }

    fn below(&mut self, count: usize) -> usize {
        self.next() as usize % count
    }

    fn within(&mut self, low: f32, high: f32) -> f32 {
        low + (high - low) * (self.next() as f32 / u32::MAX as f32)
    }
}

/// A shadow in a scene, the scale of the canvas, and where the crop starts.
#[derive(Debug, Clone, Copy)]
struct Case {
    size: [f32; 2],
    at: [f32; 2],
    node_scale: f32,
    radii: CornerRadii,
    shadow: ShadowShape,
    scale: f32,
    crop: [f32; 2],
}

impl Case {
    fn random(random: &mut Random) -> Self {
        let longest = [2.0, 60.0, 1500.0, 90_000.0][random.below(4)];
        let w = random.within(0.01, longest);
        let h = match random.below(3) {
            0 => w,
            _ => random.within(0.01, longest),
        };
        let half = w.min(h) / 2.0;
        // The slack of rounding is smallest where the middle of the shape lies on the canvas corner.
        let reach = [0.0, 2.0, 1440.0, 1e6][random.below(4)];
        let at = [w, h].map(|side| random.within(-reach, reach) - side / 2.0);
        let full = [half, 999.0, random.within(0.0, half)][random.below(3)];
        let jitter = [0.0, 1e-5, 9e-4][random.below(3)];
        let mut radius = || full + random.within(0.0, jitter);
        let radii = CornerRadii {
            top_left: radius(),
            top_right: radius(),
            bottom_right: radius(),
            bottom_left: radius(),
        };
        let side = SIDES[random.below(2)];
        let used_up = half * random.within(0.0, 1.1);
        let spread = [0.0, used_up, -used_up][random.below(3)];
        Self {
            size: [w, h],
            at,
            node_scale: [1.0, -1.0, 0.7][random.below(3)],
            radii,
            shadow: ShadowShape {
                side,
                radius: random.within(0.01, 200.0),
                spread,
                blend_mode: BlendMode::Normal,
            },
            scale: SCALES[random.below(SCALES.len())],
            crop: [random.within(-3.0, 3.0), 0.0],
        }
    }

    fn transform(&self) -> Transform2D {
        Transform2D {
            m00: self.node_scale,
            m02: self.at[0],
            m11: self.node_scale.abs(),
            m12: self.at[1],
            ..Transform2D::identity()
        }
    }

    fn form(&self) -> Option<ClosedForm> {
        let node = NodeRecord {
            kind: NodeKind::Rectangle,
            corner_radii: self.radii,
            fills: vec![Paint {
                visible: true,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                kind: PaintKind::Solid {
                    color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
                    token_ref: None,
                },
            }],
            ..NodeRecord::default()
        };
        closed_form_rect(
            &node,
            self.size,
            self.transform(),
            Content::NoneShown,
            self.shadow,
        )
    }

    fn refusal(&self, form: ClosedForm) -> Option<&'static str> {
        let kind = match self.shadow.side {
            ShadowSide::Drop => TentKind::Drop,
            ShadowSide::Inner => TentKind::Inner,
        };
        let caster = RoundRectCaster {
            rect: form.rect,
            radius: form.radius,
            transform: self.transform(),
            is_circle: form.is_circle,
        };
        let [x, y] = self.crop;
        let viewport = Transform::from_scale(self.scale, self.scale).pre_translate(-x, -y);
        let scale = CanvasScale {
            viewport,
            shift: [viewport.tx, viewport.ty].map(f64::from),
            eff_scale: self.scale,
        };
        let blur = self.shadow.radius;
        tent_shadow(kind, caster, scale, [0.0, 4.0], blur).err()
    }
}

/// `[width, height, x, y]` of a rect with a drop or an inner shadow.
fn case([w, h, x, y]: [f32; 4], radii: CornerRadii, side: ShadowSide, spread: f32) -> Case {
    Case {
        size: [w, h],
        at: [x, y],
        node_scale: 1.0,
        radii,
        shadow: ShadowShape {
            side,
            radius: 4.0,
            spread,
            blend_mode: BlendMode::Normal,
        },
        scale: 2.0,
        crop: [0.0; 2],
    }
}

#[test]
fn one_radius_a_little_larger_than_the_rest_keeps_the_closed_form() {
    let radii = CornerRadii {
        top_left: 14.0008,
        ..CornerRadii::uniform(14.0)
    };
    let pill = case([120.0, 28.0, 20.0, 20.0], radii, ShadowSide::Drop, 0.0);
    let form = pill.form().unwrap();
    assert!((13.999..=14.0).contains(&form.radius), "{form:?}");
    assert_eq!(pill.refusal(form), None);
}

#[test]
fn a_circle_rounded_apart_from_its_radius_keeps_the_closed_form() {
    let bounds = [1006.56, 1006.56, -501.93753, -503.01672];
    let radii = CornerRadii::uniform(503.28);
    let circle = case(bounds, radii, ShadowSide::Inner, 483.35);
    assert_eq!(circle.refusal(circle.form().unwrap()), None);
}

#[test]
fn every_recorded_closed_form_is_accepted() {
    let mut random = Random(0x5EED_1006);
    let mut drawn = 0;
    for _ in 0..ROUNDS {
        let case = Case::random(&mut random);
        let Some(form) = case.form() else {
            continue;
        };
        drawn += 1;
        assert_eq!(case.refusal(form), None, "{case:?}, {form:?}");
    }
    assert!(drawn > ROUNDS / 2, "{drawn}");
}
