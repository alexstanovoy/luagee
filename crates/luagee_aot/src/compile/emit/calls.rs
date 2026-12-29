//! Calls: straight to a function when the types name one, through its value otherwise.

use super::super::flow::{Many, source_texts};
use super::super::hir::{Expr, FuncId, Kind, Name};
use super::super::plan::{Repr, Ret};
use super::super::ty::{self, BUILTIN, FUNC, FUNCTION, NIL, NUM, STR, TABLE, Ty};
use super::{END, Emit, MARK, Step, Val, Values, Wanted};
use crate::rt::{Value, lib};

/// The most functions a call chooses from by itself.
const CHOICES: usize = 4;
/// Stands for what a protected call does with an error, until that is printed.
const PROTECTED: &str = "\u{3}";

/// Whether a dynamic tail call replaces the caller's frame.
enum TailRelease {
    Never,
    Always,
    Ask,
}

/// Whether a traced call pushed a frame that must be popped via `trace_return` on normal return.
enum TraceExit {
    None,
    Always,
    When(String),
}

impl Emit<'_, '_> {
    /// A call statement.
    pub(super) fn call_for_effect(&mut self, e: &Expr) {
        self.wanted.most = 0;
        self.call(e);
    }

    /// Evaluates a call.
    pub(super) fn call(&mut self, e: &Expr) -> Values {
        let wanted = std::mem::take(&mut self.wanted);
        if self.flow.unreached.contains(&e.id) {
            let site = self.site(e.line, &[]);
            let fails = self.fails_at(&site);
            self.line(&format!("Err::<(), _>(vm.reached()){fails};"));
            return Values::List(vec![self.nil()]);
        }
        self.asked = None;
        match &e.kind {
            Kind::Call(callee, args) => {
                let f_ty = self.ty(callee).clone();
                let only = f_ty
                    .functions()
                    .first()
                    .filter(|_| f_ty.objects().len() == 1);
                let named = only
                    .and_then(|f| f.checked_sub(BUILTIN))
                    .and_then(|f| lib::describe(Value::func(f)));
                let site = self.site_of(e.line, &[callee]);
                if let Some(done) =
                    named.and_then(|named| self.loader(named, e, callee, args, &site, wanted))
                {
                    if !wanted.tail {
                        self.ask(e.id, &done);
                    }
                    return done;
                }
                if named == Some(("_G", "select")) && f_ty.only(FUNC) && !wanted.tail {
                    let results = self.flow.many.get(&e.id).cloned().unwrap_or_default();
                    if let Some(done) =
                        self.select_call(callee, args, wanted, e.id, &site, &results)
                    {
                        return done;
                    }
                }
                let f = self.expr(callee);
                if args.iter().any(|a| self.collects(a)) {
                    self.protect(&f);
                }
                let given = self.arguments_of(&f.ty, args, 0);
                self.dispatch(&f, given, e.id, &site, wanted)
            }
            Kind::Method(object, name, args) => {
                let site = self.site(e.line, &[super::expr::method_name(name)]);
                let o = self.expr(object);
                if self.is_collecting(e.id) && self.index_calls(&o.ty) {
                    self.protect(&o);
                }
                let f = self.method(&o, name, e, object);
                self.note_method(e.id, &f);
                if args.iter().any(|a| self.collects(a)) {
                    self.protect(&o);
                    self.protect(&f);
                }
                let this = Val {
                    ty: o.ty.without(NIL),
                    ..o
                };
                let given = match self.arguments_of(&f.ty, args, 1) {
                    Values::List(mut vals) => {
                        vals.insert(0, this);
                        Values::List(vals)
                    }
                    Values::Stack { base, n } | Values::Varargs { base, n } => {
                        let this = self.value(&this);
                        let (name, fails) = (self.temp(), self.fails());
                        self.line(&format!(
                            "let {name} = vm.gather(&[{this}], {base}, {n}){fails};"
                        ));
                        Values::Stack {
                            base: format!("{name}.base"),
                            n: format!("{name}.n"),
                        }
                    }
                };
                self.dispatch(&f, given, e.id, &site, wanted)
            }
            _ => unreachable!("only calls are called"),
        }
    }

    /// The arguments of a call after the first `before`. A function in sight is given no more than it takes.
    fn arguments_of(&mut self, f: &Ty, args: &[Expr], before: usize) -> Values {
        let known = match f.functions() {
            [known] if (FUNCTION..BUILTIN).contains(known) && f.only(FUNC | NIL) => {
                Some(&self.flow.hir.funcs[(*known - FUNCTION) as usize])
            }
            _ => None,
        };
        let fixed = known.filter(|func| !func.vararg && func.params.len() >= before + args.len());
        match (fixed, args.last()) {
            (Some(func), Some(last)) if last.is_multi() => {
                Values::List(self.take(args, func.params.len() - before))
            }
            _ => self.list(args),
        }
    }

    /// The function `o:name` is.
    fn method(&mut self, o: &Val, name: &Name, e: &Expr, object: &Expr) -> Val {
        let ty = self.flow.callees.get(&e.id).cloned().unwrap_or_default();
        let indexed = o.ty.only(TABLE | STR) && !o.ty.is_bottom();
        // Looked for through an `__index` function, a method that is known is still asked for.
        let direct = !ty.only(NIL) && !self.index_calls(&o.ty);
        if let (Some(value), true) = (self.plan.constant(&ty), direct) {
            if self.options.fuel {
                if o.ty.only(STR) && !o.ty.is_bottom() {
                    let beyond = self
                        .event(&Ty::obj(lib::STRING_META.at() as u32), b"__index", e.id)
                        .0;
                    if !beyond.is_bottom() && beyond.only(TABLE) && !self.has_metas(&beyond) {
                        self.burn(1);
                        return self.constant(value, &ty);
                    }
                } else if o.ty.only(TABLE)
                    && !o.ty.is_bottom()
                    && (!self.has_metas(&o.ty)
                        || self
                            .flow
                            .classes_of(&o.ty)
                            .iter()
                            .all(|c| self.always_has(*c, name, e.id)))
                {
                    return self.constant(value, &ty);
                }
            } else {
                if !indexed {
                    let site = self.site_of(e.line, &[object]);
                    let o = self.value(o);
                    self.text.vm = true;
                    self.text.throws = true;
                    self.line(&format!("if !vm.is_indexed({o}) {{ return Err(vm.fail_on({site}, 0, \"index\", {o})); }}"));
                }
                return self.constant(value, &ty);
            }
        }
        let key = self.string(name);
        let site = self.site_of(e.line, &[object]);
        self.step = Some(Step::Lookup(e.id));
        let method = self.index(o, &key, &site, ty, e.id);
        self.step = None;
        method
    }

    /// Calls a value with arguments already evaluated.
    pub(super) fn call_value(&mut self, f: &Val, args: &[Val], id: usize, site: &str) -> Values {
        self.dispatch(f, Values::List(args.to_vec()), id, site, Wanted::default())
    }

    fn dispatch(&mut self, f: &Val, args: Values, id: usize, site: &str, wanted: Wanted) -> Values {
        // It may have been printed before: a coroutine's body is there twice.
        self.asked = None;
        // Nothing of this function is left when a call in tail position fails.
        self.in_tail = wanted.tail;
        let asks = |f: &u32| {
            (FUNCTION..BUILTIN).contains(f) && self.flow.infos[(*f - FUNCTION) as usize].asks_caller
        };
        if f.ty.functions().iter().any(asks) {
            self.text.vm = true;
            self.line("vm.x.caller = me;");
        }
        self.tell_class(id, &f.ty);
        let given = self.dispatch_in_place(f, args, id, site, wanted);
        self.in_tail = false;
        if !wanted.tail {
            self.ask(id, &given);
        }
        given
    }

    /// Before a call of the library that makes a table: strangers may get it, so it must be known by its class.
    fn tell_class(&mut self, id: usize, callee: &Ty) {
        if let Some(number) = self.told_class(id, callee) {
            self.text.vm = true;
            self.line(&format!("vm.x.maker = {number};"));
        }
    }

