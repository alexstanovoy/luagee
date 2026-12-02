//! `debug`, reduced to what scripts use for logging: `traceback`, and `getinfo` with a function's source and lines.
//! Nothing that reads or changes another function's locals, upvalues, hooks or metatables.

use crate::heap::Function;
use crate::value::{LocalHandle, SlotVal};
use crate::vm::{Args, LuaError, Vm};

pub(super) fn open(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    vm.library("debug", &[("getinfo", getinfo), ("traceback", traceback)])
}

fn traceback(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    vm.with_buf(|vm, text| {
        let (thread, arg_offset) = match vm.arg_slot(args, 0) {
            SlotVal::Thread(co) => (Some(co), 1),
            _ => (None, 0),
        };
        if args.count > arg_offset {
            let msg = vm.arg_slot(args, arg_offset);
            if !text.extend_value(vm, msg)? {
                return vm.results_slots(&[msg]);
            }
            text.push(vm, b'\n')?;
        }
        text.extend(vm, b"stack traceback:")?;
        let default_level = match thread {
            Some(co) if co != vm.current => 0,
            _ => 1,
        };
        let level = vm.opt_integer(args, arg_offset + 1, default_level)?;
        let level = if level < 0 {
            0
        } else {
            usize::try_from(level).unwrap_or(usize::MAX)
        };
        match thread {
            Some(co) if co != vm.current => vm.thread_traceback_text(co, level, text)?,
            _ => vm.traceback_text(level, text)?,
        }
        vm.push_string(text.as_slice())
    })
}

fn getinfo(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let (function, line) = match vm.arg_slot(args, 0) {
        SlotVal::Function(f) => (Some(f), None),
        _ => {
            let level = vm.check_integer(args, 0)?;
            if level < 0 {
                return vm.results_slots(&[SlotVal::Nil]);
            }
            // Level 0 is getinfo itself, a native; level 1 the function that called it.
            if level == 0 {
                let func = match vm.stack.get(args.base.saturating_sub(1)).copied() {
                    Some(SlotVal::Function(f)) => Some(f),
                    _ => None,
                };
                (func, None)
            } else if let Some(frame) = vm.frame_at_level(level) {
                let line = vm
                    .frame_proto(frame.function)
                    .lines
                    .get(frame.pc.saturating_sub(1))
                    .copied();
                (Some(frame.function), line)
            } else {
                return vm.results_slots(&[SlotVal::Nil]);
            }
        }
    };
    let info = vm.allocate_table(0, 7)?;
    let (source, short, what, defined, end_line) = match function.map(|f| vm.heap.functions.get(f))
    {
        Some(Function::Lua { proto, .. }) => (
            SlotVal::String(proto.source),
            Some(proto.chunk.clone()),
            if proto.start_line == 0 { "main" } else { "Lua" },
            f64::from(proto.start_line),
            f64::from(proto.end_line),
        ),
        _ => (vm.new_string_slot(b"=[C]")?, None, "C", -1.0, -1.0),
    };
    vm.set_field(info, "source", source)?;
    let short = vm.new_string_slot(short.as_deref().unwrap_or("[C]").as_bytes())?;
    vm.set_field(info, "short_src", short)?;
    let what = vm.new_string_slot(what.as_bytes())?;
    vm.set_field(info, "what", what)?;
    vm.set_field(info, "linedefined", SlotVal::Number(defined))?;
    vm.set_field(info, "lastlinedefined", SlotVal::Number(end_line))?;
    vm.set_field(
        info,
        "currentline",
        SlotVal::Number(line.map_or(-1.0, f64::from)),
    )?;
    if let Some(f) = function {
        vm.set_field(info, "func", SlotVal::Function(f))?;
    }
    vm.results_slots(&[SlotVal::Table(info)])
}
