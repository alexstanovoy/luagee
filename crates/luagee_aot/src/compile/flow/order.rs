//! When things run: the main chunk and the modules it loads execute once, from top to bottom.
//!
//! A function defined at the top of a module runs only after the first statement that can call it. So a method stored
//! by an earlier statement is there whenever the function reads it: no check for nil, and a call through the field is
//! a direct call.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::super::hir::{Block, Expr, FuncId, Kind, Part, Stat};
use super::super::map::HashMap;
use super::super::ty::{FALSE, NIL};
use super::{Flow, LocId};

const NEVER: usize = usize::MAX;

/// When each expression of run-once code is evaluated, and each other function first called.
#[derive(Debug, Default)]
pub struct Order {
    /// When, and how often.
    times: HashMap<usize, (usize, Runs)>,
    /// By function: the first time it can run; its own expressions have times if it runs once, in order.
    first: Vec<usize>,
    in_order: Vec<bool>,
    /// By place: the time of its one write, when that is certain to happen.
    set: Vec<usize>,
    /// The time of its one write, if that ever happens.
    written: Vec<usize>,
}

/// How often an expression of run-once code is evaluated.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Runs {
    /// Once, if the program gets that far.
    Surely,
    AtMostOnce,
    /// Any number of times: it is in a loop.
    AnyTimes,
}

impl Runs {
    fn when(self, sure: bool) -> Runs {
        if self == Runs::Surely && !sure {
            Runs::AtMostOnce
        } else {
            self
        }
    }
}

/// The walk of the code that runs once.
struct Clock<'a, 'b> {
    flow: &'a Flow<'b>,
    calls: HashMap<usize, Vec<(FuncId, bool)>>,
    now: usize,
    order: Order,
}

impl Order {
    pub fn find(flow: &Flow<'_>) -> Order {
        let mut calls: HashMap<usize, Vec<(FuncId, bool)>> = HashMap::default();
        for (f, info) in flow.infos.iter().enumerate() {
            for caller in &info.callers {
                calls
                    .entry(caller.site)
                    .or_default()
                    .push((f, caller.direct));
            }
        }
        let count = flow.infos.len();
        let mut clock = Clock {
            flow,
            calls,
            now: 0,
            order: Order {
                times: HashMap::default(),
                first: vec![NEVER; count],
                in_order: vec![false; count],
                set: vec![NEVER; flow.locs.len()],
                written: vec![NEVER; flow.locs.len()],
            },
        };
        clock.run(flow.main, Runs::Surely);
        let mut order = clock.order;
        order.spread(flow);
        for (loc, place) in flow.locs.iter().enumerate() {
            if let (1, Some((time, runs))) = (place.writes, order.times.get(&place.write)) {
                order.written[loc] = *time;
                if *runs == Runs::Surely {
                    order.set[loc] = *time;
                }
            }
        }
        order
    }

    /// A function called from another can run as soon as that one does.
    fn spread(&mut self, flow: &Flow<'_>) {
        let mut callees: Vec<Vec<FuncId>> = vec![Vec::new(); self.first.len()];
        for (f, info) in flow.infos.iter().enumerate() {
            for caller in &info.callers {
                match self.times.get(&caller.site) {
                    Some(&(time, _)) if self.in_order[caller.func] => {
                        self.first[f] = self.first[f].min(time);
                    }
                    _ => callees[caller.func].push(f),
                }
            }
        }
        let known = self
            .first
            .iter()
            .enumerate()
            .filter(|(_, time)| **time != NEVER);
        let mut next: BinaryHeap<_> = known.map(|(f, time)| Reverse((*time, f))).collect();
        while let Some(Reverse((time, f))) = next.pop() {
            for &callee in &callees[f] {
                if time < self.first[callee] {
                    self.first[callee] = time;
                    next.push(Reverse((time, callee)));
                }
            }
        }
    }

