//! Facts: what a program that may run code nobody knows takes for true of its places, and which functions do.
//!
//! The analysis finds what each place holds as long as only the program itself stores there. The runtime is told, so
//! that it can hold every store of a stranger against it, and mark the functions that relied on what is true no more.
//! Places no function relies on are left out: there anybody may store anything.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use super::flow::{ClassId, Flow, LocId};
use super::hir::{FuncId, Name, VarId};
use super::map::{HashMap, HashSet};
use super::plan::{Plan, Store};
use super::ty::{BUILTIN, FUNCTION, HOST, NIL, NUM, Obj, STR, Ty};
use crate::rt::Value;
use crate::rt::codec::Writer;
use crate::rt::facts as told;
use crate::rt::lib;

/// Which functions rely on places, beyond what their walks have read: the emitter notes what it looks at.
#[derive(Default)]
pub struct Looks {
    places: RefCell<BTreeSet<(LocId, FuncId)>>,
    /// Fields the analysis was never asked for, which the emitter takes for missing.
    absent: RefCell<BTreeSet<(ClassId, Name, FuncId)>>,
}

/// The functions that are called through their values, those the evaluator runs, the finalizers, and those that go by it
/// that nobody sees the collector at work.
type Told<'a> = (
    &'a HashSet<FuncId>,
    &'a HashSet<FuncId>,
    &'a HashSet<FuncId>,
    &'a [FuncId],
);

impl Looks {
    pub fn note(&self, loc: LocId, f: FuncId) {
        self.places.borrow_mut().insert((loc, f));
    }

    pub fn note_absent(&self, c: ClassId, name: &[u8], f: FuncId) {
        self.absent.borrow_mut().insert((c, name.into(), f));
    }

    /// The functions that have looked at anything.
    #[cfg(test)]
    pub fn functions(&self) -> BTreeSet<FuncId> {
        let (places, absent) = (self.places.borrow(), self.absent.borrow());
        let absent = absent.iter().map(|(.., f)| *f);
        places.iter().map(|(_, f)| *f).chain(absent).collect()
    }
}

/// The facts of a program, by number.
pub struct Facts<'a, 'f> {
    flow: &'a Flow<'f>,
    plan: &'a Plan,
    kinds: Vec<Vec<u8>>,
    known: HashMap<Vec<u8>, usize>,
    /// The functions that can be called through their values.
    entered: &'a HashSet<FuncId>,
    /// The functions left to the evaluator.
    evaluated: &'a HashSet<FuncId>,
    /// Those the collector may call in the middle of compiled code.
    finalizers: &'a HashSet<FuncId>,
    /// Those that go by it that nobody sees the collector at work.
    minding: &'a [FuncId],
    /// By place: extra functions that `emit` noted looking at.
    looked: HashMap<LocId, Vec<FuncId>>,
    /// Lists of functions; those that are the same are written once.
    lists: Vec<Vec<u8>>,
    listed: HashMap<Vec<u8>, usize>,
    has_call_anyone: bool,
    has_through_anyone: bool,
    /// What the runtime makes room for before it reads any of it.
    room: told::Room,
    /// Scratch buffer reused across places to avoid repeated allocations.
    needed_buf: Vec<FuncId>,
    absent: BTreeMap<ClassId, BTreeMap<Name, BTreeSet<FuncId>>>,
    /// How a constant string is written.
    value_of: &'a mut dyn FnMut(&Name) -> u64,
}

/// All of a program's facts in the form the runtime reads.
pub fn told(
    flow: &Flow<'_>,
    plan: &Plan,
    looks: &Looks,
    (entered, evaluated, finalizers, minding): Told<'_>,
    value_of: &mut dyn FnMut(&Name) -> u64,
) -> Vec<u8> {
    let mut looked: HashMap<LocId, Vec<FuncId>> = HashMap::default();
    for &(loc, f) in looks.places.borrow().iter() {
        looked.entry(loc).or_default().push(f);
    }
    let mut absent: BTreeMap<ClassId, BTreeMap<Name, BTreeSet<FuncId>>> = BTreeMap::new();
    for (c, name, f) in looks.absent.borrow().iter() {
        let names = absent.entry(*c).or_default();
        names.entry(name.clone()).or_default().insert(*f);
    }
    let mut facts = Facts {
        flow,
        plan,
        kinds: Vec::new(),
        known: HashMap::default(),
        entered,
        evaluated,
        finalizers,
        minding,
        looked,
        lists: Vec::new(),
        listed: HashMap::default(),
        has_call_anyone: false,
        has_through_anyone: false,
        room: told::Room::default(),
        needed_buf: Vec::new(),
        absent,
        value_of,
    };
    facts.common_lists();
    let mut rest = Writer::default();
    facts.classes(&mut rest);
    facts.adoptable(&mut rest);
    facts.variables(&mut rest);
    facts.specials(&mut rest);
    facts.functions(&mut rest);
    facts.room.kinds = facts.kinds.len();
    facts.room.lists = facts.lists.len();
    let mut all = Writer::default();
    facts.room.write(&mut all);
    facts.kinds.iter().for_each(|kind| all.raw(kind));
    facts.lists.iter().for_each(|list| all.raw(list));
    all.raw(&rest.done());
    all.done()
}

