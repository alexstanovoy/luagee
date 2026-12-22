//! Other implementations' test suites as files: what `skips.txt` leaves out of them, and how LuaJIT's test files hold
//! their cases. The interpreter's tests (`tests/suites.rs`) and the ahead-of-time compiler's share it.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

/// The suites' folder: beside this one, or `/suites` under wasm, where `tools/wasm.sh` gives it to the guest (the
/// folder loader resolves a folder only below a top-level guest folder there).
pub fn suites() -> PathBuf {
    if cfg!(target_os = "wasi") {
        return PathBuf::from("/suites");
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../luagee/tests/suites")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Skip,
    Omit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    File,
    Lines(u32, u32),
    Case(String),
}

/// A line of `skips.txt`.
#[derive(Debug)]
pub struct Entry {
    pub line: usize,
    pub kind: Kind,
    pub file: String,
    pub part: Part,
    /// The reason's first word (`io`, `debug`, `luajit`, ...): what the report counts by.
    pub class: String,
}

/// One suite's entries of `skips.txt`, and which of them the run met.
pub struct Skips {
    pub entries: Vec<Entry>,
    used: RefCell<Vec<bool>>,
}

impl Skips {
    pub fn of(suite: &str) -> Skips {
        Skips::read(&suites().join("skips.txt"), suite)
    }

    /// The suite's entries of another list in the same form.
    pub fn read(list: &Path, suite: &str) -> Skips {
        let text = std::fs::read_to_string(list).expect("the skip list");
        let mut entries = Vec::new();
        for (i, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let entry = parse_entry(i + 1, line);
            if let Some(file) = entry.file.strip_prefix(&format!("{suite}/")) {
                entries.push(Entry {
                    file: file.to_owned(),
                    ..entry
                });
            }
        }
        let used = RefCell::new(vec![false; entries.len()]);
        Skips { entries, used }
    }

    /// The entry for this part of this file, marked as met.
    pub fn find(&self, file: &str, part: &Part) -> Option<&Entry> {
        let i = self
            .entries
            .iter()
            .position(|e| e.file == file && e.part == *part)?;
        self.used.borrow_mut()[i] = true;
        Some(&self.entries[i])
    }

    /// The line ranges of this file, marked as met.
    pub fn ranges(&self, file: &str) -> Vec<&Entry> {
        let mut ranges = Vec::new();
        for (i, entry) in self.entries.iter().enumerate() {
            if entry.file == file && matches!(entry.part, Part::Lines(..)) {
                self.used.borrow_mut()[i] = true;
                ranges.push(entry);
            }
        }
        ranges
    }

    pub fn unused(&self) -> Vec<String> {
        let used = self.used.borrow();
        self.entries
            .iter()
            .zip(used.iter())
            .filter(|(_, used)| !**used)
            .map(|(entry, _)| format!("skips.txt:{}: matches nothing", entry.line))
            .collect()
    }
}

fn parse_entry(line: usize, text: &str) -> Entry {
    let bad = |what: &str| -> ! { panic!("skips.txt:{line}: {what}: {text}") };
    let (head, reason) = text
        .split_once(" -- ")
        .unwrap_or_else(|| bad("no ` -- REASON`"));
    let (kind, target) = head
        .trim()
        .split_once(' ')
        .unwrap_or_else(|| bad("no target"));
    let kind = match kind {
        "skip" => Kind::Skip,
        "omit" => Kind::Omit,
        _ => bad("neither skip nor omit"),
    };
    let target = target.trim();
    let (file, part) = if let Some((file, case)) = target.split_once('#') {
        (file, Part::Case(case.to_owned()))
    } else if let Some((file, range)) = target.rsplit_once(':') {
        let (from, to) = range
            .split_once('-')
            .unwrap_or_else(|| bad("a range is FROM-TO"));
        let number = |n: &str| {
            n.parse()
                .unwrap_or_else(|_| bad("a range is two line numbers"))
        };
        let (from, to) = (number(from), number(to));
        if from == 0 || from > to {
            bad("a range runs from line 1 or later to a line no earlier");
        }
        (file, Part::Lines(from, to))
    } else {
        (target, Part::File)
    };
    let class = reason
        .split(':')
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned();
    if class.is_empty() || class.contains(' ') {
        bad("a reason starts with its class: `CLASS: why`");
    }
    Entry {
        line,
        kind,
        file: file.to_owned(),
        part,
        class,
    }
}

pub fn range_of(entry: &Entry) -> (u32, u32) {
    match entry.part {
        Part::Lines(from, to) => (from, to),
        _ => unreachable!("only ranges are listed as ranges"),
    }
}

/// The source with these line ranges blanked, every other line keeping its number.
pub fn blanked(source: &[u8], ranges: &[(u32, u32)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(source.len());
    for (i, line) in source.split_inclusive(|&c| c == b'\n').enumerate() {
        let number = u32::try_from(i + 1).expect("a file of fewer than 4 billion lines");
        if ranges
            .iter()
            .any(|&(from, to)| (from..=to).contains(&number))
        {
            if line.ends_with(b"\n") {
                out.push(b'\n');
            }
        } else {
            out.extend_from_slice(line);
        }
    }
    out
}

/// The PUC-Rio driver (`all.lua`): the files run as it runs them, with the results it checks.
pub fn puc_driver(file: &str) -> &'static str {
    match file {
        "calls.lua" => "local main = ... assert(main() == deep and deep)",
        "attrib.lua" => "local main = ... assert(main() == 27)",
        "locals.lua" => "local main = ... assert(main() == 5)",
        "events.lua" => "local main = ... assert(main() == 12)",
        "verybig.lua" => "local main = ... assert(main() == 10)",
        "big.lua" => {
            "local main = ... local f = coroutine.wrap(main) assert(f() == 'b') assert(f() == 'a')"
        }
        _ => "local main = ... main()",
    }
}

/// Luau's conformance driver: a file passes when it returns "OK".
pub fn luau_driver(_: &str) -> &'static str {
    "local main = ... local result = main() if result ~= 'OK' then error('returned ' .. tostring(result), 0) end"
}

