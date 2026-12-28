//! `debug`, reduced to what scripts use for logging: `traceback`, and `getinfo` with a function's source and lines.
//! Nothing that reads or changes another function's locals, upvalues, hooks or metatables.

use luagee_core::debug::{
    C_SHORT_SRC, C_SOURCE, STACK_TRACEBACK_HEADER, function_summary, traceback_level,
};

use crate::heap::Function;
use crate::value::{LocalHandle, SlotVal};
use crate::vm::{Args, LuaError, Vm};

pub(super) fn open(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    vm.library("debug", &[("getinfo", getinfo), ("traceback", traceback)])
}

fn traceback(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    vm.with_buf(|vm, text| {
        let (thread, arg_offset) = match vm.arg_slot(args, 0).as_thread() {
            Some(co) => (Some(co), 1),
            None => (None, 0),
        };
        if args.count > arg_offset {
            let msg = vm.arg_slot(args, arg_offset);
            if !text.extend_value(vm, msg)? {
                return vm.results_slots(&[msg]);
            }
            text.push(vm, b'\n')?;
        }
        let default_level = match thread {
            Some(co) if co != vm.current => 0,
            _ => 1,
        };
        let level = traceback_level(vm.opt_integer(args, arg_offset + 1, default_level)?);
        text.extend(vm, STACK_TRACEBACK_HEADER)?;
        match thread {
            Some(co) if co != vm.current => vm.thread_traceback_text(co, level, text)?,
            _ => vm.traceback_text(level, text)?,
        }
        vm.push_string(text.as_slice())
    })
}

fn getinfo(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let (function, line) = match vm.arg_slot(args, 0).as_function() {
        Some(f) => (Some(f), None),
        None => {
            let level = vm.check_integer(args, 0)?;
            if level < 0 {
                return vm.results_slots(&[SlotVal::NIL]);
            }
            // Level 0 is getinfo itself, a native; level 1 the function that called it.
            if level == 0 {
                let func = vm
                    .stack
                    .get(args.base.saturating_sub(1))
                    .copied()
                    .and_then(SlotVal::as_function);
                (func, None)
            } else if let Some(frame) = vm.frame_at_level(level) {
                let line = vm
                    .frame_proto(frame.function)
                    .line_at(frame.pc.saturating_sub(1));
                (Some(frame.function), line)
            } else {
                return vm.results_slots(&[SlotVal::NIL]);
            }
        }
    };
    let info = vm.allocate_table_priced(0, 7, luagee_core::fuel::DEBUG_GETINFO_COST)?;
    let mut vm = vm.oom_root_guard(&[SlotVal::table(info)]);
    let (source, short, defined) = match function.map(|f| vm.heap.functions.get(f)) {
        Some(Function::Lua { proto, .. }) => (
            SlotVal::string(proto.source),
            Some(proto.chunk.clone()),
            Some((proto.line, proto.end_line)),
        ),
        _ => (vm.intern_string_value(C_SOURCE)?, None, None),
    };
    let (what, linedefined, lastlinedefined) = function_summary(defined);
    vm.set_field(info, "source", source)?;
    let short = vm.intern_string_value(short.as_deref().unwrap_or(C_SHORT_SRC).as_bytes())?;
    vm.set_field(info, "short_src", short)?;
    let what = vm.intern_string_value(what.as_bytes())?;
    vm.set_field(info, "what", what)?;
    vm.set_field(info, "linedefined", SlotVal::number(linedefined as f64))?;
    vm.set_field(
        info,
        "lastlinedefined",
        SlotVal::number(lastlinedefined as f64),
    )?;
    vm.set_field(
        info,
        "currentline",
        SlotVal::number(line.map_or(-1.0, f64::from)),
    )?;
    if let Some(f) = function {
        vm.set_field(info, "func", SlotVal::function(f))?;
    }
    vm.results_slots(&[SlotVal::table(info)])
}
