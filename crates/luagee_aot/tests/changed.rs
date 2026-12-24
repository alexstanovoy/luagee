//! Loaded code that changes what compiled code relies on (`changed/`): a function a global holds, a field's type, a
//! metatable, the library, an environment, each at a moment when compiled functions are under way. Every case is a
//! program of its own, so that no change is hidden behind an earlier one.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use std::path::Path;

use luagee_aot::compile::emit::Options;
use support::{Batch, PLAIN, Program, SEEDS, STRESS};

/// The cases of all files: each starts at a line `--- what happens`, and is run after the lines before the first.
fn cases() -> Vec<Program> {
    let folder = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/changed"));
    Program::all(folder).iter().flat_map(split).collect()
}

fn split(file: &Program) -> Vec<Program> {
    let text = std::str::from_utf8(&file.text).expect("cases are written in ASCII");
    let mut parts = text.split("\n--- ");
    let before = parts.next().expect("a text has a first part");
    let case = |part: &str| {
        let (what, lines) = part.split_once('\n').expect("a case has lines");
        Program {
            name: format!("{}: {what}", file.name),
            text: format!("{before}\n{lines}").into(),
            ..file.clone()
        }
    };
    parts.map(case).collect()
}

/// An error that ends a case would hide what comes after it, on both sides alike.
#[test]
fn every_case_runs_to_its_end() {
    let cases = cases();
    let ended: Vec<String> = cases
        .iter()
        .filter_map(|case| Some(format!("{}: {}", case.name, case.interpret().error?)))
        .collect();
    assert_eq!(ended, Vec::<String>::new());
    let mut names: Vec<&String> = cases.iter().map(|case| &case.name).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), cases.len(), "each has a name of its own");
}

#[test]
fn compiled_code_sees_every_change_as_the_interpreter_does() {
    let cases = cases();
    let batch = Batch::build("changed", &cases, &Options::default());
    let settings = [PLAIN, SEEDS[0], SEEDS[1], STRESS];
    batch.check(&cases, Program::interpret, &settings);
}

#[test]
fn what_is_spent_when_something_changed_depends_on_no_key() {
    let cases = cases();
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let batch = Batch::build("changed_fuel", &cases, &options);
    let wrong = support::each(&cases, |case| {
        let [first, second] = [PLAIN, SEEDS[1]].map(|keys| batch.run_counting(case, keys));
        let differs = case.interpret().difference(&first.0);
        let differs = differs.or_else(|| {
            (first != second).then(|| format!("{} and {} were spent", first.1, second.1))
        });
        differs.map(|what| format!("{}: {what}", case.name))
    });
    let wrong: Vec<String> = wrong.into_iter().flatten().collect();
    assert_eq!(wrong, Vec::<String>::new());
}
