//! Runs the functions of a [`Unit`]: those that were loaded, and the program's own where their compiled code cannot.
//!
//! An [`Activation`] goes on until it has something called: a function, or a metamethod. Then it says so, and is told
//! what that gave. So it does not matter to it whether a coroutine is suspended meanwhile: [`enter`] calls as any
//! compiled function does, and [`enter_suspendable`] as the forms of those that may be suspended do.

use super::super::async_rt::{self, Body, Cx};
use super::super::call::{Args, Said, spill};
use super::super::error::{R, Site, Thrown};
use super::super::facts::Way;
use super::super::lib::{self, LOADED as MODULES, LOADING};
use super::super::share::Shared;
use super::super::{CALL, CALL_DEPTH, Func, NATIVE, NIL, STACK_LIMIT, Step, Tm, Value, Vm, num};
use super::unit::{Capture, Function, Op, Other, Place, Unit, Want, Whose};
use super::{Home, LOADED, Rest, unit_of};

/// What an activation asks for. What it is asked with stays in the activation: as a part of this it would be returned through
/// memory, and the processor waits for that on every call.
#[derive(Clone, Copy)]
enum Next {
    /// It is over, with `given.n` results where its arguments were.
    Returned,
    /// `called`, with what is `given`.
    Call,
    /// The same of a function whose compiled code can surely run.
    Compiled,
    /// `step`.
    Metamethod,
}

const _: () = assert!(size_of::<Next>() == 1);

/// What becomes of what that gives.
#[derive(Clone, Copy)]
enum After {
    Push,
    /// Whether it is true, or whether it is not.
    Test(bool),
    Nothing,
    /// It is the last of so many operands from here on that are still to be joined.
    Join(usize, usize),
    /// It goes to a place on the stack.
    Place(usize),
    /// Of a list, which goes where the function was, so many are wanted.
    Results(usize, Want),
    /// The list is what the activation gives itself, with whether a non-replacing tail native frame must be popped.
    Return(usize, bool),
    /// The same when the callee already placed its results at `self.home`.
    Tail,
}

struct Activation {
    unit: Shared<Unit>,
    /// Where the handle of the unit goes back to.
    unit_home: Home,
    /// Which of the unit's functions it is, and its next instruction.
    function: usize,
    at: usize,
    /// Where its variables begin.
    base: usize,
    /// Where its arguments were, and its results go.
    home: usize,
    /// The arguments beyond its parameters.
    rest: Args,
    depth: u32,
    stack_depth: u32,
    /// Packed `(lua_offset, stack_offset)` above `vm.x.resume_base` (for resyncing across coroutine yields).
    depth_offset: u64,
    after: After,
    /// What is asked for, or returned.
    called: Value,
    given: Args,
    step: Step,
    /// Of one of the program's own functions: the variables there is one of in the program are others here.
    fresh: bool,
    /// The same: a variable all code knows the value of has another. What is made from here on takes all it uses along.
    odd: bool,
    /// What calls it makes may suspend the coroutine they are in.
    suspends: bool,
    /// The class of what the next call makes, if it is of that function.
    told: (u32, Value),
}

/// Calls a function of a unit.
pub(super) fn enter(vm: &mut Vm, me: Value, a: Args) -> R<usize> {
    let (depth, stack_depth) = (vm.depth + CALL, vm.stack_depth + CALL);
    let activation = Activation::begin(vm, me, a, depth, stack_depth, Way::Evaluated)?;
    activation.finish_all(vm)
}

/// The same for one of the program's own.
pub(in super::super) fn evaluate(vm: &mut Vm, me: Value, a: Args, way: Way) -> R<usize> {
    let (depth, stack_depth) = (vm.depth + CALL, vm.stack_depth + CALL);
    let noted = vm.note_evaluated(me);
    let activation = Activation::begin(vm, me, a, depth, stack_depth, way)?;
    let count = activation.finish_all(vm)?;
    if noted {
        vm.trace_return();
    }
    Ok(count)
}

/// Goes on with a call of one, where its compiled code was left.
pub(super) fn go_on(vm: &mut Vm, rest: Rest) -> R<usize> {
    match Activation::go_on(vm, rest)? {
        Resumed::Continue(activation) => activation.finish_all(vm),
        Resumed::Returned(n) => Ok(n),
    }
}

/// The same in a coroutine, which may be suspended in what is called.
pub(super) fn enter_suspendable(cx: Cx, me: Value, a: Args) -> Body {
    evaluate_suspendable(cx, me, a, Way::Evaluated)
}

pub(in super::super) fn evaluate_suspendable(cx: Cx, me: Value, a: Args, way: Way) -> Body {
    Box::pin(async move {
        let (noted, begun) = cx.with(|vm| {
            let (depth, stack_depth) = (vm.depth + CALL, vm.stack_depth + CALL);
            let noted = vm.note_evaluated(me);
            (noted, Activation::begin(vm, me, a, depth, stack_depth, way))
        });
        let count = begun?.finish_all_suspendable(cx.clone()).await?;
        if noted {
            cx.with(Vm::trace_return);
        }
        Ok(count)
    })
}

pub(super) fn go_on_suspendable(cx: Cx, rest: Rest) -> Body {
    Box::pin(async move {
        match cx.with(|vm| Activation::go_on(vm, rest))? {
            Resumed::Continue(activation) => activation.finish_all_suspendable(cx).await,
            Resumed::Returned(n) => Ok(n),
        }
    })
}

