//! Finds float operations that a driver may put into another order or round once instead of twice.
//!
//! WGSL lets a compiler fuse `a * b + c`, and take the operands of a chain of products or sums in any order.
//! NVIDIA's multiplies `(a + b) * c` out as well. `unfused`, which is `min` with a bound that is never
//! reached, ends such a chain.

use std::collections::BTreeSet;

use wgpu::naga::valid::{FunctionInfo, ModuleInfo};
use wgpu::naga::{
    Arena, BinaryOperator, Expression, Function, Handle, Literal, LocalVariable, MathFunction,
    Module, ScalarKind, Statement, UnaryOperator,
};

use super::{is_matrix, scalar_kind, visit};

/// What a driver can see that a value is, also through a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Product,
    Sum,
    /// Not known to lie on a grid, such as whole numbers, on which sums and products are exact in any order.
    Rounded,
}

const KINDS: [Kind; 3] = [Kind::Product, Kind::Sum, Kind::Rounded];

/// An operand of a sum or a product that belongs to a chain, and the name of the offence.
const CHAINS: [(Operation, Kind, &str); 4] = [
    (Operation::Sum, Kind::Product, super::BARE_PRODUCT),
    (Operation::Sum, Kind::Sum, super::BARE_SUM),
    (Operation::Product, Kind::Product, super::PRODUCTS),
    (Operation::Product, Kind::Sum, super::MULTIPLIED_OUT),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Sum,
    Product,
}

/// Where the kinds hide behind a name, so that inlining may bring them into a chain.
#[derive(Default, PartialEq, Clone)]
pub(super) struct Products {
    returned_by: BTreeSet<(usize, Kind)>,
    /// Function and argument.
    passed_to: BTreeSet<(usize, u32, Kind)>,
}

impl Products {
    pub(super) fn of(module: &Module, info: &ModuleInfo) -> Self {
        let mut found = Self::default();
        loop {
            let mut next = found.clone();
            for (index, entry) in module.entry_points.iter().enumerate() {
                let scope = Scope::new(
                    module,
                    info.get_entry_point(index),
                    &entry.function,
                    None,
                    &found,
                );
                scope.note_calls(&mut next);
            }
            for (handle, function) in module.functions.iter() {
                let scope = Scope::new(module, &info[handle], function, Some(handle), &found);
                scope.note_calls(&mut next);
            }
            if next == found {
                return found;
            }
            found = next;
        }
    }

    /// The names of the chains in a function.
    pub(super) fn chains(
        &self,
        module: &Module,
        info: &FunctionInfo,
        function: &Function,
        handle: Option<Handle<Function>>,
    ) -> BTreeSet<&'static str> {
        let scope = Scope::new(module, info, function, handle, self);
        let mut found = BTreeSet::new();
        for (_, expression) in function.expressions.iter() {
            let Some((operation, [left, right])) = scope.operation(expression) else {
                continue;
            };
            let is_rounded = [left, right]
                .iter()
                .any(|side| scope.is(*side, Kind::Rounded));
            for (of, kind, name) in CHAINS {
                let is_in_chain = scope.is(left, kind) || scope.is(right, kind);
                if of == operation && is_in_chain && (is_rounded || name == super::BARE_PRODUCT) {
                    found.insert(name);
                }
            }
        }
        found
    }
}

struct Scope<'a> {
    module: &'a Module,
    info: &'a FunctionInfo,
    function: &'a Function,
    handle: Option<Handle<Function>>,
    known: &'a Products,
    locals: BTreeSet<(Handle<LocalVariable>, Kind)>,
}

impl<'a> Scope<'a> {
    fn new(
        module: &'a Module,
        info: &'a FunctionInfo,
        function: &'a Function,
        handle: Option<Handle<Function>>,
        known: &'a Products,
    ) -> Self {
        let mut scope = Self {
            module,
            info,
            function,
            handle,
            known,
            locals: BTreeSet::new(),
        };
        loop {
            let mut locals = scope.locals.clone();
            for (local, variable) in function.local_variables.iter() {
                if let Some(init) = variable.init {
                    locals.extend(scope.kinds(init).map(|kind| (local, kind)));
                }
            }
            visit(&function.body, &mut |statement| {
                if let Statement::Store { pointer, value } = *statement
                    && let Some(local) = scope.local_behind(pointer)
                {
                    locals.extend(scope.kinds(value).map(|kind| (local, kind)));
                }
            });
            if locals == scope.locals {
                return scope;
            }
            scope.locals = locals;
        }
    }

    fn note_calls(&self, found: &mut Products) {
        visit(&self.function.body, &mut |statement| match statement {
            Statement::Call {
                function,
                arguments,
                ..
            } => {
                for (at, value) in (0..).zip(arguments) {
                    let kinds = self.kinds(*value);
                    let passed = kinds.map(|kind| (function.index(), at, kind));
                    found.passed_to.extend(passed);
                }
            }
            Statement::Return { value: Some(value) } => {
                if let Some(handle) = self.handle {
                    let kinds = self.kinds(*value);
                    found
                        .returned_by
                        .extend(kinds.map(|kind| (handle.index(), kind)));
                }
            }
            _ => {}
        });
    }

    fn kinds(&self, handle: Handle<Expression>) -> impl Iterator<Item = Kind> {
        KINDS.into_iter().filter(move |kind| self.is(handle, *kind))
    }

    fn is_float(&self, handle: Handle<Expression>) -> bool {
        scalar_kind(self.module, self.info, handle) == Some(ScalarKind::Float)
    }

