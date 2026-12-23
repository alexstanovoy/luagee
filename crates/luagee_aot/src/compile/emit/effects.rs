//! What can be left out: expressions that only make a value, when nobody uses it.

use super::super::flow::GLOBALS;
use super::super::hir::{BinOp, Block, Expr, Field, FuncId, Kind, Stat, VarId};
use super::super::plan::Store;
use super::super::ty::{self, BUILTIN, FUNC, FUNCTION, NIL, NUM, Num, STR, TABLE, Ty};
use super::Emit;
use crate::rt::{Value, lib};

impl Emit<'_, '_> {
    /// Whether evaluating an expression only makes its value: it changes nothing, cannot fail, and ends.
    pub(super) fn is_pure(&self, e: &Expr) -> bool {
        let ty = |e: &Expr| &self.flow.types[e.id];
        let calls = self.plan.calls.contains_key(&e.id);
        match &e.kind {
            Kind::Nil | Kind::Bool(_) | Kind::Num(_) | Kind::Str(_) | Kind::Var(_) | Kind::Dots => {
                true
            }
            // One that is not there is looked for where the metatable of the globals leads.
            Kind::Global(_) => !calls && !self.index_circles(&[GLOBALS]),
            // One made once is stored where it was made, with the globals it sees.
            Kind::Func(f) => self.plan.funcs[*f].index.is_none() || !self.has_own_globals(*f),
            Kind::Index(o, k) => {
                !calls
                    && is_only(ty(o), TABLE | STR)
                    && !self.index_calls(ty(o))
                    && self.is_pure(o)
                    && self.is_pure(k)
            }
            Kind::Binary(op, a, b) => {
                let equality = matches!(op, BinOp::Eq | BinOp::Ne)
                    && !calls
                    && !(self.has_metas(ty(a)) && self.has_metas(ty(b)));
                let plain = |e| ty(e).only(NUM) || equality;
                plain(a) && plain(b) && self.is_pure(a) && self.is_pure(b)
            }
            Kind::Not(a) => self.is_pure(a),
            Kind::Neg(a) => ty(a).only(NUM) && self.is_pure(a),
            Kind::Len(a) => is_only(ty(a), TABLE | STR) && self.is_pure(a),
            Kind::And(a, b) | Kind::Or(a, b) => self.is_pure(a) && self.is_pure(b),
            Kind::Concat(parts) => parts
                .iter()
                .all(|p| self.is_pure(p) && ty(p).only(STR | NUM)),
            Kind::One(inner) => self.is_pure(inner),
            Kind::Table(fields) => self.are_pure(fields),
            Kind::Call(callee, args) => {
                let types: Vec<&Ty> = args.iter().map(ty).collect();
                // A list may be empty, an error to functions that take nil.
                let given = args.last().is_none_or(|e| !e.is_multi() || !ty(e).has(NIL));
                given
                    && self.is_pure(callee)
                    && args.iter().all(|a| self.is_pure(a))
                    && self.is_pure_call(ty(callee), &types)
            }
            Kind::Method(o, _, args) => {
                let callee = self.flow.callees.get(&e.id);
                let types: Vec<&Ty> = std::iter::once(ty(o)).chain(args.iter().map(ty)).collect();
                // A lookup through `__index` functions would be another call.
                let direct = !self.index_calls(ty(o))
                    && callee.is_some_and(|f| {
                        self.plan.constant(f).is_some() && self.is_pure_call(f, &types)
                    });
                direct
                    && is_only(ty(o), TABLE | STR)
                    && self.is_pure(o)
                    && args.iter().all(|a| self.is_pure(a))
            }
        }
    }

    /// Whether a known value can stand for the expression: it is pure, and makes no table, which others may know too.
    pub(super) fn is_free(&self, e: &Expr) -> bool {
        self.is_pure(e) && !self.makes_tables(e)
    }

