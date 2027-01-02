//! Coroutines: a compiled function that may yield also exists as an `async fn`, whose state machine Rust builds.
//!
//! A suspended coroutine is its future and its own value stack. The one [`Vm`] moves into the cell its coroutine's
//! code borrows it from for as long as the coroutine runs, so ordinary code still holds a plain `&mut Vm`.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use super::call::{Args, Said, Trust};
use super::dynamic::{LOADED, Rest};
use super::error::{R, Site, Thrown};
use super::facts::{PASSED_IN, PASSED_OUT, RAISED, Way};
pub use super::share::Body;
use super::share::{Lent, Shared};
use super::value::{NIL, Value};
use super::{CALL, CALL_DEPTH, MARGIN, NATIVE, STACK_LIMIT, Step, Vm};
use luagee_core::Limit;

/// Where a coroutine's code finds the [`Vm`] while it runs: the one place all coroutines share, which names the cell
/// the state is in. That changes only when code that holds the state itself, no cell, resumes a coroutine; coroutines
/// that resume one another find it where they left it. No borrow lives across an `await`.
pub type Cx = Shared<Place>;
pub struct Place(Lent<Shared<Lent<Vm>>>);

impl Place {
    #[inline(always)]
    pub fn cell(&self) -> Shared<Lent<Vm>> {
        self.0.borrow().clone()
    }

    #[inline(always)]
    pub fn with<T>(&self, f: impl FnOnce(&mut Vm) -> T) -> T {
        f(&mut self.cell().borrow_mut())
    }
}

/// [`Entry`](super::Entry) for a function that may yield.
pub type Entry = fn(Cx, Value, Args) -> Body;

/// Where a coroutine's first arguments are, above its function.
const BOTTOM: usize = 1;

/// How deep coroutines may resume one another: each level is a native frame.
const NESTING: u32 = 200;

/// What a coroutine costs in bytes, about: its state and the start of its stack.
const THREAD_SIZE: isize = 512;

/// The bytes of its place alone.
pub(super) const PLACE_SIZE: isize = 64;

/// What the code of a library function takes that may be suspended, about.
const LIBRARY: u32 = 256;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Suspended,
    /// It runs, or waits for one it resumed.
    Active,
    Dead,
}

#[repr(align(64))]
pub struct Thread {
    /// Its code, when it was resumed and did not end.
    body: Option<Body>,
    /// Its values; while it is active, those of the one that resumed it.
    stack: Box<[Value]>,
    /// What to call, until the first resume.
    function: Value,
    /// The bytes its code takes.
    pub(super) code: u32,
    top: u32,
    /// Where the next resume puts its values; in a free place, the next one.
    at: u32,
    /// Native stack units above this coroutine's resume base when suspended.
    yield_stack: u32,
    /// Logical Lua call frames above this coroutine's resume base when suspended.
    yield_lua: u16,
    pub status: Status,
    pub(super) mark: u8,
    /// What the code that made it knows: `Called`: whom it calls; `All`: also that nobody asks for the calls in it, nor
    /// does it keep any while it waits.
    trust: Trust,
    /// It waits where any value may come: nobody has to look at what a resume brings.
    takes_any: bool,
    /// The same of who resumed it and what it gives.
    gives_any: bool,
    /// True while this coroutine's initial guessed code size is still counted in `Vm::debt`
    /// (cleared on the first GC sweep after `start()` or in `empty_thread()`).
    pub(super) guess_counted: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(
    size_of::<Thread>() as isize == PLACE_SIZE,
    "a resume touches one cache line of threads"
);

impl Thread {
    pub(super) fn main() -> Thread {
        Thread::new(NIL, Status::Active)
    }

    fn new(function: Value, status: Status) -> Thread {
        Thread {
            status,
            function,
            body: None,
            stack: Box::default(),
            top: BOTTOM as u32,
            at: BOTTOM as u32,
            trust: Trust::None,
            yield_lua: 0,
            yield_stack: 0,
            mark: 0,
            takes_any: false,
            gives_any: false,
            guess_counted: false,
            code: 0,
        }
    }

    pub(super) fn children(&self, gray: &mut Vec<Value>) {
        if self.status == Status::Suspended && self.body.is_none() {
            gray.push(self.function);
        }
        gray.extend_from_slice(&self.stack[..(self.top as usize).min(self.stack.len())]);
    }

    /// The bytes it holds elsewhere.
    pub(super) fn size(&self) -> isize {
        super::memory::bytes_of(&self.stack) + self.code as isize
    }

    #[cfg(test)]
    pub(super) fn has_body(&self) -> bool {
        self.body.is_some()
    }

    /// Drops what a dead coroutine holds.
    pub(super) fn release(&mut self) {
        *self = Thread::new(NIL, Status::Dead);
    }

