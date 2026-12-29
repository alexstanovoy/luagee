//! Library functions generated code calls without the stack, or does itself.
//!
//! Most are listed with the arguments they take: an argument of the right type is passed as it is, any other goes
//! through the check the library makes, which reads numbers from strings and words the error.

use super::super::flow::Many;
use super::super::hir::{Expr, Kind};
use super::super::plan::Repr;
use super::super::ty::{self, FUNC, FUNCTION, NIL, NUM, STR, TABLE, Ty};
use super::{Emit, Val, Values, Wanted};

/// The arguments of searches: a string, a position in it, and how many matches to replace.
pub(super) const TEXT: Arg = Str;
pub(super) const POSITION: Arg = WordOr("1");
pub(super) const COUNT: Arg = IntOr("i64::MAX");

/// An argument a function takes; the last ones may have the code of what stands for them when they are nil.
#[derive(Clone, Copy)]
pub(super) enum Arg {
    Str,
    Num,
    /// An integer: truncated, or as 32 bits.
    Int,
    Word,
    Table,
    Any,
    IntOr(&'static str),
    WordOr(&'static str),
    StrOr(&'static str),
    AnyOr(&'static str),
}

/// What a function gives.
#[derive(Clone, Copy, PartialEq)]
enum Gives {
    Int,
    Float,
    Bool,
    Value,
    /// A value, or none at all.
    Maybe,
    /// Two values.
    Pair,
    Nothing,
}

use Arg::{Any, AnyOr, Int, IntOr, Num, Str, StrOr, Table, Word, WordOr};
use Gives::{Bool, Float, Maybe, Nothing, Pair};

/// Functions by library and name: their arguments, and the code of the call. One that can fail ends in `!`, or in `?` if
/// only for want of memory, which has no place in the program.
const TYPED: &[(&str, &str, &[Arg], &str, Gives)] = &[
    (
        "string",
        "len",
        &[Str],
        "vm.str_len({0}) as i64",
        Gives::Int,
    ),
    ("string", "char", &[Int], "vm.str_char({0})!", Gives::Value),
    (
        "string",
        "byte",
        &[Str, WordOr("1")],
        "vm.str_byte({0}, {1})!",
        Maybe,
    ),
    (
        "string",
        "sub",
        &[Str, Word, WordOr("-1")],
        "vm.str_sub({0}, {1}, {2})?",
        Gives::Value,
    ),
    (
        "string",
        "rep",
        &[Str, Int, StrOr("EMPTY")],
        "vm.str_rep({0}, {1}, {2})!",
        Gives::Value,
    ),
    (
        "string",
        "upper",
        &[Str],
        "vm.str_map({0}, u8::to_ascii_uppercase)?",
        Gives::Value,
    ),
    (
        "string",
        "lower",
        &[Str],
        "vm.str_map({0}, u8::to_ascii_lowercase)?",
        Gives::Value,
    ),
    (
        "string",
        "reverse",
        &[Str],
        "vm.str_reverse({0})?",
        Gives::Value,
    ),
    (
        "string.buffer",
        "put",
        &[Any, Any],
        "vm.buffer_put({0}, {1})!",
        Gives::Value,
    ),
    (
        "table",
        "insert",
        &[Table, Any],
        "vm.append_to({0}, {1})?",
        Nothing,
    ),
    (
        "table",
        "insert",
        &[Table, Int, Any],
        "vm.insert_at({0}, {1}, {2})?",
        Nothing,
    ),
    (
        "table",
        "getn",
        &[Table],
        "vm.tables[{0}.at()].border()",
        Gives::Int,
    ),
    (
        "table",
        "remove",
        &[Table, IntOr("UNSET")],
        "vm.remove_at({0}, {1})!.unwrap_or(NIL)",
        Maybe,
    ),
    (
        "table",
        "concat",
        &[Table, StrOr("EMPTY"), IntOr("1"), IntOr("UNSET")],
        "vm.concat_all({0}, {1}, {2}, {3})!",
        Gives::Value,
    ),
    (
        "math",
        "log",
        &[Num],
        "num::by_mode::ln(vm.x.math, {0})",
        Float,
    ),
    (
        "math",
        "atan2",
        &[Num, Num],
        "num::by_mode::atan2(vm.x.math, {0}, {1})",
        Float,
    ),
    (
        "math",
        "pow",
        &[Num, Num],
        "num::by_mode::pow(vm.x.math, {0}, {1})",
        Float,
    ),
    (
        "math",
        "fmod",
        &[Num, Num],
        "num::number::math::fmod({0}, {1})",
        Float,
    ),
    ("math", "deg", &[Num], "num::number::math::deg({0})", Float),
    ("math", "rad", &[Num], "num::number::math::rad({0})", Float),
    ("math", "sqrt", &[Num], "{0}.sqrt()", Float),
    ("math", "abs", &[Num], "{0}.abs()", Float),
    ("math", "floor", &[Num], "{0}.floor()", Float),
    ("math", "ceil", &[Num], "{0}.ceil()", Float),
    ("math", "random", &[], "vm.random()", Float),
    (
        "_G",
        "type",
        &[Any],
        "lib::base::type_name({0})",
        Gives::Value,
    ),
    (
        "_G",
        "rawget",
        &[Table, Any],
        "vm.get({0}, {1})",
        Gives::Value,
    ),
    ("_G", "rawequal", &[Any, Any], "vm.raw_eq({0}, {1})", Bool),
    (
        "_G",
        "getmetatable",
        &[Any],
        "vm.getmetatable({0})",
        Gives::Value,
    ),
    (
        "_G",
        "next",
        &[Table, AnyOr("NIL")],
        "vm.next({0}, {1})!.unwrap_or((NIL, NIL))",
        Pair,
    ),
    (
        "_G",
        "tonumber",
        &[Any],
        "vm.coerce_num({0})!.map_or(NIL, Value::num)",
        Gives::Value,
    ),
];

/// `unpack` gives so many values one by one.
const UNPACKED: usize = 16;

/// The kernels the math mode chooses, by the name they share with the function.
const KERNELS: [&str; 11] = [
    "sin", "cos", "tan", "asin", "acos", "atan", "exp", "sinh", "cosh", "tanh", "log10",
];

impl Emit<'_, '_> {
    /// A typed form of a library call; None: it goes through the function's [`Entry`](crate::rt::Entry).
    pub(super) fn library_call(
        &mut self,
        library: &str,
        name: &str,
        args: &[Val],
        open: bool,
        site: &str,
        results: &Many,
    ) -> Option<Values> {
        let stores = matches!(name, "insert" | "rawset" | "setmetatable");
        if stores
            && args
                .first()
                .is_some_and(|t| self.flow.may_be_strange(&t.ty))
        {
            // It may be one of the program's own, where the value may not belong.
            return None;
        }
        let (done, body) = self.aside(|p| {
            let special = match library {
                "math" => p.math_call(name, args, site, results),
                "bit" => p.bit_call(name, args, site),
                "_G" => p.base_call(name, args, site, results),
                "string" if name == "format" => p.format_call(args, site, results),
                "string" if name == "sub" => p.char_call(args, open, site, results),
                "table" if name == "concat" && args.len() > 4 => return None,
                _ => None,
            };
            special.or_else(|| {
                let fits = |arity: &[Arg]| {
                    let least = arity
                        .iter()
                        .take_while(|a| !matches!(a, IntOr(_) | WordOr(_) | StrOr(_) | AnyOr(_)))
                        .count();
                    (least..=arity.len()).contains(&args.len())
                };
                let typed = TYPED
                    .iter()
                    .find(|(l, n, arity, ..)| *l == library && *n == name && fits(arity))?;
                p.typed_call(typed.2, typed.3, typed.4, args, open, site, results)
            })
        });
        if let Some(done) = done {
            if !crate::rt::lib::function(library, name).is_some_and(crate::rt::lib::is_resumable) {
                self.check_c_depth(site);
            }
            self.text.body.push_str(&body);
            return Some(done);
        }
        None
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "a row of the table, and the call it is for"
    )]
    fn typed_call(
        &mut self,
        arity: &[Arg],
        code: &str,
        gives: Gives,
        args: &[Val],
        open: bool,
        site: &str,
        results: &Many,
    ) -> Option<Values> {
        if (open && matches!(gives, Maybe | Pair)) || args.iter().any(|a| a.ty.is_bottom()) {
            // How many values there are shows.
            return None;
        }
        self.text.vm |= code.contains("vm");
        self.text.throws |= code.ends_with('?');
        let mut code = code.to_owned();
        for (i, arg) in arity.iter().enumerate() {
            let passed = self.argument(*arg, args.get(i), i, site);
            code = code.replace(&format!("{{{i}}}"), &passed);
        }
        if let Some(at) = code.find(")!") {
            let fails = self.fails_at(site);
            code.replace_range(at + 1..=at + 1, &fails);
        }
        let ty = results.get(0);
        Some(Values::List(match gives {
            Gives::Int => vec![self.bind(&code, Repr::Int, Ty::int(0.0, 4_294_967_295.0))],
            Bool => vec![self.bind(&code, Repr::Bool, Ty::BOOL)],
            Float => {
                let pure = !code.contains("vm");
                match pure {
                    true => vec![Val {
                        code,
                        repr: Repr::Float,
                        ty,
                    }],
                    false => vec![self.bind(&code, Repr::Float, ty)],
                }
            }
            Gives::Value | Maybe => vec![self.bind_value(&code, ty)],
            Pair => {
                let pair = self.temp();
                self.line(&format!("let {pair} = {code};"));
                let part = |i: usize| Val {
                    code: format!("{pair}.{i}"),
                    repr: Repr::Value,
                    ty: results.get(i),
                };
                vec![self.refine(part(0)), self.refine(part(1))]
            }
            Nothing => {
                self.line(&format!("{code};"));
                Vec::new()
            }
        }))
    }

    /// The code of argument `i` as a function takes it.
    pub(super) fn argument(&mut self, arg: Arg, val: Option<&Val>, i: usize, site: &str) -> String {
        let (arg, default) = match arg {
            IntOr(code) => (Int, code),
            WordOr(code) => (Word, code),
            StrOr(code) => (Str, code),
            AnyOr(code) => (Any, code),
            arg => (arg, "NIL"),
        };
        let Some(val) = val.filter(|v| !v.ty.only(NIL)) else {
            let wrong = val.is_some() && default == "NIL" && !matches!(arg, Any);
            return if wrong {
                self.checked(arg, "NIL", i, site)
            } else {
                default.to_owned()
            };
        };
        match arg {
            Any => self.value(val),
            Str if val.ty.only(STR) => self.value(val),
            Table if val.ty.only(TABLE) => self.value(val),
            Num if val.ty.only(NUM) => self.to(val, Repr::Float),
            Int | Word if val.is_int() && (matches!(arg, Int) || is_word(&val.ty)) => {
                self.to(val, Repr::Int)
            }
            Word if val.is_int() => format!("num::int32({})", self.to(val, Repr::Int)),
            Int if val.ty.only(NUM) => format!("num::truncate({})", self.to(val, Repr::Float)),
            Word if val.ty.only(NUM) => format!(
                "(num::to_int32_indefinite({}) as i64)",
                self.to(val, Repr::Float)
            ),
            _ => {
                let code = self.value(val);
                if default == "NIL" || !val.ty.has(NIL) {
                    return self.checked(arg, &code, i, site);
                }
                let (checked, printed) = self.aside(|p| p.checked(arg, &code, i, site));
                let name = self.temp();
                self.line(&format!(
                    "let {name} = if {code} == NIL {{ {default} }} else {{\n{printed}{checked}\n}};"
                ));
                name
            }
        }
    }

    /// An argument that goes through the library's own check.
    fn checked(&mut self, arg: Arg, code: &str, i: usize, site: &str) -> String {
        let check = match arg {
            Str => "str_arg",
            Table => "table_arg",
            Num => "num_arg",
            Int => "int_arg",
            _ => "word_arg",
        };
        self.text.vm = true;
        let fails = self.fails_at(site);
        let name = self.temp();
        self.line(&format!("let {name} = vm.{check}({code}, {i}){fails};"));
        name
    }

    fn one(&self, code: String, repr: Repr, ty: Ty) -> Option<Values> {
        Some(Values::List(vec![Val { code, repr, ty }]))
    }

    /// `s:sub(i, i)`: one character.
    fn char_call(
        &mut self,
        args: &[Val],
        open: bool,
        site: &str,
        results: &Many,
    ) -> Option<Values> {
        let one = matches!(args, [_, first, last] if first.code == last.code && first.ty.only(NUM));
        let (arity, code) = ([Str, Word], "vm.str_char_at({0}, {1})");
        one.then(|| self.typed_call(&arity, code, Gives::Value, &args[..2], open, site, results))?
    }

    /// `unpack(t)` where the number of values that are used is known.
    pub(super) fn unpack_call(
        &mut self,
        args: &[Val],
        used: usize,
        site: &str,
        results: &Many,
    ) -> Option<Values> {
        let [t] = args else {
            return None;
        };
        if !t.ty.only(TABLE) || t.ty.is_bottom() || !(1..=UNPACKED).contains(&used) {
            return None;
        }
        self.text.vm = true;
        self.check_c_depth(site);
        let (t, fails, name) = (self.value(t), self.fails_at(site), self.temp());
        self.line(&format!(
            "let {name}: [Value; {used}] = vm.unpacked({t}){fails};"
        ));
        let val = |i| {
            self.refine(Val {
                code: format!("{name}[{i}]"),
                repr: Repr::Value,
                ty: results.get(i),
            })
        };
        Some(Values::List((0..used).map(val).collect()))
    }

    /// `string.format` with a constant template that only asks for strings and integers as they are: a concatenation.
    fn format_call(&mut self, args: &[Val], site: &str, results: &Many) -> Option<Values> {
        let template = args.first()?.ty.one_string()?.clone();
        if self.options.fuel {
            return None;
        }
        let (mut parts, mut given) = (Vec::new(), args[1..].iter());
        let mut rest = &template[..];
        while let Some(at) = rest.iter().position(|&c| c == b'%') {
            let (literal, item) = rest.split_at(at);
            let val = given.next()?;
            // What `%d` and `..` make of an integer differs from here on.
            let digits = val.is_int() && val.ty.num.lo > -1e14 && val.ty.num.hi < 1e14;
            let fits = match item.get(1)? {
                b's' => val.ty.only(STR | NUM),
                b'd' => digits,
                _ => false,
            };
            if !fits || val.ty.is_bottom() {
                return None;
            }
            parts.extend((!literal.is_empty()).then(|| self.key(literal)));
            parts.push(self.value(val));
            rest = &item[2..];
        }
        parts.extend((!rest.is_empty() || parts.is_empty()).then(|| self.key(rest)));
        self.text.vm = true;
        let code = format!("vm.compose(&[{}]){}", parts.join(", "), self.fails_at(site));
        Some(Values::List(vec![self.bind_value(&code, results.get(0))]))
    }

    /// `table.sort` by a function in sight: the sorting is compiled around it.
    pub(super) fn sort_call(&mut self, args: &[Val], id: usize, site: &str) -> Option<Values> {
        let [t, less] = args else {
            return None;
        };
        let f = less
            .ty
            .single()
            .filter(|f| less.ty.only(FUNC) && (FUNCTION..ty::BUILTIN).contains(f))?;
        let f = (f - FUNCTION) as usize;
        if self.plan.funcs[f].exits || self.flow.may_be_strange(&t.ty) {
            return None;
        }
        if !t.ty.only(TABLE) || self.records(id) || self.flow.hir.funcs[f].vararg {
            return None;
        }
        self.by_value.insert(f);
        let (t, less) = (self.value(t), self.value(less));
        self.clear_tail(None);
        let fails = self.fails_at(site);
        self.text.depth = true;
        self.line(&format!(
            "vm.set_depth(d);\nvm.sort_by({t}, {less}, q{f}){fails};"
        ));
        Some(Values::List(Vec::new()))
    }

    fn math_call(
        &mut self,
        name: &str,
        args: &[Val],
        site: &str,
        results: &Many,
    ) -> Option<Values> {
        let ty = results.get(0);
        let int = args.first().is_some_and(Val::is_int);
        match (name, args.len()) {
            ("floor" | "ceil", 1) if int => Some(Values::List(vec![args[0].clone()])),
            ("abs", 1) if int && Repr::of(&ty) == Repr::Int => self.one(
                format!("{}.abs()", self.to(&args[0], Repr::Int)),
                Repr::Int,
                ty,
            ),
            (_, 1) if KERNELS.contains(&name) && args[0].ty.only(NUM) => {
                let x = self.to(&args[0], Repr::Float);
                self.text.vm = true;
                let code = format!("num::by_mode::{name}(vm.x.math, {x})");
                Some(Values::List(vec![self.bind(&code, Repr::Float, ty)]))
            }
            ("fmod", 2) if self.options.fuel => self.typed_call(
                &[Num, Num],
                "vm.math_fmod({0}, {1})!",
                Float,
                args,
                false,
                site,
                results,
            ),
            ("max" | "min", 1..) if args.iter().all(|a| a.ty.only(NUM)) => {
                if self.options.fuel {
                    let extra = luagee_core::fuel::arg_loop(args.len());
                    if extra > 0 {
                        self.burn(extra as u32);
                    }
                }
                let ints = args.iter().all(Val::is_int);
                let form = if ints { Repr::Int } else { Repr::Float };
                let mut code = self.to(&args[0], form);
                for arg in &args[1..] {
                    let next = self.to(arg, form);
                    code = if ints {
                        format!("{code}.{name}({next})")
                    } else {
                        format!("num::{name}({code}, {next})")
                    };
                }
                self.one(code, form, ty)
            }
            ("random", 1 | 2) if args.iter().all(Val::is_int) => {
                let last = &args[args.len() - 1];
                let (low, most) = match args.len() {
                    1 => ("1.0".to_owned(), 1.0),
                    _ => (self.to(&args[0], Repr::Float), args[0].ty.num.hi),
                };
                if most > last.ty.num.lo {
                    return None;
                }
                self.text.vm = true;
                let high = self.to(last, Repr::Float);
                Some(Values::List(vec![self.bind(
                    &format!("vm.random_in({low}, {high})"),
                    Repr::Float,
                    ty,
                )]))
            }
            _ => None,
        }
    }

    fn bit_call(&mut self, name: &str, args: &[Val], site: &str) -> Option<Values> {
        if args.is_empty() || name == "tohex" || args.iter().any(|a| a.ty.is_bottom()) {
            return None;
        }
        let used = match name {
            "band" | "bor" | "bxor" => {
                if self.options.fuel {
                    let extra = luagee_core::fuel::arg_loop(args.len());
                    if extra > 0 {
                        self.burn(extra as u32);
                    }
                }
                args.len()
            }
            "tobit" | "bnot" | "bswap" => 1,
            _ => 2,
        };
        let mut bits = Vec::new();
        for (i, arg) in args.iter().enumerate().take(used) {
            bits.push(match arg.is_int() && arg.ty.num.is_exact() {
                true => format!("({} as i32)", self.to(arg, Repr::Int)),
                false => format!("num::bits({})", self.argument(Num, Some(arg), i, site)),
            });
        }
        let shift = || bits.get(1).map(|n| format!("({n} as u32 & 31)"));
        let x = &bits[0];
        let code = match name {
            "tobit" => x.clone(),
            "bnot" => format!("(!{x})"),
            "band" => format!("({})", bits.join(" & ")),
            "bor" => format!("({})", bits.join(" | ")),
            "bxor" => format!("({})", bits.join(" ^ ")),
            "lshift" => format!("(({x} as u32) << {}) as i32", shift()?),
            "rshift" => format!("(({x} as u32) >> {}) as i32", shift()?),
            "arshift" => format!("({x} >> {})", shift()?),
            "rol" => format!("{x}.rotate_left({})", shift()?),
            "ror" => format!("{x}.rotate_right({})", shift()?),
            "bswap" => format!("{x}.swap_bytes()"),
            _ => return None,
        };
        self.one(
            format!("(({code}) as i64)"),
            Repr::Int,
            Ty::int(-2_147_483_648.0, 2_147_483_647.0),
        )
    }

    fn base_call(
        &mut self,
        name: &str,
        args: &[Val],
        site: &str,
        results: &Many,
    ) -> Option<Values> {
        let first = args.first()?;
        let val = match (name, args.len()) {
            ("tostring", 1) if first.ty.only(STR) => first.clone(),
            ("tostring", 1) if first.ty.only(NUM) => {
                self.text.vm = true;
                let n = self.to(first, Repr::Float);
                if self.options.fuel {
                    let fails = self.fails_at(site);
                    self.bind(&format!("vm.num_to_str({n}){fails}"), Repr::Value, Ty::STR)
                } else {
                    self.bind(&format!("vm.num_str({n})"), Repr::Value, Ty::STR)
                }
            }
            ("rawequal", 2) if self.options.fuel => {
                self.text.vm = true;
                let (a, b, fails) = (self.value(first), self.value(&args[1]), self.fails_at(site));
                self.bind(&format!("vm.eq_raw({a}, {b}){fails}"), Repr::Bool, Ty::BOOL)
            }
            ("tostring", 1) if first.ty.only(NIL | ty::BOOL) => {
                self.text.vm = true;
                let code = self.value(first);
                self.bind(&format!("vm.tostring_raw({code})"), Repr::Value, Ty::STR)
            }
            ("tonumber", 1) if first.ty.only(NUM) => first.clone(),
            ("rawget", 2) if first.ty.only(TABLE) && !args[1].ty.is_bottom() => {
                self.text.vm = true;
                let code = self.get_own(first, &args[1]);
                self.bind_value(&code, results.get(0))
            }
            ("rawset", 3) => {
                self.text.vm = true;
                let t = self.argument(Table, Some(first), 0, site);
                let (k, v) = (self.value(&args[1]), self.value(&args[2]));
                let fails = self.fails_at(site);
                self.line(&format!("vm.set({t}, {k}, {v}){fails};"));
                self.table_val(t, first)
            }
            ("setmetatable", 2) if args[1].ty.only(TABLE | NIL) => {
                self.text.vm = true;
                let t = self.argument(Table, Some(first), 0, site);
                let m = self.value(&args[1]);
                if self.is_protected(&first.ty) {
                    let fails = self.fails_at(site);
                    self.line(&format!("vm.setmetatable({t}, {m}){fails};"));
                } else {
                    self.line(&format!("vm.set_meta({t}, {m});"));
                }
                self.table_val(t, first)
            }
            ("assert", 1..) => {
                let test = self.truth(first);
                if test != "true" {
                    self.text.vm = true;
                    let codes: Vec<String> = args.iter().map(|a| self.value(a)).collect();
                    self.text.throws = true;
                    let site = if self.in_tail { "Site::NONE" } else { site };
                    self.line(&format!(
                        "if !{test} {{ return Err(vm.assertion(&[{}], {site})); }}",
                        codes.join(", ")
                    ));
                }
                let mut vals = args.to_vec();
                vals[0] = self.refine(Val {
                    ty: first.ty.when(true),
                    ..first.clone()
                });
                return Some(Values::List(vals));
            }
            ("error", 1 | 2) => {
                let level = match args.get(1) {
                    None => 1,
                    Some(level) => level.ty.num.constant().filter(|_| level.ty.only(NUM))? as i64,
                };
                self.text.vm = true;
                let code = self.value(first);
                self.text.throws = true;
                let level_up = if self.in_tail {
                    "e".to_owned()
                } else {
                    format!("vm.at(e, {site})")
                };
                self.text.pending |= level > 1 || self.in_tail;
                if self.options.fuel {
                    self.burn(luagee_core::fuel::ERROR_COST as u32);
                }
                self.line(&format!(
                    "let e = vm.error_value({code}, {level});\nreturn Err({level_up});"
                ));
                return Some(Values::List(Vec::new()));
            }
            ("ipairs" | "pairs", 1) if first.ty.has(TABLE) => {
                let t = self.argument(Table, Some(first), 0, site);
                let step = results.get(0);
                let step = self.constant(self.plan.constant(&step)?, &step);
                let last = results.get(2);
                let last = self.constant(self.plan.constant(&last)?, &last);
                return Some(Values::List(vec![step, self.table_val(t, first), last]));
            }
            ("select", 2..) if first.is_int() => {
                let n = first.ty.num.constant()?;
                if !(1.0..=ty::LISTED).contains(&n) {
                    return None;
                }
                let kept = args.len().saturating_sub(n as usize);
                if self.options.fuel {
                    let cost = luagee_core::fuel::select_results(kept);
                    if cost > 0 {
                        self.burn(cost as u32);
                    }
                }
                return Some(Values::List(
                    args.iter().skip(n as usize).cloned().collect(),
                ));
            }
            _ => return None,
        };
        Some(Values::List(vec![val]))
    }

    /// A value checked to be a table.
    fn table_val(&self, code: String, from: &Val) -> Val {
        Val {
            code,
            repr: Repr::Value,
            ty: from.ty.keep(TABLE),
        }
    }

    /// `select(n, ...)`: a part of the function's own varargs, where they are.
    pub(super) fn select_call(
        &mut self,
        callee: &Expr,
        args: &[Expr],
        wanted: Wanted,
        id: usize,
        site: &str,
        results: &Many,
    ) -> Option<Values> {
        let [
            which,
            Expr {
                kind: Kind::Dots, ..
            },
        ] = args
        else {
            return None;
        };
        let ty = self.ty(which).clone();
        let counts = ty.one_string().is_some_and(|s| s.first() == Some(&b'#'));
        if !counts && !ty.only(NUM) {
            return None;
        }
        let recorded = self.records(id);
        let select_fn = crate::rt::lib::function("_G", "select").unwrap_or(crate::rt::NIL);
        self.text.vm = true;
        self.effect(callee);
        if counts {
            self.effect(which);
            let trace = recorded && self.options.fuel && self.can_nest_c_depth;
            if trace {
                self.line(&format!(
                    "vm.trace_call(Value({:#x}), {site});",
                    select_fn.0
                ));
            }
            self.check_c_depth(site);
            if self.options.fuel {
                let fails = self.fails();
                self.line(&format!("vm.pay_copy_values(va.n){fails};"));
            }
            if trace {
                self.line("vm.trace_return();");
            }
            return self.one(
                "(va.n as i64)".to_owned(),
                Repr::Int,
                Ty::int(0.0, ty::LISTED),
            );
        }
        let n = self.expr(which);
        if recorded {
            self.line(&format!(
                "vm.trace_call(Value({:#x}), {site});",
                select_fn.0
            ));
        }
        self.check_c_depth(site);
        let n = self.argument(Word, Some(&n), 0, site);
        if self.options.fuel {
            let fails = self.fails();
            self.line(&format!("vm.pay_copy_values(va.n){fails};"));
        }
        if !self.options.fuel && wanted.most == 1 && ty.num.lo >= 1.0 && ty.num.hi <= ty::LISTED {
            let picked = self.bind_value(
                &format!("vm.arg(va, ({n} - 1) as usize)"),
                results.get(0).or(&Ty::NIL),
            );
            if recorded {
                self.line("vm.trace_return();");
            }
            return Some(Values::List(vec![picked]));
        }
        let (rest, fails) = (self.temp(), self.fails_at(site));
        self.line(&format!("let {rest} = vm.select(va, {n}){fails};"));
        if recorded {
            self.line("vm.trace_return();");
        }
        Some(Values::Varargs {
            base: format!("{rest}.base"),
            n: format!("{rest}.n"),
        })
    }

    /// Whether some metatable a table may have now forbids changing it.
    pub(super) fn is_protected(&self, t: &Ty) -> bool {
        self.flow.classes_of(t).iter().any(|c| {
            let metas = self.place(self.flow.classes[*c].meta);
            self.flow.classes_of(metas).iter().any(|m| {
                let field = self.find_field(*m, b"__metatable");
                self.flow.classes[*m].dynamic
                    || field.is_some_and(|loc| !self.place(loc).is_bottom())
            })
        })
    }
}

/// Whether an integer is one of 32 bits.
fn is_word(ty: &Ty) -> bool {
    ty.num.lo >= f64::from(i32::MIN) && ty.num.hi <= f64::from(i32::MAX)
}
