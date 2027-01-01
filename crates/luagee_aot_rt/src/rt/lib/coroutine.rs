//! The coroutine library. `yield` exists only for code compiled to be suspended; elsewhere it is an error.

use std::cmp::Ordering;
use std::sync::Arc;

use luagee_core::base::{
    ERR_COROUTINE_EXPECTED, ERR_YIELD_BOUNDARY, ERR_YIELD_OUTSIDE, STATUS_DEAD, STATUS_NORMAL,
    STATUS_RUNNING, STATUS_SUSPENDED,
};
use luagee_core::fuel::ByteFuel;
use luagee_core::pattern::AnalyzedPattern;
use luagee_core::string::GsubCursor;
use luagee_core::table::{self as core_table, SortMachine};

use super::super::async_rt::{self, Body, Cx, Status};
use super::super::call::{Args, Entry, Said};
use super::super::error::R;
use super::super::string::StrBytes;
use super::super::value::{FALSE, NIL, TRUE, Value};
use super::super::{CALL_DEPTH, STACK_LIMIT, Tm, Vm};
use super::table::HeldSort;

pub const FUNCTIONS: &[(&str, Entry)] = &[
    ("create", create),
    ("isyieldable", |vm, _, a| vm.ret(a, &[FALSE])),
    ("resume", resume),
    ("running", running),
    ("status", status),
    ("wrap", wrap),
    ("yield", yield_),
];

/// Whether a function is the one that has the running coroutine wait.
pub fn waits(f: Value) -> bool {
    f.is_func() && super::describe(f) == Some(("coroutine", "yield"))
}

/// The library functions that a coroutine may be suspended in.
pub fn resumable(f: Value) -> Option<async_rt::Entry> {
    match super::describe(f)? {
        ("coroutine", "yield") => {
            Some(|cx, _, a| Box::pin(async move { async_rt::suspend(&cx, a).await }))
        }
        ("coroutine", "isyieldable") => Some(|cx, _, a| {
            Box::pin(async move {
                cx.with(|vm| {
                    vm.check_c_depth()?;
                    vm.ret(a, &[TRUE])
                })
            })
        }),
        ("_G", "pcall") => Some(|cx, _, a| Box::pin(async move { async_rt::pcall(&cx, a).await })),
        ("_G", "xpcall") => Some(xpcall),
        ("_G", "tostring") => Some(|cx, f, a| Box::pin(tostring(cx, f, a))),
        ("table", "foreach") => Some(|cx, _, a| Box::pin(foreach(cx, a, false))),
        ("table", "foreachi") => Some(|cx, _, a| Box::pin(foreach(cx, a, true))),
        ("table", "move") => Some(|cx, _, a| Box::pin(move_(cx, a))),
        ("table", "sort") => Some(|cx, _, a| Box::pin(sort(cx, a))),
        ("string", "gsub") => Some(|cx, _, a| Box::pin(gsub(cx, a))),
        _ => None,
    }
}

fn xpcall(cx: Cx, _: Value, a: Args) -> Body {
    Box::pin(async move {
        let (f, handler) = cx.with(|vm| -> R<(Value, Value)> {
            let f = vm.check_any(a, 0)?;
            let handler = vm.arg(a, 1);
            if !handler.is_func() {
                return Err(vm.type_error(a, 1, "function"));
            }
            vm.pay(1 + luagee_core::fuel::copy_values(a.n.saturating_sub(2)))?;
            if vm.depth > CALL_DEPTH || vm.stack_depth > STACK_LIMIT || vm.stack_below_floor() {
                return Err(vm.refuse());
            }
            if vm.releases_tail(f) {
                vm.stack[a.base] = NIL;
            }
            Ok((f, handler))
        })?;
        let inner = Args {
            base: a.base + 2,
            n: a.n - 2,
        };
        let (calls, trace_xpcall) = cx.with(|vm| {
            let trace_xpcall = vm.handler_needs_trace(handler);
            if trace_xpcall {
                vm.x.trace.xpcall_depth = vm.x.trace.xpcall_depth.saturating_add(1);
            }
            (vm.trace_depth(), trace_xpcall)
        });
        let outcome = async_rt::nested_protected(&cx, f, inner).await;
        cx.with(|vm| {
            if trace_xpcall {
                vm.x.trace.xpcall_depth = vm.x.trace.xpcall_depth.saturating_sub(1);
            }
            let (n, ok) = match outcome {
                Ok(n) => (n, TRUE),
                Err(thrown) => {
                    vm.top = inner.base;
                    let n = vm.handle_error_for(handler, thrown, calls)?;
                    vm.trace_cut(calls);
                    (n, FALSE)
                }
            };
            vm.stack[a.base] = ok;
            vm.stack.copy_within(inner.base..inner.base + n, a.base + 1);
            Ok(n + 1)
        })
    })
}

