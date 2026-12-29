//! Expressions, printed in the forms their types allow.

use super::super::flow::GLOBALS;
use super::super::hir::{BinOp, Expr, Kind};
use super::super::plan::{Repr, Ret, Store};
use super::super::ty::{self, FALSE, NIL, NUM, Num, Obj, STR, TABLE, Ty};
use super::{END, Emit, MARK, Val, Values, Wanted, zero};
use crate::rt::{Value, lib};

impl Emit<'_, '_> {
    pub(super) fn ty(&self, e: &Expr) -> &Ty {
        // A variable that has no place because it always holds one value is known by its declaration.
        if let Kind::Var(var) = e.kind {
            let own = &self.plan.vars[var].ty;
            if self.plan.is_pinned(own) && !self.flow.types[e.id].is_bottom() {
                return own;
            }
        }
        &self.flow.types[e.id]
    }

    /// The constant an expression always is, when nothing has to run to get it.
    pub(super) fn known(&mut self, e: &Expr) -> Option<Val> {
        // The analysis did not walk code nothing reaches; a literal there is itself all the same.
        let ty = match &e.kind {
            Kind::Nil => Ty::NIL,
            Kind::Bool(b) => Ty::bool(*b),
            Kind::Num(n) => Ty::num(Num::of(*n)),
            Kind::Str(s) => Ty::string(s),
            _ => self.ty(e).clone(),
        };
        if ty.is_bottom() || !self.is_free(e) {
            return None;
        }
        match e.kind {
            Kind::Num(n) => Some(self.constant(Value::canonical_num(n), &ty)),
            _ => self.only_value(&ty),
        }
    }

    /// The value of a type that has just one, and one that can be written out.
    pub(super) fn only_value(&mut self, ty: &Ty) -> Option<Val> {
        if let Some(s) = ty.one_string().cloned() {
            return Some(Val {
                code: self.key(&s),
                repr: Repr::Value,
                ty: ty.clone(),
            });
        }
        let value = self.plan.constant(ty)?;
        Some(self.constant(value, ty))
    }

    /// Runs an expression for what it does.
    pub(super) fn effect(&mut self, e: &Expr) {
        if !self.is_pure(e) {
            let val = self.expr(e);
            if val.repr == Repr::Value && !val.code.starts_with('t') {
                self.line(&format!("let _ = {};", val.code));
            }
        }
    }

    /// Evaluates an expression to one value.
    pub(super) fn expr(&mut self, e: &Expr) -> Val {
        let val = self.evaluate(e);
        self.note_value(e.id, 0, &val);
        val
    }

    fn evaluate(&mut self, e: &Expr) -> Val {
        if let Some(known) = self.known(e) {
            return known;
        }
        let ty = self.ty(e).clone();
        match &e.kind {
            Kind::Nil | Kind::Bool(_) | Kind::Num(_) | Kind::Str(_) => {
                self.known(e).expect("a constant")
            }
            Kind::Var(var) => self.variable(*var, ty),
            Kind::Global(name) => self.global(name, e),
            Kind::Dots => {
                self.text.vm = true;
                self.bind_value("vm.arg(va, 0)", ty)
            }
            Kind::One(inner) => self.expr(inner),
            Kind::Func(f) => self.closure(*f, ty),
            Kind::Table(fields) => self.table(e, fields),
            Kind::Index(o, k) => {
                if let Some(val) = self.early(e) {
                    return val;
                }
                let object = self.expr(o);
                if self.collects(k) {
                    self.protect(&object);
                }
                let key = self.expr(k);
                let site = self.site_of(e.line, &[o]);
                self.index(&object, &key, &site, ty, e.id)
            }
            Kind::Call(..) | Kind::Method(..) => {
                self.wanted.most = 1;
                let given = self.call(e);
                let first = self.first_of(given, 1).swap_remove(0);
                if first.ty.is_bottom() {
                    self.refine(Val { ty, ..first })
                } else {
                    first
                }
            }
            Kind::Binary(op, a, b) => self.binary(*op, a, b, e),
            Kind::And(a, b, rhs_fuel) | Kind::Or(a, b, rhs_fuel) => self.choice(e, a, b, *rhs_fuel),
            Kind::Concat(parts) => self.concat(parts, e),
            Kind::Not(a) => {
                let test = self.condition(a);
                Val {
                    code: format!("(!{test})"),
                    repr: Repr::Bool,
                    ty: Ty::BOOL,
                }
            }
            Kind::Neg(a) => {
                let a_val = self.expr(a);
                if a_val.ty.only(NUM) {
                    let ty = number(ty);
                    let repr = Repr::of(&ty);
                    let a = self.to(&a_val, repr);
                    return Val {
                        code: format!("(-{a})"),
                        repr,
                        ty,
                    };
                }
                if !(self.options.fuel && a_val.ty.has(STR))
                    && let Some(result) = self.overloaded("__unm", &a_val, &a_val, e)
                {
                    return self.refined(result, ty);
                }
                let site = self.site_of(e.line, &[a]);
                let a = self.value(&a_val);
                let code = self.operation(e.id, "unm", &a, &site);
                self.bind_value(&code, ty)
            }
            Kind::Len(a) => {
                let a_val = self.expr(a);
                self.text.vm = true;
                let int = Ty::int(0.0, 4_294_967_295.0);
                if a_val.ty.only(STR) {
                    return self.bind(
                        &format!("vm.str_len({}) as i64", a_val.code),
                        Repr::Int,
                        int,
                    );
                }
                if a_val.ty.only(TABLE) {
                    return self.bind(
                        &format!("vm.tables[{}.at()].border()", a_val.code),
                        Repr::Int,
                        int,
                    );
                }
                let site = self.site_of(e.line, &[a]);
                let a = self.value(&a_val);
                let code = self.operation(e.id, "len", &a, &site);
                self.bind_value(&code, ty)
            }
        }
    }