    fn dispatch_in_place(
        &mut self,
        f: &Val,
        args: Values,
        id: usize,
        site: &str,
        wanted: Wanted,
    ) -> Values {
        let results = self.flow.many.get(&id).cloned().unwrap_or_default();
        if let [function] = f.ty.functions() {
            let maybe = f.ty.has(TABLE | ty::USER);
            if *function < BUILTIN
                && !maybe
                && self.flow.infos[(*function - FUNCTION) as usize].reached
            {
                if !f.ty.only(FUNC) {
                    self.text.vm = true;
                    self.text.throws = true;
                    let f = self.value(f);
                    self.line(&format!(
                        "if !{f}.is_func() {{ return Err(vm.not_callable({f}, {site})); }}"
                    ));
                }
                let g = (*function - FUNCTION) as usize;
                let itself = g == self.cur
                    && !self.flow.hir.funcs[g].vararg
                    && (!self.needs_own_identity(g) || f.code == "me");
                if let (true, true, Values::List(vals)) = (wanted.tail, itself, &args) {
                    let _ = self.enter(f, site, self.records(id));
                    return self.repeat(f, vals);
                }
                return self.call_function(g, f, args, site, &results, Some(Step::Value(id)));
            }
            let named = function
                .checked_sub(BUILTIN)
                .and_then(|f| lib::describe(Value::func(f)));
            if named.is_some() && !maybe && !f.ty.only(FUNC) {
                // It is that function, or nothing that can be called.
                self.text.vm = true;
                self.text.throws = true;
                let code = self.value(f);
                self.line(&format!(
                    "if !{code}.is_func() {{ return Err(vm.not_callable({code}, {site})); }}"
                ));
                let sure = Val {
                    ty: f.ty.keep(FUNC),
                    ..f.clone()
                };
                return self.dispatch_in_place(&sure, args, id, site, wanted);
            }
            if named.is_some() && f.ty.only(FUNC) && !self.flow.is_untold(id) {
                let recorded = self.records(id);
                if let (Some((library, name)), Values::List(vals)) = (named, &args) {
                    let had_vm = std::mem::replace(&mut self.text.vm, false);
                    let had_throws = std::mem::replace(&mut self.text.throws, false);
                    let (done, body) = self.aside(|p| match name {
                        "pcall" | "xpcall" => {
                            p.protected_call(name, vals, id, site, wanted, &results)
                        }
                        "resume" => p.resume(vals, id, wanted, site, &results),
                        "sort" if !wanted.open && !(p.twin && p.plan.suspends(p.flow, id)) => {
                            p.sort_call(vals, id, site)
                        }
                        "unpack" if !wanted.open => {
                            p.unpack_call(vals, wanted.most, site, &results)
                        }
                        "find" | "match" | "gsub" if library == "string" => p.string_call(
                            name,
                            vals,
                            (wanted.open, wanted.most),
                            id,
                            site,
                            &results,
                        ),
                        _ => p.library_call(library, name, vals, wanted.open, site, &results),
                    });
                    let touched = self.text.vm || self.text.throws;
                    self.text.vm |= had_vm;
                    self.text.throws |= had_throws;
                    if let Some(done) = done {
                        let exit = if recorded && touched {
                            self.enter(f, site, true)
                        } else {
                            TraceExit::None
                        };
                        self.text.body.push_str(&body);
                        if name != "error" {
                            self.leave(exit);
                        }
                        if name == "resume"
                            && let Values::List(vals) = done
                        {
                            return Values::List(self.ask_first(id, vals));
                        }
                        return done;
                    }
                }
            }
        }
        if let Some(done) = self.call_one_of(f, &args, id, site, wanted, &results) {
            return done;
        }
        self.call_dynamic(f, args, id, site, wanted, &results)
    }

    /// `coroutine.yield` where the function can be suspended: what the next resume brings takes the values' place.
    fn pause(&mut self, args: Values, site: &str, results: &Many) -> Values {
        self.text.depth = true;
        let known = if let Values::List(vals) = &args {
            Some(vals.len().to_string())
        } else {
            None
        };
        let (base, n) = self.on_top(args);
        self.check_c_depth(site);
        let (at, count, d0) = (self.temp(), self.temp(), self.temp());
        let sent = known.unwrap_or(n);
        if self.options.fuel {
            let fails = self.fails();
            self.line(&format!("vm.pay_transfer({sent}){fails};"));
        }
        self.line(&format!(
            "let {d0} = vm.resume_offset(d);\nvm.set_depth(d);\nlet {at} = {base};\nvm.part({at}, {sent});\ndrop(vm);\nasync_rt::pause().await;\ncell = cx.cell();\nvm = cell.borrow_mut();\nd = vm.sync_resumed_depth({d0});\nlet {count} = vm.passed();"
        ));
        self.given(&at, &count, results)
    }

    /// `coroutine.resume` of a value that can only be a coroutine.
    fn resume(
        &mut self,
        args: &[Val],
        id: usize,
        wanted: Wanted,
        site: &str,
        results: &Many,
    ) -> Option<Values> {
        let (co, given) = args.split_first()?;
        let kept = wanted.most.max(1);
        if !co.ty.only(ty::THREAD)
            || wanted.open
            || kept > 4
            || (wanted.tail && self.plan.leaves(self.flow, id))
        {
            return None;
        }
        let co = self.value(co);
        let given = Values::List(given.to_vec());
        let (base, n) = self.on_stack(given);
        let (a, ran) = (self.temp(), self.temp());
        self.text.depth = true;
        self.line(&format!(
            "let {a} = Args {{ base: {base}, n: {n} }};\nvm.set_depth(d);"
        ));
        let fails = self.fails_at(site);
        let (trust, end) = self.trust(id);
        let (resumed, outcome) = match self.twin {
            // The state stays in the cell both coroutines find it in.
            true => (
                format!(
                    "{trust}drop(vm);\nlet r = async_rt::resume(&cx, {co}, {a});\ncell = cx.cell();\nvm = cell.borrow_mut();\n{end}"
                ),
                "r".to_owned(),
            ),
            false => trusted(&trust, end, &format!("vm.resume({co}, {a})")),
        };
        let nils = "NIL, ".repeat(kept.saturating_sub(2));
        self.line(&format!(
            "{resumed}let {ran}: (bool, [Value; {}]) = match {outcome}{fails} {{\nOk(n) => (true, vm.results({a}, n)),\nErr(e) => (false, [{}]),\n}};",
            kept.saturating_sub(1),
            if kept > 1 { format!("e, {nils}") } else { String::new() }
        ));
        let mut vals = vec![Val {
            code: format!("{ran}.0"),
            repr: Repr::Bool,
            ty: Ty::BOOL,
        }];
        vals.extend((1..kept).map(|i| Val {
            code: format!("{ran}.1[{}]", i - 1),
            repr: Repr::Value,
            ty: results.get(i),
        }));
        Some(Values::List(vals))
    }