/// The numbers of the classes whose tables compiled code may give a mode without knowing the name, in order.
pub fn moded_numbers(flow: &Flow<'_>, plan: &Plan) -> Vec<usize> {
    let classes = (0..flow.classes.len()).filter(|c| flow.class(*c) == *c && !flow.is_strange(*c));
    let moded = classes.filter(|c| flow.may_be_moded(*c));
    let mut numbers: Vec<usize> = moded.map(|c| plan.classes[c].layout).collect();
    numbers.sort_unstable();
    numbers
}

impl Facts<'_, '_> {
    // --- lists ----------------------------------------------------------------------------------------------

    /// The number of a list of functions in ascending order, some of which may be lists by [`Facts::list_member`].
    fn list(&mut self, functions: &[usize]) -> usize {
        let mut out = Writer::default();
        out.functions(functions);
        let next = self.lists.len();
        *self.listed.entry(out.done()).or_insert_with_key(|written| {
            self.lists.push(written.clone());
            next
        })
    }

    /// The lists others refer to have fixed numbers. Nearly every function of a large program calls what may be any
    /// function, and nearly every one may be called so: naming the callers with each would take the product of both.
    fn common_lists(&mut self) {
        let mut callers: Vec<FuncId> = self.flow.infos[self.flow.anyone]
            .callers
            .iter()
            .filter(|caller| !caller.tolerant)
            .map(|caller| caller.func)
            .collect();
        callers.sort_unstable();
        callers.dedup();
        let reached = |f: &FuncId| self.flow.infos[*f].reached;
        let through: Vec<FuncId> = self
            .flow
            .through_anyone
            .iter()
            .copied()
            .filter(reached)
            .collect();
        self.has_call_anyone = !callers.is_empty();
        self.has_through_anyone = !through.is_empty();
        self.lists = vec![Vec::new(); told::COMMON];
        for (number, functions) in [
            (told::NOBODY, &[][..]),
            (told::CALL_ANYONE, &callers),
            (told::THROUGH_ANYONE, &through),
        ] {
            let mut out = Writer::default();
            out.functions(functions);
            self.lists[number] = out.done();
        }
        self.listed
            .insert(self.lists[told::NOBODY].clone(), told::NOBODY);
    }

    /// A list as a member of another: past all functions.
    fn list_member(&self, list: usize) -> usize {
        self.flow.hir.funcs.len() + list
    }

    // --- kinds ----------------------------------------------------------------------------------------------

    /// The number of what a type allows; kinds that are the same are written once.
    fn kind(&mut self, ty: &Ty) -> usize {
        let (written, room) = self.write_kind(ty);
        let next = self.kinds.len();
        *self.known.entry(written).or_insert_with_key(|written| {
            self.room.texts += room.texts;
            self.room.numbers += room.numbers;
            self.kinds.push(written.clone());
            next
        })
    }