    /// The code of an operation on values of any type.
    pub(super) fn operation(&mut self, id: usize, name: &str, args: &str, site: &str) -> String {
        let vouches = self.plan.vouches(self.flow, id);
        let code = self.bare_operation(id, name, args, site, vouches);
        if !self.plan.leaves(self.flow, id) {
            return code;
        }
        let given = match name {
            "eq" | "lt" | "le" => "vm.args(&[Value::bool(r)])",
            "set_index_slow" => "Ok(Args { base: 0, n: 0 })",
            _ => "vm.args(&[r])",
        };
        let left = self.leave_with(self.step_of(id), given, false);
        format!(
            "{{ let r = {code};\nif vm.leaves({}) {{\n{left}\n}}\nr }}",
            self.cur
        )
    }

    /// Where a metamethod may yield, the coroutine waits for it. `vouches`: the runtime need not ask what it calls.
    fn bare_operation(
        &mut self,
        id: usize,
        name: &str,
        args: &str,
        site: &str,
        vouches: bool,
    ) -> String {
        self.text.vm = true;
        self.text.throws = true;
        let suspends = self.twin && self.plan.suspends(self.flow, id);
        if suspends || self.plan.calls.contains_key(&id) {
            // The metamethod counts its depth from here.
            self.text.depth = true;
            if !suspends {
                self.line("vm.set_depth(d);");
            }
        }
        let (trust, end) = match vouches {
            true => (format!("{} ", self.vouching(id)), " vm.doubt();"),
            false => (String::new(), ""),
        };
        let fails = if vouches {
            ".map_err(|e| vm.doubt_after(e))?"
        } else {
            "?"
        };
        if !suspends && vouches {
            return format!("{{ {trust}let r = vm.{name}({args}, {site});{end} r? }}");
        }
        if !suspends {
            return format!("vm.{name}({args}, {site})?");
        }
        let d0 = self.temp();
        let given_back = format!(
            "cell = cx.cell();\nvm = cell.borrow_mut();\nd = vm.sync_resumed_depth({d0});{end}"
        );
        if name == "concat" {
            return format!(
                "{{ vm.set_depth(d); let {d0} = vm.resume_offset(d); {trust}drop(vm); let r = async_rt::concat(&cx, {args}, {site}).await; {given_back} r? }}"
            );
        }
        let wait = format!(
            "let {d0} = vm.resume_offset(d); drop(vm); let r = async_rt::finish(&cx, s, {site}).await; {given_back}"
        );
        match name {
            "eq" => format!(
                "{{ vm.set_depth(d); {trust}let s = vm.eq_step({args}){fails}; {wait} r?.truthy() }}"
            ),
            "lt" => format!(
                "{{ vm.set_depth(d); {trust}let s = vm.lt_step({args}, {site}){fails}; {wait} r?.truthy() }}"
            ),
            "le" => format!(
                "{{ vm.set_depth(d); {trust}let (s, not) = vm.le_step({args}, {site}){fails}; {wait} r?.truthy() != not }}"
            ),
            _ => format!(
                "{{ vm.set_depth(d); {trust}let s = vm.{}_step({args}, {site}){fails}; {wait} r? }}",
                name.trim_end_matches("_slow")
            ),
        }
    }

    pub(super) fn site_of(&mut self, line: u32, operands: &[&Expr]) -> String {
        let names: Vec<Vec<u8>> = operands.iter().map(|e| self.describe(e)).collect();
        self.site(line, &names)
    }

    /// How an error message names an operand.
    pub(super) fn describe(&self, e: &Expr) -> Vec<u8> {
        let (kind, name): (&str, &[u8]) = match &e.kind {
            Kind::Var(var) => {
                let var = &self.flow.hir.vars[*var];
                (
                    if var.func == self.cur {
                        "local"
                    } else {
                        "upvalue"
                    },
                    &var.name,
                )
            }
            Kind::Global(name) => ("global", name),
            Kind::Index(_, k) => match &k.kind {
                Kind::Str(name) => ("field", name),
                _ => return Vec::new(),
            },
            Kind::And(_, b, _) | Kind::Or(_, b, _) => return self.describe(b),
            _ => return Vec::new(),
        };
        crate::rt::named_operand(kind, name)
    }

    // --- variables ------------------------------------------------------------------------------------------

    pub(super) fn variable(&mut self, var: usize, ty: Ty) -> Val {
        let plan = &self.plan.vars[var];
        let own = plan.repr;
        if ty.is_bottom() || self.flow.seen[var].is_bottom() {
            // Only code that never runs reads it.
            return Val {
                code: "NIL".to_owned(),
                repr: Repr::Value,
                ty: Ty::BOTTOM,
            };
        }
        let code = match plan.store {
            _ if self.flow.hir.vars[var].func != self.cur
                && self.plan.names_itself(self.flow, self.cur, var) =>
            {
                "me".to_owned()
            }
            Store::Local => format!("x{var}"),
            Store::Static(k) => {
                self.text.vm = true;
                if own == Repr::Int && !plan.open {
                    return self.bind(&format!("vm.n[{k}]"), Repr::Int, ty);
                }
                return self.bind_value(&format!("vm.s[{k}]"), ty);
            }
            Store::Cell => {
                self.text.vm = true;
                return self.bind_value(&format!("vm.cells[x{var}.at()]"), ty);
            }
        };
        self.refine(Val {
            code,
            repr: own,
            ty,
        })
    }

