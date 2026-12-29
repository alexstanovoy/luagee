//! The calls under way, for `debug.traceback` and `debug.getinfo` of a level.
//!
//! Only a program that uses those keeps them: the compiler prints `trace_call` and `trace_return` around its calls.
//! Nothing is taken off when a call fails, so that a message handler finds the calls an error came through.

use std::mem::swap;

use super::call::Args;
use super::error::{R, Site};
use super::lib::coroutine;
use super::value::{NIL, Value};
use super::{NATIVE, Tm, Vm};

/// The calls a traceback shows at its start and its end when there are more than both.
const FIRST: usize = 12;
const LAST: usize = 10;

/// The calls a host is told of.
const TAKEN: usize = 16;

/// A call under way: of what, and from where. The site's first name is what its caller calls it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Call {
    function: Value,
    site: Site,
    /// The function whose last call this is, for one that no other called.
    replaced: Value,
}

/// The calls of one coroutine, and where the innermost is.
#[derive(Debug, Default)]
pub struct Trace {
    calls: Vec<Call>,
    /// Indices into `calls` whose `function` is a Lua function (enables O(1) `getinfo`/`traceback` indexing).
    lua_calls: Vec<u32>,
    pub(super) here: Site,
    /// Active `xpcall` nesting depth on this coroutine (used to force traced evaluation when a dynamically loaded
    /// `xpcall` invokes compiled functions in a program that was not statically traced).
    pub(super) xpcall_depth: u32,
}

impl Trace {
    pub(super) fn size(&self) -> isize {
        (self.calls.capacity() * size_of::<Call>() + self.lua_calls.capacity() * size_of::<u32>())
            as isize
    }

    /// What the collector finds here: a function may be under way that nothing else holds any more.
    pub(super) fn children(&self, gray: &mut Vec<Value>) {
        let calls = self.calls.iter();
        gray.extend(calls.flat_map(|call| [call.function, call.replaced]));
    }
}

/// A Lua function under way: its prototype, the line it is at, and the name it was called by, if any.
struct Active<'a> {
    function: Value,
    line: u32,
    name: &'a [u8],
}

impl Vm {
    /// Goes into what is called at a site.
    pub fn trace_call(&mut self, called: Value, site: &Site) {
        let function = if called.is_func() {
            called
        } else {
            self.function_of(called)
        };
        if function == NIL {
            // Non-callable targets fail at the caller site without entering a callee frame.
            self.trace_here(site);
            return;
        }
        let is_lua = function.is_func() && self.funcs[function.at()].proto < NATIVE;
        let idx = self.x.trace.calls.len() as u32;
        let before = self.x.trace.size();
        self.x.trace.calls.push(Call {
            function,
            site: *site,
            replaced: NIL,
        });
        if is_lua {
            self.x.trace.lua_calls.push(idx);
        }
        let after = self.x.trace.size();
        if after > before {
            self.count_calls(after - before);
        }
    }

    /// Counts what the list of calls grew by, among what the state holds: it goes with its coroutine, and no collection
    /// has to find it.
    #[cold]
    #[inline(never)]
    fn count_calls(&mut self, grown: isize) {
        self.count_aside(grown);
        if self.is_over() {
            self.fall_due();
        }
    }

    /// The same for a call that names nothing: a protected one.
    pub fn trace_unnamed(&mut self, called: Value, site: &Site) {
        self.trace_call(called, &site.unnamed());
    }

    /// A call in tail position takes the place of the one that makes it, and its name.
    pub fn trace_tail(&mut self, called: Value) {
        let target = if called.is_func() {
            called
        } else {
            self.function_of(called)
        };
        if target == NIL {
            // The call itself fails (`NotCallable` / `CallsLoop`): keep the caller's frame.
            return;
        }
        if let Some(call) = self.x.trace.calls.pop() {
            let popped_idx = self.x.trace.calls.len() as u32;
            if self.x.trace.lua_calls.last().copied() == Some(popped_idx) {
                self.x.trace.lua_calls.pop();
            }
            self.trace_call(target, &call.site);
            if self.x.trace.calls.len() == 1 && !self.releases_tail(target) {
                self.x.trace.calls[0].replaced = call.function;
            }
        }
    }

