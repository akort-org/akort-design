//! Finds float operations whose last bits differ between adapters in shaders that have to give exact bytes.

use std::collections::{BTreeMap, BTreeSet};

use wgpu::naga::front::wgsl;
use wgpu::naga::valid::{Capabilities, FunctionInfo, ModuleInfo, ValidationFlags, Validator};
use wgpu::naga::{
    BinaryOperator, Block, Expression, Function, Handle, MathFunction, Module, ScalarKind,
    Statement, TypeInner,
};

use super::*;

/// Functions that may keep such an operation for good, and why it cannot change a stored byte.
const ALLOWED: [(&str, &str); 3] = [
    (
        "from_bytes",
        "byte / 255 is stored as the same byte even when it is 1 ulp off",
    ),
    (
        "coverage",
        "byte / 255 is stored as the same byte even when it is 1 ulp off",
    ),
    (
        "target_to_clip",
        "its error stays below 1/512 texel up to 8,192 texels",
    ),
];

/// Offending functions and the lane of the exact colour work that cleans each of them.
type Debts = &'static [(&'static str, &'static str)];

const PAINT: Debts = &[
    ("paint_point", "2b"),
    ("sample_stops", "5c"),
    ("angular_param", "5c"),
    ("eval_paint", "5c"),
    ("sample_image", "5d"),
    ("apply_image_filters", "5d"),
    ("quantize_unorm8", "5d"),
];
const BLEND: Debts = &[
    ("color_burn", "3d"),
    ("color_dodge", "3d"),
    ("soft_light", "3d"),
    ("lum", "3d"),
    ("clip_color", "3d"),
    ("set_sat", "3d"),
];
const LERP: Debts = &[("lerp_premul", "4b")];

/// Entry points that may keep such operations for now; a clean function must leave the list.
const TO_CLEAN: [(&str, &str, &[Debts]); 15] = [
    ("paint.wgsl", "fs_paint_src_over", &[PAINT]),
    ("paint.wgsl", "fs_paint_mask_src_over", &[PAINT]),
    ("paint.wgsl", "fs_paint_high_winding", &[PAINT]),
    ("blend.wgsl", "fs_paint_blend_msaa", &[PAINT, BLEND]),
    ("blend.wgsl", "fs_paint_blend_high_winding", &[PAINT, BLEND]),
    ("blend.wgsl", "fs_composite_blend_1x", &[BLEND]),
    ("composite.wgsl", "fs_bg_blur_lerp_msaa", &[LERP]),
    ("composite.wgsl", "fs_normal_bg_blur_lerp", &[LERP]),
    ("composite.wgsl", "fs_passthrough_lerp", &[LERP]),
    (
        "composite.wgsl",
        "fs_shadow_tint_knockout",
        &[&[("fs_shadow_tint_knockout", "8a, 8b")]],
    ),
    (
        "blur.wgsl",
        "fs_blur_rgba",
        &[&[("fs_blur_rgba", "8a, 8b")]],
    ),
    (
        "blur.wgsl",
        "fs_blur_alpha",
        &[&[("fs_blur_alpha", "8a, 8b")]],
    ),
    (
        "blur.wgsl",
        "fs_passthrough_delta_v",
        &[&[("fs_passthrough_delta_v", "8a, 8b")]],
    ),
    (
        "blur.wgsl",
        "fs_downsample_blur_2x",
        &[&[("fs_downsample_blur_2x", "8b")]],
    ),
    (
        "blur.wgsl",
        "fs_upsample_linear",
        &[&[("fs_upsample_linear", "8b")]],
    ),
];

/// Operation names per offending function of an entry point.
type Offences = BTreeMap<String, BTreeSet<String>>;

struct Shader {
    module: Module,
    info: ModuleInfo,
}

impl Shader {
    fn parse(source: &str) -> Self {
        let module =
            wgsl::parse_str(source).unwrap_or_else(|e| panic!("{}", e.emit_to_string(source)));
        let info = Validator::new(ValidationFlags::all(), Capabilities::all())
            .validate(&module)
            .unwrap_or_else(|error| panic!("{}", error.emit_to_string(source)));
        Self { module, info }
    }