    /// `pcall` or `xpcall` of a function the types name: a call whose error stays here.
    fn protected_call(
        &mut self,
        name: &str,
        args: &[Val],
        id: usize,
        site: &str,
        wanted: Wanted,
        results: &Many,
    ) -> Option<Values> {
        let (f, given) = args.split_first()?;
        let (handler, given) = if name == "xpcall" {
            (Some(given.first()?), &given[1..])
        } else {
            (None, given)
        };
        let single =
            f.ty.single()
                .and_then(|f| f.checked_sub(FUNCTION))
                .filter(|g| *g < FUNCTION);
        let known = single
            .map(|g| g as FuncId)
            .filter(|g| self.flow.infos[*g].reached);
        let handled = handler.is_none_or(|h| h.ty.only(FUNC));
        let suspends = self.twin && self.plan.suspends(self.flow, id);
        let count = results.exact().map_or(wanted.most, |k| k.min(wanted.most));
        // Where the function may be left, the results must be there whatever became of the call.
        if !handled
            || self.plan.leaves(self.flow, id)
            || (self.options.fuel && known.is_some_and(|g| self.plan.funcs[g].recursive))
            || wanted.tail
            || wanted.open
            || count > 5
            || f.ty.functions().iter().any(|f| *f >= BUILTIN)
        {
            return None;
        }
        if let (Some(handler), true) = (handler, self.is_collecting(id)) {
            self.protect(handler);
        }
        self.text.vm = true;
        self.text.depth = true;
        self.text.throws = true;
        if self.options.fuel {
            let entry_cost = if name == "xpcall" {
                1u64.saturating_add(luagee_core::fuel::copy_values(given.len()))
            } else {
                1
            };
            self.burn(entry_cost as u32);
        }
        let recorded = self.records(id);
        let cuts = recorded || self.flow.strangers.is_some();
        let (top, failed, calls) = (self.temp(), self.temp(), self.temp());
        self.line(&format!("let {top} = vm.top;\nlet mut {failed} = NIL;"));
        if cuts {
            self.line(&format!("let {calls} = vm.trace_depth();"));
        }
        let types: Vec<Ty> = (0..count).map(|i| results.get(i)).collect();
        let reprs: Vec<Repr> = types.iter().map(Repr::of).collect();
        let (vals, printed) = self.aside(|p| {
            let args = Values::List(given.to_vec());
            p.protecting = Some((site.to_owned(), recorded));
            let given = match known {
                Some(g) => {
                    if p.twin {
                        p.line("let mut d = d + CALL as u64;");
                    } else {
                        p.line("let d = d + CALL as u64;");
                    }
                    p.call_function(g, f, args, "", &Many::any(Ty::BOTTOM), None)
                }
                None => p.call_protected(f, args, id, suspends, count <= 2),
            };
            p.protecting = None;
            p.first_of(given, count.saturating_sub(1))
        });
        let ok = self.constant(Value::bool(true), &Ty::bool(true));
        let codes: Vec<String> = std::iter::once(&ok)
            .chain(&vals)
            .zip(&reprs)
            .map(|(val, repr)| self.fit(val, *repr))
            .collect();
        // The call itself is printed as `match CALL { Ok(r) => r, Err(e) => { .. break .. } }`.
        let made = self.temp();
        let error = match handler {
            Some(handler) => {
                let note = if known.is_some() {
                    "vm.note_err_depth(d + CALL as u64);\n"
                } else {
                    ""
                };
                format!(
                    "{note}vm.set_depth(d);\nlet e = vm.handled({}, e)?;",
                    self.value(handler)
                )
            }
            None => "let e = vm.caught(e)?;".to_owned(),
        };
        // An error that goes up from one protected call to the next may be longer text each time.
        let error = match self.is_collecting(id) {
            true => format!("{error} {}", self.polling("e")),
            false => error,
        };
        let error = known.map_or(error.clone(), |g| format!("{MARK}z{g}{END}{error}"));
        let error = if cuts {
            format!("{error} vm.trace_cut({calls});")
        } else {
            error
        };
        let mut failure = vec![self.fit(
            &self.constant(Value::bool(false), &Ty::bool(false)),
            reprs.first().copied().unwrap_or(Repr::Value),
        )];
        let raised = Val {
            code: "e".to_owned(),
            repr: Repr::Value,
            ty: results.get(1),
        };
        failure.push(self.fit(&raised, reprs.get(1).copied().unwrap_or(Repr::Value)));
        failure.extend(
            reprs
                .iter()
                .skip(2)
                .map(|repr| super::zero(*repr).to_owned()),
        );
        failure.truncate(count);
        let list = |codes: &[String]| {
            codes
                .iter()
                .map(|code| format!("{code}, "))
                .collect::<String>()
        };
        let printed = printed.replace(
            PROTECTED,
            &format!(
                "Err(e) => {{ vm.top = {top}; {error} break '{made} ({}); }}",
                list(&failure)
            ),
        );
        let outer_d0 = if self.twin && known.is_some() {
            let d0 = self.temp();
            self.line(&format!("let {d0} = vm.resume_offset(d);"));
            Some(d0)
        } else {
            None
        };
        self.line(&format!(
            "let {made} = '{made}: {{\n{printed}({})\n}};",
            list(&codes)
        ));
        if let Some(d0) = outer_d0 {
            self.line(&format!("d = vm.sync_resumed_depth({d0});"));
        }
        let vals = types
            .into_iter()
            .zip(reprs)
            .enumerate()
            .map(|(i, (ty, repr))| Val {
                code: format!("{made}.{i}"),
                repr,
                ty,
            });
        Some(Values::List(vals.collect()))
    }

    /// The call of any value under protection; `single` when only its first result matters.
    fn call_protected(
        &mut self,
        f: &Val,
        args: Values,
        id: usize,
        suspends: bool,
        single: bool,
    ) -> Values {
        let (trust, end) = self.trust(id);
        if let (Values::List(vals), true) = (&args, single && !suspends)
            && vals.len() <= 3
        {
            let codes: String = vals
                .iter()
                .map(|val| format!("{}, ", self.value(val)))
                .collect();
            let (code, result) = (self.value(f), self.temp());
            self.stop_at_guard(id);
            let (made, r) = trusted(
                &trust,
                end,
                &format!("vm.nested_quick_protected({code}, &[{codes}])"),
            );
            self.line(&format!(
                "vm.set_depth(d);\n{made}let {result} = match {r} {{ Ok(r) => r, {PROTECTED} }};"
            ));
            return Values::List(vec![Val {
                code: result,
                repr: Repr::Value,
                ty: Ty::BOTTOM,
            }]);
        }
        let (base, n) = self.on_top(args);
        let (a, count) = (self.temp(), self.temp());
        let code = self.value(f);
        self.stop_at_guard(id);
        self.line(&format!(
            "let {a} = Args {{ base: {base}, n: {n} }};\nvm.set_depth(d);"
        ));
        let outcome = match suspends {
            true => {
                let d0 = self.temp();
                self.line(&format!("let {d0} = vm.resume_offset(d);\n{trust}drop(vm);\nlet r = async_rt::nested_protected(&cx, {code}, {a}).await;\ncell = cx.cell();\nvm = cell.borrow_mut();\nd = vm.sync_resumed_depth({d0});\n{end}"));
                "r".to_owned()
            }
            false => {
                let (made, r) = trusted(&trust, end, &format!("vm.nested_protected({code}, {a})"));
                self.text.body.push_str(&made);
                r
            }
        };
        self.line(&format!(
            "let {count} = match {outcome} {{ Ok(r) => r, {PROTECTED} }};"
        ));
        Values::Stack {
            base: format!("{a}.base"),
            n: count,
        }
    }

    /// Calls one of a few known functions: which one, their numbers tell.
    fn call_one_of(
        &mut self,
        f: &Val,
        args: &Values,
        id: usize,
        site: &str,
        wanted: Wanted,
        results: &Many,
    ) -> Option<Values> {
        let functions: Vec<FuncId> =
            f.ty.functions()
                .iter()
                .map_while(|f| f.checked_sub(FUNCTION).filter(|f| *f < FUNCTION))
                .map(|f| f as FuncId)
                .collect();
        let Values::List(vals) = args else {
            return None;
        };
        let count = results
            .exact()
            .filter(|k| *k <= 4)
            .map(|k| k.min(wanted.most))?;
        let all =
            functions.len() == f.ty.functions().len() && (2..=CHOICES).contains(&functions.len());
        if !all || f.ty.has(TABLE | ty::USER) || (self.twin && self.plan.suspends(self.flow, id)) {
            return None;
        }
        self.text.vm = true;
        let code = self.value(f);
        if !f.ty.only(FUNC) {
            self.text.throws = true;
            self.line(&format!(
                "if !{code}.is_func() {{ return Err(vm.not_callable({code}, {site})); }}"
            ));
        }
        let types: Vec<Ty> = (0..count).map(|i| results.get(i)).collect();
        let reprs: Vec<Repr> = types.iter().map(Repr::of).collect();
        let name = self.temp();
        let slots = self.slots;
        self.line(&format!(
            "let {name} = match vm.funcs[{code}.at()].proto {{"
        ));
        for g in functions {
            self.line(&format!("{g} => {{"));
            let args = Values::List(vals.clone());
            let given = self.call_function(g, f, args, site, results, Some(Step::Value(id)));
            let vals = self.first_of(given, count);
            let codes: Vec<String> = vals
                .iter()
                .zip(&reprs)
                .map(|(val, repr)| self.fit(val, *repr))
                .collect();
            self.line(&format!(
                "({})\n}}",
                codes
                    .iter()
                    .map(|code| format!("{code}, "))
                    .collect::<String>()
            ));
            self.slots = slots;
        }
        self.line("_ => unreachable!(\"a function the types do not name\"),\n};");
        let vals = types
            .into_iter()
            .zip(reprs)
            .enumerate()
            .map(|(i, (ty, repr))| Val {
                code: format!("{name}.{i}"),
                repr,
                ty,
            });
        Some(Values::List(vals.collect()))
    }

    /// A function's call of itself in tail position: its body again, with other arguments.
    fn repeat(&mut self, callee: &Val, args: &[Val]) -> Values {
        self.text.repeats = true;
        let params = self.flow.hir.funcs[self.cur].params.clone();
        // What it captured stays; parameters and locals from this round must not linger into the next.
        let ups = self.plan.funcs[self.cur].ups.len();
        let others = self.scope[ups..].to_vec();
        let nil = self.nil();
        let mut codes: Vec<String> = params
            .iter()
            .enumerate()
            .map(|(i, p)| self.fit(args.get(i).unwrap_or(&nil), self.plan.vars[*p].repr))
            .collect();
        let mut places: Vec<String> = params.iter().map(|p| format!("p{p}")).collect();
        let update_me = self.needs_self(self.cur) && callee.code != "me";
        if update_me {
            places.push("me".to_owned());
            codes.push(self.value(callee));
        }
        if !codes.is_empty() {
            self.line(&format!(
                "({},) = ({},);",
                places.join(", "),
                codes.join(", ")
            ));
        }
        if update_me && let Some(slot) = self.self_slot {
            self.text.vm = true;
            self.line(&format!("vm.stack[fp + {slot}] = me;"));
        }
        if self.plan.lexical {
            let roots = &self.plan.funcs[self.cur].root_of;
            let slots: Vec<usize> = others
                .iter()
                .filter_map(|var| roots.get(var).copied())
                .chain(self.base_slots..self.slots)
                .collect();
            for slot in slots {
                self.text.vm = true;
                self.line(&format!("vm.stack[fp + {slot}] = NIL;"));
            }
        } else if self.minds_slots() {
            self.linger(&others);
            if self.slots > self.base_slots {
                self.lingering.insert(self.cur);
            }
        }
        self.line("continue 'tail;");
        let results = self.plan.funcs[self.cur].ret.clone();
        match results {
            Some(Ret::Fixed(_)) => Values::List(Vec::new()),
            _ => Values::Stack {
                base: "0".to_owned(),
                n: "0".to_owned(),
            },
        }
    }