/// Outcome of handing a left compiled frame over to the evaluator.
#[allow(
    clippy::large_enum_variant,
    reason = "one-shot handoff immediately unwrapped by go_on without heap allocation"
)]
enum Resumed {
    Continue(Activation),
    /// Left right after a tail call (`Op::Tail`): its results are already at `rest.base`.
    Returned(usize),
}

impl Activation {
    /// Runs to the end, with all that is called on the way.
    fn finish_all(mut self, vm: &mut Vm) -> R<usize> {
        let res = self.finish_all_inner(vm);
        if res.is_err() {
            vm.note_err_depth(u64::from(self.depth));
        }
        vm.keep_unit(self.unit, self.unit_home);
        res
    }

    fn finish_all_inner(&mut self, vm: &mut Vm) -> R<usize> {
        let mut next = self.run(vm)?;
        loop {
            next = match next {
                Next::Returned => return Ok(self.given.n),
                Next::Call => {
                    let given = vm.call_any(self.called, self.given);
                    self.returned(vm, given)?
                }
                Next::Compiled => {
                    let given = vm.call(self.called, self.given);
                    self.returned(vm, given)?
                }
                Next::Metamethod => {
                    let value = vm.finish(self.step, &self.site())?;
                    self.told(vm, value)?
                }
            }
        }
    }

    /// The same where the coroutine may be suspended in what is called.
    async fn finish_all_suspendable(mut self, cx: Cx) -> R<usize> {
        let res = self.finish_all_suspendable_inner(&cx).await;
        if res.is_err() || self.unit_home != Home::Nowhere {
            cx.with(|vm| {
                if res.is_err() {
                    let synced = vm.sync_resumed_depth(self.depth_offset);
                    vm.note_err_depth(synced);
                }
                vm.keep_unit(self.unit, self.unit_home);
            });
        }
        res
    }

    async fn finish_all_suspendable_inner(&mut self, cx: &Cx) -> R<usize> {
        self.suspends = true;
        let mut next = cx.with(|vm| self.run(vm))?;
        loop {
            next = match next {
                Next::Returned => return Ok(self.given.n),
                Next::Call => {
                    let given = async_rt::call_any(cx, self.called, self.given).await;
                    cx.with(|vm| {
                        let synced = vm.sync_resumed_depth(self.depth_offset);
                        self.depth = synced as u32;
                        self.stack_depth = (synced >> 32) as u32;
                        self.returned(vm, given)
                    })?
                }
                Next::Compiled => {
                    let given = async_rt::call(cx, self.called, self.given).await;
                    cx.with(|vm| {
                        let synced = vm.sync_resumed_depth(self.depth_offset);
                        self.depth = synced as u32;
                        self.stack_depth = (synced >> 32) as u32;
                        self.returned(vm, given)
                    })?
                }
                Next::Metamethod => {
                    let site = self.site();
                    let value = async_rt::finish(cx, self.step, &site).await?;
                    cx.with(|vm| {
                        let synced = vm.sync_resumed_depth(self.depth_offset);
                        self.depth = synced as u32;
                        self.stack_depth = (synced >> 32) as u32;
                        self.told(vm, value)
                    })?
                }
            }
        }
    }
}

impl Vm {
    /// Puts a value on top of the stack.
    fn push(&mut self, value: Value) -> R<()> {
        self.reserve(1)?;
        self.stack[self.top] = value;
        self.top += 1;
        Ok(())
    }

    fn pop(&mut self) -> Value {
        self.top -= 1;
        self.stack[self.top]
    }

    /// Makes a list on top of the stack one of so many values.
    fn adjust(&mut self, first: usize, count: usize) -> R<()> {
        let end = first + count;
        if end > self.top {
            self.reserve(end - self.top)?;
            self.stack[self.top..end].fill(NIL);
        }
        self.top = end;
        Ok(())
    }

    /// The value of a variable: what a function captured is in a cell of its own.
    fn variable(&self, value: Value) -> Value {
        if value.is_cell() {
            self.cells[value.at()]
        } else {
            value
        }
    }
}

impl Activation {
    /// Lays out a call's arguments as the function's variables. What it takes no parameter for stays below them.
    #[inline(always)]
    fn begin(
        vm: &mut Vm,
        me: Value,
        a: Args,
        depth: u32,
        stack_depth: u32,
        way: Way,
    ) -> R<Activation> {
        if depth > CALL_DEPTH || stack_depth > STACK_LIMIT || vm.stack_below_floor() {
            return Err(Thrown);
        }
        let (unit, unit_home, function) = unit_of(vm, me)?;
        let f = &unit.functions[function];
        let params = f.params as usize;
        let (base, rest) = if f.vararg {
            let given = a.n.min(params);
            let rest = Args {
                base: a.base + given,
                n: a.n - given,
            };
            vm.top = a.base + a.n;
            vm.reserve(params + 1)?;
            vm.stack.copy_within(a.base..a.base + given, vm.top);
            let base = vm.top;
            vm.top += given;
            (base, rest)
        } else {
            vm.top = a.base + a.n.min(params);
            (a.base, Args { base: 0, n: 0 })
        };
        vm.adjust(base, params)?;
        // It lives as long as it runs, whoever else lets it go.
        vm.push(me)?;
        let depth_offset = vm.resume_offset(u64::from(depth) | (u64::from(stack_depth) << 32));
        Ok(Activation {
            unit,
            unit_home,
            function,
            at: 0,
            base,
            home: a.base,
            rest,
            depth,
            stack_depth,
            depth_offset,
            after: After::Nothing,
            called: NIL,
            given: Args { base: 0, n: 0 },
            step: Step::Value(NIL),
            fresh: way == Way::Afresh,
            odd: false,
            suspends: false,
            told: (0, NIL),
        })
    }

