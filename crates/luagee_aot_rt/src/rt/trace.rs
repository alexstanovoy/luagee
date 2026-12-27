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
struct Call {
    function: Value,
    site: Site,
    /// The function whose last call this is, for one that no other called.
    replaced: Value,
}

/// The calls of one coroutine, and where the innermost is.
#[derive(Debug, Default)]
pub struct Trace {
    calls: Vec<Call>,
    here: Site,
}

impl Trace {
    pub(super) fn size(&self) -> isize {
        (self.calls.capacity() * size_of::<Call>()) as isize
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
        let before = self.x.trace.calls.capacity();
        self.x.trace.calls.push(Call {
            function,
            site: *site,
            replaced: NIL,
        });
        if self.x.trace.calls.capacity() > before {
            self.count_calls(before);
        }
    }

    /// Counts what the list of calls grew by, among what the state holds: it goes with its coroutine, and no collection
    /// has to find it.
    #[cold]
    #[inline(never)]
    fn count_calls(&mut self, before: usize) {
        let grown = self.x.trace.calls.capacity() - before;
        self.count_aside((grown * size_of::<Call>()) as isize);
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
            self.trace_call(target, &call.site);
            if self.x.trace.calls.len() == 1 && !self.releases_tail(target) {
                self.x.trace.calls[0].replaced = call.function;
            }
        }
    }

    /// The same for a function that nobody knew before. One that ends in a wait is under way until that is over.
    pub fn trace_last(&mut self, called: Value, site: &Site) {
        let target = if called.is_func() {
            called
        } else {
            self.function_of(called)
        };
        match target == NIL || coroutine::waits(target) {
            true => self.trace_here(site),
            false => self.trace_tail(target),
        }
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
            self.x.trace.here = call.site.unnamed();
        }
    }

    /// The innermost function is at a site.
    pub fn trace_here(&mut self, site: &Site) {
        self.x.trace.here = site.unnamed();
    }

    /// Where the code under way is, as far as that was noted. What a library function does is done where it was called.
    pub(super) fn traced_at(&self) -> Site {
        let is_library = |f: Value| f.is_func() && self.funcs[f.at()].proto >= NATIVE;
        match self.x.trace.calls.last() {
            Some(call) if is_library(call.function) => call.site,
            _ => self.x.trace.here,
        }
    }

    /// How many calls are under way.
    pub fn trace_depth(&self) -> usize {
        self.x.trace.calls.len()
    }

    /// Ends the calls an error came through, up to the one that caught it.
    pub fn trace_cut(&mut self, calls: usize) {
        if let Some(call) = self.x.trace.calls.get(calls) {
            self.x.trace.here = call.site.unnamed();
            self.x.trace.calls.truncate(calls);
        }
    }

    /// Ends all calls: the host goes on, and what it does is done nowhere in the program.
    pub(crate) fn trace_end(&mut self) {
        self.x.trace.calls.clear();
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
            let site = self.x.trace.here;
            self.trace_call(called, &site);
        }
    }

    #[inline]
    pub(super) fn left<T>(&mut self, outcome: &Result<T, super::Thrown>) {
        if self.is_traced() && outcome.is_ok() {
            self.trace_return();
        }
    }

    /// Where the next call of the runtime comes from, and by which event.
    #[inline]
    pub(super) fn handles(&mut self, event: Tm, site: &Site) {
        if self.is_traced() {
            self.x.trace.here = site.of_event(event);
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

    /// The Lua functions under way, the innermost first.
    fn active<'a>(&'a self, trace: &'a Trace) -> impl DoubleEndedIterator<Item = Active<'a>> + 'a {
        let calls = &trace.calls;
        let here = trace.here;
        (0..calls.len())
            .rev()
            .filter(move |&i| {
                let f = calls[i].function;
                f.is_func() && self.funcs[f.at()].proto < NATIVE
            })
            .map(move |i| {
                let call = &calls[i];
                let at = calls.get(i + 1).map_or(here, |next| next.site);
                Active {
                    function: call.function,
                    line: at.line,
                    name: if call.site.names.1 == 0 {
                        b""
                    } else {
                        self.callee(&call.site).1
                    },
                }
            })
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
        let mut active = self.active(&self.x.trace);
        active.next().map(|active| active.function)
    }

    /// Where the running library function was called, as it goes in front of a message.
    #[cfg(feature = "open")]
    pub(super) fn place_of_caller(&self) -> Vec<u8> {
        let call = self.x.trace.calls.last();
        call.map_or_else(Vec::new, |call| self.position(&call.site))
    }

    /// `debug.getinfo` of a level: 1 is the innermost Lua function. Nil when there is none.
    pub(super) fn info_at(&mut self, level: usize) -> R<Value> {
        let active = self.active(&self.x.trace).nth(level.wrapping_sub(1));
        match active {
            Some(active) => self.function_info(active.function, i64::from(active.line)),
            None => Ok(NIL),
        }
    }

    /// The lines of a traceback, of another coroutine or the running one.
    pub(super) fn traceback(&mut self, co: Option<Value>, skip: usize) -> R<Vec<u8>> {
        let mut text = b"stack traceback:".to_vec();
        let trace = co.map_or(Some(&self.x.trace), |co| self.x.traces.get(co.at()));
        // Collect at most FIRST + LAST frames (O(1) memory even on max-depth stacks).
        let (head, tail, truncated) = match trace {
            None => (Vec::new(), Vec::new(), false),
            Some(trace) => {
                let mut iter = self.active(trace).skip(skip);
                let mut head = Vec::with_capacity(FIRST + LAST);
                for call in iter.by_ref().take(FIRST + LAST) {
                    head.push((call.function, call.line, call.name.to_vec()));
                }
                if iter.next().is_none() {
                    (head, Vec::new(), false)
                } else {
                    // More than FIRST + LAST frames: keep FIRST from head and LAST from the end.
                    head.truncate(FIRST);
                    let mut tail: Vec<(Value, u32, Vec<u8>)> = self
                        .active(trace)
                        .rev()
                        .take(LAST)
                        .map(|call| (call.function, call.line, call.name.to_vec()))
                        .collect();
                    tail.reverse();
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
