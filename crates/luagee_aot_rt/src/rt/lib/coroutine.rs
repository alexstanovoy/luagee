//! The coroutine library. `yield` exists only for code compiled to be suspended; elsewhere it is an error.

use std::cmp::Ordering;

use luagee_core::base::{
    ERR_COROUTINE_EXPECTED, ERR_YIELD_BOUNDARY, ERR_YIELD_OUTSIDE, STATUS_DEAD, STATUS_NORMAL,
    STATUS_RUNNING, STATUS_SUSPENDED,
};
use luagee_core::fuel::ByteFuel;
use luagee_core::pattern::search_analyzed_or_fallback_with_stack_guard;
use luagee_core::string as core_str;
use luagee_core::table as core_table;
use luagee_core::work::NoWork;

use super::super::async_rt::{self, Body, Cx, Status};
use super::super::call::{Args, Entry};
use super::super::error::{R, Thrown};
use super::super::facts::PASSED_IN;
use super::super::value::{FALSE, NIL, TRUE, Value};
use super::super::{CALL_DEPTH, STACK_LIMIT, Tm, Vm};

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
                return Err(Thrown);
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

const SORT_LEFT: usize = 0;
const SORT_RIGHT: usize = 1;
const SORT_PIVOT: usize = 2;

/// One comparison step of suspendable `table.sort`: roots the items being compared, charges comparison fuel,
/// and invokes either the comparator closure or `<` (`__lt`) suspendably.
async fn sort_less(
    cx: &Cx,
    order: Value,
    held: usize,
    (x, xp): (Value, usize),
    (y, yp): (Value, usize),
) -> R<bool> {
    cx.with(|vm| {
        vm.stack[held + xp] = x;
        vm.stack[held + yp] = y;
        vm.pay(1_u64)
    })?;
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

/// Resumable `table.sort`: runs Lua 5.1's exact quicksort while keeping compared items rooted across yields.
async fn sort(cx: Cx, a: Args) -> R<usize> {
    let (t, order, held, mut high) = cx.with(|vm| -> R<(Value, Value, usize, i64)> {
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
    let mut ranges: Vec<(i64, i64)> = Vec::new();
    let mut low = 1_i64;
    loop {
        while low >= high {
            let Some(range) = ranges.pop() else {
                return Ok(0);
            };
            (low, high) = range;
        }
        let (a_val, b_val) = cx.with(|vm| (vm.at_int(t, low), vm.at_int(t, high)));
        if sort_less(&cx, order, held, (b_val, SORT_RIGHT), (a_val, SORT_LEFT)).await? {
            cx.with(|vm| -> R<()> {
                vm.put_int(t, low, b_val)?;
                vm.put_int(t, high, a_val)
            })?;
        }
        if high - low == 1 {
            low = high;
            continue;
        }
        let middle = i64::midpoint(low, high);
        let (m_val, l_val) = cx.with(|vm| (vm.at_int(t, middle), vm.at_int(t, low)));
        if sort_less(&cx, order, held, (m_val, SORT_PIVOT), (l_val, SORT_LEFT)).await? {
            cx.with(|vm| -> R<()> {
                vm.put_int(t, middle, l_val)?;
                vm.put_int(t, low, m_val)
            })?;
        } else {
            let h_val = cx.with(|vm| vm.at_int(t, high));
            if sort_less(&cx, order, held, (h_val, SORT_RIGHT), (m_val, SORT_PIVOT)).await? {
                cx.with(|vm| -> R<()> {
                    vm.put_int(t, middle, h_val)?;
                    vm.put_int(t, high, m_val)
                })?;
            }
        }
        if high - low == 2 {
            low = high;
            continue;
        }
        let pivot = cx.with(|vm| -> R<Value> {
            let pivot = vm.at_int(t, middle);
            let other = vm.at_int(t, high - 1);
            vm.stack[held + SORT_PIVOT] = pivot;
            vm.put_int(t, middle, other)?;
            vm.put_int(t, high - 1, pivot)?;
            Ok(pivot)
        })?;
        let (mut i, mut j) = (low, high - 1);
        let split = loop {
            i += 1;
            let mut left = cx.with(|vm| {
                let v = vm.at_int(t, i);
                vm.stack[held + SORT_LEFT] = v;
                v
            });
            while sort_less(&cx, order, held, (left, SORT_LEFT), (pivot, SORT_PIVOT)).await? {
                if i >= high {
                    return Err(cx.with(|vm| vm.error(core_table::ERR_INVALID_ORDER)));
                }
                i += 1;
                left = cx.with(|vm| {
                    let v = vm.at_int(t, i);
                    vm.stack[held + SORT_LEFT] = v;
                    v
                });
            }
            j -= 1;
            let mut right = cx.with(|vm| {
                let v = vm.at_int(t, j);
                vm.stack[held + SORT_RIGHT] = v;
                v
            });
            while sort_less(&cx, order, held, (pivot, SORT_PIVOT), (right, SORT_RIGHT)).await? {
                if j <= low {
                    return Err(cx.with(|vm| vm.error(core_table::ERR_INVALID_ORDER)));
                }
                j -= 1;
                right = cx.with(|vm| {
                    let v = vm.at_int(t, j);
                    vm.stack[held + SORT_RIGHT] = v;
                    v
                });
            }
            if j < i {
                cx.with(|vm| -> R<()> {
                    let (last, mid) = (vm.at_int(t, high - 1), vm.at_int(t, i));
                    vm.put_int(t, high - 1, mid)?;
                    vm.put_int(t, i, last)
                })?;
                break i;
            }
            cx.with(|vm| -> R<()> {
                vm.put_int(t, i, right)?;
                vm.put_int(t, j, left)
            })?;
        };
        if split - low < high - split {
            ranges.push((split + 1, high));
            high = split - 1;
        } else {
            ranges.push((low, split - 1));
            low = split + 1;
        }
    }
}

/// Resumable `string.gsub`: allows yielding inside replacement functions and table `__index` metamethods.
async fn gsub(cx: Cx, a: Args) -> R<usize> {
    let setup = cx.with(|vm| -> R<Option<(Value, Value, Value, i64)>> {
        let (s, p) = (vm.check_str(a, 0)?, vm.check_str(a, 1)?);
        let by = vm.arg(a, 2);
        if by.is_str() || by.is_num() {
            return Ok(None);
        }
        if !(by.is_table() || by.is_func()) {
            return Err(vm.arg_error(2, core_str::ERR_GSUB_REPLACEMENT_TYPE));
        }
        let max = match vm.arg(a, 3) {
            NIL => i64::MAX,
            _ => vm.check_int(a, 3)?,
        };
        Ok(Some((s, p, by, max)))
    })?;
    let Some((s, p, by, max)) = setup else {
        return cx.with(|vm| super::string::gsub(vm, NIL, a));
    };
    let (compiled, source, pattern, max_depth) = cx.with(|vm| -> R<_> {
        vm.check_length(vm.str_len(s))?;
        if max <= 0 {
            return Ok((None, None, None, 0));
        }
        let compiled = vm.compile_cached(p, true)?;
        let source = vm.str_bytes(s);
        let pattern = vm.str_bytes(p);
        let max_depth = vm.x.limits.pattern_depth;
        Ok((compiled, Some(source), Some(pattern), max_depth))
    })?;
    let (Some(source), Some(pattern)) = (source, pattern) else {
        return cx.with(|vm| vm.ret(a, &[s, Value::int(0)]));
    };

    let anchored = pattern.first() == Some(&b'^');
    let source_len = source.len();
    let base = a.base + a.n;
    let mut out_bytes = Vec::new();
    let mut out_fuel = ByteFuel::new();
    let mut tracked = 0_u32;

    let work: R<(Value, i64)> = async {
        let (mut at, mut copied, mut count) = (0_usize, 0_usize, 0_i64);
        while count < max {
            let found = cx.with(|vm| {
                let guard = vm.stack_floor_guard();
                vm.with_core_fuel(|fuel| {
                    search_analyzed_or_fallback_with_stack_guard(
                        compiled.as_deref(),
                        &source,
                        &pattern,
                        at,
                        true,
                        false,
                        max_depth,
                        &mut fuel.left,
                        fuel.limit,
                        &mut NoWork,
                        guard,
                    )
                })
                .map_err(|e| vm.pattern_error(e))
            })?;
            let Some((start, end, captures)) = found else {
                break;
            };
            let n = cx.with(|vm| -> R<usize> {
                let mut text =
                    vm.take_thread_text(std::mem::take(&mut out_bytes), out_fuel, tracked);
                let added = vm.add(&mut text, &source[copied..start]);
                (out_bytes, out_fuel, tracked) = vm.put_thread_text(text, tracked);
                added?;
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
            count += 1;

            let value = if by.is_func() {
                let given = async_rt::nested(&cx, by, Args { base, n })
                    .await
                    .map_err(|e| cx.with(|vm| vm.nowhere(e)))?;
                cx.with(|vm| vm.result(Args { base, n }, given))
            } else {
                let step = cx.with(|vm| {
                    let key = vm.stack[base];
                    vm.top = base + n;
                    vm.index_step(by, key, super::super::Site::NONE)
                })?;
                let res = async_rt::finish(&cx, step, super::super::Site::NONE).await;
                cx.with(|vm| vm.top = base);
                res?
            };

            cx.with(|vm| -> R<()> {
                let mut text =
                    vm.take_thread_text(std::mem::take(&mut out_bytes), out_fuel, tracked);
                let step_res = (|| -> R<()> {
                    vm.replaced(&mut text, value, &source[start..end])?;
                    vm.burn(0)?;
                    if end == start && start < source_len {
                        vm.add(&mut text, &source[start..start + 1])?;
                    }
                    Ok(())
                })();
                (out_bytes, out_fuel, tracked) = vm.put_thread_text(text, tracked);
                step_res
            })?;

            copied = end;
            if end > start {
                at = end;
            } else if start < source_len {
                at = start + 1;
                copied = at;
            } else {
                break;
            }
            if anchored {
                break;
            }
        }
        cx.with(|vm| -> R<(Value, i64)> {
            let mut text = vm.take_thread_text(std::mem::take(&mut out_bytes), out_fuel, tracked);
            tracked = 0;
            let res = (|| -> R<(Value, i64)> {
                if count > 0 {
                    vm.add(&mut text, &source[copied..source_len])?;
                }
                let result = if count == 0 {
                    s
                } else {
                    vm.finished(&mut text)?
                };
                Ok((result, count))
            })();
            vm.keep_text(text);
            res
        })
    }
    .await;

    match work {
        Ok((result, count)) => cx.with(|vm| vm.ret(a, &[result, Value::int(count)])),
        Err(e) => {
            cx.with(|vm| vm.drop_thread_text(tracked));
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
    let co = check_thread(vm, a)?;
    let given = Args {
        base: a.base + 1,
        n: a.n - 1,
    };
    vm.stray_list(PASSED_IN, given)?;
    match vm.resume_inner(co, given)? {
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
    match vm.resume_inner(co, resumed)? {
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
