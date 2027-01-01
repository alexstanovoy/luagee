//! Errors: an empty [`Thrown`] travels up through `Result`, which keeps results in registers; the raised value and how
//! far it has got wait in the [`Vm`].
//!
//! A library function does not know who called it, so its errors are *pending*: the call site they reach adds its
//! position, and the name it called the function by. So does the caller an `error(message, 2)` is about.

use luagee_core::Limit;

use super::dynamic::is_loaded;
use super::value::{NIL, Value};
use super::{Tm, Vm};

pub type R<T> = Result<T, Thrown>;

/// A call did not return. By itself it says that calls nested too deep, which needs no [`Vm`] to say.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[must_use]
pub struct Thrown;

/// What was thrown.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum Kind {
    /// Nothing the [`Vm`] was told of: calls nested too deep. The message is made where it is caught or located.
    #[default]
    Overflow,
    Raised,
    /// An error still this many call sites away from the one that locates it.
    Pending(u64),
    /// An explicit `error(val, level)` / `coroutine.wrap` error still `level` calls away, the library's counted.
    /// `from_host` is true when escaping a host callback's `Vm::call` so its immediate tail-caller
    /// (which remains on the interpreter's frame stack) consumes one level.
    ErrorLevel(u64, bool),
    /// The called value, which is what was thrown until then, leads to no function; the call site may know a name for it.
    NotCallable,
    /// The values `__call` leads to lead to each other.
    CallsLoop,
    /// Out of fuel or memory: no `pcall` catches it.
    Limit(Limit),
    /// No error: compiled code was left in the middle of a function, and the evaluator ran the rest. Its results wait
    /// where [`Vm::given`] says.
    Left,
}

/// What the message of a pending error still lacks.
#[derive(Debug)]
pub(super) enum Pending {
    None,
    Argument(usize, String),
}

/// An error under way.
#[derive(Debug)]
pub(crate) struct Fault {
    kind: Kind,
    pub(crate) value: Value,
    pending: Pending,
    deep: bool,
    err_depth: u32,
    route: Vec<String>,
}

/// Where an operation that can fail is, and how its operands are written. A program has tens of thousands of these, so
/// texts go by their numbers among the program's [`Texts`].
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Site {
    /// The chunk's name as positions print it.
    pub chunk: u32,
    pub line: u32,
    /// `local 'x'`, `field 'y'`, ... or nothing, for each operand; a call's is its function's. The first one's number,
    /// and how many follow each other.
    pub names: (u32, u32),
}

impl Site {
    /// For runtime calls no Lua line makes.
    pub const NONE: &'static Site = &Site {
        chunk: 0,
        line: 0,
        names: (0, 0),
    };

    /// The place as it calls a metamethod: a library function there goes by the event's name.
    pub(super) fn of_event(&self, event: Tm) -> Site {
        Site {
            names: (u32::MAX - event as u32, 1),
            ..*self
        }
    }

    pub(crate) fn unnamed(&self) -> Site {
        Site {
            names: (0, 0),
            ..*self
        }
    }
}

/// The texts of a program: constant strings, names of chunks and of operands. They lie one after the other, because
/// the Rust compiler takes very long over tens of thousands of references.
#[derive(Debug)]
pub struct Texts {
    pub bytes: &'static [u8],
    /// Where each ends. Text 0 is empty.
    pub ends: &'static [u32],
}

/// How a library function that is a metamethod is named in its errors, by the event. Their numbers count down from the
/// last one.
const EVENTS: [&[u8]; 17] = [
    b"metamethod '__index'",
    b"metamethod '__newindex'",
    b"metamethod '__call'",
    b"metamethod '__add'",
    b"metamethod '__sub'",
    b"metamethod '__mul'",
    b"metamethod '__div'",
    b"metamethod '__mod'",
    b"metamethod '__pow'",
    b"metamethod '__unm'",
    b"metamethod '__concat'",
    b"metamethod '__len'",
    b"metamethod '__eq'",
    b"metamethod '__lt'",
    b"metamethod '__le'",
    b"",
    b"metamethod '__tostring'",
];

impl Texts {
    #[must_use]
    pub fn get(&self, number: u32) -> &'static [u8] {
        let end = |i: Option<usize>| {
            i.and_then(|i| self.ends.get(i))
                .map_or(0, |end| *end as usize)
        };
        let i = number as usize;
        self.bytes
            .get(end(i.checked_sub(1))..end(Some(i)))
            .unwrap_or_default()
    }
}