async fn tostring(cx: Cx, me: Value, a: Args) -> R<usize> {
    let value = cx.with(|vm| vm.check_any(a, 0))?;
    // A string is itself, whatever its metatable says.
    let handler = cx.with(|vm| match value.is_str() {
        true => NIL,
        false => vm.metamethod(value, Tm::ToString),
    });
    if handler != NIL {
        let (handler, call_args) = cx.with(|vm| {
            vm.pay(1_u64)?;
            vm.top = a.base + 1;
            vm.callable(handler, Args { n: 1, ..a })
                .map_err(|e| vm.finish_native_error(e))
        })?;
        let given = async_rt::nested_replacing(&cx, me, handler, call_args).await;
        return given.map_err(|e| cx.with(|vm| vm.nowhere(e)));
    }
    cx.with(|vm| {
        let text = if value.is_num() {
            vm.num_to_str(value.f())?
        } else {
            vm.tostring_raw(value)
        };
        vm.ret(a, &[text])
    })
}

/// `table.foreach` and `table.foreachi`. The arguments stay on the stack, and above them the key it goes on from: all
/// must be there after the function was suspended.
async fn foreach(cx: Cx, a: Args, numbered: bool) -> R<usize> {
    let key = a.base + a.n;
    let (t, f, border) = cx.with(|vm| {
        let t = vm.check_table(a, 0)?;
        vm.reserve(1)?;
        vm.stack[key] = NIL;
        vm.top = key + 1;
        Ok((t, super::table::check_function(vm, a)?, vm.t(t).border()))
    })?;
    let mut i = 0;
    loop {
        i += 1;
        let next = cx.with(|vm| {
            if !numbered || i <= border {
                vm.pay(1_u64)?;
            }
            match numbered {
                true if i > border => Ok(None),
                true => Ok(Some((Value::int(i), vm.t(t).get_int(i, vm.seed)))),
                false => vm.next(t, vm.stack[key]),
            }
        })?;
        let Some((k, v)) = next else {
            return Ok(0);
        };
        cx.with(|vm| vm.stack[key] = k);
        let given = async_rt::invoke(&cx, f, &[k, v]).await?;
        if given != NIL {
            return cx.with(|vm| vm.ret(a, &[given]));
        }
    }
}

/// `table.move`: validate arguments first, then only run `__eq` when an overlap check is needed.
async fn move_(cx: Cx, a: Args) -> R<usize> {
    let args = cx.with(|vm| super::table::parse_move(vm, a))?;
    let backward = if args.last >= args.first
        && core_table::move_needs_overlap_check(args.first, args.last, args.to)
    {
        if args.target == args.source {
            true
        } else {
            let step = cx.with(|vm| vm.eq_step(args.target, args.source))?;
            async_rt::finish(&cx, step, super::super::Site::NONE)
                .await?
                .truthy()
        }
    } else {
        false
    };
    cx.with(|vm| super::table::finish_move(vm, a, args, backward))
}

/// One comparison step of suspendable `table.sort`: charges comparison fuel and invokes either the comparator
/// closure or `<` (`__lt`) suspendably.
async fn sort_less(cx: &Cx, order: Value, x: Value, y: Value) -> R<bool> {
    cx.with(|vm| vm.pay(1_u64))?;
    if order != NIL {
        let res = async_rt::invoke(cx, order, &[x, y])
            .await
            .map_err(|e| cx.with(|vm| vm.nowhere(e)))?;
        return Ok(res.truthy());
    }
    if x.is_num() && y.is_num() {
        return Ok(x.f() < y.f());
    }
    if x.is_str() && y.is_str() {
        return cx.with(|vm| Ok(vm.cmp_str(x, y)? == Ordering::Less));
    }
    let step = cx.with(|vm| vm.lt_step(x, y, super::super::Site::NONE))?;
    Ok(async_rt::finish(cx, step, super::super::Site::NONE)
        .await?
        .truthy())
}

