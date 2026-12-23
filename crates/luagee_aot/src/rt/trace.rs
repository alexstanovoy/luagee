//! The calls under way, for `debug.traceback` and `debug.getinfo` of a level.
//!
//! Only a program that uses those keeps them: the compiler prints `trace_call` and `trace_return` around its calls.
//! Nothing is taken off when a call fails, so that a message handler finds the calls an error came through.

use std::mem::swap;

use super::error::{R, Site};
use super::value::{NIL, Value};
use super::{NATIVE, Tm, Vm};

/// The calls a traceback shows at its start and its end when there are more than both.
const FIRST: usize = 12;
const LAST: usize = 10;

/// A call under way: of what, and from where. The site's first name is what its caller calls it.
#[derive(Clone, Copy, Debug)]
struct Call {
    function: Value,
    site: Site,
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
        gray.extend(self.calls.iter().map(|call| call.function));
    }
}

/// A Lua function under way: its prototype, the line it is at, and the name it was called by, if any.
struct Active {
    function: Value,
    line: u32,
    name: &'static [u8],
}

impl Vm {
    /// Goes into what is called at a site.
    pub fn trace_call(&mut self, called: Value, site: &Site) {
        let function = if called.is_func() {
            called
        } else {
            self.metamethod(called, Tm::Call)
        };
        let before = self.x.trace.calls.capacity();
        self.x.trace.calls.push(Call {
            function,
            site: *site,
        });
        let grown = self.x.trace.calls.capacity() - before;
        self.stack_grew((grown * size_of::<Call>()) as isize);
    }

    /// The same for a call that names nothing: a protected one.
    pub fn trace_unnamed(&mut self, called: Value, site: &Site) {
        self.trace_call(called, &site.unnamed());
    }

    /// A call in tail position takes the place of the one that makes it, and its name.
    pub fn trace_tail(&mut self, called: Value) {
        if let Some(call) = self.x.trace.calls.pop() {
            self.trace_call(called, &call.site);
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

    /// The runtime itself calls a function: a metamethod by its event's name.
    #[inline]
    pub(super) fn entered(&mut self, called: Value) {
        if self.x.program.traced {
            let site = self.x.trace.here;
            self.trace_call(called, &site);
        }
    }

    #[inline]
    pub(super) fn left<T>(&mut self, outcome: &Result<T, super::Thrown>) {
        if self.x.program.traced && outcome.is_ok() {
            self.trace_return();
        }
    }

    /// Where the next call of the runtime comes from, and by which event.
    #[inline]
    pub(super) fn handles(&mut self, event: Tm, site: &Site) {
        if self.x.program.traced {
            self.x.trace.here = site.of_event(event);
        }
    }

    /// Forgets the calls of a coroutine that ended, or whose place a new one takes.
    pub(super) fn forget_trace(&mut self, co: Value) {
        if let Some(trace) = self.x.traces.get_mut(co.at()) {
            *trace = Trace::default();
        }
    }

    /// Exchanges the running coroutine's calls with those of another.
    #[inline(always)]
    pub(super) fn swap_trace(x: &mut super::Cold, co: Value) {
        if x.program.traced {
            Vm::exchange_traces(x, co);
        }
    }

    #[cold]
    #[inline(never)]
    fn exchange_traces(x: &mut super::Cold, co: Value) {
        if x.traces.len() <= co.at() {
            x.traces.resize_with(co.at() + 1, Trace::default);
        }
        swap(&mut x.trace, &mut x.traces[co.at()]);
    }

    /// The Lua functions under way, the innermost first.
    fn active<'a>(&'a self, trace: &'a Trace) -> impl Iterator<Item = Active> + 'a {
        let outer = trace.calls.iter().skip(1).map(|call| call.site);
        let places: Vec<Site> = outer.chain([trace.here]).collect();
        let calls = trace.calls.iter().zip(places).rev();
        calls
            .filter(|(call, _)| {
                call.function.is_func() && self.funcs[call.function.at()].proto < NATIVE
            })
            .map(|(call, at)| Active {
                function: call.function,
                line: at.line,
                name: if call.site.names.1 == 0 {
                    b""
                } else {
                    self.x.program.callee(&call.site).1
                },
            })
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
    pub(super) fn traceback(&self, co: Option<Value>, skip: usize, text: &mut Vec<u8>) {
        let trace = co.map_or(Some(&self.x.trace), |co| self.x.traces.get(co.at()));
        let calls: Vec<Active> = trace
            .into_iter()
            .flat_map(|trace| self.active(trace))
            .skip(skip)
            .collect();
        let hidden = if calls.len() > FIRST + LAST {
            FIRST..calls.len() - LAST
        } else {
            0..0
        };
        for (i, call) in calls.iter().enumerate() {
            if hidden.contains(&i) {
                text.extend_from_slice(if i == hidden.start { b"\n\t..." } else { b"" });
                continue;
            }
            let proto = &self.x.program.protos[self.funcs[call.function.at()].proto as usize];
            let chunk = luagee::aot::chunk_id(self.x.program.texts.get(proto.source));
            text.extend_from_slice(format!("\n\t{chunk}:{}: ", call.line).as_bytes());
            match (call.name, proto.line) {
                (b"", 0) => text.extend_from_slice(b"in main chunk"),
                (b"", line) => {
                    text.extend_from_slice(format!("in function <{chunk}:{line}>").as_bytes())
                }
                (name, _) => text.extend_from_slice(&[b"in function '", name, b"'"].concat()),
            }
        }
    }
}