    /// Offences per entry point, those of `ALLOWED` functions included.
    fn offences(&self) -> BTreeMap<String, Offences> {
        let entries = self.module.entry_points.iter().enumerate();
        entries
            .map(|(index, entry)| {
                let mut found = Offences::new();
                let mut note = |name: &str, function: &Function, info: &FunctionInfo| {
                    let operations = self.unportable(function, info);
                    if !operations.is_empty() {
                        found.insert(name.to_owned(), operations);
                    }
                };
                note(
                    &entry.name,
                    &entry.function,
                    self.info.get_entry_point(index),
                );
                for handle in self.reached_from(&entry.function) {
                    let function = &self.module.functions[handle];
                    let name = function.name.as_deref().unwrap_or("?");
                    note(name, function, &self.info[handle]);
                }
                (entry.name.clone(), found)
            })
            .collect()
    }

    fn reached_from(&self, entry: &Function) -> Vec<Handle<Function>> {
        let mut reached = Vec::new();
        collect_calls(&entry.body, &mut reached);
        let mut next = 0;
        while let Some(&handle) = reached.get(next) {
            collect_calls(&self.module.functions[handle].body, &mut reached);
            next += 1;
        }
        reached
    }

    fn unportable(&self, function: &Function, info: &FunctionInfo) -> BTreeSet<String> {
        let type_of = |handle: Handle<Expression>| info[handle].ty.inner_with(&self.module.types);
        let is_float = |handle| type_of(handle).scalar_kind() == Some(ScalarKind::Float);
        let is_matrix = |handle| matches!(type_of(handle), TypeInner::Matrix { .. });
        let expressions = function.expressions.iter();
        expressions
            .filter_map(|(handle, expression)| match *expression {
                Expression::Binary { op, left, right } => {
                    let rounds_freely = match op {
                        BinaryOperator::Divide | BinaryOperator::Modulo => is_float(left),
                        BinaryOperator::Multiply => is_matrix(left) || is_matrix(right),
                        _ => false,
                    };
                    rounds_freely.then(|| format!("{op:?}"))
                }
                Expression::Math { fun, arg, .. } => {
                    let on_floats = is_float(arg) || is_float(handle);
                    (on_floats && !is_portable(fun)).then(|| format!("{fun:?}"))
                }
                Expression::ImageSample { .. } => Some("ImageSample".to_owned()),
                Expression::Derivative { .. } => Some("Derivative".to_owned()),
                _ => None,
            })
            .collect()
    }
}

/// Float functions whose result WGSL fixes to the bit; any other is an offence.
fn is_portable(fun: MathFunction) -> bool {
    matches!(
        fun,
        MathFunction::Abs
            | MathFunction::Min
            | MathFunction::Max
            | MathFunction::Clamp
            | MathFunction::Saturate
            | MathFunction::Ceil
            | MathFunction::Floor
            | MathFunction::Round
            | MathFunction::Trunc
            | MathFunction::Sign
            | MathFunction::Step
    )
}

/// Adds the functions `block` calls that are not in `calls` yet.
fn collect_calls(block: &Block, calls: &mut Vec<Handle<Function>>) {
    for statement in block {
        match statement {
            Statement::Call { function, .. } if !calls.contains(function) => calls.push(*function),
            Statement::Block(block) => collect_calls(block, calls),
            Statement::If { accept, reject, .. } => {
                collect_calls(accept, calls);
                collect_calls(reject, calls);
            }
            Statement::Switch { cases, .. } => {
                for case in cases {
                    collect_calls(&case.body, calls);
                }
            }
            Statement::Loop {
                body, continuing, ..
            } => {
                collect_calls(body, calls);
                collect_calls(continuing, calls);
            }
            _ => {}
        }
    }
}

fn is_allowed(function: &str) -> bool {
    ALLOWED.iter().any(|(name, _)| *name == function)
}

/// Offences outside of `ALLOWED`, without the entry points that have none.
fn rejected(source: &str) -> BTreeMap<String, Offences> {
    let mut entries = Shader::parse(source).offences();
    for offences in entries.values_mut() {
        offences.retain(|function, _| !is_allowed(function));
    }
    entries.retain(|_, offences| !offences.is_empty());
    entries
}

#[test]
fn only_listed_entry_points_use_adapter_dependent_operations() {
    let mut found = BTreeMap::new();
    for (module, source) in MODULES {
        for (entry, offences) in rejected(source) {
            found.insert((module.to_owned(), entry), offences);
        }
    }
    let mut problems = Vec::new();
    for (module, entry, debts) in TO_CLEAN {
        let key = (module.to_owned(), entry.to_owned());
        let mut offences = found.remove(&key).unwrap_or_default();
        for (function, lane) in debts.iter().copied().flatten() {
            if offences.remove(*function).is_none() {
                problems.push(format!(
                    "{module} {entry}: `{function}` is clean, take it off the list ({lane})"
                ));
            }
        }
        if !offences.is_empty() {
            found.insert(key, offences);
        }
    }
    for ((module, entry), offences) in found {
        problems.push(format!("{module} {entry}: {offences:?}"));
    }
    assert!(problems.is_empty(), "{problems:#?}");
}

