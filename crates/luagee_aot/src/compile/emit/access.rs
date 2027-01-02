//! Tables: how fields are read and written, and what metatables lead to.
//!
//! The types say which metatables a table can have and what `__index` they hold, so a lookup that leaves the table
//! goes straight to where the field is, or nowhere when no table on the way has it. Table 0 is empty: reading through
//! a metatable or an `__index` that is not there gives nil without a test.

use super::super::flow::{ClassId, GLOBALS};
use super::super::hir::{Expr, Field, Kind, Name};
use super::super::plan::Repr;
use super::super::ty::{self, FUNCTION, NIL, NUM, Obj, STR, TABLE, Ty};
use super::effects::is_key;
use super::{Emit, Val, Values, is_constant};
use crate::rt::lib::{BUFFER_META, STRING_META};
use crate::rt::{Value, build};

/// Where the `__index` of some metatables leads.
pub(super) struct Beyond {
    pub metas: Ty,
    pub handler: Ty,
    /// Every table has a metatable, and that has an `__index`.
    sure: bool,
}

/// How many tables a lookup is followed through in line.
const DEPTH: usize = 2;
/// More tables than any program's classes inherit through.
const DEEPEST: usize = 24;
/// A constructor with this many fields, those of the constructors in it included, is data.
const DATA: usize = 12;
/// The most names a computed key is compared with.
const CASES: usize = 8;

impl Emit<'_, '_> {
    /// Whether some table of a type may have a metatable.
    pub(super) fn has_metas(&self, ty: &Ty) -> bool {
        self.flow
            .classes_of(ty)
            .iter()
            .any(|c| !self.metas(*c).is_bottom())
    }

    fn metas(&self, c: ClassId) -> Ty {
        self.place(self.flow.classes[c].meta).without(NIL)
    }

    /// The slot of a constant field, when all tables of a type have it in one; `Some(None)` is a field none has.
    pub(super) fn slot(&self, ty: &Ty, name: &[u8]) -> Option<Option<usize>> {
        let mut slot = None;
        for c in self.flow.classes_of(ty) {
            let slots = self.plan.classes[c].slots.as_ref()?;
            match (slot, slots.get(name).copied()) {
                (Some(a), Some(b)) if a != b => return None,
                // A write under some computed name may have put it among the hash entries.
                (_, None) if self.flow.classes[c].dynamic => return None,
                (known, found) => slot = known.or(found),
            }
        }
        Some(slot)
    }

    /// Where a constructor puts a field among the hash entries.
    fn hint(&self, ty: &Ty, name: &[u8]) -> usize {
        let Some(&c) = self.flow.classes_of(ty).first() else {
            return 0;
        };
        let live = self.flow.classes[c]
            .fields
            .iter()
            .filter(|(_, loc)| !self.flow.locs[*loc].ty.is_bottom());
        live.map(|(n, _)| n)
            .position(|n| &n[..] == name)
            .unwrap_or(0)
    }

    /// Where a field of the globals' table is, when that is a static value; `Err` when an object may be that table or
    /// another, and only the general operation can tell.
    fn static_field(&self, ty: &Ty, name: &[u8]) -> Result<Option<usize>, ()> {
        let Some(slot) = self
            .plan
            .globals
            .get(name)
            .filter(|_| self.flow.classes_of(ty).contains(&GLOBALS))
        else {
            return Ok(None);
        };
        if self.flow.classes_of(ty).len() == 1 {
            Ok(Some(*slot))
        } else {
            Err(())
        }
    }

    /// Reads a table's own value under a key: the code of a [`Value`].
    pub(super) fn get_own(&mut self, o: &Val, key: &Val) -> String {
        let t = &o.code;
        if self.flow.may_be_strange(&o.ty) {
            // It may be one of the program's own, with its fields wherever they are.
            return format!("vm.get({t}, {})", self.value(key));
        }
        if let Some(name) = key.ty.one_string() {
            match self.static_field(&o.ty, name) {
                Ok(Some(slot)) if o.ty.has(NIL) => {
                    return format!("if {t}.at() != 0 {{ vm.s[{slot}] }} else {{ NIL }}");
                }
                Ok(Some(slot)) => return format!("vm.s[{slot}]"),
                Err(()) => return format!("vm.get({t}, {})", key.code),
                Ok(None) => {}
            }
            return match self.slot(&o.ty, name) {
                Some(Some(slot)) => {
                    format!("vm.tables[{t}.at()].{}", self.slot_place(&o.ty, slot))
                }
                Some(None) => "NIL".to_owned(),
                // The constant, not what was computed: equal long strings may be different values.
                None => format!(
                    "vm.tables[{t}.at()].field({}, {}, vm.seed)",
                    self.key(name),
                    self.hint(&o.ty, name)
                ),
            };
        }
        if let Some(names) = key
            .ty
            .strings()
            .filter(|names| key.ty.only(STR | NIL) && names.len() <= CASES)
        {
            // One of a few names that all have a slot, or are never there; equal long strings may be different values.
            let slot = |name: &Name| {
                self.slot(&o.ty, name)
                    .filter(|_| name.len() <= crate::rt::INTERNED)
            };
            let slots: Option<Vec<_>> = names
                .iter()
                .map(|name| Some((name.clone(), slot(name)?)))
                .collect();
            if let Some(slots) = slots {
                let held: Vec<_> = slots
                    .into_iter()
                    .filter_map(|(name, slot)| {
                        Some((self.key(&name), self.slot_place(&o.ty, slot?)))
                    })
                    .collect();
                let cases: String = held
                    .iter()
                    .map(|(name, place)| format!("{name} => vm.tables[{t}.at()].{place}, "))
                    .collect();
                return format!("match {} {{ {cases}_ => NIL }}", self.value(key));
            }
        }
        match key.ty.only(NUM) {
            true if key.is_int() => format!(
                "vm.tables[{t}.at()].get_int({}, vm.seed)",
                self.to(key, Repr::Int)
            ),
            true => format!(
                "vm.tables[{t}.at()].get_num({}, vm.seed)",
                self.to(key, Repr::Float)
            ),
            false if key.ty.has(NUM) => format!("vm.get({t}, {})", self.value(key)),
            false => format!("{}.0", self.find_entry(t, key)),
        }
    }