    /// Takes the form a narrower type allows.
    pub(super) fn refine(&self, val: Val) -> Val {
        let repr = Repr::of(&val.ty);
        if val.repr != Repr::Value || matches!(repr, Repr::Value | Repr::Int) {
            return val;
        }
        Val {
            code: self.decode(&val.code, repr, &val.ty),
            repr,
            ty: val.ty,
        }
    }

    /// The type of the table a function's globals are in.
    pub(super) fn environment(&self) -> &Ty {
        self.place(self.flow.infos[self.cur].env)
    }

    /// The table a function's globals are in.
    fn globals(&mut self) -> Val {
        let ty = self.environment().clone();
        match self.plan.constant(&ty) {
            Some(value) => self.constant(value, &ty),
            None => {
                self.text.vm = true;
                self.bind("Value::table(vm.funcs[me.at()].env)", Repr::Value, ty)
            }
        }
    }

    fn global(&mut self, name: &[u8], e: &Expr) -> Val {
        let ty = self.ty(e).clone();
        let slot = self.plan.globals.get(name).copied();
        let plain = !self.has_own_globals(self.cur) && !self.has_metas(&Ty::obj(GLOBALS as u32));
        self.text.vm = true;
        match slot {
            Some(slot) if plain => self.bind_value(&format!("vm.s[{slot}]"), ty),
            _ => {
                let env = self.globals();
                let key = self.string(name);
                let site = self.site(e.line, &[]);
                self.index(&env, &key, &site, ty, e.id)
            }
        }
    }

    pub(super) fn set_global(&mut self, name: &[u8], val: Val, at: (u32, usize)) {
        let slot = self.plan.globals.get(name).copied();
        self.text.vm = true;
        match slot {
            Some(slot)
                if !self.has_own_globals(self.cur) && !self.has_metas(&Ty::obj(GLOBALS as u32)) =>
            {
                let code = self.value(&val);
                self.set_static(name, slot, &code, &val.ty);
            }
            _ => {
                let env = self.globals();
                let key = self.string(name);
                self.set_field(&env, &key, &val, at, &[]);
            }
        }
    }

    pub(super) fn string(&mut self, s: &[u8]) -> Val {
        Val {
            code: self.key(s),
            repr: Repr::Value,
            ty: Ty::string(&s.into()),
        }
    }

    fn closure(&mut self, f: usize, ty: Ty) -> Val {
        self.text.vm = true;
        if self.options.fuel {
            let cap_fuel =
                luagee_core::fuel::closure_captures(self.flow.hir.funcs[f].captures.len());
            if cap_fuel > 0 {
                self.burn(cap_fuel as u32);
            }
        }
        let own_globals = self.has_own_globals(f);
        if let Some(index) = self.plan.funcs[f].index {
            if own_globals {
                let env = self.globals();
                self.line(&format!(
                    "vm.funcs[{index}].env = {}.at() as u32;",
                    env.code
                ));
            }
            return self.constant(Value::func(index as u32), &ty);
        }
        let mut ups = Vec::new();
        for &up in &self.plan.funcs[f].ups {
            let plan = &self.plan.vars[up];
            ups.push(match plan.store {
                Store::Cell => format!("x{up}"),
                _ if self.plan.names_itself(self.flow, self.cur, up) => "me".to_owned(),
                _ => self.encode(&format!("x{up}"), plan.repr),
            });
        }
        let first: Vec<String> = (0..3)
            .map(|i| ups.get(i).cloned().unwrap_or_else(|| "NIL".to_owned()))
            .collect();
        let more = match ups.get(3..) {
            Some(more) if !more.is_empty() => format!("Box::new([{}])", more.join(", ")),
            _ => "Box::default()".to_owned(),
        };
        let made = format!(
            "vm.new_func(Func::closure({MARK}f{f}{END}, {f}, [{}], {more}))",
            first.join(", ")
        );
        let val = self.bind(&made, Repr::Value, ty);
        if own_globals {
            let env = self.globals();
            self.line(&format!(
                "vm.funcs[{}.at()].env = {}.at() as u32;",
                val.code, env.code
            ));
        }
        val
    }

    // --- conditions -----------------------------------------------------------------------------------------

    /// Evaluates an expression as a condition: a Rust `bool`, in parentheses if it needs any.
    pub(super) fn condition(&mut self, e: &Expr) -> String {
        let ty = self.ty(e).clone();
        let falsy = NIL | FALSE;
        if !ty.is_bottom() && (ty.only(falsy) || !ty.has(falsy)) {
            self.effect(e);
            return (!ty.has(falsy)).to_string();
        }
        match &e.kind {
            Kind::Not(a) => format!("(!{})", self.condition(a)),
            Kind::And(a, b, rhs_fuel) | Kind::Or(a, b, rhs_fuel) => {
                let and = matches!(e.kind, Kind::And(..));
                let left = self.condition(a);
                let (right, printed) = self.aside(|p| {
                    if *rhs_fuel > 0 {
                        p.burn(*rhs_fuel);
                    }
                    p.condition(b)
                });
                if printed.is_empty() {
                    return format!("({left} {} {right})", if and { "&&" } else { "||" });
                }
                let name = self.temp();
                self.line(&format!("let mut {name} = {left};"));
                self.line(&format!("if {}{name} {{", if and { "" } else { "!" }));
                self.text.body.push_str(&printed);
                self.line(&format!("{name} = {right};"));
                self.line("}");
                name
            }
            _ => {
                let val = self.expr(e);
                self.truth(&val)
            }
        }
    }