/// Resumable `table.sort`: drives Lua 5.1's shared `SortMachine` while keeping compared items rooted across yields.
async fn sort(cx: Cx, a: Args) -> R<usize> {
    let (t, order, held, border) = cx.with(|vm| -> R<(Value, Value, usize, i64)> {
        let t = vm.check_table(a, 0)?;
        let order = match vm.arg(a, 1) {
            NIL => NIL,
            less if less.is_func() => less,
            _ => return Err(vm.type_error(a, 1, "function")),
        };
        let held = a.base + a.n;
        vm.reserve(5)?;
        vm.stack[held..held + 5].copy_from_slice(&[NIL, NIL, NIL, t, order]);
        vm.top = held + 5;
        Ok((t, order, held, vm.t(t).border()))
    })?;
    let mut machine = SortMachine::new(border);
    let mut less = false;
    loop {
        let next = cx.with(|vm| machine.next(&mut HeldSort::<true> { vm, t, held }, less))?;
        let Some((x, y)) = next else {
            return Ok(0);
        };
        less = sort_less(&cx, order, x, y).await?;
    }
}

struct ThreadText {
    bytes: Vec<u8>,
    fuel: ByteFuel,
    tracked: u32,
}

impl ThreadText {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            fuel: ByteFuel::new(),
            tracked: 0,
        }
    }

    fn with(
        &mut self,
        vm: &mut Vm,
        f: impl FnOnce(&mut Vm, &mut super::super::Text) -> R<()>,
    ) -> R<()> {
        let mut text =
            vm.take_thread_text(std::mem::take(&mut self.bytes), self.fuel, self.tracked);
        let res = f(vm, &mut text);
        (self.bytes, self.fuel, self.tracked) = vm.put_thread_text(text, self.tracked);
        res
    }

    fn finish(&mut self, vm: &mut Vm, s: Value, count: i64) -> R<(Value, i64)> {
        let mut text =
            vm.take_thread_text(std::mem::take(&mut self.bytes), self.fuel, self.tracked);
        self.tracked = 0;
        let result = if count == 0 {
            Ok((s, 0))
        } else {
            vm.finished(&mut text).map(|res| (res, count))
        };
        vm.keep_text(text);
        result
    }
}

async fn gsub_resolve(cx: &Cx, by: Value, base: usize, n: usize) -> R<Value> {
    if by.is_func() {
        let given = async_rt::nested(cx, by, Args { base, n })
            .await
            .map_err(|e| cx.with(|vm| vm.nowhere(e)))?;
        return Ok(cx.with(|vm| vm.result(Args { base, n }, given)));
    }
    let step = cx.with(|vm| {
        let key = vm.stack[base];
        vm.top = base + n;
        vm.index_step(by, key, super::super::Site::NONE)
    })?;
    let res = async_rt::finish(cx, step, super::super::Site::NONE).await;
    cx.with(|vm| vm.top = base);
    res
}

struct GsubRun {
    s: Value,
    by: Value,
    compiled: Option<Arc<AnalyzedPattern>>,
    source: StrBytes,
    pattern: StrBytes,
    cursor: GsubCursor,
}

enum GsubStart {
    Done(usize),
    Run(GsubRun),
}

fn gsub_setup(vm: &mut Vm, a: Args) -> R<GsubStart> {
    let by = vm.arg(a, 2);
    if by.is_str() || by.is_num() {
        return super::string::gsub(vm, NIL, a).map(GsubStart::Done);
    }
    let (s, p, by, max) = super::string::parse_gsub_args(vm, a)?;
    vm.check_length(vm.str_len(s))?;
    if max <= 0 {
        return vm.ret(a, &[s, Value::int(0)]).map(GsubStart::Done);
    }
    let compiled = vm.compile_cached(p, true)?;
    let (source, pattern) = (vm.str_bytes(s), vm.str_bytes(p));
    let cursor = GsubCursor::new(max, pattern.first() == Some(&b'^'));
    Ok(GsubStart::Run(GsubRun {
        s,
        by,
        compiled,
        source,
        pattern,
        cursor,
    }))
}