    /// Looks for a key that is no number: code for its value and its place among the hash entries.
    fn find_entry(&self, t: &str, key: &Val) -> String {
        let key_code = self.value(key);
        match key.ty.has(STR) {
            true => format!("vm.get_entry({t}, {key_code})"),
            false => format!("vm.tables[{t}.at()].entry_of({key_code}, vm.seed)"),
        }
    }

    // --- metatables -----------------------------------------------------------------------------------------

    /// Whether every table of a class has a metatable where `id` is evaluated.
    fn has_meta(&self, c: ClassId, id: usize) -> bool {
        let class = &self.flow.classes[c];
        let meta = self.place(class.meta);
        let set = class.once && self.flow.order.is_set(self.cur, id, class.meta);
        !meta.is_bottom() && !meta.has(NIL) && (!class.bare || set)
    }

    /// Whether every table of a class has a field where `id` is evaluated.
    pub(super) fn always_has(&self, c: ClassId, name: &[u8], id: usize) -> bool {
        let class = &self.flow.classes[c];
        let Some(loc) = self.find_field(c, name) else {
            return false;
        };
        let set = class.once && self.flow.order.is_set(self.cur, id, loc);
        let ty = self.place(loc);
        let kept = !class.dynamic && !self.forgets(c);
        (set || class.born.contains(name)) && !ty.has(NIL) && !ty.is_bottom() && kept
    }

    /// Whether the collector may take values out of a class's tables: what their metatables say.
    fn forgets(&self, c: ClassId) -> bool {
        for m in self.flow.classes_of(self.place(self.flow.classes[c].meta)) {
            if let Some(mode) = self.find_field(m, b"__mode") {
                self.place(mode);
            }
            self.place(self.flow.classes[m].named);
        }
        self.flow.forgets(c)
    }

    /// What some metatables hold under an event's name, and whether each surely has it.
    pub(super) fn event(&self, metas: &Ty, event: &[u8], id: usize) -> (Ty, bool) {
        let (mut handler, mut sure) = (Ty::BOTTOM, true);
        for m in self.flow.classes_of(metas) {
            if let Some(loc) = self.find_field(m, event) {
                handler.join(self.place(loc));
            }
            if self.flow.classes[m].dynamic {
                handler.join(self.place(self.flow.classes[m].named));
            }
            sure &= self.always_has(m, event, id);
        }
        (handler, sure)
    }

    fn beyond(&self, classes: &[ClassId], id: usize) -> Beyond {
        let mut metas = Ty::BOTTOM;
        classes.iter().for_each(|c| _ = metas.join(&self.metas(*c)));
        let (handler, sure) = self.event(&metas, b"__index", id);
        Beyond {
            sure: sure && classes.iter().all(|c| self.has_meta(*c, id)),
            metas,
            handler,
        }
    }

    /// Whether a table of some classes may have a key itself.
    fn may_have(&self, classes: &[ClassId], key: &Ty) -> bool {
        classes.iter().any(|c| {
            let class = &self.flow.classes[*c];
            let holds = |loc: usize| !self.place(loc).is_bottom();
            let named = match key.strings() {
                Some(names) => {
                    let mut names = names.iter();
                    names.any(|n| self.find_field(*c, n).is_some_and(holds))
                        || (class.dynamic && holds(class.named))
                }
                None => key.has(STR) && holds(class.all),
            };
            named
                || (key.has(NUM) && holds(class.elem))
                || (key.has(!(NUM | STR | NIL)) && holds(class.other))
        })
    }

    /// Follows `__index` from tables of some classes to every table it may lead to, until `stop` says so.
    pub(super) fn along(&self, classes: &[ClassId], mut stop: impl FnMut(&Beyond) -> bool) -> bool {
        let mut met: Vec<ClassId> = classes.to_vec();
        let mut at = 0;
        while at < met.len() {
            let beyond = self.beyond(&met[at..=at], usize::MAX);
            if stop(&beyond) {
                return true;
            }
            for c in self.flow.classes_of(&beyond.handler) {
                if !met.contains(&c) {
                    met.push(c);
                }
            }
            at += 1;
        }
        false
    }

    /// Whether an index of a value may do more than read: call a function, or go around in circles and fail.
    pub(super) fn index_calls(&self, o: &Ty) -> bool {
        let mut classes = self.flow.classes_of(o);
        // Strings and userdata have nothing but what their metatables name, and fail where those name nothing.
        let (handler, _) = self.event(&self.metas_of_others(o), b"__index", usize::MAX);
        if handler.has(!TABLE) {
            return true;
        }
        classes.extend(self.flow.classes_of(&handler));
        let calls = self.along(&classes, |beyond| beyond.handler.has(!(TABLE | NIL)));
        calls || self.index_circles(&classes)
    }

    /// The metatables of values of a type that are no tables: the strings', and the string buffers' and proxies'.
    fn metas_of_others(&self, ty: &Ty) -> Ty {
        let mut metas = Ty::BOTTOM;
        if ty.has(STR) {
            metas.join(&Ty::obj(STRING_META.at() as Obj));
        }
        if ty.has(ty::USER) {
            metas.join(&Ty::obj(BUFFER_META.at() as Obj).or(&self.metas(0)));
        }
        metas
    }

    /// Whether `__index` may lead from table to table for ever, as far as their classes tell.
    pub(super) fn index_circles(&self, classes: &[ClassId]) -> bool {
        let mut classes = classes.to_vec();
        for _ in 0..DEEPEST {
            let beyond = self.beyond(&classes, usize::MAX);
            classes = self.flow.classes_of(&beyond.handler);
            if classes.is_empty() {
                return false;
            }
        }
        true
    }

