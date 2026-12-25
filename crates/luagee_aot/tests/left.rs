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
