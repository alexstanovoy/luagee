//! How far the rounds of a loop take a counter. A variable a numeric `for` only adds to is, in any round, what it was
//! before the loop and at most what all rounds add: without that a sum would have no bound the analysis knows.

use super::super::hir::{BinOp, Block, Expr, Kind, Stat, VarId};
use super::super::ty::{NUM, Num, Ty};
use super::{Flow, LocId};

const NOTHING: Num = Num::int(0.0, 0.0);

impl Flow<'_> {
    /// Notes a number that is asked for before the walk gets to it: a step, or how often a loop goes around.
    pub(super) fn note(&mut self, id: usize, num: Num) {
        let loc = self.note_of(id);
        self.join(loc, &Ty::num(num));
    }

    fn note_of(&mut self, id: usize) -> LocId {
        if let Some(loc) = self.notes.get(&id) {
            return *loc;
        }
        let loc = self.new_loc();
        self.notes.insert(id, loc);
        loc
    }

    /// The number noted, or 0 where the walk did not get yet: a function that asked is walked again when it does.
    fn noted(&mut self, id: usize) -> Num {
        let loc = self.note_of(id);
        let ty = self.read(loc);
        if ty.has(NUM) { ty.num } else { NOTHING }
    }

    /// Notes by how much an assignment changes a variable, if it does no more than that.
    pub(super) fn note_step(&mut self, target: &Expr, value: &Expr) {
        if let Kind::Var(var) = target.kind
            && let Some((_, step)) = step_of(var, value)
        {
            let ty = self.types[step.id].clone();
            if !ty.is_bottom() {
                self.note(step.id, if ty.only(NUM) { ty.num } else { Num::ANY });
            }
        }
    }

    /// What a variable that was in one range before a loop is in any round of it, if the loop only adds to it.
    pub(super) fn counted_to(
        &mut self,
        var: VarId,
        before: Num,
        rounds: Num,
        body: &Block,
    ) -> Option<Num> {
        let all = before + self.added(var, body)?.up_to(rounds);
        all.is_exact().then_some(all)
    }

    /// Anything from nothing to all that one round of a loop adds to a variable; None if it may do something else.
    fn added(&mut self, var: VarId, body: &Block) -> Option<Num> {
        let mut sum = NOTHING;
        for (i, statement) in body.statements.iter().enumerate() {
            // What follows may be gone back to.
            if body.loop_at(i).is_some() {
                return None;
            }
            sum = sum + self.added_by(var, statement)?;
        }
        Some(sum)
    }

    fn added_by(&mut self, var: VarId, statement: &Stat) -> Option<Num> {
        match statement {
            Stat::Assign {
                targets, values, ..
            } => {
                let is_set = |target: &Expr| matches!(target.kind, Kind::Var(set) if set == var);
                match (&targets[..], &values[..]) {
                    _ if !targets.iter().any(is_set) => Some(NOTHING),
                    ([_], [value]) => {
                        let (op, step) = step_of(var, value)?;
                        let step = self.noted(step.id);
                        let step = if op == BinOp::Sub {
                            NOTHING - step
                        } else {
                            step
                        };
                        step.is_exact().then(|| step.up_to(Num::of(1.0)))
                    }
                    _ => None,
                }
            }
            Stat::NumericFor { body, id, .. } => {
                let rounds = self.noted(*id);
                Some(self.added(var, body)?.up_to(rounds))
            }
            Stat::While { body, .. }
            | Stat::Repeat { body, .. }
            | Stat::GenericFor { body, .. } => {
                self.added(var, body).filter(|added| *added == NOTHING)
            }
            _ => {
                let mut sum = Some(NOTHING);
                statement.blocks(&mut |block| {
                    sum = sum.and_then(|sum| Some(sum + self.added(var, block)?));
                });
                sum
            }
        }
    }
}

/// What a value adds to a variable, or takes from it: `x + step`, `step + x`, `x - step`.
fn step_of(var: VarId, value: &Expr) -> Option<(BinOp, &Expr)> {
    let Kind::Binary(op, a, b) = &value.kind else {
        return None;
    };
    let is_it = |e: &Expr| matches!(e.kind, Kind::Var(read) if read == var);
    match op {
        BinOp::Add | BinOp::Sub if is_it(a) => Some((*op, b)),
        BinOp::Add if is_it(b) => Some((*op, a)),
        _ => None,
    }
}
