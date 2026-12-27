//! Coroutines: resumable across Lua frames, metamethods, protected calls, and resumable stdlib callbacks via
//! heap continuation frames; yields across non-resumable native/C/finalizer boundaries are rejected.

use luagee_core::base::{
    ERR_COROUTINE_EXPECTED, ERR_YIELD_OUTSIDE, STATUS_DEAD, STATUS_NORMAL, STATUS_RUNNING,
    STATUS_SUSPENDED,
};

use crate::value::{LocalHandle, SLOT_BYTES, SlotVal};
use crate::vm::{Args, LuaError, ThreadStatus, Vm, YIELD_BOUNDARY_ERROR};

pub(super) fn open(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    vm.library(
        "coroutine",
        &[
            ("create", create),
            ("isyieldable", isyieldable),
            ("resume", resume),
            ("running", running),
            ("status", status),
            ("wrap", wrap),
            ("yield", yield_),
        ],
    )
}

fn create_thread(vm: &mut Vm, args: Args) -> Result<LocalHandle, LuaError> {
    let function = vm.arg_slot(args, 0);
    if !matches!(function, SlotVal::Function(_)) {
        return Err(vm.arg_type_error(args, 0, "function"));
    }
    let thread = vm.new_thread(function)?;
    let env = vm.thread_env(vm.current);
    vm.set_thread_env(thread, env);
    Ok(thread)
}

fn create(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let thread = create_thread(vm, args)?;
    vm.results_slots(&[SlotVal::Thread(thread)])
}

fn resume_transfer(
    vm: &mut Vm,
    co: LocalHandle,
    args: Args,
    first: usize,
) -> Result<Result<Vec<SlotVal>, SlotVal>, LuaError> {
    let count = args.count.saturating_sub(first);
    vm.charge_fuel(1)?;
    let bytes = count
        .checked_mul(SLOT_BYTES)
        .ok_or(LuaError::Limit(crate::Limit::Memory))?;
    vm.add_transient(bytes)?;
    let values: Vec<SlotVal> = (first..args.count).map(|i| vm.arg_slot(args, i)).collect();
    let result = vm.resume(co, values);
    vm.heap.release_transient(bytes);
    result
}

fn resume(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let SlotVal::Thread(co) = vm.arg_slot(args, 0) else {
        return Err(vm.arg_error(args, 0, ERR_COROUTINE_EXPECTED));
    };
    match resume_transfer(vm, co, args, 1)? {
        Ok(results) => vm.push_prefixed_results_vec(SlotVal::Boolean(true), results),
        Err(error) => vm.results_slots(&[SlotVal::Boolean(false), error]),
    }
}

fn wrap_step(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let SlotVal::Thread(co) = vm.native_upvalue(args, 0) else {
        unreachable!("wrap keeps its coroutine")
    };
    match resume_transfer(vm, co, args, 0)? {
        Ok(results) => vm.push_results_vec(results),
        Err(error) => wrap_error(vm, error),
    }
}

// Formatting happens after the child returns, so its temporaries do not enlarge recursive wrapper frames.
#[inline(never)]
fn wrap_error(vm: &mut Vm, error: SlotVal) -> Result<usize, LuaError> {
    // A string (or number) error gets the position of the wrapper's caller in front, as Lua 5.1's does.
    let value = vm.prefix_error_value(error, 1)?;
    let value = vm.to_value(value);
    Err(LuaError::runtime(value, vm.traceback(), true))
}

fn wrap(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let thread = create_thread(vm, args)?;
    vm.charge_fuel(luagee_core::fuel::CLOSURE_COST)?;
    let step = vm.native("wrap", wrap_step, vec![SlotVal::Thread(thread)])?;
    vm.results_slots(&[step])
}

fn yield_(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    if vm.current == vm.main {
        return Err(vm.error(ERR_YIELD_OUTSIDE));
    }
    let depth = vm.heap.threads.get(vm.current).depth;
    // The yield must come straight from the coroutine's own loop: the yield is the one native level above its resume.
    if vm.native_depth != depth + 1 {
        return Err(vm.error(YIELD_BOUNDARY_ERROR));
    }
    let xfer = luagee_core::fuel::coroutine_transfer(args.count);
    if xfer > 0 {
        vm.charge_fuel(xfer)?;
    }
    let count = vm.return_top(args.count)?;
    vm.yielding = true;
    Ok(count)
}

fn running(vm: &mut Vm, _args: Args) -> Result<usize, LuaError> {
    if vm.current == vm.main {
        return vm.results_slots(&[SlotVal::Nil]);
    }
    vm.results_slots(&[SlotVal::Thread(vm.current)])
}

fn isyieldable(vm: &mut Vm, _args: Args) -> Result<usize, LuaError> {
    let yieldable =
        vm.current != vm.main && vm.native_depth == vm.heap.threads.get(vm.current).depth + 1;
    vm.results_slots(&[SlotVal::Boolean(yieldable)])
}

fn status(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let SlotVal::Thread(co) = vm.arg_slot(args, 0) else {
        return Err(vm.arg_error(args, 0, ERR_COROUTINE_EXPECTED));
    };
    let text: &[u8] = match vm.heap.threads.get(co).status {
        ThreadStatus::Fresh | ThreadStatus::Suspended => STATUS_SUSPENDED,
        ThreadStatus::Running => STATUS_RUNNING,
        ThreadStatus::Normal => STATUS_NORMAL,
        ThreadStatus::Dead => STATUS_DEAD,
    };
    vm.push_string(text)
}
