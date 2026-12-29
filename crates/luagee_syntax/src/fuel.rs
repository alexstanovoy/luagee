//! Canonical AST-segment static fuel calculator (Model A+), single source of truth for `luagee`, `luagee_aot`,
//! and `luagee_aot_rt`'s dynamic compiler.
//!
//! Straight-line segments are charged on entry. `if`/`elseif`/`else` hoists the cheapest arm's initial segment cost
//! into the pre-branch segment and charges only the difference inside dearer arms (balanced arms add zero extra
//! checks). Short-circuit `and`/`or` right-hand sides that cost fuel are charged as separate segments only when
//! evaluated.

use std::collections::BTreeMap;

use luagee_core::fuel::{CELL_COST, CLOSURE_COST, TABLE_COST, VALUES_PER_FUEL};

use crate::ast::{BinOp, Block, Expr, ExprKind, Field, FunctionBody, Statement};
use crate::parser::CaptureMode;

/// Fuel charged before every iterator invocation in a generic `for` loop.
pub const GENERIC_FOR_STEP_COST: u32 = 1;

/// Cheapest-arm fuel hoisting plan for an `if / elseif / else` statement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IfPlan {
    /// Static fuel folded into the segment immediately before testing `arms[0].0`:
    /// `1 + expr_cost(arms[0].0) + hoisted_0`.
    pub entry_cost: u32,
    /// Per-arm `(then_diff, else_diff)`:
    /// - `then_diff`: remaining entry-segment fuel for `arms[i].1` (`entry_weight(arms[i].1) - hoisted_i`).
    /// - `else_diff`: fuel burned on entering the `else` side of `arms[i]` (before `arms[i + 1].0` when another
    ///   `elseif` follows, or as the remaining entry-segment fuel of `otherwise` on the last arm).
    pub arms: Vec<(u32, u32)>,
}

/// Segment partition of a `Block`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockPlan {
    /// Static weight of the block's initial straight-line segment (before any control-flow terminator or `Label`).
    pub entry_weight: u32,
    /// Fuel to burn immediately before `block.statements[i]` (always `0` at index `0` and at `Statement::Label`;
    /// the initial segment is represented by `entry_weight`).
    pub before_stmt: Vec<u32>,
    /// Fuel to burn immediately before `block.ret` when `ret` begins a new segment after a control-flow terminator
    /// or `Label` (always `0` when `ret` is folded into `entry_weight` or an earlier `before_stmt[i]`).
    pub before_ret: u32,
}

/// Static fuel cost of evaluating `expr` along its unconditional path (excluding short-circuit `and`/`or` RHS).
///
/// Iterative so deeply chained expressions never overflow the call stack.
#[must_use]
pub fn expr_cost(expr: &Expr) -> u32 {
    let mut total = 0u32;
    let mut stack = vec![expr];
    while let Some(e) = stack.pop() {
        match &e.kind {
            ExprKind::Nil
            | ExprKind::True
            | ExprKind::False
            | ExprKind::Number(_)
            | ExprKind::String(_)
            | ExprKind::Name(_) => {}
            ExprKind::Paren(inner) => stack.push(inner),
            ExprKind::Dots => total = total.saturating_add(1),
            ExprKind::Function(_) => total = total.saturating_add(CLOSURE_COST as u32),
            ExprKind::Table(fields) => {
                total = total
                    .saturating_add(TABLE_COST as u32)
                    .saturating_add(fields.len() as u32);
                for field in fields {
                    match field {
                        Field::Positional(v) => stack.push(v),
                        Field::Keyed(k, v) => {
                            stack.push(k);
                            stack.push(v);
                        }
                    }
                }
            }
            ExprKind::Unary(_, inner) => {
                total = total.saturating_add(1);
                stack.push(inner);
            }
            ExprKind::Index(table, key) => {
                total = total.saturating_add(1);
                stack.push(table);
                stack.push(key);
            }
            ExprKind::Binary(BinOp::And | BinOp::Or, lhs, _rhs) => {
                // Short-circuit RHS is charged as its own guarded segment only when evaluated.
                total = total.saturating_add(1);
                stack.push(lhs);
            }
            ExprKind::Binary(_, lhs, rhs) => {
                total = total.saturating_add(1);
                stack.push(lhs);
                stack.push(rhs);
            }
            ExprKind::Call(callee, args) => {
                total = total
                    .saturating_add(1)
                    .saturating_add((args.len() / VALUES_PER_FUEL) as u32);
                stack.push(callee);
                for arg in args {
                    stack.push(arg);
                }
            }
            ExprKind::Method(object, _, args) => {
                total = total
                    .saturating_add(1)
                    .saturating_add(((args.len() + 1) / VALUES_PER_FUEL) as u32);
                stack.push(object);
                for arg in args {
                    stack.push(arg);
                }
            }
        }
    }
    total
}

