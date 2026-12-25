//! Finds float operations whose last bits differ between adapters in shaders that have to give exact bytes.

use std::collections::{BTreeMap, BTreeSet};

use wgpu::naga::front::wgsl;
use wgpu::naga::valid::{Capabilities, FunctionInfo, ModuleInfo, ValidationFlags, Validator};
use wgpu::naga::{
    BinaryOperator, Block, Expression, Function, Handle, MathFunction, Module, ScalarKind,
    Statement, TypeInner,
};

use super::*;

mod products;

use products::Products;

const LOADED_BYTE: &str =
    "a loaded byte times 255 lies far from the halves between two whole numbers";

/// Functions that may keep such an operation for good, and why it cannot change a stored byte.
const ALLOWED: [(&str, &str); 6] = [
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
    ("to_bytes", LOADED_BYTE),
    ("sample_bytes", LOADED_BYTE),
    ("round_half_away", LOADED_BYTE),
];

/// Offending functions and the lane of the exact colour work that cleans each of them.
type Debts = &'static [(&'static str, &'static str)];

const GRADIENT: Debts = &[("angular_param", "5c")];

/// Entry points that may keep such operations for now; a clean function must leave the list.
const TO_CLEAN: [(&str, &str, &[Debts]); 3] = [
    ("blend.wgsl", "fs_paint_blend_msaa", &[GRADIENT]),
    ("blend.wgsl", "fs_paint_blend_high_winding", &[GRADIENT]),
    (
        "blur.wgsl",
        "fs_upsample_linear",
        &[&[("fs_upsample_linear", "8b")]],
    ),
];

/// Operation names per offending function of an entry point.
type Offences = BTreeMap<String, BTreeSet<String>>;

/// The name of a product that enters a sum without `unfused`.
const BARE_PRODUCT: &str = "bare product in a sum";
/// The names of chains that a driver may take in another order.
const BARE_SUM: &str = "bare sum in a sum";
const PRODUCTS: &str = "bare product in a product";
const MULTIPLIED_OUT: &str = "bare sum in a product";

struct Shader {
    module: Module,
    info: ModuleInfo,
    products: Products,
}

impl Shader {
    fn parse(source: &str) -> Self {
        let module =
            wgsl::parse_str(source).unwrap_or_else(|e| panic!("{}", e.emit_to_string(source)));
        let info = Validator::new(ValidationFlags::all(), Capabilities::all())
            .validate(&module)
            .unwrap_or_else(|error| panic!("{}", error.emit_to_string(source)));
        let products = Products::of(&module, &info);
        Self {
            module,
            info,
            products,
        }
    }