    /// Takes a call over from compiled code. What it was left at has given its results: they lie on top of what the
    /// function holds, as they do after the instruction before the one to go on with.
    fn go_on(vm: &mut Vm, rest: Rest) -> R<Resumed> {
        let depth = rest.depth as u32;
        let stack_depth = (rest.depth >> 32) as u32;
        let depth_offset = vm.resume_offset(rest.depth);
        let activation = Activation {
            unit: vm.own_unit(rest.function)?,
            unit_home: Home::Own(rest.function),
            function: 0,
            at: rest.at as usize,
            base: rest.base,
            home: rest.base,
            rest: rest.extra,
            depth,
            stack_depth,
            depth_offset,
            after: After::Nothing,
            called: NIL,
            given: Args { base: 0, n: 0 },
            step: Step::Value(NIL),
            fresh: false,
            odd: false,
            suspends: false,
            told: (0, NIL),
        };
        let first = vm.top - rest.given;
        match activation.function().ops[activation.at - 1] {
            Op::Tail(_) => {
                vm.stack.copy_within(first..vm.top, rest.base);
                vm.keep_unit(activation.unit, activation.unit_home);
                return Ok(Resumed::Returned(rest.given));
            }
            Op::Call(_, Want::All) => {}
            Op::Call(_, Want::Exactly(count)) | Op::Step(_, count) => {
                vm.adjust(first, count as usize)?;
            }
            Op::Store(..) | Op::SetGlobal(_) => vm.top = first,
            Op::Method(_) => {
                vm.adjust(first, 1)?;
                vm.stack.swap(first - 1, first);
            }
            Op::Equal | Op::Less { .. } => {
                vm.adjust(first, 1)?;
                vm.stack[first] = Value::bool(vm.stack[first].truthy());
            }
            _ => vm.adjust(first, 1)?,
        }
        Ok(Resumed::Continue(activation))
    }

    /// Whether it is one of the program's own functions.
    fn is_own(&self) -> bool {
        self.unit.source == NIL
    }

    fn function(&self) -> &Function {
        &self.unit.functions[self.function]
    }

    fn me(&self, vm: &Vm) -> Value {
        vm.stack[self.base + self.function().params as usize]
    }

    /// The place of the instruction under way.
    fn site(&self) -> Site {
        self.function().sites[self.at - 1]
    }

    fn text(&self, number: u32) -> Value {
        self.unit.constants[number as usize]
    }

    fn place(&self, place: Place) -> usize {
        self.base + place as usize
    }

    /// The table of its globals.
    fn globals(&self, vm: &Vm) -> Value {
        Value::table(vm.funcs[self.me(vm).at()].env)
    }

    /// What the function captured. One that was loaded has its unit where others have the first of that.
    fn captured(&self, vm: &Vm, i: u32) -> Value {
        let me = &vm.funcs[self.me(vm).at()];
        match self.is_own() {
            true => me.upvalue(i as usize),
            false => me.more[i as usize],
        }
    }

    /// Where one of the program's own functions keeps a variable there is one of, if it is not the one compiled code
    /// uses: a place on the stack, or what it captured: a cell, or a function that is found by its own name.
    fn other(&self, vm: &Vm, at: Capture) -> Option<Capture> {
        let is_other = match at {
            Capture::Local(_) => self.fresh,
            Capture::Captured(i) => self.is_afresh(vm) && self.captured(vm, i) != NIL,
            Capture::Me => false,
        };
        is_other.then_some(at)
    }

    /// Whether the function took all it uses along when it was made.
    fn is_afresh(&self, vm: &Vm) -> bool {
        vm.funcs[self.me(vm).at()].fresh
    }

    /// Goes on until something is to be called. Everything it holds is on the stack, so each instruction may collect,
    /// and each costs a unit of fuel. The program's own functions cost what their compiled code does, and collect where
    /// that would, as long as all goes as the compiler reckoned: it plans no collection where the program never gets to.
    fn run(&mut self, vm: &mut Vm) -> R<Next> {
        loop {
            // A call that is the last thing a function does puts another in its place.
            let own = self.is_own();
            let op = self.function().ops[self.at];
            self.at += 1;
            if match own {
                false => vm.debt > 0 || self.turns(op),
                true => vm.x.unordered && self.turns(op),
            } {
                vm.poll_openly(&[])?;
            }
            if let Some(next) = self.step(vm, op)? {
                return Ok(next);
            }
        }
    }

    /// Whether an instruction begins a function or another round of a loop: without those no code runs for long.
    fn turns(&self, op: Op) -> bool {
        match op {
            Op::Jump(to) => (to as usize) < self.at,
            Op::Again(..) => true,
            _ => self.at == 1,
        }
    }