/// What LuaJIT's `test.lua` finds out about the interpreter, as luagee answers: Lua 5.1 with LuaJIT 2.1's `bit`,
/// `table.new`, `goto` and hexadecimal floats. `jit` and the optimisation flags stand for the trees a JIT build runs: they check
/// results only, which an interpreter gives as well (LuaJIT with `-joff` passes them).
fn tag(name: &str) -> Option<f64> {
    match name {
        "lua" => Some(5.1),
        "luajit" => Some(2.1),
        "bit" | "table.new" | "goto" | "hexfloat" => Some(1.0),
        "jit" | "dse" | "fold" | "fwd" | "fuse" | "loop" | "sink" => Some(1.0),
        _ => None,
    }
}

/// Whether metadata (`+tag`, `-tag`, `+tag>=2.1`) admits a test, as `test.lua`'s `want_meta` decides.
pub fn wanted(meta: &str) -> bool {
    let bytes = meta.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let polarity = bytes[i];
        let name_len = bytes[i + 1..]
            .iter()
            .take_while(|c| !b" <>=".contains(c))
            .count();
        if !b"+-".contains(&polarity) || name_len == 0 {
            i += 1;
            continue;
        }
        let name = &meta[i + 1..i + 1 + name_len];
        let cond_len = bytes[i + 1 + name_len..]
            .iter()
            .take_while(|c| b"<>=0123456789.".contains(c))
            .count();
        let cond = &meta[i + 1 + name_len..i + 1 + name_len + cond_len];
        i += 1 + name_len + cond_len;
        let holds = match (tag(name), cond) {
            (None, _) => false,
            (Some(_), "") => true,
            (Some(value), cond) => compare(value, cond),
        };
        if holds != (polarity == b'+') {
            return false;
        }
    }
    true
}

fn compare(value: f64, cond: &str) -> bool {
    let op_len = cond.bytes().take_while(|c| b"<>=".contains(c)).count();
    let (op, number) = cond.split_at(op_len);
    let number: f64 = number
        .parse()
        .unwrap_or_else(|_| panic!("a version condition: {cond}"));
    match op {
        "<" => value < number,
        "<=" => value <= number,
        ">" => value > number,
        ">=" => value >= number,
        "==" => value == number,
        _ => panic!("a version condition: {cond}"),
    }
}

/// Where the metadata of an index line or a case's name starts: the first run of spaces before one of `sigils`.
pub fn meta_start(info: &str, sigils: &[u8]) -> Option<usize> {
    let bytes = info.as_bytes();
    (0..bytes.len()).find(|&i| {
        let spaces = bytes[i..].iter().take_while(|&&c| c == b' ').count();
        spaces > 0 && bytes.get(i + spaces).is_some_and(|c| sigils.contains(c))
    })
}

/// `do +--- +` and the rest of the line (at least a byte), if `text` starts with them.
pub fn marker(text: &str) -> Option<(&str, &str)> {
    let bytes = text.as_bytes();
    let mut i = 2;
    let spaces = |i: usize| bytes[i..].iter().take_while(|&&c| c == b' ').count();
    let first = spaces(i);
    if first == 0 || !text[i + first..].starts_with("---") {
        return None;
    }
    i += first + 3;
    let second = spaces(i);
    if second == 0 {
        return None;
    }
    i += second;
    let info_len = bytes[i..]
        .iter()
        .take_while(|&&c| c != b'\r' && c != b'\n')
        .count();
    (info_len > 0).then(|| (&text[..i], &text[i..i + info_len]))
}