/// Sum of [`expr_cost`] over a slice of expressions.
#[must_use]
pub fn expr_list_cost(exprs: &[Expr]) -> u32 {
    exprs
        .iter()
        .fold(0u32, |acc, e| acc.saturating_add(expr_cost(e)))
}

/// Static fuel cost of a `local` declaration statement.
#[must_use]
pub fn local_cost(name_count: usize, values: &[Expr]) -> u32 {
    ((name_count / 4) as u32)
        .saturating_add(expr_list_cost(values))
        .max(1)
}

/// Static fuel cost of an assignment statement (`targets = values`).
#[must_use]
pub fn assign_cost(targets: &[Expr], values: &[Expr]) -> u32 {
    (targets.len() as u32)
        .saturating_add(expr_list_cost(targets))
        .saturating_add(expr_list_cost(values))
        .max(1)
}

/// Static fuel cost of a `return` statement.
#[must_use]
pub fn return_cost(values: &[Expr]) -> u32 {
    1u32.saturating_add((values.len() / VALUES_PER_FUEL) as u32)
        .saturating_add(expr_list_cost(values))
}

/// Static fuel cost of evaluating a numeric `for` header (`start`, `limit`, optional `step`), paid in the enclosing
/// segment before entering the loop.
#[must_use]
pub fn numeric_for_setup_cost(start: &Expr, limit: &Expr, step: Option<&Expr>) -> u32 {
    1u32.saturating_add(expr_cost(start))
        .saturating_add(expr_cost(limit))
        .saturating_add(step.map_or(0, expr_cost))
}

/// Static fuel cost of evaluating a generic `for` header (`in values`), paid in the enclosing segment before the loop.
#[must_use]
pub fn generic_for_setup_cost(values: &[Expr]) -> u32 {
    1u32.saturating_add(expr_list_cost(values))
}

/// Fuel burned at the entry of a Lua function or chunk (`>= 1`).
#[must_use]
pub const fn function_entry_burn(param_count: usize, entry_weight: u32) -> u32 {
    let params = (param_count / VALUES_PER_FUEL) as u32;
    let sum = params.saturating_add(entry_weight);
    if sum == 0 { 1 } else { sum }
}

/// Fuel burned at the header of a `while` loop before evaluating `condition` (`>= 1`).
#[must_use]
pub fn while_header_burn(condition: &Expr) -> u32 {
    1u32.saturating_add(expr_cost(condition))
}

/// Fuel burned at the top of a `repeat` loop body (`>= 1`).
#[must_use]
pub const fn repeat_body_burn(entry_weight: u32) -> u32 {
    1u32.saturating_add(entry_weight)
}

/// Fuel burned at the top of a numeric `for` loop body on each taken iteration (`>= 1`).
#[must_use]
pub const fn numeric_for_body_burn(entry_weight: u32) -> u32 {
    1u32.saturating_add(entry_weight)
}