impl Vm {
    /// A text of the program, or of what it loaded, by the chunk a site is in.
    fn site_text(&self, site: &Site, number: u32) -> &[u8] {
        if is_loaded(site.chunk) {
            self.x.loads.text(site.chunk, number)
        } else {
            self.x.program.texts.get(number)
        }
    }

    /// `chunk:line: `, as it goes in front of an error's message.
    pub(super) fn position(&self, site: &Site) -> Vec<u8> {
        let number = if is_loaded(site.chunk) { 0 } else { site.chunk };
        let mut text = self.site_text(site, number).to_vec();
        text.extend_from_slice(format!(":{}: ", site.line).as_bytes());
        text
    }

    /// How a site writes its operand `i`.
    fn operand(&self, site: &Site, i: usize) -> &[u8] {
        let (first, count) = site.names;
        if i >= count as usize {
            return b"";
        }
        match EVENTS.get((u32::MAX - first) as usize) {
            Some(event) => event,
            None => self.site_text(site, first + i as u32),
        }
    }

    /// What a call site calls its function: `kind 'name'` taken apart, up to a NUL as C's strings end.
    pub(super) fn callee(&self, site: &Site) -> (&[u8], &[u8]) {
        let described = self.operand(site, 0);
        let Some(space) = described.iter().position(|b| *b == b' ') else {
            return (b"", b"?");
        };
        let name = &described[space + 2..described.len() - 1];
        let end = name.iter().position(|b| *b == 0).unwrap_or(name.len());
        (&described[..space], &name[..end])
    }
}

impl Vm {
    /// An error of the running library function.
    #[cold]
    pub fn error(&mut self, message: impl AsRef<[u8]>) -> Thrown {
        let message = message.as_ref();
        if let Err(thrown) = self.admit(message.len()) {
            return thrown;
        }
        self.x.err = self.str(message);
        self.x.pending = Pending::None;
        self.x.deep = false;
        self.x.route.clear();
        self.thrown(Kind::Pending(1))
    }

    pub(super) fn thrown(&mut self, kind: Kind) -> Thrown {
        self.x.thrown = kind;
        Thrown
    }

    /// Signals a catchable native/Lua `"stack overflow"` error.
    #[cold]
    pub(crate) fn stack_overflow(&mut self) -> Thrown {
        self.thrown(Kind::Overflow)
    }

    /// An error that is the end of a limit.
    pub(crate) fn end(&mut self, limit: Limit) -> Thrown {
        self.thrown(Kind::Limit(limit))
    }

    /// The limit the error passing through is the end of, if it is one: of the fuel, or of the memory.
    pub(crate) fn ended(&self) -> Option<Limit> {
        match self.x.thrown {
            Kind::Limit(limit) => Some(limit),
            _ => None,
        }
    }

    pub(crate) fn is_spent(&self) -> bool {
        self.ended().is_some()
    }

    /// `bad argument #i to 'name' (message)`, for the zero-based argument `i`.
    #[cold]
    pub fn arg_error(&mut self, i: usize, message: impl Into<String>) -> Thrown {
        self.x.pending = Pending::Argument(i, message.into());
        self.x.deep = false;
        self.x.route.clear();
        self.thrown(Kind::Pending(1))
    }

    /// Raises a value as it is.
    #[cold]
    pub fn raise(&mut self, value: Value) -> Thrown {
        self.x.err = value;
        self.x.deep = false;
        self.thrown(Kind::Raised)
    }

    /// Raises a message at a site of compiled code. What a library function does by itself fails where that was called.
    #[cold]
    pub fn fail(&mut self, site: &Site, message: impl AsRef<[u8]>) -> Thrown {
        let thrown = self.error(message);
        if site.line == 0 {
            thrown
        } else {
            self.at(thrown, site)
        }
    }

    /// Raises an already-built Lua string message at a site (or as a tail-call error when `tail` is true).
    #[cold]
    pub fn fail_value(&mut self, site: &Site, message: Value, tail: bool) -> Thrown {
        let bytes = self.str_bytes(message);
        if tail {
            self.error(&*bytes)
        } else {
            self.fail(site, &*bytes)
        }
    }

    /// `verb a nil value`, naming operand `i` as the site writes it: `verb local 'x' (a nil value)`.
    #[cold]
    pub fn fail_on(&mut self, site: &Site, i: usize, verb: &str, value: Value) -> Thrown {
        let mut message = format!("attempt to {verb} ").into_bytes();
        let name = self.operand(site, i);
        let kind = value.type_name();
        if name.is_empty() {
            message.extend_from_slice(format!("a {kind} value").as_bytes());
        } else {
            // Charge canonical `error_name(ident.len())` matching the interpreter's `name_error_with`.
            let cost = name.iter().position(|&b| b == b' ').map_or(0, |space| {
                let raw = &name[space + 2..name.len().saturating_sub(1)];
                luagee_core::fuel::error_name(raw.len())
            });
            message.extend_from_slice(name);
            message.extend_from_slice(format!(" (a {kind} value)").as_bytes());
            if cost > 0 && self.pay(cost).is_err() {
                return Thrown;
            }
        }
        self.fail(site, message)
    }

