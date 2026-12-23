//! Programs that load code nobody knew of when they were compiled (`loaded/`): what was compiled and what is loaded
//! work on the same values, and end as on the interpreter. The other tests load all their programs so, too.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use std::path::Path;

use luagee_aot::compile::emit::Options;
use support::{Batch, PLAIN, Program, SEEDS, STRESS};

fn folder() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/loaded"))
}

fn programs() -> Vec<Program> {
    let mut programs = Program::all(folder());
    let mut files = Program::read(&folder().join("files/main.lua"));
    files.name = "files".to_owned();
    programs.push(files);
    programs
}

#[test]
fn compiled_and_loaded_code_work_on_the_same_values() {
    let programs = programs();
    let batch = Batch::build("loaded", &programs, &Options::default());
    let settings = [PLAIN, SEEDS[0], SEEDS[1], STRESS];
    batch.check(&programs, Program::interpret, &settings);
}

#[test]
fn what_is_spent_on_compiled_and_loaded_code_depends_on_no_key() {
    let programs = programs();
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let batch = Batch::build("loaded_fuel", &programs, &options);
    let wrong = support::each(&programs, |program| {
        let [first, second] = [PLAIN, SEEDS[1]].map(|keys| batch.run_counting(program, keys));
        let differs = program.interpret().difference(&first.0);
        let differs = differs.or_else(|| {
            (first != second).then(|| format!("{} and {} were spent", first.1, second.1))
        });
        differs.map(|what| format!("{}: {what}", program.name))
    });
    let wrong: Vec<String> = wrong.into_iter().flatten().collect();
    assert_eq!(wrong, Vec::<String>::new());
}

#[test]
fn loaded_code_that_loads_code_works_on_the_same_values() {
    let settings = [PLAIN, SEEDS[0], STRESS];
    Batch::launcher(false).check(&programs(), Program::interpret, &settings);
}

#[test]
fn a_program_that_knows_all_its_code_has_nothing_that_loads_any() {
    let program = |name: &str, text: &str| Program {
        name: name.to_owned(),
        folder: folder().to_owned(),
        chunk: "small.lua".to_owned(),
        text: text.into(),
    };
    let knows = program("knows", "print(loadstring('return 1')())");
    let loads = program("loads", "print(loadstring('return ' .. tostring(1))())");
    let said = b"reader function must return a string";
    for (program, has) in [(knows, false), (loads, true)] {
        let name = format!("loaded_{}", program.name);
        let options = Options {
            closed: !has,
            ..Options::default()
        };
        let batch = Batch::build(&name, std::slice::from_ref(&program), &options);
        let bytes = batch.bytes();
        assert_eq!(
            bytes.windows(said.len()).any(|text| text == said),
            has,
            "{name}"
        );
        assert_eq!(batch.run(&program, PLAIN).printed, b"1\n");
    }
}
