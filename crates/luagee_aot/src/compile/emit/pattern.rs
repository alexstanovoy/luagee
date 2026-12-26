//! Compiles constant patterns to Rust.
//!
//! An item is a few instructions and falls through to the next. Only where a repeated item may have taken what the
//! rest needs is the rest a function of its own, tried for each length: when the byte after a repetition cannot
//! belong to it, which is most often, there is one length to try.

use std::fmt::Write;

use super::super::flow::Many;
use super::super::hir::{Expr, Kind, Name};
use super::super::plan::Repr;
use super::super::ty::{self, BUILTIN, FUNC, NIL, NUM, STR, TABLE, Ty};
use super::{Emit, Val, Values, bytes};
use crate::rt::{Value, lib};

/// The most captures a pattern can have.
const CAPTURES: usize = 32;

/// A set of bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Set([u64; 4]);

impl Set {
    const NONE: Set = Set([0; 4]);
    const ALL: Set = Set([!0; 4]);

    fn of(holds: impl Fn(u8) -> bool) -> Set {
        let mut set = Set::NONE;
        (0..=255)
            .filter(|byte| holds(*byte))
            .for_each(|byte| set.0[usize::from(byte >> 6)] |= 1 << (byte & 63));
        set
    }

    fn has(self, byte: u8) -> bool {
        self.0[usize::from(byte >> 6)] >> (byte & 63) & 1 != 0
    }

    fn or(self, other: Set) -> Set {
        Set(std::array::from_fn(|i| self.0[i] | other.0[i]))
    }

    fn not(self) -> Set {
        Set(self.0.map(|word| !word))
    }

    fn meets(self, other: Set) -> bool {
        (0..4).any(|i| self.0[i] & other.0[i] != 0)
    }

    /// The one byte in it.
    fn single(self) -> Option<u8> {
        let count: u32 = self.0.iter().map(|word| word.count_ones()).sum();
        (0..=255)
            .find(|byte| self.has(*byte))
            .filter(|_| count == 1)
    }

    /// `%d` and its like; any other letter stands for itself.
    fn class(letter: u8) -> Set {
        let set = match letter.to_ascii_lowercase() {
            b'a' => Set::of(|b| b.is_ascii_alphabetic()),
            b'c' => Set::of(|b| b.is_ascii_control()),
            b'd' => Set::of(|b| b.is_ascii_digit()),
            b'g' => Set::of(|b| b.is_ascii_graphic()),
            b'l' => Set::of(|b| b.is_ascii_lowercase()),
            b'p' => Set::of(|b| b.is_ascii_punctuation()),
            b's' => Set::of(|b| matches!(b, b' ' | b'\t'..=b'\r')),
            b'u' => Set::of(|b| b.is_ascii_uppercase()),
            b'w' => Set::of(|b| b.is_ascii_alphanumeric()),
            b'x' => Set::of(|b| b.is_ascii_hexdigit()),
            b'z' => Set::of(|b| b == 0),
            _ => return Set::of(|b| b == letter),
        };
        if letter.is_ascii_uppercase() {
            set.not()
        } else {
            set
        }
    }

    /// Code that asks whether a byte is in it.
    fn test(self, byte: &str) -> String {
        if self == Set::ALL || self == Set::NONE {
            return (self == Set::ALL).to_string();
        }
        if let Some(one) = self.single() {
            return format!("{byte} == {one}");
        }
        if let Some(one) = self.not().single() {
            return format!("{byte} != {one}");
        }
        for (set, not) in [(self, ""), (self.not(), "!")] {
            let ranges = set.ranges();
            if ranges.len() <= 3 {
                let ranges: Vec<String> = ranges
                    .iter()
                    .map(|(low, high)| format!("{low}..={high}"))
                    .collect();
                return format!("{not}matches!({byte}, {})", ranges.join(" | "));
            }
        }
        format!("Bytes({:?}).has({byte})", self.0)
    }