    fn step(&mut self, vm: &mut Vm, op: Op) -> R<Option<Next>> {
        match op {
            Op::Constant(value) => vm.push(value)?,
            Op::Text(number) => vm.push(self.text(number))?,
            Op::Local(place) => {
                let value = vm.variable(vm.stack[self.place(place)]);
                vm.push(value)?;
            }
            Op::SetLocal(place) => {
                let (value, place) = (vm.pop(), self.place(place));
                match vm.stack[place] {
                    cell if cell.is_cell() => vm.cells[cell.at()] = value,
                    _ => vm.stack[place] = value,
                }
            }
            Op::Captured(i) => {
                let value = vm.variable(self.captured(vm, i));
                vm.push(value)?;
            }
            Op::Static(..) | Op::Fixed(..) | Op::Me => {
                let value = self.known(vm, op);
                vm.push(value)?;
            }
            Op::SetStatic(k, at) => {
                let value = vm.pop();
                match self.other(vm, at) {
                    Some(Capture::Local(place)) => {
                        let place = self.place(place);
                        match vm.stack[place] {
                            cell if cell.is_cell() => vm.cells[cell.at()] = value,
                            _ => vm.stack[place] = value,
                        }
                    }
                    Some(Capture::Captured(i)) => {
                        let cell = self.captured(vm, i);
                        vm.cells[cell.at()] = value;
                    }
                    _ => {
                        vm.s[k as usize] = value;
                        if let Capture::Local(place) = at {
                            // What it was declared with would live on there.
                            let place = self.place(place);
                            vm.stack[place] = NIL;
                        }
                    }
                }
            }
            Op::Share(place) => {
                let place = self.place(place);
                vm.stack[place] = vm.new_cell(vm.stack[place]);
            }
            Op::Check(var, whose) => {
                // Compiled code does not know the variables of a function that runs again.
                if !self.fresh || whose == Whose::Captured {
                    let value = vm.stack[vm.top - 1];
                    vm.storing_at(&self.site());
                    vm.stray_variable(var as usize, value)?;
                }
            }
            Op::Expect(known) => self.odd |= !vm.is_same(vm.stack[vm.top - 1], known),
            Op::Burn(units) => vm.burn(i64::from(units))?,
            Op::Poll => vm.poll(&[])?,
            Op::Function(number) => self.make(vm, number)?,
            Op::Object(place, number) => self.build(vm, self.place(place), number)?,
            Op::Tell(number, function) => self.told = (number, Value::func(function)),
            Op::Key => {
                let checked = vm.check_key(vm.stack[vm.top - 2]);
                checked.map_err(|e| vm.at(e, &self.site()))?;
            }
            Op::Once(function) => {
                if !self.fresh && !self.is_afresh(vm) {
                    vm.x.vouched = function + 1;
                }
            }
            Op::SetCaptured(i) => {
                let cell = self.captured(vm, i);
                vm.cells[cell.at()] = vm.pop();
            }
            Op::Global(name) => {
                let (globals, name) = (self.globals(vm), self.text(name));
                if let Some(value) = self.found(vm, globals, name)? {
                    vm.push(value)?;
                    return Ok(None);
                }
                let step = vm.index_step(globals, name, &self.site())?;
                return self.finish(vm, step, After::Push);
            }
            Op::SetGlobal(name) => {
                let (globals, name, value) = (self.globals(vm), self.text(name), vm.pop());
                let step = vm.set_index_step(globals, name, value, &self.site())?;
                return self.finish(vm, step, After::Nothing);
            }
            Op::Rest(want) => self.rest(vm, want)?,
            Op::Index => {
                let (key, object) = (vm.pop(), vm.pop());
                if object.is_table()
                    && let Some(value) = self.found(vm, object, key)?
                {
                    vm.stack[vm.top] = value;
                    vm.top += 1;
                    return Ok(None);
                }
                let step = vm.index_step(object, key, &self.site())?;
                return self.finish(vm, step, After::Push);
            }
            Op::Store(target, value) => {
                let (target, value) = (self.place(target), vm.stack[self.place(value)]);
                let (object, key) = (vm.stack[target], vm.stack[target + 1]);
                let step = vm.set_index_step(object, key, value, &self.site())?;
                return self.finish(vm, step, After::Nothing);
            }
            Op::Method(name) => {
                let object = vm.stack[vm.top - 1];
                // The function goes below the object, once it is found.
                vm.push(object)?;
                if object.is_table()
                    && let Some(value) = self.found(vm, object, self.text(name))?
                {
                    let place = vm.top - 2;
                    vm.stack[place] = value;
                    return Ok(None);
                }
                let step = vm.index_step(object, self.text(name), &self.site())?;
                return self.finish(vm, step, After::Place(vm.top - 2));
            }
            Op::Arithmetic(op) => {
                let (b, a) = (vm.pop(), vm.pop());
                if a.is_num() && b.is_num() {
                    vm.stack[vm.top] = Value::num(op.apply(vm.x.math, a.f(), b.f()));
                    vm.top += 1;
                    return Ok(None);
                }
                let step = vm.arith_step(op, a, b, &self.site())?;
                return self.finish(vm, step, After::Push);
            }
            Op::Negate => {
                let a = vm.pop();
                let step = vm.unm_step(a, &self.site())?;
                return self.finish(vm, step, After::Push);
            }
            Op::Length => {
                let a = vm.pop();
                let step = vm.len_step(a, &self.site())?;
                return self.finish(vm, step, After::Push);
            }
            Op::Not => {
                let a = vm.pop();
                vm.push(Value::bool(!a.truthy()))?;
            }
            Op::Equal => {
                let (b, a) = (vm.pop(), vm.pop());
                if a.is_num() && b.is_num() || a == NIL || b == NIL {
                    let equal = if a.is_num() && b.is_num() {
                        a.f() == b.f()
                    } else {
                        a == b
                    };
                    vm.stack[vm.top] = Value::bool(equal);
                    vm.top += 1;
                    return Ok(None);
                }
                let step = vm.eq_step(a, b)?;
                return self.finish(vm, step, After::Test(true));
            }
            Op::Less { or_equal, swapped } => {
                let (b, a) = (vm.pop(), vm.pop());
                let (a, b) = if swapped { (b, a) } else { (a, b) };
                if a.is_num() && b.is_num() {
                    let less = if or_equal {
                        a.f() <= b.f()
                    } else {
                        a.f() < b.f()
                    };
                    vm.stack[vm.top] = Value::bool(less);
                    vm.top += 1;
                    return Ok(None);
                }
                let (step, inverted) = match or_equal {
                    true => vm.le_step(a, b, &self.site())?,
                    false => (vm.lt_step(a, b, &self.site())?, false),
                };
                return self.finish(vm, step, After::Test(!inverted));
            }
            Op::Concat(count) => {
                let count = count as usize;
                return self.join(vm, vm.top - count, count);
            }
            Op::Jump(to) => self.at = to as usize,
            Op::Sound(to) => {
                let function = vm.funcs[self.me(vm).at()].proto;
                if !self.fresh && !self.is_afresh(vm) && !vm.is_unsound(function) {
                    self.at = to as usize;
                }
            }
            Op::Module(name, function) => {
                vm.check_c_depth().map_err(|e| vm.at(e, &self.site()))?;
                let (name, function) = (self.text(name), Value::func(function));
                let loaded = vm.get(MODULES, name);
                let module = match loaded.truthy() && loaded != LOADING {
                    true => loaded,
                    false => {
                        if vm.x.program.traced {
                            vm.trace_here(&self.site());
                        }
                        vm.depth = self.depth;
                        vm.stack_depth = self.stack_depth;
                        let made = vm.require_own_module(name, function, 0);
                        made.map_err(|e| vm.at(e, &self.site()))?
                    }
                };
                vm.push(module)?;
            }
            Op::Unless(to) => {
                if !vm.pop().truthy() {
                    self.at = to as usize;
                }
            }
            Op::Decide(by, to) => {
                if vm.stack[vm.top - 1].truthy() == by {
                    self.at = to as usize;
                } else {
                    vm.pop();
                }
            }
            Op::Cut(place) => vm.top = self.place(place),
            Op::Adjust(first, count) => vm.adjust(self.place(first), count as usize)?,
            Op::Table(items, keys) => {
                let table = vm.table_with(items as usize, keys as usize)?;
                vm.push(table)?;
            }
            Op::Items(place, first, open) => {
                let place = self.place(place);
                let table = vm.stack[place];
                let n = vm.top - place - 1;
                if open {
                    let copy = luagee_core::fuel::open_table_extend(n);
                    if copy > 0 {
                        vm.pay(copy)?;
                    }
                }
                vm.extend_fixed(table, first as usize - 1, place + 1, n)?;
                vm.top = place + 1;
            }
            Op::Field(place) => {
                let (value, key) = (vm.pop(), vm.pop());
                let table = vm.stack[self.place(place)];
                vm.storing_at(&self.site());
                vm.set(table, key, value)
                    .map_err(|e| vm.at(e, &self.site()))?;
            }
            Op::Closure(number) => self.closure(vm, number)?,
            Op::Call(at, want) => return Ok(Some(self.call(vm, self.place(at), want))),
            Op::Tail(at) => return self.tail(vm, self.place(at)),
            Op::Return(at) => return Ok(Some(self.leave(vm, self.place(at)))),
            Op::Count(..) | Op::Again(..) => self.count(vm, op)?,
            Op::Step(first, count) => {
                let first = self.place(first);
                for i in first..first + 3 {
                    vm.push(vm.stack[i])?;
                }
                return Ok(Some(self.call(vm, first + 3, Want::Exactly(count))));
            }
            Op::Leave(first, to) => {
                let first = self.place(first);
                match vm.stack[first + 3] {
                    NIL => self.at = to as usize,
                    control => vm.stack[first + 2] = control,
                }
            }
        }
        Ok(None)
    }