/// Memoized O(AST) segment analyzer for a single immutable AST (prevents exponential recomputation on deeply
/// nested `if` trees).
#[derive(Default)]
pub struct FuelAnalyzer {
    entry_weights: BTreeMap<*const Block, u32>,
    /// Captured-binding counts for `Statement::Local` and `Statement::LocalFunction`.
    captured_stmt: BTreeMap<*const Statement, u32>,
    /// Captured-binding counts for `FunctionBody` params, `NumericFor` vars, and `GenericFor` vars, keyed by body.
    captured_entry: BTreeMap<*const Block, u32>,
}

impl FuelAnalyzer {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds a [`FuelAnalyzer`] populated with per-binding capture counts from [`crate::ParsedChunk::captured`],
    /// charging [`CELL_COST`] statically for every captured local/parameter/loop-variable declaration identically
    /// across all compilers.
    #[must_use]
    pub fn for_chunk(block: &Block, captured: &[CaptureMode]) -> Self {
        let mut analyzer = Self::default();
        if !captured.is_empty() {
            let mut cursor = 0usize;
            analyzer.index_block(block, captured, &mut cursor);
            debug_assert_eq!(
                cursor,
                captured.len(),
                "FuelAnalyzer capture walk matched every declaration"
            );
        }
        analyzer
    }

    fn take_captured(captured: &[CaptureMode], cursor: &mut usize, count: usize) -> u32 {
        let mut n = 0u32;
        for _ in 0..count {
            if let Some(&mode) = captured.get(*cursor) {
                if mode != CaptureMode::None {
                    n = n.saturating_add(1);
                }
                *cursor += 1;
            }
        }
        n
    }

    fn index_block(&mut self, block: &Block, captured: &[CaptureMode], cursor: &mut usize) {
        for stmt in &block.statements {
            match stmt {
                Statement::Call(e) => self.index_expr(e, captured, cursor),
                Statement::Local { names, values, .. } => {
                    for e in values {
                        self.index_expr(e, captured, cursor);
                    }
                    let n = Self::take_captured(captured, cursor, names.len());
                    if n > 0 {
                        self.captured_stmt.insert(stmt as *const Statement, n);
                    }
                }
                Statement::LocalFunction { body, .. } => {
                    let n = Self::take_captured(captured, cursor, 1);
                    if n > 0 {
                        self.captured_stmt.insert(stmt as *const Statement, n);
                    }
                    self.index_function(body, captured, cursor);
                }
                Statement::Assign {
                    targets, values, ..
                } => {
                    for e in targets {
                        self.index_expr(e, captured, cursor);
                    }
                    for e in values {
                        self.index_expr(e, captured, cursor);
                    }
                }
                Statement::Do(inner) => self.index_block(inner, captured, cursor),
                Statement::While { condition, body } => {
                    self.index_expr(condition, captured, cursor);
                    self.index_block(body, captured, cursor);
                }
                Statement::Repeat { body, condition } => {
                    self.index_block(body, captured, cursor);
                    self.index_expr(condition, captured, cursor);
                }
                Statement::If { arms, otherwise } => {
                    for (cond, arm) in arms {
                        self.index_expr(cond, captured, cursor);
                        self.index_block(arm, captured, cursor);
                    }
                    if let Some(arm) = otherwise {
                        self.index_block(arm, captured, cursor);
                    }
                }
                Statement::NumericFor {
                    start,
                    limit,
                    step,
                    body,
                    ..
                } => {
                    self.index_expr(start, captured, cursor);
                    self.index_expr(limit, captured, cursor);
                    if let Some(step) = step {
                        self.index_expr(step, captured, cursor);
                    }
                    let n = Self::take_captured(captured, cursor, 1);
                    if n > 0 {
                        self.captured_entry.insert(body as *const Block, n);
                    }
                    self.index_block(body, captured, cursor);
                }
                Statement::GenericFor {
                    names,
                    values,
                    body,
                    ..
                } => {
                    for e in values {
                        self.index_expr(e, captured, cursor);
                    }
                    let n = Self::take_captured(captured, cursor, names.len());
                    if n > 0 {
                        self.captured_entry.insert(body as *const Block, n);
                    }
                    self.index_block(body, captured, cursor);
                }
                Statement::Break { .. } | Statement::Goto { .. } | Statement::Label { .. } => {}
            }
        }
        if let Some((values, _)) = &block.ret {
            for e in values {
                self.index_expr(e, captured, cursor);
            }
        }
    }