    /// Makes a dead one lead to the next free place.
    pub(super) fn link(&mut self, next: u32) {
        self.at = next;
    }
}

/// Code of a coroutine that has a place of its own: the bytes it takes, and those it was taken to need.
#[derive(Clone, Copy, Debug)]
#[must_use]
pub struct Code {
    bytes: u32,
    guessed: u32,
    /// The collection it was counted in.
    round: u64,
}

/// Suspends the running coroutine until the next resume.
struct Suspend(bool);

impl Future for Suspend {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
        if std::mem::replace(&mut self.0, true) {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

/// Suspends the running coroutine, which gave up the [`Vm`] with [`Vm::part`], until it is resumed.
#[inline(always)]
pub fn pause() -> impl Future<Output = ()> {
    Suspend(false)
}

/// `coroutine.yield` of the values at `a`; those of the next resume take their place. Compiled code that relies on what
/// they are does without this function.
pub async fn suspend(cx: &Cx, a: Args) -> R<usize> {
    cx.with(|vm| {
        let relies = std::mem::take(&mut vm.x.said) == Said::Relies;
        vm.check_c_depth()?;
        let xfer = luagee_core::fuel::coroutine_transfer(a.n);
        if xfer > 0 {
            vm.pay(xfer)?;
        }
        if !vm.x.threads[vm.x.current as usize].gives_any {
            vm.stray_list(PASSED_OUT, a)?;
        }
        match relies {
            true => vm.part(a.base, a.n),
            false => vm.part_for_any(a.base, a.n),
        }
        Ok(())
    })?;
    pause().await;
    Ok(cx.with(|vm| vm.passed_any()))
}

/// [`Vm::resume`] from a coroutine's own code: the state stays in its cell.
pub fn resume(cx: &Cx, co: Value, a: Args) -> R<Result<usize, Value>> {
    let cell = cx.cell();
    let mut vm = cell.borrow_mut();
    vm.enter_c()?;
    let begun = vm.pay(1_u64).and_then(|()| vm.begin(co, a));
    let mut run = match begun {
        Ok(Ok(run)) => run,
        Ok(Err(refused)) => {
            vm.leave_c();
            return Ok(Err(refused));
        }
        Err(thrown) => {
            vm.leave_c();
            return Err(thrown);
        }
    };
    drop(vm);
    let polled = advance(&mut run.body);
    let mut vm = cell.borrow_mut();
    let res = vm.settle(run, polled);
    vm.leave_c();
    res
}

/// Calls the function `coroutine.wrap` made for a coroutine.
pub fn call_wrapped(cx: &Cx, f: Value, a: Args) -> R<usize> {
    let (co, resumed) = cx.with(|vm| -> R<_> {
        let co = vm.funcs[f.at()].up[0];
        vm.top = a.base + a.n;
        vm.reserve(1)?;
        vm.stack.copy_within(a.base..a.base + a.n, a.base + 1);
        vm.stack[a.base] = f;
        let resumed = Args {
            base: a.base + 1,
            n: a.n,
        };
        vm.top = resumed.base + resumed.n;
        Ok((co, resumed))
    })?;
    // Its caller's position goes in front of a string error, as Lua 5.1 does.
    let n = resume(cx, co, resumed)?.map_err(|error| cx.with(|vm| vm.error_value(error, 1)))?;
    cx.with(|vm| vm.stack.copy_within(resumed.base..resumed.base + n, a.base));
    Ok(n)
}

/// [`Vm::call`] of a function that may yield.
pub async fn call(cx: &Cx, f: Value, a: Args) -> R<usize> {
    enter(cx, f, a, (false, false, true)).await
}

/// [`Vm::call_any`] of a function that may yield.
pub async fn call_any(cx: &Cx, f: Value, a: Args) -> R<usize> {
    enter(cx, f, a, (false, false, false)).await
}

/// [`Vm::nested_protected`] of a function that may yield (`pcall` / `xpcall`).
pub async fn nested_protected(cx: &Cx, f: Value, a: Args) -> R<usize> {
    let vouched = cx.with(|vm| {
        vm.entered(f);
        vm.is_vouched()
    });
    let outcome = enter(cx, f, a, (true, true, vouched)).await;
    cx.with(|vm| vm.left(&outcome));
    outcome
}

/// [`Vm::nested`] of a function that may yield (without double-counting Lua entries).
pub async fn nested(cx: &Cx, f: Value, a: Args) -> R<usize> {
    let vouched = cx.with(|vm| {
        vm.entered(f);
        vm.is_vouched()
    });
    let outcome = enter(cx, f, a, (true, false, vouched)).await;
    cx.with(|vm| vm.left(&outcome));
    outcome
}

/// [`Vm::nested_replacing`] of a function that may yield.
pub async fn nested_replacing(cx: &Cx, wrapper: Value, f: Value, a: Args) -> R<usize> {
    let (replaced, vouched) = cx.with(|vm| (vm.entered_replacing(wrapper, f), vm.is_vouched()));
    let outcome = enter(cx, f, a, (true, false, vouched)).await;
    cx.with(|vm| vm.left_replacing(replaced, &outcome));
    outcome
}

/// A call into `f`. `check`: enforce `CALL_DEPTH`; `protect`: add one frame for `pcall`/`xpcall`; `vouched`: compiled
/// code knows whom it calls with what.
async fn enter(
    cx: &Cx,
    f: Value,
    a: Args,
    (check, protect, vouched): (bool, bool, bool),
) -> R<usize> {
    enum Entered {
        Done(usize),
        Running(Body, Code, Args, u64, u32, Trust),
    }
    let entered = cx.with(|vm| {
        let (depth, stack_depth) = (vm.depth, vm.stack_depth);
        if check
            && ((protect && depth > CALL_DEPTH)
                || stack_depth >= STACK_LIMIT
                || vm.stack_below_floor())
        {
            return Err(vm.refuse());
        }
        let (f, a) = vm.callable(f, a)?;
        let is_lua = vm.is_lua_func(f);
        if check && is_lua && depth >= CALL_DEPTH {
            return Err(vm.refuse());
        }
        if protect {
            vm.pass_on(f);
        }
        let deeper = if protect { CALL } else { 0 };
        let stack_deeper = if !check || is_lua {
            0
        } else if protect {
            CALL
        } else {
            vm.nested_stack_cost(f)
        };
        let trust = std::mem::take(&mut vm.x.trust);
        let way = if vouched {
            Way::Compiled
        } else {
            vm.x.maker = std::mem::take(&mut vm.x.told);
            vm.way(f, a, true)?
        };
        let Some(body) = vm.body_of(cx, f, a, way) else {
            vm.depth = depth + deeper;
            vm.stack_depth = stack_depth + stack_deeper;
            let n = vm.call(f, a);
            if protect && n.is_err() {
                vm.note_err_depth(u64::from(vm.depth));
            }
            (vm.depth, vm.stack_depth, vm.x.trust) = (depth, stack_depth, trust);
            return n.map(Entered::Done);
        };
        let code = vm.count_code(vm.funcs[f.at()].proto, size_of_val(&*body))?;
        let depth_offset = vm.resume_offset(u64::from(depth) | (u64::from(stack_depth) << 32));
        (vm.top, vm.depth, vm.stack_depth) =
            (a.base + a.n, depth + deeper, stack_depth + stack_deeper);
        Ok(Entered::Running(body, code, a, depth_offset, deeper, trust))
    })?;
    match entered {
        Entered::Done(n) => Ok(n),
        Entered::Running(body, code, a, depth_offset, deeper, trust) => {
            let n = body.await;
            cx.with(|vm| {
                vm.drop_code(code);
                let restored = vm.sync_resumed_depth(depth_offset);
                if protect && n.is_err() {
                    vm.note_err_depth(u64::from((restored as u32).saturating_add(deeper)));
                }
                vm.top = a.base;
                vm.set_depth(restored);
                vm.x.trust = trust;
            });
            n
        }
    }
}

/// `pcall` of a function that may yield.
pub async fn pcall(cx: &Cx, a: Args) -> R<usize> {
    let f = cx.with(|vm| -> R<Value> {
        let f = vm.check_any(a, 0)?;
        vm.pay(1_u64)?;
        if vm.depth > CALL_DEPTH || vm.stack_depth > STACK_LIMIT || vm.stack_below_floor() {
            return Err(vm.refuse());
        }
        if vm.releases_tail(f) {
            vm.stack[a.base] = NIL;
        }
        Ok(f)
    })?;
    let inner = Args {
        base: a.base + 1,
        n: a.n - 1,
    };
    let calls = cx.with(|vm| vm.trace_depth());
    let outcome = nested_protected(cx, f, inner).await;
    cx.with(|vm| {
        vm.top = a.base;
        let given = vm.protected_for(a, outcome, calls);
        vm.trace_cut(calls);
        given
    })
}

/// Leaves a function where what is left of it may suspend the coroutine.
pub async fn leave(cx: &Cx, rest: R<Rest>) -> Thrown {
    let begun = rest.and_then(|rest| {
        let Some(loading) = cx.with(|vm| vm.x.program.loading) else {
            unreachable!("only a program that loads code is left");
        };
        let body = (loading.go_on_suspendable)(cx.clone(), rest);
        let code = cx.with(|vm| vm.count_code(rest.function, size_of_val(&*body)))?;
        Ok((body, code, rest.base))
    });
    let (body, code, home) = match begun {
        Ok(begun) => begun,
        Err(thrown) => return thrown,
    };
    let done = body.await;
    cx.with(|vm| {
        vm.drop_code(code);
        vm.end_left(home, done)
    })
}

/// [`Vm::invoke`] of a function that may yield.
pub async fn invoke(cx: &Cx, f: Value, values: &[Value]) -> R<Value> {
    let a = cx.with(|vm| vm.args(values))?;
    let given = nested(cx, f, a).await;
    cx.with(|vm| match given {
        Ok(n) => Ok(vm.result(a, n)),
        Err(thrown) => Err(vm.nowhere(thrown)),
    })
}

/// [`Vm::finish`] of a metamethod that may yield.
pub async fn finish(cx: &Cx, step: Step, site: &Site) -> R<Value> {
    match step {
        Step::Value(value) => Ok(value),
        Step::Call(handler, args, n, event, watched) => {
            let rooted = event == super::Tm::Index;
            let (prev_top, prev_here, a, miss) = cx.with(|vm| -> R<_> {
                let prev_top = vm.top;
                let args_res = if rooted {
                    let packed = [args[1], args[0], args[1], args[2]];
                    vm.args(&packed[..1 + n]).map(|full| {
                        vm.top = prev_top + 1;
                        Args {
                            base: full.base + 1,
                            n,
                        }
                    })
                } else {
                    vm.args(&args[..n])
                };
                let a = match args_res {
                    Ok(a) => a,
                    Err(e) => {
                        vm.observe_miss_direct(watched, args[1]);
                        return Err(e);
                    }
                };
                let miss = vm.capture_observed_miss(watched, args[1]);
                let prev_here = vm.handles(event, site);
                Ok((prev_top, prev_here, a, miss))
            })?;
            let n = nested(cx, handler, a).await;
            cx.with(|vm| {
                vm.unhandle(prev_here);
                let result = match n {
                    Ok(n) => Ok(vm.result(a, n)),
                    Err(e) => Err(vm.at(e, &site.of_event(event))),
                };
                if let Some(miss) = miss {
                    let report = !matches!(result, Ok(value) if value != NIL);
                    vm.finish_observed_miss(miss, report);
                }
                vm.top = prev_top;
                result
            })
        }
    }
}

/// [`Vm::concat`] whose metamethods may yield.
pub async fn concat(cx: &Cx, parts: &[Value], site: &Site) -> R<Value> {
    let a = cx.with(|vm| vm.args(parts))?;
    cx.with(|vm| vm.top = a.base + a.n);
    let mut n = a.n;
    loop {
        let step = cx.with(|vm| vm.concat_step(a.base, &mut n, site))?;
        if let Step::Value(joined) = step {
            cx.with(|vm| vm.top = a.base);
            return Ok(joined);
        }
        let value = finish(cx, step, site).await?;
        cx.with(|vm| vm.stack[a.base + n - 1] = value);
    }
}

/// A coroutine about to run, and who resumed it.
struct Run {
    co: Value,
    /// Always there: swapped in and out, so that nothing is dropped on the way.
    body: Option<Body>,
    from: u32,
    depth: u32,
    stack_depth: u32,
    prev_resume_base: u64,
    new_resume_base: u64,
    trust: Trust,
    /// Its calls are the ones under way as long as it runs.
    traced: bool,
    /// Caller's `trace.here` when `!traced`, cleared while the coroutine runs so host callbacks inside a
    /// coroutine never inherit the resumer's Lua call site.
    prev_here: Site,
    /// Where the resumer's values are, and those the coroutine gives go.
    at: Args,
}

impl Vm {
    /// The coroutine form of a function, if it may yield.
    #[inline]
    pub fn resumable(&self, f: Value) -> Option<Entry> {
        match self.funcs[f.at()].proto {
            native @ NATIVE.. => super::lib::coroutine::resumable(Value::func(native - NATIVE)),
            LOADED.. => self.x.program.loading.map(|loading| loading.resumable),
            proto => self.x.program.protos[proto as usize].resumable,
        }
    }

    /// The code of a call that may be suspended; None if it never is.
    fn body_of(&self, cx: &Cx, f: Value, a: Args, way: Way) -> Option<Body> {
        match (way, self.x.program.loading) {
            (Way::Evaluated | Way::Afresh, Some(loading)) => {
                Some((loading.evaluate_suspendable)(cx.clone(), f, a, way))
            }
            _ => self.resumable(f).map(|entry| entry(cx.clone(), f, a)),
        }
    }

    pub fn new_thread(&mut self, function: Value) -> R<Value> {
        self.pay(luagee_core::fuel::THREAD_COST)?;
        let co = self.place_thread(function);
        self.x.threads[co.at()].trust = self.x.trust;
        self.inherit_environment(co);
        Ok(co)
    }

    fn place_thread(&mut self, function: Value) -> Value {
        self.allocated(THREAD_SIZE);
        let thread = Thread::new(function, Status::Suspended);
        let index = self.x.free.threads.next;
        if index == 0 {
            let mut threads = std::mem::take(&mut self.x.threads);
            super::memory::push(
                &mut threads,
                thread,
                PLACE_SIZE,
                &mut self.x,
                &mut self.debt,
            );
            self.x.threads = threads;
            return Value::thread(self.x.threads.len() as u32 - 1);
        }
        self.x.free.threads.next = self.x.threads[index as usize].at;
        self.x.threads[index as usize] = thread;
        self.forget_trace(Value::thread(index));
        Value::thread(index)
    }

    pub fn status(&self, co: Value) -> Status {
        self.x.threads[co.at()].status
    }

    /// Leaves `n` values from `base` on for whoever resumed the running coroutine.
    #[inline(always)]
    pub fn part(&mut self, base: usize, n: usize) {
        self.x.transfer = Args { base, n };
        self.top = base;
    }

    /// How many values the resume brought, in the place of those the coroutine left.
    #[inline(always)]
    pub fn passed(&self) -> usize {
        self.x.transfer.n
    }

    /// [`Vm::part`] where whatever a resume brings is right.
    #[inline(always)]
    pub fn part_for_any(&mut self, base: usize, n: usize) {
        let current = self.x.current as usize;
        self.x.threads[current].takes_any = true;
        self.part(base, n);
    }

    /// [`Vm::passed`] there.
    #[inline(always)]
    pub fn passed_any(&mut self) -> usize {
        let current = self.x.current as usize;
        self.x.threads[current].takes_any = false;
        self.passed()
    }

    /// Runs a coroutine with values that may be any until it yields or ends. `ignores`: who resumes it takes whatever it
    /// gives.
    #[inline(always)]
    pub(super) fn resume_with_any(
        &mut self,
        co: Value,
        a: Args,
        ignores: bool,
    ) -> R<Result<usize, Value>> {
        match self.is_watching() && !self.is_vouched() {
            true => self.resume_watched(co, a, ignores),
            false => self.resume_inner(co, a),
        }
    }

    /// The same where nobody knows the values. If the coroutine waits in compiled code, that may rely on what they are;
    /// one that has yet to begin is looked at as every function is that somebody calls.
    #[inline(never)]
    fn resume_watched(&mut self, co: Value, a: Args, ignores: bool) -> R<Result<usize, Value>> {
        let thread = &self.x.threads[co.at()];
        let waits = thread.status == Status::Suspended;
        if waits && thread.body.is_some() && !thread.takes_any {
            self.stray_list(PASSED_IN, a)?;
        }
        if !(waits && ignores) {
            return self.resume_inner(co, a);
        }
        self.x.threads[co.at()].gives_any = true;
        let given = self.resume_inner(co, a);
        self.x.threads[co.at()].gives_any = false;
        given
    }

    /// Runs a coroutine until it yields or ends, entering `c_depth` for direct compiled `coroutine.resume` calls.
    pub fn resume(&mut self, co: Value, a: Args) -> R<Result<usize, Value>> {
        self.with_c(|vm| vm.resume_inner(co, a))
    }

    /// Runs a coroutine until it yields or ends when the caller has already entered `c_depth` (e.g. via `call_entry`).
    pub(crate) fn resume_inner(&mut self, co: Value, a: Args) -> R<Result<usize, Value>> {
        self.pay(1_u64)?;
        let mut run = match self.begin(co, a)? {
            Ok(run) => run,
            Err(refused) => return Ok(Err(refused)),
        };
        // The place's own cell is free unless this code was itself called by a coroutine, which holds it.
        let polled = match self.x.home.take() {
            Some(cell) => {
                let polled = self.lend(&cell, &mut run.body);
                self.x.home = Some(cell);
                polled
            }
            None => {
                let place = self.shared_place();
                let cell = self
                    .x
                    .cells
                    .pop()
                    .unwrap_or_else(|| Shared::new(Lent::new(Vm::hollow())));
                let outer = place.0.replace(cell.clone());
                let restore = PlaceScope {
                    place: &place,
                    outer: Some(outer),
                };
                let polled = self.lend(&cell, &mut run.body);
                drop(restore);
                self.x.cells.push(cell);
                polled
            }
        };
        self.settle(run, polled)
    }

    /// Runs a coroutine's code with the state in a cell. What stays the same for long is swapped, and what was written
    /// just now is handed over by itself: read back at once as part of something wider it would have to reach the
    /// cache first.
    #[inline(always)]
    fn lend(&mut self, cell: &Lent<Vm>, body: &mut Option<Body>) -> Poll<R<usize>> {
        {
            let mut inner = cell.borrow_mut();
            exchange(self, &mut inner);
            (inner.seed, inner.debt) = (self.seed, self.debt);
            inner.fuel.fill(self.fuel.left());
            (inner.top, inner.depth, inner.stack_depth) = (self.top, self.depth, self.stack_depth);
            std::mem::swap(&mut inner.stack, &mut self.stack);
        }
        let mut scope = LendScope {
            vm: self,
            cell,
            completed: false,
        };
        let polled = advance(body);
        scope.completed = true;
        polled
    }

    /// The place coroutines find the state at.
    fn shared_place(&mut self) -> Cx {
        if let Some(place) = &self.x.place {
            return place.clone();
        }
        let cell = Shared::new(Lent::new(Vm::hollow()));
        let place = Shared::new(Place(Lent::new(cell.clone())));
        (self.x.place, self.x.home) = (Some(place.clone()), Some(cell));
        place
    }

    /// Makes a coroutine the running one: its stack is the current one, with the values at `a` where it expects them.
    #[inline(always)]
    fn begin(&mut self, co: Value, a: Args) -> R<Result<Run, Value>> {
        let nested = self.x.nesting >= NESTING;
        let mut thread = &mut self.x.threads[co.at()];
        if thread.status != Status::Suspended || nested {
            return Ok(Err(self.cannot_resume(co)));
        }
        let xfer = luagee_core::fuel::coroutine_transfer(a.n);
        if xfer > 0 {
            if let Err(thrown) = self.pay(xfer) {
                self.x.threads[co.at()].status = Status::Dead;
                self.empty_thread(co);
                return Err(thrown);
            }
            thread = &mut self.x.threads[co.at()];
        }
        let given = Args {
            base: thread.at as usize,
            n: a.n,
        };
        if thread.stack.is_empty() {
            thread.stack = self.x.stacks.pop().unwrap_or_default();
        }
        if given.base + given.n + MARGIN > thread.stack.len() {
            self.stretch_thread(co, given.base + given.n)?;
            thread = &mut self.x.threads[co.at()];
        }
        copy(
            &mut thread.stack,
            given.base,
            &self.stack[a.base..a.base + a.n],
        );
        let (mut body, depth, stack_depth) = (None, self.depth, self.stack_depth);
        let (yield_lua, yield_stack, is_fresh, entry_fn) = (
            thread.yield_lua,
            thread.yield_stack,
            thread.body.is_none(),
            thread.function,
        );
        let new_resume_base = u64::from(depth) | (u64::from(stack_depth) << 32);
        let overflow = if is_fresh {
            let is_lua = self.is_lua_func(entry_fn);
            let needed_lua = if is_lua {
                depth.saturating_add(CALL)
            } else {
                depth
            };
            let needed_stack = if is_lua {
                stack_depth.saturating_add(CALL)
            } else {
                stack_depth.saturating_add(self.nested_stack_cost(entry_fn))
            };
            needed_lua > CALL_DEPTH || needed_stack > STACK_LIMIT
        } else {
            let needed_lua = depth.saturating_add(u32::from(yield_lua).saturating_mul(CALL));
            let needed_stack = stack_depth.saturating_add(yield_stack);
            (depth > self.x.base_depth && needed_lua > CALL_DEPTH) || needed_stack > STACK_LIMIT
        };
        if overflow {
            self.x.threads[co.at()].status = Status::Dead;
            self.empty_thread(co);
            return Ok(Err(self.str(b"stack overflow")));
        }
        let thread = &mut self.x.threads[co.at()];
        std::mem::swap(&mut body, &mut thread.body);
        let mut started = NIL;
        if body.is_none() {
            let (f, created) = self.start(co, given, a, depth, stack_depth)?;
            started = f;
            body = Some(created);
        } else {
            self.depth = depth.saturating_add(u32::from(yield_lua).saturating_mul(CALL));
            self.stack_depth = stack_depth.saturating_add(yield_stack);
        }
        let x = &mut *self.x;
        let prev_resume_base = std::mem::replace(&mut x.resume_base, new_resume_base);
        (x.nesting, x.transfer) = (x.nesting + 1, given);
        let from = std::mem::replace(&mut x.current, co.at() as u32);
        let trust = std::mem::take(&mut x.trust);
        let thread = &mut x.threads[co.at()];
        thread.status = Status::Active;
        // Whenever the program is traced, keep each coroutine's calls separate so evaluated functions
        // never write onto the resumer's trace.
        let traced = x.program.traced;
        self.top = std::mem::replace(&mut thread.top, (a.base + a.n) as u32) as usize;
        std::mem::swap(&mut self.stack, &mut thread.stack);
        let prev_here = if traced {
            Vm::exchange_traces(x, co);
            *Site::NONE
        } else {
            std::mem::replace(&mut x.trace.here, *Site::NONE)
        };
        if started != NIL && x.program.traced {
            self.trace_start(co, started, traced);
        }
        Ok(Ok(Run {
            co,
            body,
            from,
            depth,
            stack_depth,
            prev_resume_base,
            new_resume_base,
            trust,
            traced,
            prev_here,
            at: a,
        }))
    }

    /// Gives a coroutine's stack room up to an end.
    #[cold]
    #[inline(never)]
    fn stretch_thread(&mut self, co: Value, end: usize) -> R<()> {
        let stack = &self.x.threads[co.at()].stack;
        let len = super::longer(stack, end);
        let more = (len - stack.len()) * size_of::<Value>();
        self.admit(more)?;
        super::stretch(&mut self.x.threads[co.at()].stack, len);
        self.debt += more as isize;
        Ok(())
    }

    /// Counts the code of function `f` in a coroutine that has a place of its own: so many bytes. Collections are the same
    /// everywhere, so what brings the next one nearer is what the compiler takes the function to need.
    pub fn count_code(&mut self, f: u32, bytes: usize) -> R<Code> {
        self.admit(bytes)?;
        let guessed = self.x.program.protos.get(f as usize);
        let code = Code {
            bytes: bytes as u32,
            guessed: guessed.map_or(LIBRARY, |proto| proto.frame),
            round: self.x.round,
        };
        self.debt += code.guessed as isize;
        self.count_aside(code.bytes as isize - code.guessed as isize);
        let thread = self.x.current as usize;
        self.x.threads[thread].code += code.bytes;
        Ok(code)
    }

    /// That code ended.
    pub fn drop_code(&mut self, code: Code) {
        // A collection since then counted what there was, and nothing guessed.
        let guessed = if code.round == self.x.round {
            code.guessed as isize
        } else {
            0
        };
        self.debt -= guessed;
        self.count_aside(guessed - code.bytes as isize);
        let thread = self.x.current as usize;
        self.x.threads[thread].code -= code.bytes;
    }

    /// The first resume: starts the coroutine's function, rooting it at the bottom only if it cannot tail-call away.
    /// Its arguments are at `a` as well, where they came from.
    #[inline(never)]
    fn start(
        &mut self,
        co: Value,
        given: Args,
        a: Args,
        caller_depth: u32,
        caller_stack_depth: u32,
    ) -> R<(Value, Body)> {
        let place = self.shared_place();
        let f = self.x.threads[co.at()].function;
        let is_lua = self.is_lua_func(f);
        let guessed = self.guessed_code_of(f);
        let root = if self.releases_tail(f) { NIL } else { f };
        let thread = &mut self.x.threads[co.at()];
        thread.stack[0] = root;
        thread.top = (given.base + given.n) as u32;
        // Compiled code made it of a function it knows, and other such code resumes it with what it knows.
        let way = match thread.trust != Trust::None && self.is_vouched() {
            true => Way::Compiled,
            false => self.way(f, a, true)?,
        };
        if way != Way::Compiled {
            // It is not what that code knows any more: from here on it is anybody's.
            self.x.threads[co.at()].trust = Trust::None;
        }
        let body = self.body_of(&place, f, given, way);
        let body =
            body.unwrap_or_else(|| Box::pin(async move { place.with(|vm| vm.call(f, given)) }));
        let bytes = size_of_val(&*body);
        self.admit(bytes)?;
        self.depth = caller_depth;
        // Lua bodies add `CALL` on entry themselves; resumable builtins add their small native fee.
        self.stack_depth = if is_lua {
            caller_stack_depth
        } else {
            caller_stack_depth.saturating_add(self.nested_stack_cost(f))
        };
        let thread = &mut self.x.threads[co.at()];
        // Once started, `function` stores the guessed frame size instead of rooting the entry closure.
        thread.function = Value(guessed as u64);
        (thread.code, thread.guess_counted) = (bytes as u32, true);
        self.debt += guessed;
        self.count_aside(bytes as isize - guessed);
        Ok((f, body))
    }

    /// Goes back to the one that resumed the running coroutine, with the values that gave.
    #[inline(always)]
    fn settle(&mut self, mut run: Run, polled: Poll<R<usize>>) -> R<Result<usize, Value>> {
        if self.x.retired {
            return Err(self.end(Limit::FuelPerCall));
        }
        let (yield_lua, yield_stack) = if polled.is_pending() {
            let lua = (self.depth.saturating_sub(run.new_resume_base as u32) / CALL)
                .min(u32::from(u16::MAX)) as u16;
            let stack = self
                .stack_depth
                .saturating_sub((run.new_resume_base >> 32) as u32);
            (lua, stack)
        } else {
            (0, 0)
        };
        self.depth = run.depth;
        self.stack_depth = run.stack_depth;
        self.x.resume_base = run.prev_resume_base;
        let ended = match polled {
            Poll::Pending => Ok(self.x.transfer),
            Poll::Ready(Ok(n)) => {
                let out = Args { base: BOTTOM, n };
                self.check_given(run.co, out).map(|()| out)
            }
            Poll::Ready(Err(thrown)) => Err(thrown),
        };
        self.x.trust = run.trust;
        let out = match ended {
            Ok(out) => out,
            Err(thrown) => return self.broken(&run, thrown),
        };
        let mut thread = go_back(&mut self.x, &mut self.stack, &mut self.top, &run);
        if run.at.base + out.n + MARGIN > self.stack.len() {
            let stretched = self.stretch(run.at.base + out.n);
            thread = &mut self.x.threads[run.co.at()];
            if let Err(thrown) = stretched {
                // Nobody gets what it gave: it cannot go on from there.
                thread.status = Status::Dead;
                self.empty_thread(run.co);
                return Err(thrown);
            }
        }
        copy(
            &mut self.stack,
            run.at.base,
            &thread.stack[out.base..out.base + out.n],
        );
        if polled.is_pending() {
            (
                thread.status,
                thread.at,
                thread.yield_lua,
                thread.yield_stack,
            ) = (Status::Suspended, out.base as u32, yield_lua, yield_stack);
            std::mem::swap(&mut thread.body, &mut run.body);
        } else {
            thread.status = Status::Dead;
            self.empty_thread(run.co);
        }
        Ok(Ok(out.n))
    }

    /// What a coroutine gives as it ends. Compiled code may resume any there is, but only knows what those give that such
    /// code made, and only as long as all it goes by is true.
    #[inline]
    fn check_given(&mut self, co: Value, out: Args) -> R<()> {
        let thread = &self.x.threads[co.at()];
        if thread.gives_any || thread.trust != Trust::None && !self.x.broken {
            return Ok(());
        }
        self.doubt();
        self.stray_list(PASSED_OUT, out)
    }

    /// What the compiler takes a coroutine's code to need.
    fn guessed_code_of(&self, f: Value) -> isize {
        let proto = self.funcs[f.at()].proto as usize;
        self.x
            .program
            .protos
            .get(proto)
            .map_or(LIBRARY, |p| p.frame) as isize
    }

    /// Takes from a coroutine that ended what it held. Its stack is kept for the next one, if it is of the size most
    /// have.
    fn empty_thread(&mut self, co: Value) {
        // Only undo the initial guessed debt if `start()` ran and no GC sweep has measured this thread since.
        let thread = &mut self.x.threads[co.at()];
        let guessed = if std::mem::replace(&mut thread.guess_counted, false) {
            thread.function.0 as isize
        } else {
            0
        };
        drop(thread.body.take());
        let stack = std::mem::take(&mut thread.stack);
        let bytes = std::mem::take(&mut thread.code) as isize;
        self.debt -= guessed;
        self.count_aside(guessed - bytes);
        if self.x.stacks.len() < 64 && stack.len() <= 1024 {
            self.x.stacks.push(stack);
        } else {
            self.count_aside(-super::memory::bytes_of(&stack));
        }
        self.forget_trace(co);
        let left = self.x.loads.leave(co.at() as u32);
        self.count_aside(-(left as isize));
    }

    #[cold]
    fn broken(&mut self, run: &Run, thrown: Thrown) -> R<Result<usize, Value>> {
        let error = self.caught(thrown);
        go_back(&mut self.x, &mut self.stack, &mut self.top, run).status = Status::Dead;
        self.empty_thread(run.co);
        let error = error?;
        self.stray_special(RAISED, error)?;
        Ok(Err(error))
    }

    #[cold]
    fn cannot_resume(&mut self, co: Value) -> Value {
        let refused = match self.status(co) {
            Status::Suspended => "C stack overflow",
            Status::Dead => "cannot resume dead coroutine",
            Status::Active if co.at() == self.x.current as usize => {
                "cannot resume running coroutine"
            }
            Status::Active => "cannot resume non-suspended coroutine",
        };
        self.str(refused.as_bytes())
    }
}

/// Swaps the real [`Vm`] back out of a coroutine cell on both normal return and Rust unwinding,
/// retiring the interpreter if unwinding aborted a running coroutine.
struct LendScope<'a> {
    vm: &'a mut Vm,
    cell: &'a Lent<Vm>,
    completed: bool,
}

impl Drop for LendScope<'_> {
    fn drop(&mut self) {
        let mut inner = self.cell.borrow_mut();
        exchange(self.vm, &mut inner);
        (
            self.vm.debt,
            self.vm.top,
            self.vm.depth,
            self.vm.stack_depth,
        ) = (inner.debt, inner.top, inner.depth, inner.stack_depth);
        self.vm.fuel.fill(inner.fuel.left());
        std::mem::swap(&mut inner.stack, &mut self.vm.stack);
        if !self.completed {
            self.vm.x.retired = true;
        }
    }
}

/// Restores `place.0` to the outer coroutine's cell on both normal return and unwinding.
struct PlaceScope<'a> {
    place: &'a Place,
    outer: Option<Shared<Lent<Vm>>>,
}