    fn ranges(self) -> Vec<(u8, u8)> {
        let mut ranges: Vec<(u8, u8)> = Vec::new();
        for byte in (0..=255).filter(|byte| self.has(*byte)) {
            match ranges.last_mut() {
                Some((_, high)) if *high + 1 == byte => *high = byte,
                _ => ranges.push((byte, byte)),
            }
        }
        ranges
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Repeat {
    Once,
    /// `*` and `+`: as many as there are; at least none, or one.
    Most(bool),
    /// `-`: as few as will do.
    Least,
    Maybe,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Item {
    Byte(Set, Repeat),
    Open(usize),
    Close(usize),
    /// `()`.
    Here(usize),
    /// `%bxy`, `%f[set]`, `%1`.
    Balance(u8, u8),
    Frontier(Set),
    Again(usize),
    End,
}

/// What a match can begin with.
struct First {
    bytes: Set,
    /// It may take nothing: anywhere, or at the end only.
    empty: bool,
    at_end: bool,
}

/// A pattern taken apart.
#[derive(Clone, Debug)]
pub(super) struct Pattern {
    anchored: bool,
    items: Vec<Item>,
    /// Whether each capture is a position.
    captures: Vec<bool>,
    /// Its code counts the steps it takes.
    counts: bool,
}

/// Takes a pattern apart; `anchors` tells whether a `^` at its start is one. None if it is malformed.
fn parse(pattern: &[u8], anchors: bool) -> Option<Pattern> {
    let anchored = anchors && pattern.first() == Some(&b'^');
    let mut parsed = Pattern {
        anchored,
        items: Vec::new(),
        captures: Vec::new(),
        counts: false,
    };
    let mut open: Vec<usize> = Vec::new();
    let mut rest = &pattern[usize::from(anchored)..];
    while let Some((&byte, after)) = rest.split_first() {
        let item = match (byte, after) {
            (b'(', [b')', tail @ ..]) => {
                rest = tail;
                parsed.captures.push(true);
                Item::Here(parsed.captures.len() - 1)
            }
            (b'(', _) => {
                rest = after;
                open.push(parsed.captures.len());
                parsed.captures.push(false);
                Item::Open(parsed.captures.len() - 1)
            }
            (b')', _) => {
                rest = after;
                Item::Close(open.pop()?)
            }
            (b'$', []) => {
                rest = after;
                Item::End
            }
            (b'%', [b'b', x, y, tail @ ..]) => {
                rest = tail;
                Item::Balance(*x, *y)
            }
            (b'%', [b'b', ..]) => return None,
            (b'%', [b'f', tail @ ..]) => {
                let set;
                (set, rest) = parse_set(tail.strip_prefix(b"[")?)?;
                Item::Frontier(set)
            }
            (b'%', [digit @ b'0'..=b'9', tail @ ..]) => {
                rest = tail;
                let capture = usize::from(digit - b'0').checked_sub(1)?;
                let closed =
                    parsed.captures.get(capture) == Some(&false) && !open.contains(&capture);
                Item::Again(closed.then_some(capture)?)
            }
            _ => {
                let set;
                (set, rest) = parse_single(rest)?;
                let (repeat, len) = match rest.first() {
                    Some(b'*') => (Repeat::Most(false), 1),
                    Some(b'+') => (Repeat::Most(true), 1),
                    Some(b'-') => (Repeat::Least, 1),
                    Some(b'?') => (Repeat::Maybe, 1),
                    _ => (Repeat::Once, 0),
                };
                rest = &rest[len..];
                Item::Byte(set, repeat)
            }
        };
        parsed.items.push(item);
    }
    (open.is_empty() && parsed.captures.len() <= CAPTURES).then_some(parsed)
}

/// The set one item names, and what follows it.
fn parse_single(pattern: &[u8]) -> Option<(Set, &[u8])> {
    match pattern {
        [b'.', rest @ ..] => Some((Set::ALL, rest)),
        [b'%', class, rest @ ..] => Some((Set::class(*class), rest)),
        [b'%'] => None,
        [b'[', rest @ ..] => parse_set(rest),
        [byte, rest @ ..] => Some((Set::of(|b| b == *byte), rest)),
        [] => None,
    }
}

/// A set after its `[`: its first byte is part of it, even a `]`.
fn parse_set(pattern: &[u8]) -> Option<(Set, &[u8])> {
    let (negated, mut rest) = match pattern {
        [b'^', rest @ ..] => (true, rest),
        _ => (false, pattern),
    };
    let mut set = Set::NONE;
    let mut first = true;
    loop {
        let more;
        (more, rest) = match rest {
            [b']', rest @ ..] if !first => {
                return Some((if negated { set.not() } else { set }, rest));
            }
            [b'%', class, rest @ ..] => (Set::class(*class), rest),
            [b'%'] | [] => return None,
            [low, b'-', high, rest @ ..] if *high != b']' => {
                (Set::of(|b| (*low..=*high).contains(&b)), rest)
            }
            [byte, rest @ ..] => (Set::of(|b| b == *byte), rest),
        };
        set = set.or(more);
        first = false;
    }
}

/// What some items can begin with.
fn first(items: &[Item]) -> First {
    let mut bytes = Set::NONE;
    for item in items {
        match item {
            Item::Byte(set, repeat) => {
                bytes = bytes.or(*set);
                if matches!(repeat, Repeat::Once | Repeat::Most(true)) {
                    return First {
                        bytes,
                        empty: false,
                        at_end: false,
                    };
                }
            }
            Item::Balance(open, _) => {
                bytes = bytes.or(Set::of(|b| b == *open));
                return First {
                    bytes,
                    empty: false,
                    at_end: false,
                };
            }
            Item::Frontier(_) | Item::Again(_) => {
                return First {
                    bytes: Set::ALL,
                    empty: true,
                    at_end: true,
                };
            }
            Item::End => {
                return First {
                    bytes,
                    empty: false,
                    at_end: true,
                };
            }
            Item::Open(_) | Item::Close(_) | Item::Here(_) => {}
        }
    }
    First {
        bytes,
        empty: true,
        at_end: true,
    }
}

/// Whether some items match whatever comes.
fn always(items: &[Item]) -> bool {
    items.iter().all(|item| match item {
        Item::Byte(_, repeat) => !matches!(repeat, Repeat::Once | Repeat::Most(true)),
        Item::Open(_) | Item::Close(_) | Item::Here(_) => true,
        _ => false,
    })
}

impl Pattern {
    /// Code that counts steps, if the program counts fuel.
    fn steps(&self, count: &str) -> String {
        if self.counts {
            format!("trial.steps({count})?;\n")
        } else {
            String::new()
        }
    }

    /// The code that matches the items from one on at `i`. The items that must be functions are added to `apart`.
    fn code(&self, from: usize, name: &str, apart: &mut Vec<usize>) -> String {
        let mut code = String::new();
        let mut at = from;
        while let Some(item) = self.items.get(at) {
            let rest = &self.items[at + 1..];
            at += 1;
            match *item {
                Item::Byte(set, Repeat::Once) => {
                    let mut text: Vec<u8> = set.single().into_iter().collect();
                    while let (false, Some(Item::Byte(set, Repeat::Once))) =
                        (text.is_empty(), self.items.get(at))
                    {
                        let Some(byte) = set.single() else {
                            break;
                        };
                        text.push(byte);
                        at += 1;
                    }
                    match text.len() {
                        0 | 1 => writeln!(
                            code,
                            "if i >= s.len() || !({}) {{ return None; }}\ni += 1;",
                            set.test("s[i]")
                        )
                        .ok(),
                        n => writeln!(
                            code,
                            "if !s[i..].starts_with({}) {{ return None; }}\ni += {n};",
                            bytes(&text)
                        )
                        .ok(),
                    };
                }
                Item::Byte(set, repeat) => {
                    let after = first(rest);
                    let settled = always(rest) || (!after.empty && !after.bytes.meets(set));
                    let next = format!("{name}_{at}(s, i, trial)");
                    let step = self.steps("1");
                    let test = set.test("s[i]");
                    if repeat == Repeat::Most(true) {
                        writeln!(
                            code,
                            "if i >= s.len() || !({test}) {{ return None; }}\ni += 1;"
                        )
                        .ok();
                    }
                    match repeat {
                        // As few as will do is none when anything does, and all when only what follows ends it.
                        Repeat::Least if always(rest) => {}
                        Repeat::Least if !settled => {
                            apart.push(at);
                            writeln!(code, "loop {{\n{step}if let Some(end) = {next} {{ return Some(end); }}\nif i >= s.len() || !({test}) {{ return None; }}\ni += 1;\n}}").ok();
                            return code;
                        }
                        Repeat::Maybe if settled => {
                            _ = writeln!(code, "if i < s.len() && {test} {{ i += 1; }}")
                        }
                        Repeat::Maybe => {
                            apart.push(at);
                            let taken = next.replace(", i,", ", i + 1,");
                            writeln!(code, "if i < s.len() && {test} {{\nif let Some(end) = {taken} {{ return Some(end); }}\n}}").ok();
                        }
                        _ => {
                            if !settled || self.counts {
                                writeln!(code, "let low = i;").ok();
                            }
                            match set.not().single() {
                                _ if set == Set::ALL => code.push_str("i = s.len();\n"),
                                Some(end) => {
                                    _ = writeln!(
                                        code,
                                        "i += find_byte(&s[i..], {end}).unwrap_or(s.len() - i);"
                                    )
                                }
                                None => {
                                    _ = writeln!(code, "while i < s.len() && {test} {{ i += 1; }}")
                                }
                            }
                            code.push_str(&self.steps("i - low"));
                            if !settled {
                                apart.push(at);
                                writeln!(code, "loop {{\n{step}if let Some(end) = {next} {{ return Some(end); }}\nif i == low {{ return None; }}\ni -= 1;\n}}").ok();
                                return code;
                            }
                        }
                    }
                }
                Item::Open(k) => _ = writeln!(code, "trial.captures[{k}].0 = i;"),
                Item::Close(k) => _ = writeln!(code, "trial.captures[{k}].1 = i;"),
                Item::Here(k) => _ = writeln!(code, "trial.captures[{k}] = (i, POSITION);"),
                Item::Balance(open, close) => {
                    let steps = self.steps("end.unwrap_or(s.len()) - i");
                    writeln!(
                        code,
                        "let end = balance(s, i, {open}, {close});\n{steps}i = end?;"
                    )
                    .ok();
                }
                Item::Frontier(set) => {
                    let (before, here) = (set.test("before"), set.test("here"));
                    writeln!(
                        code,
                        "let before = if i == 0 {{ 0 }} else {{ s[i - 1] }};\nlet here = s.get(i).copied().unwrap_or(0);\nif {before} || !({here}) {{ return None; }}"
                    )
                    .ok();
                }
                Item::Again(k) => {
                    let steps = self.steps("to - from");
                    writeln!(code, "let (from, to) = trial.captures[{k}];\n{steps}if !s[i..].starts_with(&s[from..to]) {{ return None; }}\ni += to - from;").ok();
                }
                Item::End => code.push_str("if i != s.len() { return None; }\n"),
            }
        }
        code.push_str("Some(i)\n");
        code
    }

    /// The pattern as a type of the generated module.
    fn print(&self, name: &str, text: &[u8]) -> String {
        let n = self.captures.len();
        let start = first(&self.items);
        let mut next = match start.bytes.single() {
            _ if self.anchored || start.empty => "Some(0)".to_owned(),
            Some(byte) => format!("find_byte(&s[at..], {byte})"),
            None => format!("s[at..].iter().position(|b| {})", start.bytes.test("*b")),
        };
        if start.at_end && !start.empty {
            next.push_str(".or(Some(s.len() - at))");
        }
        let lower = name.to_lowercase();
        let mut apart = Vec::new();
        let run = self.code(0, &lower, &mut apart);
        let mut out = format!(
            "/// {}\nstruct {name};\nimpl Pattern<{n}> for {name} {{\nconst ANCHORED: bool = {};\n#[inline(always)]\nfn next(s: &[u8], at: usize) -> Option<usize> {{\n{next}.map(|n| at + n)\n}}\n#[inline]\nfn run(s: &[u8], at: usize, trial: &mut Trial<{n}>) -> Option<usize> {{\nlet mut i = at;\n{run}}}\n}}\n",
            text.escape_ascii(),
            self.anchored,
        );
        let mut done = Vec::new();
        while let Some(at) = apart.pop() {
            if !done.contains(&at) {
                done.push(at);
                let rest = self.code(at, &lower, &mut apart);
                writeln!(out, "fn {lower}_{at}(s: &[u8], mut i: usize, trial: &mut Trial<{n}>) -> Option<usize> {{\n{rest}}}").ok();
            }
        }
        out
    }
}

impl Emit<'_, '_> {
    /// The compiled form of a pattern: its type's name and what it captures. None if it is malformed: the library's own
    /// search words the error.
    fn pattern(&mut self, text: &Name, anchors: bool) -> Option<(String, Pattern)> {
        let key = (text.clone(), anchors);
        let known = self.patterns.iter().position(|(known, _)| *known == key);
        let mut parsed = parse(text, anchors)?;
        parsed.counts = self.options.fuel;
        let i = known.unwrap_or(self.patterns.len());
        let name = format!("M{i}");
        if known.is_none() {
            self.patterns.push((key, parsed.print(&name, text)));
        }
        Some((format!("{name}, {}", parsed.captures.len()), parsed))
    }

    /// `string.find`, `match` and `gsub` with a constant pattern.
    pub(super) fn string_call(
        &mut self,
        name: &str,
        args: &[Val],
        (open, most): (bool, usize),
        id: usize,
        site: &str,
        results: &Many,
    ) -> Option<Values> {
        let text = args.get(1)?.ty.one_string()?.clone();
        if self.is_tested() {
            return None;
        }
        match name {
            "find" | "match" => {
                self.search(name == "find", &text, args, (open, most), site, results)
            }
            "gsub" => self.substitution(&text, args, id, site),
            _ => None,
        }
    }

    fn search(
        &mut self,
        find: bool,
        text: &Name,
        args: &[Val],
        (open, most): (bool, usize),
        site: &str,
        results: &Many,
    ) -> Option<Values> {
        let plain = match args.get(3) {
            _ if !find => false,
            Some(plain) if plain.ty.only(NIL | ty::FALSE) => false,
            Some(plain) if plain.ty.only(!(NIL | ty::FALSE)) => true,
            Some(_) => return None,
            None => false,
        };
        let (form, pattern) = match plain {
            true => {
                let quoted = text
                    .iter()
                    .flat_map(|byte| match byte.is_ascii_alphanumeric() {
                        true => vec![*byte],
                        false => vec![b'%', *byte],
                    });
                self.pattern(&quoted.collect::<Vec<u8>>().into(), true)?
            }
            false => self.pattern(text, true)?,
        };
        let whole = usize::from(!find && pattern.captures.is_empty());
        let count = pattern.captures.len() + whole + if find { 2 } else { 0 };
        if (open && count > 1) || args.len() > 4 {
            // How many values there are shows.
            return None;
        }
        let s = self.string_arg(&args[0], 0, site);
        let from = match args.get(2) {
            Some(from) if !from.ty.only(NIL) => {
                let from = self.argument(super::library::POSITION, Some(from), 2, site);
                format!("vm.offset({s}, {from})")
            }
            _ => "0".to_owned(),
        };
        self.text.vm = true;
        let found = self.temp();
        self.line(&format!("let {found} = vm.find_in::<{form}>({s}, {from});"));
        // The end of the fuel may have ended it.
        self.burn(0);
        let kept = count.min(most.max(1));
        let mut codes = Vec::new();
        if find {
            codes.extend([
                "Value::int(f.start as i64 + 1)".to_owned(),
                "Value::int(f.end as i64)".to_owned(),
            ]);
        }
        if whole == 1 {
            codes.push(format!("vm.slice({s}, f.start, f.end)?"));
        }
        for (k, position) in pattern.captures.iter().enumerate() {
            codes.push(match position {
                true => format!("Value::int(f.captures[{k}].0 as i64 + 1)"),
                false => format!("vm.slice({s}, f.captures[{k}].0, f.captures[{k}].1)?"),
            });
        }
        codes.truncate(kept);
        self.text.throws |= codes.iter().any(|code| code.ends_with('?'));
        let given = self.temp();
        let list = |codes: &[String]| {
            codes
                .iter()
                .map(|code| format!("{code}, "))
                .collect::<String>()
        };
        self.line(&format!(
            "let {given} = match {found} {{\nSome(f) => ({}),\nNone => ({}),\n}};",
            list(&codes),
            "NIL, ".repeat(kept)
        ));
        let vals = (0..kept).map(|i| Val {
            code: format!("{given}.{i}"),
            repr: Repr::Value,
            ty: results.get(i),
        });
        Some(Values::List(vals.collect()))
    }

    /// The code of a string argument.
    fn string_arg(&mut self, val: &Val, i: usize, site: &str) -> String {
        self.argument(super::library::TEXT, Some(val), i, site)
    }

    fn substitution(&mut self, text: &Name, args: &[Val], id: usize, site: &str) -> Option<Values> {
        let by = args.get(2)?;
        if args.len() > 4
            || by.ty.is_bottom()
            || !(by.ty.only(STR | NUM) || by.ty.only(TABLE) || by.ty.only(FUNC))
        {
            return None;
        }
        let (form, pattern) = self.pattern(text, true)?;
        let s = self.string_arg(&args[0], 0, site);
        let kind = by.ty.clone();
        let by = match kind.only(STR | NUM) {
            true => self.string_arg(by, 2, site),
            false => self.value(by),
        };
        let most = match args.get(3) {
            Some(most) if !most.ty.only(NIL) => {
                let most = most.clone();
                self.argument(super::library::COUNT, Some(&most), 3, site)
            }
            _ => "i64::MAX".to_owned(),
        };
        self.text.vm = true;
        self.clear_tail(None);
        if self.is_collecting(id) {
            for (code, ty) in [(&s, Ty::STR), (&by, kind.clone())] {
                self.protect(&Val {
                    code: code.clone(),
                    repr: Repr::Value,
                    ty,
                });
            }
        }
        let one = match kind.one_string() {
            Some(by) => self.constant_replacement(by, &s, pattern.captures.len())?,
            None if kind.only(STR | NUM) => format!("vm.expand(out, {s}, {by}, f)"),
            None => {
                self.text.depth = true;
                self.line("vm.depth = d;");
                self.string_function(&kind, &s, &pattern)
                    .unwrap_or_else(|| format!("vm.ask(out, {s}, {by}, f)"))
            }
        };
        let fails = self.fails_at(site);
        let given = self.temp();
        self.line(&format!(
            "let {given} = vm.replace_in::<{form}>({s}, {most}, |vm, out, f| {one}){fails};"
        ));
        Some(Values::List(vec![
            Val {
                code: format!("{given}.0"),
                repr: Repr::Value,
                ty: Ty::STR,
            },
            Val {
                code: format!("{given}.1"),
                repr: Repr::Int,
                ty: Ty::int(0.0, 4_294_967_295.0),
            },
        ]))
    }

    /// Appends a constant replacement: its text, and the captures it names. None when it names one there is not.
    fn constant_replacement(&self, by: &[u8], s: &str, captures: usize) -> Option<String> {
        let mut code = String::from("{\n");
        let price = luagee_core::fuel::string_gsub_replacement(by.len());
        if self.options.fuel && price > 0 {
            writeln!(code, "vm.burn({price})?;").ok();
        }
        let mut text = Vec::new();
        let flush = |code: &mut String, text: &mut Vec<u8>| {
            if !text.is_empty() {
                writeln!(code, "out.extend_from_slice({});", bytes(text)).ok();
                text.clear();
            }
        };
        for piece in luagee_core::string::ReplacementIter::new(by) {
            match piece {
                luagee_core::string::ReplacementPiece::Literal(lit) => text.extend_from_slice(lit),
                luagee_core::string::ReplacementPiece::Byte(byte) => text.push(byte),
                luagee_core::string::ReplacementPiece::Capture(k) => {
                    flush(&mut code, &mut text);
                    let k = usize::from(k);
                    let span = match k {
                        0 => "(f.start, f.end)".to_owned(),
                        1 if captures == 0 => "(f.start, f.end)".to_owned(),
                        _ if k <= captures => format!("f.captures[{}]", k - 1),
                        _ => return None,
                    };
                    writeln!(code, "vm.append_capture(out, {s}, {span})?;").ok();
                }
            }
        }
        flush(&mut code, &mut text);
        code.push_str("Ok(())\n}");
        Some(code)
    }

    /// Appends what one of the library's own string functions gives.
    fn string_function(&self, by: &Ty, s: &str, pattern: &Pattern) -> Option<String> {
        let (library, name) = lib::describe(Value::func(by.single()?.checked_sub(BUILTIN)?))?;
        let map = match (library, name) {
            ("string", "upper") => "u8::to_ascii_uppercase",
            ("string", "lower") => "u8::to_ascii_lowercase",
            _ => return None,
        };
        let span = match pattern.captures.first() {
            None => "(f.start, f.end)",
            Some(false) => "f.captures[0]",
            Some(true) => return None,
        };
        Some(format!("vm.append_mapped(out, {s}, {span}, {map})"))
    }

    /// `for ... in string.gmatch(s, "constant")`: the string, and the code of the loop's head and of its variables.
    pub(super) fn gmatch_loop(
        &mut self,
        values: &[Expr],
        count: usize,
    ) -> Option<(Val, String, Vec<Val>)> {
        let [call] = values else {
            return None;
        };
        let (s, pattern) = self.gmatch_of(call)?;
        let (form, pattern) = self.pattern(&pattern, false)?;
        if let Kind::Call(callee, _) = &call.kind {
            self.effect(callee);
        }
        let site = match &call.kind {
            Kind::Call(f, _) => self.site_of(call.line, &[f]),
            Kind::Method(_, name, _) => self.site(call.line, &[super::expr::method_name(name)]),
            _ => self.site(call.line, &[]),
        };
        let s = self.expr(s);
        let code = self.string_arg(&s, 0, &site);
        self.text.vm = true;
        let at = self.temp();
        self.line(&format!("let mut {at} = 0;"));
        let head = format!("while let Some(f) = vm.next_in::<{form}>({code}, &mut {at})");
        let mut vals = Vec::new();
        for i in 0..count {
            let (code, ty) = match pattern.captures.get(i) {
                None if i == 0 && pattern.captures.is_empty() => {
                    (format!("vm.slice({code}, f.start, f.end)?"), Ty::STR)
                }
                None => ("NIL".to_owned(), Ty::NIL),
                Some(true) => (
                    format!("Value::int(f.captures[{i}].0 as i64 + 1)"),
                    Ty::int(1.0, 4_294_967_295.0),
                ),
                Some(false) => (
                    format!("vm.slice({code}, f.captures[{i}].0, f.captures[{i}].1)?"),
                    Ty::STR,
                ),
            };
            vals.push(Val {
                code,
                repr: Repr::Value,
                ty,
            });
        }
        self.text.throws |= vals.iter().any(|val| val.code.ends_with('?'));
        let s = Val {
            code,
            repr: Repr::Value,
            ty: Ty::STR,
        };
        Some((s, head, vals))
    }

    /// The string and constant pattern of a call of `string.gmatch`.
    fn gmatch_of<'e>(&self, call: &'e Expr) -> Option<(&'e Expr, Name)> {
        let gmatch = BUILTIN + lib::function("string", "gmatch")?.at() as u32;
        let (callee, s, pattern) = match &call.kind {
            Kind::Call(f, args) if args.len() == 2 => {
                (self.flow.types[f.id].clone(), &args[0], &args[1])
            }
            Kind::Method(o, _, args)
                if args.len() == 1 && self.ty(o).only(STR) && !self.index_calls(&Ty::STR) =>
            {
                (self.flow.callees.get(&call.id)?.clone(), &**o, &args[0])
            }
            _ => return None,
        };
        let known = callee.only(FUNC)
            && callee.single() == Some(gmatch)
            && self.is_free(pattern)
            && self.ty(s).only(STR | NUM);
        let pattern = self.ty(pattern).one_string()?.clone();
        known.then_some((s, pattern))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(pattern: &[u8]) -> String {
        parse(pattern, true)
            .map(|parsed| parsed.print("M0", pattern))
            .unwrap_or_default()
    }

    #[test]
    fn a_repetition_the_next_item_ends_is_tried_once() {
        assert!(!code(b"k(%d+)=(%d+)").contains("m0_"));
        assert!(!code(b"\"([^\"]*)\"").contains("m0_"));
    }

    #[test]
    fn a_repetition_that_may_take_what_follows_gives_it_back() {
        assert!(code(b"^%s*(.*%S)").contains("i -= 1;"));
        assert!(code(b"a.-b").contains("m0_"));
    }

    #[test]
    fn a_malformed_pattern_is_left_to_the_library() {
        for pattern in [&b"("[..], b")", b"%", b"[a", b"%f", b"%1", b"(%1)", b"%bx"] {
            assert!(parse(pattern, true).is_none(), "{}", pattern.escape_ascii());
        }
    }

    #[test]
    fn a_set_keeps_its_first_bracket_and_reads_ranges() {
        let (set, rest) = parse_set(b"]a-c-]x").expect("a set");
        assert_eq!((set, rest), (Set::of(|b| b"]abc-".contains(&b)), &b"x"[..]));
    }
}
