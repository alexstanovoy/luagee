//! Loops that use the state for little else than tables become functions of their own, and hold the items of the
//! tables they index in variables.
//!
//! A table's items are two pointers away, and for all the compiler of the generated code can tell any store may change
//! either: it reads both again for every access. A loop of this kind takes the items out, works on them, and gives them
//! back at every way out of it. And it is a function because of what else its function does: where that calls others in
//! a loop, the compiler keeps numbers in memory everywhere.
//!
//! This rewrites a finished loop as text. Every use of the state in it must be of a form known here; one that is not
//! leaves the loop as it was, and the loops inside it are tried by themselves.

use std::fmt::Write;

use super::super::map::{HashMap, HashSet};
use super::parts::{Part, Piece, names};

/// The most tables a loop holds items of.
const MOST: usize = 6;

/// Operations and fields of the state that neither touch the items of a table nor run code that could.
const PLAIN: [&str; 52] = [
    "arg",
    "args",
    "assertion",
    "at",
    "build",
    "burn",
    "cells",
    "check_key",
    "coerce",
    "depth",
    "error_value",
    "fail_on",
    "field",
    "find_in",
    "for_number",
    "funcs",
    "get_entry",
    "inherited",
    "int_arg",
    "is_indexed",
    "join",
    "loosen",
    "make_table",
    "new_cell",
    "new_func",
    "new_table",
    "next_in",
    "not_callable",
    "not_number",
    "num_arg",
    "num_str",
    "offset",
    "put",
    "put_at",
    "put_field",
    "raw_eq",
    "results",
    "seed",
    "slice",
    "stack",
    "str_arg",
    "str_byte",
    "str_char_at",
    "str_cmp",
    "str_len",
    "str_map",
    "str_rep",
    "str_reverse",
    "str_sub",
    "table_of",
    "top",
    "word_arg",
];

/// Operations that may run any code: the items are back in their tables while they do.
const OPEN: [&str; 7] = [
    "arith_slow",
    "eq",
    "index_slow",
    "le",
    "lt",
    "poll",
    "set_index_slow",
];

/// Stand for what is known once the whole loop is rewritten: giving the items back, taking them again, and the lists of
/// what is held as moved values, as their names, and borrowed.
const GIVE: &str = "\u{5}";
const TAKE: &str = "\u{6}";
const MOVED: &str = "\u{7}";
const NAMES: &str = "\u{8}";
const BORROWED: &str = "\u{e}";

/// Loops that go around fewer times stay as they are.
const FEW: i64 = 16;

/// The loops of one function.
pub(super) struct Loops<'a> {
    /// What the functions made of them are called, up to a number.
    name: String,
    /// The types of the function's variables, and the values they start with.
    known: HashMap<&'a str, (&'a str, &'a str)>,
    /// How often its code names each.
    uses: HashMap<&'a str, usize>,
    throws: bool,
    /// The functions made of loops.
    pub functions: String,
}

