//! What can be left out: expressions that only make a value, when nobody uses it.

use super::super::hir::{BinOp, Block, Expr, Field, FuncId, Kind, Stat, VarId};
use super::super::plan::Store;
use super::super::ty::{self, BUILTIN, FUNC, FUNCTION, NIL, NUM, Num, STR, TABLE, Ty};
use super::{Emit, may_be_long_str_eq};
use crate::rt::{Value, lib};

/// Which texts an expression may make that is to do nothing else.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Texts {
    /// Those the compiler has made itself: they are as long as they are.
    Known,
    Any,
}

impl Emit<'_, '_> {
    /// Whether evaluating an expression only makes its value: it changes nothing, cannot fail, and ends.
    pub(super) fn is_pure(&self, e: &Expr) -> bool {
        self.only_makes(e, Texts::Known)
    }

    /// The same but for texts that may get too long, or longer than there is memory for: that is an error, but changes
    /// nothing either.
    pub(super) fn is_quiet(&self, e: &Expr) -> bool {
        self.only_makes(e, Texts::Any)
    }

    fn only_makes(&self, e: &Expr, texts: Texts) -> bool {
        let ty = |e: &Expr| &self.flow.types[e.id];
        let calls = self.plan.calls.contains_key(&e.id);
        let fits = texts == Texts::Any || ty(e).one_string().is_some();
        match &e.kind {
            Kind::Nil | Kind::Bool(_) | Kind::Num(_) | Kind::Str(_) | Kind::Var(_) | Kind::Dots => {
                true
            }
            // One that is not there is looked for where the metatable of the globals leads, and
            // potentially-nil global reads can notify an installed missing-read observer.
            Kind::Global(_) => {
                !calls
                    && !ty(e).has(NIL)
                    && !ty(e).is_bottom()
                    && !self.index_calls(self.environment())
                    && (!self.options.fuel || !self.has_metas(self.environment()))
            }
            // One made once is stored where it was made, with the globals it sees.
            Kind::Func(f) => {
                (self.plan.funcs[*f].index.is_none() || !self.has_own_globals(*f))
                    && (!self.options.fuel
                        || luagee_core::fuel::closure_captures(
                            self.flow.hir.funcs[*f].captures.len(),
                        ) == 0)
            }
            Kind::Index(o, k) => {
                !calls
                    && (!ty(k).has(STR) || (!ty(e).has(NIL) && !ty(e).is_bottom()))
                    && is_only(
                        ty(o),
                        if self.options.fuel {
                            TABLE
                        } else {
                            TABLE | STR
                        },
                    )
                    && (!self.options.fuel || !self.has_metas(ty(o)))
                    && !self.index_calls(ty(o))
                    && self.only_makes(o, texts)
                    && self.only_makes(k, texts)
            }
            Kind::Binary(op, a, b) => {
                let long_str_eq = self.options.fuel && may_be_long_str_eq(ty(a), ty(b));
                let equality = matches!(op, BinOp::Eq | BinOp::Ne)
                    && !calls
                    && !long_str_eq
                    && !(self.has_metas(ty(a)) && self.has_metas(ty(b)));
                let plain = |e| ty(e).only(NUM) || equality;
                plain(a) && plain(b) && self.only_makes(a, texts) && self.only_makes(b, texts)
            }
            Kind::Not(a) => self.only_makes(a, texts),
            Kind::Neg(a) => ty(a).only(NUM) && self.only_makes(a, texts),
            Kind::Len(a) => is_only(ty(a), TABLE | STR) && self.only_makes(a, texts),
            Kind::And(a, b, rhs_fuel) | Kind::Or(a, b, rhs_fuel) => {
                (!self.options.fuel || *rhs_fuel == 0)
                    && self.only_makes(a, texts)
                    && self.only_makes(b, texts)
            }
            Kind::Concat(parts) => {
                let mut parts = parts.iter();
                !self.options.fuel
                    && fits
                    && parts.all(|p| self.only_makes(p, texts) && ty(p).only(STR | NUM))
            }
            Kind::One(inner) => self.only_makes(inner, texts),
            Kind::Table(fields) => {
                (!self.options.fuel
                    || !matches!(fields.last(), Some(Field::Item(v)) if v.is_multi()))
                    && self.only_make(fields, texts)
            }
            Kind::Call(callee, args) => {
                let types: Vec<&Ty> = args.iter().map(ty).collect();
                let may_miss = ty(e).has(NIL) || ty(e).is_bottom();
                // A list may be empty, an error to functions that take nil.
                let given = args.last().is_none_or(|e| !e.is_multi() || !ty(e).has(NIL));
                given
                    && self.only_makes(callee, texts)
                    && args.iter().all(|a| self.only_makes(a, texts))
                    && self.is_pure_call(ty(callee), &types, texts, fits, may_miss)
            }
            Kind::Method(o, _, args) => {
                let callee = self.flow.callees.get(&e.id);
                let types: Vec<&Ty> = std::iter::once(ty(o)).chain(args.iter().map(ty)).collect();
                let may_miss = ty(e).has(NIL) || ty(e).is_bottom();
                // A lookup through `__index` functions would be another call.
                let direct = !self.index_calls(ty(o))
                    && callee.is_some_and(|f| {
                        self.plan.constant(f).is_some()
                            && self.is_pure_call(f, &types, texts, fits, may_miss)
                    });
                direct
                    && is_only(
                        ty(o),
                        if self.options.fuel {
                            TABLE
                        } else {
                            TABLE | STR
                        },
                    )
                    && (!self.options.fuel || !self.has_metas(ty(o)))
                    && self.only_makes(o, texts)
                    && args.iter().all(|a| self.only_makes(a, texts))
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
        self.only_make(fields, Texts::Known)
    }

    fn only_make(&self, fields: &[Field], texts: Texts) -> bool {
        fields.iter().all(|field| match field {
            Field::Item(value) => self.only_makes(value, texts),
            Field::Keyed(key, value) => {
                is_key(&self.flow.types[key.id])
                    && (!self.options.fuel
                        || !super::access::may_be_mode(&self.flow.types[key.id])
                        || !super::access::may_pay_weak_mode(&self.flow.types[value.id]))
                    && self.only_makes(key, texts)
                    && self.only_makes(value, texts)
            }
        })
    }

    /// `fits` says that a text it gives has a length nobody has to ask for.
    fn is_pure_call(
        &self,
        callee: &Ty,
        args: &[&Ty],
        texts: Texts,
        fits: bool,
        may_miss: bool,
    ) -> bool {
        let Some(function) = callee.single().filter(|_| callee.only(FUNC)) else {
            return false;
        };
        if function < BUILTIN {
            return self.pure[texts as usize].contains(&((function - FUNCTION) as FuncId));
        }
        if self.options.fuel
            && self.can_nest_c_depth
            && !lib::is_resumable(Value::func(function - BUILTIN))
        {
            return false;
        }
        let all = |tags| args.iter().all(|a| is_only(a, tags));
        let first = |tags| args.first().is_some_and(|a| is_only(a, tags));
        match lib::describe(Value::func(function - BUILTIN)) {
            Some(("math", name)) => {
                let two = matches!(name, "atan2" | "fmod" | "ldexp" | "pow");
                let dynamic_fuel = self.options.fuel
                    && (name == "fmod"
                        || (matches!(name, "min" | "max")
                            && luagee_core::fuel::arg_loop(args.len()) > 0));
                !dynamic_fuel
                    && args.len() > usize::from(two)
                    && all(NUM)
                    && !name.starts_with("random")
            }
            Some(("bit", "tohex")) => !self.options.fuel && fits && !args.is_empty() && all(NUM),
            Some(("bit", name)) => {
                let two = matches!(name, "arshift" | "lshift" | "rol" | "ror" | "rshift");
                let dynamic_fuel = self.options.fuel
                    && matches!(name, "band" | "bor" | "bxor")
                    && luagee_core::fuel::arg_loop(args.len()) > 0;
                !dynamic_fuel && args.len() > usize::from(two) && all(NUM)
            }
            Some(("string", "len")) => first(if self.options.fuel { STR } else { STR | NUM }),
            Some(("string", "lower" | "upper" | "reverse")) => {
                !self.options.fuel && fits && first(STR | NUM)
            }
            Some(("string", name @ ("sub" | "byte"))) => {
                let few = match name {
                    "sub" => fits,
                    _ => args.get(1..).is_some_and(is_short_slice),
                };
                !self.options.fuel
                    && first(STR | NUM)
                    && args.len() > 1
                    && args[1..].iter().all(|a| is_only(a, NUM))
                    && few
            }
            Some(("_G", "tostring")) => first(if self.options.fuel {
                NIL | ty::BOOL | STR
            } else {
                NIL | ty::BOOL | NUM | STR
            }),
            Some(("_G", "tonumber")) => args.len() == 1 && (!self.options.fuel || first(NUM)),
            Some(("_G", "type")) => args.len() == 1,
            Some(("_G", "rawequal")) => {
                args.len() == 2 && (!self.options.fuel || !may_be_long_str_eq(args[0], args[1]))
            }
            Some(("_G", "pairs" | "ipairs")) => first(TABLE),
            Some(("_G", "rawget")) => {
                first(TABLE) && args.len() == 2 && (!args[1].has(STR) || !may_miss)
            }
            _ => false,
        }
    }

    /// Finds the functions whose calls only make a value.
    pub(super) fn find_pure(&mut self) {
        self.find_pure_with(Texts::Known);
        self.find_pure_with(Texts::Any);
    }

    /// Finds compiled functions that can never change the host missing-read observer (no host
    /// callbacks, no strangers, no allocations/GC collections, no yields, no metamethod calls).
    /// Reads `self.flow.locs` directly so it records no extra `Looks` entries.
    pub(super) fn find_observer_safe(&mut self) {
        let mut changed = true;
        while changed {
            changed = false;
            for (f, func) in self.flow.hir.funcs.iter().enumerate() {
                if self.observer_safe.contains(&f)
                    || !self.flow.infos[f].reached
                    || self.plan.funcs[f].yields
                    || self.plan.funcs[f].collects
                    || self.plan.funcs[f].exits
                {
                    continue;
                }
                let env = &self.flow.locs[self.flow.infos[f].env].ty;
                if self.is_observer_safe_block(&func.body, env) {
                    self.observer_safe.insert(f);
                    changed = true;
                }
            }
        }
    }

    fn has_no_metas_raw(&self, ty: &Ty) -> bool {
        self.flow.classes_of(ty).iter().all(|c| {
            self.flow.locs[self.flow.classes[*c].meta]
                .ty
                .without(NIL)
                .is_bottom()
        })
    }

    fn index_has_no_calls_raw(&self, ty: &Ty) -> bool {
        if !ty.only(TABLE) {
            return false;
        }
        let mut met = self.flow.classes_of(ty);
        let mut at = 0;
        while at < met.len() {
            let class = &self.flow.classes[met[at]];
            let metas = self.flow.locs[class.meta].ty.without(NIL);
            for m in self.flow.classes_of(&metas) {
                let mut handler = Ty::BOTTOM;
                if let Some(loc) = self.flow.find_field(m, b"__index") {
                    handler.join(&self.flow.locs[loc].ty);
                }
                if self.flow.classes[m].dynamic {
                    handler.join(&self.flow.locs[self.flow.classes[m].named].ty);
                }
                if handler.has(!(TABLE | NIL)) {
                    return false;
                }
                for next in self.flow.classes_of(&handler) {
                    if !met.contains(&next) {
                        met.push(next);
                    }
                }
            }
            at += 1;
        }
        true
    }

    fn is_observer_safe_block(&self, block: &Block, env: &Ty) -> bool {
        block.statements.iter().all(|stat| match stat {
            Stat::Call(e) => self.is_observer_safe_expr(e, env),
            Stat::Local { values, .. } | Stat::Return(values, _) => {
                values.iter().all(|e| self.is_observer_safe_expr(e, env))
            }
            Stat::Assign {
                targets, values, ..
            } => {
                values.iter().all(|e| self.is_observer_safe_expr(e, env))
                    && targets.iter().all(|target| match &target.kind {
                        Kind::Var(_) => true,
                        Kind::Global(_) => env.only(TABLE) && self.has_no_metas_raw(env),
                        Kind::Index(o, k) => {
                            let o_ty = &self.flow.types[o.id];
                            o_ty.only(TABLE)
                                && self.has_no_metas_raw(o_ty)
                                && self.is_observer_safe_expr(o, env)
                                && self.is_observer_safe_expr(k, env)
                        }
                        _ => false,
                    })
            }
            Stat::Do(body) => self.is_observer_safe_block(body, env),
            Stat::While {
                condition, body, ..
            }
            | Stat::Repeat {
                body, condition, ..
            } => {
                self.is_observer_safe_expr(condition, env) && self.is_observer_safe_block(body, env)
            }
            Stat::If { arms, otherwise } => {
                arms.iter().all(|(cond, body, _)| {
                    self.is_observer_safe_expr(cond, env) && self.is_observer_safe_block(body, env)
                }) && otherwise
                    .as_ref()
                    .is_none_or(|body| self.is_observer_safe_block(body, env))
            }
            Stat::NumericFor { range, body, .. } => {
                range.iter().all(|e| self.is_observer_safe_expr(e, env))
                    && self.is_observer_safe_block(body, env)
            }
            Stat::GenericFor { .. } => false,
            Stat::Break | Stat::Goto(_) | Stat::Label { .. } | Stat::Burn(_) => true,
        })
    }

    fn is_observer_safe_callee(&self, callee: &Ty) -> bool {
        let Some(function) = callee.single().filter(|_| callee.only(FUNC)) else {
            return false;
        };
        if function < BUILTIN {
            return self
                .observer_safe
                .contains(&((function - FUNCTION) as FuncId));
        }
        matches!(
            lib::describe(Value::func(function - BUILTIN)),
            Some(
                ("math", _)
                    | ("bit", _)
                    | ("_G", "type" | "rawequal" | "rawget" | "tonumber")
                    | ("string", "len" | "byte")
            )
        )
    }

    fn is_observer_safe_expr(&self, e: &Expr, env: &Ty) -> bool {
        let ty = |e: &Expr| &self.flow.types[e.id];
        match &e.kind {
            Kind::Nil | Kind::Bool(_) | Kind::Num(_) | Kind::Str(_) | Kind::Var(_) | Kind::Dots => {
                true
            }
            Kind::Global(_) => self.index_has_no_calls_raw(env),
            Kind::Index(o, k) => {
                self.index_has_no_calls_raw(ty(o))
                    && self.is_observer_safe_expr(o, env)
                    && self.is_observer_safe_expr(k, env)
            }
            Kind::Binary(op, a, b) => {
                let no_meta = match op {
                    BinOp::Eq | BinOp::Ne => {
                        self.has_no_metas_raw(ty(a)) || self.has_no_metas_raw(ty(b))
                    }
                    _ => ty(a).only(NUM) && ty(b).only(NUM),
                };
                !self.plan.calls.contains_key(&e.id)
                    && no_meta
                    && self.is_observer_safe_expr(a, env)
                    && self.is_observer_safe_expr(b, env)
            }
            Kind::Not(a) | Kind::One(a) => self.is_observer_safe_expr(a, env),
            Kind::Neg(a) => ty(a).only(NUM) && self.is_observer_safe_expr(a, env),
            Kind::Len(a) => is_only(ty(a), TABLE | STR) && self.is_observer_safe_expr(a, env),
            Kind::And(a, b, _) | Kind::Or(a, b, _) => {
                self.is_observer_safe_expr(a, env) && self.is_observer_safe_expr(b, env)
            }
            Kind::Call(callee, args) => {
                self.is_observer_safe_callee(ty(callee))
                    && self.is_observer_safe_expr(callee, env)
                    && args.iter().all(|a| self.is_observer_safe_expr(a, env))
            }
            Kind::Method(o, _, args) => {
                self.index_has_no_calls_raw(ty(o))
                    && self
                        .flow
                        .callees
                        .get(&e.id)
                        .is_some_and(|callee| self.is_observer_safe_callee(callee))
                    && self.is_observer_safe_expr(o, env)
                    && args.iter().all(|a| self.is_observer_safe_expr(a, env))
            }
            Kind::Func(_) | Kind::Table(_) | Kind::Concat(_) => false,
        }
    }

    fn find_pure_with(&mut self, texts: Texts) {
        let mut changed = true;
        while changed {
            changed = false;
            for (f, func) in self.flow.hir.funcs.iter().enumerate() {
                // What a function goes by here is its own, and through it that of those that call it.
                self.cur = f;
                let known = self.pure[texts as usize].contains(&f)
                    || self.plan.funcs[f].recursive
                    || !self.flow.infos[f].reached;
                if !known && self.is_pure_block(&func.body, &mut Vec::new(), texts) {
                    self.pure[texts as usize].insert(f);
                    changed = true;
                }
            }
        }
    }

    /// `fresh` are the variables that hold a table made in the function itself: nobody else sees it change.
    fn is_pure_block(&self, block: &Block, fresh: &mut Vec<VarId>, texts: Texts) -> bool {
        block.statements.iter().all(|statement| match statement {
            Stat::Local { vars, values } => {
                if let ([var], [value]) = (&vars[..], &values[..])
                    && self.is_fresh(value, fresh, texts)
                    && self.flow.hir.vars[*var].writes == 0
                {
                    fresh.push(*var);
                    return self.only_makes(value, texts) || matches!(value.kind, Kind::Call(..));
                }
                values.iter().all(|value| self.only_makes(value, texts))
            }
            Stat::Assign {
                targets, values, ..
            } => {
                values.iter().all(|value| self.only_makes(value, texts))
                    && targets
                        .iter()
                        .all(|target| self.is_own(target, fresh, texts))
            }
            Stat::Call(e) => self.only_makes(e, texts) || self.is_fresh(e, fresh, texts),
            Stat::Return(values, _) => values
                .iter()
                .all(|value| self.only_makes(value, texts) || self.is_fresh(value, fresh, texts)),
            Stat::Do(body) => self.is_pure_block(body, fresh, texts),
            Stat::If { arms, otherwise } => {
                let mut all = arms.iter().map(|(condition, body, else_diff)| {
                    (!self.options.fuel || *else_diff == 0)
                        && self.only_makes(condition, texts)
                        && self.is_pure_block(body, fresh, texts)
                });
                all.all(|pure| pure)
                    && otherwise
                        .as_ref()
                        .is_none_or(|body| self.is_pure_block(body, fresh, texts))
            }
            Stat::Burn(work) => !self.options.fuel || *work == 0,
            Stat::NumericFor { range, body, .. } => {
                let pure = range
                    .iter()
                    .all(|e| self.flow.types[e.id].only(NUM) && self.only_makes(e, texts));
                // Its rounds cost fuel, if that is counted, whoever needs them.
                pure && !self.options.fuel
                    && self.ends(range)
                    && self.is_pure_block(body, fresh, texts)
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
    fn is_fresh(&self, e: &Expr, fresh: &[VarId], texts: Texts) -> bool {
        match &e.kind {
            Kind::Table(_) => self.only_makes(e, texts),
            Kind::Var(var) => fresh.contains(var),
            Kind::Call(callee, args) => {
                let function = self.flow.types[callee.id]
                    .single()
                    .filter(|f| *f >= BUILTIN);
                let named = function.and_then(|f| lib::describe(Value::func(f - BUILTIN)));
                named == Some(("_G", "setmetatable"))
                    && matches!(&args[..], [t, meta] if self.is_fresh(t, fresh, texts) && self.only_makes(meta, texts)
                        && is_only(&self.flow.types[meta.id], TABLE) && !self.is_protected(&self.flow.types[t.id]))
            }
            _ => false,
        }
    }

    /// Whether an assignment stays inside the function.
    fn is_own(&self, target: &Expr, fresh: &[VarId], texts: Texts) -> bool {
        match &target.kind {
            Kind::Var(var) => self.plan.vars[*var].store == Store::Local,
            Kind::Index(o, k) => {
                let key = &self.flow.types[k.id];
                let named = is_only(key, !(NIL | NUM)) || (key.only(NUM) && key.num.is_int());
                matches!(o.kind, Kind::Var(var) if fresh.contains(&var))
                    && named
                    && (!self.options.fuel || !super::access::may_be_mode(key))
                    && self.only_makes(k, texts)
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

#[cfg(test)]
mod tests {
    use super::super::super::{Folders, Source, flow::Flow, meet, plan::Plan, read};
    use super::super::{Emit, Options};

    #[test]
    fn what_makes_calls_of_a_function_do_nothing_is_noted_for_that_function() {
        let text = "\
Point = {}
local function new(x) local point = setmetatable({}, Point) point.x = x return point end
print(new(1).x, new(2).x, loadstring(tostring(1)))
";
        let source = Source {
            name: b"@main.lua".to_vec(),
            text: text.as_bytes().to_vec(),
        };
        let options = Options::default();
        let (hir, functions) = read(&[&source], luagee_core::Limits::default()).expect("it is Lua");
        let mut folders = Folders(Vec::new());
        let mut flow = Flow::new(hir, functions[0], &mut folders);
        meet(&mut flow, true, &options);
        flow.run();
        let plan = Plan::new(&flow);
        let mut emit = Emit::new(&flow, &plan, &options);
        emit.find_pure();
        let new = functions[0] + 1;
        assert!(emit.pure.iter().all(|pure| pure.contains(&new)));
        assert_eq!(emit.looks.functions(), [new].into());
    }

    #[test]
    fn non_fuel_keeps_type_folding_and_skips_leaf_c_depth_checks() {
        let text = "\
local co = coroutine.create(function() coroutine.yield(1) end)
local function pure_type(x)
  local _ = type(x)
  return x
end
local function work(s, x)
  local acc = 0
  for i = 1, #s do
    local _ = type(x)
    acc = acc + string.byte(s, i)
  end
  return acc
end
print(coroutine.resume(co), pure_type(1), work('abcd', 1))
";
        let source = Source {
            name: b"@main.lua".to_vec(),
            text: text.as_bytes().to_vec(),
        };
        let plain = Options {
            closed: true,
            ..Options::default()
        };
        let plain_out = super::super::super::compile(&source, &mut Folders(Vec::new()), &plain)
            .expect("plain compile");
        assert!(
            !plain_out.text.contains("check_c_depth"),
            "non-fuel AOT must not emit check_c_depth on leaf builtins"
        );
        assert!(
            !plain_out.text.contains("type_name"),
            "non-fuel AOT must fold away unused type(x) even with coroutines"
        );
        assert!(
            !plain_out.text.contains("CALL_DEPTH"),
            "non-fuel AOT must not emit CALL_DEPTH checks on non-recursive functions"
        );
        let fueled = Options {
            fuel: true,
            closed: true,
            ..Options::default()
        };
        let fueled_out = super::super::super::compile(&source, &mut Folders(Vec::new()), &fueled)
            .expect("fueled compile");
        assert!(
            fueled_out.text.contains("check_c_depth"),
            "fuel AOT must guard leaf builtins when c_depth can grow"
        );
        assert!(
            fueled_out.text.contains("CALL_DEPTH"),
            "fuel AOT must guard non-recursive functions against CALL_DEPTH"
        );

        let (hir, functions) = read(&[&source], luagee_core::Limits::default()).expect("Lua");
        let mut folders = Folders(Vec::new());
        let mut flow = Flow::new(hir, functions[0], &mut folders);
        meet(&mut flow, false, &plain);
        flow.run();
        let plan = Plan::new(&flow);
        let mut emit = Emit::new(&flow, &plan, &plain);
        emit.find_pure();
        let pure_type = functions[0] + 2;
        assert!(
            emit.pure.iter().all(|pure| pure.contains(&pure_type)),
            "non-fuel AOT must keep type(x) pure even when the program uses coroutines"
        );
    }
}