    /// A field a table has, or the one its `__index` is, looked for first where the last one like it was. None leaves
    /// everything as it was, for the whole way.
    #[inline(always)]
    fn found(&self, vm: &mut Vm, object: Value, key: Value) -> R<Option<Value>> {
        if key.is_num() {
            let value = vm.get(object, key);
            return Ok((value != NIL).then_some(value));
        }
        let hint = &self.function().hints[self.at - 1];
        let value = hinted(vm, object, key, hint);
        if value != NIL {
            return Ok(Some(value));
        }
        let meta = vm.tables[object.at()].meta;
        if meta == 0 {
            return Ok(None);
        }
        let next = vm.metamethod_of(meta, Tm::Index);
        if !next.is_table() {
            return Ok(None);
        }
        let value = hinted(vm, next, key, hint);
        if value == NIL {
            return Ok(None);
        }
        vm.pay(1_u64)?;
        Ok(Some(value))
    }

    // --- what is called -------------------------------------------------------------------------------------

    /// Goes on with an operation's value, or asks for the metamethod that gives it.
    fn finish(&mut self, vm: &mut Vm, step: Step, after: After) -> R<Option<Next>> {
        self.after = after;
        match step {
            Step::Value(value) => self.take(vm, value),
            Step::Call(..) => {
                vm.depth = self.depth;
                vm.stack_depth = self.stack_depth;
                self.step = step;
                Ok(Some(Next::Metamethod))
            }
        }
    }