    /// Whether `__index` may lead from tables of some classes to a value.
    fn leads_anywhere(&self, classes: &[ClassId], key: &Ty) -> bool {
        self.along(classes, |beyond| {
            beyond.handler.has(!(TABLE | NIL))
                || self.may_have(&self.flow.classes_of(&beyond.handler), key)
        })
    }

    /// The slots of `__index` and of a field, when it leads to tables only and all of them keep the two in the same ones.
    fn shared_slots(&self, classes: &[ClassId], name: &[u8]) -> Option<(usize, usize)> {
        let (mut metas, mut holders) = (Ty::BOTTOM, Ty::BOTTOM);
        let others = self.along(classes, |beyond| {
            metas.join(&beyond.metas);
            holders.join(&beyond.handler);
            beyond.handler.has(!(TABLE | NIL))
        });
        let shared = |ty: &Ty, name: &[u8]| {
            let slot = self.slot(ty, name)??;
            // A table without the field may keep another one there.
            let is_other = |c: ClassId| {
                let layout = &self.plan.layouts[self.plan.classes[c].layout];
                let held = layout.get(slot).and_then(Option::as_ref);
                held.is_some_and(|held| &held[..] != name)
            };
            (!self.flow.classes_of(ty).into_iter().any(is_other)).then_some(slot)
        };
        let slots = shared(&metas, b"__index").zip(shared(&holders, name));
        slots.filter(|_| !others)
    }