    /// Calls through the function's value: arguments and results on the stack.
    fn call_dynamic(
        &mut self,
        f: &Val,
        args: Values,
        id: usize,
        site: &str,
        wanted: Wanted,
        results: &Many,
    ) -> Values {
        self.text.vm = true;
        self.text.depth = true;
        let functions =
            f.ty.functions()
                .iter()
                .filter_map(|f| f.checked_sub(FUNCTION).filter(|f| *f < FUNCTION));
        self.by_value.extend(functions.map(|f| f as FuncId));
        let suspends = self.twin && self.plan.suspends(self.flow, id);
        if let (Values::List(vals), true) = (
            &args,
            wanted.most <= 1
                && !suspends
                && !(self.in_tail && self.plan.leaves(self.flow, id))
                && f.ty.functions().iter().any(|f| *f < BUILTIN),
        ) && vals.len() <= 3
        {
            let n = vals.len();
            let mut codes: Vec<String> = vals.iter().map(|v| self.value(v)).collect();
            codes.resize(3, "NIL".to_owned());
            let code = self.value(f);
            let recorded = self.records(id);
            let trace_exit = self.enter_any(f, id, site, recorded);
            self.trace_host_site(f, id, site, &code, recorded);
            self.pass_depth(&code);
            self.clear_dynamic_tail(f, id, &code);
            let fails = self.fails_at(site);
            let ty = results.get(0);
            let quick = match self.is_strange(id) {
                true => "quick_any",
                false => "quick",
            };
            let call = format!("vm.{quick}({code}, {}, {n}){fails}", codes.join(", "));
            let given = match self.plan.leaves(self.flow, id) && !self.in_tail {
                false => self.bind_value(&call, ty),
                true => self.bind(&call, Repr::Value, ty),
            };
            self.leave(trace_exit);
            let given = self.ask_first(id, vec![given]);
            return Values::List(given);
        }
        let library =
            f.ty.single()
                .and_then(|f| f.checked_sub(BUILTIN))
                .and_then(|f| lib::describe(Value::func(f)));
        let recorded = self.records(id);
        if suspends && library == Some(("coroutine", "yield")) {
            if recorded {
                self.text.vm = true;
                self.line(&format!("vm.trace_here({site});"));
            }
            return self.pause(args, site, results);
        }
        let (base, n) = self.on_top(args);
        let a = self.temp();
        self.line(&format!("let {a} = Args {{ base: {base}, n: {n} }};"));
        let named = f.ty.single().filter(|f| *f >= BUILTIN);
        let trace_exit = self.enter_any(f, id, site, recorded);
        let code = self.value(f);
        self.trace_host_site(f, id, site, &code, recorded);
        self.pass_depth(&code);
        self.clear_dynamic_tail(f, id, &code);
        if self.flow.host_calls.contains(&id) {
            self.text.pending = true;
        }
        let count = self.temp();
        let fails = self.fails_at(site);
        let any = if self.is_strange(id) { "_any" } else { "" };
        // The library calls what it is given, which compiled code knows as well as whom it calls itself.
        let (trust, end) = match named {
            Some(_) => self.trust(id),
            None => (String::new(), ""),
        };
        if suspends {
            let d0 = self.temp();
            let call = match library {
                Some(("_G", "pcall")) if f.ty.only(FUNC) => format!("pcall(&cx, {a})"),
                _ => format!("call{any}(&cx, {code}, {a})"),
            };
            self.line(&format!("let {d0} = vm.resume_offset(d);\n{trust}drop(vm);\nlet r = async_rt::{call}.await;\ncell = cx.cell();\nvm = cell.borrow_mut();\nd = vm.sync_resumed_depth({d0});\n{end}let {count} = r{fails};"));
        } else if self.twin && library == Some(("", "wrap")) {
            self.line(&format!("{trust}drop(vm);\nlet r = async_rt::call_wrapped(&cx, {code}, {a});\ncell = cx.cell();\nvm = cell.borrow_mut();\n{end}let {count} = r{fails};\nvm.top = {a}.base;"));
        } else if let (Some(function), true) = (
            f.ty.single().and_then(|f| f.checked_sub(BUILTIN)),
            f.ty.only(FUNC),
        ) {
            let call = if lib::is_resumable(Value::func(function)) {
                format!("(const {{ lib::entry({function}) }})(&mut *vm, {code}, {a})")
            } else {
                format!("vm.with_c(|vm| (const {{ lib::entry({function}) }})(vm, {code}, {a}))")
            };
            let (made, r) = trusted(&trust, end, &call);
            self.line(&format!(
                "vm.top = {a}.base + {a}.n;\n{made}let {count} = {r}{fails};\nvm.top = {a}.base;"
            ));
        } else {
            self.line(&format!("let {count} = vm.call{any}({code}, {a}){fails};"));
        }
        self.leave(trace_exit);
        if catches(&f.ty) && self.is_collecting(id) {
            // As after a protected call in sight.
            let poll = self.polling("");
            self.line(&format!(
                "vm.top = {a}.base + {count};\n{poll}\nvm.top = {a}.base;"
            ));
        }
        if !self.in_tail || matches!(self.plan.funcs[self.cur].ret, Some(Ret::Fixed(_))) {
            let (base, n) = (format!("{a}.base"), count.clone());
            self.ask(id, &Values::Stack { base, n });
        }
        self.given(&format!("{a}.base"), &count, results)
    }

    // --- the record of calls --------------------------------------------------------------------------------

    /// Whether the program keeps the calls it is in.
    pub(super) fn traced(&self) -> bool {
        self.flow.traced || self.options.trace
    }

    /// Whether it keeps a call: any, or only those strangers may run in, who may ask for all that are under way.
    pub(super) fn records(&self, id: usize) -> bool {
        self.traced() || self.flow.strangers.is_some() && self.plan.asks(self.flow, id)
    }