    /// Whether a place was written before `site` in `f` reads it.
    pub fn is_set(&self, f: FuncId, site: usize, loc: LocId) -> bool {
        let written = self.set.get(loc).copied().unwrap_or(NEVER);
        if written == NEVER {
            return false;
        }
        let read = match self.in_order.get(f) {
            Some(true) => self.times.get(&site).map(|(time, _)| *time),
            _ => self.first.get(f).copied(),
        };
        read.is_some_and(|read| read > written)
    }

    /// Whether nothing was written to a place when `site` in `f` reads it.
    pub fn is_untouched(&self, f: FuncId, site: usize, loc: LocId) -> bool {
        let read = self
            .times
            .get(&site)
            .filter(|(_, runs)| self.in_order.get(f) == Some(&true) && *runs != Runs::AnyTimes);
        let written = self.written.get(loc).copied().unwrap_or(NEVER);
        written != NEVER && read.is_some_and(|(time, _)| *time < written)
    }
}

impl Clock<'_, '_> {
    /// Times the expressions of a function that runs once, and of those it calls that do.
    fn run(&mut self, f: FuncId, runs: Runs) {
        self.order.in_order[f] = true;
        self.order.first[f] = self.order.first[f].min(self.now);
        let body = self.flow.hir.funcs[f].body.clone();
        self.block(&body, runs);
    }

    fn block(&mut self, block: &Block, mut runs: Runs) {
        for statement in &block.statements {
            if let Stat::Label { .. } = statement {
                // What follows may be gone back to.
                runs = Runs::AnyTimes;
            }
            let mut leaves = matches!(statement, Stat::Goto(_) | Stat::Return(..) | Stat::Break);
            if let Stat::If { arms, otherwise } = statement {
                leaves |= self.conditional(arms, otherwise.as_ref(), runs);
            } else {
                let looped = matches!(statement, Stat::While { .. } | Stat::Repeat { .. });
                let inner = if matches!(statement, Stat::Do(_)) {
                    runs
                } else {
                    Runs::AnyTimes
                };
                statement.parts(&mut |part| match part {
                    Part::Expr(e) => self.expr(e, if looped { Runs::AnyTimes } else { runs }),
                    Part::Block(b) => {
                        self.block(b, inner);
                        leaves |= super::returns(b);
                    }
                });
            }
            runs = runs.when(!leaves);
        }
    }

    /// An `if`: a later condition is only asked after the others failed, unless the types say that they do. Whether
    /// some part of it that may run leaves the block is returned.
    fn conditional(
        &mut self,
        arms: &[(Expr, Block)],
        otherwise: Option<&Block>,
        mut runs: Runs,
    ) -> bool {
        let mut leaves = false;
        for (condition, body) in arms {
            self.expr(condition, runs);
            let tested = &self.flow.types[condition.id];
            let (holds, fails) = (tested.has(!(NIL | FALSE)), tested.has(NIL | FALSE));
            if holds {
                self.block(body, runs.when(!fails));
                leaves |= super::returns(body);
            }
            if holds && !fails {
                return leaves;
            }
            runs = runs.when(!holds);
        }
        if let Some(body) = otherwise {
            self.block(body, runs);
            leaves |= super::returns(body);
        }
        leaves
    }

    fn expr(&mut self, e: &Expr, runs: Runs) {
        if let Kind::And(a, b) | Kind::Or(a, b) = &e.kind {
            self.expr(a, runs);
            self.expr(b, runs.when(false));
        } else {
            e.children(&mut |child| self.expr(child, runs));
        }
        self.now += 1;
        for (f, direct) in self.calls.get(&e.id).cloned().unwrap_or_default() {
            if self.flow.infos[f].once && !self.order.in_order[f] {
                self.run(f, runs.when(direct));
            }
            self.order.first[f] = self.order.first[f].min(self.now);
        }
        self.now += 1;
        self.order.times.insert(e.id, (self.now, runs));
    }
}