#[test]
fn every_permanent_exception_is_still_needed() {
    let used: BTreeSet<String> = MODULES
        .iter()
        .flat_map(|(_, source)| Shader::parse(source).offences().into_values())
        .flat_map(Offences::into_keys)
        .collect();
    for (name, reason) in ALLOWED {
        assert!(used.contains(name), "`{name}` needs no exception: {reason}");
    }
}

/// A fragment entry that reaches `expression` through two calls, next to a function nobody calls.
fn shader_with(expression: &str) -> String {
    format!(
        "@group(0) @binding(0) var<uniform> f: vec4<f32>;
        @group(0) @binding(1) var<uniform> n: vec4<u32>;
        @group(0) @binding(2) var<uniform> m: mat4x4<f32>;
        @group(0) @binding(3) var image: texture_2d<f32>;
        @group(0) @binding(4) var filtering: sampler;
        fn unused() -> f32 {{ return sqrt(f.x) / f.y; }}
        fn inner() {{ let probe = {expression}; }}
        fn outer() {{ for (var i = 0; i < 2; i++) {{ if i == 1 {{ inner(); }} }} }}
        @fragment
        fn fs_probe() -> @location(0) vec4<f32> {{ outer(); return f; }}"
    )
}

#[test]
fn the_guard_tells_float_operations_from_integer_ones() {
    for (expression, operation) in [
        ("f.x / f.y", "Divide"),
        ("f / 255.0", "Divide"),
        ("vec4<f32>(n) / 255.0", "Divide"),
        ("f % f", "Modulo"),
        ("m * f", "Multiply"),
        ("dot(f, f)", "Dot"),
        ("length(f.xy)", "Length"),
        ("distance(f.xy, f.zw)", "Distance"),
        ("normalize(f)", "Normalize"),
        ("sqrt(f)", "Sqrt"),
        ("inverseSqrt(f)", "InverseSqrt"),
        ("exp2(f.x)", "Exp2"),
        ("pow(f.x, f.y)", "Pow"),
        ("sin(f)", "Sin"),
        ("atan2(f.x, f.y)", "Atan2"),
        ("mix(f, f, 0.3)", "Mix"),
        ("smoothstep(f, f, f)", "SmoothStep"),
        ("fma(f, f, f)", "Fma"),
        ("unpack4x8unorm(n.x)", "Unpack4x8unorm"),
        ("dpdx(f.x)", "Derivative"),
        (
            "textureSampleLevel(image, filtering, f.xy, 0.0)",
            "ImageSample",
        ),
    ] {
        let found = rejected(&shader_with(expression));
        let expected =
            Offences::from([("inner".to_owned(), BTreeSet::from([operation.to_owned()]))]);
        assert_eq!(found.get("fs_probe"), Some(&expected), "{expression}");
    }
    for expression in [
        "n / 255u",
        "vec4<i32>(n) % 7",
        "dot(n, n)",
        "f * f - f",
        "min(floor(abs(f)), vec4<f32>(1.0))",
        "f32(n.x / 2u) * 0.5",
        "firstLeadingBit(n.x)",
        "textureLoad(image, vec2<i32>(n.xy), 0)",
        "1.0 / 255.0",
    ] {
        let found = rejected(&shader_with(expression));
        assert!(found.is_empty(), "{expression}: {found:?}");
    }
}

#[test]
fn the_guard_catches_a_division_put_into_the_final_pass() {
    assert!(rejected(RESOLVE_WGSL).is_empty());
    let broken = RESOLVE_WGSL.replace(
        "vec4<f32>(bytes) * BYTE_TO_UNIT",
        "vec4<f32>(bytes) / 255.0",
    );
    assert_ne!(broken, RESOLVE_WGSL);
    let offence = Offences::from([(
        "blend_passes".to_owned(),
        BTreeSet::from(["Divide".to_owned()]),
    )]);
    let expected = ["fs_final_1x", "fs_final_2x"].map(|entry| (entry.to_owned(), offence.clone()));
    assert_eq!(rejected(&broken), BTreeMap::from(expected));
}
