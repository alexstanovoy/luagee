//! Each function once more, for the evaluator.
//!
//! That keeps a function's variables and operands on a stack, so what lies there is known at each instruction. For every
//! operation in which strangers may run it is noted: [`super::exits`] is about compiled code that is left after one.

use super::super::flow::Many;
use super::super::hir::{BinOp, Block, Expr, Field, FuncId, Kind, Name, Stat, VarId};
use super::super::map::HashMap;
use super::super::plan::{Ret, Store};
use super::super::ty::{BUILTIN, NIL, Ty};
use super::exits::{Exit, Exits, Slot, Step};
use super::{Emit, fuel};
use crate::rt::dynamic::own::Code;
use crate::rt::dynamic::unit::{Capture, Form, Made, Op, Other, Part, Place, Target, Want, Whose};
use crate::rt::{self, Site, Value, lib};

/// What compiled code does instead of calling a loader.
pub(super) enum Known {
    /// It has the functions of the texts that may be given, or runs them.
    Chunks { all: Vec<Chunk>, runs: bool },
    /// It asks for one of the program's modules, or runs its function.
    Module(Name, u32),
}

/// A source, or the name of a file, and the function that is, or what is wrong with it.
pub(super) type Chunk = (Name, Result<FuncId, String>);

#[derive(Default)]
struct Label {
    /// Where it is, once that is known, and how much lies on the stack there.
    at: Option<(Target, Place)>,
    /// The number of the loop it begins.
    id: usize,
    /// The jumps to it: a [`Op::Cut`] and a [`Op::Jump`] each.
    jumps: Vec<usize>,
}

/// A function on its way to instructions.
struct Lower<'e, 'a, 'f> {
    emit: &'e mut Emit<'a, 'f>,
    f: FuncId,
    code: Code,
    slots: Vec<Slot>,
    steps: HashMap<Step, Exit>,
    /// All it captures: what compiled code does first.
    captured: Vec<VarId>,
    places: HashMap<VarId, Place>,
    constants: HashMap<u64, u32>,
    /// The loops under way: how much lay on the stack before each, and the jumps out of it.
    loops: Vec<(Place, Vec<usize>)>,
    labels: HashMap<usize, Label>,
    /// The constructor under way is a part of one made of data.
    data: bool,
    /// Where the variables are that are set now.
    line: u32,
}

impl<'a, 'f> Emit<'a, 'f> {
    /// The instructions of a function, and where it can be left.
    pub(super) fn lower(&mut self, f: FuncId) -> (Code, Exits) {
        self.cur = f;
        let func = &self.flow.hir.funcs[f];
        let captured = self.all_captured(f);
        let mut lower = Lower {
            emit: self,
            f,
            code: Code {
                params: func.params.len() as u32,
                vararg: func.vararg,
                ..Code::default()
            },
            slots: Vec::new(),
            steps: HashMap::default(),
            captured,
            places: HashMap::default(),
            constants: HashMap::default(),
            loops: Vec::new(),
            labels: HashMap::default(),
            data: false,
            line: func.line,
        };
        lower.function();
        (lower.code, Exits::at(lower.steps))
    }

    /// The variables a function captures where it takes all along: first those it always does.
    fn all_captured(&self, f: FuncId) -> Vec<VarId> {
        let mut all = self.plan.funcs[f].ups.clone();
        for var in &self.flow.hir.funcs[f].captures {
            if !all.contains(var) && !self.plan.names_itself(self.flow, f, *var) {
                all.push(*var);
            }
        }
        all
    }
}