    fn write_kind(&mut self, ty: &Ty) -> (Vec<u8>, told::Room) {
        let (mut out, mut room) = (Writer::default(), told::Room::default());
        let strange = ty.classes().any(|c| self.flow.is_strange(c));
        let host = ty.each_of_host().any(|f| self.flow.is_strangers(f));
        let mut flags = usize::from(ty.tags);
        for (flag, set) in [
            (told::ANY_TABLE, strange),
            (told::ANY_FUNCTION, host),
            (told::FRACTIONS, ty.has(NUM) && ty.num.frac),
            (told::NEGATIVE_ZERO, ty.has(NUM) && ty.num.neg_zero),
            (told::NOT_A_NUMBER, ty.has(NUM) && ty.num.nan),
            (told::BOUNDED, ty.has(NUM) && is_bounded(ty)),
            (told::LISTED, ty.has(STR) && ty.strings().is_some()),
            (
                told::BEGINNING,
                ty.strings().is_none() && ty.stems().is_some(),
            ),
        ] {
            if set {
                flags |= flag;
            }
        }
        out.number(flags);
        if flags & told::BOUNDED != 0 {
            out.float(ty.num.lo);
            out.float(ty.num.hi);
        }
        if let Some(texts) = ty.strings().or(ty.stems()) {
            room.texts += texts.len();
            out.number(texts.len());
            for text in texts {
                let value = (self.value_of)(text);
                out.wide(value);
            }
        }
        if !strange {
            let mut numbers: Vec<usize> = self
                .flow
                .classes_of(ty)
                .into_iter()
                .map(|c| self.plan.classes[c].layout)
                .collect();
            numbers.sort_unstable();
            room.numbers += numbers.len();
            out.list(&numbers);
        }
        if !host {
            let number = |f: &Obj| match *f {
                HOST.. => {
                    let promise = self.flow.promise(*f).expect("nobody's function is known");
                    told::promised(promise as u32) as usize
                }
                BUILTIN.. => (f - BUILTIN) as usize * 2 + 1,
                _ => (f - FUNCTION) as usize * 2,
            };
            let mut numbers: Vec<usize> = ty.functions().iter().map(number).collect();
            numbers.sort_unstable();
            room.numbers += numbers.len();
            out.list(&numbers);
        }
        (out.done(), room)
    }

    // --- places ---------------------------------------------------------------------------------------------

    /// Writes a place's fact and who relies on it; false if nobody does.
    fn place(&mut self, out: &mut Writer, tag: usize, loc: LocId, nil: bool) -> bool {
        let ty = self.flow.locs[loc].ty.clone();
        self.place_of(out, tag, loc, ty, nil)
    }

    fn place_of(
        &mut self,
        out: &mut Writer,
        tag: usize,
        loc: LocId,
        mut ty: Ty,
        nil: bool,
    ) -> bool {
        let place = &self.flow.locs[loc];
        let extra = self.looked.get(&loc).map(Vec::as_slice);
        if place.is_unread() && extra.is_none() {
            return false;
        }
        if nil {
            ty.join(&Ty::NIL);
        }
        if self.flow.holds_anything(&ty) {
            return false;
        }
        let through = self
            .has_through_anyone
            .then(|| self.list_member(told::THROUGH_ANYONE));
        self.flow
            .readers_into(place, through, extra, &mut self.needed_buf);
        if self.needed_buf.is_empty() {
            return false;
        }
        let ordered = self.flow.order.is_relied_on(loc);
        let needed = std::mem::take(&mut self.needed_buf);
        self.fact(out, tag * 2 + usize::from(ordered), &ty, &needed);
        self.needed_buf = needed;
        true
    }

    fn fact(&mut self, out: &mut Writer, tag: usize, ty: &Ty, needed: &[usize]) {
        out.number(tag);
        out.number(self.kind(ty));
        out.number(self.list(needed));
        self.room.places += 1;
    }

    fn classes(&mut self, out: &mut Writer) {
        for c in 0..self.flow.classes.len() {
            if self.flow.class(c) != c
                || self.flow.is_strange(c)
                || self.plan.classes[c].layout == 0
            {
                continue;
            }
            let mut own = Writer::default();
            self.class(&mut own, c);
            let own = own.done();
            if !own.is_empty() {
                out.number(self.plan.classes[c].layout);
                out.raw(&own);
                out.number(0);
            }
        }
        out.number(0);
    }

    /// Plain host-created classes (`own_globals` environments and their fallback metatable) that the
    /// runtime may adopt layout-0 tables into after verifying every watched invariant.
    fn adoptable(&self, out: &mut Writer) {
        let mut layouts: Vec<usize> = self
            .flow
            .adoptable_classes()
            .into_iter()
            .filter(|&c| {
                self.flow.class(c) == c
                    && !self.flow.is_strange(c)
                    && self.plan.classes[c].plain
                    && self.plan.classes[c].layout != 0
                    && self.plan.classes[c].index.is_none()
            })
            .map(|c| self.plan.classes[c].layout)
            .collect();
        layouts.sort_unstable();
        layouts.dedup();
        out.list(&layouts);
    }