impl<'a> Loops<'a> {
    pub fn new(name: &str, params: &'a str, statements: &'a [String], throws: bool) -> Loops<'a> {
        let mut known = HashMap::default();
        let params = params
            .split(", ")
            .filter_map(|param| param.split_once(": "));
        let params = params.map(|(name, ty)| (name.trim_start_matches("mut "), (ty, "")));
        // The others are passed in any case.
        known.extend(params.filter(|(name, _)| name.starts_with('p')));
        for line in statements.iter().flat_map(|statement| statement.lines()) {
            let declared = line
                .strip_prefix("let ")
                .and_then(|rest| rest.split_once(" = "));
            if let Some(((name, ty), value)) =
                declared.and_then(|(left, value)| Some((left.split_once(": ")?, value)))
            {
                known.insert(
                    name.trim_start_matches("mut "),
                    (ty, value.trim_end_matches(';')),
                );
            }
        }
        let mut uses = HashMap::default();
        for name in statements.iter().flat_map(|statement| names(statement)) {
            *uses.entry(name).or_insert(0) += 1;
        }
        Loops {
            name: name.to_owned(),
            known,
            uses,
            throws,
            functions: String::new(),
        }
    }

    /// Rewrites the loops of some code.
    pub fn rewrite(&mut self, text: &str) -> String {
        let mut out = String::new();
        let mut rest = text;
        while let Some(at) = find_loop(rest) {
            out.push_str(&rest[..at]);
            rest = &rest[at..];
            let Some(end) = rest.find("{\n").and_then(|open| closing(rest, open)) else {
                break;
            };
            let (whole, after) = rest.split_at(end + 1);
            let outlined = match is_better_inside(whole) {
                true => None,
                false => self.outline(whole),
            };
            let rewritten = outlined.unwrap_or_else(|| self.rewrite_inner(whole));
            out.push_str(&rewritten);
            rest = after;
        }
        out.push_str(rest);
        out
    }

    /// Makes a loop a function; its call is returned.
    fn outline(&mut self, text: &str) -> Option<String> {
        let rounds = self.rounds(text);
        if matches!(rounds, Rounds::Few)
            || text
                .lines()
                .any(|line| line.starts_with("return ") && !line.starts_with("return Err("))
        {
            return None;
        }
        let call = self.call_loop(text, matches!(rounds, Rounds::Counted(_)))?;
        let Rounds::Counted(few) = rounds else {
            return Some(call);
        };
        // Few rounds are quicker done in place, and only here it is known how many there are. Loops inside would hardly
        // go around more often, and even a call never made is in the way of what the compiler can do with them.
        Some(format!("if {few} {{\n{text}\n}} else {{\n{call}}}\n"))
    }

    /// Leaves a loop as it is, but for those inside it.
    fn rewrite_inner(&mut self, text: &str) -> String {
        let head = text.find("{\n").map_or(0, |open| open + 2);
        text[..head].to_owned() + &self.rewrite(&text[head..])
    }

    /// `apart` keeps the call out of the way of the code around it, which may hold numbers in registers a call would
    /// overwrite.
    fn call_loop(&mut self, text: &str, apart: bool) -> Option<String> {
        let found = Loop::new(text)?;
        let number = found.number;
        // Named elsewhere than here and where it is declared.
        let is_used_later =
            |name: &str| self.uses[name] > 1 + names(text).filter(|n| *n == name).count();
        let text = found.rewrite(text)?;
        // In a block of its own nothing it declares is taken for the function's.
        let text = format!("{{\n{text}\n}}\n");
        let piece = Piece::new(&text);
        let own = declared(&text);
        let is_variable = |name: &str| {
            name.len() > 1
                && name.starts_with(['x', 't', 'p', 'a'])
                && name[1..].bytes().all(|b| b.is_ascii_digit())
        };
        let mut given: HashMap<&str, &str> = HashMap::default();
        for &name in piece.names.iter().filter(|name| !own.contains(*name)) {
            match self.known.get(name) {
                Some((ty, _)) => _ = given.insert(name, ty),
                None if is_variable(name) => return None,
                None => {}
            }
        }
        let mut call = String::new();
        let part = Part {
            name: format!("{}_l{number}", self.name),
            throws: self.throws,
            apart,
        };
        part.print(
            &mut call,
            &mut self.functions,
            std::slice::from_ref(&piece),
            &given,
            is_used_later,
        );
        Some(call)
    }

    /// What is known of how often a loop goes around.
    fn rounds(&self, text: &str) -> Rounds {
        let head = text
            .lines()
            .next()
            .and_then(|line| line.split_once(": while "))
            .and_then(|(_, rest)| rest.strip_suffix(" {"));
        let bounds = head
            .and_then(|test| test.split_once(" <= "))
            .and_then(|(counter, limit)| {
                Some((
                    self.known.get(counter)?,
                    self.known.get(limit)?,
                    counter,
                    limit,
                ))
            });
        let Some(((ty, from), (_, to), counter, limit)) = bounds else {
            return Rounds::Many;
        };
        let number = |code: &str| {
            code.strip_suffix("_i64")
                .and_then(|digits| digits.parse::<i64>().ok())
        };
        match (number(from), number(to)) {
            (Some(from), Some(to)) if to - from < FEW => Rounds::Few,
            (Some(_), Some(_)) => Rounds::Many,
            _ => Rounds::Counted(format!("{limit} - {counter} < {FEW} as {ty}")),
        }
    }
}

/// Whether a loop inside another indexes tables that are the same in all of its rounds, but not in the outer one's:
/// the rows of a table of tables.
fn is_better_inside(text: &str) -> bool {
    let held = |text: &str| -> Vec<String> {
        let found = Loop::new(text).and_then(|mut found| {
            found.scan(text)?;
            Some(found.tables)
        });
        // The program's variables have names of their own in every loop.
        let place = |t: String| match t.strip_prefix('h').and_then(|t| t.split_once('_')) {
            Some((_, place)) => place.to_owned(),
            None => t,
        };
        found.into_iter().flatten().map(place).collect()
    };
    let outer = held(text);
    let mut rest = &text[2..];
    while let Some(at) = find_loop(rest) {
        rest = &rest[at..];
        let Some(end) = rest.find("{\n").and_then(|open| closing(rest, open)) else {
            break;
        };
        if held(&rest[..=end]).iter().any(|t| !outer.contains(t)) {
            return true;
        }
        rest = &rest[2..];
    }
    false
}