    /// Takes a failed call past its call site: a pending error one level up is located here.
    #[cold]
    #[inline(never)]
    pub fn at(&mut self, thrown: Thrown, site: &Site) -> Thrown {
        match self.x.thrown {
            Kind::Raised | Kind::Limit(_) | Kind::Left => return thrown,
            kind @ (Kind::Overflow | Kind::NotCallable | Kind::CallsLoop) => {
                let message = match kind {
                    Kind::Overflow => b"stack overflow".to_vec(),
                    Kind::CallsLoop => b"loop in __call".to_vec(),
                    _ => {
                        let msg = self.not_called(site);
                        if self.is_spent() {
                            return Thrown;
                        }
                        msg
                    }
                };
                let thrown = self.error(message);
                if self.is_spent() {
                    return thrown;
                }
                self.x.deep = kind == Kind::Overflow;
            }
            Kind::Pending(1) | Kind::ErrorLevel(1, _) => {
                self.finish_message(site);
                if self.is_spent() {
                    return Thrown;
                }
            }
            Kind::Pending(level) => return self.thrown(Kind::Pending(level - 1)),
            Kind::ErrorLevel(level, _) => return self.thrown(Kind::ErrorLevel(level - 1, false)),
        }
        if self.x.program.traced && site.line != 0 {
            self.trace_here(site);
        }
        if self.x.err.is_num() {
            let fmt_cost = super::num::number::default_format_fuel(self.x.err.f());
            if fmt_cost > 0 && self.pay(fmt_cost).is_err() {
                return Thrown;
            }
        }
        if site.line != 0 && (self.x.err.is_str() || self.x.err.is_num()) {
            let mut text = self.position(site);
            let length = if self.x.err.is_str() {
                self.str_len(self.x.err)
            } else {
                0
            };
            let prefix_cost = luagee_core::fuel::error_prefix(length);
            if prefix_cost > 0 && self.pay(prefix_cost).is_err() {
                return Thrown;
            }
            if let Err(thrown) = self.admit(length.saturating_mul(2)) {
                return thrown;
            }
            self.append(&mut text, self.x.err);
            self.x.err = self.str(&text);
        } else if self.x.err.is_num() {
            let mut text = Vec::new();
            self.append(&mut text, self.x.err);
            self.x.err = self.str(&text);
        }
        self.thrown(Kind::Raised)
    }

    /// `attempt to call a nil value`, with the name the site has for the value.
    fn not_called(&mut self, site: &Site) -> Vec<u8> {
        let kind = self.x.err.type_name();
        let name = self.operand(site, 0);
        let mut text = b"attempt to call ".to_vec();
        if name.is_empty() || name.starts_with(b"metamethod ") {
            text.extend_from_slice(format!("a {kind} value").as_bytes());
        } else {
            // Charge canonical `error_name(ident.len())` matching `fail_on` and the interpreter's `name_error_with`.
            let cost = name.iter().position(|&b| b == b' ').map_or(0, |space| {
                let raw = &name[space + 2..name.len().saturating_sub(1)];
                luagee_core::fuel::error_name(raw.len())
            });
            text.extend_from_slice(name);
            text.extend_from_slice(format!(" (a {kind} value)").as_bytes());
            if cost > 0 {
                let _ = self.pay(cost);
            }
        }
        text
    }

    /// Words a pending argument error with the name the site calls the function by.
    fn finish_message(&mut self, site: &Site) {
        let Pending::Argument(i, message) = std::mem::replace(&mut self.x.pending, Pending::None)
        else {
            return;
        };
        let (kind, name) = self.callee(site);
        let name_cost = luagee_core::fuel::error_name(name.len());
        let method = kind == b"method";
        let mut text = Vec::new();
        if method && i == 0 {
            text.extend_from_slice(b"calling '");
            text.extend_from_slice(name);
            text.extend_from_slice(format!("' on bad self ({message})").as_bytes());
        } else {
            let argument = if method { i } else { i + 1 };
            text.extend_from_slice(format!("bad argument #{argument} to '").as_bytes());
            text.extend_from_slice(name);
            text.extend_from_slice(format!("' ({message})").as_bytes());
        }
        if name_cost > 0 && self.pay(name_cost).is_err() {
            return;
        }
        self.x.err = self.str(&text);
    }

