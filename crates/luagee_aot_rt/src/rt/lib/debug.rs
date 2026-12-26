//! `debug`, reduced to what scripts log with, as the interpreter's: a function's source and lines, and tracebacks.

use super::super::call::{Args, Entry};
use super::super::error::R;
use super::super::value::{NIL, Value};
use super::super::{Vm, num};

pub const FUNCTIONS: &[(&str, Entry)] = &[("getinfo", getinfo), ("traceback", traceback)];

fn traceback(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let at = usize::from(vm.arg(a, 0).is_thread());
    let text = vm.with_text(|vm, text| {
        if a.n > at {
            let message = vm.arg(a, at);
            if !vm.add_value(text, message)? {
                return Ok(message);
            }
            vm.add(text, b"\n")?;
        }
        let co = Some(vm.arg(a, 0)).filter(|co| at == 1 && co.at() != vm.x.current as usize);
        let level = vm.opt_int(a, at + 1, i64::from(co.is_none()))?;
        let calls = vm.traceback(co, num::amount(level).saturating_sub(1));
        vm.add(text, &calls)?;
        vm.finished(text)
    })?;
    vm.ret(a, &[text])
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
        let info = self.making(|vm| vm.table_made(0, 7))?;
        let (short, what, defined, end) = match self.about(f) {
            None => ("[C]".to_owned(), "C", -1, -1),
            Some(about) => (
                about.chunk,
                if about.line == 0 { "main" } else { "Lua" },
                i64::from(about.line),
                i64::from(about.end_line),
            ),
        };
        let source = self.source_of(f);
        self.set_field(info, "source", source)?;
        for (name, text) in [("short_src", short.as_bytes()), ("what", what.as_bytes())] {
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