/// How often a loop goes around.
enum Rounds {
    Few,
    /// Few times if this code says so when it starts.
    Counted(String),
    Many,
}

/// Where the next loop starts: its label is the first of its line.
fn find_loop(text: &str) -> Option<usize> {
    let is_loop = |at: &usize| {
        (*at == 0 || text.as_bytes()[at - 1] == b'\n')
            && text[at + 2..].starts_with(|c: char| c.is_ascii_digit())
    };
    text.match_indices("'l").map(|(at, _)| at).find(is_loop)
}

struct Loop<'a> {
    /// The number in its label.
    number: &'a str,
    /// How often each variable is set in it.
    sets: HashMap<&'a str, usize>,
    /// Variables of the loop that are only another name for something it does not change.
    same: HashMap<&'a str, String>,
    /// The program's variables it uses, and the names it knows them by.
    statics: Vec<(&'a str, String)>,
    /// Those that are the same in every round.
    constant: Vec<&'a str>,
    /// The tables it holds items of.
    tables: Vec<String>,
}

impl<'a> Loop<'a> {
    /// What must be known of a loop before it is rewritten; None when something in it rules that out.
    fn new(text: &'a str) -> Option<Loop<'a>> {
        let number = text[2..].split(':').next()?;
        let foreign = [".await", "&cx", "'tail", "drop(vm)", "&mut *vm"];
        if foreign.iter().any(|f| text.contains(f)) || leaves_elsewhere(text) {
            return None;
        }
        let mut found = Loop {
            number,
            sets: sets(text),
            same: HashMap::default(),
            statics: Vec::new(),
            constant: Vec::new(),
            tables: Vec::new(),
        };
        found.find_statics(text);
        if only_polls(text) {
            let written = |place: &str| text.contains(&format!("{place} = "));
            found.constant = found
                .statics
                .iter()
                .map(|(place, _)| *place)
                .filter(|place| !written(place))
                .collect();
        }
        found.find_same(text);
        Some(found)
    }

    fn find_statics(&mut self, text: &'a str) {
        for bank in ["vm.s[", "vm.n["] {
            for (at, _) in text.match_indices(bank) {
                let end = text[at..].find(']').map_or(at, |end| at + end + 1);
                let place = &text[at..end];
                let index = &place[5..place.len().max(6) - 1];
                let known = self.statics.iter().any(|(known, _)| *known == place);
                let numbered = !index.is_empty() && index.bytes().all(|b| b.is_ascii_digit());
                if numbered && !known {
                    self.statics
                        .push((place, format!("h{}_{}{index}", self.number, &place[3..4])));
                }
            }
        }
    }

    fn find_same(&mut self, text: &'a str) {
        for line in text.lines() {
            let declared = line
                .strip_prefix("let ")
                .and_then(|rest| rest.strip_suffix(';'))
                .and_then(|rest| rest.split_once(": Value = "));
            let Some((name, value)) = declared else {
                continue;
            };
            let name = name.strip_prefix("mut ").unwrap_or(name);
            if self.sets.get(name) == Some(&1)
                && let Some(known) = self.unchanged(value)
            {
                self.same.insert(name, known);
            }
        }
    }

    /// The code of a value that is the same in every round, if it is.
    fn unchanged(&self, code: &str) -> Option<String> {
        let number = code
            .strip_prefix("Value(0x")
            .and_then(|rest| rest.strip_suffix(')'));
        if number.is_some_and(|digits| digits.bytes().all(|b| b.is_ascii_hexdigit())) {
            return Some(code.to_owned());
        }
        if let Some((place, name)) = self.statics.iter().find(|(place, _)| *place == code) {
            return self.constant.contains(place).then(|| name.clone());
        }
        if let Some(known) = self.same.get(code) {
            return Some(known.clone());
        }
        let is_name = !code.is_empty() && code.bytes().all(|b| b.is_ascii_alphanumeric());
        (is_name && !self.sets.contains_key(code)).then(|| code.to_owned())
    }

    /// The variable that holds a table's items.
    fn items(&mut self, t: &str) -> Option<String> {
        let t = self.unchanged(t)?;
        let at = self
            .tables
            .iter()
            .position(|known| *known == t)
            .or_else(|| {
                (self.tables.len() < MOST).then(|| {
                    self.tables.push(t);
                    self.tables.len() - 1
                })
            })?;
        Some(format!("h{}_{at}", self.number))
    }

    fn rewrite(mut self, text: &str) -> Option<String> {
        let body = self.scan(text)?;
        let number = self.number;
        if self.tables.is_empty() {
            return Some(text.to_owned());
        }
        let names: Vec<String> = (0..self.tables.len())
            .map(|i| format!("h{number}_{i}"))
            .collect();
        let pairs = |borrow: &str| {
            let pairs: Vec<String> = self
                .tables
                .iter()
                .zip(&names)
                .map(|(t, name)| format!("({t}, {borrow}{name})"))
                .collect();
            pairs.join(", ")
        };
        let changed = self
            .statics
            .iter()
            .filter(|(place, _)| text.contains(&format!("{place} = ")));
        let stored: String = changed
            .map(|(place, name)| format!("{place} = {name}; "))
            .collect();
        let give = format!("{stored}vm.give([{}]);", pairs(""));
        let reload: String = self
            .statics
            .iter()
            .map(|(place, name)| format!(" {name} = {place};"))
            .collect();
        let take = format!(
            "{reload} [{}] = vm.take([{}]);",
            names.join(", "),
            self.tables.join(", ")
        );
        let body = body
            .replace("return Err(", &format!("break 'h{number} Err("))
            .replace("return ", &format!("{GIVE} return "))
            .replace(GIVE, &give)
            .replace(TAKE, &take)
            .replace(MOVED, &pairs(""))
            .replace(NAMES, &names.join(", "))
            .replace(BORROWED, &pairs("&"));
        let mut out = String::new();
        for (place, name) in &self.statics {
            writeln!(out, "let mut {name} = {place};").ok()?;
        }
        let taken: Vec<String> = names.iter().map(|name| format!("mut {name}")).collect();
        writeln!(
            out,
            "let [{}] = vm.take([{}]);",
            taken.join(", "),
            self.tables.join(", ")
        )
        .ok()?;
        writeln!(out, "let h{number}_differ = {};", self.differ()).ok()?;
        match body.contains(&format!("break 'h{number} ")) {
            true => write!(
                out,
                "let r{number}: R<()> = 'h{number}: {{\n{body}\nOk(())\n}};\n{give}\nr{number}?;"
            )
            .ok()?,
            false => write!(out, "{body}\n{give}").ok()?,
        }
        Some(out)
    }

    /// Code for whether the tables it holds are different ones: where one of them lacks an item, it has none.
    fn differ(&self) -> String {
        let mut tests = Vec::new();
        for (i, a) in self.tables.iter().enumerate() {
            for b in &self.tables[i + 1..] {
                if !(a.starts_with("Value(") && b.starts_with("Value(")) {
                    tests.push(format!("{a} != {b}"));
                }
            }
        }
        if tests.is_empty() {
            "true".to_owned()
        } else {
            tests.join(" && ")
        }
    }

    /// Rewrites code; None when it uses the state in a way not known here.
    fn scan(&mut self, text: &str) -> Option<String> {
        let mut out = String::new();
        let mut rest = text;
        while let Some(at) = find_state(rest) {
            // Something that can fail and is no operation of the state is not expected.
            if rest[..at].contains('?') {
                return None;
            }
            out.push_str(&rest[..at]);
            rest = &rest[at..];
            let (code, used) = if rest.starts_with("vm.tables[") {
                self.table(rest)?
            } else {
                self.operation(rest)?
            };
            out.push_str(&code);
            rest = &rest[used..];
        }
        out.push_str(rest);
        (!rest.contains('?')).then_some(out)
    }

    /// `vm.tables[t.at()]` and what is read of it: the new code, and how much of the old it stands for.
    fn table(&mut self, text: &str) -> Option<(String, usize)> {
        let end = closing(text, "vm.tables".len())?;
        let t = text["vm.tables[".len()..end].strip_suffix(".at()")?;
        let place = format!("vm.tables[{}.at()]", self.scan(t)?);
        let after = &text[end + 1..];
        if [
            ".slots[",
            ".more[",
            ".more.",
            ".meta",
            ".absent",
            ".field(",
            ".entry_of(",
        ]
        .iter()
        .any(|part| after.starts_with(part))
        {
            return Some((place, end + 1));
        }
        let open = after.find('(')?;
        let close = closing(after, open)?;
        let used = end + 1 + close + 1;
        let args = arguments(&after[open + 1..close]);
        let code = match &after[..open] {
            ".get_int" => self.get(t, args[0], &place),
            ".get_num" => {
                let read = self.get(t, "i", &place);
                format!(
                    "match num::exact({n}) {{ Some(i) => {read}, None => {place}.hashed(Value::num({n}), vm.seed) }}",
                    n = args[0]
                )
            }
            ".border" => {
                let items = self.items(t).unwrap_or_else(|| format!("{place}.arr"));
                format!(
                    "match {items}.last() {{ Some(v) if *v != NIL => {items}.len() as i64, _ => vm.missed_border({t}, &[{BORROWED}]) }}"
                )
            }
            _ => return None,
        };
        Some((code, used))
    }

    /// `t[i]` for an integer `i`.
    fn get(&mut self, t: &str, i: &str, place: &str) -> String {
        let missed = format!("None => vm.missed({t}, {i}, &[{BORROWED}])");
        match self.items(t) {
            Some(items) => {
                let far = format!(
                    "None if h{}_differ => vm.tables[{t}.at()].get_int_far({i}, vm.seed)",
                    self.number
                );
                format!("match {items}.get(num::place({i})) {{ Some(v) => *v, {far}, {missed} }}")
            }
            None => format!("match {place}.arr.get(num::place({i})) {{ Some(v) => *v, {missed} }}"),
        }
    }

    /// `t[i] = value` for an integer `i`.
    fn put(&mut self, t: &str, i: &str, value: &str) -> String {
        let done = match self.items(t) {
            Some(items) => {
                let far = format!(
                    "(h{}_differ && vm.put_far_int({t}, {i}, {value}, {items}.len()))",
                    self.number
                );
                format!("(vm.hold(&mut {items}, {t}, {i}, {value}) || {far})")
            }
            None => format!("vm.tables[{t}.at()].set_item({i}, {value})"),
        };
        format!("if !{done} {{ [{NAMES}] = vm.put_missed([{MOVED}], {t}, {i}, {value}); }}")
    }

    /// Another field or operation of the state.
    fn operation(&mut self, text: &str) -> Option<(String, usize)> {
        let name = text.strip_prefix("vm.")?;
        let length = name.find(|c: char| !c.is_ascii_alphanumeric() && c != '_')?;
        let (name, after) = name.split_at(length);
        let start = "vm.".len() + length;
        if matches!(name, "s" | "n") && after.starts_with('[') {
            let end = start + closing(after, 0)? + 1;
            let known = self
                .statics
                .iter()
                .find(|(place, _)| *place == &text[..end]);
            return Some((known.map_or(&text[..end], |(_, name)| name).to_owned(), end));
        }
        if !after.starts_with('(') {
            return PLAIN
                .contains(&name)
                .then(|| (text[..start].to_owned(), start));
        }
        // A call, where its error is put in its place, and `?`.
        let mut end = start + closing(after, 0)? + 1;
        let args = &text[start + 1..end - 1];
        let mut placed = String::new();
        if text[end..].starts_with(".map_err(") {
            let close = end + closing(&text[end..], ".map_err".len())?;
            placed = self.scan(&text[end..=close])?;
            end = close + 1;
        }
        let fails = text[end..].starts_with('?');
        end += usize::from(fails);
        let taken = |code: &str| match fails {
            true => format!("match {code} {{ Ok(v) => v, Err(e) => return Err(e) }}"),
            false => code.to_owned(),
        };
        let list = arguments(args);
        // What is written twice must be plain arithmetic.
        if matches!(name, "put_int" | "put_num" | "get" | "set") && find_state(args).is_some() {
            return None;
        }
        let code = match (name, &list[..]) {
            ("put_int", [t, i, value]) => self.put(t, i, value),
            ("put_num", [t, n, value]) => {
                let put = self.put(t, "i", value);
                format!(
                    "match num::exact({n}) {{ Some(i) => {put}, None => vm.put({t}, Value::num({n}), {value}) }}"
                )
            }
            ("get", [t, key]) => {
                let place = format!("vm.tables[{t}.at()]");
                let get = self.get(t, "i", &place);
                format!("match {key}.as_int() {{ Some(i) => {get}, None => vm.get({t}, {key}) }}")
            }
            ("set", [t, key, value]) => {
                let put = self.put(t, "i", value);
                let other = taken(&format!("vm.set({t}, {key}, {value}){placed}"));
                format!("match {key}.as_int() {{ Some(i) => {put}, None => {other} }}")
            }
            _ if PLAIN.contains(&name) => {
                taken(&format!("vm.{name}({}){placed}", self.scan(args)?))
            }
            _ if OPEN.contains(&name) => {
                let call = format!(
                    "{GIVE} let r = vm.{name}({}){placed};{TAKE} r",
                    self.scan(args)?
                );
                match name {
                    "poll" => taken(&format!("(if vm.is_due() {{ {call} }} else {{ Ok(()) }})")),
                    _ => taken(&format!("{{ {call} }}")),
                }
            }
            _ => return None,
        };
        Some((code, end))
    }
}

/// Whether no code of the program's runs in between: what may run is a collection without finalizers.
fn only_polls(text: &str) -> bool {
    let calls = OPEN
        .iter()
        .map(|op| text.matches(&format!("vm.{op}(")).count())
        .sum::<usize>();
    calls == text.matches("_ = vm.poll(").count()
}

/// Whether a loop jumps to a label outside it.
fn leaves_elsewhere(text: &str) -> bool {
    let targets = ["break '", "continue '"]
        .into_iter()
        .flat_map(|jump| text.match_indices(jump).map(move |(at, _)| at + jump.len()));
    let mut labels = targets.map(|at| {
        text[at..]
            .split(|c: char| !c.is_ascii_alphanumeric())
            .next()
            .unwrap_or("")
    });
    labels.any(|label| !text.contains(&format!("'{label}: ")))
}

/// What some code sets: all that is left of an equals sign.
fn targets(text: &str) -> impl Iterator<Item = &str> {
    let signs = [" = ", " += "]
        .into_iter()
        .flat_map(|sign| text.match_indices(sign));
    signs.map(|(at, _)| text[start_of_statement(text, at)..at].trim_start())
}

/// Where the statement around a place starts. A `;` in brackets is part of a type.
fn start_of_statement(text: &str, at: usize) -> usize {
    let mut depth = 0;
    for (i, b) in text.as_bytes()[..at].iter().enumerate().rev() {
        match b {
            b')' | b']' => depth += 1,
            b'(' | b'[' => depth -= 1,
            b';' | b'{' | b'}' | b'\n' if depth == 0 => return i + 1,
            _ => {}
        }
    }
    0
}

/// The variables some code declares.
fn declared(text: &str) -> HashSet<&str> {
    targets(text)
        .filter_map(|target| target.split_once("let "))
        .flat_map(|(_, declared)| names(declared))
        .collect()
}

/// How often each variable is set in some code.
fn sets(text: &str) -> HashMap<&str, usize> {
    let mut sets = HashMap::default();
    for name in targets(text)
        .filter(|target| !target.starts_with("vm."))
        .flat_map(names)
    {
        *sets.entry(name).or_insert(0) += 1;
    }
    for (at, borrow) in text.match_indices("&mut ") {
        names(&text[at + borrow.len()..])
            .take(1)
            .for_each(|name| *sets.entry(name).or_insert(0) += 1);
    }
    sets
}

/// Where the state is used next.
fn find_state(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let part = |b: Option<&u8>| b.is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_');
    text.match_indices("vm")
        .map(|(at, _)| at)
        .find(|&at| !(at > 0 && part(bytes.get(at - 1))) && !part(bytes.get(at + 2)))
}

/// Where the bracket that opens at a place closes.
fn closing(text: &str, open: usize) -> Option<usize> {
    let mut depth = 0;
    let mut quoted = false;
    let mut before = b' ';
    for (at, &b) in text.as_bytes().iter().enumerate().skip(open) {
        match b {
            b'"' if before != b'\\' => quoted = !quoted,
            _ if quoted => {}
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return Some(at);
        }
        before = b;
    }
    None
}

/// The arguments of a call.
fn arguments(text: &str) -> Vec<&str> {
    let mut args = Vec::new();
    let (mut depth, mut start) = (0, 0);
    for (at, b) in text.bytes().enumerate() {
        match b {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                args.push(text[start..at].trim());
                start = at + 1;
            }
            _ => {}
        }
    }
    args.push(text[start..].trim());
    args.retain(|arg| !arg.is_empty());
    args
}