    /// What `__index` gives for a key the table lacks, as code; None: only the general lookup can tell.
    /// `sure`: `t` is known to be a real table (not table 0 / nil from an absent metatable or `__index`).
    #[allow(
        clippy::too_many_arguments,
        reason = "lookup state threaded along a short `__index` chain"
    )]
    fn look_beyond(
        &mut self,
        t: &str,
        classes: &[ClassId],
        key: &Val,
        site: &str,
        id: usize,
        depth: usize,
        sure: bool,
    ) -> Option<String> {
        if !self.options.fuel
            && !self.leads_anywhere(classes, &key.ty)
            && !self.index_circles(classes)
        {
            return Some("NIL".to_owned());
        }
        let beyond = self.beyond(classes, id);
        if beyond.handler.only(NIL) || beyond.handler.is_bottom() {
            return Some("NIL".to_owned());
        }
        if beyond.handler.has(!(TABLE | NIL)) {
            return None;
        }
        if depth == DEPTH && !self.leads_anywhere(classes, &key.ty) && !self.index_circles(classes)
        {
            // Nobody has it: only the way there is paid for.
            self.text.vm = true;
            let fails = self.fails();
            return Some(format!("vm.toll({t}, {depth}, {site}){fails}"));
        }
        if depth == DEPTH {
            let (index, slot) = self.shared_slots(classes, key.ty.one_string()?)?;
            self.text.throws = true;
            let fails = self.fails();
            return Some(format!(
                "vm.inherited({t}, {index}, {slot}, {depth}, {site}){fails}"
            ));
        }
        let handler = beyond.handler.keep(TABLE);
        let next = self.flow.classes_of(&handler);
        let all_meta = sure && classes.iter().all(|c| self.has_meta(*c, id));
        let next_sure = sure && beyond.sure;
        let known = self.plan.constant(&handler).filter(|_| next_sure);
        let table = match known {
            Some(table) => format!("Value({:#x})", table.0),
            None => {
                let meta = Val {
                    code: format!("Value::table(vm.tables[{t}.at()].meta)"),
                    repr: Repr::Value,
                    ty: if all_meta {
                        beyond.metas.clone()
                    } else {
                        beyond.metas.clone().or(&Ty::NIL)
                    },
                };
                let index = self.string(b"__index");
                let code = self.get_own(&meta, &index);
                self.bind(&code, Repr::Value, handler.clone()).code
            }
        };
        let holder = Val {
            code: table.clone(),
            repr: Repr::Value,
            ty: if next_sure {
                handler
            } else {
                handler.or(&Ty::NIL)
            },
        };
        if self.options.fuel {
            if next_sure {
                self.burn(1);
            } else {
                self.text.vm = true;
                let fails = self.fails();
                self.line(&format!("if {table} != NIL {{ vm.burn(1){fails}; }}"));
            }
        }
        let own = if self.may_have(&next, &key.ty) {
            self.get_own(&holder, key)
        } else {
            "NIL".to_owned()
        };
        let found = key
            .ty
            .one_string()
            .is_some_and(|name| next.iter().all(|c| self.always_has(*c, name, id)));
        if found {
            return Some(own);
        }
        let (more, printed) =
            self.aside(|p| p.look_beyond(&table, &next, key, site, id, depth + 1, next_sure));
        let more = more?;
        Some(match (&own[..], &more[..]) {
            (_, "NIL") if printed.is_empty() => own,
            ("NIL", _) => {
                self.push_body(&printed);
                more
            }
            _ => {
                let own = self.bind(&own, Repr::Value, Ty::BOTTOM).code;
                format!("if {own} != NIL {{ {own} }} else {{\n{printed}{more}\n}}")
            }
        })
    }

    /// The one compiled function every value of a type has as a metamethod, when that is certain.
    pub(super) fn metamethod(&self, ty: &Ty, event: &str, id: usize) -> Option<Val> {
        let classes = self.flow.classes_of(ty);
        if !ty.only(TABLE) || classes.is_empty() {
            return None;
        }
        let mut metas = Ty::BOTTOM;
        classes.iter().for_each(|c| _ = metas.join(&self.metas(*c)));
        let (handler, sure) = self.event(&metas, event.as_bytes(), id);
        let function = handler.single().filter(|f| {
            (FUNCTION..ty::BUILTIN).contains(f) && self.is_compiled((*f - FUNCTION) as usize)
        })?;
        let constant = self.plan.constant(&handler);
        let bare = (self.traced() || self.needs_self((function - FUNCTION) as usize))
            && constant.is_none();
        (sure && !bare && classes.iter().all(|c| self.has_meta(*c, id))).then(|| Val {
            code: constant.map_or("NIL".to_owned(), |f| format!("Value({:#x})", f.0)),
            repr: Repr::Value,
            ty: handler,
        })
    }

    // --- reads ----------------------------------------------------------------------------------------------

    /// `t[i]` for `ipairs`: raw, as LuaJIT's.
    pub(super) fn get_int(&mut self, t: &Val, i: &Val, _site: &str) -> String {
        self.text.vm = true;
        self.get_own(t, i)
    }

    /// `o[key]`.
    pub(super) fn index(&mut self, o: &Val, key: &Val, site: &str, ty: Ty, id: usize) -> Val {
        self.text.vm = true;
        let object = self.value(o);
        let k = self.value(key);
        if !o.ty.has(TABLE) {
            let code = self.operation(id, "index_slow", &format!("{object}, {k}"), site);
            return self.bind_value(&code, ty);
        }
        let mut sure = o.ty.only(TABLE);
        if !sure && !o.ty.has(STR | ty::USER) {
            // Nothing else can be indexed.
            self.check_table(&object, site);
            sure = true;
        }
        let o = &Val {
            code: object.clone(),
            repr: Repr::Value,
            ty: o.ty.keep(TABLE),
        };
        let own = match &self.again {
            Some(again) if again.read == id => format!(
                "{{ let (v, at) = {}; {} = at; v }}",
                self.find_entry(&object, key),
                again.place
            ),
            _ => self.get_own(o, key),
        };
        let may_miss = key.ty.has(STR) && (ty.has(NIL) || ty.is_bottom());
        let classes = self.flow.classes_of(&o.ty);
        let found = key
            .ty
            .one_string()
            .is_some_and(|name| classes.iter().all(|c| self.always_has(*c, name, id)));
        if sure && (found || !self.has_metas(&o.ty)) {
            if !found && may_miss {
                if own == "NIL" {
                    self.line(&format!("vm.observe_miss_raw({object}, {k});"));
                    return self.bind_value("NIL", ty);
                }
                let val = self.bind_value(&own, ty);
                let v = self.value(&val);
                self.line(&format!(
                    "if {v} == NIL {{ vm.observe_miss_raw({object}, {k}); }}"
                ));
                return val;
            }
            return self.bind_value(&own, ty);
        }
        let (beyond, printed) =
            self.aside(|p| p.look_beyond(&object, &classes, key, site, id, 0, true));
        let beyond = if sure { beyond } else { None };
        match beyond {
            Some(beyond) if beyond == "NIL" && printed.is_empty() => {
                if may_miss {
                    if own == "NIL" {
                        self.line(&format!("vm.observe_miss_walk({object}, {k});"));
                        return self.bind_value("NIL", ty);
                    }
                    let val = self.bind_value(&own, ty);
                    let v = self.value(&val);
                    self.line(&format!(
                        "if {v} == NIL {{ vm.observe_miss_walk({object}, {k}); }}"
                    ));
                    return val;
                }
                return self.bind_value(&own, ty);
            }
            Some(beyond) if own == "NIL" => {
                self.push_body(&printed);
                if may_miss {
                    if beyond == "NIL" {
                        self.line(&format!("vm.observe_miss_walk({object}, {k});"));
                        return self.bind_value("NIL", ty);
                    }
                    let val = self.bind_value(&beyond, ty);
                    let v = self.value(&val);
                    self.line(&format!(
                        "if {v} == NIL {{ vm.observe_miss_walk({object}, {k}); }}"
                    ));
                    return val;
                }
                return self.bind_value(&beyond, ty);
            }
            Some(beyond) => {
                let name = self.temp();
                let last = if beyond == "NIL" {
                    String::new()
                } else {
                    format!("{name} = {beyond};\n")
                };
                self.line(&format!(
                    "let mut {name}: Value = {own};\nif {name} == NIL {{\n{printed}{last}}}"
                ));
                if may_miss {
                    self.line(&format!(
                        "if {name} == NIL {{ vm.observe_miss_walk({object}, {k}); }}"
                    ));
                }
                return self.taken(&name, ty);
            }
            None => {}
        }
        self.index_fallback(o, &object, &k, &own, site, ty, id, sure, may_miss)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "fallback table lookup threads already-evaluated operands"
    )]
    fn index_fallback(
        &mut self,
        o: &Val,
        object: &str,
        k: &str,
        own: &str,
        site: &str,
        ty: Ty,
        id: usize,
        sure: bool,
        may_miss: bool,
    ) -> Val {
        let (slow, pre) =
            self.aside(|p| p.operation(id, "index_slow", &format!("{object}, {k}"), site));
        let name = self.temp();
        if self.has_metas(&o.ty) {
            if self.flow.strangers.is_some()
                && pre == "vm.set_depth(d);\n"
                && own == format!("vm.get({object}, {k})")
            {
                self.line(&format!(
                    "let mut {name}: Value = vm.get_at({object}, {k}, d);\nif {name} == NIL {{ {name} = {slow}; }}"
                ));
            } else {
                self.text.body.push_str(&pre);
                let read = if sure {
                    own.to_owned()
                } else {
                    format!("if {object}.is_table() {{ {own} }} else {{ NIL }}")
                };
                self.line(&format!(
                    "let mut {name}: Value = {read};\nif {name} == NIL {{ {name} = {slow}; }}"
                ));
            }
        } else {
            self.text.body.push_str(&pre);
            if may_miss {
                self.line(&format!(
                    "let {name}: Value = if {object}.is_table() {{ let v = {own}; if v == NIL {{ vm.observe_miss_raw({object}, {k}); }} v }} else {{ {slow} }};"
                ));
            } else {
                self.line(&format!(
                    "let {name}: Value = if {object}.is_table() {{ {own} }} else {{ {slow} }};"
                ));
            }
        }
        self.taken(&name, ty)
    }

    /// Only a table can be indexed here: anything else is an error. Code that runs once is short rather than fast.
    fn check_table(&mut self, object: &str, site: &str) {
        self.text.throws = true;
        let once = self.flow.infos[self.cur].once && self.loops.is_empty();
        self.line(&match once {
            true => format!("vm.expect_table({object}, {site})?;"),
            false => format!("if !{object}.is_table() {{ return Err(vm.fail_on({site}, 0, \"index\", {object})); }}"),
        });
    }

    /// A [`Value`] with a name, in the form its type allows.
    fn taken(&mut self, name: &str, ty: Ty) -> Val {
        self.refine(Val {
            code: name.to_owned(),
            repr: Repr::Value,
            ty,
        })
    }

    // --- writes ---------------------------------------------------------------------------------------------

    fn emit_weak_mode_fuel(&mut self, name: &[u8], value: &str, val_ty: &Ty) {
        if self.options.fuel && name == b"__mode" && may_pay_weak_mode(val_ty) {
            let fails = self.fails();
            self.line(&format!("vm.pay_weak_mode({value}){fails};"));
        }
    }

    /// A global in its own place gets a value. Where the globals are a metatable, too, what is known to be missing in
    /// it is not any more.
    pub(super) fn set_static(&mut self, name: &[u8], slot: usize, value: &str, val_ty: &Ty) {
        self.emit_weak_mode_fuel(name, value, val_ty);
        if self.flow.strangers.is_some() {
            self.line(&format!("vm.set_global({slot}, {value});"));
        } else {
            self.line(&format!("vm.s[{slot}] = {value};"));
        }
        if name.starts_with(b"__") {
            self.line("vm.tables[GLOBALS.at()].absent.set(0);");
        }
    }

    /// Whether every table of `ty` already holds `name` as a born non-nil field that this function already
    /// depends on (via `readers_of`, adding no extra `Looks` entries), so overwriting it can never insert a new key.
    fn slot_born_live(&self, ty: &Ty, name: &[u8]) -> bool {
        let classes = self.flow.classes_of(ty);
        !classes.is_empty()
            && classes.iter().all(|&c| {
                let class = &self.flow.classes[c];
                let Some(loc) = self.flow.find_field(c, name) else {
                    return false;
                };
                let place = &self.flow.locs[loc];
                class.born.contains(name)
                    && !place.ty.has(NIL)
                    && !place.ty.is_bottom()
                    && !self.flow.forgets(c)
                    && self.flow.is_read_by(place, self.cur)
            })
    }

    /// `o[key] = val`.
    pub(super) fn set_field(
        &mut self,
        o: &Val,
        key: &Val,
        val: &Val,
        (line, id): (u32, usize),
        names: &[&Expr],
    ) {
        self.text.vm = true;
        let (t, k, v) = (self.value(o), self.value(key), self.value(val));
        let site = self.site_of(line, names);
        if !o.ty.only(TABLE) || self.has_metas(&o.ty) {
            // The common case, a plain table, stays in line.
            let watched = self.may_handle(&o.ty, b"__newindex");
            if !o.ty.has(TABLE) || watched || o.ty.is_bottom() {
                let code = self.operation(id, "set_index_slow", &format!("{t}, {k}, {v}"), &site);
                self.line(&format!("{code};"));
                return;
            }
        }
        let sure = o.ty.only(TABLE);
        if !sure {
            self.check_table(&t, &site);
        }
        if let Some(name) = key.ty.one_string().cloned() {
            match self.static_field(&o.ty, &name) {
                Ok(Some(slot)) => return self.set_static(&name, slot, &v, &val.ty),
                Err(()) => {
                    let fails = self.fails();
                    return self.line(&format!("vm.put({t}, {k}, {v}){fails};"));
                }
                Ok(None) => {}
            }
            match self.slot(&o.ty, &name) {
                Some(Some(slot)) => {
                    self.emit_weak_mode_fuel(&name, &v, &val.ty);
                    if self.flow.strangers.is_some()
                        && !val.ty.only(NIL)
                        && !self.slot_born_live(&o.ty, &name)
                    {
                        self.line(&format!("vm.set_slot({t}, {slot}, {v});"));
                    } else {
                        let place = self.slot_place(&o.ty, slot);
                        self.line(&format!("vm.tables[{t}.at()].{place} = {v};"));
                    }
                }
                Some(None) => self.emit_weak_mode_fuel(&name, &v, &val.ty),
                None => {
                    let hint = self.hint(&o.ty, &name);
                    let fails = self.fails();
                    self.line(&format!("vm.put_field({t}, {k}, {hint}, {v}){fails};"));
                }
            }
            if name.starts_with(b"__") {
                self.line(&format!("vm.tables[{t}.at()].absent.set(0);"));
            }
            return;
        }
        let again = self.again.take_if(|again| again.write == id);
        if let Some(again) = &again {
            let place = &again.place;
            self.line(&format!("if !vm.put_at({t}, {k}, {place}, {v}) {{"));
        }
        match key.ty.only(NUM) {
            true if key.is_int() => {
                let (i, fails) = (self.to(key, Repr::Int), self.fails());
                self.line(&format!("vm.put_int({t}, {i}, {v}){fails};"));
            }
            true if !key.ty.num.nan => {
                let (n, fails) = (self.to(key, Repr::Float), self.fails());
                self.line(&format!("vm.put_num({t}, {n}, {v}){fails};"));
            }
            _ if key.ty.has(NUM) || key.ty.is_bottom() => {
                let fails = self.fails_at(&site);
                self.line(&format!("vm.set({t}, {k}, {v}){fails};"));
            }
            _ => {
                if key.ty.has(NIL) {
                    let fails = self.fails_at(&site);
                    self.line(&format!("vm.check_key({k}){fails};"));
                }
                let fails = self.fails();
                self.line(&format!("vm.put({t}, {k}, {v}){fails};"));
            }
        }
        if again.is_some() {
            self.line("}");
        }
    }

    /// Whether something of a type may have a handler for an event. One that is no function is an error when called for.
    pub(super) fn may_handle(&self, ty: &Ty, event: &[u8]) -> bool {
        let mut metas = Ty::BOTTOM;
        for c in self.flow.classes_of(ty) {
            metas.join(&self.metas(c));
        }
        metas.join(&self.metas_of_others(ty));
        let (handler, _) = self.event(&metas, event, usize::MAX);
        !handler.without(NIL).is_bottom()
    }

    // --- constructors ---------------------------------------------------------------------------------------

    pub(super) fn table(&mut self, e: &Expr, fields: &[Field]) -> Val {
        self.text.vm = true;
        if self.is_built(e, fields) {
            return self.build(e);
        }
        let ty = self.ty(e).clone();
        // Keyed fields and items in the order they are written; the last item may be a list.
        let last = fields.len().wrapping_sub(1);
        let mut items: Vec<Val> = Vec::new();
        let mut keyed: Vec<(Val, Val, u32, usize)> = Vec::new();
        let mut tail = None;
        for (i, field) in fields.iter().enumerate() {
            let later = |p: &Self| {
                fields[i + 1..].iter().any(|f| match f {
                    Field::Item(v) => p.collects(v),
                    Field::Keyed(k, v) => p.collects(k) || p.collects(v),
                })
            };
            match field {
                Field::Item(value) if i == last && value.is_multi() => {
                    self.wanted.open = true;
                    tail = Some(self.multi(value));
                }
                Field::Item(value) => {
                    let val = self.expr(value);
                    if later(self) {
                        self.protect(&val);
                    }
                    items.push(val);
                }
                Field::Keyed(key, value) => {
                    let (k, v) = self.pair(key, value);
                    if !is_key(&k.ty) && !self.are_pure(&fields[i + 1..]) {
                        // An error of its own, before those of what follows.
                        let site = self.site_of(value.line, &[]);
                        let (key, fails) = (self.value(&k), self.fails_at(&site));
                        self.line(&format!("vm.check_key({key}){fails};"));
                    }
                    if later(self) {
                        self.protect(&k);
                        self.protect(&v);
                    }
                    keyed.push((k, v, value.line, items.len()));
                }
            }
        }
        let last_keyed_before = keyed.last().map_or(0, |(.., before)| *before);
        let open_pending = (items.len() - last_keyed_before) % 50;
        if let Some(Values::List(vals)) = tail {
            self.burn_if(luagee_core::fuel::open_table_extend(
                open_pending.saturating_add(vals.len()),
            ));
            items.extend(vals);
            tail = None;
        }
        // Positional items after a potentially-numeric key must not be written before it,
        // so that numeric keys land in the hash or array part identically to the interpreter.
        let before_numbered = keyed
            .iter()
            .find(|(k, ..)| k.ty.has(NUM))
            .map_or(items.len(), |(.., before)| *before);
        // Items are stored one by one: what follows a nil is no longer the array's.
        let whole = items[..before_numbered]
            .iter()
            .position(|v| v.ty.has(NIL) || v.ty.is_bottom())
            .unwrap_or(before_numbered);
        let rest = items.split_off(whole);
        let made = self.make_table(&ty, &items, keyed.len());
        if items.is_empty() && rest.is_empty() && self.is_loose(&ty) {
            self.line(&format!("vm.loosen({});", made.code));
        }
        let (open_slotted, class_layout) = if self.flow.strangers.is_some() {
            let c = self.flow.classes_of(&ty).first().copied().unwrap_or(0);
            (
                self.plan.classes[c].slots.is_some(),
                self.plan.classes[c].layout,
            )
        } else {
            (false, 0)
        };
        let order = &self.plan.orders[class_layout];
        // Non-absent keyed fields: statically-nil fields with no prior key match are skipped as in `Table::from_record`.
        let active_keyed: Vec<_> = keyed
            .iter()
            .enumerate()
            .filter(|(i, (key, val, ..))| {
                !matches!(key.ty.one_string(), Some(name) if val.ty.only(NIL) && !keyed[..*i].iter().any(|(k, ..)| k.ty.may_be(name)))
            })
            .map(|(_, entry)| entry)
            .collect();
        let canonical = open_slotted
            && rest.is_empty()
            && tail.is_none()
            && active_keyed.len() < crate::rt::CUSTOM_ORDER as usize
            && active_keyed.len() <= order.len()
            && active_keyed.iter().enumerate().all(|(i, (key, val, ..))| {
                !val.ty.has(NIL)
                    && !val.ty.is_bottom()
                    && key
                        .ty
                        .one_string()
                        .is_some_and(|name| self.slot(&ty, name) == Some(Some(order[i] as usize)))
            });
        let init_cap = if keyed.is_empty() {
            0
        } else {
            keyed.len().next_power_of_two().max(4)
        };
        let needs_reserve = open_slotted
            && keyed.len() > 4
            && init_cap != self.plan.order_caps[class_layout] as usize
            && keyed
                .iter()
                .any(|(_, val, ..)| val.ty.has(NIL) || val.ty.is_bottom());
        if canonical && !needs_reserve {
            if !active_keyed.is_empty() {
                let t = &made.code;
                self.line(&format!(
                    "vm.tables[{t}.at()].set_prefix({});",
                    active_keyed.len()
                ));
                for (i, (key, val, ..)) in active_keyed.iter().enumerate() {
                    let place = self.slot_place(&ty, order[i] as usize);
                    let v = self.value(val);
                    if let Some(name) = key.ty.one_string().cloned() {
                        self.emit_weak_mode_fuel(&name, &v, &val.ty);
                        self.line(&format!("vm.tables[{t}.at()].{place} = {v};"));
                        if name.starts_with(b"__") {
                            self.line(&format!("vm.tables[{t}.at()].absent.set(0);"));
                        }
                    } else {
                        self.line(&format!("vm.tables[{t}.at()].{place} = {v};"));
                    }
                }
            }
            return made;
        }
        if needs_reserve {
            self.line(&format!(
                "vm.reserve_order({}, {});",
                made.code,
                keyed.len()
            ));
        }
        let pre_rest = before_numbered - whole;
        for (i, item) in rest[..pre_rest].iter().enumerate() {
            let (v, fails) = (self.value(item), self.fails());
            self.line(&format!(
                "vm.put_int({}, {}, {v}){fails};",
                made.code,
                whole + i + 1
            ));
        }
        items.extend(rest);
        // `{[1] = a, b}`: an item written after a numbered key is stored after it too.
        let mut numbered = false;
        for (i, (key, val, line, before)) in keyed.iter().enumerate() {
            let absent = match key.ty.one_string() {
                Some(name) if val.ty.only(NIL) => {
                    !keyed[..i].iter().any(|(k, ..)| k.ty.may_be(name))
                }
                _ => false,
            };
            if !absent {
                self.set_field(&made, key, val, (*line, usize::MAX), &[]);
            }
            numbered |= key.ty.has(NUM);
            if numbered {
                let end = keyed.get(i + 1).map_or(items.len(), |(.., before)| *before);
                for (i, item) in items.iter().enumerate().take(end).skip(*before) {
                    let (v, fails) = (self.value(item), self.fails());
                    self.line(&format!(
                        "vm.put_int({}, {}, {v}){fails};",
                        made.code,
                        i + 1
                    ));
                }
            }
        }
        if let Some(Values::Stack { base, n } | Values::Varargs { base, n }) = tail {
            let fails = self.fails();
            self.line(&format!(
                "vm.extend({}, {}, {open_pending}, {base}, {n}){fails};",
                made.code,
                items.len()
            ));
        }
        made
    }

    /// Whether a constructor is large enough for that. One in which the function may be left is made step by step, as the
    /// evaluator does it.
    pub(super) fn is_built(&self, e: &Expr, fields: &[Field]) -> bool {
        let open_nil_slots = self.flow.strangers.is_some()
            && self
                .flow
                .classes_of(self.ty(e))
                .first()
                .is_some_and(|&c| self.plan.classes[c].slots.is_some())
            && fields.iter().any(|field| {
                matches!(field, Field::Keyed(_, v) if self.ty(v).has(NIL) || self.ty(v).is_bottom())
            });
        !open_nil_slots
            && !(self.options.fuel && self.has_weak_mode_fields(fields))
            && data_size(fields) >= DATA
            && self.plan.layouts.len() < build::LAYOUTS
            && !self.plan.leaves_in(self.flow, e)
    }

    fn has_weak_mode_fields(&self, fields: &[Field]) -> bool {
        fields.iter().any(|field| match field {
            Field::Item(value) => {
                matches!(&value.kind, Kind::Table(inner) if self.has_weak_mode_fields(inner))
            }
            Field::Keyed(key, value) => {
                (may_be_mode(self.ty(key)) && may_pay_weak_mode(self.ty(value)))
                    || matches!(&value.kind, Kind::Table(inner) if self.has_weak_mode_fields(inner))
            }
        })
    }

    /// A large constructor as data the runtime reads once: less code than a store for every field, and quicker.
    fn build(&mut self, e: &Expr) -> Val {
        let kept = self.collects(e);
        let (mut data, mut holes) = (Vec::new(), Vec::new());
        self.record(e, kept, &mut data, &mut holes);
        self.datas.push(data);
        let ty = self.ty(e).clone();
        let code = format!(
            "vm.build(&D{}, &[{}]){}",
            self.datas.len() - 1,
            holes.join(", "),
            self.fails()
        );
        let class = self.flow.classes_of(&ty).first().copied().unwrap_or(0);
        match self.plan.classes[class].index {
            Some(index) => {
                self.line(&format!("{code};"));
                self.constant(Value::table(index as u32), &ty)
            }
            None => self.bind(&code, Repr::Value, ty),
        }
    }

    /// Adds an expression to the data of a constructor. What is no constant is computed now, in its turn, and is `kept`
    /// from the collector when some part of the constructor may run it.
    fn record(&mut self, e: &Expr, kept: bool, data: &mut Vec<String>, holes: &mut Vec<String>) {
        let literal = |value: Value| format!("Value({:#x})", value.0);
        let fields = match &e.kind {
            Kind::Table(fields) if is_data(fields) => fields,
            _ => {
                let val = self.expr(e);
                let code = self.value(&val);
                if is_constant(&code) {
                    data.push(code);
                } else {
                    if kept {
                        self.protect(&val);
                    }
                    data.push(literal(build::hole(holes.len())));
                    holes.push(code);
                }
                return;
            }
        };
        let ty = self.ty(e).clone();
        let class = self.flow.classes_of(&ty).first().copied().unwrap_or(0);
        let plan = &self.plan.classes[class];
        let items = fields
            .iter()
            .filter(|field| matches!(field, Field::Item(_)))
            .count();
        let keys = if plan.slots.is_some() {
            0
        } else {
            fields.len() - items
        };
        data.extend(plan.index.map(|index| literal(build::at(index as u32))));
        data.push(literal(build::start(plan.layout, items, keys)));
        // Values are computed in the order they are written; in the data, items come first.
        let mut keyed = Vec::new();
        for field in fields {
            let (key, value) = match field {
                Field::Item(value) => {
                    self.record(value, kept, data, holes);
                    continue;
                }
                Field::Keyed(key, value) => (key, value),
            };
            let known = self.ty(key).one_string().cloned();
            let slot = known.and_then(|name| self.slot(&ty, &name));
            let from = keyed.len();
            keyed.push(match slot {
                Some(slot) => literal(build::slot(slot.unwrap_or(0))),
                None => {
                    let key = self.expr(key);
                    self.value(&key)
                }
            });
            self.record(value, kept, &mut keyed, holes);
            if slot == Some(None) {
                // No table has this field, whose value is always nil.
                keyed.truncate(from);
            }
        }
        data.extend(keyed);
        data.push(literal(build::end()));
    }

    /// Where a table keeps a slot. One that has no room for it is only asked for it, never given a value there.
    fn slot_place(&self, ty: &Ty, slot: usize) -> String {
        let room = |c: &ClassId| self.plan.layouts[self.plan.classes[*c].layout].len();
        match slot.checked_sub(crate::rt::SLOTS) {
            None => format!("slots[{slot}]"),
            Some(more) if self.flow.classes_of(ty).iter().all(|c| room(c) > slot) => {
                format!("more[{more}]")
            }
            Some(more) => format!("more.get({more}).copied().unwrap_or(NIL)"),
        }
    }

    /// Whether tables that a constructor makes hold items, and may do so in any way that is quick.
    pub(super) fn is_loose(&self, ty: &Ty) -> bool {
        let holds = |c: ClassId| !self.place(self.flow.classes[c].elem).is_bottom();
        let classes = self.flow.classes_of(ty);
        classes.iter().all(|&c| holds(c) && self.flow.is_loose(c))
    }

    fn make_table(&mut self, ty: &Ty, items: &[Val], keys: usize) -> Val {
        let codes: Vec<String> = items.iter().map(|v| self.value(v)).collect();
        let list = format!("[{}]", codes.join(", "));
        let c = self.flow.classes_of(ty).first().copied().unwrap_or(0);
        let plan = &self.plan.classes[c];
        let (slots, layout, number) = (plan.slots.is_some(), plan.layout, plan.number());
        let more = self.plan.layouts[layout]
            .len()
            .saturating_sub(crate::rt::SLOTS);
        let keys = if slots { 0 } else { keys };
        if let Some(index) = plan.index {
            self.line(&format!(
                "vm.init_table({index}, {number}, {more}, &{list}, {keys});"
            ));
            return self.constant(Value::table(index as u32), ty);
        }
        let code = match (codes.is_empty(), more, keys) {
            (true, 0, 0) => format!("vm.new_table({number})"),
            (false, 0, 0) if layout == 0 => format!("vm.table_of(&{list})"),
            (false, 0, 0) if plan.plain => format!("vm.table_in({number}, &{list})"),
            _ => format!("vm.make_table({number}, {more}, &{list}, {keys})"),
        };
        self.bind(&code, Repr::Value, ty.clone())
    }
}