    fn local_behind(&self, mut pointer: Handle<Expression>) -> Option<Handle<LocalVariable>> {
        loop {
            match self.function.expressions[pointer] {
                Expression::LocalVariable(local) => return Some(local),
                Expression::Access { base, .. } | Expression::AccessIndex { base, .. } => {
                    pointer = base;
                }
                _ => return None,
            }
        }
    }

    /// A float sum or product and its operands; a product with a power of two is none, because it is exact.
    fn operation(&self, expression: &Expression) -> Option<(Operation, [Handle<Expression>; 2])> {
        let Expression::Binary { op, left, right } = *expression else {
            return None;
        };
        let sides = [left, right];
        if !self.is_float(left) {
            return None;
        }
        match op {
            BinaryOperator::Add | BinaryOperator::Subtract => Some((Operation::Sum, sides)),
            BinaryOperator::Multiply => {
                let is_plain = !sides.iter().any(|side| {
                    is_matrix(self.module, self.info, *side)
                        || is_power_of_two(self.module, &self.function.expressions, *side)
                });
                is_plain.then_some((Operation::Product, sides))
            }
            _ => None,
        }
    }

    /// Whether a driver can see through `handle` to a value of this kind.
    fn is(&self, handle: Handle<Expression>, kind: Kind) -> bool {
        let expressions = &self.function.expressions;
        let expression = &expressions[handle];
        if let Some((operation, _)) = self.operation(expression) {
            match kind {
                Kind::Product if operation == Operation::Product => return true,
                Kind::Sum if operation == Operation::Sum => return true,
                Kind::Product | Kind::Sum => return false,
                Kind::Rounded => {}
            }
        }
        match expression {
            Expression::Binary { left, right, .. } => self.is(*left, kind) || self.is(*right, kind),
            Expression::Unary {
                op: UnaryOperator::Negate,
                expr: inner,
            }
            | Expression::Math {
                fun: MathFunction::Abs,
                arg: inner,
                ..
            }
            | Expression::Access { base: inner, .. }
            | Expression::AccessIndex { base: inner, .. }
            | Expression::Splat { value: inner, .. }
            | Expression::Swizzle { vector: inner, .. } => self.is(*inner, kind),
            Expression::Select { accept, reject, .. } => {
                self.is(*accept, kind) || self.is(*reject, kind)
            }
            Expression::Compose { components, .. } => {
                components.iter().any(|part| self.is(*part, kind))
            }
            Expression::Load { pointer } => match self.local_behind(*pointer) {
                Some(local) => self.locals.contains(&(local, kind)),
                None => kind == Kind::Rounded,
            },
            Expression::CallResult(function) => {
                self.known.returned_by.contains(&(function.index(), kind))
            }
            Expression::FunctionArgument(at) => match self.handle {
                Some(handle) => self.known.passed_to.contains(&(handle.index(), *at, kind)),
                None => kind == Kind::Rounded,
            },
            _ => kind == Kind::Rounded && self.is_rounded(expression),
        }
    }

    /// [`Kind::Rounded`] for what hides the other kinds.
    fn is_rounded(&self, expression: &Expression) -> bool {
        match expression {
            Expression::Literal(literal) => !is_on_grid(literal),
            Expression::Constant(constant) => {
                let init = self.module.constants[*constant].init;
                has_rounded_literal(self.module, init)
            }
            Expression::ZeroValue(_) => false,
            Expression::Math {
                fun:
                    MathFunction::Floor
                    | MathFunction::Ceil
                    | MathFunction::Round
                    | MathFunction::Trunc
                    | MathFunction::Sign,
                ..
            } => false,
            Expression::Math {
                fun: MathFunction::Min | MathFunction::Max | MathFunction::Clamp,
                arg,
                arg1,
                arg2,
                ..
            } => {
                let sides = [Some(*arg), *arg1, *arg2];
                sides
                    .into_iter()
                    .flatten()
                    .any(|side| self.is(side, Kind::Rounded))
            }
            // Whole numbers.
            Expression::As { expr, .. } => self.is_float(*expr) && self.is(*expr, Kind::Rounded),
            _ => true,
        }
    }
}

/// Whether a number is a multiple of 1/65,536 that leaves room for its products.
fn is_on_grid(literal: &Literal) -> bool {
    match literal {
        Literal::F32(value) => (value * 65_536.0).fract() == 0.0 && value.abs() <= 4096.0,
        _ => true,
    }
}

fn has_rounded_literal(module: &Module, handle: Handle<Expression>) -> bool {
    match &module.global_expressions[handle] {
        Expression::Literal(literal) => !is_on_grid(literal),
        Expression::Constant(constant) => {
            has_rounded_literal(module, module.constants[*constant].init)
        }
        Expression::Splat { value, .. } => has_rounded_literal(module, *value),
        Expression::Compose { components, .. } => components
            .iter()
            .any(|part| has_rounded_literal(module, *part)),
        Expression::ZeroValue(_) => false,
        _ => true,
    }
}

fn is_power_of_two(
    module: &Module,
    expressions: &Arena<Expression>,
    handle: Handle<Expression>,
) -> bool {
    match &expressions[handle] {
        Expression::Literal(Literal::F32(value)) => {
            value.is_normal() && value.to_bits().trailing_zeros() >= 23
        }
        Expression::Constant(constant) => {
            let init = module.constants[*constant].init;
            is_power_of_two(module, &module.global_expressions, init)
        }
        Expression::Splat { value, .. } => is_power_of_two(module, expressions, *value),
        Expression::Compose { components, .. } => components
            .iter()
            .all(|part| is_power_of_two(module, expressions, *part)),
        _ => false,
    }
}