/// Resumable `string.gsub`: allows yielding inside replacement functions and table `__index` metamethods.
async fn gsub(cx: Cx, a: Args) -> R<usize> {
    let GsubRun {
        s,
        by,
        compiled,
        source,
        pattern,
        mut cursor,
    } = match cx.with(|vm| gsub_setup(vm, a))? {
        GsubStart::Done(n) => return Ok(n),
        GsubStart::Run(run) => run,
    };

    let base = a.base + a.n;
    let source_len = source.len();
    let mut out = ThreadText::new();

    let work: R<(Value, i64)> = async {
        while let Some(at) = cursor.search_from() {
            let found = cx.with(|vm| {
                vm.search_pattern_bytes(compiled.as_deref(), &source, &pattern, at, true, false)
            })?;
            let Some((start, end, captures)) = found else {
                break;
            };
            let n = cx.with(|vm| -> R<usize> {
                out.with(vm, |vm, text| vm.add(text, &source[at..start]))?;
                vm.pay(1_u64)?;
                if by.is_func() {
                    vm.reserve(captures.len().max(1))?;
                    vm.put_captures(s, &captures, (start, end), true, base)
                } else {
                    vm.reserve(1)?;
                    vm.stack[base] = vm.capture(s, &captures, 0, start, end)?;
                    Ok(1)
                }
            })?;
            let value = gsub_resolve(&cx, by, base, n).await?;
            cx.with(|vm| {
                out.with(vm, |vm, text| {
                    vm.replaced(text, value, &source[start..end])?;
                    vm.burn(0)?;
                    match cursor.replaced(start, end, source_len) {
                        Some(byte) => vm.add(text, &source[byte..=byte]),
                        None => Ok(()),
                    }
                })
            })?;
        }
        let (rest, count) = cursor.finish();
        cx.with(|vm| {
            if count > 0 {
                out.with(vm, |vm, text| vm.add(text, &source[rest..]))?;
            }
            out.finish(vm, s, count)
        })
    }
    .await;

    match work {
        Ok((result, count)) => cx.with(|vm| vm.ret(a, &[result, Value::int(count)])),
        Err(e) => {
            cx.with(|vm| vm.drop_thread_text(out.tracked));
            Err(e)
        }
    }
}

fn check_function(vm: &mut Vm, a: Args) -> R<Value> {
    let f = vm.arg(a, 0);
    if f.is_func() {
        Ok(f)
    } else {
        Err(vm.type_error(a, 0, "function"))
    }
}

fn create(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let f = check_function(vm, a)?;
    let co = vm.new_thread(f)?;
    vm.ret(a, &[co])
}

fn wrap(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let f = check_function(vm, a)?;
    let co = vm.new_thread(f)?;
    vm.pay(luagee_core::fuel::CLOSURE_COST)?;
    let step = vm.native("", "wrap", [co, NIL, NIL]);
    vm.ret(a, &[step])
}

fn check_thread(vm: &mut Vm, a: Args) -> R<Value> {
    let co = vm.arg(a, 0);
    if co.is_thread() {
        Ok(co)
    } else {
        Err(vm.arg_error(0, ERR_COROUTINE_EXPECTED))
    }
}

fn resume(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let ignores = std::mem::take(&mut vm.x.said) == Said::Ignores;
    let co = check_thread(vm, a)?;
    let given = Args {
        base: a.base + 1,
        n: a.n - 1,
    };
    match vm.resume_with_any(co, given, ignores)? {
        Ok(n) => {
            vm.stack[a.base] = TRUE;
            Ok(n + 1)
        }
        Err(error) => vm.ret(a, &[FALSE, error]),
    }
}

pub fn wrap_step(vm: &mut Vm, me: Value, a: Args) -> R<usize> {
    let ignores = std::mem::take(&mut vm.x.said) == Said::Ignores;
    let co = vm.funcs[me.at()].up[0];
    // Keep the wrapper rooted below the resumed coroutine's return base.
    vm.reserve(1)?;
    vm.stack.copy_within(a.base..a.base + a.n, a.base + 1);
    vm.stack[a.base] = me;
    let resumed = Args {
        base: a.base + 1,
        n: a.n,
    };
    vm.top = resumed.base + resumed.n;
    match vm.resume_with_any(co, resumed, ignores)? {
        Ok(n) => {
            vm.stack.copy_within(resumed.base..resumed.base + n, a.base);
            Ok(n)
        }
        // Its caller's position goes in front of a string error, as Lua 5.1 does.
        Err(error) => Err(vm.error_value(error, 1)),
    }
}

fn yield_(vm: &mut Vm, _: Value, _: Args) -> R<usize> {
    Err(vm.error(match vm.x.current {
        0 => ERR_YIELD_OUTSIDE,
        _ => ERR_YIELD_BOUNDARY,
    }))
}

fn running(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let current = match vm.x.current {
        0 => NIL,
        i => Value::thread(i),
    };
    vm.ret(a, &[current])
}

fn status(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let co = check_thread(vm, a)?;
    let text: &[u8] = match vm.status(co) {
        Status::Suspended => STATUS_SUSPENDED,
        Status::Active if co.at() == vm.x.current as usize => STATUS_RUNNING,
        Status::Active => STATUS_NORMAL,
        Status::Dead => STATUS_DEAD,
    };
    vm.ret_str(a, text)
}
