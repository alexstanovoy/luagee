//! Other implementations' test suites (the interpreter's own copies, see `crates/luagee/tests/suites.rs`), compiled:
//! every file, and every case of LuaJIT's files, is a program of its own that ends as it does on the interpreter.
//!
//! Left out are what the interpreter's `skips.txt` lists and what the compiler refuses (`tests/skips.txt` here), which it
//! must still refuse.

#[allow(dead_code, reason = "the interpreter's own tests use the rest")]
#[path = "../../luagee/tests/support/suites.rs"]
mod borrowed;
#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use std::path::{Path, PathBuf};

use borrowed::{
    Kind, Part, Skips, blanked, luau_driver, marker, meta_start, puc_driver, range_of, suites,
    wanted,
};
use luagee_aot::compile::emit::Options;
use support::{Batch, PLAIN, Program, SEEDS, STRESS, each};

const PUC: &str = "lua-5.1-tests";
const LUAU: &str = "luau-conformance";
const LUAJIT: &str = "luajit-test-cleanup";

/// The two lists of one suite: what the interpreter leaves out, and what the compiler refuses.
struct Lists([Skips; 2]);

impl Lists {
    fn of(suite: &str) -> Lists {
        Lists([Skips::of(suite), Skips::read(&own_list(), suite)])
    }

    fn has(&self, file: &str, part: &Part) -> bool {
        self.0.iter().any(|skips| skips.find(file, part).is_some())
    }

    fn ranges(&self, file: &str) -> Vec<(u32, u32)> {
        self.0
            .iter()
            .flat_map(|skips| skips.ranges(file))
            .map(range_of)
            .collect()
    }
}

fn own_list() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/skips.txt")
}

/// A file as the main function of a program that runs it as the suite's own driver does.
fn driven(suite: &str, file: &str, source: &[u8]) -> Program {
    let (prelude, driver) = match suite {
        PUC => (
            "math.mod = math.fmod os = {clock = function() return 0 end}",
            puc_driver(file),
        ),
        _ => (
            "table.unpack = unpack table.pack = function(...) return {n = select('#', ...), ...} end",
            luau_driver(file),
        ),
    };
    let comment: &[u8] = if source.starts_with(b"#") { b"--" } else { b"" };
    let driver = driver
        .strip_prefix("local main = ... ")
        .expect("a driver takes the file");
    let text = [
        prelude.as_bytes(),
        b" local function main(...) ",
        comment,
        source,
        b"\nend ",
        driver.as_bytes(),
        b"\n",
    ]
    .concat();
    Program {
        name: file.to_owned(),
        folder: suites().join(suite),
        chunk: file.to_owned(),
        text,
    }
}

fn files(suite: &str, extension: &str) -> Vec<(String, Vec<u8>)> {
    let folder = suites().join(suite);
    let names = std::fs::read_dir(&folder).expect("the suite").map(|entry| {
        entry
            .expect("an entry")
            .file_name()
            .to_string_lossy()
            .into_owned()
    });
    let mut names: Vec<String> = names.filter(|name| name.ends_with(extension)).collect();
    names.sort();
    names
        .into_iter()
        .map(|name| {
            (
                name.clone(),
                std::fs::read(folder.join(&name)).expect("a file"),
            )
        })
        .collect()
}

fn whole_files(suite: &str, extension: &str) -> Vec<Program> {
    let lists = Lists::of(suite);
    let files = files(suite, extension)
        .into_iter()
        .filter(|(file, _)| !lists.has(file, &Part::File));
    files
        .map(|(file, source)| driven(suite, &file, &blanked(&source, &lists.ranges(&file))))
        .collect()
}

/// A LuaJIT test file taken apart: what comes before its first case, and each case's title, tags, place and text.
struct Cases {
    head: String,
    cases: Vec<(String, String, usize, String)>,
}

fn cases_of(source: &str) -> Cases {
    let mut marks = Vec::new();
    for (at, _) in source.match_indices("do") {
        let starts_line = at == 0 || source.as_bytes()[at - 1] == b'\n';
        if let (true, Some((matched, info))) = (starts_line, marker(&source[at..])) {
            marks.push((at, at + matched.len() + info.len(), info));
        }
    }
    let first = marks.first().map_or(source.len(), |mark| mark.0);
    let lines = |to: usize| source[first..to].matches('\n').count();
    let ends = marks
        .iter()
        .skip(1)
        .map(|mark| mark.0)
        .chain([source.len()]);
    let cases = marks.iter().zip(ends).map(|(&(at, from, info), to)| {
        let (title, tags) = info.split_at(meta_start(info, b"-+@!").unwrap_or(info.len()));
        (
            title.to_owned(),
            tags.to_owned(),
            lines(at),
            source[from..to].to_owned(),
        )
    });
    Cases {
        head: source[..first].to_owned(),
        cases: cases.collect(),
    }
}