    /// Passes an error on from a call in tail position: the caller's own call is what remains of it.
    #[cold]
    pub fn in_tail(&mut self, thrown: Thrown, site: &Site) -> Thrown {
        match self.x.thrown {
            Kind::NotCallable | Kind::CallsLoop => self.at(thrown, site),
            Kind::ErrorLevel(1, true) => self.at(thrown, site),
            Kind::ErrorLevel(level, true) => self.thrown(Kind::ErrorLevel(level - 1, false)),
            _ => thrown,
        }
    }

    /// Takes an error past a library function: that is a level, too, and has no position to add.
    pub fn nowhere(&mut self, thrown: Thrown) -> Thrown {
        match self.x.thrown {
            Kind::ErrorLevel(level @ 2.., _) => self.thrown(Kind::ErrorLevel(level - 1, false)),
            _ => self.unplaced(thrown),
        }
    }

    /// The same for one whose place the function it called took, as `tostring`'s: it is no level.
    pub(super) fn nowhere_replaced(&mut self, thrown: Thrown) -> Thrown {
        match self.x.thrown {
            Kind::ErrorLevel(_, _) => thrown,
            _ => self.unplaced(thrown),
        }
    }

    /// Ends the travel of an error: no position is added.
    fn unplaced(&mut self, thrown: Thrown) -> Thrown {
        match self.x.thrown {
            Kind::Raised | Kind::Limit(_) | Kind::Left => thrown,
            Kind::Overflow
            | Kind::NotCallable
            | Kind::CallsLoop
            | Kind::Pending(1)
            | Kind::ErrorLevel(1, _) => self.at(thrown, Site::NONE),
            Kind::Pending(_) | Kind::ErrorLevel(_, _) => {
                if self.x.err.is_num() {
                    let fmt_cost = super::num::number::default_format_fuel(self.x.err.f());
                    if fmt_cost > 0 && self.pay(fmt_cost).is_err() {
                        return Thrown;
                    }
                    let mut text = Vec::new();
                    self.append(&mut text, self.x.err);
                    self.x.err = self.str(&text);
                }
                self.thrown(Kind::Raised)
            }
        }
    }

    /// Normalizes an error raised by a native callee invoked from another native (`require` -> searcher,
    /// `module` -> option, `print`/`format`/`buffer:put` -> `__tostring`), keeping unlocated runtime errors
    /// `Pending(1)` so the enclosing builtin's Lua call site prepends `file:line:` (matching the interpreter).
    #[cold]
    #[inline(never)]
    pub(crate) fn finish_native_error(&mut self, thrown: Thrown) -> Thrown {
        match self.x.thrown {
            Kind::Raised | Kind::Limit(_) | Kind::Left => thrown,
            Kind::Overflow | Kind::NotCallable | Kind::CallsLoop => {
                let kind = self.x.thrown;
                let message = match kind {
                    Kind::Overflow => b"stack overflow".to_vec(),
                    Kind::CallsLoop => b"loop in __call".to_vec(),
                    _ => self.not_called(Site::NONE),
                };
                if self.is_spent() {
                    return Thrown;
                }
                let thrown = self.error(message);
                if !self.is_spent() {
                    self.x.deep = kind == Kind::Overflow;
                }
                thrown
            }
            Kind::Pending(1) => {
                self.finish_message(Site::NONE);
                thrown
            }
            Kind::Pending(_) | Kind::ErrorLevel(_, _) => self.nowhere(thrown),
        }
    }

    /// Strips any pending/unlocated native error escaping a Lua function entered across a C/host boundary
    /// (matching the interpreter's `locate_tail` seeing `FRAME_BOUNDARY` -> `locate_nowhere`). One about a caller of the
    /// host's function travels on: [`Vm::locate_host_call`] counts that function.
    #[cold]
    pub(crate) fn finish_host_lua_error(&mut self, thrown: Thrown) -> Thrown {
        match self.x.thrown {
            Kind::Pending(_) | Kind::ErrorLevel(1, _) => self.nowhere(thrown),
            _ => thrown,
        }
    }