impl Drop for PlaceScope<'_> {
    fn drop(&mut self) {
        if let Some(outer) = self.outer.take() {
            self.place.0.replace(outer);
        }
    }
}

/// Makes the resumer's stack the current one again.
#[inline(always)]
fn go_back<'t>(
    x: &'t mut super::Cold,
    stack: &mut Box<[Value]>,
    top: &mut usize,
    run: &Run,
) -> &'t mut Thread {
    (x.current, x.nesting) = (run.from, x.nesting - 1);
    match run.traced {
        true => Vm::exchange_traces(x, run.co),
        false => {
            Vm::keep_place(x, run.co);
            x.trace.here = run.prev_here;
        }
    }
    let thread = &mut x.threads[run.co.at()];
    thread.top = *top as u32;
    *top = run.at.base;
    std::mem::swap(stack, &mut thread.stack);
    thread
}

/// Runs a coroutine's code up to its next pause.
#[inline(always)]
fn advance(body: &mut Option<Body>) -> Poll<R<usize>> {
    let Some(body) = body else {
        unreachable!("a coroutine that runs has code");
    };
    body.as_mut().poll(&mut Context::from_waker(Waker::noop()))
}

/// Swaps what two states hold for long: by itself, whole cache lines at a time; inlined, it would be word by word.
#[inline(never)]
fn exchange(a: &mut Vm, b: &mut Vm) {
    use std::mem::swap;
    swap(&mut a.tables, &mut b.tables);
    swap(&mut a.funcs, &mut b.funcs);
    swap(&mut a.cells, &mut b.cells);
    swap(&mut a.strs, &mut b.strs);
    swap(&mut a.s, &mut b.s);
    swap(&mut a.n, &mut b.n);
    swap(&mut a.x, &mut b.x);
}

/// Copies values to a place on a stack: one of them, mostly.
#[inline(always)]
fn copy(stack: &mut [Value], at: usize, values: &[Value]) {
    match values {
        [] => {}
        [one] => stack[at] = *one,
        _ => stack[at..at + values.len()].copy_from_slice(values),
    }
}