    fn class(&mut self, out: &mut Writer, c: ClassId) {
        let class = &self.flow.classes[c];
        let meta = &self.flow.locs[class.meta].ty;
        // Code that needs no look for a metatable is the only one that minds when it goes.
        let bare = meta.is_bottom()
            || meta.has(NIL)
            || class.bare && !self.flow.order.is_relied_on(class.meta);
        let forgets = self.flow.forgets(c);
        for (tag, loc, nil) in [
            (told::ITEMS, class.elem, true),
            (told::OTHERS, class.other, true),
            (told::ANY_NAME, class.all, true),
            (told::META, class.meta, bare),
        ] {
            self.place(out, tag, loc, nil);
        }
        let mut keys = self.flow.locs[class.keys].ty.clone();
        for (name, loc) in &class.fields {
            if !self.flow.locs[*loc].ty.is_bottom() {
                keys.join(&Ty::string(name));
            }
        }
        self.place_of(out, told::KEYS, class.keys, keys, false);
        // What is stored under names only a run knows may be under any.
        let named = self.flow.locs[class.named].ty.clone();
        for (name, needed) in self.absent.get(&c).cloned().unwrap_or_default() {
            if self.flow.find_field(c, &name).is_none() {
                let needed: Vec<FuncId> = needed.into_iter().collect();
                self.fact(out, told::FIELD * 2, &named.clone().or(&Ty::NIL), &needed);
                self.name(out, c, &name);
            }
        }
        let mut fields: Vec<(Name, LocId)> = class.fields.clone();
        fields.sort_unstable();
        for (name, loc) in fields {
            let class = &self.flow.classes[c];
            let there = class.born.contains(&name) || self.flow.order.is_relied_on(loc);
            let mut own = Writer::default();
            let ty = self.flow.locs[loc].ty.clone().or(&named);
            if self.place_of(&mut own, told::FIELD, loc, ty, !there || forgets) {
                out.raw(&own.done());
                self.name(out, c, &name);
            }
        }
    }

    /// The name of a field, and one more than its slot; 0 for a hash entry.
    fn name(&mut self, out: &mut Writer, c: ClassId, name: &Name) {
        let value = (self.value_of)(name);
        self.room.fields += 1;
        out.wide(value);
        out.number(self.slot(c, name).map_or(0, |slot| slot + 1));
    }

    fn slot(&self, c: ClassId, name: &Name) -> Option<usize> {
        let names = &self.plan.layouts[self.plan.classes[c].layout];
        names.iter().position(|own| own.as_ref() == Some(name))
    }

    /// Captured variables: where each is, and what it may hold.
    fn variables(&mut self, out: &mut Writer) {
        for var in 0..self.flow.vars.len() {
            if !self.flow.hir.vars[var].captured {
                continue;
            }
            let own = &self.flow.hir.vars[var];
            let loc = self.flow.vars[var];
            let nil = own.starts_nil && !self.flow.order.is_relied_on(loc);
            let mut fact = Writer::default();
            if self.place(&mut fact, told::VARIABLE, loc, nil) {
                self.room.variables += 1;
                out.number(var + 1);
                out.raw(&fact.done());
                out.number(match self.plan.vars[var].store {
                    Store::Static(k) => k + 1,
                    _ => 0,
                });
            }
        }
        out.number(0);
    }

    /// Places that are no table's: errors, what coroutines pass, the metatables of userdata and of what is decoded; and
    /// what makes tables weak or gives userdata a finalizer, as long as nothing does.
    fn specials(&mut self, out: &mut Writer) {
        for (tag, loc) in self.flow.special_places().into_iter().enumerate() {
            if !self.place(out, told::SPECIAL + tag, loc, true) {
                out.number(0);
            }
        }
        if self.minding.is_empty() {
            return out.number(0);
        }
        self.fact(
            out,
            (told::SPECIAL + told::OBSERVERS) * 2,
            &Ty::NIL,
            self.minding,
        );
    }

    // --- functions ------------------------------------------------------------------------------------------

