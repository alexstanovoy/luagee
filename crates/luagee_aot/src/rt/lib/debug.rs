//! `debug`, reduced to what scripts log with, as the interpreter's: a function's source and lines, and tracebacks.

use super::super::call::{Args, Entry};
use super::super::error::R;
use super::super::value::{NIL, Value};
use super::super::{NATIVE, Vm};

pub const FUNCTIONS: &[(&str, Entry)] = &[("getinfo", getinfo), ("traceback", traceback)];

fn traceback(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let at = usize::from(vm.arg(a, 0).is_thread());
    let message = vm.arg(a, at);
    let mut text = Vec::new();
    if a.n > at {
        if !vm.append(&mut text, message) {
            return vm.ret(a, &[message]);
        }
        text.push(b'\n');
    }
    let co = Some(vm.arg(a, 0)).filter(|co| at == 1 && co.at() != vm.x.current as usize);
    let level = vm.opt_int(a, at + 1, i64::from(co.is_none()))?;
    text.extend_from_slice(b"stack traceback:");
    vm.traceback(
        co,
        usize::try_from(level).unwrap_or(0).saturating_sub(1),
        &mut text,
    );
    vm.ret_str(a, &text)
}

/// `debug.getinfo` of a function, or of a level: 0 is this one.
fn getinfo(vm: &mut Vm, this: Value, a: Args) -> R<usize> {
    let f = vm.arg(a, 0);
    let info = if f.is_func() {
        vm.function_info(f, -1)?
    } else {
        match usize::try_from(vm.check_int(a, 0)?) {
            Ok(0) => vm.function_info(this, -1)?,
            Ok(level) => vm.info_at(level)?,
            Err(_) => NIL,
        }
    };
    vm.ret(a, &[info])
}

impl Vm {
    pub fn function_info(&mut self, f: Value, line: i64) -> R<Value> {
        let proto = self.funcs[f.at()].proto;
        let info = self.table_with(0, 7)?;
        let (source, what, defined, end): (&[u8], _, _, _) = if proto >= NATIVE {
            (b"=[C]", "C", -1, -1)
        } else {
            let p = &self.x.program.protos[proto as usize];
            let what = if p.line == 0 { "main" } else { "Lua" };
            (
                self.x.program.texts.get(p.source),
                what,
                i64::from(p.line),
                i64::from(p.end_line),
            )
        };
        let short = luagee::aot::chunk_id(source);
        for (name, text) in [
            ("source", source),
            ("short_src", short.as_bytes()),
            ("what", what.as_bytes()),
        ] {
            let text = self.str(text);
            self.set_field(info, name, text)?;
        }
        self.set_field(info, "linedefined", Value::int(defined))?;
        self.set_field(info, "lastlinedefined", Value::int(end))?;
        self.set_field(info, "currentline", Value::int(line))?;
        self.set_field(info, "func", f)?;
        Ok(info)
    }
}