    /// Goes on with what a metamethod gave.
    fn told(&mut self, vm: &mut Vm, value: Value) -> R<Next> {
        match self.take(vm, value)? {
            Some(next) => Ok(next),
            None => self.run(vm),
        }
    }

    fn take(&mut self, vm: &mut Vm, value: Value) -> R<Option<Next>> {
        match self.after {
            After::Push => vm.push(value)?,
            After::Test(right) => vm.push(Value::bool(value.truthy() == right))?,
            After::Nothing => {}
            After::Place(place) => vm.stack[place] = value,
            After::Join(first, count) => {
                vm.stack[first + count - 1] = value;
                return self.join(vm, first, count);
            }
            After::Results(..) | After::Return(..) | After::Tail => {
                unreachable!("one value is no list")
            }
        }
        Ok(None)
    }

    /// Joins so many operands from a place on, as far as no metamethod is needed.
    fn join(&mut self, vm: &mut Vm, first: usize, mut count: usize) -> R<Option<Next>> {
        match vm.concat_step(first, &mut count, &self.site())? {
            Step::Value(joined) => {
                vm.top = first;
                vm.push(joined)?;
                Ok(None)
            }
            step => {
                self.after = After::Join(first, count);
                vm.depth = self.depth;
                vm.stack_depth = self.stack_depth;
                self.step = step;
                Ok(Some(Next::Metamethod))
            }
        }
    }

    fn call(&mut self, vm: &mut Vm, at: usize, want: Want) -> Next {
        let f = vm.stack[at];
        self.tell(vm, f);
        if vm.x.program.traced {
            vm.trace_call(f, &self.site());
        }
        // Release the callee slot when the callee roots itself (or can tail-call away its own frame).
        if vm.releases_tail(f) {
            vm.stack[at] = NIL;
        }
        self.after = After::Results(at, want);
        vm.depth = self.depth;
        vm.stack_depth = self.stack_depth;
        (self.called, self.given) = (f, arguments(vm, at));
        Next::Call
    }

    /// Goes on with what a call gave: the results are where its arguments were.
    fn returned(&mut self, vm: &mut Vm, given: R<usize>) -> R<Next> {
        // What was said of the call is nothing to the next one, which this one may have failed too early to ask.
        (vm.x.told, vm.x.maker, vm.x.said) = (0, 0, Said::Nothing);
        match self.after {
            After::Results(at, want) => {
                let n = given.map_err(|e| vm.at(e, &self.site()))?;
                if vm.x.program.traced {
                    vm.trace_return();
                }
                vm.stack.copy_within(at + 1..at + 1 + n, at);
                vm.top = at + n;
                if let Want::Exactly(count) = want {
                    vm.adjust(at, count as usize)?;
                }
                self.run(vm)
            }
            After::Return(at, pop_trace) => {
                let n = given.map_err(|e| vm.in_tail(e, &self.site()))?;
                if pop_trace {
                    vm.trace_return();
                }
                vm.top = at + 1 + n;
                Ok(self.leave(vm, at + 1))
            }
            After::Tail => {
                let n = given.map_err(|e| vm.in_tail(e, &self.site()))?;
                self.given.n = n;
                Ok(Next::Returned)
            }
            _ => unreachable!("a call gives a list"),
        }
    }

    /// A call as the last a function does. Another function of this kind takes the activation over, so that such calls
    /// may follow each other without end.
    fn tail(&mut self, vm: &mut Vm, at: usize) -> R<Option<Next>> {
        let (f, a) = (vm.stack[at], arguments(vm, at));
        self.tell(vm, f);
        let pop_trace = if vm.x.program.traced {
            vm.trace_last(f, &self.site())
        } else {
            false
        };
        self.after = After::Return(at, pop_trace);
        let (f, a) = if f.is_func() {
            (f, a)
        } else {
            vm.callable(f, a).map_err(|e| vm.in_tail(e, &self.site()))?
        };
        let proto = vm.funcs[f.at()].proto;
        if proto >= NATIVE
            && a.n >= 1
            && lib::describe(Value::func(proto - NATIVE)) == Some(("_G", "tostring"))
        {
            let value = vm.stack[a.base];
            if !value.is_str() {
                let handler = vm.metamethod(value, Tm::ToString);
                if handler.is_func() && vm.funcs[handler.at()].proto < NATIVE {
                    let own = vm.funcs[handler.at()].proto < LOADED;
                    let way = match own {
                        true => vm.way(handler, Args { n: 1, ..a }, self.suspends)?,
                        false => Way::Evaluated,
                    };
                    if way != Way::Compiled {
                        vm.pay(1_u64)?;
                        if vm.x.program.traced {
                            let _ = vm.entered_replacing(f, handler);
                        }
                        vm.stack[self.home] = value;
                        let a = Args {
                            base: self.home,
                            n: 1,
                        };
                        let next =
                            Activation::begin(vm, handler, a, self.depth, self.stack_depth, way)?;
                        self.replace_with(vm, next);
                        return Ok(None);
                    }
                }
            }
        }
        let own = proto < LOADED;
        let way = match own {
            true => vm.way(f, a, self.suspends)?,
            false => Way::Evaluated,
        };
        if way == Way::Compiled || !own && !super::is_loaded(proto) {
            vm.x.maker = std::mem::take(&mut vm.x.told);
            let a = match vm.releases_tail(f) {
                true => self.clear_frame(vm, a),
                false => a,
            };
            let packed = u64::from(self.depth) | (u64::from(self.stack_depth) << 32);
            vm.set_tail_depth(f, packed, 4);
            (self.called, self.given) = (f, a);
            return Ok(Some(Next::Compiled));
        }
        vm.stack.copy_within(a.base..a.base + a.n, self.home);
        let a = Args {
            base: self.home,
            n: a.n,
        };
        let next = Activation::begin(vm, f, a, self.depth, self.stack_depth, way)?;
        self.replace_with(vm, next);
        Ok(None)
    }

