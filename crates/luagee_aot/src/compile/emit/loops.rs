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
use std::ops::Range;

use super::super::hir::FuncId;
use super::super::map::{HashMap, HashSet};
use super::parts::{Part, Piece, names};

/// The most tables a loop holds items of.
const MOST: usize = 6;

/// Operations and fields of the state that neither touch the items of a table nor run code that could.
const PLAIN: [&str; 71] = [
    "arg",
    "args",
    "assertion",
    "at",
    "build",
    "burn",
    "cells",
    "check_key",
    "cmp_str",
    "coerce",
    "coerce_num",
    "depth",
    "eq_raw",
    "eq_str",
    "error_value",
    "exhaust_fuel",
    "extend_fixed",
    "fail_on",
    "field",
    "find_in",
    "find_plain_bytes",
    "for_number",
    "funcs",
    "get_entry",
    "inherited",
    "int_arg",
    "is_indexed",
    "is_observing_reads",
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
    "num_to_str",
    "observe_miss_raw",
    "observe_miss_raw_active",
    "observe_miss_walk",
    "observe_miss_walk_active",
    "offset",
    "pay_copy_values",
    "pay_transfer",
    "put",
    "put_at",
    "put_field",
    "raw_eq",
    "rawget",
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
    "table_in",
    "table_of",
    "toll",
    "top",
    "try_burn_batch",
    "word_arg",
];

/// Operations on a field by its name, and those of them that write one. The table may be the globals', which are among the
/// program's variables: these are where they belong while such an operation runs. `toll` reads `__index` by name via
/// `metamethod`, so cached globals are written back before it runs.
const BY_NAME: [&str; 9] = [
    "get",
    "get_entry",
    "observe_miss_walk",
    "observe_miss_walk_active",
    "put",
    "put_field",
    "rawget",
    "set",
    "toll",
];
const WRITING: [&str; 3] = ["vm.put(", "vm.put_field(", "vm.set("];

/// Extra non-host, non-GC `vm.*` helpers allowed inside observer-invariant loops beyond `PLAIN`.
const OBSERVER_SAFE_EXTRA: [&str; 17] = [
    "check_c_depth",
    "endless",
    "err_at_depth",
    "expect_table",
    "get",
    "give",
    "hold",
    "missed",
    "missed_border",
    "note_err_depth",
    "pay",
    "put_int",
    "put_missed",
    "put_num",
    "set",
    "set_global",
    "set_slot",
];

/// Operations that may run any code: the items are back in their tables while they do.
const OPEN: [&str; 8] = [
    "arith_slow",
    "eq",
    "index_slow",
    "le",
    "lt",
    "poll",
    "set_index_slow",
    "tidy",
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
    /// Which of the program's variables are globals.
    globals: Range<usize>,
    /// Compiled functions that can never modify the host missing-read observer.
    observer_safe: &'a HashSet<FuncId>,
    /// Whether an enclosing loop already hoisted `let _obs = vm.is_observing_reads();`.
    obs_hoisted: bool,
    /// The functions made of loops.
    pub functions: String,
}

impl<'a> Loops<'a> {
    pub fn new(
        name: &str,
        params: &'a str,
        statements: &'a [String],
        throws: bool,
        globals: Range<usize>,
        observer_safe: &'a HashSet<FuncId>,
    ) -> Loops<'a> {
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
            globals,
            observer_safe,
            obs_hoisted: false,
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
            let outlined = match self.is_better_inside(whole) {
                true => None,
                false => self.outline(whole),
            };
            let rewritten = match outlined {
                Some(code) => code,
                None if !self.obs_hoisted
                    && has_observe_miss(whole)
                    && is_observer_invariant(whole, self.observer_safe) =>
                {
                    self.obs_hoisted = true;
                    let inner = self.rewrite_inner(whole);
                    self.obs_hoisted = false;
                    if has_observe_miss(&inner) {
                        format!(
                            "let _obs = vm.is_observing_reads();\n{}",
                            rewrite_observe_calls(&inner)
                        )
                    } else {
                        inner
                    }
                }
                None => self.rewrite_inner(whole),
            };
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
        let hoist_obs = has_observe_miss(text) && is_observer_invariant(text, self.observer_safe);
        let found = Loop::new(text, &self.globals)?;
        let number = found.number;
        // Named elsewhere than here and where it is declared.
        let is_used_later =
            |name: &str| self.uses[name] > 1 + names(text).filter(|n| *n == name).count();
        let text = found.rewrite(text)?;
        let text = if hoist_obs {
            format!(
                "let _obs = vm.is_observing_reads();\n{}",
                rewrite_observe_calls(&text)
            )
        } else {
            text
        };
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
            // A loop with a place where the function is left stays where it is.
            exits: false,
            suspends: false,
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

