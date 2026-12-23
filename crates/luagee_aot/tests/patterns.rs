//! Constant patterns are compiled to code of their own. Hundreds of random ones, some malformed, must find what the
//! interpreter's matcher finds, and fail as it does.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use luagee_aot::compile::emit::Options;
use support::{Batch, Dice, PLAIN, Program};

/// How many programs, and patterns in each.
const PROGRAMS: u64 = 8;
const PATTERNS: usize = 100;

const SUBJECTS: &str = r#"{ "", "a", "ab", "aab=b1", "foo_12 = bar", "(a(b)c)", "xaXbb 11", "abcabc", "a\nb\tc", "key=val; k2=v2", "]a-b", "aaaaab" }"#;
const SINGLES: [&str; 23] = [
    "a", "b", "c", ".", "%a", "%d", "%s", "%w", "%A", "[ab]", "[^a]", "[a-c]", "[%d_]", "=", "%.",
    "[^%s]", "1", "%S", "%u", "[]]", "[^]a]", "-", "x",
];
const REPEATS: [&str; 7] = ["", "", "", "*", "+", "-", "?"];
const REPLACEMENTS: [&str; 5] = [
    "'<%0>'",
    "'[%1]'",
    "''",
    "function(x, y) return y end",
    "{ a = 1, b = false }",
];

/// Writes random patterns.
struct Writer(Dice);

impl Writer {
    fn roll(&mut self, sides: usize) -> usize {
        self.0.roll(sides)
    }

    fn pick(&mut self, from: &[&'static str]) -> &'static str {
        self.0.pick(from)
    }

    /// Appends an item of a pattern that has so many captures already.
    fn item(&mut self, pattern: &mut String, depth: usize, captures: &mut usize) {
        match self.roll(100) {
            0..62 => {
                pattern.push_str(self.pick(&SINGLES));
                pattern.push_str(self.pick(&REPEATS));
            }
            62..80 if depth < 3 && *captures < 6 => {
                *captures += 1;
                pattern.push('(');
                for _ in 0..=self.roll(3) {
                    self.item(pattern, depth + 1, captures);
                }
                pattern.push(')');
            }
            80..86 if *captures < 6 => {
                *captures += 1;
                pattern.push_str("()");
            }
            86..90 => pattern.push_str(self.pick(&["%b()", "%bab", "%baa"])),
            90..94 => pattern.push_str(self.pick(&["%f[%a]", "%f[^%w]", "%f[ab]"])),
            94..96 if *captures > 0 => pattern.push_str(&format!("%{}", 1 + self.roll(*captures))),
            _ => pattern.push_str(self.pick(&["ab", "=", "_"])),
        }
    }

    fn pattern(&mut self) -> String {
        let mut pattern = String::new();
        if self.roll(7) == 0 {
            pattern.push('^');
        }
        let mut captures = 0;
        for _ in 0..=self.roll(5) {
            self.item(&mut pattern, 0, &mut captures);
        }
        if self.roll(7) == 0 {
            pattern.push('$');
        }
        pattern
    }

    /// A function that uses a pattern on its argument in one of the ways that are compiled.
    fn function(&mut self, pattern: &str) -> String {
        match self.roll(6) {
            0 => format!("return (string.find(s, '{pattern}'))"),
            1 => format!("local a, b, c = string.find(s, '{pattern}') return a, b, c"),
            2 => format!("local a, b, c = s:match('{pattern}') return a, b, c"),
            3 => format!(
                "return string.gsub(s, '{pattern}', {})",
                self.pick(&REPLACEMENTS)
            ),
            4 => format!(
                "local all = '' for x, y in string.gmatch(s, '{pattern}') do all = all .. '|' .. tostring(x) .. ',' .. tostring(y) end return all"
            ),
            _ => format!(
                "local a, b = string.find(s, '{pattern}', {}) return a, b",
                self.pick(&["1", "2", "-2", "3"])
            ),
        }
    }
}

fn programs() -> Vec<Program> {
    let program = |seed: u64| {
        let mut writer = Writer(Dice::new(seed));
        let mut text = format!(
            "local subjects = {SUBJECTS}\nlocal function try(f) for i = 1, #subjects do print(i, pcall(f, subjects[i])) end end\n"
        );
        for _ in 0..PATTERNS {
            let pattern = writer.pattern();
            let function = writer.function(&pattern);
            text.push_str(&format!(
                "print('{pattern}')\ntry(function(s) {function} end)\n"
            ));
        }
        Program {
            name: format!("patterns {seed}"),
            folder: env!("CARGO_MANIFEST_DIR").into(),
            chunk: "patterns.lua".to_owned(),
            text: text.into_bytes(),
        }
    };
    Dice::seeds(PROGRAMS).map(program).collect()
}

fn check(name: &str, fuel: bool) {
    let options = Options {
        fuel,
        ..Options::default()
    };
    let programs = programs();
    Batch::build(name, &programs, &options).check(&programs, Program::interpret, &[PLAIN]);
}

#[test]
fn compiled_patterns_find_what_the_interpreter_finds() {
    check("patterns", false);
}

#[test]
fn compiled_patterns_that_count_fuel_find_the_same() {
    check("patterns_fuel", true);
}

/// The same as sources that show only when a program runs.
#[test]
fn the_same_programs_end_the_same_when_they_are_loaded_at_run_time() {
    Batch::launcher(false).check(&programs(), Program::interpret, &[PLAIN]);
}