    /// The same for a function that nobody knew before. Returns `true` if a new trace frame was pushed above the
    /// caller (so the caller must call `trace_return()` on normal return); returns `false` if the caller frame was
    /// replaced (`trace_tail`) or left in place without pushing (`trace_here`, e.g. `coroutine.yield` or non-callable).
    pub fn trace_last(&mut self, called: Value, site: &Site) -> bool {
        let target = if called.is_func() {
            called
        } else {
            self.function_of(called)
        };
        if target == NIL || coroutine::waits(target) {
            self.trace_here(site);
            return false;
        }
        if self.replaces_tail_frame(target) {
            self.trace_tail(target);
            return false;
        }
        self.trace_call(target, site);
        true
    }

    /// The same for a call that may have failed.
    #[cold]
    pub fn trace_given(&mut self, given: &R<Args>) {
        if given.is_ok() {
            self.trace_return();
        }
    }

    pub fn trace_return(&mut self) {
        if let Some(call) = self.x.trace.calls.pop() {
            let popped_idx = self.x.trace.calls.len() as u32;
            if self.x.trace.lua_calls.last().copied() == Some(popped_idx) {
                self.x.trace.lua_calls.pop();
            }
            self.x.trace.here = call.site.unnamed();
        }
    }

    /// The innermost function is at a site.
    pub fn trace_here(&mut self, site: &Site) {
        self.x.trace.here = site.unnamed();
    }

    /// Where the code under way is, as far as that was noted. What a library function does is done where it was called.
    pub(crate) fn traced_at(&self) -> Site {
        let is_library = |f: Value| f.is_func() && self.funcs[f.at()].proto >= NATIVE;
        match self.x.trace.calls.last() {
            Some(call) if is_library(call.function) => call.site.unnamed(),
            _ => self.x.trace.here,
        }
    }

    #[inline(always)]
    pub(crate) fn save_here(&self) -> Site {
        self.x.trace.here
    }

    #[inline(always)]
    pub(crate) fn restore_here(&mut self, site: Site) {
        self.x.trace.here = site;
    }

    /// How many calls are under way.
    pub fn trace_depth(&self) -> usize {
        self.x.trace.calls.len()
    }

    /// The function at the top of the active call trace, if any.
    #[inline]
    pub(super) fn top_traced_function(&self) -> Option<Value> {
        self.x.trace.calls.last().map(|call| call.function)
    }

    /// Ends the calls an error came through, up to the one that caught it.
    pub fn trace_cut(&mut self, calls: usize) {
        if let Some(call) = self.x.trace.calls.get(calls) {
            self.x.trace.here = call.site.unnamed();
            self.x.trace.calls.truncate(calls);
            let keep = self
                .x
                .trace
                .lua_calls
                .partition_point(|&idx| (idx as usize) < calls);
            self.x.trace.lua_calls.truncate(keep);
        }
    }

    /// Ends all calls: the host goes on, and what it does is done nowhere in the program.
    pub(crate) fn trace_end(&mut self) {
        self.x.trace.calls.clear();
        self.x.trace.lua_calls.clear();
        self.x.trace.here = *Site::NONE;
    }

    /// The calls an error came through to the host, innermost first, as `chunk:line`. They have ended.
    pub(crate) fn trace_taken(&mut self) -> Vec<String> {
        let calls = self.active(&self.x.trace).take(TAKEN);
        let lines = calls.filter_map(|call| {
            let chunk = self.about(call.function)?.chunk;
            Some(format!("{chunk}:{}", call.line))
        });
        let lines = lines.collect();
        self.trace_end();
        lines
    }

    /// The runtime itself calls a function: a metamethod by its event's name.
    #[inline]
    pub(super) fn entered(&mut self, called: Value) {
        if self.is_traced() {
            let site = self.traced_at();
            self.trace_call(called, &site);
        }
    }

    #[inline]
    pub(super) fn left<T>(&mut self, outcome: &Result<T, super::Thrown>) {
        if self.is_traced() && outcome.is_ok() {
            self.trace_return();
        }
    }

