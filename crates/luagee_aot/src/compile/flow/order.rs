//! When things run: the main chunk and the modules it loads execute once, from top to bottom.
//!
//! A function defined at the top of a module runs only after the first statement that can call it. So a method stored
//! by an earlier statement is there whenever the function reads it: no check for nil, and a call through the field is
//! a direct call.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap};
use std::rc::Rc;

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
    /// The places some code found to be set by then, or not to be: it goes by that.
    relied: Rc<RefCell<BTreeSet<LocId>>>,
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
    callees: Vec<Vec<FuncId>>,
    now: usize,
    order: Order,
    /// Functions whose first run may come from another place than the walk's first.
    untimed: Vec<bool>,
    /// When code that runs once makes each function, and when it lets strangers run.
    made: Vec<usize>,
    strange: Vec<usize>,
}

impl Order {
    pub fn find(flow: &Flow<'_>) -> Order {
        let count = flow.infos.len();
        let mut calls: HashMap<usize, Vec<(FuncId, bool)>> = HashMap::default();
        let mut callees: Vec<Vec<FuncId>> = vec![Vec::new(); count];
        for (f, info) in flow.infos.iter().enumerate() {
            for caller in &info.callers {
                calls
                    .entry(caller.site)
                    .or_default()
                    .push((f, caller.direct));
                callees[caller.func].push(f);
            }
        }
        let mut clock = Clock {
            flow,
            calls,
            callees,
            now: 0,
            untimed: untimed(flow),
            made: vec![NEVER; count],
            strange: Vec::new(),
            order: Order {
                times: HashMap::default(),
                first: vec![NEVER; count],
                in_order: vec![false; count],
                set: vec![NEVER; flow.locs.len()],
                written: vec![NEVER; flow.locs.len()],
                relied: flow.order.relied.clone(),
            },
        };
        clock.run(flow.main, Runs::Surely);
        let strangers = Strangers::new(flow, clock.made, clock.strange, &clock.order);
        let mut order = clock.order;
        order.spread(flow, strangers);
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
    fn spread(&mut self, flow: &Flow<'_>, mut strangers: Strangers) {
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
        for f in 0..self.first.len() {
            strangers.make(f, strangers.made[f], &mut self.first, &mut next);
        }
        while let Some(Reverse((time, f))) = next.pop() {
            for &callee in &callees[f] {
                if time < self.first[callee] {
                    self.first[callee] = time;
                    next.push(Reverse((time, callee)));
                }
            }
            strangers.run(f, time, &mut self.first, &mut next);
        }
    }

    /// Whether a place was written before `site` in `f` reads it, which goes by that from now on.
    pub fn is_set(&self, f: FuncId, site: usize, loc: LocId) -> bool {
        let is_set = self.is_written(f, site, loc);
        if is_set {
            self.rely_on(loc);
        }
        is_set
    }

    pub(super) fn rely_on(&self, loc: LocId) {
        self.relied.borrow_mut().insert(loc);
    }

    /// The same for one that only asks.
    pub(super) fn is_written(&self, f: FuncId, site: usize, loc: LocId) -> bool {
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

    /// Whether some code goes by the time a place is set at.
    pub fn is_relied_on(&self, loc: LocId) -> bool {
        self.relied.borrow().contains(&loc)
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

/// What strangers may call, and from when on: any function, from the first time they run after it is made. A branch the
/// program never takes may give them one, or a look at the calls under way.
struct Strangers {
    /// When each function is made; not known yet, or not at all, if never.
    made: Vec<usize>,
    /// When code that runs once lets them run, in order.
    times: Vec<usize>,
    /// The functions that each function makes, where that is not done once.
    makes: Vec<Vec<FuncId>>,
    /// The functions besides in which they may run, and when the first of those can be called.
    hosts: Vec<bool>,
    anywhere: usize,
}

type Next = BinaryHeap<Reverse<(usize, FuncId)>>;

impl Strangers {
    fn new(flow: &Flow<'_>, mut made: Vec<usize>, times: Vec<usize>, order: &Order) -> Strangers {
        let count = flow.infos.len();
        let mut strangers = Strangers {
            made: Vec::new(),
            times,
            makes: vec![Vec::new(); count],
            hosts: vec![false; count],
            anywhere: NEVER,
        };
        let Some(known) = &flow.strangers else {
            strangers.made = vec![NEVER; count];
            return strangers;
        };
        if known.hosted {
            // The program may end early, with an error, and its host goes on.
            strangers.anywhere = 0;
        }
        for (f, func) in flow.hir.funcs.iter().enumerate() {
            if made[f] == NEVER {
                match func.parent {
                    Some(parent) => strangers.makes[parent].push(f),
                    // A chunk is there from the start.
                    None => made[f] = 0,
                }
            }
            if flow.infos[f].reached && !order.in_order[f] {
                strangers.hosts[f] = func.body.has_any(&known.sites);
            }
        }
        strangers.made = made;
        strangers
    }

    /// A function is made that they may call.
    fn make(&self, f: FuncId, at: usize, first: &mut [usize], next: &mut Next) {
        if at == NEVER {
            return;
        }
        let after = self.times.partition_point(|time| *time <= at);
        let after = self.times.get(after).copied().unwrap_or(NEVER);
        let time = after.min(self.anywhere.max(at));
        if time < first[f] {
            first[f] = time;
            next.push(Reverse((time, f)));
        }
    }

    /// A function can run from some time on, the earliest that is left.
    fn run(&mut self, f: FuncId, time: usize, first: &mut [usize], next: &mut Next) {
        for made in std::mem::take(&mut self.makes[f]) {
            self.made[made] = time;
            self.make(made, time, first, next);
        }
        if self.hosts[f] && time < self.anywhere {
            self.anywhere = time;
            for f in 0..self.made.len() {
                self.make(f, self.made[f], first, next);
            }
        }
    }
}

/// The functions that run once but not in the order of the walk: something that runs any number of times calls them too.
fn untimed(flow: &Flow<'_>) -> Vec<bool> {
    let mut untimed: Vec<bool> = flow.infos.iter().map(|info| !info.once).collect();
    let calls = |f: FuncId| flow.infos[f].callers.iter().map(|caller| caller.func);
    let mut changed = true;
    while changed {
        changed = false;
        for f in 0..untimed.len() {
            if !untimed[f] && f != flow.main && calls(f).any(|g| untimed[g]) {
                untimed[f] = true;
                changed = true;
            }
        }
    }
    untimed
}

impl Clock<'_, '_> {
    /// Marks `root` and any not-yet-ordered transitive callees as untimed so a later call cannot pin them too late.
    fn mark_untimed(&mut self, root: FuncId) {
        let mut stack = vec![root];
        while let Some(f) = stack.pop() {
            if !self.untimed[f] && !self.order.in_order[f] {
                self.untimed[f] = true;
                stack.extend(self.callees[f].iter().copied());
            }
        }
    }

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
        arms: &[(Expr, Block, u32)],
        otherwise: Option<&Block>,
        mut runs: Runs,
    ) -> bool {
        let mut leaves = false;
        for (condition, body, _) in arms {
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
        if let Kind::And(a, b, _) | Kind::Or(a, b, _) = &e.kind {
            self.expr(a, runs);
            self.expr(b, runs.when(false));
        } else {
            e.children(&mut |child| self.expr(child, runs));
        }
        self.now += 1;
        if let Kind::Func(f) = e.kind {
            self.made[f] = self.made[f].min(self.now);
        }
        let strangers = self.flow.strangers.as_ref();
        if strangers.is_some_and(|strangers| strangers.sites.contains(&e.id)) {
            self.strange.push(self.now);
        }
        for (f, direct) in self.calls.get(&e.id).cloned().unwrap_or_default() {
            if self.flow.infos[f].once && !self.order.in_order[f] && !self.untimed[f] {
                let callers = &self.flow.infos[f].callers;
                let sole = callers.len() == 1 && !callers[0].tolerant;
                if sole || (direct && runs == Runs::Surely) {
                    self.run(f, runs.when(direct));
                } else {
                    self.mark_untimed(f);
                }
            }
            self.order.first[f] = self.order.first[f].min(self.now);
        }
        self.now += 1;
        self.order.times.insert(e.id, (self.now, runs));
    }
}