    /// Whether a loop inside another indexes tables that are the same in all of its rounds, but not in the outer one's:
    /// the rows of a table of tables.
    fn is_better_inside(&self, text: &str) -> bool {
        let held = |text: &str| -> Vec<String> {
            let found = Loop::new(text, &self.globals).and_then(|mut found| {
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
    /// Those it writes by their own names, those that are the same in every round, and those that are globals.
    written: Vec<&'a str>,
    constant: Vec<&'a str>,
    globals: Vec<&'a str>,
    /// The tables it holds items of.
    tables: Vec<String>,
}

impl<'a> Loop<'a> {
    /// What must be known of a loop before it is rewritten; None when something in it rules that out.
    fn new(text: &'a str, globals: &Range<usize>) -> Option<Loop<'a>> {
        let number = text[2..].split(':').next()?;
        let foreign = [".await", "&cx", "'tail", "drop(vm)", "&mut *vm"];
        if foreign.iter().any(|f| text.contains(f))
            || leaves_elsewhere(text)
            || !literals(text).all(is_plain)
        {
            return None;
        }
        let mut found = Loop {
            number,
            sets: sets(text),
            same: HashMap::default(),
            statics: Vec::new(),
            written: Vec::new(),
            constant: Vec::new(),
            globals: Vec::new(),
            tables: Vec::new(),
        };
        found.find_statics(text);
        let places = || found.statics.iter().map(|(place, _)| *place);
        let is_global = |place: &&str| {
            let slot = place
                .strip_prefix("vm.s[")
                .and_then(|rest| rest.strip_suffix(']'));
            slot.and_then(|slot| slot.parse().ok())
                .is_some_and(|slot| globals.contains(&slot))
        };
        let is_written = |place: &&str| text.contains(&format!("{place} = "));
        let (written, named): (Vec<_>, Vec<_>) = (
            places().filter(is_written).collect(),
            places().filter(is_global).collect(),
        );
        if only_polls(text) {
            let by_name = WRITING.iter().any(|op| text.contains(op));
            found.constant = places()
                .filter(|place| !written.contains(place) && !(by_name && named.contains(place)))
                .collect();
        }
        (found.written, found.globals) = (written, named);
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

    /// Which of the tables it holds items of a table is.
    fn held(&mut self, t: &str) -> Option<usize> {
        let t = self.unchanged(t)?;
        let known = self.tables.iter().position(|known| *known == t);
        known.or_else(|| {
            (self.tables.len() < MOST).then(|| {
                self.tables.push(t);
                self.tables.len() - 1
            })
        })
    }

    /// The variable that holds a table's items.
    fn items(&mut self, t: &str) -> Option<String> {
        let at = self.held(t)?;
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
        let give = format!("{}vm.give([{}]);", self.stored(|_| true), pairs(""));
        let reload = self.reloaded(|_| true);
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

    /// Code that writes back those of the program's variables that the loop changes.
    fn stored(&self, which: impl Fn(&str) -> bool) -> String {
        let changed = self
            .statics
            .iter()
            .filter(|(place, _)| self.written.contains(place) && which(place));
        changed
            .map(|(place, name)| format!("{place} = {name}; "))
            .collect()
    }

    /// Code that reads them again.
    fn reloaded(&self, which: impl Fn(&str) -> bool) -> String {
        let read = self.statics.iter().filter(|(place, _)| which(place));
        read.map(|(place, name)| format!(" {name} = {place};"))
            .collect()
    }

    /// An operation on a field by its name, which may be a global's.
    fn by_name(&self, code: String) -> String {
        let is_global = |place: &str| self.globals.contains(&place);
        let (stored, reloaded) = (self.stored(is_global), self.reloaded(is_global));
        match reloaded.is_empty() {
            true => code,
            false => format!("{{ {stored}let r = {code};{reloaded} r }}"),
        }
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

    /// `t[i] = value` for an integer `i`. There may be no memory for it.
    fn put(&mut self, t: &str, i: &str, value: &str) -> String {
        let number = self.number;
        let (done, own) = match self.held(t) {
            Some(own) => (
                format!("vm.hold(&mut h{number}_{own}, {t}, {i}, {value})"),
                format!("if h{number}_differ {{ {own} }} else {{ usize::MAX }}"),
            ),
            None => (
                format!("vm.tables[{t}.at()].set_item({i}, {value})"),
                "usize::MAX".to_owned(),
            ),
        };
        format!(
            "if !{done} {{ let done; ([{NAMES}], done) = vm.put_missed([{MOVED}], {own}, {t}, {i}, {value}); if done.is_err() {{ return Err(Thrown); }} }}"
        )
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
            true => taken(code),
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
                let other = taken(&format!("vm.put({t}, Value::num({n}), {value})"));
                format!("match num::exact({n}) {{ Some(i) => {put}, None => {other} }}")
            }
            ("get", [t, key]) => {
                let place = format!("vm.tables[{t}.at()]");
                let get = self.get(t, "i", &place);
                let other = self.by_name(format!("vm.get({t}, {key})"));
                format!("match {key}.as_int() {{ Some(i) => {get}, None => {other} }}")
            }
            ("set", [t, key, value]) => {
                let put = self.put(t, "i", value);
                let other = taken(&self.by_name(format!("vm.set({t}, {key}, {value}){placed}")));
                format!("match {key}.as_int() {{ Some(i) => {put}, None => {other} }}")
            }
            _ if PLAIN.contains(&name) => {
                let code = format!("vm.{name}({}){placed}", self.scan(args)?);
                taken(&match BY_NAME.contains(&name) {
                    true => self.by_name(code),
                    false => code,
                })
            }
            _ if OPEN.contains(&name) => {
                let call = format!(
                    "{GIVE} let r = vm.{name}({}){placed};{TAKE} r",
                    self.scan(args)?
                );
                match name {
                    "poll" | "tidy" => {
                        taken(&format!("(if vm.is_due() {{ {call} }} else {{ Ok(()) }})"))
                    }
                    _ => taken(&format!("{{ {call} }}")),
                }
            }
            _ => return None,
        };
        Some((code, end))
    }
}

/// The value of something that may fail, or the way out with its error.
fn taken(code: &str) -> String {
    format!("match {code} {{ Ok(v) => v, Err(e) => return Err(e) }}")
}

/// Whether no code of the program's runs in between: what may run is a collection without finalizers.
fn only_polls(text: &str) -> bool {
    let calls = OPEN
        .iter()
        .map(|op| text.matches(&format!("vm.{op}(")).count())
        .sum::<usize>();
    calls == text.matches("vm.tidy(").count()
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

/// The end of the literal of a string, a character or a byte that begins at a place, if one does.
fn literal_at(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let quote = *bytes.get(at)?;
    let is_literal = match quote {
        b'"' => true,
        // Anything else is a label.
        b'\'' => bytes.get(at + 1) == Some(&b'\\') || bytes.get(at + 2) == Some(&b'\''),
        _ => false,
    };
    if !is_literal {
        return None;
    }
    let mut end = at + 1;
    loop {
        match bytes.get(end)? {
            b'\\' => end += 2,
            b if *b == quote => return Some(end),
            _ => end += 1,
        }
    }
}

/// The bytes of some code that are in no literal, from a place on, and where they are.
fn outside_literals(text: &str, from: usize) -> impl Iterator<Item = (usize, u8)> {
    let mut at = from;
    std::iter::from_fn(move || {
        while let Some(end) = literal_at(text, at) {
            at = end + 1;
        }
        let byte = *text.as_bytes().get(at)?;
        at += 1;
        Some((at - 1, byte))
    })
}

/// The literals in some code.
fn literals(text: &str) -> impl Iterator<Item = &str> {
    let mut from = 0;
    std::iter::from_fn(move || {
        let at = (from..text.len()).find(|at| literal_at(text, *at).is_some())?;
        let end = literal_at(text, at)?;
        from = end + 1;
        text.get(at + 1..end)
    })
}

/// Whether a literal is words that cannot be taken for code: what is looked for in a loop is looked for in all of it.
fn is_plain(literal: &str) -> bool {
    let mut words = literal.split(' ');
    words.all(|word| {
        word.bytes().all(|b| b.is_ascii_lowercase()) && !matches!(word, "vm" | "return" | "break")
    })
}

/// Where the bracket that opens at a place closes.
fn closing(text: &str, open: usize) -> Option<usize> {
    let mut depth = 0;
    outside_literals(text, open)
        .find(|(_, b)| {
            depth += match b {
                b'(' | b'[' | b'{' => 1,
                b')' | b']' | b'}' => -1,
                _ => 0,
            };
            depth == 0
        })
        .map(|(at, _)| at)
}

/// The arguments of a call.
fn arguments(text: &str) -> Vec<&str> {
    let mut args = Vec::new();
    let (mut depth, mut start) = (0, 0);
    for (at, b) in outside_literals(text, 0) {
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

fn has_observe_miss(text: &str) -> bool {
    text.contains("vm.observe_miss_raw(") || text.contains("vm.observe_miss_walk(")
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Whether every `vm` use inside `text` is guaranteed never to invoke a host callback, GC
/// collection, or coroutine yield, so `vm.is_observing_reads()` is loop-invariant.
fn is_observer_invariant(text: &str, observer_safe: &HashSet<FuncId>) -> bool {
    if text.contains(".await") || !literals(text).all(is_plain) {
        return false;
    }
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(end) = literal_at(text, i) {
            i = end + 1;
            continue;
        }
        if bytes[i..].starts_with(b"vm")
            && (i == 0 || !is_ident_byte(bytes[i - 1]))
            && bytes.get(i + 2).is_none_or(|&b| !is_ident_byte(b))
        {
            if bytes.get(i + 2) == Some(&b'.') {
                let start = i + 3;
                let mut end = start;
                while bytes.get(end).is_some_and(|&b| is_ident_byte(b)) {
                    end += 1;
                }
                let member = &text[start..end];
                let ok = matches!(
                    member,
                    "tables" | "s" | "n" | "stack" | "funcs" | "cells" | "seed" | "top" | "depth"
                ) || PLAIN.binary_search(&member).is_ok()
                    || OBSERVER_SAFE_EXTRA.binary_search(&member).is_ok();
                if !ok {
                    return false;
                }
                i = end;
                continue;
            }
            // Passed as an argument (e.g. `f3(&mut *vm, ...)`): require a direct `f<id>` call in `observer_safe`.
            let prefix = text[..i].trim_end();
            let prefix = prefix
                .strip_suffix("&mut *")
                .or_else(|| prefix.strip_suffix("&mut "))
                .or_else(|| prefix.strip_suffix("&*"))
                .or_else(|| prefix.strip_suffix('&'))
                .unwrap_or(prefix)
                .trim_end();
            let Some(before_paren) = prefix.strip_suffix('(') else {
                return false;
            };
            let callee = before_paren.trim_end();
            let start = callee
                .rfind(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .map_or(0, |pos| pos + 1);
            let callee = &callee[start..];
            let Some(fid) = callee
                .strip_prefix('f')
                .and_then(|digits| digits.parse::<FuncId>().ok())
            else {
                return false;
            };
            if !observer_safe.contains(&fid) {
                return false;
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    true
}

/// Rewrites `vm.observe_miss_{raw,walk}(...)` inside an observer-invariant loop to test the
/// hoisted `_obs` boolean and invoke the cold `*_active` helper.
fn rewrite_observe_calls(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 64);
    let mut rest = text;
    while !rest.is_empty() {
        // Match `if <cond> == NIL { ... vm.observe_miss_{raw,walk}(...) ... }`.
        if let Some(if_at) = find_if_nil_observe(rest) {
            let (before, after_if) = rest.split_at(if_at);
            let rewritten_before = wrap_standalone_observe(before);
            out.push_str(&rewritten_before);
            let open = after_if.find('{').expect("matched brace");
            let close = closing(after_if, open).expect("balanced brace");
            let cond = &after_if[3..open];
            let block = after_if[open..=close]
                .replace("vm.observe_miss_raw(", "vm.observe_miss_raw_active(")
                .replace("vm.observe_miss_walk(", "vm.observe_miss_walk_active(");
            out.push_str("if _obs && ");
            out.push_str(cond);
            out.push_str(&block);
            rest = &after_if[close + 1..];
        } else {
            out.push_str(&wrap_standalone_observe(rest));
            break;
        }
    }
    out
}

fn is_only_observe_block(inner: &str) -> bool {
    let trimmed = inner.trim();
    if trimmed.contains('\n') {
        return false;
    }
    let body = trimmed.strip_suffix(';').unwrap_or(trimmed).trim();
    if let Some(rest) = body
        .strip_prefix("vm.observe_miss_raw(")
        .or_else(|| body.strip_prefix("vm.observe_miss_walk("))
    {
        let open = body.len() - rest.len() - 1;
        return closing(body, open) == Some(body.len() - 1);
    }
    if body.starts_with('{') && closing(body, 0) == Some(body.len() - 1) {
        return body.contains("let r = vm.observe_miss_walk(");
    }
    false
}

fn find_if_nil_observe(text: &str) -> Option<usize> {
    let mut search_from = 0;
    while let Some(rel) = text[search_from..].find("if ") {
        let at = search_from + rel;
        let boundary = at == 0 || !is_ident_byte(text.as_bytes()[at - 1]);
        if boundary {
            let tail = &text[at..];
            if let Some(open) = tail.find('{')
                && !tail[..open].contains('\n')
                && tail[..open].trim_end().ends_with("== NIL")
                && let Some(close) = closing(tail, open)
                && is_only_observe_block(&tail[open + 1..close])
            {
                return Some(at);
            }
        }
        search_from = at + 3;
    }
    None
}

fn wrap_standalone_observe(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((at, needle, replacement)) = [
        ("vm.observe_miss_raw(", "vm.observe_miss_raw_active("),
        ("vm.observe_miss_walk(", "vm.observe_miss_walk_active("),
    ]
    .into_iter()
    .filter_map(|(n, r)| rest.find(n).map(|at| (at, n, r)))
    .min_by_key(|(at, _, _)| *at)
    {
        out.push_str(&rest[..at]);
        let call = &rest[at..];
        let open = needle.len() - 1;
        let close = closing(call, open).expect("balanced observe call");
        let after = &call[close + 1..];
        let (semi, advance) = if after.starts_with(';') {
            (";", close + 2)
        } else {
            ("", close + 1)
        };
        out.push_str("if _obs { ");
        out.push_str(replacement);
        out.push_str(&call[needle.len()..=close]);
        out.push_str(" }");
        out.push_str(semi);
        rest = &call[advance..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brackets_in_literals_do_not_count() {
        for code in [
            r#"(a, "\\", b)"#,
            r#"(a, "\"", b)"#,
            r#"(a, "\\\"(", b)"#,
            r#"(b"}{[", '(', b'"', b'\'', '\\')"#,
            r"{ break 'l3 (1) }",
        ] {
            let text = format!("{code}) }} ]");
            assert_eq!(closing(&text, 0), Some(code.len() - 1), "{code}");
        }
        assert_eq!(closing("(a, (b)", 0), None);
    }

    #[test]
    fn commas_in_literals_and_brackets_separate_nothing() {
        let args = r#"t1, "a, \", b", f(x, y), ',', &[1, 2], 'l3"#;
        let expected = ["t1", r#""a, \", b""#, "f(x, y)", "','", "&[1, 2]", "'l3"];
        assert_eq!(arguments(args), expected);
        assert!(arguments("").is_empty());
    }

    #[test]
    fn a_loop_with_a_literal_that_could_be_code_is_left_alone() {
        let holds = |literal: &str| {
            let text = format!(
                "'l1: loop {{\nlet t1: Value = vm.tables[x1.at()].get_int(1_i64, vm.seed);\nvm.fail_on({literal});\n}}"
            );
            let found = Loop::new(&text, &(0..0));
            found.and_then(|found| found.rewrite(&text)).is_some()
        };
        assert!(holds(r#""initial value""#));
        for literal in [
            r#""vm.s[0]""#,
            r#""return ""#,
            r#""a = b""#,
            r#""{""#,
            r#"b"\\""#,
            "'?'",
        ] {
            assert!(!holds(literal), "{literal}");
        }
    }

    #[test]
    fn globals_are_in_their_places_while_a_field_is_named() {
        let text = "'l1: while t1 <= t2 {\nvm.put(x1, x2, x3);\nvm.s[4] = x4;\nlet t3: Value = vm.s[4];\nlet t4: Value = vm.s[1];\nvm.put_int(x1, 1_i64, t4);\n}";
        let held = Loop::new(text, &(4..9)).and_then(|found| found.rewrite(text));
        let held = held.unwrap_or_default();
        let named = "{ vm.s[4] = h1_s4; let r = vm.put(x1, x2, x3); h1_s4 = vm.s[4]; r }";
        assert!(held.contains(named), "{held}");
    }

    #[test]
    fn observer_hoisting_preserves_user_if_nil_and_rejects_host_calls() {
        let mut safe = HashSet::default();
        safe.insert(3);

        // User `if x == NIL { ... }` block with body statements must NOT be gated on `_obs`.
        let user_if = "'l1: while t1 <= t2 {\nif x == NIL {\nacc = acc + 1;\nvm.observe_miss_raw(x0, Value(1));\n}\nif t6 == NIL { vm.observe_miss_walk(x0, Value(2)); }\nt1 += 1;\n}";
        assert!(is_observer_invariant(user_if, &safe));
        let rewritten = rewrite_observe_calls(user_if);
        assert!(
            rewritten.contains("\nif x == NIL {\nacc = acc + 1;\nif _obs { vm.observe_miss_raw_active(x0, Value(1)) };\n}"),
            "user `if x == NIL` was wrongly gated:\n{rewritten}"
        );
        assert!(
            rewritten
                .contains("if _obs && t6 == NIL { vm.observe_miss_walk_active(x0, Value(2)); }"),
            "single-line observe guard not fused:\n{rewritten}"
        );
        let let_expr =
            "{ vm.s[0] = h1_s0; let r = vm.observe_miss_walk(x0, Value(2)); h1_s0 = vm.s[0]; r }";
        let rewritten_let = rewrite_observe_calls(let_expr);
        assert!(
            rewritten_let
                .contains("let r = if _obs { vm.observe_miss_walk_active(x0, Value(2)) };"),
            "standalone let-bound observe must keep semicolon outside block:\n{rewritten_let}"
        );

        // Nested outlined inner loop inside an observer-invariant outer loop must bind its own `_obs`.
        let outer_stmt = "\
let mut t1: i64 = 1_i64;\n\
let t2: i64 = 100_i64;\n\
let mut t3: i64 = 1_i64;\n\
let t4: i64 = 100_i64;\n\
'l1: while t1 <= t2 {\n\
let x1: Value = vm.tables[x0.at()].get_int(t1, vm.seed);\n\
'l2: while t3 <= t4 {\n\
let t5: Value = vm.tables[x1.at()].get_int(t3, vm.seed);\n\
if t5 == NIL { vm.observe_miss_raw(x1, Value(1)); }\n\
t3 += 1_i64;\n\
}\n\
if x1 == NIL { vm.observe_miss_raw(x0, Value(2)); }\n\
t1 += 1_i64;\n\
}\n";
        let stmts = vec![outer_stmt.to_owned()];
        let mut loops = Loops::new("f0", "vm: &mut Vm, x0: Value", &stmts, false, 0..0, &safe);
        let out = loops.rewrite(&stmts[0]);
        assert!(
            out.contains("let _obs = vm.is_observing_reads();"),
            "outer loop must bind `_obs`:\n{out}"
        );
        assert!(
            loops.functions.contains("fn f0_l2(")
                && loops
                    .functions
                    .contains("let _obs = vm.is_observing_reads();"),
            "outlined inner loop must bind its own `_obs`:\n{}",
            loops.functions
        );

        // Safe direct call `f3(&mut *vm, ...)` stays invariant; unsafe `f4`, `vm.tidy`, `vm.call`, `.await` do not.
        assert!(is_observer_invariant(
            "'l1: while t1 <= t2 { let _ = f3(&mut *vm, x0)?; vm.observe_miss_raw(x0, Value(1)); }",
            &safe
        ));
        for unsafe_loop in [
            "'l1: while t1 <= t2 { let _ = f4(&mut *vm, x0)?; vm.observe_miss_raw(x0, Value(1)); }",
            "'l1: while t1 <= t2 { if vm.debt > 0 { vm.tidy(&[])?; } vm.observe_miss_raw(x0, Value(1)); }",
            "'l1: while t1 <= t2 { vm.index_slow(x0, Value(1), &S[0])?; vm.observe_miss_raw(x0, Value(1)); }",
            "'l1: while t1 <= t2 { async_rt::nested(&cx, f, a).await?; vm.observe_miss_raw(x0, Value(1)); }",
        ] {
            assert!(
                !is_observer_invariant(unsafe_loop, &safe),
                "must NOT treat loop as observer-invariant: {unsafe_loop}"
            );
        }
    }
}