    /// Replaces this activation with a tail-called one, returning the previous unit handle to its home.
    #[inline(always)]
    fn replace_with(&mut self, vm: &mut Vm, mut next: Activation) {
        next.suspends = self.suspends;
        let left = std::mem::replace(self, next);
        vm.keep_unit(left.unit, left.unit_home);
    }

    /// Replaces this activation's stack frame with the tail call's arguments so its dead locals can be collected.
    fn clear_frame(&mut self, vm: &mut Vm, a: Args) -> Args {
        vm.stack.copy_within(a.base..a.base + a.n, self.home);
        vm.top = self.home + a.n;
        self.after = After::Tail;
        Args {
            base: self.home,
            n: a.n,
        }
    }

    /// Ends with all from a place on as results.
    fn leave(&mut self, vm: &mut Vm, at: usize) -> Next {
        vm.stack.copy_within(at..vm.top, self.home);
        self.given.n = vm.top - at;
        Next::Returned
    }

    // --- the program's own functions ------------------------------------------------------------------------

    /// What a variable is that compiled code finds without a look at the function.
    fn known(&self, vm: &Vm, op: Op) -> Value {
        match op {
            Op::Static(k, at) => match self.other(vm, at) {
                Some(Capture::Local(place)) => vm.variable(vm.stack[self.place(place)]),
                Some(Capture::Captured(i)) => vm.variable(self.captured(vm, i)),
                _ => vm.s[k as usize],
            },
            Op::Fixed(_, i) if self.is_afresh(vm) => vm.variable(self.captured(vm, i)),
            Op::Fixed(value, _) => value,
            _ => self.me(vm),
        }
    }

    /// Has the library know what it makes, as compiled code does, and whether anybody goes by what coroutines pass: the
    /// evaluator does not, but one of the program's functions may give that to compiled code.
    fn tell(&mut self, vm: &mut Vm, f: Value) {
        let (number, function) = std::mem::replace(&mut self.told, (0, NIL));
        if number != 0 && f == function {
            vm.x.told = number;
        }
        if let Some(called) = vm.library_function(f) {
            if lib::resumes(called) && vm.is_foreign(self.me(vm)) {
                vm.x.said = Said::Ignores;
            } else if lib::waits(called) && !vm.waits_for_any(self.me(vm)) {
                vm.x.said = Said::Relies;
            }
        }
    }

    /// The cell of a variable that is shared from here on.
    fn shared(&self, vm: &mut Vm, place: usize) -> Value {
        if !vm.stack[place].is_cell() {
            vm.stack[place] = vm.new_cell(vm.stack[place]);
        }
        vm.stack[place]
    }

    /// Makes one of the program's functions. One made where variables are others than compiled code has takes all it
    /// uses along.
    fn make(&self, vm: &mut Vm, number: u32) -> R<()> {
        let made = &self.unit.made[number as usize];
        let me = self.me(vm);
        let env = vm.funcs[me.at()].env;
        let afresh = self.fresh || self.odd || self.is_afresh(vm);
        if let (Some(index), false) = (made.index, afresh) {
            // Whoever keeps or calls it asks whether its globals are those its compiled code is for.
            let f = Value::func(index);
            vm.funcs[f.at()].env = env;
            return vm.push(f);
        }
        let mut held = Vec::with_capacity(made.held.len());
        for capture in &made.held {
            held.push(match *capture {
                Capture::Local(place) => vm.stack[self.place(place)],
                Capture::Captured(i) => self.captured(vm, i),
                Capture::Me => me,
            });
        }
        if afresh {
            for other in &made.others {
                let (Other::Static(capture) | Other::Known(capture, _)) = *other;
                held.push(match (capture, *other) {
                    // A static value is where compiled code has it.
                    (Capture::Local(_), Other::Static(_)) if !self.fresh => NIL,
                    (Capture::Local(place), _) => self.shared(vm, self.place(place)),
                    (Capture::Captured(i), _) if self.is_afresh(vm) => self.captured(vm, i),
                    (Capture::Captured(_), Other::Static(_)) => NIL,
                    (Capture::Captured(_), Other::Known(_, value)) => value,
                    (Capture::Me, _) => me,
                });
            }
        }
        let entries = vm
            .watched()
            .map(|watched| watched.entries[made.function as usize]);
        let Some((entry, quick)) = entries else {
            unreachable!("only a program that loads code is evaluated");
        };
        let first = std::array::from_fn(|i| held.get(i).copied().unwrap_or(NIL));
        let more = held.get(3..).unwrap_or_default().into();
        let f = Func {
            env,
            fresh: afresh,
            ..Func::closure(entry, quick, made.function, first, more)
        };
        let f = vm.new_func(f);
        vm.push(f)
    }