    /// Tells the runtime that compiled code knows whom an operation calls, and whether the calls it leads to are recorded:
    /// from there, or in the coroutine it makes.
    pub(super) fn vouching(&self, id: usize) -> &'static str {
        if self.records(id) || self.plan.begins_record(id) {
            "vm.vouch();"
        } else {
            "vm.hush();"
        }
    }

    /// What is printed before and after an operation the runtime need not look at: nothing if it must.
    fn trust(&self, id: usize) -> (String, &'static str) {
        match self.plan.vouches(self.flow, id) {
            true => (format!("{}\n", self.vouching(id)), "vm.doubt();\n"),
            false => (String::new(), ""),
        }
    }

    fn enter(&mut self, f: &Val, site: &str, recorded: bool) -> TraceExit {
        if !recorded {
            return TraceExit::None;
        }
        self.text.vm = true;
        let code = self.value(f);
        if let Some((site, _)) = &self.protecting {
            self.line(&format!("vm.trace_unnamed({code}, {site});"));
            return TraceExit::Always;
        }
        if !self.in_tail {
            self.line(&format!("vm.trace_call({code}, {site});"));
            return TraceExit::Always;
        }
        let single = f.ty.single();
        if single.is_some_and(|function| (FUNCTION..BUILTIN).contains(&function)) {
            self.line(&format!("vm.trace_tail({code});"));
            return TraceExit::None;
        }
        if let Some(idx) = single.and_then(|function| function.checked_sub(BUILTIN))
            && idx < ty::HOST - BUILTIN
        {
            let builtin = Value::func(idx);
            if lib::describe(builtin) == Some(("coroutine", "yield")) {
                self.line(&format!("vm.trace_here({site});"));
                return TraceExit::None;
            }
            if lib::replaces_tail_frame(builtin) {
                self.line(&format!("vm.trace_tail({code});"));
                return TraceExit::None;
            }
            self.line(&format!("vm.trace_call({code}, {site});"));
            return TraceExit::Always;
        }
        let pop = self.temp();
        self.line(&format!("let {pop} = vm.trace_last({code}, {site});"));
        TraceExit::When(pop)
    }

    /// The same for a value of which only the runtime may know what it calls.
    fn enter_any(&mut self, f: &Val, id: usize, site: &str, recorded: bool) -> TraceExit {
        if !recorded {
            return TraceExit::None;
        }
        if self.in_tail && (self.flow.is_untold(id) || f.ty.single().is_none() || f.ty.has(!FUNC)) {
            self.text.vm = true;
            let code = self.value(f);
            let pop = self.temp();
            self.line(&format!("let {pop} = vm.trace_last({code}, {site});"));
            return TraceExit::When(pop);
        }
        self.enter(f, site, true)
    }

    fn leave(&mut self, exit: TraceExit) {
        match exit {
            TraceExit::None => {}
            TraceExit::Always => self.line("vm.trace_return();"),
            TraceExit::When(pop) => self.line(&format!("if {pop} {{ vm.trace_return(); }}")),
        }
    }

    /// The same for the function a protected call hands to the runtime.
    fn stop_at_guard(&mut self, id: usize) {
        if let Some((site, recorded)) = self.protecting.clone()
            && (recorded || self.flow.host_calls.contains(&id))
        {
            self.text.vm = true;
            self.line(&format!("vm.trace_here({site});"));
        }
    }

    /// Records the call site for host callbacks (`Vm::call` error prefixes) when call tracing is off,
    /// skipping tail calls whose callee replaces the caller frame (such as tail `pcall`).
    fn trace_host_site(&mut self, f: &Val, id: usize, site: &str, code: &str, recorded: bool) {
        if recorded || !self.flow.host_calls.contains(&id) {
            return;
        }
        self.text.pending = true;
        if !self.in_tail {
            self.line(&format!("vm.trace_here({site});"));
            return;
        }
        match self.tail_release(&f.ty, id) {
            TailRelease::Never => self.line(&format!("vm.trace_here({site});")),
            TailRelease::Always => {}
            TailRelease::Ask => self.line(&format!(
                "if !vm.releases_tail({code}) {{ vm.trace_here({site}); }}"
            )),
        }
    }

    /// Clears this frame before a dynamic tail call when its target replaces the caller's frame.
    fn clear_dynamic_tail(&mut self, f: &Val, id: usize, code: &str) {
        if !self.in_tail {
            return;
        }
        match self.tail_release(&f.ty, id) {
            TailRelease::Never => {}
            TailRelease::Always => self.clear_tail(None),
            TailRelease::Ask => self.clear_tail(Some(code)),
        }
    }

    fn tail_release(&self, ty: &Ty, id: usize) -> TailRelease {
        if ty.has(TABLE | ty::USER) || self.flow.is_untold(id) {
            return TailRelease::Ask;
        }
        if ty.has(FUNC) && ty.functions().is_empty() {
            return TailRelease::Ask;
        }
        let mut releases = false;
        let mut keeps = false;
        for &function in ty.functions() {
            if function >= ty::HOST {
                return TailRelease::Ask;
            }
            let does = match function.checked_sub(BUILTIN) {
                Some(index) => lib::releases_tail(Value::func(index)),
                None => true,
            };
            releases |= does;
            keeps |= !does;
        }
        match (releases, keeps) {
            (true, false) => TailRelease::Always,
            (true, true) => TailRelease::Ask,
            (false, _) => TailRelease::Never,
        }
    }

    /// Tells a function called through its value how deep it is: its entry adds a call, too much for a tail call.
    fn pass_depth(&mut self, callee: &str) {
        self.line(&if self.in_tail {
            format!("vm.set_tail_depth({callee}, d, {MARK}d{END});")
        } else {
            "vm.set_depth(d);".to_owned()
        });
    }

    /// Results on the stack, taken off it when their number is known and small.
    fn given(&mut self, base: &str, n: &str, results: &Many) -> Values {
        let Some(k) = results.exact().filter(|k| *k <= 4) else {
            return Values::Stack {
                base: base.to_owned(),
                n: n.to_owned(),
            };
        };
        let vals = self.first_of(
            Values::Stack {
                base: base.to_owned(),
                n: n.to_owned(),
            },
            k,
        );
        let typed = vals.into_iter().enumerate().map(|(i, val)| {
            self.refine(Val {
                ty: results.get(i),
                ..val
            })
        });
        Values::List(typed.collect())
    }

    /// Whether a call may be of anybody: the runtime must look whom it calls with what.
    fn is_strange(&self, id: usize) -> bool {
        let strangers = self.flow.strangers.as_ref();
        strangers.is_some_and(|s| s.meetings.contains(&id))
    }

    /// Calls a function value that is always the same compiled function.
    pub(super) fn call_known(&mut self, f: &Val, args: Vec<Val>, site: &str, step: Step) -> Values {
        let Some(function) =
            f.ty.functions()
                .first()
                .and_then(|f| f.checked_sub(FUNCTION))
        else {
            unreachable!("a compiled function");
        };
        self.call_function(
            function as FuncId,
            f,
            Values::List(args),
            site,
            &Many::any(Ty::BOTTOM),
            Some(step),
        )
    }

    /// Calls a known function with typed arguments. `step`: what the call is of the function being printed, which must be
    /// left if the other one was.
    fn call_function(
        &mut self,
        f: FuncId,
        callee: &Val,
        args: Values,
        site: &str,
        results: &Many,
        step: Option<Step>,
    ) -> Values {
        let func = &self.flow.hir.funcs[f];
        let count = func.params.len();
        let reprs: Vec<Repr> = func
            .params
            .iter()
            .map(|p| self.plan.vars[*p].repr)
            .collect();
        let mut codes = Vec::new();
        if self.needs_self(f) {
            codes.push(self.value(callee));
        }
        // Arguments beyond the parameters stay on the stack, below what the function itself puts there.
        let mut extra = None;
        match args {
            Values::List(vals) => {
                for (i, repr) in reprs.iter().enumerate() {
                    let nil = self.nil();
                    codes.push(self.fit(vals.get(i).unwrap_or(&nil), *repr));
                }
                if func.vararg {
                    let rest = vals.into_iter().skip(count).collect();
                    let (base, n) = self.on_stack(Values::List(rest));
                    extra = Some((base, n));
                }
            }
            Values::Stack { .. } | Values::Varargs { .. } => {
                let (base, n) = match args {
                    Values::Varargs { .. } if self.plan.lexical => self.on_top(args),
                    Values::Stack { base, n } | Values::Varargs { base, n } => (base, n),
                    Values::List(_) => unreachable!(),
                };
                self.text.vm = true;
                let a = self.temp();
                self.line(&format!("let {a} = Args {{ base: {base}, n: {n} }};"));
                for (i, repr) in reprs.iter().enumerate() {
                    let ty = &self.plan.vars[func.params[i]].ty;
                    let code = self.decode(&format!("vm.arg({a}, {i})"), *repr, ty);
                    codes.push(self.bind(&code, *repr, Ty::BOTTOM).code);
                }
                if func.vararg {
                    extra = Some((
                        format!("{a}.base + {a}.n.min({count})"),
                        format!("{a}.n - {a}.n.min({count})"),
                    ));
                }
            }
        }
        let top = extra.map(|(base, n)| {
            self.text.vm = true;
            let (va, top) = (self.temp(), self.temp());
            let fails = self.fails();
            self.line(&format!("let {va} = Args {{ base: {base}, n: {n} }};\nlet {top} = vm.top;\nvm.top = {top}.max({va}.base + {va}.n);\nvm.reserve(0){fails};"));
            codes.push(va.clone());
            (va, top)
        });
        let ret = self.plan.funcs[f].ret.clone();
        let base = (ret == Some(Ret::Stack)).then(|| {
            self.text.vm = true;
            self.bind("vm.top", Repr::Value, Ty::BOTTOM).code
        });
        // `bind` printed the wrong type for a stack position: it is a count.
        if let Some(base) = &base {
            let wrong = format!("let {base}: Value = vm.top;");
            let at = self.text.body.rfind(&wrong).expect("printed just now");
            self.text
                .body
                .replace_range(at..at + wrong.len(), &format!("let {base} = vm.top;"));
        }
        let recorded = match step {
            Some(Step::Value(id) | Step::Lookup(id) | Step::Store(id, _)) => self.records(id),
            None => self
                .protecting
                .as_ref()
                .map_or_else(|| self.traced(), |&(_, rec)| rec),
        };
        let step = step.filter(|_| self.plan.funcs[f].exits && !self.in_tail);
        let args: String = codes.iter().map(|code| format!("{code}, ")).collect();
        let name = self.temp();
        let trace_exit = self.enter(callee, site, recorded);
        self.clear_tail(None);
        if self.checks_depth(f) && self.text.recursion.is_none() && !site.is_empty() {
            self.text.recursion = Some(site.to_owned());
        }
        if self.twin && self.plan.funcs[f].twin {
            let step = (step, recorded);
            self.await_function(f, &codes, site, &name, step, base.as_deref());
        } else {
            self.text.calls.push(f);
            let (kind, q, site) = if self.in_tail {
                ('t', 'Q', "")
            } else {
                ('c', 'q', site)
            };
            match self.protecting.is_some() {
                true => self.line(&format!("let {name} = match {MARK}r{f}{END}{MARK}{kind}{f}{END}{args}){MARK}e{f}{END} {{ Ok(r) => r, {PROTECTED} }};")),
                false if step.is_some() => {
                    self.line(&format!("let r = {MARK}{kind}{f}{END}{args});"));
                    self.take_or_leave(f, &name, site, (step, recorded), base.as_deref());
                }
                false => self.line(&format!("let {name} = {MARK}{kind}{f}{END}{args}){MARK}{q}{f},{site}{END};")),
            }
        }
        self.leave(trace_exit);
        if let Some((_, top)) = top {
            self.line(&format!("vm.top = {top};"));
        }
        match (ret, base) {
            (_, Some(base)) => self.given(&base, &name, results),
            (Some(Ret::Fixed(reprs)), _) => {
                let one = reprs.len() == 1;
                let vals = reprs.iter().enumerate().map(|(i, repr)| Val {
                    code: if one {
                        name.clone()
                    } else {
                        format!("{name}.{i}")
                    },
                    repr: *repr,
                    ty: if i < results.vals.len() {
                        results.get(i)
                    } else {
                        self.place(self.flow.infos[f].results[i]).clone()
                    },
                });
                Values::List(vals.collect())
            }
            _ => Values::List(Vec::new()),
        }
    }

    /// Takes what a function gave that may have been left: then the one being printed is left, too, and so it is if
    /// strangers changed what it relies on itself. `recorded`: the call is among those under way. `base` is where results
    /// on the stack are.
    fn take_or_leave(
        &mut self,
        f: FuncId,
        name: &str,
        site: &str,
        (step, recorded): (Option<Step>, bool),
        base: Option<&str>,
    ) {
        let Some(step) = step else {
            return;
        };
        self.asked = Some(step);
        let results = match (&self.plan.funcs[f].ret, base) {
            (_, Some(base)) => format!("Ok(Args {{ base: {base}, n: r }})"),
            (Some(Ret::Fixed(reprs)), _) => {
                let one = reprs.len() == 1;
                let codes = reprs.iter().enumerate().map(|(i, repr)| match one {
                    true => self.encode("r", *repr),
                    false => self.encode(&format!("r.{i}"), *repr),
                });
                format!("vm.args(&[{}])", codes.collect::<Vec<_>>().join(", "))
            }
            _ => "vm.args(&[])".to_owned(),
        };
        let note = if self.has_xpcall {
            "vm.note_err_depth(d + CALL as u64); "
        } else {
            ""
        };
        let given = format!(
            "match r {{ Ok(r) => {results}, Err(e) => {{ {note}vm.given(e).map_err(|e| vm.at(e, {site})) }} }}"
        );
        let left = self.leave_with(step, &given, recorded);
        self.line(&format!(
            "let {name} = match {MARK}r{f}{END}r{MARK}e{f}{END} {{\nOk(r) if !vm.leaves({}) => r,\nr => {{\n{left}\n}}\n}};",
            self.cur
        ));
    }

    fn await_function(
        &mut self,
        f: FuncId,
        codes: &[String],
        site: &str,
        name: &str,
        (step, recorded): (Option<Step>, bool),
        base: Option<&str>,
    ) {
        // The arguments are read before the state is given up.
        let names: Vec<String> = codes
            .iter()
            .map(|code| {
                let arg = self.temp();
                self.line(&format!("let {arg} = {code};"));
                format!("{arg}, ")
            })
            .collect();
        self.text.depth = true;
        self.text.throws = true;
        let kind = if self.in_tail { 'A' } else { 'a' };
        let call = format!("{MARK}{kind}{f}{END}{})", names.concat());
        let site = if self.in_tail { "" } else { site };
        let d0 = self.temp();
        let given_back =
            format!("cell = cx.cell();\nvm = cell.borrow_mut();\nd = vm.sync_resumed_depth({d0});");
        self.line(&format!("let {d0} = vm.resume_offset(d);"));
        if self.plan.funcs[f].recursive {
            // On a cycle of calls no code can be a part of its caller's.
            let (boxed, code) = (self.temp(), self.temp());
            self.line(&format!(
                "let {boxed} = Box::pin({call});\nlet {code} = vm.count_code({f}, size_of_val(&*{boxed}))?;\ndrop(vm);\nlet r = {boxed}.await;\n{given_back}\nvm.drop_code({code});"
            ));
        } else {
            self.line(&format!("drop(vm);\nlet r = {call}.await;\n{given_back}"));
        }
        let w = if self.in_tail { 'W' } else { 'w' };
        match self.protecting.is_some() {
            true => self.line(&format!(
                "let {name} = match {MARK}R{f}{END}r{MARK}E{f}{END} {{ Ok(r) => r, {PROTECTED} }};"
            )),
            false if step.is_some() => self.take_or_leave(f, name, site, (step, recorded), base),
            false => self.line(&format!("let {name} = r{MARK}{w}{f},{site}{END};")),
        }
    }

    // --- loading --------------------------------------------------------------------------------------------

    /// Calls whose work was done by the compiler.
    fn loader(
        &mut self,
        (library, name): (&str, &str),
        e: &Expr,
        callee: &Expr,
        args: &[Expr],
        site: &str,
        wanted: Wanted,
    ) -> Option<Values> {
        const SPECIAL: [(&str, &str); 9] = [
            ("_G", "require"),
            ("_G", "load"),
            ("_G", "loadstring"),
            ("_G", "dofile"),
            ("_G", "loadfile"),
            ("_G", "module"),
            ("_G", "setfenv"),
            ("_G", "getfenv"),
            ("debug", "getinfo"),
        ];
        if self.flow.is_untold(e.id) {
            // Only the run can tell what it asks for.
            return None;
        }
        let first = args.first().map(|a| self.ty(a).clone()).unwrap_or(Ty::NIL);
        let known = SPECIAL.contains(&(library, name))
            && match name {
                "require" => self.own_module(&first).is_some(),
                "load" | "loadstring" => first.has(STR | NUM),
                "dofile" | "loadfile" => self.flow.files.contains_key(&e.id),
                // The calling function itself, which no record of calls is needed for.
                "getinfo" => first.only(NUM) && first.num.constant() == Some(1.0),
                "module" => true,
                _ => !first.has(FUNC),
            };
        if !known {
            return None;
        }
        if self.ty(callee).only(FUNC) {
            self.effect(callee);
        } else {
            let called = self.expr(callee);
            let called = self.value(&called);
            (self.text.vm, self.text.throws) = (true, true);
            self.line(&format!(
                "if !{called}.is_func() {{ return Err(vm.not_callable({called}, {site})); }}"
            ));
        }
        match name {
            "require" => {
                args.iter().for_each(|a| self.effect(a));
                self.require(e, &first, wanted.tail)
            }
            "load" | "loadstring" => Some(self.load(e, args, &first, site, wanted)),
            "dofile" | "loadfile" => {
                let files = self.flow.files.get(&e.id)?.clone();
                let &[(_, f)] = &files[..] else {
                    let ids: Vec<_> = files
                        .iter()
                        .map(|(name, f)| (name.clone(), Some(Ok(*f))))
                        .collect();
                    let choice = self.one_of(&ids, args, site, wanted, Some(name == "loadfile"));
                    if name == "loadfile" {
                        return Some(self.function_or_message(choice, wanted));
                    }
                    let [f, message] = choice;
                    self.text.throws = true;
                    let tail = wanted.tail;
                    self.line(&format!(
                        "if {} == NIL {{\nreturn Err(vm.fail_value({site}, {}, {tail}));\n}}",
                        f.code, message.code
                    ));
                    let results = self.flow.many.get(&e.id).cloned().unwrap_or_default();
                    let (base, count) = (self.temp(), self.temp());
                    self.text.depth = true;
                    self.in_tail = wanted.tail;
                    let fails = self.fails_at(site);
                    self.in_tail = false;
                    let recorded = self.records(e.id);
                    if recorded {
                        let df = lib::function("_G", "dofile").unwrap_or(crate::rt::NIL);
                        self.line(&format!("vm.trace_call(Value({:#x}), {site});", df.0));
                    }
                    self.line(&format!(
                        "let {base} = vm.top;\nvm.set_depth(d);\nlet {count} = vm.run_compiled_dofile({}, {base}, 0){fails};",
                        f.code
                    ));
                    if recorded {
                        self.line("vm.trace_return();");
                    }
                    return Some(self.given(&base, &count, &results));
                };
                args.iter().for_each(|a| self.effect(a));
                let compile_fuel = if self.options.fuel {
                    let file_name = &files[0].0;
                    let chunk_fuel =
                        self.flow.hir.chunks[self.flow.hir.funcs[f].chunk].compile_fuel;
                    luagee_core::fuel::base_module_name(file_name.len()).saturating_add(chunk_fuel)
                } else {
                    0
                };
                if name == "loadfile" {
                    self.in_tail = wanted.tail;
                    self.check_c_depth(site);
                    self.in_tail = false;
                    if compile_fuel > 0 {
                        self.burn(compile_fuel as u32);
                    }
                    let ty = Ty::obj(FUNCTION + f as u32);
                    let function = match self.plan.constant(&ty) {
                        Some(value) => self.constant(value, &ty),
                        None => self.closure_of(f),
                    };
                    return Some(Values::List(vec![function]));
                }
                if self.can_nest_c_depth {
                    self.by_value.insert(f);
                    let ty = Ty::obj(FUNCTION + f as u32);
                    let function = match self.plan.constant(&ty) {
                        Some(value) => self.constant(value, &ty),
                        None => self.closure_of(f),
                    };
                    let results = self.flow.many.get(&e.id).cloned().unwrap_or_default();
                    let (base, count) = (self.temp(), self.temp());
                    self.text.vm = true;
                    self.text.depth = true;
                    self.in_tail = wanted.tail;
                    let fails = self.fails_at(site);
                    self.in_tail = false;
                    let recorded = self.records(e.id);
                    if recorded {
                        let df = lib::function("_G", "dofile").unwrap_or(crate::rt::NIL);
                        self.line(&format!("vm.trace_call(Value({:#x}), {site});", df.0));
                    }
                    self.line(&format!(
                        "let {base} = vm.top;\nvm.set_depth(d);\nlet {count} = vm.run_compiled_dofile({}, {base}, {compile_fuel}){fails};",
                        self.value(&function)
                    ));
                    if recorded {
                        self.line("vm.trace_return();");
                    }
                    return Some(self.given(&base, &count, &results));
                }
                if compile_fuel > 0 {
                    self.burn(compile_fuel as u32);
                }
                let ty = Ty::obj(FUNCTION + f as u32);
                let function = match self.plan.constant(&ty) {
                    Some(value) => self.constant(value, &ty),
                    None => self.closure_of(f),
                };
                let results = self.flow.many.get(&e.id).cloned().unwrap_or_default();
                let step = Some(Step::Value(e.id));
                let none = Values::List(Vec::new());
                Some(self.call_function(f, &function, none, site, &results, step))
            }
            "getinfo" => {
                args.iter().for_each(|a| self.effect(a));
                self.in_tail = wanted.tail;
                self.check_c_depth(site);
                self.in_tail = false;
                self.text.vm = true;
                self.tell_class(e.id, &Ty::BOTTOM);
                let (ty, fails) = (self.ty(e).clone(), self.fails());
                Some(Values::List(vec![self.bind(
                    &format!("vm.function_info(me, {}){fails}", e.line),
                    Repr::Value,
                    ty,
                )]))
            }
            "module" => {
                let vals = self.exprs(args);
                self.text.vm = true;
                self.text.depth = true;
                self.in_tail = wanted.tail;
                let fails = self.fails_at(site);
                self.in_tail = false;
                let name = vals
                    .first()
                    .map_or("NIL".to_owned(), |name| self.value(name));
                let options: Vec<String> = vals.iter().skip(1).map(|o| self.value(o)).collect();
                let opts = options.join(", ");
                let recorded = self.records(e.id);
                if recorded {
                    let mfn = lib::function("_G", "module").unwrap_or(crate::rt::NIL);
                    self.line(&format!("vm.trace_call(Value({:#x}), {site});", mfn.0));
                }
                self.line(&format!(
                    "vm.set_depth(d);\nvm.run_compiled_module(me, {name}, &[{opts}], {site}){fails};"
                ));
                if recorded {
                    self.line("vm.trace_return();");
                }
                Some(Values::List(Vec::new()))
            }
            "setfenv" => {
                let vals = self.exprs(args);
                self.text.vm = true;
                let recorded = self.records(e.id);
                if recorded {
                    let sfn = lib::function("_G", "setfenv").unwrap_or(crate::rt::NIL);
                    self.line(&if wanted.tail {
                        format!("vm.trace_tail(Value({:#x}));", sfn.0)
                    } else {
                        format!("vm.trace_call(Value({:#x}), {site});", sfn.0)
                    });
                }
                self.in_tail = wanted.tail;
                self.check_c_depth(site);
                self.in_tail = false;
                let env = vals.get(1).map_or("NIL".to_owned(), |env| self.value(env));
                let fails = self.fails_at(site);
                let whose = whose(&first, wanted.tail);
                self.line(&format!("vm.set_globals({whose}, {env}){fails};"));
                if recorded && !wanted.tail {
                    self.line("vm.trace_return();");
                }
                Some(Values::List(vec![Val {
                    code: whose.to_owned(),
                    repr: Repr::Value,
                    ty: self.ty(e).clone(),
                }]))
            }
            _ => {
                args.iter().for_each(|a| self.effect(a));
                self.in_tail = wanted.tail;
                self.check_c_depth(site);
                self.in_tail = false;
                let ty = self.ty(e).clone();
                let val = match self.plan.constant(&ty) {
                    Some(value) => self.constant(value, &ty),
                    None => {
                        self.text.vm = true;
                        self.bind(
                            &format!(
                                "Value::table(vm.funcs[{}.at()].env)",
                                whose(&first, wanted.tail)
                            ),
                            Repr::Value,
                            ty,
                        )
                    }
                };
                Some(Values::List(vec![val]))
            }
        }
    }

    /// The function of the only module of the program that `require` may be asked for, and its fixed place if any.
    fn own_module(&self, names: &Ty) -> Option<(FuncId, Option<u32>)> {
        let name = names.one_string()?;
        if self.flow.has_preload(name) {
            return None;
        }
        let f = *self.flow.modules.get(name)?;
        Some((f, self.plan.funcs[f].index.map(|i| i as u32)))
    }

    /// A module's own code runs where it is first required (or again if `package.loaded[name]` was cleared).
    fn require(&mut self, e: &Expr, names: &Ty, in_tail: bool) -> Option<Values> {
        let (name, (f, index)) = (names.one_string()?.clone(), self.own_module(names)?);
        self.by_value.insert(f);
        if let Some(loc) = self.find_field(lib::LOADED.at(), &name) {
            self.place(loc);
        }
        self.place(self.flow.classes[lib::LOADED.at()].named);
        let key = self.key(&name);
        let ty = self.ty(e).clone();
        self.text.vm = true;
        let site = self.site_of(e.line, &[]);
        let recorded = self.records(e.id);
        if recorded {
            let req = lib::function("_G", "require").unwrap_or(crate::rt::NIL);
            self.line(&format!("vm.trace_call(Value({:#x}), {site});", req.0));
        }
        self.in_tail = in_tail;
        self.check_c_depth(&site);
        self.in_tail = false;
        if self.options.fuel {
            let name_fuel = luagee_core::fuel::base_module_name(name.len());
            self.burn(name_fuel as u32);
        }
        let loaded = self
            .bind(
                &format!("vm.get(lib::LOADED, {key})"),
                Repr::Value,
                Ty::BOTTOM,
            )
            .code;
        self.text.depth = true;
        self.in_tail = in_tail;
        let fails = self.fails_at(&site);
        self.in_tail = false;
        let load_fuel = if self.options.fuel {
            let chunk_fuel = self.flow.hir.chunks[self.flow.hir.funcs[f].chunk].compile_fuel;
            let name_fuel = luagee_core::fuel::base_module_name(name.len());
            let miss_len = luagee_core::base::format_no_preload(&name).len();
            let miss_fuel = luagee_core::fuel::copy_bytes(miss_len);
            1u64.saturating_add(name_fuel.saturating_mul(2))
                .saturating_add(miss_fuel)
                .saturating_add(chunk_fuel)
        } else {
            0
        };
        let load_call = match index {
            Some(idx) => {
                let function = Value::func(idx).0;
                format!("vm.require_own_module({key}, Value({function:#x}), {load_fuel}){fails}")
            }
            None => {
                let entries = self.entries(f);
                format!("vm.require_fresh_module({key}, {entries}, {f}, {load_fuel}){fails}")
            }
        };
        let code = format!(
            "if {loaded}.truthy() && {loaded} != lib::LOADING {{ {loaded} }} else {{\nvm.set_depth(d);\n{load_call}\n}}"
        );
        // The value itself is often known: a table the module made once.
        let val = self.bind(&code, Repr::Value, ty.clone());
        if recorded {
            self.line("vm.trace_return();");
        }
        if !in_tail {
            self.ask(e.id, &Values::List(vec![val.clone()]));
        }
        Some(Values::List(vec![
            match (!in_tail && self.flow.strangers.is_none())
                .then(|| self.plan.constant(&ty))
                .flatten()
            {
                Some(value) => self.constant(value, &ty),
                None => val,
            },
        ]))
    }

    /// The function that a loader with these arguments makes of a text, or what is wrong with that.
    fn made_of(&self, args: &[Expr], text: &Name) -> Option<Result<FuncId, String>> {
        let name = args.get(1).and_then(|a| self.ty(a).one_string());
        let chunk = name.unwrap_or(text).clone();
        self.flow.sources.get(&(chunk, text.clone())).cloned()
    }

    /// `load` of constant text: the function it is, or nil and the message.
    fn load(&mut self, e: &Expr, args: &[Expr], source: &Ty, site: &str, wanted: Wanted) -> Values {
        let texts = source_texts(source).unwrap_or_default();
        let known: Vec<_> = texts.iter().map(|text| self.made_of(args, text)).collect();
        if let ([Some(known)], true) = (&known[..], source.only(STR) || source.only(NUM)) {
            args.iter().for_each(|a| self.effect(a));
            self.in_tail = wanted.tail;
            self.check_c_depth(site);
            self.in_tail = false;
            if self.options.fuel {
                let fmt_fuel = if source.only(NUM) {
                    source
                        .num
                        .constant()
                        .map_or(0, luagee_core::number::default_format_fuel)
                } else {
                    0
                };
                let compile_fuel = fmt_fuel.saturating_add(match known {
                    Ok(f) => self.flow.hir.chunks[self.flow.hir.funcs[*f].chunk].compile_fuel,
                    Err(_) => {
                        let mut fuel = luagee_core::Fuel {
                            left: u64::MAX,
                            limit: luagee_core::Limit::FuelPerCall,
                        };
                        let _ = luagee_syntax::parse_and_check(
                            &texts[0],
                            &self.flow.hir.limits,
                            &mut fuel,
                        );
                        luagee_core::fuel::base_load_source(texts[0].len())
                            .saturating_add(u64::MAX - fuel.left)
                    }
                });
                if compile_fuel > 0 {
                    self.burn(compile_fuel as u32);
                }
            }
            return Values::List(match known {
                Ok(f) => vec![self.closure_of(*f)],
                Err(message) => vec![self.nil(), self.string(message.as_bytes())],
            });
        }
        let known: Vec<_> = texts.into_iter().zip(known).collect();
        let results = self.flow.many.get(&e.id).cloned().unwrap_or_default();
        let [f, message] = self.one_of(&known, args, site, wanted, None);
        self.function_or_message(
            [
                Val {
                    ty: results.get(0),
                    ..f
                },
                Val {
                    ty: results.get(1),
                    ..message
                },
            ],
            wanted,
        )
    }

    /// A function alone, or nil and what is wrong: as many values as that is, where their number shows.
    fn function_or_message(&mut self, [f, message]: [Val; 2], wanted: Wanted) -> Values {
        if !wanted.open && !wanted.tail {
            return Values::List(vec![f, message]);
        }
        let (a, fails) = (self.temp(), self.fails());
        self.line(&format!(
            "let {a} = vm.args(&[{}, {}]){fails};",
            f.code, message.code
        ));
        Values::Stack {
            base: format!("{a}.base"),
            n: format!("(1 + usize::from({} == NIL))", f.code),
        }
    }

    /// One of several sources or files: the first argument picks its function, or nil and what is wrong with it.
    /// `files`: the text is the name of a file, which may be none of these, and whether it is only opened.
    fn one_of(
        &mut self,
        known: &[(Name, Option<Result<FuncId, String>>)],
        args: &[Expr],
        site: &str,
        wanted: Wanted,
        files: Option<bool>,
    ) -> [Val; 2] {
        let vals = self.exprs(args);
        self.in_tail = wanted.tail;
        self.check_c_depth(site);
        self.in_tail = false;
        let given = self.value(&vals[0]);
        let given = self.bind(&given, Repr::Value, vals[0].ty.clone()).code;
        self.text.vm = true;
        if !vals[0].ty.only(STR) {
            self.in_tail = wanted.tail;
            let fails = self.fails_at(site);
            self.in_tail = false;
            self.line(&format!(
                "if !{given}.is_str() {{ Err::<(), _>(vm.not_source({given})){fails}; }}"
            ));
        }
        let choice = self.temp();
        self.line(&format!("let mut {choice} = [NIL; 2];"));
        for (text, known) in known {
            let key = self.key(text);
            let same = format!("{given} == {key}");
            self.line(&format!("if {same} {{"));
            if self.options.fuel {
                let compile_fuel = match known {
                    Some(Ok(f)) => {
                        let base = self.flow.hir.chunks[self.flow.hir.funcs[*f].chunk].compile_fuel;
                        if files.is_some() {
                            luagee_core::fuel::base_module_name(text.len()).saturating_add(base)
                        } else {
                            base
                        }
                    }
                    Some(Err(_)) if files.is_none() => {
                        let mut fuel = luagee_core::Fuel {
                            left: u64::MAX,
                            limit: luagee_core::Limit::FuelPerCall,
                        };
                        let _ =
                            luagee_syntax::parse_and_check(text, &self.flow.hir.limits, &mut fuel);
                        luagee_core::fuel::base_load_source(text.len())
                            .saturating_add(u64::MAX - fuel.left)
                    }
                    _ => 0,
                };
                if compile_fuel > 0 {
                    self.burn(compile_fuel as u32);
                }
            }
            let made = match known {
                Some(Ok(f)) => format!("[{}, NIL]", self.closure_of(*f).code),
                Some(Err(message)) => format!("[NIL, {}]", self.key(message.as_bytes())),
                None => "[NIL; 2]".to_owned(),
            };
            self.line(&format!("{choice} = {made};\n}}"));
        }
        if let Some(opening) = files {
            self.in_tail = wanted.tail;
            let fails = self.fails_at(site);
            self.in_tail = false;
            self.line(&format!(
                "if {choice} == [NIL; 2] {{ {choice}[1] = vm.no_file({given}, {opening}){fails}; }}"
            ));
        }
        let functions = known
            .iter()
            .filter_map(|(_, known)| known.as_ref()?.as_ref().ok());
        let function = functions.fold(Ty::NIL, |ty, f| ty.or(&Ty::obj(FUNCTION + *f as u32)));
        [(0, function), (1, Ty::STR.or(&Ty::NIL))].map(|(i, ty)| Val {
            code: format!("{choice}[{i}]"),
            repr: Repr::Value,
            ty,
        })
    }

    /// The function object of a chunk.
    fn closure_of(&mut self, f: FuncId) -> Val {
        let ty = Ty::obj(FUNCTION + f as u32);
        if let Some(value) = self.plan.constant(&ty) {
            return self.constant(value, &ty);
        }
        self.text.vm = true;
        self.bind(
            &format!("vm.new_func(Func::new({MARK}f{f}{END}, {f}))"),
            Repr::Value,
            ty,
        )
    }
}

/// The variable of the function a level of `getfenv` and `setfenv` names.
fn whose(level: &Ty, tail: bool) -> &'static str {
    if tail || (level.num.constant() == Some(2.0) && !level.has(NIL)) {
        "caller"
    } else {
        "me"
    }
}

/// Whether a function may be one that gives errors as values.
fn catches(f: &Ty) -> bool {
    let named = |f: &u32| lib::describe(Value::func(f.checked_sub(BUILTIN)?));
    let mut names = f.functions().iter().filter_map(named);
    names.any(|(_, name)| matches!(name, "pcall" | "xpcall"))
}

/// An operation between what goes before and after it, and the code of its outcome.
fn trusted(trust: &str, end: &str, operation: &str) -> (String, String) {
    if trust.is_empty() {
        return (String::new(), operation.to_owned());
    }
    (
        format!("{trust}let r = {operation};\n{end}"),
        "r".to_owned(),
    )
}
