//! Runs the functions of a [`Unit`].
//!
//! An [`Activation`] goes on until it has something called: a function, or a metamethod. Then it says so, and is told
//! what that gave. So it does not matter to it whether a coroutine is suspended meanwhile: [`enter`] calls as any
//! compiled function does, and [`enter_suspendable`] as the forms of those that may be suspended do.

use super::super::async_rt::{self, Body, Cx};
use super::super::call::{Args, spill};
use super::super::error::{R, Site, Thrown};
use super::super::share::Shared;
use super::super::{CALL, CALL_DEPTH, Func, NIL, Step, Value, Vm, num};
use super::unit::{Capture, Function, Op, Place, Unit, Want};
use super::{LOADED, unit_of};

/// What an activation asks for.
enum Next {
    /// It is over, with so many results where its arguments were.
    Returned(usize),
    Call(Value, Args),
    Metamethod(Step),
}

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
    /// The list is what the activation gives itself.
    Return(usize),
}

struct Activation {
    unit: Shared<Unit>,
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
    after: After,
}

/// Calls a function of a unit.
pub(super) fn enter(vm: &mut Vm, me: Value, a: Args) -> R<usize> {
    let depth = vm.depth + CALL;
    let mut activation = Activation::begin(vm, me, a, depth)?;
    let mut next = activation.run(vm)?;
    loop {
        next = match next {
            Next::Returned(n) => return Ok(n),
            Next::Call(f, a) => {
                let given = vm.call(f, a);
                activation.returned(vm, given)?
            }
            Next::Metamethod(step) => {
                let value = vm.finish(step, &activation.site())?;
                activation.told(vm, value)?
            }
        }
    }
}

/// The same in a coroutine, which may be suspended in what is called.
pub(super) fn enter_suspendable(cx: Cx, me: Value, a: Args) -> Body {
    Box::pin(async move {
        let begun = cx.with(|vm| {
            let depth = vm.depth + CALL;
            let mut activation = Activation::begin(vm, me, a, depth)?;
            let next = activation.run(vm)?;
            Ok((activation, next))
        });
        let (mut activation, mut next) = begun?;
        loop {
            next = match next {
                Next::Returned(n) => return Ok(n),
                Next::Call(f, a) => {
                    let given = async_rt::call(&cx, f, a).await;
                    cx.with(|vm| activation.returned(vm, given))?
                }
                Next::Metamethod(step) => {
                    let site = activation.site();
                    let value = async_rt::finish(&cx, step, &site).await?;
                    cx.with(|vm| activation.told(vm, value))?
                }
            }
        }
    })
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
    fn begin(vm: &mut Vm, me: Value, a: Args, depth: u32) -> R<Activation> {
        if depth > CALL_DEPTH {
            return Err(Thrown);
        }
        let (unit, function) = unit_of(vm, me);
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
        Ok(Activation {
            unit,
            function,
            at: 0,
            base,
            home: a.base,
            rest,
            depth,
            after: After::Nothing,
        })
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

    fn captured(&self, vm: &Vm, i: u32) -> Value {
        vm.funcs[self.me(vm).at()].more[i as usize]
    }

    /// Goes on until something is to be called. Everything it holds is on the stack, so each instruction may collect,
    /// and each costs a unit of fuel.
    fn run(&mut self, vm: &mut Vm) -> R<Next> {
        loop {
            let op = self.function().ops[self.at];
            self.at += 1;
            vm.burn(1)?;
            vm.poll(&[])?;
            if let Some(next) = self.step(vm, op)? {
                vm.depth = self.depth;
                return Ok(next);
            }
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
            Op::SetCaptured(i) => {
                let cell = self.captured(vm, i);
                vm.cells[cell.at()] = vm.pop();
            }
            Op::Global(name) => {
                let (globals, name) = (self.globals(vm), self.text(name));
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
                let step = vm.index_step(object, self.text(name), &self.site())?;
                return self.finish(vm, step, After::Place(vm.top - 2));
            }
            Op::Arithmetic(op) => {
                let (b, a) = (vm.pop(), vm.pop());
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
                let step = vm.eq_step(a, b);
                return self.finish(vm, step, After::Test(true));
            }
            Op::Less { or_equal, swapped } => {
                let (b, a) = (vm.pop(), vm.pop());
                let (a, b) = if swapped { (b, a) } else { (a, b) };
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
            Op::Items(place, first) => {
                let place = self.place(place);
                let table = vm.stack[place];
                vm.extend(table, first as usize - 1, place + 1, vm.top - place - 1)?;
                vm.top = place + 1;
            }
            Op::Field(place) => {
                let (value, key) = (vm.pop(), vm.pop());
                let table = vm.stack[self.place(place)];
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

    // --- what is called -------------------------------------------------------------------------------------

    /// Goes on with an operation's value, or asks for the metamethod that gives it.
    fn finish(&mut self, vm: &mut Vm, step: Step, after: After) -> R<Option<Next>> {
        self.after = after;
        match step {
            Step::Value(value) => self.take(vm, value),
            Step::Call(..) => Ok(Some(Next::Metamethod(step))),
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
            After::Results(..) | After::Return(_) => unreachable!("one value is no list"),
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
                Ok(Some(Next::Metamethod(step)))
            }
        }
    }

    fn call(&mut self, vm: &mut Vm, at: usize, want: Want) -> Next {
        let f = vm.stack[at];
        if vm.x.program.traced {
            vm.trace_call(f, &self.site());
        }
        self.after = After::Results(at, want);
        Next::Call(f, arguments(vm, at))
    }

    /// Goes on with what a call gave: the results are where its arguments were.
    fn returned(&mut self, vm: &mut Vm, given: R<usize>) -> R<Next> {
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
            After::Return(at) => {
                let n = given.map_err(|e| vm.in_tail(e, &self.site()))?;
                vm.top = at + 1 + n;
                Ok(self.leave(vm, at + 1))
            }
            _ => unreachable!("a call gives a list"),
        }
    }

    /// A call as the last a function does. Another function of this kind takes the activation over, so that such calls
    /// may follow each other without end.
    fn tail(&mut self, vm: &mut Vm, at: usize) -> R<Option<Next>> {
        let (f, a) = (vm.stack[at], arguments(vm, at));
        if vm.x.program.traced {
            vm.trace_tail(f);
        }
        if f.is_func() && super::is_loaded(vm.funcs[f.at()].proto) {
            vm.stack.copy_within(a.base..a.base + a.n, self.home);
            let a = Args {
                base: self.home,
                n: a.n,
            };
            *self = Activation::begin(vm, f, a, self.depth)?;
            return Ok(None);
        }
        self.after = After::Return(at);
        Ok(Some(Next::Call(f, a)))
    }

    /// Ends with all from a place on as results.
    fn leave(&mut self, vm: &mut Vm, at: usize) -> Next {
        vm.stack.copy_within(at..vm.top, self.home);
        Next::Returned(vm.top - at)
    }

    // --- the rest -------------------------------------------------------------------------------------------

    /// The arguments beyond the parameters.
    fn rest(&self, vm: &mut Vm, want: Want) -> R<()> {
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
        let mut captured = Vec::with_capacity(captures.len());
        for capture in captures {
            captured.push(match *capture {
                Capture::Captured(i) => self.captured(vm, i),
                Capture::Local(place) => {
                    // From here on the variable is shared: it moves to a cell.
                    let place = self.place(place);
                    if !vm.stack[place].is_cell() {
                        vm.stack[place] = vm.new_cell(vm.stack[place]);
                    }
                    vm.stack[place]
                }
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