    /// What each function may be given, and who calls it.
    fn functions(&mut self, out: &mut Writer) {
        self.room.functions = self.flow.hir.funcs.len();
        for (f, func) in self.flow.hir.funcs.iter().enumerate() {
            let info = &self.flow.infos[f];
            let mut flags = 0;
            let entered = self.entered.contains(&f);
            let plan = &self.plan.funcs[f];
            for (flag, set) in [
                (told::REACHED, info.reached),
                (told::ONCE, info.once),
                (told::VARARG, func.vararg),
                (told::ASKS_CALLER, info.asks_caller),
                (told::ENTERED, entered),
                (told::EVALUATED, self.evaluated.contains(&f)),
                (told::MODULE, self.flow.modules.values().any(|m| *m == f)),
                (told::WAITS, plan.yields && !(plan.twin && entered)),
                (told::CAPTURES, !func.captures.is_empty()),
                (told::FINALIZES, self.finalizers.contains(&f)),
                (told::FRAME_BLIND, super::flow::hir_is_frame_blind(func)),
                (told::TAKES_ANY, self.flow.is_resumed_by_strangers(f)),
            ] {
                if set {
                    flags |= flag;
                }
            }
            out.number(flags);
            if !info.reached {
                continue;
            }
            self.room.params += func.params.len();
            for param in &func.params {
                let kind = self.param(*param);
                out.number(kind);
            }
            out.number(0);
            if func.vararg {
                let ty = self.flow.locs[info.extra].ty.clone();
                let kind = self.kind(&ty);
                out.number(kind);
                // How many there are shows as well.
                out.number(info.extra_min);
                out.number(info.extra_max.checked_add(1).unwrap_or(0));
            }
            let env = self.flow.locs[info.env].ty.clone();
            let kind = self.kind(&env);
            out.number(kind);
            self.needed_buf.clear();
            let call_anyone = self.list_member(told::CALL_ANYONE);
            for caller in info.callers.iter().filter(|caller| !caller.tolerant) {
                if caller.func == self.flow.anyone {
                    if self.has_call_anyone {
                        self.needed_buf.push(call_anyone);
                    }
                } else {
                    self.needed_buf.push(caller.func);
                }
            }
            self.needed_buf.sort_unstable();
            self.needed_buf.dedup();
            let callers = std::mem::take(&mut self.needed_buf);
            out.number(self.list(&callers));
            self.needed_buf = callers;
        }
    }

    /// What a parameter may be, plus one; 0 is the end of the list.
    fn param(&mut self, param: VarId) -> usize {
        let ty = self.flow.locs[self.flow.vars[param]].ty.clone();
        self.kind(&ty) + 1
    }
}

/// Whether some number of the kind a type allows is none of its own.
fn is_bounded(ty: &Ty) -> bool {
    ty.num.lo > f64::NEG_INFINITY || ty.num.hi < f64::INFINITY
}

/// Where the host has the functions of which it says what they do: the table and the name, and the number of that. Of
/// two things that it says of one name the last holds.
pub fn promises<'f>(flow: &'f Flow<'_>) -> Vec<(Value, &'f str, u32)> {
    let gives = flow.outside.iter().flat_map(|outside| outside.gives());
    let places: Vec<_> = gives.map(|(place, _)| place).collect();
    (places.iter().enumerate())
        .filter(|(i, place)| !places[i + 1..].contains(place))
        .filter_map(|(i, (table, name))| {
            let promise = flow.promise(HOST + 1 + i as Obj)?;
            Some((Value::table(*table as u32), *name, promise as u32))
        })
        .collect()
}

/// The numbers of the library's tables, by their indexes.
pub fn library_numbers(plan: &Plan) -> Vec<usize> {
    let numbers = plan.classes[..lib::TABLES].iter();
    numbers.map(super::plan::ClassPlan::number).collect()
}

#[cfg(test)]
mod tests {
    use super::super::Folders;
    use super::super::hir::Hir;
    use super::*;
    use crate::rt::codec::{Functions, Reader};

