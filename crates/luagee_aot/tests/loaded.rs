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
    for name in ["main", "once", "guessed"] {
        let mut files = Program::read(&folder().join("files").join(name).with_extension("lua"));
        files.name = format!("files_{name}");
        programs.push(files);
    }
    programs
}

#[test]
fn compiled_and_loaded_code_work_on_the_same_values() {
    let programs = programs();
    let batch = Batch::build("loaded", &programs, &Options::default());
    let settings = [PLAIN, SEEDS[0], SEEDS[1], STRESS];
    batch.check(&programs, Program::interpret, &settings);
}

/// The library runs a file that is only known by the beginning of its name, and does so however often it is asked.
#[test]
fn a_file_whose_name_only_the_run_knows_runs_as_compiled_the_first_time() {
    let mut programs = programs();
    programs.retain(|program| program.name == "files_guessed");
    let batch = Batch::build("loaded_guessed", &programs, &Options::default());
    let (ended, told) = batch.run_saying(&programs[0], &[("LUAGEE_AOT_EXPLAIN", "1")]);
    assert_eq!(programs[0].interpret().difference(&ended), None);
    assert_eq!(told, "");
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
fn selective_half_compilation_matches_interpreter_on_loaded_programs() {
    let programs = programs();
    let options = Options {
        fuel: true,
        open: true,
        ..Options::default()
    };
    let open = Batch::build("loaded_open_baseline", &programs, &options);
    let half_odd = Batch::build_half("loaded_half_odd", &programs, &options, true);
    let half_even = Batch::build_half("loaded_half_even", &programs, &options, false);
    let settings = [PLAIN, SEEDS[0], SEEDS[1], STRESS];
    let wrong = support::each(&programs, |program| {
        let expected = program.interpret();
        let observes_gc = support::source_observes_gc(&program.text);
        let (open_end, open_fuel) = open.run_counting(program, PLAIN);
        let mut diffs = Vec::new();
        if let Some(what) = expected.difference(&open_end) {
            diffs.push(format!("{}/open: {what}", program.name));
        }
        for (side, batch) in [("half_odd", &half_odd), ("half_even", &half_even)] {
            for setting in settings {
                let (got_end, got_fuel) = batch.run_counting(program, setting);
                let diff = expected.difference(&got_end).or_else(|| {
                    (!observes_gc && got_fuel != open_fuel)
                        .then(|| format!("{got_fuel} units spent, expected {open_fuel}"))
                });
                if let Some(what) = diff {
                    diffs.push(format!("{}/{side} {setting:?}: {what}", program.name));
                }
            }
        }
        diffs
    })
    .concat();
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

#[test]
fn reassigned_captured_index_register_limit_matches_interpreter() {
    let locals: Vec<String> = (1..=180).map(|i| format!("l{i}")).collect();
    let locals = locals.join(",");
    let concats = "'a'..".repeat(68);
    let reassigned_src = format!(
        "local t = {{ x = 'z' }}\n\
         t = {{ x = 'z' }}\n\
         local function f() local {locals}\n\
         return {concats}t.x end\n\
         print(#f())\n"
    );
    let immutable_src = format!(
        "local t = {{ x = 'z' }}\n\
         -- immutable\n\
         local function f() local {locals}\n\
         return {concats}t.x end\n\
         print(#f())\n"
    );

    let reassigned = Program {
        name: "reassigned_upval_index".to_owned(),
        folder: folder().to_owned(),
        chunk: "direct.lua".to_owned(),
        text: reassigned_src.clone().into_bytes(),
    };
    let immutable = Program {
        name: "immutable_upval_index".to_owned(),
        folder: folder().to_owned(),
        chunk: "direct.lua".to_owned(),
        text: immutable_src.clone().into_bytes(),
    };

    // Direct compilation: interpreter and AOT must both reject the reassigned case with the same message.
    let mut lua = luagee::Lua::new(
        luagee::Limits::DEFAULT,
        luagee::Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("interpreter");
    let Err(luagee::Error::Syntax { message, .. }) = lua.load("direct.lua", &reassigned.text)
    else {
        panic!("interpreter must reject reassigned captured field access at register limit");
    };
    assert_eq!(message, "direct.lua:4: function or expression too complex");
    let aot_err = reassigned
        .translate(&Options::default())
        .expect_err("AOT direct compile must reject reassigned captured field access");
    assert_eq!(aot_err.trim_end(), message);

    // Runtime loadstring in open AOT mode: must match interpreter verbatim for both reassigned and immutable cases.
    let loader_src = format!(
        "local suffix = select('#', ...) == 999 and 'x' or ''\n\
         local bad = [[\n{reassigned_src}]] .. suffix\n\
         local good = [[\n{immutable_src}]] .. suffix\n\
         local f1, e1 = loadstring(bad, '@direct.lua')\n\
         print(f1, e1)\n\
         local f2, e2 = loadstring(good, '@direct.lua')\n\
         assert(f2, e2)\n\
         f2()\n"
    );
    let loader = Program {
        name: "reassigned_upval_loadstring".to_owned(),
        folder: folder().to_owned(),
        chunk: "loader.lua".to_owned(),
        text: loader_src.into_bytes(),
    };
    assert!(
        loader.loads_more(),
        "loader must compile in open mode so loadstring runs at runtime"
    );
    let expected = loader.interpret();
    assert_eq!(
        expected.printed,
        b"nil\tdirect.lua:4: function or expression too complex\n69\n"
    );
    assert_eq!(expected.error, None);

    let batch = Batch::build(
        "reassigned_upval_index",
        &[immutable.clone(), loader.clone()],
        &Options::default(),
    );
    let immutable_expected = immutable.interpret();
    let immutable_got = batch.run(&immutable, PLAIN);
    assert_eq!(immutable_got.printed, b"69\n");
    assert_eq!(immutable_got.error, None);
    assert_eq!(immutable_expected.difference(&immutable_got), None);
    let loader_got = batch.run(&loader, PLAIN);
    assert_eq!(loader_got.printed, expected.printed);
    assert_eq!(loader_got.error, expected.error);
    assert_eq!(expected.difference(&loader_got), None);
}