/// Whether a key of type `ty` may be the string `"__mode"`.
pub(super) fn may_be_mode(ty: &Ty) -> bool {
    ty.has(STR)
        && ty
            .strings()
            .is_none_or(|all| all.iter().any(|s| s.as_ref() == b"__mode"))
}

/// Whether writing a value of type `ty` to `__mode` can charge non-zero fuel.
pub(super) fn may_pay_weak_mode(ty: &Ty) -> bool {
    ty.has(STR)
        && !ty.strings().is_some_and(|all| {
            all.iter()
                .all(|s| luagee_core::fuel::weak_mode_cost(s.len()) == 0)
        })
}

/// Whether a constructor can be data: its keys are constants, and numbers among them do not meet its items.
fn is_data(fields: &[Field]) -> bool {
    let items = fields.iter().any(|field| matches!(field, Field::Item(_)));
    let open = matches!(fields.last(), Some(Field::Item(value)) if value.is_multi());
    !open
        && fields.len() < build::FIELDS
        && fields.iter().all(|field| match field {
            Field::Item(_) => true,
            Field::Keyed(key, _) => match key.kind {
                Kind::Str(_) | Kind::Bool(_) => true,
                Kind::Num(n) => !n.is_nan() && !items,
                _ => false,
            },
        })
}