    fn makes_tables(&self, e: &Expr) -> bool {
        let compiled =
            |ty: Option<&Ty>| ty.is_some_and(|ty| ty.functions().iter().any(|f| *f < BUILTIN));
        let mut makes = match &e.kind {
            Kind::Table(_) => true,
            Kind::Call(callee, _) => compiled(Some(&self.flow.types[callee.id])),
            Kind::Method(..) => compiled(self.flow.callees.get(&e.id)),
            _ => false,
        };
        e.children(&mut |child| makes |= self.makes_tables(child));
        makes
    }

    /// Whether fields of a constructor only make their values, too.
    pub(super) fn are_pure(&self, fields: &[Field]) -> bool {
        fields.iter().all(|field| match field {
            Field::Item(value) => self.is_pure(value),
            Field::Keyed(key, value) => {
                is_key(&self.flow.types[key.id]) && self.is_pure(key) && self.is_pure(value)
            }
        })
    }

    fn is_pure_call(&self, callee: &Ty, args: &[&Ty]) -> bool {
        let Some(function) = callee.single().filter(|_| callee.only(FUNC)) else {
            return false;
        };
        if function < BUILTIN {
            return self.pure.contains(&((function - FUNCTION) as FuncId));
        }
        let all = |tags| args.iter().all(|a| is_only(a, tags));
        let first = |tags| args.first().is_some_and(|a| is_only(a, tags));
        match lib::describe(Value::func(function - BUILTIN)) {
            Some(("math", name)) => {
                let two = matches!(name, "atan2" | "fmod" | "ldexp" | "pow");
                args.len() > usize::from(two) && all(NUM) && !name.starts_with("random")
            }
            Some(("bit", name)) => {
                let two = matches!(name, "arshift" | "lshift" | "rol" | "ror" | "rshift");
                args.len() > usize::from(two) && all(NUM)
            }
            Some(("string", "len" | "lower" | "upper" | "reverse")) => first(STR | NUM),
            Some(("string", name @ ("sub" | "byte"))) => {
                let few = name == "sub" || args.get(1..).is_some_and(is_short_slice);
                first(STR | NUM)
                    && args.len() > 1
                    && args[1..].iter().all(|a| is_only(a, NUM))
                    && few
            }
            Some(("_G", "tostring")) => first(NIL | ty::BOOL | NUM | STR),
            Some(("_G", "tonumber" | "type")) => args.len() == 1,
            Some(("_G", "rawequal")) => args.len() == 2,
            Some(("_G", "pairs" | "ipairs")) => first(TABLE),
            Some(("_G", "rawget")) => first(TABLE) && args.len() == 2,
            _ => false,
        }
    }

    /// Finds the functions whose calls only make a value.
    pub(super) fn find_pure(&mut self) {
        let mut changed = true;
        while changed {
            changed = false;
            for (f, func) in self.flow.hir.funcs.iter().enumerate() {
                let known = self.pure.contains(&f)
                    || self.plan.funcs[f].recursive
                    || !self.flow.infos[f].reached;
                if !known && self.is_pure_block(&func.body, &mut Vec::new()) {
                    self.pure.insert(f);
                    changed = true;
                }
            }
        }
    }