    pub(super) fn truth(&self, val: &Val) -> String {
        match val.repr {
            Repr::Bool => val.code.clone(),
            Repr::Int | Repr::Float => "true".to_owned(),
            Repr::Value if !val.ty.has(FALSE) && !val.ty.is_bottom() => {
                format!("({} != NIL)", val.code)
            }
            Repr::Value => format!("{}.truthy()", val.code),
        }
    }

    /// `a and b`, `a or b` as values.
    fn choice(&mut self, e: &Expr, a: &Expr, b: &Expr, rhs_fuel: u32) -> Val {
        let and = matches!(e.kind, Kind::And(..));
        let ty = self.ty(e).clone();
        let repr = Repr::of(&ty);
        let left_ty = self.ty(a).clone();
        if left_ty.when(!and).is_bottom() && !left_ty.is_bottom() {
            self.effect(a);
            if rhs_fuel > 0 {
                self.burn(rhs_fuel);
            }
            return self.expr(b);
        }
        if left_ty.when(and).is_bottom() && !left_ty.is_bottom() {
            return self.expr(a);
        }
        let left = self.expr(a);
        let left = if left.code.starts_with(['t', 'x']) {
            left
        } else {
            self.bind(&left.code.clone(), left.repr, left.ty.clone())
        };
        if self.collects(b) {
            self.protect(&left);
        }
        let test = self.truth(&left);
        let (right, printed) = self.aside(|p| {
            if rhs_fuel > 0 {
                p.burn(rhs_fuel);
            }
            let right = p.expr(b);
            p.to(&right, repr)
        });
        let kept = Val {
            ty: left_ty.when(!and),
            ..left
        };
        let kept = if kept.repr == Repr::Bool && repr != Repr::Bool && repr != Repr::Value {
            zero(repr).to_owned()
        } else {
            self.to(&kept, repr)
        };
        let name = self.temp();
        let not = if and { "" } else { "!" };
        self.line(&format!(
            "let {name}: {} = if {not}{test} {{\n{printed}{right}\n}} else {{ {kept} }};",
            super::rust(repr)
        ));
        Val {
            code: name,
            repr,
            ty,
        }
    }

    // --- operators ------------------------------------------------------------------------------------------

    /// Evaluates two operands; the first survives a collection in the second.
    pub(super) fn pair(&mut self, a: &Expr, b: &Expr) -> (Val, Val) {
        let x = self.expr(a);
        if self.collects(b) {
            self.protect(&x);
        }
        let y = self.expr(b);
        (x, y)
    }

    fn binary(&mut self, op: BinOp, a: &Expr, b: &Expr, e: &Expr) -> Val {
        match op {
            BinOp::Eq | BinOp::Ne => {
                let (x, y) = self.pair(a, b);
                let equal = self.equal(&x, &y, e);
                return Val {
                    code: if op == BinOp::Eq {
                        equal
                    } else {
                        format!("(!{equal})")
                    },
                    repr: Repr::Bool,
                    ty: Ty::BOOL,
                };
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let (x, y) = self.pair(a, b);
                return Val {
                    code: self.compare(op, &x, &y, e),
                    repr: Repr::Bool,
                    ty: Ty::BOOL,
                };
            }
            _ => {}
        }
        let (x, y) = self.pair(a, b);
        let ty = self.ty(e).clone();
        if x.ty.only(NUM) && y.ty.only(NUM) {
            return self.arithmetic(op, &x, &y, ty);
        }
        self.text.vm = true;
        if !(self.options.fuel && (x.ty.has(STR) || y.ty.has(STR)))
            && let Some(result) = self.overloaded(op_event(op), &x, &y, e)
        {
            return self.refined(result, ty);
        }
        let site = self.site_of(e.line, &[a, b]);
        let (v, w) = (self.value(&x), self.value(&y));
        let objects = STR | TABLE | ty::USER;
        if !x.ty.has(objects) && !y.ty.has(objects) && !x.ty.is_bottom() && !y.ty.is_bottom() {
            // Numbers, or an error.
            let checks: Vec<String> = [(&x, &v), (&y, &w)]
                .iter()
                .filter(|(val, _)| !val.ty.only(NUM))
                .map(|(_, code)| format!("{code}.is_num()"))
                .collect();
            self.text.throws = true;
            self.line(&format!(
                "if !({}) {{ return Err(vm.not_number({v}, {w}, {site})); }}",
                checks.join(" && ")
            ));
            let number = |val: Val| {
                self.refine(Val {
                    ty: val.ty.keep(NUM),
                    ..val
                })
            };
            let (x, y) = (number(x), number(y));
            return self.arithmetic(op, &x, &y, ty);
        }
        let args = format!("Op::{}, {v}, {w}", op_name(op));
        let slow = self.operation(e.id, "arith_slow", &args, &site);
        if ty.only(NUM) {
            // A string that reads as a number.
            let quick = self.float(op, &x, &y);
            let code =
                format!("if {v}.is_num() && {w}.is_num() {{ {quick} }} else {{ {slow}.f() }}");
            let val = self.bind(&code, Repr::Float, ty.clone());
            let repr = Repr::of(&ty);
            return Val {
                code: self.to(
                    &Val {
                        ty: Ty::num(Num::ANY),
                        ..val
                    },
                    repr,
                ),
                repr,
                ty,
            };
        }
        let quick = self.float(op, &x, &y);
        self.bind_value(
            &format!(
                "(if {v}.is_num() && {w}.is_num() {{ Value::num({quick}) }} else {{ {slow} }})"
            ),
            ty,
        )
    }

