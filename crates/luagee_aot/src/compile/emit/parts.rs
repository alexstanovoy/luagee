//! Splits long functions.
//!
//! A program's own statements, and what builds its data, can be one function of many thousands of lines, and compilers
//! take far more than twice as long for a function twice as long. Runs of such a function's statements become functions
//! of their own: the variables they use are passed in, and those they set are given back.

use std::fmt::Write;

use super::super::map::{HashMap, HashSet};
use super::exits::epoch;
use super::{Emit, REBORROW_VM, Text};
use crate::rt::Value;

/// Longer functions are split.
const LONG: usize = 1 << 15;

/// How much shorter than those a part is.
const SHORTER: usize = 4;

/// How many constant stores in a row become data.
const STORES: usize = 4;

/// What a part takes besides variables.
const CONTEXT: [(&str, &str, &str); 5] = [
    ("vm", "&mut Vm", "&mut *vm"),
    ("d", "u64", "d"),
    ("me", "Value", "me"),
    ("va", "Args", "va"),
    ("fp", "usize", "fp"),
];

/// A statement of a function's own block, printed.
pub(super) struct Piece<'a> {
    text: &'a str,
    /// Every name in it.
    pub names: HashSet<&'a str>,
    /// The variables it declares for those after it, with their types.
    declares: Vec<(&'a str, &'a str)>,
    /// The variables it assigns.
    assigns: Vec<&'a str>,
    /// Control only leaves it at its end, or with an error.
    movable: bool,
}

impl<'a> Piece<'a> {
    pub fn new(text: &'a str) -> Piece<'a> {
        let mut piece = Piece {
            text,
            names: names(text).collect(),
            declares: Vec::new(),
            assigns: Vec::new(),
            movable: !text.contains("'g") && !text.contains("'tail"),
        };
        let mut depth = 0;
        for line in text.lines() {
            if let (0, Some(rest)) = (depth, line.strip_prefix("let ")) {
                let rest = rest.strip_prefix("mut ").unwrap_or(rest);
                if let Some((name, ty)) = rest
                    .split_once(" = ")
                    .and_then(|(left, _)| left.split_once(": "))
                {
                    piece.declares.push((name, ty));
                }
            }
            let targets = line
                .split_once(" = ")
                .map(|(targets, _)| targets)
                .filter(|targets| is_variable(targets) || targets.starts_with('('));
            piece.assigns.extend(
                targets
                    .into_iter()
                    .flat_map(names)
                    .filter(|name| is_variable(name)),
            );
            piece.movable &= !line.starts_with("return ") || line.starts_with("return Err(");
            depth += line.matches('{').count();
            depth -= line.matches('}').count().min(depth);
        }
        piece
    }
}

impl Emit<'_, '_> {
    /// How long a function may be.
    pub(super) fn longest(&self) -> usize {
        self.options.longest.unwrap_or(LONG)
    }

