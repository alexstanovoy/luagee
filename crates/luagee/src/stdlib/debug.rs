//! `debug`, reduced to what scripts use for logging: `traceback`, and `getinfo` with a function's source and lines.
//! Nothing that reads or changes another function's locals, upvalues, hooks or metatables.

use crate::heap::Function;
use crate::value::Value;
use crate::vm::{Args, LuaError, Vm, VmBuf};

pub(super) fn open(vm: &mut Vm) -> Result<(), LuaError> {
    vm.library("debug", &[("getinfo", getinfo), ("traceback", traceback)])?;
    Ok(())
}

fn traceback(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let mut text = VmBuf::new();
    match vm.arg(args, 0) {
        Value::String(s) => {
            let piece = vm.heap.string_rc(s);
            text.extend(vm, &piece)?;
        }
        Value::Number(n) => text.extend(vm, crate::number::format(n).as_bytes())?,
        Value::Nil => {}
        other => return vm.results(&[other]),
    }
    if !text.as_slice().is_empty() {
        text.push(vm, b'\n')?;
    }
    text.extend(vm, b"stack traceback:")?;
    let level = vm.opt_integer(args, 1, 1)?;
    let level = if level < 0 {
        0
    } else {
        usize::try_from(level).unwrap_or(usize::MAX)
    };
    let frames = vm.traceback_text(level);
    text.extend(vm, &frames)?;
    vm.push_string(text.as_slice())
}

fn getinfo(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let (function, line) = match vm.arg(args, 0) {
        Value::Function(f) => (Some(f), None),
        _ => {
            let level = vm.check_integer(args, 0)?;
            if level < 0 {
                return vm.results(&[Value::Nil]);
            }
            // Level 0 is getinfo itself, a native; level 1 the function that called it.
            if level == 0 {
                (None, None)
            } else if let Some(frame) = usize::try_from(level)
                .ok()
                .and_then(|level| vm.frames.iter().rev().nth(level - 1))
            {
                let line = frame.proto.lines.get(frame.pc.saturating_sub(1)).copied();
                (Some(frame.function), line)
            } else {
                return vm.results(&[Value::Nil]);
            }
        }
    };
    let info = vm.allocate_table(0, 6)?;
    let (source, short, what, defined) = match function.map(|f| vm.heap.functions.get(f.0)) {
        Some(Function::Lua { proto, .. }) => (
            Value::String(proto.source),
            proto.chunk.to_string(),
            if proto.line == 0 { "main" } else { "Lua" },
            f64::from(proto.line),
        ),
        _ => (vm.new_string(b"=[C]")?, "[C]".to_owned(), "C", -1.0),
    };
    vm.set_field(info, "source", source)?;
    let short = vm.new_string(short.as_bytes())?;
    vm.set_field(info, "short_src", short)?;
    let what = vm.new_string(what.as_bytes())?;
    vm.set_field(info, "what", what)?;
    vm.set_field(info, "linedefined", Value::Number(defined))?;
    vm.set_field(
        info,
        "currentline",
        Value::Number(line.map_or(-1.0, f64::from)),
    )?;
    if let Some(f) = function {
        vm.set_field(info, "func", Value::Function(f))?;
    }
    vm.results(&[Value::Table(info)])
}