impl Lower<'_, '_, '_> {
    // --- instructions ---------------------------------------------------------------------------------------

    fn height(&self) -> Place {
        self.slots.len() as Place
    }

    fn here(&self) -> Target {
        self.code.ops.len() as Target
    }

    fn op(&mut self, op: Op) -> usize {
        self.code.ops.push((op, Site::default()));
        self.code.ops.len() - 1
    }

    /// One that can fail, whose operands are written so.
    fn op_at(&mut self, op: Op, line: u32, operands: &[&Expr]) -> usize {
        let names: Vec<Vec<u8>> = operands.iter().map(|e| self.emit.describe(e)).collect();
        self.op_at_names(op, line, &names)
    }

    fn op_at_names(&mut self, op: Op, line: u32, names: &[Vec<u8>]) -> usize {
        let (chunk, line, first, count) = self.emit.whereabouts(line, names);
        let site = Site {
            chunk: chunk as u32,
            line,
            names: (first as u32, count as u32),
        };
        self.code.ops.push((op, site));
        self.code.ops.len() - 1
    }

    /// Notes what lies on the stack where an operation has just given its results.
    fn step(&mut self, step: Step) {
        let exit = Exit {
            at: self.here(),
            frame: self.slots.clone(),
        };
        self.steps.insert(step, exit);
    }

    /// Leads a jump here.
    fn land(&mut self, jump: usize) {
        let here = self.here();
        self.lead(jump, here);
    }

    fn lead(&mut self, jump: usize, to: Target) {
        match &mut self.code.ops[jump].0 {
            Op::Jump(target)
            | Op::Unless(target)
            | Op::Decide(_, target)
            | Op::Sound(target)
            | Op::Count(_, target)
            | Op::Leave(_, target) => *target = to,
            op => unreachable!("{op:?} is no jump"),
        }
    }

    fn cut(&mut self, height: Place) {
        if self.height() > height {
            self.op(Op::Cut(height));
            self.slots.truncate(height as usize);
        }
    }

    fn pop(&mut self, count: usize) {
        self.slots.truncate(self.slots.len() - count);
    }

    /// The number of a constant string.
    fn text(&mut self, text: &[u8]) -> u32 {
        let value = self.emit.key_value(text);
        let next = self.code.constants.len() as u32;
        let number = *self.constants.entry(value.0).or_insert(next);
        if number == next {
            self.code.constants.push(value);
        }
        number
    }

    /// Pays for code, if the program counts fuel.
    fn burn(&mut self, work: u32) {
        if self.emit.options.fuel {
            self.op(Op::Burn(work));
        }
    }

    /// The end of a loop's round.
    fn round(&mut self, id: usize, work: u32) {
        self.burn(work);
        if self.emit.plan.polls.contains(&id) {
            self.op(Op::Poll);
        }
    }

    // --- variables ------------------------------------------------------------------------------------------

    /// Where the function finds a variable: among its own, or among what it captured.
    fn find(&self, var: VarId) -> Capture {
        if self.emit.plan.names_itself(self.emit.flow, self.f, var) {
            return Capture::Me;
        }
        if let Some(place) = self.places.get(&var) {
            return Capture::Local(*place);
        }
        let at = self.captured.iter().position(|own| *own == var);
        Capture::Captured(at.map_or(0, |at| at as u32))
    }

    fn variable(&mut self, var: VarId) {
        let plan = &self.emit.plan.vars[var];
        let at = self.find(var);
        let op = match (at, plan.store) {
            (Capture::Me, _) => Op::Me,
            (_, Store::Static(k)) => Op::Static(k as u32, at),
            (Capture::Local(place), _) => Op::Local(place),
            (Capture::Captured(i), _) if plan.known => Op::Fixed(self.constant(var), i),
            (Capture::Captured(i), _) => Op::Captured(i),
        };
        self.op(op);
    }

    /// The value of a variable all code knows.
    fn constant(&self, var: VarId) -> Value {
        let ty = &self.emit.plan.vars[var].ty;
        self.emit.plan.constant(ty).unwrap_or(rt::NIL)
    }

    /// Makes a variable of what lies at a place.
    fn declare(&mut self, var: VarId, place: Place) {
        self.places.insert(var, place);
        self.slots[place as usize] = Slot::Var(var);
        let own = &self.emit.flow.hir.vars[var];
        if !own.captured {
            return;
        }
        let (store, known) = (
            self.emit.plan.vars[var].store,
            self.emit.plan.vars[var].known,
        );
        self.op(Op::Local(place));
        if !own.starts_nil {
            self.op_at(Op::Check(var as u32, Whose::Own), self.line, &[]);
            if known {
                self.op(Op::Expect(self.constant(var)));
            }
        }
        if let Store::Static(k) = store {
            self.op(Op::SetStatic(k as u32, Capture::Local(place)));
            return;
        }
        self.op(Op::Cut(self.height()));
        if store == Store::Cell {
            self.op(Op::Share(place));
        }
    }

    /// Sets a variable to the value on top.
    fn set(&mut self, var: VarId) {
        let plan = &self.emit.plan.vars[var];
        let (store, at) = (plan.store, self.find(var));
        if self.emit.flow.hir.vars[var].captured {
            let whose = match at {
                Capture::Local(_) => Whose::Own,
                _ => Whose::Captured,
            };
            self.op_at(Op::Check(var as u32, whose), self.line, &[]);
        }
        self.op(match (at, store) {
            (_, Store::Static(k)) => Op::SetStatic(k as u32, at),
            (Capture::Local(place), _) => Op::SetLocal(place),
            (Capture::Captured(i), _) => Op::SetCaptured(i),
            (Capture::Me, _) => unreachable!("a name that is set is a variable"),
        });
        self.pop(1);
    }

    /// The number of a function among those made here.
    fn made(&mut self, g: FuncId) -> u32 {
        let (flow, plan) = (self.emit.flow, self.emit.plan);
        let all = self.emit.all_captured(g);
        let held = plan.funcs[g].ups.len();
        let other = |lower: &Self, var: VarId| {
            let own = &plan.vars[var];
            match own.store {
                Store::Static(_) => Other::Static(lower.find(var)),
                _ if own.known => Other::Known(lower.find(var), lower.constant(var)),
                store => unreachable!("compiled code captures a variable in a {store:?} place"),
            }
        };
        let made = Made {
            function: g as u32,
            index: plan.funcs[g].index.map(|index| index as u32),
            held: all[..held].iter().map(|var| self.find(*var)).collect(),
            others: all[held..].iter().map(|var| other(self, *var)).collect(),
        };
        debug_assert!(
            flow.hir.funcs[g]
                .parent
                .is_none_or(|parent| parent == self.f)
        );
        self.code.made.push(made);
        self.code.made.len() as u32 - 1
    }

    // --- functions and blocks -------------------------------------------------------------------------------

    fn function(&mut self) {
        let (flow, plan) = (self.emit.flow, self.emit.plan);
        let func = &flow.hir.funcs[self.f];
        self.slots
            .extend(func.params.iter().map(|param| Slot::Var(*param)));
        self.slots.push(Slot::Me);
        if plan.funcs[self.f].recursive && plan.funcs[self.f].allocates {
            self.op(Op::Poll);
        }
        for (i, param) in func.params.iter().enumerate() {
            self.declare(*param, i as Place);
        }
        self.burn(fuel::block(&func.body));
        self.statements(&func.body, false);
        self.give(&[]);
    }

    fn block(&mut self, block: &Block) {
        let height = self.height();
        self.statements(block, false);
        self.cut(height);
    }

    /// `tested`: what comes after them still sees their variables.
    fn statements(&mut self, block: &Block, tested: bool) {
        let base = self.height();
        let is_label = |statement: &&Stat| matches!(statement, Stat::Label { .. });
        let labels = block.statements.iter().rev().take_while(is_label).count();
        let last = block.statements.len() - labels;
        for (i, statement) in block.statements.iter().enumerate() {
            if let Stat::Label { label, id } = statement {
                // A label at the end of its block is outside of the variables declared before it.
                if i >= last && !tested {
                    self.cut(base);
                }
                self.label(*label, *id);
                continue;
            }
            self.statement(statement);
        }
    }

    fn label(&mut self, label: usize, id: usize) {
        let at = (self.here(), self.height());
        let own = self.labels.entry(label).or_default();
        (own.at, own.id) = (Some(at), id);
        for jump in std::mem::take(&mut own.jumps) {
            self.arrive(jump, at);
        }
    }

    fn arrive(&mut self, jump: usize, (target, height): (Target, Place)) {
        self.code.ops[jump].0 = Op::Cut(height);
        self.lead(jump + 1, target);
    }

    fn goto(&mut self, label: usize) {
        let own = self.labels.entry(label).or_default();
        let (at, id) = (own.at, own.id);
        if at.is_some() {
            self.round(id, 1);
        }
        let jump = self.op(Op::Cut(self.height()));
        self.op(Op::Jump(0));
        match at {
            Some(at) => self.arrive(jump, at),
            None => self.labels.entry(label).or_default().jumps.push(jump),
        }
    }

    fn enter_loop(&mut self) {
        self.loops.push((self.height(), Vec::new()));
    }

    fn leave_loop(&mut self) {
        let (_, jumps) = self.loops.pop().expect("a loop is open");
        jumps.into_iter().for_each(|jump| self.land(jump));
    }

    fn statement(&mut self, statement: &Stat) {
        match statement {
            Stat::Call(call) => {
                let skips = self.emit.is_tested() && self.emit.is_pure(call);
                let sound = skips.then(|| self.op(Op::Sound(0)));
                self.call(call, Want::Exactly(0));
                sound.into_iter().for_each(|sound| self.land(sound));
            }
            Stat::Local { vars, values } => self.local(vars, values),
            Stat::Assign {
                targets,
                values,
                line,
            } => self.assign(targets, values, *line),
            Stat::Do(body) => self.block(body),
            Stat::While {
                condition,
                body,
                id,
            } => {
                let head = self.here();
                self.enter_loop();
                self.expr(condition);
                let end = self.op(Op::Unless(0));
                self.pop(1);
                self.block(body);
                self.round(*id, 1 + fuel::expression(condition) + fuel::block(body));
                self.op(Op::Jump(head));
                self.land(end);
                self.leave_loop();
            }
            Stat::Repeat {
                body,
                condition,
                id,
            } => self.repeat(body, condition, *id),
            Stat::If { arms, otherwise } => self.conditional(arms, otherwise.as_ref()),
            Stat::NumericFor {
                var,
                range,
                body,
                line,
                id,
            } => self.numeric_for(*var, range, body, (*line, *id)),
            Stat::GenericFor {
                vars,
                values,
                body,
                line,
                step,
                id,
            } => self.generic_for(vars, values, body, (*line, *step, *id)),
            Stat::Return(values, _) => self.give(values),
            Stat::Break => {
                let under = self.loops.last().map_or(0, |(height, _)| *height);
                self.op(Op::Cut(under));
                let jump = self.op(Op::Jump(0));
                self.loops.last_mut().expect("a loop is open").1.push(jump);
            }
            Stat::Goto(label) => self.goto(*label),
            Stat::Label { .. } => unreachable!("the block's own"),
        }
    }

    fn local(&mut self, vars: &[VarId], values: &[Expr]) {
        let (flow, first) = (self.emit.flow, self.height());
        self.line = values.last().map_or(self.line, |value| value.line);
        if self.captures_itself(vars, values) {
            // The variable is there before the function that captures it.
            self.op(Op::Constant(rt::NIL));
            self.slots.push(Slot::Var(vars[0]));
            self.places.insert(vars[0], first);
            if self.emit.plan.vars[vars[0]].store == Store::Cell {
                self.op(Op::Share(first));
            }
            self.expr(&values[0]);
            self.set(vars[0]);
            return;
        }
        self.values(values, vars.len() as u32);
        let replaced = |var: &VarId| {
            let old = flow.hir.vars[*var].replaces;
            old.and_then(|old| self.places.get(&old).copied())
        };
        let places: Option<Vec<Place>> = vars.iter().map(replaced).collect();
        if let Some(places) = places {
            // An assignment: the variables stay where they are.
            for (var, place) in vars.iter().zip(places).rev() {
                self.op(Op::SetLocal(place));
                self.pop(1);
                self.declare(*var, place);
            }
            return;
        }
        for (i, var) in vars.iter().enumerate() {
            self.declare(*var, first + i as Place);
        }
    }

    /// Whether a statement is a local function that finds itself in a variable, which something else may set.
    fn captures_itself(&self, vars: &[VarId], values: &[Expr]) -> bool {
        let ([var], [value]) = (vars, values) else {
            return false;
        };
        let Kind::Func(g) = value.kind else {
            return false;
        };
        let (flow, plan) = (self.emit.flow, self.emit.plan);
        let func = &flow.hir.funcs[g];
        func.own_name == Some(*var)
            && func.captures.contains(var)
            && !plan.names_itself(flow, g, *var)
    }

    fn repeat(&mut self, body: &Block, condition: &Expr, id: usize) {
        let (head, height) = (self.here(), self.height());
        self.enter_loop();
        self.statements(body, true);
        self.expr(condition);
        let again = self.op(Op::Unless(0));
        self.pop(1);
        let inside = self.slots.clone();
        self.cut(height);
        let end = self.op(Op::Jump(0));
        self.land(again);
        self.slots = inside;
        self.round(id, 1 + fuel::expression(condition) + fuel::block(body));
        self.cut(height);
        self.op(Op::Jump(head));
        self.land(end);
        self.leave_loop();
    }

    fn conditional(&mut self, arms: &[(Expr, Block)], otherwise: Option<&Block>) {
        let mut ends = Vec::new();
        for (i, (condition, body)) in arms.iter().enumerate() {
            self.expr(condition);
            let next = self.op(Op::Unless(0));
            self.pop(1);
            self.block(body);
            if i + 1 < arms.len() || otherwise.is_some() {
                ends.push(self.op(Op::Jump(0)));
            }
            self.land(next);
        }
        otherwise.into_iter().for_each(|body| self.block(body));
        ends.into_iter().for_each(|end| self.land(end));
    }

    fn numeric_for(&mut self, var: VarId, range: &[Expr], body: &Block, (line, id): (u32, usize)) {
        let first = self.height();
        self.line = line;
        self.enter_loop();
        range.iter().for_each(|e| self.expr(e));
        if range.len() == 2 {
            self.op(Op::Constant(Value::int(1)));
        }
        self.slots.truncate(first as usize);
        self.slots.extend((0..3).map(|i| Slot::Control(id, i)));
        let count = self.op_at(Op::Count(first, 0), line, &[]);
        let head = self.here();
        self.op(Op::Local(first));
        self.slots.push(Slot::Nothing);
        self.declare(var, first + 3);
        self.statements(body, false);
        self.cut(first + 3);
        self.round(id, 1 + fuel::block(body));
        self.op(Op::Again(first, head));
        self.land(count);
        self.leave_loop();
        self.cut(first);
    }

    fn generic_for(
        &mut self,
        vars: &[VarId],
        values: &[Expr],
        body: &Block,
        (line, step, id): (u32, usize, usize),
    ) {
        let first = self.height();
        self.line = line;
        self.enter_loop();
        self.values(values, 3);
        self.slots.truncate(first as usize);
        self.slots.extend((0..3).map(|i| Slot::Control(id, i)));
        let head = self.here();
        let called: Vec<&Expr> = values.first().into_iter().collect();
        self.op_at(Op::Step(first, vars.len() as u32), line, &called);
        self.step(Step::Value(step));
        self.slots.extend(vars.iter().map(|_| Slot::Nothing));
        let leave = self.op(Op::Leave(first, 0));
        for (i, var) in vars.iter().enumerate() {
            self.declare(*var, first + 3 + i as Place);
        }
        self.statements(body, false);
        self.cut(first + 3);
        self.round(id, 1 + fuel::block(body));
        self.op(Op::Jump(head));
        self.land(leave);
        self.leave_loop();
        self.cut(first);
    }

    /// `return ...`: a call that is all there is takes the function's place.
    fn give(&mut self, values: &[Expr]) {
        let first = self.height();
        if let [call] = values
            && let Kind::Call(..) | Kind::Method(..) = call.kind
        {
            self.call_out(call, Want::All, true);
            return;
        }
        self.all(values);
        let plan = &self.emit.plan.funcs[self.f];
        if plan.recursive && plan.writes {
            self.op(Op::Poll);
        }
        self.op(Op::Return(first));
        self.slots.truncate(first as usize);
    }

    /// Targets are evaluated first, then values; the stores go right to left.
    fn assign(&mut self, targets: &[Expr], values: &[Expr], line: u32) {
        let id = values.last().map_or(usize::MAX, |value| value.id);
        if let ([target], [value]) = (targets, values)
            && let Kind::Var(_) | Kind::Global(_) = target.kind
        {
            self.expr(value);
            self.store_name(target, (line, id, 0));
            return;
        }
        let first = self.height();
        let mut places = Vec::new();
        for target in targets {
            places.push(self.height());
            if let Kind::Index(object, key) = &target.kind {
                self.expr(object);
                self.expr(key);
            }
        }
        let is_literal = |e: &Expr| {
            matches!(
                e.kind,
                Kind::Nil | Kind::Bool(_) | Kind::Num(_) | Kind::Str(_)
            )
        };
        let computed = targets.len() > 1 || !values.first().is_some_and(is_literal);
        let given = self.height();
        self.values(values, targets.len() as u32);
        for (i, (target, place)) in targets.iter().zip(places).enumerate().rev() {
            let value = given + i as Place;
            let Kind::Index(object, key) = &target.kind else {
                self.op(Op::Local(value));
                self.slots.push(self.slots[value as usize]);
                self.store_name(target, (line, id, i));
                continue;
            };
            let named = matches!(key.kind, Kind::Str(_)) && computed;
            let names = match named {
                true => vec![&**object],
                false => vec![&**object, &**object],
            };
            self.op_at(Op::Store(place, value), line, &names);
            self.step(Step::Store(id, i));
        }
        self.cut(first);
    }

    fn store_name(&mut self, target: &Expr, (line, id, i): (u32, usize, usize)) {
        match &target.kind {
            Kind::Var(var) => {
                self.line = line;
                self.set(*var);
            }
            Kind::Global(name) => {
                let name = self.text(name);
                self.op_at(Op::SetGlobal(name), line, &[]);
                self.pop(1);
                self.step(Step::Store(id, i));
            }
            _ => unreachable!("the parser accepts no other target"),
        }
    }

    // --- lists ----------------------------------------------------------------------------------------------

    /// Exactly so many values of a list.
    fn values(&mut self, values: &[Expr], count: u32) {
        let first = self.height();
        for (i, value) in values.iter().enumerate() {
            let missing = (first + count).saturating_sub(self.height());
            if i + 1 == values.len() && value.is_multi() {
                self.list(value, Want::Exactly(missing));
            } else {
                self.expr(value);
            }
        }
        if self.height() - first != count {
            self.op(Op::Adjust(first, count));
            self.slots.resize((first + count) as usize, Slot::Nothing);
        }
    }

    /// All values of a list: how many that is may only show when it runs.
    fn all(&mut self, values: &[Expr]) {
        for (i, value) in values.iter().enumerate() {
            if i + 1 == values.len() && value.is_multi() {
                self.list(value, Want::All);
            } else {
                self.expr(value);
            }
        }
    }

    fn list(&mut self, e: &Expr, want: Want) {
        if let Kind::Dots = e.kind {
            self.op(Op::Rest(want));
            self.wanted(e, want);
        } else {
            self.call(e, want);
        }
    }

    /// The values of an expression lie on the stack now; an open list is what is above all that is noted.
    fn wanted(&mut self, e: &Expr, want: Want) {
        if let Want::Exactly(count) = want {
            let values = (0..count as usize).map(|i| Slot::Value(e.id, i));
            self.slots.extend(values);
        }
    }

    fn call(&mut self, e: &Expr, want: Want) {
        let known = self.known(e).filter(|_| want == Want::Exactly(1));
        self.either(known, |lower| lower.call_out(e, want, false));
    }

    /// Takes the value compiled code knows, as long as that is true; else does what gives it.
    fn either(&mut self, known: Option<Op>, usual: impl FnOnce(&mut Self)) {
        let Some(known) = known else {
            return usual(self);
        };
        let sound = self.op(Op::Sound(0));
        usual(self);
        let end = self.op(Op::Jump(0));
        self.land(sound);
        self.op(known);
        self.land(end);
    }

    /// Calls what is called: `last` is all a function still does.
    fn call_out(&mut self, e: &Expr, want: Want, last: bool) {
        let (flow, at) = (self.emit.flow, self.height());
        let (callee, named) = match &e.kind {
            Kind::Call(callee, args) => {
                self.expr(callee);
                self.all(args);
                (self.emit.ty(callee).clone(), self.emit.describe(callee))
            }
            Kind::Method(object, name, args) => {
                self.expr(object);
                let text = self.text(name);
                self.op_at(Op::Method(text), e.line, &[object]);
                self.step(Step::Lookup(e.id));
                self.slots.insert(at as usize, Slot::Method(e.id));
                self.all(args);
                (
                    flow.callees.get(&e.id).cloned().unwrap_or_default(),
                    super::expr::method_name(name),
                )
            }
            _ => unreachable!("only calls are called"),
        };
        let known = self
            .emit
            .is_tested()
            .then(|| self.emit.chunks_of(e))
            .flatten();
        let sound = known.as_ref().map(|_| self.op(Op::Sound(0)));
        self.announce(e, &callee);
        let call = if last {
            Op::Tail(at)
        } else {
            Op::Call(at, want)
        };
        self.op_at_names(call, e.line, &[named]);
        self.slots.truncate(at as usize);
        self.step(Step::Value(e.id));
        if let (Some(known), Some(sound)) = (known, sound) {
            let end = self.op(Op::Jump(0));
            self.land(sound);
            self.load(e, known, (at, want), call);
            if last {
                self.op(Op::Return(at));
            }
            self.land(end);
        }
        self.wanted(e, want);
    }

    /// Says what compiled code knows of a call: the class of what the library makes in it, or that it is the only one of
    /// a function.
    fn announce(&mut self, e: &Expr, callee: &Ty) {
        let library = callee.single().and_then(|f| f.checked_sub(BUILTIN));
        if let (Some(f), Some(number)) = (library, self.emit.told_class(e.id, callee)) {
            self.op(Op::Tell(number as u32, f));
        }
        let infos = &self.emit.flow.infos;
        let called = self.emit.plan.calls.get(&e.id).into_iter().flatten();
        let mut once = called.filter(|f| {
            let mut callers = infos[**f].callers.iter();
            infos[**f].once && callers.all(|caller| caller.site == e.id)
        });
        if let Some(f) = once.next() {
            self.op(Op::Once(*f as u32));
        }
    }

    // --- what compiled code knows ---------------------------------------------------------------------------

    /// The value of an expression that costs something, where compiled code has it without evaluating that.
    fn known(&mut self, e: &Expr) -> Option<Op> {
        if !self.emit.is_tested() || !costs(e) || self.emit.known(e).is_none() {
            return None;
        }
        let ty = self.emit.ty(e).clone();
        Some(match ty.one_string() {
            Some(text) => Op::Text(self.text(text)),
            None => Op::Constant(self.emit.plan.constant(&ty)?),
        })
    }

    /// Does what compiled code does instead of a call of a loader, whose arguments lie on the stack.
    fn load(&mut self, e: &Expr, known: Known, (at, want): (Place, Want), call: Op) {
        match known {
            Known::Module(name, function) => {
                self.op(Op::Cut(at));
                let name = self.text(&name);
                self.op_at(Op::Module(name, function), e.line, &[]);
            }
            Known::Chunks { all, runs } => self.choose(e, &all, runs, (at, call)),
        }
        if let Want::Exactly(count) = want {
            self.op(Op::Adjust(at, count));
        }
    }

    /// Makes the function of the text that is the first argument; `runs`: and calls it. Any other text is for `call`.
    fn choose(&mut self, e: &Expr, all: &[Chunk], runs: bool, (at, call): (Place, Op)) {
        let mut ends = Vec::new();
        for (text, made) in all {
            let next = (all.len() > 1).then(|| {
                let text = self.text(text);
                self.op(Op::Local(at + 1));
                self.op(Op::Text(text));
                self.op_at(Op::Equal, e.line, &[]);
                self.op(Op::Unless(0))
            });
            self.op(Op::Cut(at));
            match made {
                Ok(f) => {
                    let made = self.made(*f);
                    self.op(Op::Function(made));
                }
                Err(message) => {
                    let message = self.text(message.as_bytes());
                    self.op(Op::Constant(rt::NIL));
                    self.op(Op::Text(message));
                }
            }
            if let (Ok(f), true) = (made, runs) {
                self.op(Op::Once(*f as u32));
                self.op_at(call, e.line, &[]);
            }
            ends.push(self.op(Op::Jump(0)));
            next.into_iter().for_each(|next| self.land(next));
        }
        if all.len() > 1 {
            // It is none of them.
            self.op_at(call, e.line, &[]);
        }
        ends.into_iter().for_each(|end| self.land(end));
    }

    // --- expressions ----------------------------------------------------------------------------------------

    /// The value of an expression, on top of the stack.
    fn expr(&mut self, e: &Expr) {
        if let Kind::Call(..) | Kind::Method(..) = e.kind {
            return self.call(e, Want::Exactly(1));
        }
        let known = self.known(e);
        self.either(known, |lower| lower.evaluate(e));
    }

    fn evaluate(&mut self, e: &Expr) {
        match &e.kind {
            Kind::Nil => _ = self.op(Op::Constant(rt::NIL)),
            Kind::Bool(b) => _ = self.op(Op::Constant(Value::bool(*b))),
            Kind::Num(n) => _ = self.op(Op::Constant(Value::canonical_num(*n))),
            Kind::Str(text) => {
                let number = self.text(text);
                self.op(Op::Text(number));
            }
            Kind::Dots => _ = self.op(Op::Rest(Want::Exactly(1))),
            Kind::Func(g) => {
                let number = self.made(*g);
                self.op(Op::Function(number));
            }
            Kind::Var(var) => self.variable(*var),
            Kind::One(inner) => {
                self.expr(inner);
                self.pop(1);
            }
            Kind::Call(..) | Kind::Method(..) => unreachable!("a call has a list"),
            Kind::Table(fields) => self.table(e, fields),
            Kind::And(a, b) | Kind::Or(a, b) => {
                self.expr(a);
                let end = self.op(Op::Decide(matches!(e.kind, Kind::Or(..)), 0));
                self.pop(1);
                self.expr(b);
                self.pop(1);
                self.land(end);
            }
            Kind::Not(a) => {
                self.expr(a);
                self.pop(1);
                self.op(Op::Not);
            }
            Kind::Global(_)
            | Kind::Index(..)
            | Kind::Binary(..)
            | Kind::Concat(_)
            | Kind::Neg(_)
            | Kind::Len(_) => self.operation(e),
        }
        self.slots.push(Slot::Value(e.id, 0));
    }

    /// One that may come to a metamethod.
    fn operation(&mut self, e: &Expr) {
        let (mut operands, mut negated) = (Vec::new(), false);
        e.children(&mut |child| operands.push(child));
        operands.iter().for_each(|operand| self.expr(operand));
        let less = |or_equal, swapped| Op::Less { or_equal, swapped };
        let (op, named) = match &e.kind {
            Kind::Global(name) => (Op::Global(self.text(name)), 0),
            Kind::Index(..) => (Op::Index, 1),
            Kind::Concat(parts) => (Op::Concat(parts.len() as u32), parts.len()),
            Kind::Neg(_) => (Op::Negate, 1),
            Kind::Len(_) => (Op::Length, 1),
            Kind::Binary(op, ..) => match op {
                BinOp::Eq => (Op::Equal, 0),
                BinOp::Ne => {
                    negated = true;
                    (Op::Equal, 0)
                }
                BinOp::Lt => (less(false, false), 0),
                BinOp::Le => (less(true, false), 0),
                BinOp::Gt => (less(false, true), 0),
                BinOp::Ge => (less(true, true), 0),
                BinOp::Add => (Op::Arithmetic(rt::Op::Add), 2),
                BinOp::Sub => (Op::Arithmetic(rt::Op::Sub), 2),
                BinOp::Mul => (Op::Arithmetic(rt::Op::Mul), 2),
                BinOp::Div => (Op::Arithmetic(rt::Op::Div), 2),
                BinOp::Mod => (Op::Arithmetic(rt::Op::Mod), 2),
                _ => (Op::Arithmetic(rt::Op::Pow), 2),
            },
            _ => unreachable!("no operation"),
        };
        self.op_at(op, e.line, &operands[..named]);
        self.pop(operands.len());
        self.step(Step::Value(e.id));
        if negated {
            self.op(Op::Not);
        }
    }

    fn table(&mut self, e: &Expr, fields: &[Field]) {
        let first = self.height();
        let data = self.data || self.emit.is_built(e, fields);
        let around = std::mem::replace(&mut self.data, data);
        let (mut parts, mut open) = (Vec::new(), false);
        for (i, field) in fields.iter().enumerate() {
            match field {
                Field::Item(value) if i + 1 == fields.len() && value.is_multi() => {
                    self.list(value, Want::All);
                    open = true;
                }
                Field::Item(value) => {
                    self.part(value);
                    parts.push(Part::Item);
                }
                Field::Keyed(key, value) => {
                    self.expr(key);
                    self.part(value);
                    let fits = match key.kind {
                        Kind::Num(n) => !n.is_nan(),
                        _ => matches!(key.kind, Kind::Str(_) | Kind::Bool(_)),
                    };
                    if !fits {
                        self.op_at(Op::Key, value.line, &[]);
                    }
                    parts.push(Part::Keyed);
                }
            }
        }
        self.data = around;
        let form = self.form(e, fields, parts, (open, data));
        self.code.forms.push(form);
        self.op_at(
            Op::Object(first, self.code.forms.len() as u32 - 1),
            e.line,
            &[],
        );
        self.slots.truncate(first as usize);
    }

    /// The value of a field. Only constructors right inside one made of data are part of that.
    fn part(&mut self, value: &Expr) {
        let data = self.data && matches!(value.kind, Kind::Table(_));
        let around = std::mem::replace(&mut self.data, data);
        self.expr(value);
        self.data = around;
    }

    /// The values of a call where compiled code takes them one by one.
    fn expected(&self, e: &Expr) -> Vec<Ty> {
        if matches!(e.kind, Kind::Dots) {
            return Vec::new();
        }
        let results = self.emit.flow.many.get(&e.id);
        let count = results.and_then(Many::exact).unwrap_or(0);
        let mut called = self.emit.plan.calls.get(&e.id).into_iter().flatten();
        let fixed = called.any(|f| matches!(self.emit.plan.funcs[*f].ret, Some(Ret::Fixed(_))));
        match results {
            Some(results) if count <= 4 || fixed => (0..count).map(|i| results.get(i)).collect(),
            _ => Vec::new(),
        }
    }

    fn form(
        &self,
        e: &Expr,
        fields: &[Field],
        parts: Vec<Part>,
        (open, data): (bool, bool),
    ) -> Form {
        let (emit, ty) = (&*self.emit, self.emit.ty(e));
        // Tables of code the program never gets to are of no class it knows.
        let class = emit.flow.classes_of(ty).first().copied();
        let plan = class.map(|class| &emit.plan.classes[class]);
        let items = parts.iter().filter(|part| **part == Part::Item).count();
        let values = fields.iter().filter_map(|field| match field {
            Field::Item(value) => Some(emit.ty(value).clone()),
            Field::Keyed(..) => None,
        });
        let last = match fields.last() {
            Some(Field::Item(last)) if open => self.expected(last),
            _ => Vec::new(),
        };
        let surely = |ty: &Ty| !ty.has(NIL) && !ty.is_bottom();
        let whole = match data {
            true => items,
            false => values.take(items).chain(last).take_while(surely).count(),
        };
        let keys = match plan.and_then(|plan| plan.slots.as_ref()) {
            Some(_) => 0,
            None => parts.len() - items,
        };
        Form {
            number: plan.map_or(0, |plan| plan.number() as u32),
            index: plan.and_then(|plan| plan.index).map(|index| index as u32),
            whole: whole as u32,
            keys: keys as u32,
            data,
            parts: parts.into(),
            open,
        }
    }
}

/// Whether the runtime counts anything for an expression.
fn costs(e: &Expr) -> bool {
    let makes = matches!(
        e.kind,
        Kind::Call(..) | Kind::Method(..) | Kind::Concat(_) | Kind::Table(_)
    );
    let mut costly = makes;
    e.children(&mut |child| costly |= costs(child));
    costly
}

impl Emit<'_, '_> {
    /// The class of the tables a call of a known function of the library makes; or that the function it makes is the
    /// program's own.
    pub(super) fn told_class(&self, id: usize, callee: &Ty) -> Option<usize> {
        self.flow.strangers.as_ref()?;
        let makes = |f: &u32| {
            let named = f
                .checked_sub(BUILTIN)
                .and_then(|f| lib::describe(Value::func(f)));
            matches!(named, Some(("coroutine", "wrap") | ("string", "gmatch")))
        };
        if self.flow.may_be_strange(callee) {
            return None;
        }
        if callee.functions().iter().any(makes) {
            return Some(1);
        }
        let class = self.flow.made_by_library(id)?;
        Some(self.plan.classes[class].number())
    }
}