    /// Like [`Vm::entered`], but when the top trace entry is `wrapper` (such as tail-called `tostring`),
    /// replaces it in place so tail-recursive `tostring` keeps `trace.calls` O(1).
    pub(super) fn entered_replacing(&mut self, wrapper: Value, called: Value) -> Option<Call> {
        if !self.is_traced() {
            return None;
        }
        let target = if called.is_func() {
            called
        } else {
            self.function_of(called)
        };
        if target == NIL {
            // Non-callable metamethod fails inside `wrapper`; keep `wrapper`'s C frame on the trace.
            return None;
        }
        if self
            .x
            .trace
            .calls
            .last()
            .is_some_and(|c| c.function == wrapper)
        {
            let prev = self.x.trace.calls.pop().expect("checked");
            let popped_idx = self.x.trace.calls.len() as u32;
            if self.x.trace.lua_calls.last().copied() == Some(popped_idx) {
                self.x.trace.lua_calls.pop();
            }
            self.trace_call(target, &prev.site.unnamed());
            Some(prev)
        } else {
            self.entered(target);
            None
        }
    }

    /// Restores the entry replaced by [`Vm::entered_replacing`] on normal return.
    pub(super) fn left_replacing<T>(
        &mut self,
        prev: Option<Call>,
        outcome: &Result<T, super::Thrown>,
    ) {
        if !self.is_traced() || outcome.is_err() {
            return;
        }
        if let Some(prev) = prev {
            if self.x.trace.calls.pop().is_some() {
                let popped_idx = self.x.trace.calls.len() as u32;
                if self.x.trace.lua_calls.last().copied() == Some(popped_idx) {
                    self.x.trace.lua_calls.pop();
                }
            }
            let idx = self.x.trace.calls.len() as u32;
            let is_lua = prev.function.is_func() && self.funcs[prev.function.at()].proto < NATIVE;
            self.x.trace.calls.push(prev);
            if is_lua {
                self.x.trace.lua_calls.push(idx);
            }
        } else {
            self.trace_return();
        }
    }

    /// Records where the next metamethod call comes from and by which event, returning the prior `here` site.
    #[inline]
    pub(super) fn handles(&mut self, event: Tm, site: &Site) -> Site {
        let prev = self.x.trace.here;
        self.x.trace.here = site.of_event(event);
        prev
    }

    /// Restores the prior `here` site after a metamethod call when call tracing is off.
    #[inline]
    pub(super) fn unhandle(&mut self, prev: Site) {
        if !self.is_traced() {
            self.x.trace.here = prev;
        }
    }

    /// Forgets the calls of a coroutine that ended, or whose place a new one takes.
    pub(super) fn forget_trace(&mut self, co: Value) {
        if let Some(trace) = self.x.traces.get_mut(co.at()) {
            let size = std::mem::take(trace).size();
            self.count_aside(-size);
        }
    }

    /// Begins the record of a coroutine with the call of its function. `current`: it is the one that is kept now.
    #[cold]
    #[inline(never)]
    pub(super) fn trace_start(&mut self, co: Value, f: Value, current: bool) {
        if !current {
            Vm::exchange_traces(&mut self.x, co);
        }
        self.trace_cut(0);
        self.entered(f);
        if !current {
            Vm::exchange_traces(&mut self.x, co);
        }
    }

    /// Exchanges the running coroutine's calls with those of another.
    #[cold]
    #[inline(never)]
    pub(super) fn exchange_traces(x: &mut super::Cold, co: Value) {
        if x.traces.len() <= co.at() {
            x.traces.resize_with(co.at() + 1, Trace::default);
        }
        swap(&mut x.trace, &mut x.traces[co.at()]);
    }

    /// Notes where a coroutine stopped whose only call is its function's. Whoever resumed it says where it is itself
    /// before anybody can ask.
    #[inline(always)]
    pub(super) fn keep_place(x: &mut super::Cold, co: Value) {
        if let Some(own) = x.traces.get_mut(co.at()) {
            own.here = x.trace.here;
        }
    }

    /// The `pos`-th Lua function under way (0 is outermost, `lua_calls.len() - 1` is innermost), in O(1).
    #[inline]
    fn active_at<'a>(&'a self, trace: &'a Trace, pos: usize) -> Active<'a> {
        let i = trace.lua_calls[pos] as usize;
        let call = &trace.calls[i];
        let at = trace.calls.get(i + 1).map_or(trace.here, |next| next.site);
        Active {
            function: call.function,
            line: at.line,
            name: if call.site.names.1 == 0 {
                b""
            } else {
                self.callee(&call.site).1
            },
        }
    }