    /// Calls the metamethod an operator on two values surely comes to: the first operand's, or else the second's.
    /// Whether the metatables of two values surely have the same function for a comparison, which asks for that. One
    /// type may stand for several functions made of the same code.
    fn is_shared(&self, event: &str, x: &Val, y: &Val, id: usize) -> bool {
        let [x, y] = [x, y].map(|val| self.metamethod(&val.ty, event, id).map(|f| f.ty));
        x == y && x.is_some_and(|f| self.plan.constant(&f).is_some())
    }

    fn overloaded(&mut self, event: &str, x: &Val, y: &Val, e: &Expr) -> Option<Val> {
        let strings = self
            .event(
                &Ty::obj(lib::STRING_META.at() as Obj),
                event.as_bytes(),
                e.id,
            )
            .0;
        if x.ty.has(STR) && !strings.without(NIL).is_bottom() {
            return None;
        }
        let handler = match x.ty.has(TABLE | ty::USER) || x.ty.is_bottom() {
            true => self.metamethod(&x.ty, event, e.id)?,
            false => self.metamethod(&y.ty, event, e.id)?,
        };
        let vals = [x, y].map(|val| Val {
            code: self.value(val),
            repr: Repr::Value,
            ty: val.ty.clone(),
        });
        let names = [format!("metamethod '{event}'").into_bytes()];
        let site = self.site(e.line, &names);
        let given = self.call_known(&handler, vals.to_vec(), &site, self.step_of(e.id));
        Some(self.first_of(given, 1).swap_remove(0))
    }

    /// A value in the form a narrower type allows, and as `ty` from here on.
    pub(super) fn refined(&mut self, val: Val, ty: Ty) -> Val {
        if val.repr != Repr::Value {
            return Val {
                ty: val.ty.clone(),
                ..val
            };
        }
        self.refine(Val { ty, ..val })
    }

    /// An operation on doubles.
    fn float(&self, op: BinOp, x: &Val, y: &Val) -> String {
        let (a, b) = (self.to(x, Repr::Float), self.to(y, Repr::Float));
        match op {
            BinOp::Div if x.ty.num.has_zero() && y.ty.num.has_zero() => {
                format!("num::div({a}, {b})")
            }
            BinOp::Div => format!("({a} / {b})"),
            BinOp::Mod => format!("num::modulo({a}, {b})"),
            BinOp::Pow if self.is_root(y) => format!("num::square_root({a})"),
            BinOp::Pow => format!("num::by_mode::pow(vm.x.math, {a}, {b})"),
            _ => plain(op, &a, &b),
        }
    }

    fn is_root(&self, exponent: &Val) -> bool {
        divisor_is(self.plan.constant(&exponent.ty), 0.5)
    }