/// Every case of LuaJIT's tests, as a program whose lines have the numbers they have in its file.
fn luajit_cases(folder: &str, lists: &Lists, programs: &mut Vec<Program>) {
    let index = std::fs::read_to_string(suites().join(LUAJIT).join(folder).join("index"))
        .expect("an index");
    for line in index.lines().filter(|line| !line.is_empty()) {
        let (name, tags) = line.split_at(meta_start(line, b"-+@").unwrap_or(line.len()));
        let path = format!("{folder}{name}");
        if !wanted(tags) || lists.has(&path, &Part::File) {
            continue;
        }
        if !name.ends_with(".lua") {
            luajit_cases(&format!("{path}/"), lists, programs);
            continue;
        }
        let source = std::fs::read(suites().join(LUAJIT).join(&path)).expect("a test file");
        let source = String::from_utf8(blanked(&source, &lists.ranges(&path))).expect("text");
        let Cases { head, cases } = cases_of(&source);
        for (i, (title, tags, gap, body)) in cases.into_iter().enumerate() {
            if lists.has(&path, &Part::Case(title.clone())) || !wanted(&tags) {
                continue;
            }
            let text = format!(
                "{head}{}local test = function() --- {title}{body}\ntest() print('ended')\n",
                "\n".repeat(gap)
            );
            programs.push(Program {
                name: format!("{path}#{i} {title}"),
                folder: suites().join(LUAJIT),
                chunk: path.rsplit('/').next().unwrap_or(&path).to_owned(),
                text: text.into_bytes(),
            });
        }
    }
}

fn check(name: &str, fuel: bool) {
    let mut programs = whole_files(PUC, ".lua");
    programs.extend(whole_files(LUAU, ".luau"));
    luajit_cases("", &Lists::of(LUAJIT), &mut programs);
    assert!(
        programs.len() > 400,
        "the suites lost programs: only {} are left",
        programs.len()
    );
    let options = Options {
        fuel,
        ..Options::default()
    };
    Batch::build(name, &programs, &options).check(
        &programs,
        Program::interpret,
        &[PLAIN, SEEDS[1]],
    );
}

#[test]
fn the_suites_end_as_on_the_interpreter() {
    check("suites", false);
}

#[test]
fn the_suites_that_count_fuel_end_as_on_the_interpreter() {
    check("suites_fuel", true);
}

/// The collector misses nothing the programs still use, as far as they do not count what it leaves or take too long.
#[test]
fn the_luajit_cases_end_the_same_when_everything_dead_is_collected_at_every_chance() {
    let mut programs = Vec::new();
    luajit_cases("", &Lists::of(LUAJIT), &mut programs);
    Batch::build("suites_stress", &programs, &Options::default()).check(
        &programs,
        Program::interpret,
        &[STRESS],
    );
}

/// Each listed range, put back alone, makes the compiler refuse the file: without it the other tests compile it.
#[test]
fn what_is_listed_as_refused_is_refused() {
    let conformance = Path::new(env!("CARGO_MANIFEST_DIR")).join("../luagee/tests/conformance");
    let mut wrong = Vec::new();
    for suite in ["conformance", PUC, LUAU, LUAJIT] {
        let ours = Skips::read(&own_list(), suite);
        let theirs = Skips::of(suite);
        wrong.extend(each(&ours.entries, |entry| {
            if entry.kind == Kind::Omit {
                return None;
            }
            let folder = if suite == "conformance" {
                conformance.clone()
            } else {
                suites().join(suite)
            };
            let source = std::fs::read(folder.join(&entry.file)).expect("the listed file");
            let listed = theirs.entries.iter().chain(&ours.entries);
            let others = listed.filter(|other| {
                other.file == entry.file
                    && other.part != entry.part
                    && matches!(other.part, Part::Lines(..))
            });
            let text = blanked(&source, &others.map(range_of).collect::<Vec<_>>());
            let program = match suite {
                PUC | LUAU => driven(suite, &entry.file, &text),
                _ => Program {
                    name: entry.file.clone(),
                    folder,
                    chunk: entry.file.clone(),
                    text,
                },
            };
            let compiles = program.translate(&Options::default()).is_ok();
            compiles.then(|| format!("skips.txt:{}: {} compiles now", entry.line, entry.file))
        }));
    }
    let wrong: Vec<String> = wrong.into_iter().flatten().collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