    /// Offences per entry point, those of `ALLOWED` functions included.
    fn offences(&self) -> BTreeMap<String, Offences> {
        let entries = self.module.entry_points.iter().enumerate();
        entries
            .map(|(index, entry)| {
                let mut found = Offences::new();
                let mut note = |name: &str,
                                function: &Function,
                                info: &FunctionInfo,
                                handle: Option<Handle<Function>>| {
                    let mut operations = self.unportable(function, info);
                    let chains = self.products.chains(&self.module, info, function, handle);
                    operations.extend(chains.into_iter().map(str::to_owned));
                    if !operations.is_empty() {
                        found.insert(name.to_owned(), operations);
                    }
                };
                note(
                    &entry.name,
                    &entry.function,
                    self.info.get_entry_point(index),
                    None,
                );
                for handle in self.reached_from(&entry.function) {
                    let function = &self.module.functions[handle];
                    let name = function.name.as_deref().unwrap_or("?");
                    note(name, function, &self.info[handle], Some(handle));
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
        let is_float = |at| scalar_kind(&self.module, info, at) == Some(ScalarKind::Float);
        let is_matrix = |at| is_matrix(&self.module, info, at);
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

fn scalar_kind(
    module: &Module,
    info: &FunctionInfo,
    handle: Handle<Expression>,
) -> Option<ScalarKind> {
    info[handle].ty.inner_with(&module.types).scalar_kind()
}

fn is_matrix(module: &Module, info: &FunctionInfo, handle: Handle<Expression>) -> bool {
    let inner = info[handle].ty.inner_with(&module.types);
    matches!(inner, TypeInner::Matrix { .. })
}

/// Shows every statement of `block` to `see`, nested ones included.
fn visit<'a>(block: &'a Block, see: &mut impl FnMut(&'a Statement)) {
    for statement in block {
        see(statement);
        match statement {
            Statement::Block(block) => visit(block, see),
            Statement::If { accept, reject, .. } => {
                visit(accept, see);
                visit(reject, see);
            }
            Statement::Switch { cases, .. } => {
                for case in cases {
                    visit(&case.body, see);
                }
            }
            Statement::Loop {
                body, continuing, ..
            } => {
                visit(body, see);
                visit(continuing, see);
            }
            _ => {}
        }
    }
}

/// Adds the functions `block` calls that are not in `calls` yet.
fn collect_calls(block: &Block, calls: &mut Vec<Handle<Function>>) {
    visit(block, &mut |statement| match statement {
        Statement::Call { function, .. } if !calls.contains(function) => calls.push(*function),
        _ => {}
    });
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
        ("f * f - f", BARE_PRODUCT),
        ("f.x - abs(-(f.y * f.z))", BARE_PRODUCT),
        ("2.0 * (f.x * f.y) + f.z", BARE_PRODUCT),
        ("vec2<f32>(f.x * f.y, 0.0).x + f.z", BARE_PRODUCT),
        ("f.x + f.y - f.z", BARE_SUM),
        ("vec2<f32>(n.xy) - f.xy + 0.5", BARE_SUM),
        ("f.x * f.y * f.z", PRODUCTS),
        ("f * 0.3 * 0.8", PRODUCTS),
        ("(f.x - 20.0) * 0.3", MULTIPLIED_OUT),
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
        "min(f * f, vec4<f32>(1e30)) - f",
        "0.25 * f - f * 2.0",
        "n * n + n",
        "min(f + f, vec4<f32>(1e30)) + f",
        "min(f - 20.0, vec4<f32>(1e30)) * 0.3",
        "(f + f) * 4.0",
        "floor(f) + 0.5 - f32(n.x)",
        "(vec4<f32>(n) + 0.25) * 3.0 * round(f)",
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
fn the_guard_follows_products_through_calls_and_variables() {
    let offends = |sum: &str| {
        let source = format!(
            "@group(0) @binding(0) var<uniform> f: vec4<f32>;
            fn product() -> f32 {{ return f.x * f.y; }}
            fn held() -> f32 {{ return min(f.x * f.y, 1e30); }}
            fn plus(value: f32) -> f32 {{ return value + f.z; }}
            fn total() -> f32 {{ return f.x + f.y; }}
            fn power() -> f32 {{ var v = 1.0; for (var i = 0; i < 3; i++) {{ v = v * f.x; }} return v; }}
            fn stored() -> f32 {{ var v = f.xy; v.x = f.x * f.y; return v.x; }}
            fn summed() -> f32 {{ var v = f.z; v += f.x * f.y; return v; }}
            @fragment
            fn fs_probe() -> @location(0) vec4<f32> {{ return vec4<f32>({sum}); }}"
        );
        !rejected(&source).is_empty()
    };
    for sum in [
        "product() + f.z",
        "plus(f.x * f.y)",
        "stored() + f.z",
        "summed()",
        "product() * f.z",
        "total() * f.z",
        "total() + f.z",
        "power()",
    ] {
        assert!(offends(sum), "{sum}");
    }
    for sum in ["held() + f.z", "plus(held())", "held() * f.z", "plus(f.x)"] {
        assert!(!offends(sum), "{sum}");
    }
}

/// F299: an operation of a blend mode that a driver could fuse or reorder is found when it loses its `unfused`.
#[test]
fn the_guard_catches_a_blend_formula_without_unfused() {
    for (held, bare, offence) in [
        ("unfused3(blend_term(", "(blend_term(", BARE_SUM),
        (
            "unfused3(s.rgb * unfused1(1.0 - d.a))",
            "s.rgb * unfused1(1.0 - d.a)",
            BARE_PRODUCT,
        ),
        ("let sd = unfused3(s * da)", "let sd = s * da", BARE_PRODUCT),
        ("unfused1(parts.r + parts.g)", "parts.r + parts.g", BARE_SUM),
        (
            "let room = unfused1(sa - s)",
            "let room = sa - s",
            MULTIPLIED_OUT,
        ),
    ] {
        let broken = BLEND_WGSL.replace(held, bare);
        assert_ne!(broken, BLEND_WGSL);
        let entry = &rejected(&broken)["fs_composite_blend_1x"];
        let is_found = entry.values().flatten().any(|name| name == offence);
        assert!(is_found, "{bare:?}: {entry:?}");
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