    /// The Lua functions under way, the innermost first.
    fn active<'a>(&'a self, trace: &'a Trace) -> impl DoubleEndedIterator<Item = Active<'a>> + 'a {
        (0..trace.lua_calls.len())
            .rev()
            .map(move |pos| self.active_at(trace, pos))
    }

    /// The function that is so many calls up from the library function that asks. One in tail position has taken the
    /// place of its caller; of a coroutine's or a program's first function it still is the caller that is meant.
    pub(super) fn caller(&self, level: usize) -> Option<Value> {
        let calls = &self.x.trace.calls;
        let at = calls.len().checked_sub(level + 1);
        match at {
            Some(at) => Some(calls[at].function),
            None if level == 1 && calls.len() == 1 => Some(calls[0].replaced),
            None => None,
        }
        .filter(|f| *f != NIL)
    }

    /// The innermost Lua function under way.
    #[cfg(feature = "open")]
    pub(super) fn innermost(&self) -> Option<Value> {
        self.x
            .trace
            .lua_calls
            .last()
            .map(|&i| self.x.trace.calls[i as usize].function)
    }

    /// Where the running library function was called, as it goes in front of a message.
    #[cfg(feature = "open")]
    pub(super) fn place_of_caller(&self) -> Vec<u8> {
        let call = self.x.trace.calls.last();
        call.map_or_else(Vec::new, |call| self.position(&call.site))
    }

    /// `debug.getinfo` of a level: 1 is the innermost Lua function. Nil when there is none. O(1).
    pub(super) fn info_at(&mut self, level: usize) -> R<Value> {
        if level == 0 {
            return Ok(NIL);
        }
        let Some(pos) = self.x.trace.lua_calls.len().checked_sub(level) else {
            return Ok(NIL);
        };
        let (function, line) = {
            let active = self.active_at(&self.x.trace, pos);
            (active.function, active.line)
        };
        self.function_info(function, i64::from(line))
    }

    /// The lines of a traceback, of another coroutine or the running one. O(1) regardless of stack depth.
    pub(super) fn traceback(&mut self, co: Option<Value>, skip: usize) -> R<Vec<u8>> {
        let mut text = b"stack traceback:".to_vec();
        let trace = co.map_or(Some(&self.x.trace), |co| self.x.traces.get(co.at()));
        // Index at most FIRST + LAST frames directly in O(1).
        let (head, tail, truncated) = match trace {
            None => (Vec::new(), Vec::new(), false),
            Some(trace) => {
                let count = trace.lua_calls.len().saturating_sub(skip);
                if count <= FIRST + LAST {
                    let head = (0..count)
                        .rev()
                        .map(|pos| {
                            let call = self.active_at(trace, pos);
                            (call.function, call.line, call.name.to_vec())
                        })
                        .collect();
                    (head, Vec::new(), false)
                } else {
                    let head = (count - FIRST..count)
                        .rev()
                        .map(|pos| {
                            let call = self.active_at(trace, pos);
                            (call.function, call.line, call.name.to_vec())
                        })
                        .collect();
                    let tail = (0..LAST)
                        .rev()
                        .map(|pos| {
                            let call = self.active_at(trace, pos);
                            (call.function, call.line, call.name.to_vec())
                        })
                        .collect();
                    (head, tail, true)
                }
            }
        };
        let append_frame =
            |vm: &mut Self, text: &mut Vec<u8>, function: Value, line: u32, name: &[u8]| -> R<()> {
                let Some(about) = vm.about(function) else {
                    return Ok(());
                };
                vm.pay(luagee_core::fuel::debug_traceback_frame())?;
                let chunk = about.chunk;
                text.extend_from_slice(format!("\n\t{chunk}:{line}: ").as_bytes());
                match (name, about.line) {
                    (b"", 0) => text.extend_from_slice(b"in main chunk"),
                    (b"", def_line) => text
                        .extend_from_slice(format!("in function <{chunk}:{def_line}>").as_bytes()),
                    (name, _) => text.extend_from_slice(&[b"in function '", name, b"'"].concat()),
                }
                Ok(())
            };
        for (function, line, name) in &head {
            append_frame(self, &mut text, *function, *line, name)?;
        }
        if truncated {
            text.extend_from_slice(b"\n\t...");
            for (function, line, name) in &tail {
                append_frame(self, &mut text, *function, *line, name)?;
            }
        }
        Ok(text)
    }
}