    /// Locates an error raised inside a host callback's [`crate::host::Vm::call`] at the active Lua caller's
    /// unnamed `site` (matching the interpreter's `call_callback` `self.locate(error, None)`).
    #[cold]
    #[inline(never)]
    pub(crate) fn locate_host_call(&mut self, thrown: Thrown, site: &Site) -> Thrown {
        match self.x.thrown {
            Kind::Raised | Kind::Limit(_) | Kind::Left => thrown,
            Kind::Overflow | Kind::NotCallable | Kind::CallsLoop | Kind::Pending(1) => {
                self.at(thrown, site)
            }
            Kind::ErrorLevel(1, _) => self.nowhere(thrown),
            // The host's function is the last call of the record, if that is kept: it knows who called that function.
            Kind::ErrorLevel(_, _) if self.is_host_on_record() => {
                let thrown = self.place_by_record(thrown, self.trace_depth());
                self.unplaced(thrown)
            }
            Kind::ErrorLevel(2, _) => {
                self.x.thrown = Kind::ErrorLevel(1, false);
                self.at(thrown, site)
            }
            Kind::ErrorLevel(level, _) => self.thrown(Kind::ErrorLevel(level - 1, true)),
            Kind::Pending(_) => self.nowhere(thrown),
        }
    }

    /// The value a protected call gives for an error, unless nothing may catch it.
    pub fn caught(&mut self, thrown: Thrown) -> R<Value> {
        debug_assert!(
            self.x.thrown != Kind::Left,
            "whoever calls compiled code takes what it gave"
        );
        let thrown = self.unplaced(thrown);
        if self.is_spent() {
            return Err(thrown);
        }
        // The next error may be one that says nothing.
        self.x.thrown = Kind::Overflow;
        self.x.err_depth = u32::MAX;
        self.x.route.clear();
        Ok(std::mem::replace(&mut self.x.err, NIL))
    }

    /// The same for the call at depth `calls` of the record, which a protected call made.
    pub fn caught_for(&mut self, thrown: Thrown, calls: usize) -> R<Value> {
        let thrown = self.place_by_record(thrown, calls);
        self.caught(thrown)
    }

    /// Places an `error(message, level)` that is about a function outside of the protected call it reached: the failed
    /// call at depth `calls` is still on the record, and so are those that led to it.
    #[cold]
    pub(super) fn place_by_record(&mut self, thrown: Thrown, calls: usize) -> Thrown {
        // The first level is the protected call itself, which a record with gaps may lack.
        let Kind::ErrorLevel(level @ 2.., _) = self.x.thrown else {
            return thrown;
        };
        let Some(site) = self.trace_site_for_pcall_error(calls, level) else {
            return thrown;
        };
        self.x.thrown = Kind::ErrorLevel(1, false);
        self.at(thrown, &site)
    }

    /// Takes the error under way out of the state, which is then as if nothing had failed: what fails next may be calls
    /// nested too deep, which nobody tells it of.
    pub(crate) fn set_aside(&mut self) -> Fault {
        Fault {
            kind: std::mem::take(&mut self.x.thrown),
            value: std::mem::replace(&mut self.x.err, NIL),
            pending: std::mem::replace(&mut self.x.pending, Pending::None),
            deep: std::mem::take(&mut self.x.deep),
            err_depth: std::mem::replace(&mut self.x.err_depth, u32::MAX),
            route: std::mem::take(&mut self.x.route),
        }
    }

    /// Leaves nothing of an error that is over.
    #[inline(always)]
    pub(crate) fn forget_error(&mut self) {
        // Nearly always there was none.
        if !matches!(self.x.thrown, Kind::Overflow)
            || self.x.err != NIL
            || self.x.err_depth != u32::MAX
        {
            _ = self.set_aside();
        }
    }

    /// Puts it back.
    pub(crate) fn resume_error(&mut self, fault: Fault) {
        self.x.thrown = fault.kind;
        self.x.err = fault.value;
        self.x.pending = fault.pending;
        self.x.deep = fault.deep;
        self.x.err_depth = fault.err_depth;
        self.x.route = fault.route;
    }

    /// What an error that ends the program says: its text, or what it is when it is none.
    pub fn uncaught(&mut self, error: Value) -> String {
        if error.is_str() || error.is_num() || error == NIL {
            let text = self.tostring_raw(error);
            return String::from_utf8_lossy(self.bytes(text, &mut [0; 8])).into_owned();
        }
        format!("(error object is a {} value)", error.type_name())
    }
}

/// Formats an operand description (`local 'x'`, `method 'm'`, ...) up to the first NUL byte.
#[doc(hidden)]
pub fn named_operand(kind: &str, name: &[u8]) -> Vec<u8> {
    let name = name.split(|b| *b == 0).next().unwrap_or_default();
    [kind.as_bytes(), b" '", name, b"'"].concat()
}