    /// `fresh` are the variables that hold a table made in the function itself: nobody else sees it change.
    fn is_pure_block(&self, block: &Block, fresh: &mut Vec<VarId>) -> bool {
        block.statements.iter().all(|statement| match statement {
            Stat::Local { vars, values } => {
                if let ([var], [value]) = (&vars[..], &values[..])
                    && self.is_fresh(value, fresh)
                    && self.flow.hir.vars[*var].writes == 0
                {
                    fresh.push(*var);
                    return self.is_pure(value) || matches!(value.kind, Kind::Call(..));
                }
                values.iter().all(|value| self.is_pure(value))
            }
            Stat::Assign {
                targets, values, ..
            } => {
                values.iter().all(|value| self.is_pure(value))
                    && targets.iter().all(|target| self.is_own(target, fresh))
            }
            Stat::Call(e) => self.is_pure(e) || self.is_fresh(e, fresh),
            Stat::Return(values, _) => values
                .iter()
                .all(|value| self.is_pure(value) || self.is_fresh(value, fresh)),
            Stat::Do(body) => self.is_pure_block(body, fresh),
            Stat::If { arms, otherwise } => {
                let mut all = arms.iter().map(|(condition, body)| {
                    self.is_pure(condition) && self.is_pure_block(body, fresh)
                });
                all.all(|pure| pure)
                    && otherwise
                        .as_ref()
                        .is_none_or(|body| self.is_pure_block(body, fresh))
            }
            Stat::NumericFor { range, body, .. } => {
                let pure = range
                    .iter()
                    .all(|e| self.flow.types[e.id].only(NUM) && self.is_pure(e));
                // Its rounds cost fuel, if that is counted, whoever needs them.
                pure && !self.options.fuel && self.ends(range) && self.is_pure_block(body, fresh)
            }
            _ => false,
        })
    }

    /// Whether a numeric loop is over at some time: it counts exact integers, to one that is exact, too. Others may
    /// stand still where a step is lost in rounding.
    fn ends(&self, range: &[Expr]) -> bool {
        let num = |e: &Expr| self.flow.types[e.id].num;
        let [start, limit, rest @ ..] = range else {
            return false;
        };
        let step = rest.first().map_or(Num::of(1.0), num);
        num(limit).is_exact() && Num::rounds(num(start), num(limit), step).hi.is_finite()
    }

    /// Whether an expression makes a table, or sets the metatable of one just made.
    fn is_fresh(&self, e: &Expr, fresh: &[VarId]) -> bool {
        match &e.kind {
            Kind::Table(_) => self.is_pure(e),
            Kind::Var(var) => fresh.contains(var),
            Kind::Call(callee, args) => {
                let function = self.flow.types[callee.id]
                    .single()
                    .filter(|f| *f >= BUILTIN);
                let named = function.and_then(|f| lib::describe(Value::func(f - BUILTIN)));
                named == Some(("_G", "setmetatable"))
                    && matches!(&args[..], [t, meta] if self.is_fresh(t, fresh) && self.is_pure(meta)
                        && is_only(&self.flow.types[meta.id], TABLE) && !self.is_protected(&self.flow.types[t.id]))
            }
            _ => false,
        }
    }

    /// Whether an assignment stays inside the function.
    fn is_own(&self, target: &Expr, fresh: &[VarId]) -> bool {
        match &target.kind {
            Kind::Var(var) => self.plan.vars[*var].store == Store::Local,
            Kind::Index(o, k) => {
                let key = &self.flow.types[k.id];
                let named = is_only(key, !(NIL | NUM)) || (key.only(NUM) && key.num.is_int());
                matches!(o.kind, Kind::Var(var) if fresh.contains(&var))
                    && named
                    && self.is_pure(k)
                    && !self.may_handle(&self.flow.types[o.id], b"__newindex")
            }
            _ => false,
        }
    }
}

/// Whether `string.byte` from one position to another surely gives no more values than a call may.
fn is_short_slice(positions: &[&Ty]) -> bool {
    let [from, to, ..] = positions else {
        return true;
    };
    let length = to.num + Num::of(1.0) + -from.num;
    from.num.lo >= 0.0 && to.num.lo >= 0.0 && length.hi < lib::base::MAX_RESULTS as f64
}

pub(super) fn is_only(ty: &Ty, tags: u16) -> bool {
    ty.only(tags) && !ty.is_bottom()
}

/// Whether a table can have every key of a type.
pub(super) fn is_key(ty: &Ty) -> bool {
    !ty.is_bottom() && !ty.has(NIL) && !(ty.has(NUM) && ty.num.nan)
}