    /// Arithmetic on numbers: as integers when the operands and the result are.
    fn arithmetic(&mut self, op: BinOp, x: &Val, y: &Val, ty: Ty) -> Val {
        let ty = number(ty);
        let repr = Repr::of(&ty);
        let ints = x.is_int() && y.is_int();
        let divisor = self.plan.constant(&y.ty).filter(|_| ints).map(|n| n.f());
        let square = divisor_is(self.plan.constant(&y.ty), 2.0);
        // Integers that come from memory are doubles there: one operation on them as such is exact, and spares making
        // them integers, and often making the result a double again. So does a counter from there: as a double it
        // stands still by itself.
        let counts = !ty.num.is_exact();
        let in_memory = [x, y].iter().all(|v| {
            v.repr != Repr::Int
                || self.plan.constant(&v.ty).is_some()
                || counts && v.ty.num.is_exact()
        });
        let code = match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul if ints && repr == Repr::Int && in_memory => {
                return Val {
                    code: self.float(op, x, y),
                    repr: Repr::Float,
                    ty,
                };
            }
            BinOp::Add | BinOp::Sub if ints && repr == Repr::Int && counts => {
                let sign = if op == BinOp::Sub { "-" } else { "" };
                let (a, b) = (self.to(x, Repr::Int), self.to(y, Repr::Int));
                format!("num::count({a}, {sign}{b})")
            }
            BinOp::Add | BinOp::Sub | BinOp::Mul if ints && repr == Repr::Int => {
                plain(op, &self.to(x, Repr::Int), &self.to(y, Repr::Int))
            }
            BinOp::Pow if square => {
                let a = self.to(x, repr);
                format!("({a} * {a})")
            }
            BinOp::Pow if !self.is_root(y) => {
                self.text.vm = true;
                return self.bind(&self.float(op, x, y), Repr::Float, ty);
            }
            BinOp::Mod if ints && repr == Repr::Int && fits(&x.ty, &y.ty) => {
                let power = divisor.is_some_and(|n| n > 0.0 && (n as i64 & (n as i64 - 1)) == 0);
                let (a, b) = (self.to(x, Repr::Int), self.to(y, Repr::Int));
                let most = x.ty.num.hi.max(y.ty.num.hi);
                if power {
                    format!("({a} & {})", divisor.unwrap_or(1.0) as i64 - 1)
                } else if x.ty.num.lo >= 0.0 && y.ty.num.lo > 0.0 {
                    let unsigned = if most <= f64::from(u32::MAX) {
                        "u32"
                    } else {
                        "u64"
                    };
                    format!("(({a} as {unsigned} % {b} as {unsigned}) as i64)")
                } else {
                    format!("num::imod({a}, {b})")
                }
            }
            _ => {
                return Val {
                    code: self.float(op, x, y),
                    repr: Repr::Float,
                    ty,
                };
            }
        };
        Val { code, repr, ty }
    }

    fn equal(&mut self, x: &Val, y: &Val, e: &Expr) -> String {
        for (a, b) in [(x, y), (y, x)] {
            if b.ty.only(NIL) {
                return format!("({} == NIL)", self.value(a));
            }
        }
        if x.repr != Repr::Value && x.repr == y.repr {
            return format!("({} == {})", x.code, y.code);
        }
        if x.ty.only(NUM) || y.ty.only(NUM) {
            // No other value's bits compare equal to a number.
            let number = |val: &Val| {
                if val.ty.only(NUM) {
                    self.to(val, Repr::Float)
                } else {
                    format!("{}.f()", self.value(val))
                }
            };
            return format!("({} == {})", number(x), number(y));
        }
        let (v, w) = (self.value(x), self.value(y));
        let short = |ty: &Ty| {
            ty.strings()
                .is_some_and(|all| all.iter().all(|s| s.len() <= crate::rt::INTERNED))
        };
        if self.plan.calls.contains_key(&e.id) && self.is_shared("__eq", x, y, e.id) {
            let (result, printed) = self.aside(|p| {
                let result = p.overloaded("__eq", x, y, e)?;
                Some(p.truth(&result))
            });
            if let Some(result) = result {
                let name = self.temp();
                self.line(&format!(
                    "let {name}: bool = if {v} == {w} {{ true }} else {{\n{printed}{result}\n}};"
                ));
                return name;
            }
        }
        let numbers = x.ty.has(NUM) && y.ty.has(NUM);
        let long = x.ty.has(STR) && y.ty.has(STR) && !short(&x.ty) && !short(&y.ty);
        let handled = [x, y].iter().all(|val| self.may_handle(&val.ty, b"__eq"));
        if x.ty.is_bottom() || y.ty.is_bottom() || handled {
            let site = self.site(e.line, &[]);
            let mut code = self.operation(e.id, "eq", &format!("{v}, {w}"), &site);
            if !numbers && !long {
                // Two values of one kind are the only ones a metamethod compares.
                code = format!("{v} == {w} || ({v}.is_like({w}) && {code})");
            }
            return self.bind(&code, Repr::Bool, Ty::BOOL).code;
        }
        if !numbers && !long {
            return format!("({v} == {w})");
        }
        self.text.vm = true;
        let code = if self.options.fuel && long {
            let fails = self.fails();
            format!("vm.eq_raw({v}, {w}){fails}")
        } else {
            format!("vm.raw_eq({v}, {w})")
        };
        self.bind(&code, Repr::Bool, Ty::BOOL).code
    }

    fn compare(&mut self, op: BinOp, x: &Val, y: &Val, e: &Expr) -> String {
        let sign = match op {
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            _ => ">=",
        };
        if x.repr == Repr::Int && y.repr == Repr::Int {
            return format!("({} {sign} {})", x.code, y.code);
        }
        if x.ty.only(NUM) && y.ty.only(NUM) {
            return format!(
                "({} {sign} {})",
                self.to(x, Repr::Float),
                self.to(y, Repr::Float)
            );
        }
        self.text.vm = true;
        if x.ty.only(STR) && y.ty.only(STR) {
            let cmp = if self.options.fuel {
                let fails = self.fails();
                format!("vm.cmp_str({}, {}){fails}", x.code, y.code)
            } else {
                format!("vm.str_cmp({}, {})", x.code, y.code)
            };
            return self
                .bind(
                    &format!("{cmp} {sign} std::cmp::Ordering::Equal"),
                    Repr::Bool,
                    Ty::BOOL,
                )
                .code;
        }
        let strict = matches!(op, BinOp::Lt | BinOp::Gt);
        let (low, high) = if matches!(op, BinOp::Gt | BinOp::Ge) {
            (y, x)
        } else {
            (x, y)
        };
        let event = if strict { "__lt" } else { "__le" };
        if self.is_shared(event, low, high, e.id)
            && let Some(result) = self.overloaded(event, low, high, e)
        {
            return self.truth(&result);
        }
        // `a > b` is `b < a`: the message says so too.
        let (v, w) = (self.value(x), self.value(y));
        let (first, second) = if matches!(op, BinOp::Gt | BinOp::Ge) {
            (&w, &v)
        } else {
            (&v, &w)
        };
        let slow = if matches!(op, BinOp::Lt | BinOp::Gt) {
            "lt"
        } else {
            "le"
        };
        let site = self.site(e.line, &[]);
        let slow = self.operation(e.id, slow, &format!("{first}, {second}"), &site);
        let quick = format!("{v}.f() {sign} {w}.f()");
        self.bind(
            &format!("if {v}.is_num() && {w}.is_num() {{ {quick} }} else {{ {slow} }}"),
            Repr::Bool,
            Ty::BOOL,
        )
        .code
    }

    fn concat(&mut self, parts: &[Expr], e: &Expr) -> Val {
        let vals = self.exprs(parts);
        let codes: Vec<String> = vals.iter().map(|v| self.value(v)).collect();
        let ty = self.ty(e).clone();
        self.text.vm = true;
        if let ([left, right], true) = (&vals[..], self.plan.calls.contains_key(&e.id))
            && let Some(result) = self.overloaded("__concat", left, right, e)
        {
            return self.refined(result, ty);
        }
        let code = if vals.iter().all(|v| v.ty.only(STR | NUM)) {
            format!("vm.join(&[{}]){}", codes.join(", "), self.fails())
        } else {
            let operands: Vec<&Expr> = parts.iter().collect();
            let site = self.site_of(e.line, &operands);
            self.operation(e.id, "concat", &format!("&[{}]", codes.join(", ")), &site)
        };
        self.bind_value(&code, ty)
    }

    /// Evaluates expressions in order; each value survives the ones after it.
    pub(super) fn exprs(&mut self, exprs: &[Expr]) -> Vec<Val> {
        let mut vals = Vec::new();
        for (i, e) in exprs.iter().enumerate() {
            let val = self.expr(e);
            if exprs[i + 1..].iter().any(|later| self.collects(later)) {
                self.protect(&val);
            }
            vals.push(val);
        }
        vals
    }

    // --- lists ----------------------------------------------------------------------------------------------

    /// Every value of an expression.
    pub(super) fn multi(&mut self, e: &Expr) -> Values {
        if let Kind::Call(..) | Kind::Method(..) = e.kind {
            return self.call(e);
        }
        let wanted = std::mem::take(&mut self.wanted);
        match &e.kind {
            Kind::Dots => {
                if self.options.fuel {
                    if wanted.open {
                        self.text.vm = true;
                        let fails = self.fails();
                        self.line(&format!("vm.pay_copy_values(va.n){fails};"));
                    } else {
                        let cost = luagee_core::fuel::copy_values(wanted.most);
                        if cost > 0 {
                            self.burn(cost as u32);
                        }
                    }
                }
                Values::Varargs {
                    base: "va.base".to_owned(),
                    n: "va.n".to_owned(),
                }
            }
            _ => Values::List(vec![self.expr(e)]),
        }
    }

    /// The first `k` values of what was given.
    pub(super) fn first_of(&mut self, given: Values, k: usize) -> Vec<Val> {
        match given {
            Values::List(mut vals) => {
                vals.truncate(k);
                while vals.len() < k {
                    vals.push(self.nil());
                }
                vals
            }
            Values::Stack { base, n } | Values::Varargs { base, n } => {
                self.text.vm = true;
                let name = self.temp();
                self.line(&format!(
                    "let {name}: [Value; {k}] = vm.results(Args {{ base: {base}, n: {n} }}, {n});"
                ));
                (0..k)
                    .map(|i| Val {
                        code: format!("{name}[{i}]"),
                        repr: Repr::Value,
                        ty: Ty::BOTTOM,
                    })
                    .collect()
            }
        }
    }

    /// The first `k` values of an expression list; the rest is evaluated and dropped.
    pub(super) fn take(&mut self, exprs: &[Expr], k: usize) -> Vec<Val> {
        let Some((last, first)) = exprs.split_last() else {
            return (0..k).map(|_| self.nil()).collect();
        };
        let mut vals = Vec::new();
        for (i, e) in first.iter().enumerate() {
            if i >= k && !self.exits() {
                self.effect(e);
                continue;
            }
            if i >= k {
                // Another function than the one that was reckoned with may take it.
                self.expr(e);
                continue;
            }
            let val = self.expr(e);
            if exprs[i + 1..].iter().any(|later| self.collects(later)) {
                self.protect(&val);
            }
            vals.push(val);
        }
        if k <= first.len() {
            self.effect(last);
            return vals;
        }
        let wanted = k - first.len();
        if last.is_multi() && wanted != 1 {
            let types = self.flow.many.get(&last.id).cloned().unwrap_or_default();
            self.wanted.most = wanted;
            let given = self.multi(last);
            let rest = self.first_of(given, wanted);
            let from = vals.len();
            vals.extend(
                rest.into_iter()
                    .enumerate()
                    .map(|(i, val)| match val.ty.is_bottom() {
                        true => self.refine(Val {
                            ty: types.get(i),
                            ..val
                        }),
                        false => val,
                    }),
            );
            for (i, val) in vals[from..].iter().enumerate() {
                self.note_value(last.id, i, val);
            }
        } else {
            vals.push(self.expr(last));
            vals.resize_with(k, || self.nil());
        }
        vals
    }

    /// Evaluates a list of any length.
    pub(super) fn list(&mut self, exprs: &[Expr]) -> Values {
        let Some((last, first)) = exprs.split_last() else {
            return Values::List(Vec::new());
        };
        if !last.is_multi() {
            return Values::List(self.exprs(exprs));
        }
        let wanted = std::mem::take(&mut self.wanted);
        let mut vals = Vec::new();
        for (i, e) in first.iter().enumerate() {
            let val = self.expr(e);
            if exprs[i + 1..].iter().any(|later| self.collects(later)) {
                self.protect(&val);
            }
            vals.push(val);
        }
        self.wanted = Wanted {
            open: true,
            ..wanted
        };
        match self.multi(last) {
            Values::List(more) => {
                vals.extend(more);
                Values::List(vals)
            }
            given if vals.is_empty() => given,
            Values::Stack { base, n } | Values::Varargs { base, n } => {
                let codes: Vec<String> = vals.iter().map(|v| self.value(v)).collect();
                self.text.vm = true;
                let (name, fails) = (self.temp(), self.fails());
                self.line(&format!(
                    "let {name} = vm.gather(&[{}], {base}, {n}){fails};",
                    codes.join(", ")
                ));
                Values::Stack {
                    base: format!("{name}.base"),
                    n: format!("{name}.n"),
                }
            }
        }
    }

    /// A list on the stack where a callee may write over it.
    pub(super) fn on_top(&mut self, values: Values) -> (String, String) {
        if let Values::Varargs { base, n } = values {
            self.text.vm = true;
            let (name, fails) = (self.temp(), self.fails());
            self.line(&format!("let {name} = vm.gather(&[], {base}, {n}){fails};"));
            return (format!("{name}.base"), format!("{name}.n"));
        }
        self.on_stack(values)
    }

    /// A list on the stack.
    pub(super) fn on_stack(&mut self, values: Values) -> (String, String) {
        match values {
            Values::Stack { base, n } | Values::Varargs { base, n } => (base, n),
            Values::List(vals) => {
                let codes: Vec<String> = vals.iter().map(|v| self.value(v)).collect();
                self.text.vm = true;
                let (name, fails) = (self.temp(), self.fails());
                self.line(&format!(
                    "let {name} = vm.args(&[{}]){fails};",
                    codes.join(", ")
                ));
                (format!("{name}.base"), format!("{name}.n"))
            }
        }
    }

    // --- return ---------------------------------------------------------------------------------------------

    pub(super) fn return_values(&mut self, exprs: &[Expr]) {
        self.wanted.tail = matches!(
            exprs,
            [Expr {
                kind: Kind::Call(..) | Kind::Method(..),
                ..
            }]
        );
        let fixed = match &self.plan.funcs[self.cur].ret {
            Some(Ret::Fixed(reprs)) => Some(reprs.len()),
            _ => None,
        };
        let values = match fixed {
            Some(k) => Values::List(self.take(exprs, k)),
            None => self.list(exprs),
        };
        // A call whose value is known is not made, and leaves what was wanted of it.
        self.wanted = Wanted::default();
        self.give(values);
    }

    /// Returns values from the function.
    pub(super) fn give(&mut self, values: Values) {
        let result = match (&self.plan.funcs[self.cur].ret, values) {
            (Some(Ret::Fixed(reprs)), Values::List(vals)) => {
                let codes: Vec<String> = reprs
                    .iter()
                    .enumerate()
                    .map(|(i, repr)| {
                        vals.get(i)
                            .map_or(zero(*repr).to_owned(), |val| self.fit(val, *repr))
                    })
                    .collect();
                if let [one] = &codes[..] {
                    one.clone()
                } else {
                    format!("({})", codes.join(", "))
                }
            }
            (_, values) => {
                let (base, n) = self.on_stack(values);
                self.text.vm = true;
                format!("vm.place(fp, {base}, {n})")
            }
        };
        self.line(&format!("let r = {result};"));
        self.poll_at_end();
        // Whether there is a frame to leave is known only at the end: `l` marks where.
        self.line(&format!("{MARK}l{END}return {MARK}o{END}r{MARK}k{END};"));
    }

    /// What each level of a recursion makes after the levels below are done is garbage that no level collects as it
    /// begins. Where that is text, it can be much.
    fn poll_at_end(&mut self) {
        let plan = &self.plan.funcs[self.cur];
        if !plan.recursive || !plan.writes {
            return;
        }
        match &plan.ret {
            Some(Ret::Fixed(reprs)) => {
                let single = reprs.len() == 1;
                let values = reprs
                    .iter()
                    .enumerate()
                    .filter(|(_, repr)| **repr == Repr::Value);
                let live = values.map(|(i, _)| {
                    if single {
                        "r".to_owned()
                    } else {
                        format!("r.{i}")
                    }
                });
                let live = live.collect();
                self.poll(live);
            }
            _ => {
                self.line("vm.top = fp + r;");
                self.poll(Vec::new());
                self.line("vm.top = fp;");
            }
        }
    }
}

