//! Finds float products that enter a sum without `unfused`; a driver may round product and sum once, or twice.

use std::collections::BTreeSet;

use wgpu::naga::valid::{FunctionInfo, ModuleInfo};
use wgpu::naga::{
    Arena, BinaryOperator, Expression, Function, Handle, Literal, LocalVariable, MathFunction,
    Module, ScalarKind, Statement, UnaryOperator,
};

use super::{is_matrix, scalar_kind, visit};

/// Where products hide behind a name, so that inlining may bring them into a sum.
#[derive(Default, PartialEq, Clone)]
pub(super) struct Products {
    returned_by: BTreeSet<usize>,
    /// Function and argument.
    passed_to: BTreeSet<(usize, u32)>,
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

    pub(super) fn enter_a_sum(
        &self,
        module: &Module,
        info: &FunctionInfo,
        function: &Function,
        handle: Option<Handle<Function>>,
    ) -> bool {
        let scope = Scope::new(module, info, function, handle, self);
        function.expressions.iter().any(|(_, expression)| {
            let Expression::Binary {
                op: BinaryOperator::Add | BinaryOperator::Subtract,
                left,
                right,
            } = *expression
            else {
                return false;
            };
            scope.is_float(left) && (scope.is_product(left) || scope.is_product(right))
        })
    }
}

struct Scope<'a> {
    module: &'a Module,
    info: &'a FunctionInfo,
    function: &'a Function,
    handle: Option<Handle<Function>>,
    known: &'a Products,
    locals: BTreeSet<Handle<LocalVariable>>,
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
                if variable.init.is_some_and(|init| scope.is_product(init)) {
                    locals.insert(local);
                }
            }
            visit(&function.body, &mut |statement| {
                if let Statement::Store { pointer, value } = *statement
                    && scope.is_product(value)
                {
                    locals.extend(scope.local_behind(pointer));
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
                let products = (0..)
                    .zip(arguments)
                    .filter(|(_, value)| self.is_product(**value));
                found
                    .passed_to
                    .extend(products.map(|(at, _)| (function.index(), at)));
            }
            Statement::Return { value: Some(value) } if self.is_product(*value) => {
                found
                    .returned_by
                    .extend(self.handle.map(|handle| handle.index()));
            }
            _ => {}
        });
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

    /// Whether a driver can see through `handle` to a product; one with a power of two is exact.
    fn is_product(&self, handle: Handle<Expression>) -> bool {
        match &self.function.expressions[handle] {
            Expression::Binary {
                op: BinaryOperator::Multiply,
                left,
                right,
            } => {
                let is_rounded = self.is_float(*left)
                    && ![left, right].into_iter().any(|side| {
                        is_matrix(self.module, self.info, *side)
                            || is_power_of_two(self.module, &self.function.expressions, *side)
                    });
                is_rounded || self.is_product(*left) || self.is_product(*right)
            }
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
            | Expression::Swizzle { vector: inner, .. } => self.is_product(*inner),
            Expression::Select { accept, reject, .. } => {
                self.is_product(*accept) || self.is_product(*reject)
            }
            Expression::Compose { components, .. } => {
                components.iter().any(|part| self.is_product(*part))
            }
            Expression::Load { pointer } => self
                .local_behind(*pointer)
                .is_some_and(|local| self.locals.contains(&local)),
            Expression::CallResult(function) => self.known.returned_by.contains(&function.index()),
            Expression::FunctionArgument(at) => self
                .handle
                .is_some_and(|handle| self.known.passed_to.contains(&(handle.index(), *at))),
            _ => false,
        }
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