    fn index_function(
        &mut self,
        func: &FunctionBody,
        captured: &[CaptureMode],
        cursor: &mut usize,
    ) {
        let n = Self::take_captured(captured, cursor, func.params.len());
        if n > 0 {
            self.captured_entry.insert(&func.body as *const Block, n);
        }
        self.index_block(&func.body, captured, cursor);
    }

    fn index_expr(&mut self, expr: &Expr, captured: &[CaptureMode], cursor: &mut usize) {
        let mut stack = vec![expr];
        while let Some(e) = stack.pop() {
            match &e.kind {
                ExprKind::Nil
                | ExprKind::True
                | ExprKind::False
                | ExprKind::Dots
                | ExprKind::Number(_)
                | ExprKind::String(_)
                | ExprKind::Name(_) => {}
                ExprKind::Paren(inner) | ExprKind::Unary(_, inner) => stack.push(inner),
                ExprKind::Function(body) => self.index_function(body, captured, cursor),
                ExprKind::Binary(_, lhs, rhs) => {
                    stack.push(rhs);
                    stack.push(lhs);
                }
                ExprKind::Index(table, key) => {
                    stack.push(key);
                    stack.push(table);
                }
                ExprKind::Call(callee, args) => {
                    for arg in args.iter().rev() {
                        stack.push(arg);
                    }
                    stack.push(callee);
                }
                ExprKind::Method(object, _, args) => {
                    for arg in args.iter().rev() {
                        stack.push(arg);
                    }
                    stack.push(object);
                }
                ExprKind::Table(fields) => {
                    for field in fields.iter().rev() {
                        match field {
                            Field::Positional(v) => stack.push(v),
                            Field::Keyed(k, v) => {
                                stack.push(v);
                                stack.push(k);
                            }
                        }
                    }
                }
            }
        }
    }

    #[inline]
    fn captured_stmt_cost(&self, stmt: &Statement) -> u32 {
        self.captured_stmt
            .get(&(stmt as *const Statement))
            .copied()
            .unwrap_or(0)
            .saturating_mul(CELL_COST as u32)
    }

    #[inline]
    fn captured_entry_cost(&self, block: &Block) -> u32 {
        self.captured_entry
            .get(&(block as *const Block))
            .copied()
            .unwrap_or(0)
            .saturating_mul(CELL_COST as u32)
    }