    /// Makes one of the program's tables of the values from a place on.
    fn build(&self, vm: &mut Vm, first: usize, number: u32) -> R<()> {
        let form = &self.unit.forms[number as usize];
        let once = form.index.is_some();
        let index = form.index.filter(|_| !self.fresh && !self.is_afresh(vm));
        let class = if once && index.is_none() {
            0
        } else {
            form.number
        };
        vm.storing_at(&self.site());
        let table = vm.make_form(form, (class, index), first)?;
        vm.top = first;
        vm.push(table)
    }

    // --- the rest -------------------------------------------------------------------------------------------

    /// The arguments beyond the parameters.
    fn rest(&self, vm: &mut Vm, want: Want) -> R<()> {
        let wanted = match want {
            Want::Exactly(count) => count as usize,
            Want::All => self.rest.n,
        };
        let copy_fuel = luagee_core::fuel::copy_values(wanted);
        if copy_fuel > 0 {
            vm.pay(copy_fuel)?;
        }
        let first = vm.top;
        let count = match want {
            Want::Exactly(count) => self.rest.n.min(count as usize),
            Want::All => self.rest.n,
        };
        vm.reserve(count)?;
        let from = self.rest.base;
        vm.stack.copy_within(from..from + count, first);
        vm.top += count;
        if let Want::Exactly(count) = want {
            vm.adjust(first, count as usize)?;
        }
        Ok(())
    }

    fn closure(&self, vm: &mut Vm, number: u32) -> R<()> {
        let captures = &self.unit.functions[number as usize].captures;
        let cap_fuel = luagee_core::fuel::closure_captures(captures.len());
        if cap_fuel > 0 {
            vm.pay(cap_fuel)?;
        }
        let mut captured = Vec::with_capacity(captures.len());
        for capture in captures {
            captured.push(match *capture {
                Capture::Captured(i) => self.captured(vm, i),
                Capture::Local(place) => {
                    // From here on the variable is shared: it moves to a cell.
                    self.shared(vm, self.place(place))
                }
                Capture::Me => self.me(vm),
            });
        }
        let me = &vm.funcs[self.me(vm).at()];
        let (unit, env) = (me.up[0], me.env);
        let f = vm.new_func(function(unit, self.unit.slot, number, captured, env));
        vm.push(f)
    }

    /// A numeric loop's round: whether there is one, and which.
    fn count(&mut self, vm: &mut Vm, op: Op) -> R<()> {
        let (Op::Count(first, _) | Op::Again(first, _)) = op else {
            unreachable!("only a loop's instructions count");
        };
        let first = self.place(first);
        let numbers = if let Op::Count(..) = op {
            let site = self.site();
            let mut numbers = [0.0; 3];
            for (i, what) in ["initial value", "limit", "step"].iter().enumerate() {
                numbers[i] = vm.for_number(vm.stack[first + i], what, &site)?;
            }
            numbers
        } else {
            let [index, limit, step] = [0, 1, 2].map(|i| vm.stack[first + i].f());
            [num::add(index, step), limit, step]
        };
        for (i, number) in numbers.into_iter().enumerate() {
            vm.stack[first + i] = Value::num(number);
        }
        let [index, limit, step] = numbers;
        let goes_on = num::number::for_in_range(index, limit, step);
        match op {
            Op::Count(_, end) if !goes_on => self.at = end as usize,
            Op::Again(_, head) if goes_on => self.at = head as usize,
            _ => {}
        }
        Ok(())
    }
}

/// The value of a key that is no number, looked for where the hint says first.
#[inline(always)]
fn hinted(vm: &Vm, object: Value, key: Value, hint: &std::sync::atomic::AtomicU32) -> Value {
    use std::sync::atomic::Ordering::Relaxed;
    match vm.tables[object.at()].hash.get(hint.load(Relaxed) as usize) {
        Some(entry) if entry.key == key => entry.value,
        _ => {
            let (value, place) = vm.get_entry(object, key);
            if place != usize::MAX {
                hint.store(place as u32, Relaxed);
            }
            value
        }
    }
}

/// A call's arguments: all above the function.
fn arguments(vm: &Vm, at: usize) -> Args {
    Args {
        base: at + 1,
        n: vm.top - at - 1,
    }
}

/// A function of a unit, which the value of the unit keeps alive.
pub(super) fn function(
    unit: Value,
    slot: u32,
    number: u32,
    captured: Vec<Value>,
    env: u32,
) -> Func {
    Func {
        up: [unit, Value::int(i64::from(number)), NIL],
        more: captured.into(),
        env,
        ..Func::new(enter, spill, LOADED | slot)
    }
}