    fn expand_list(lists: &[&'static [u8]], func_count: usize, list_id: usize) -> BTreeSet<usize> {
        let mut out = BTreeSet::new();
        let mut seen = vec![false; lists.len()];
        let mut stack = vec![list_id];
        let mut members = Vec::new();
        while let Some(id) = stack.pop() {
            if std::mem::replace(&mut seen[id], true) {
                continue;
            }
            members.clear();
            Functions::new(lists[id]).read_into(&mut members);
            for &m in &members {
                let m = m as usize;
                if m < func_count {
                    out.insert(m);
                } else {
                    stack.push(m - func_count);
                }
            }
        }
        out
    }

    fn skip_kinds(from: &mut Reader, kinds: usize) {
        for _ in 0..kinds {
            let allows = from.number();
            if allows & told::BOUNDED != 0 {
                let _ = (from.float(), from.float());
            }
            if allows & (told::LISTED | told::BEGINNING) != 0 {
                for _ in 0..from.number() {
                    let _ = from.wide();
                }
            }
            if allows & told::ANY_TABLE == 0 {
                let _ = from.list();
            }
            if allows & told::ANY_FUNCTION == 0 {
                let _ = from.list();
            }
        }
    }

    fn decode_callers(encoded: &'static [u8]) -> (told::Room, Vec<BTreeSet<usize>>) {
        let mut from = Reader::new(encoded);
        let room = told::Room::read(&mut from);
        skip_kinds(&mut from, room.kinds);
        let mut lists = Vec::with_capacity(room.lists);
        for _ in 0..room.lists {
            let count = from.number();
            let begin = encoded.len() - from.left();
            from.skip(count);
            lists.push(&encoded[begin..begin + count]);
        }
        while from.number() != 0 {
            loop {
                let tag = from.number();
                if tag == 0 {
                    break;
                }
                let _ = (from.number(), from.number());
                if tag / 2 == told::FIELD {
                    let _ = (from.wide(), from.number());
                }
            }
        }
        let _ = from.list();
        while from.number() != 0 {
            let _ = (from.number(), from.number(), from.number(), from.number());
        }
        for _ in 0..told::SPECIALS {
            if from.number() != 0 {
                let _ = (from.number(), from.number());
            }
        }
        let mut callers = Vec::with_capacity(room.functions);
        for _ in 0..room.functions {
            let flags = from.number();
            if flags & told::REACHED == 0 {
                callers.push(BTreeSet::new());
                continue;
            }
            while from.number() != 0 {}
            if flags & told::VARARG != 0 {
                let _ = (from.number(), from.number(), from.number());
            }
            let _ = from.number();
            let list_id = from.number();
            callers.push(expand_list(&lists, room.functions, list_id));
        }
        (room, callers)
    }

    #[test]
    fn interned_facts_stay_linear_and_expand_to_exact_callers() {
        const N: usize = 300;
        let mut src = String::from(
            "shared = 1\nlocal fns = { tostring, tonumber, type, next, pairs, ipairs, select, \
             math.abs, math.floor, math.ceil }\n",
        );
        for i in 0..N {
            src.push_str(&format!(
                "function f{i}(k) return k and fns[k](nil) or shared + {i} end\nfns[#fns + 1] = f{i}\n"
            ));
        }
        src.push_str(
            "assert(loadstring('return 1 --' .. tostring(1)))()\n\
             for i = 11, #fns do fns[i](i == 11 and 12 or nil) end\n",
        );

        let mut hir = Hir::default();
        let main = hir.add_chunk(src.as_bytes(), b"=many").expect("parse");
        let mut folders = Folders::default();
        let mut flow = Flow::new(hir, main, &mut folders);
        flow.meet_strangers(&[], false);
        flow.run();
        let (plan, looks) = (Plan::new(&flow), Looks::default());
        let none = HashSet::default();
        let mut next_str = 0u64;
        let bytes = told(
            &flow,
            &plan,
            &looks,
            (&none, &none, &none, &[]),
            &mut |_| {
                next_str += 1;
                next_str
            },
        );
        let leaked: &'static [u8] = bytes.leak();
        let (room, decoded_callers) = decode_callers(leaked);
        assert!(leaked.len() < 40_000, "facts len: {}", leaked.len());
        assert!(
            room.bytes(plan.layouts.len()) < 200_000,
            "room bytes: {}",
            room.bytes(plan.layouts.len())
        );

        let anyone_callers: BTreeSet<usize> = flow.infos[flow.anyone]
            .callers
            .iter()
            .filter(|c| !c.tolerant)
            .map(|c| c.func)
            .collect();
        assert!(anyone_callers.len() >= N);
        for f in 0..flow.hir.funcs.len() {
            let info = &flow.infos[f];
            let mut expected = BTreeSet::new();
            if info.reached {
                for caller in info.callers.iter().filter(|c| !c.tolerant) {
                    if caller.func == flow.anyone {
                        expected.extend(&anyone_callers);
                    } else {
                        expected.insert(caller.func);
                    }
                }
            }
            assert_eq!(decoded_callers[f], expected, "caller mismatch on func {f}");
        }
    }
}