    /// Computes the full [`BlockPlan`] for `block`.
    pub fn block_plan(&mut self, block: &Block) -> BlockPlan {
        let n = block.statements.len();
        let mut before_stmt = vec![0u32; n];
        let mut entry_weight = self.captured_entry_cost(block);
        let mut before_ret = 0u32;

        // `Some(None)` = initial segment (`entry_weight`);
        // `Some(Some(i))` = segment anchored at `before_stmt[i]`;
        // `None` = no open segment (next cost opens one at its own index or `before_ret`).
        let mut seg: Option<Option<usize>> = Some(None);
        let add = |seg: &mut Option<Option<usize>>,
                   idx: usize,
                   cost: u32,
                   entry: &mut u32,
                   before: &mut [u32]| {
            if cost == 0 {
                return;
            }
            let anchor = *seg.get_or_insert(Some(idx));
            match anchor {
                None => *entry = entry.saturating_add(cost),
                Some(i) => before[i] = before[i].saturating_add(cost),
            }
        };

        for (i, stmt) in block.statements.iter().enumerate() {
            match stmt {
                Statement::Label { .. }
                | Statement::Do(_)
                | Statement::While { .. }
                | Statement::Repeat { .. } => {
                    seg = None;
                }
                Statement::If { arms, otherwise } => {
                    let cost = self.if_entry_cost(arms, otherwise.as_ref());
                    add(&mut seg, i, cost, &mut entry_weight, &mut before_stmt);
                    seg = None;
                }
                Statement::NumericFor {
                    start, limit, step, ..
                } => {
                    let cost = numeric_for_setup_cost(start, limit, step.as_ref());
                    add(&mut seg, i, cost, &mut entry_weight, &mut before_stmt);
                    seg = None;
                }
                Statement::GenericFor { values, .. } => {
                    let cost = generic_for_setup_cost(values);
                    add(&mut seg, i, cost, &mut entry_weight, &mut before_stmt);
                    seg = None;
                }
                Statement::Break { .. } | Statement::Goto { .. } => {
                    add(&mut seg, i, 1, &mut entry_weight, &mut before_stmt);
                    seg = None;
                }
                Statement::Call(e) => {
                    let cost = expr_cost(e);
                    add(&mut seg, i, cost, &mut entry_weight, &mut before_stmt);
                }
                Statement::Local { names, values, .. } => {
                    let cost = local_cost(names.len(), values)
                        .saturating_add(self.captured_stmt_cost(stmt));
                    add(&mut seg, i, cost, &mut entry_weight, &mut before_stmt);
                }
                Statement::LocalFunction { .. } => {
                    let cost = (CLOSURE_COST as u32).saturating_add(self.captured_stmt_cost(stmt));
                    add(&mut seg, i, cost, &mut entry_weight, &mut before_stmt);
                }
                Statement::Assign {
                    targets, values, ..
                } => {
                    let cost = assign_cost(targets, values);
                    add(&mut seg, i, cost, &mut entry_weight, &mut before_stmt);
                }
            }
        }

        if let Some((values, _)) = &block.ret {
            let cost = return_cost(values);
            match seg {
                Some(None) => entry_weight = entry_weight.saturating_add(cost),
                Some(Some(i)) => before_stmt[i] = before_stmt[i].saturating_add(cost),
                None => before_ret = cost,
            }
        }

        self.entry_weights
            .insert(block as *const Block, entry_weight);

        BlockPlan {
            entry_weight,
            before_stmt,
            before_ret,
        }
    }

    /// Computes the cheapest-arm hoisting plan for an `if / elseif / else` statement.
    pub fn if_plan(&mut self, arms: &[(Expr, Block)], otherwise: Option<&Block>) -> IfPlan {
        let mut else_cost = otherwise.map_or(0, |b| self.block_entry_weight(b));
        let mut per_arm = vec![(0u32, 0u32); arms.len()];
        for (i, (cond, body)) in arms.iter().enumerate().rev() {
            let then_cost = self.block_entry_weight(body);
            let hoisted = then_cost.min(else_cost);
            per_arm[i] = (then_cost - hoisted, else_cost - hoisted);
            else_cost = 1u32.saturating_add(expr_cost(cond)).saturating_add(hoisted);
        }
        IfPlan {
            entry_cost: else_cost,
            arms: per_arm,
        }
    }

    /// Computes just `if_plan(arms, otherwise).entry_cost` without allocating a `Vec`.
    fn if_entry_cost(&mut self, arms: &[(Expr, Block)], otherwise: Option<&Block>) -> u32 {
        let mut else_cost = otherwise.map_or(0, |b| self.block_entry_weight(b));
        for (cond, body) in arms.iter().rev() {
            let then_cost = self.block_entry_weight(body);
            let hoisted = then_cost.min(else_cost);
            else_cost = 1u32.saturating_add(expr_cost(cond)).saturating_add(hoisted);
        }
        else_cost
    }