/// A sum, a difference or a product of either form of numbers.
fn plain(op: BinOp, a: &str, b: &str) -> String {
    let sign = match op {
        BinOp::Add => '+',
        BinOp::Sub => '-',
        _ => '*',
    };
    format!("({a} {sign} {b})")
}

/// The type of an operation on numbers: code the analysis did not reach has none.
fn number(ty: Ty) -> Ty {
    if ty.only(NUM) { ty } else { Ty::num(Num::ANY) }
}

/// Whether `a % b` of such integers is what doubles give.
fn fits(a: &Ty, b: &Ty) -> bool {
    [a, b].iter().all(|ty| ty.num.most() <= ty::STILL)
}

fn divisor_is(value: Option<Value>, n: f64) -> bool {
    value.is_some_and(|v| v.is_num() && v.f().to_bits() == n.to_bits())
}

fn op_event(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "__add",
        BinOp::Sub => "__sub",
        BinOp::Mul => "__mul",
        BinOp::Div => "__div",
        BinOp::Mod => "__mod",
        _ => "__pow",
    }
}

fn op_name(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "Add",
        BinOp::Sub => "Sub",
        BinOp::Mul => "Mul",
        BinOp::Div => "Div",
        BinOp::Mod => "Mod",
        _ => "Pow",
    }
}

/// Formats a method call's callee description (`method 'name'`).
pub(super) fn method_name(name: &[u8]) -> Vec<u8> {
    crate::rt::named_operand("method", name)
}