/// How many fields it and the constructors in it have.
fn data_size(fields: &[Field]) -> usize {
    if !is_data(fields) {
        return 0;
    }
    let inner = |value: &Expr| {
        if let Kind::Table(fields) = &value.kind {
            data_size(fields)
        } else {
            0
        }
    };
    fields
        .iter()
        .map(|(Field::Item(value) | Field::Keyed(_, value))| 1 + inner(value))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::super::super::{Folders, Source, compile};
    use super::super::Options;

    #[test]
    fn fuel_deep_missing_field_emits_toll_and_fuses_adjacent_burns() {
        let text = "\
local Base = { base_only = 1 }
Base.__index = Base
local Mid = setmetatable({ mid_only = 2 }, Base)
Mid.__index = Mid
local Sub = setmetatable({ sub_only = 3 }, Mid)
Sub.__index = Sub
local Leaf = setmetatable({ leaf_only = 4 }, Sub)
Leaf.__index = Leaf
local function read_missing(o)
  local x = o.missing
  if false then
    return 0
  end
  return x
end
local inst = setmetatable({ own = 5 }, Leaf)
print(read_missing(inst))
";
        let source = Source {
            name: b"@toll.lua".to_vec(),
            text: text.as_bytes().to_vec(),
        };
        let fueled = Options {
            fuel: true,
            closed: true,
            ..Options::default()
        };
        let fueled_out =
            compile(&source, &mut Folders(Vec::new()), &fueled).expect("fueled compile");
        assert!(
            fueled_out.text.contains("vm.toll("),
            "expected deep missing-field lookup under --fuel to emit vm.toll:\n{}",
            fueled_out.text
        );
        assert!(
            !fueled_out.text.contains("vm.index_slow("),
            "deep missing-field lookup should not fall back to vm.index_slow:\n{}",
            fueled_out.text
        );
        let lines: Vec<&str> = fueled_out.text.lines().collect();
        for pair in lines.windows(2) {
            assert!(
                !(pair[0].starts_with("vm.burn(") && pair[1].starts_with("vm.burn(")),
                "adjacent vm.burn lines were not fused: {:?} followed by {:?}\n{}",
                pair[0],
                pair[1],
                fueled_out.text
            );
        }

        let plain = Options {
            closed: true,
            ..Options::default()
        };
        let plain_out = compile(&source, &mut Folders(Vec::new()), &plain).expect("plain compile");
        assert!(
            !plain_out.text.contains("vm.toll("),
            "non-fuel AOT must fold absent field chains to NIL without vm.toll"
        );
    }
}
