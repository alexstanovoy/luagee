//! Programs of our own (`programs/`), one topic each: compiled, they print and fail exactly as on the interpreter, with
//! and without fuel, whatever the hash seed, and when everything dead is collected at every chance.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use std::path::Path;

use luagee_aot::compile::emit::Options;
use support::{Batch, PLAIN, Program, SEEDS, STRESS};

fn check(name: &str, options: &Options) {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/programs");
    let mut programs = Program::all(&folder);
    for of_several_files in ["modules", "circles"] {
        let mut program = Program::read(&folder.join(of_several_files).join("main.lua"));
        program.name = of_several_files.to_owned();
        programs.push(program);
    }
    let batch = Batch::build(name, &programs, options);
    batch.check(
        &programs,
        Program::interpret,
        &[PLAIN, SEEDS[0], SEEDS[1], STRESS],
    );
}

#[test]
fn programs_end_as_on_the_interpreter() {
    check("programs", &Options::default());
}

/// Long functions are split: here every function with more than a few statements is.
#[test]
fn programs_split_into_many_parts_end_as_on_the_interpreter() {
    let options = Options {
        longest: Some(256),
        ..Options::default()
    };
    check("programs_parts", &options);
}

/// A function with thousands of values under way takes more native stack than a call is given: it nests less deep.
#[test]
fn a_huge_function_that_calls_itself_overflows_as_an_error() {
    let work = "s = s + #tostring(t[1] or n) * #tostring(t[2] or s) + (t[3] or n)\n".repeat(4000);
    let text = format!(
        "local function huge(n, t)\nif n == 0 then return 0 end\nlocal s = 0\n{work}return huge(n - 1, t) + s % 7\nend\n\
         print(huge(50, {{ 1, 2, 3 }}))\nlocal fine, message = pcall(huge, 1e6, {{ 1, 2, 3 }})\nprint(fine, message:match('stack overflow'))\n"
    );
    let program = Program {
        name: "huge".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "huge.lua".to_owned(),
        text: text.into_bytes(),
    };
    let batch = Batch::build("huge", std::slice::from_ref(&program), &Options::default());
    batch.check(&[program], Program::interpret, &[PLAIN]);
}

#[test]
fn programs_that_count_fuel_end_as_on_the_interpreter() {
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    check("programs_fuel", &options);
}
