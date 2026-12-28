//! Compiled code that is left where nothing changed (`left/`): the evaluator goes on with the call, at every place where
//! that is possible. Each kind of library call, operation and statement is a program of its own, so that it is plain
//! which one ends otherwise, or at another price.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use std::path::Path;

use support::Program;

/// The lines of a file, each with its number.
fn lines(file: &str) -> Vec<(String, String)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/left")
        .join(file);
    let text = std::fs::read_to_string(&path).expect("a file of lines");
    let numbered = text.lines().zip(1..);
    numbered
        .map(|(line, number)| (format!("{file}:{number}: {line}"), line.to_owned()))
        .collect()
}

fn program(name: String, lines: &str) -> Program {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/left");
    let before = Program::read(&folder.join("before.lua"));
    let text = [&before.text, lines.as_bytes(), b"\nprint(s, n, #t)\n"].concat();
    Program {
        name,
        text,
        ..before
    }
}

/// Every expression where one value is wanted, and where all are; every call where none is.
fn expressions() -> Vec<Program> {
    let wanted = |(name, expression): (String, String)| {
        let mut programs = vec![
            (
                "one value",
                format!("local one = {expression} print(shown(one))"),
            ),
            ("all values", format!("print(shown({expression}))")),
        ];
        let is_call = expression.starts_with(char::is_alphabetic) && expression.ends_with(')');
        if is_call && !expression.contains(" .. ") {
            programs.push(("no value", expression));
        }
        let named = programs.into_iter();
        named
            .map(|(what, lines)| program(format!("{name} ({what})"), &lines))
            .collect::<Vec<_>>()
    };
    lines("expressions.txt")
        .into_iter()
        .flat_map(wanted)
        .collect()
}

fn statements() -> Vec<Program> {
    let run = |(name, statement): (String, String)| {
        let lines = match statement.starts_with("return") {
            true => format!("local function last() {statement} end print(last())"),
            false => format!("do {statement} end"),
        };
        program(name, &lines)
    };
    lines("statements.txt").into_iter().map(run).collect()
}

#[test]
fn every_operation_ends_the_same_wherever_compiled_code_is_left() {
    let programs = [expressions(), statements()].concat();
    let ended: Vec<String> = programs
        .iter()
        .filter_map(|program| Some(format!("{}: {}", program.name, program.interpret().error?)))
        .collect();
    assert_eq!(ended, Vec::<String>::new());
    support::check_left_everywhere("left", &programs);
}

#[test]
fn every_operation_does_the_same_where_only_loaded_code_has_it_done() {
    let programs = [expressions(), statements()].concat();
    support::check_where_loaded_code_asks("left", &programs);
}

#[test]
fn leave_every_restores_tail_call_state_across_pcall_error() {
    let cases = [
        Program {
            name: "leave_pcall_error_tail".to_owned(),
            folder: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/left"),
            chunk: "leave_pcall_error_tail.lua".to_owned(),
            text: br#"
local function down(n, f)
    if n == 0 then return f() end
    return 1 + down(n - 1, f)
end
print(pcall(function() return down(1, error) end))
print(pcall(down, 1, function() return 0 end))
"#
            .to_vec(),
        },
        Program {
            name: "leave_tail_changed_return_shape".to_owned(),
            folder: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/left"),
            chunk: "leave_tail_changed_return_shape.lua".to_owned(),
            text: br#"
local function run(text) return assert(loadstring(text .. " --" .. tostring(1)))() end
x = 10
local function helper(flip)
    if flip then
        run("x = 'changed'")
        return x, "extra"
    end
    return x
end
local function outer(f, flip)
    if flip then return f(true) end
    return f(false)
end
print(outer(helper, false))
print(outer(helper, true))
"#
            .to_vec(),
        },
        Program {
            name: "leave_tail_in_coroutine".to_owned(),
            folder: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/left"),
            chunk: "leave_tail_in_coroutine.lua".to_owned(),
            text: br#"
local function down(n, f)
    if n == 0 then return f() end
    return 1 + down(n - 1, f)
end
local co = coroutine.create(function()
    local ok1, e1 = pcall(function() return down(1, error) end)
    coroutine.yield(ok1, e1)
    return pcall(down, 1, function()
        coroutine.yield("mid")
        return 0
    end)
end)
print(coroutine.resume(co))
print(coroutine.resume(co))
print(coroutine.resume(co))
"#
            .to_vec(),
        },
    ];
    let opts = luagee_aot::compile::emit::Options {
        fuel: true,
        open: true,
        exits_everywhere: true,
        ..Default::default()
    };
    let batch = support::Batch::build("leave_tail_regression", &cases, &opts);
    for program in &cases {
        let (interp_end, interp_fuel) = program.interpret_counting();
        assert_eq!(interp_end.error, None, "{}", program.name);
        for every in ["1", "2", "3", "7", "4294967295"] {
            let (aot_end, aot_fuel) = batch.run_counting(program, &[("LUAGEE_AOT_LEAVE", every)]);
            assert_eq!(
                interp_end.difference(&aot_end),
                None,
                "{} every={every}: output mismatch (interp={:?}, aot={:?})",
                program.name,
                String::from_utf8_lossy(&interp_end.printed),
                String::from_utf8_lossy(&aot_end.printed),
            );
            assert_eq!(
                aot_fuel, interp_fuel,
                "{} every={every}: fuel mismatch (interp={interp_fuel}, aot={aot_fuel})",
                program.name,
            );
        }
    }
}
