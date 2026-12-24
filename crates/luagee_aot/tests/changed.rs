//! Loaded code that changes what compiled code relies on (`changed/`): a function a global holds, a field's type, a
//! metatable, the library, an environment, each at a moment when compiled functions are under way. Every case is a
//! program of its own, so that no change is hidden behind an earlier one.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use std::path::Path;
use std::sync::OnceLock;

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

/// The cases as programs that count fuel, for the tests that ask what that does.
fn counting_fuel(cases: &[Program]) -> &'static Batch {
    static BUILT: OnceLock<Batch> = OnceLock::new();
    BUILT.get_or_init(|| {
        let options = Options {
            fuel: true,
            ..Options::default()
        };
        Batch::build("changed_fuel", cases, &options)
    })
}

#[test]
fn what_is_spent_when_something_changed_depends_on_no_key() {
    let cases = cases();
    let batch = counting_fuel(&cases);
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

/// Wherever the fuel ends, before a change, in the middle of one or after it: nothing happens after that, and a run under
/// another key ends at the same place.
#[test]
fn the_fuel_ends_at_the_same_place_on_every_run() {
    let cases = cases();
    let batch = counting_fuel(&cases);
    let wrong = support::each(&cases, |case| {
        let (whole, all) = batch.run_counting(case, PLAIN);
        let enough = all.to_string();
        let same = batch.run_counting(case, &[("LUAGEE_AOT_FUEL", &enough)]);
        if same != (whole.clone(), all) {
            return Some(format!("{}: what it spends is not enough", case.name));
        }
        let ends = |part: u64| {
            let limit = (all * part / 16).min(all - 1).to_string();
            let fuel = ("LUAGEE_AOT_FUEL", &limit[..]);
            let (ended, spent) = batch.run_counting(case, &[fuel]);
            let stopped = ended.error.as_deref() == Some("out of fuel")
                && whole.printed.starts_with(&ended.printed)
                && spent.to_string() == limit;
            let again = batch.run_counting(case, &[fuel, SEEDS[1][0]]);
            stopped && again == (ended, spent)
        };
        let wrong = (1..=16).find(|part| !ends(*part))?;
        Some(format!("{}: with {wrong}/16 of {all} units", case.name))
    });
    let wrong: Vec<String> = wrong.into_iter().flatten().collect();
    assert_eq!(wrong, Vec::<String>::new());
}

/// Both sides take `^`, sines and logarithms from the same place, whichever that is.
#[test]
fn numbers_are_the_same_on_both_sides_in_either_math_mode() {
    let text = "\
scale = 1
local function row()
  local t = {}
  for i = 1, 40 do
    local x = i * 0.37 * scale
    t[i] = string.format('%.17g %.17g %.17g %.17g', x ^ 1.7, math.sin(x), math.log(x), math.exp(x) % scale)
  end
  return table.concat(t, ' ')
end
local before = row()
assert(loadstring('scale = \"1\" --' .. tostring(1)))()
print(before == row(), type(scale))
print(before)
";
    let programs = [Program {
        name: "math".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "main.lua".to_owned(),
        text: text.as_bytes().to_vec(),
    }];
    let batch = Batch::build("changed_math", &programs, &Options::default());
    let ended = |mode| batch.run(&programs[0], &[("LUAGEE_AOT_MATH", mode)]);
    assert_eq!(
        programs[0].interpret().difference(&ended("deterministic")),
        None
    );
    assert!(ended("native").printed.starts_with(b"true\tstring\n"));
}