    /// Prints a function's statements, runs of them as calls; the functions they call are returned.
    pub(super) fn in_parts(
        &self,
        out: &mut String,
        name: &str,
        own: &Text,
        statements: &[String],
    ) -> String {
        let statements: Vec<String> = statements.iter().map(|s| with_data(s)).collect();
        let mut pieces: Vec<Piece<'_>> = statements.iter().map(|s| Piece::new(s)).collect();
        // The first is what comes before all statements.
        pieces[0].movable = false;
        // Where each name is used last.
        let mut last: HashMap<&str, usize> = HashMap::default();
        for (i, piece) in pieces.iter().enumerate() {
            last.extend(piece.names.iter().map(|name| (*name, i)));
        }
        let long = self.longest() / SHORTER;
        let mut known: HashMap<&str, &str> = HashMap::default();
        let mut parts = String::new();
        let (mut from, mut count) = (0, 0);
        while from < pieces.len() {
            let mut to = from;
            let mut size = 0;
            while to < pieces.len() && pieces[to].movable && size < long {
                size += pieces[to].text.len();
                to += 1;
            }
            let run = &pieces[from..to.max(from + 1)];
            if size <= long / 8 {
                run.iter().for_each(|piece| out.push_str(piece.text));
            } else {
                let part = Part {
                    name: format!("{name}_{count}"),
                    throws: own.throws,
                    apart: false,
                    exits: own.exits,
                    suspends: own.is_async,
                };
                part.print(out, &mut parts, run, &known, |name| last[name] >= to);
                count += 1;
            }
            known.extend(run.iter().flat_map(|piece| piece.declares.iter().copied()));
            from += run.len();
        }
        parts
    }
}

/// A function made of a part of another.
pub(super) struct Part {
    pub name: String,
    pub throws: bool,
    /// Where it is called is not where the compiler should expect to be.
    pub apart: bool,
    /// The function it is a part of can be left.
    pub exits: bool,
    /// A coroutine may be suspended in it.
    pub suspends: bool,
}

impl Part {
    /// Prints its call and itself. `known` are the variables declared before it, with their types.
    pub fn print<'a>(
        &self,
        out: &mut String,
        parts: &mut String,
        run: &[Piece<'a>],
        known: &HashMap<&'a str, &'a str>,
        is_used_later: impl Fn(&str) -> bool,
    ) {
        let uses = |name: &str| run.iter().any(|piece| piece.names.contains(name));
        let mut given: Vec<(&str, &str)> = known
            .iter()
            .map(|(name, ty)| (*name, *ty))
            .filter(|(name, _)| uses(name))
            .collect();
        given.sort_unstable();
        let declared: Vec<(&str, &str)> = run
            .iter()
            .flat_map(|piece| piece.declares.iter().copied())
            .filter(|(name, _)| is_used_later(name))
            .collect();
        let assigned = |name: &str| run.iter().any(|piece| piece.assigns.contains(&name));
        let mut back: Vec<(&str, &str)> = given
            .iter()
            .copied()
            .filter(|(name, _)| assigned(name) && is_used_later(name))
            .collect();
        back.extend(&declared);
        // What may be suspended borrows the state anew, whenever it goes on.
        let context: Vec<_> = CONTEXT
            .iter()
            .filter(|(name, ..)| uses(name) && !(self.suspends && *name == "vm"))
            .collect();
        declared
            .iter()
            .for_each(|(name, ty)| _ = writeln!(out, "let mut {name}: {ty};"));
        let list = |items: &[(&str, &str)]| {
            items
                .iter()
                .map(|(name, _)| format!("{name}, "))
                .collect::<String>()
        };
        let types: String = back.iter().map(|(_, ty)| format!("{ty}, ")).collect();
        let (open, close, fails) = if self.throws {
            ("Ok(", ")", "?")
        } else {
            ("", "", "")
        };
        let name = &self.name;
        let own_args: String = context
            .iter()
            .map(|(_, _, code)| format!("{code}, "))
            .collect();
        let (back_list, given_list) = (list(&back), list(&given));
        if self.suspends {
            let has_d = uses("d");
            if has_d {
                writeln!(out, "let d0_part = vm.resume_offset(d);").ok();
            }
            writeln!(
                out,
                "drop(vm);\nlet r = {name}(&cx, {own_args}{given_list}).await;\n{REBORROW_VM}"
            )
            .ok();
            if has_d {
                writeln!(out, "d = vm.sync_resumed_depth(d0_part);").ok();
            }
            writeln!(out, "({back_list}) = r{fails};").ok();
        } else {
            writeln!(
                out,
                "({back_list}) = {name}({own_args}{given_list}){fails};"
            )
            .ok();
        }
        let params: String = context
            .iter()
            .map(|(name, ty, _)| {
                if self.suspends && *name == "d" {
                    format!("mut {name}: {ty}, ")
                } else {
                    format!("{name}: {ty}, ")
                }
            })
            .collect();
        let params = given.iter().fold(params, |params, (name, ty)| {
            params + &format!("mut {name}: {ty}, ")
        });
        let result = if self.throws {
            format!("R<({types})>")
        } else {
            format!("({types})")
        };
        let attributes = if self.apart {
            "#[inline(never)]\n#[cold]"
        } else {
            "#[inline(never)]"
        };
        if self.suspends {
            writeln!(
                parts,
                "{attributes}\nasync fn {name}(cx: &Cx, {params}) -> {result} {{\nlet mut cell = cx.cell();\n\
                 let mut vm = cell.borrow_mut();"
            )
            .ok();
        } else {
            writeln!(parts, "{attributes}\nfn {name}({params}) -> {result} {{").ok();
        }
        if self.exits
            && let Some(epoch) = run.iter().find_map(|piece| epoch(piece.text))
        {
            parts.push_str(epoch);
        }
        run.iter().for_each(|piece| parts.push_str(piece.text));
        writeln!(parts, "{open}({back_list}){close}\n}}").ok();
    }
}

/// Lines that store constants in tables, as data a loop goes over.
fn with_data(text: &str) -> String {
    let mut kept = String::new();
    let mut stores: Vec<(&str, String)> = Vec::new();
    for line in text.split_inclusive('\n').chain([""]) {
        if let Some(store) = constant_store(line) {
            stores.push((line, store));
            continue;
        }
        if stores.len() < STORES {
            stores.iter().for_each(|(line, _)| kept.push_str(line));
        } else {
            let data: String = stores
                .iter()
                .map(|(_, store)| format!("{store}, "))
                .collect();
            writeln!(kept, "vm.put_all(&[{data}])?;").ok();
        }
        stores.clear();
        kept.push_str(line);
    }
    kept
}

/// The table, key and value of a line that stores a constant.
fn constant_store(line: &str) -> Option<String> {
    let inner = line.strip_suffix(")?;\n")?;
    let (key, rest) = match inner.strip_prefix("vm.put_field(") {
        Some(rest) => (None, rest),
        None => {
            let rest = inner.strip_prefix("vm.put_int(")?;
            let int: i64 = rest
                .split(", ")
                .nth(1)?
                .strip_suffix("_i64")?
                .parse()
                .ok()?;
            (Some(format!("Value({:#x})", Value::int(int).0)), rest)
        }
    };
    let words: Vec<&str> = rest.split(", ").collect();
    let (table, key, value) = match (key, &words[..]) {
        (None, [table, key, _, value]) => (*table, (*key).to_owned(), *value),
        (Some(key), [table, _, value]) => (*table, key, *value),
        _ => return None,
    };
    let is_constant =
        |code: &str| code.starts_with("Value(0x") || matches!(code, "NIL" | "TRUE" | "FALSE");
    (is_constant(table) && is_constant(&key) && is_constant(value))
        .then(|| format!("{table}, {key}, {value}"))
}

fn is_variable(name: &str) -> bool {
    name.strip_prefix('x')
        .is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
}

/// The words of a text.
pub(super) fn names(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|word| !word.is_empty())
}
