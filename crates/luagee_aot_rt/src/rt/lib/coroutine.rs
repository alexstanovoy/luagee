//! The coroutine library. `yield` exists only for code compiled to be suspended; elsewhere it is an error.

use luagee_core::base::{
    ERR_COROUTINE_EXPECTED, ERR_YIELD_BOUNDARY, ERR_YIELD_OUTSIDE, STATUS_DEAD, STATUS_NORMAL,
    STATUS_RUNNING, STATUS_SUSPENDED,
};

use super::super::async_rt::{self, Body, Cx, Status};
use super::super::call::{Args, Entry};
use super::super::error::R;
use super::super::facts::PASSED_IN;
use super::super::value::{FALSE, NIL, TRUE, Value};
use super::super::{Tm, Vm};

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
        ("coroutine", "isyieldable") => {
            Some(|cx, _, a| Box::pin(async move { cx.with(|vm| vm.ret(a, &[TRUE])) }))
        }
        ("_G", "pcall") => Some(|cx, _, a| Box::pin(async move { async_rt::pcall(&cx, a).await })),
        ("_G", "xpcall") => Some(xpcall),
        ("_G", "tostring") => Some(|cx, _, a| Box::pin(tostring(cx, a))),
        ("table", "foreach") => Some(|cx, _, a| Box::pin(foreach(cx, a, false))),
        ("table", "foreachi") => Some(|cx, _, a| Box::pin(foreach(cx, a, true))),
        ("table", "move") => Some(|cx, _, a| Box::pin(move_(cx, a))),
        _ => None,
    }
}

fn xpcall(cx: Cx, _: Value, a: Args) -> Body {
    Box::pin(async move {
        let (f, handler) = cx.with(|vm| (vm.arg(a, 0), vm.arg(a, 1)));
        if !handler.is_func() {
            return Err(cx.with(|vm| vm.type_error(a, 1, "function")));
        }
        cx.with(|vm| {
            vm.pay(1 + luagee_core::fuel::copy_values(a.n.saturating_sub(2)))?;
            if vm.releases_tail(f) {
                vm.stack[a.base] = NIL;
            }
            Ok(())
        })?;
        let inner = Args {
            base: a.base + 2,
            n: a.n - 2,
        };
        let calls = cx.with(|vm| vm.trace_depth());
        let outcome = async_rt::nested_protected(&cx, f, inner).await;
        cx.with(|vm| {
            let (n, ok) = match outcome {
                Ok(n) => (n, TRUE),
                Err(thrown) => {
                    vm.top = inner.base;
                    let n = vm.handle_error(handler, thrown)?;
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

async fn tostring(cx: Cx, a: Args) -> R<usize> {
    let value = cx.with(|vm| vm.check_any(a, 0))?;
    // A string is itself, whatever its metatable says.
    let handler = cx.with(|vm| match value.is_str() {
        true => NIL,
        false => vm.metamethod(value, Tm::ToString),
    });
    if handler != NIL {
        cx.with(|vm| vm.pay(1_u64))?;
        let given = async_rt::nested(&cx, handler, Args { n: 1, ..a }).await;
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

/// `table.move`: only comparing its tables may call anything.
async fn move_(cx: Cx, a: Args) -> R<usize> {
    let (target, source) = cx.with(|vm| (vm.arg(a, 4), vm.arg(a, 0)));
    if !target.is_table() || !source.is_table() {
        return cx.with(|vm| super::table::move_with(vm, a, None));
    }
    let step = cx.with(|vm| vm.eq_step(target, source))?;
    let same = async_rt::finish(&cx, step, super::super::Site::NONE)
        .await?
        .truthy();
    cx.with(|vm| super::table::move_with(vm, a, Some(same)))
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
    vm.with_c(|vm| {
        let f = check_function(vm, a)?;
        let co = vm.new_thread(f)?;
        vm.ret(a, &[co])
    })
}

fn wrap(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    vm.with_c(|vm| {
        let f = check_function(vm, a)?;
        let co = vm.new_thread(f)?;
        vm.pay(luagee_core::fuel::CLOSURE_COST)?;
        let step = vm.native("", "wrap", [co, NIL, NIL]);
        vm.ret(a, &[step])
    })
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
    if vm.x.c_depth >= super::super::MAX_C_DEPTH {
        return Err(vm.error("C stack overflow"));
    }
    let co = check_thread(vm, a)?;
    let given = Args {
        base: a.base + 1,
        n: a.n - 1,
    };
    vm.stray_list(PASSED_IN, given)?;
    match vm.resume(co, given)? {
        Ok(n) => {
            vm.stack[a.base] = TRUE;
            Ok(n + 1)
        }
        Err(error) => vm.ret(a, &[FALSE, error]),
    }
}

pub fn wrap_step(vm: &mut Vm, me: Value, a: Args) -> R<usize> {
    let co = vm.funcs[me.at()].up[0];
    vm.stray_list(PASSED_IN, a)?;
    // Keep the wrapper rooted below the resumed coroutine's return base.
    vm.reserve(1)?;
    vm.stack.copy_within(a.base..a.base + a.n, a.base + 1);
    vm.stack[a.base] = me;
    let resumed = Args {
        base: a.base + 1,
        n: a.n,
    };
    vm.top = resumed.base + resumed.n;
    match vm.resume(co, resumed)? {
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