    /// Returns the memoized initial segment weight of `block`.
    pub fn block_entry_weight(&mut self, block: &Block) -> u32 {
        let key: *const Block = block;
        if let Some(&cached) = self.entry_weights.get(&key) {
            return cached;
        }
        let mut entry_weight = self.captured_entry_cost(block);
        let mut open = true;
        for stmt in &block.statements {
            match stmt {
                Statement::Label { .. }
                | Statement::Do(_)
                | Statement::While { .. }
                | Statement::Repeat { .. } => {
                    open = false;
                    break;
                }
                Statement::If { arms, otherwise } => {
                    entry_weight =
                        entry_weight.saturating_add(self.if_entry_cost(arms, otherwise.as_ref()));
                    open = false;
                    break;
                }
                Statement::NumericFor {
                    start, limit, step, ..
                } => {
                    entry_weight = entry_weight.saturating_add(numeric_for_setup_cost(
                        start,
                        limit,
                        step.as_ref(),
                    ));
                    open = false;
                    break;
                }
                Statement::GenericFor { values, .. } => {
                    entry_weight = entry_weight.saturating_add(generic_for_setup_cost(values));
                    open = false;
                    break;
                }
                Statement::Break { .. } | Statement::Goto { .. } => {
                    entry_weight = entry_weight.saturating_add(1);
                    open = false;
                    break;
                }
                Statement::Call(e) => {
                    entry_weight = entry_weight.saturating_add(expr_cost(e));
                }
                Statement::Local { names, values, .. } => {
                    let cost = local_cost(names.len(), values)
                        .saturating_add(self.captured_stmt_cost(stmt));
                    entry_weight = entry_weight.saturating_add(cost);
                }
                Statement::LocalFunction { .. } => {
                    let cost = (CLOSURE_COST as u32).saturating_add(self.captured_stmt_cost(stmt));
                    entry_weight = entry_weight.saturating_add(cost);
                }
                Statement::Assign {
                    targets, values, ..
                } => {
                    entry_weight = entry_weight.saturating_add(assign_cost(targets, values));
                }
            }
        }
        if let (true, Some((values, _))) = (open, &block.ret) {
            entry_weight = entry_weight.saturating_add(return_cost(values));
        }
        self.entry_weights.insert(key, entry_weight);
        entry_weight
    }
}

#[cfg(test)]
mod tests {
    use luagee_core::{Fuel, Limit, Limits};

    use super::{FuelAnalyzer, expr_cost, function_entry_burn};
    use crate::ast::{BinOp, ExprKind, Statement};
    use crate::parse_and_check;

    fn parse_block(src: &str) -> crate::ast::Block {
        let mut fuel = Fuel {
            left: 1 << 30,
            limit: Limit::FuelPerCall,
        };
        parse_and_check(src.as_bytes(), &Limits::DEFAULT, &mut fuel)
            .expect("valid lua")
            .block
    }

    #[test]
    fn balanced_if_else_hoists_all_cost_with_zero_arm_diffs() {
        let block = parse_block("if c then x = x + 1 else x = x + 2 end");
        let mut analyzer = FuelAnalyzer::new();
        let plan = analyzer.block_plan(&block);
        let Statement::If { arms, otherwise } = &block.statements[0] else {
            panic!("expected if");
        };
        let ip = analyzer.if_plan(arms, otherwise.as_ref());
        // Both arms cost Assign(1) + Add(1) = 2; hoisted = 2; entry_cost = 1 (branch) + 0 (c) + 2 = 3.
        assert_eq!(ip.entry_cost, 3);
        assert_eq!(ip.arms, vec![(0, 0)]);
        assert_eq!(plan.entry_weight, 3);
        assert_eq!(plan.before_stmt, vec![0]);
    }

    #[test]
    fn unbalanced_if_else_charges_zero_on_cheaper_arm_and_diff_on_dearer() {
        let block = parse_block(
            "if i % 7 == 0 then local t = {1, 2, 3, 4} s = s + t[1] else s = s + 1 end",
        );
        let mut analyzer = FuelAnalyzer::new();
        let Statement::If { arms, otherwise } = &block.statements[0] else {
            panic!("expected if");
        };
        let ip = analyzer.if_plan(arms, otherwise.as_ref());
        // cond: `i % 7 == 0` -> Mod(1) + Eq(1) = 2.
        // then: Local(Table(4+4)=8) + Assign(1 + Add(1) + Index(1)) = 8 + 3 = 11.
        // else: Assign(1 + Add(1)) = 2.
        // hoisted = min(11, 2) = 2; entry = 1 + 2 + 2 = 5; diffs = (9, 0).
        assert_eq!(ip.entry_cost, 5);
        assert_eq!(ip.arms, vec![(9, 0)]);
    }

    #[test]
    fn elseif_chain_hoists_cheapest_recursively() {
        let block = parse_block("if a then x = 1 elseif b then x = 2 else x = 3 end");
        let mut analyzer = FuelAnalyzer::new();
        let Statement::If { arms, otherwise } = &block.statements[0] else {
            panic!("expected if");
        };
        let ip = analyzer.if_plan(arms, otherwise.as_ref());
        // Arm 1: then=1, else=1 -> hoisted=1, diffs=(0,0), else_cost=1+0+1=2.
        // Arm 0: then=1, else=2 -> hoisted=1, diffs=(0,1), entry_cost=1+0+1=2.
        assert_eq!(ip.entry_cost, 2);
        assert_eq!(ip.arms, vec![(0, 1), (0, 0)]);
    }

    #[test]
    fn short_circuit_excludes_rhs_from_outer_expr_cost() {
        let block = parse_block("local y = a and (b + c * d) or e()");
        let Statement::Local { values, .. } = &block.statements[0] else {
            panic!("expected local");
        };
        // Or(And(a, b+c*d), e()) -> outer cost = 1 (Or) + 1 (And) + 0 (a) = 2.
        assert_eq!(expr_cost(&values[0]), 2);
        let ExprKind::Binary(BinOp::Or, lhs, rhs) = &values[0].kind else {
            panic!("expected or");
        };
        assert_eq!(expr_cost(rhs), 1);
        let ExprKind::Binary(BinOp::And, _, and_rhs) = &lhs.kind else {
            panic!("expected and");
        };
        assert_eq!(expr_cost(and_rhs), 2);
    }

    #[test]
    fn label_splits_segment_and_prevents_hoisting_across_jump_target() {
        let block = parse_block("goto done dead = 1 + 2 ::done:: local live = 3 return live");
        let mut analyzer = FuelAnalyzer::new();
        let plan = analyzer.block_plan(&block);
        // stmt 0: goto (1) -> entry_weight = 1
        // stmt 1: dead = 1 + 2 (Assign(1) + Add(1) = 2) -> before_stmt[1] = 2
        // stmt 2: ::done:: -> before_stmt[2] = 0
        // stmt 3: local live = 3 (1) + ret (1) -> before_stmt[3] = 2, before_ret = 0
        assert_eq!(plan.entry_weight, 1);
        assert_eq!(plan.before_stmt, vec![0, 2, 0, 2]);
        assert_eq!(plan.before_ret, 0);

        let block2 = parse_block("if c then ::lbl:: x = 1 else x = 2 end");
        let Statement::If { arms, otherwise } = &block2.statements[0] else {
            panic!("expected if");
        };
        let ip = analyzer.if_plan(arms, otherwise.as_ref());
        // `then` starts with label so its entry_weight is 0 -> nothing hoisted!
        assert_eq!(ip.entry_cost, 1);
        assert_eq!(ip.arms, vec![(0, 1)]);
    }

    #[test]
    fn empty_function_still_pays_one_fuel_on_entry() {
        let block = parse_block("");
        let mut analyzer = FuelAnalyzer::new();
        let plan = analyzer.block_plan(&block);
        assert_eq!(plan.entry_weight, 0);
        assert_eq!(function_entry_burn(0, plan.entry_weight), 1);
    }
}
