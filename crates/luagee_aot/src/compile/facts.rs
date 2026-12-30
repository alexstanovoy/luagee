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
use super::ty::{BUILTIN, FUNCTION, HOST, NIL, NUM, STR, Ty};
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
    /// Those the collector may call in the middle of compiled code.
    finalizers: &'a HashSet<FuncId>,
    /// Those that go by it that nobody sees the collector at work.
    minding: &'a [FuncId],
    /// By place: extra functions that `emit` noted looking at.
    looked: HashMap<LocId, Vec<FuncId>>,
    /// Reached functions that call through `flow.anyone`, sorted.
    through_anyone: Vec<FuncId>,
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
    (entered, finalizers, minding): (&HashSet<FuncId>, &HashSet<FuncId>, &[FuncId]),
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
    let through_anyone: Vec<FuncId> = flow
        .through_anyone
        .iter()
        .copied()
        .filter(|&f| flow.infos[f].reached)
        .collect();
    let mut facts = Facts {
        flow,
        plan,
        kinds: Vec::new(),
        known: HashMap::default(),
        entered,
        finalizers,
        minding,
        looked,
        through_anyone,
        needed_buf: Vec::new(),
        absent,
        value_of,
    };
    let mut rest = Writer::default();
    facts.classes(&mut rest);
    facts.adoptable(&mut rest);
    facts.variables(&mut rest);
    facts.specials(&mut rest);
    facts.functions(&mut rest);
    let mut all = Writer::default();
    all.number(facts.kinds.len());
    let mut bytes = all.done();
    facts.kinds.iter().for_each(|kind| bytes.extend(kind));
    bytes.extend(rest.done());
    bytes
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
    // --- kinds ----------------------------------------------------------------------------------------------

    /// The number of what a type allows; kinds that are the same are written once.
    fn kind(&mut self, ty: &Ty) -> usize {
        let written = self.write_kind(ty);
        let next = self.kinds.len();
        *self.known.entry(written).or_insert_with_key(|written| {
            self.kinds.push(written.clone());
            next
        })
    }

    fn write_kind(&mut self, ty: &Ty) -> Vec<u8> {
        let mut out = Writer::default();
        let strange = ty.classes().any(|c| self.flow.is_strange(c));
        let host = ty.functions().last().is_some_and(|f| *f >= HOST);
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
            out.list(&numbers);
        }
        if !host {
            let number = |f: &u32| match *f {
                BUILTIN.. => (f - BUILTIN) as usize * 2 + 1,
                _ => (f - FUNCTION) as usize * 2,
            };
            let mut numbers: Vec<usize> = ty.functions().iter().map(number).collect();
            numbers.sort_unstable();
            out.list(&numbers);
        }
        out.done()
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
        self.flow
            .readers_into(place, &self.through_anyone, extra, &mut self.needed_buf);
        if self.needed_buf.is_empty() {
            return false;
        }
        let kind = self.kind(&ty);
        let ordered = self.flow.order.is_relied_on(loc);
        out.number(tag * 2 + usize::from(ordered));
        out.number(kind);
        out.functions(&self.needed_buf);
        true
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
                let kind = self.kind(&named.clone().or(&Ty::NIL));
                out.number(told::FIELD * 2);
                out.number(kind);
                out.functions(&needed.into_iter().collect::<Vec<_>>());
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
        out.number((told::SPECIAL + told::OBSERVERS) * 2);
        let nothing = self.kind(&Ty::NIL);
        out.number(nothing);
        out.functions(self.minding);
    }

    // --- functions ------------------------------------------------------------------------------------------

    /// What each function may be given, and who calls it.
    fn functions(&mut self, out: &mut Writer) {
        let mut anyone_callers: Vec<FuncId> = self.flow.infos[self.flow.anyone]
            .callers
            .iter()
            .map(|caller| caller.func)
            .collect();
        anyone_callers.sort_unstable();
        anyone_callers.dedup();
        out.number(self.flow.hir.funcs.len());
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
                (told::MODULE, self.flow.modules.values().any(|m| *m == f)),
                (told::WAITS, plan.yields && !(plan.twin && entered)),
                (told::CAPTURES, !func.captures.is_empty()),
                (told::FINALIZES, self.finalizers.contains(&f)),
                (told::FRAME_BLIND, super::flow::hir_is_frame_blind(func)),
            ] {
                if set {
                    flags |= flag;
                }
            }
            out.number(flags);
            if !info.reached {
                continue;
            }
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
            let mut saw_anyone = false;
            for caller in &info.callers {
                if caller.func == self.flow.anyone {
                    saw_anyone = true;
                } else {
                    self.needed_buf.push(caller.func);
                }
            }
            if saw_anyone {
                self.needed_buf.extend_from_slice(&anyone_callers);
            }
            self.needed_buf.sort_unstable();
            self.needed_buf.dedup();
            out.functions(&self.needed_buf);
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

/// The numbers of the library's tables, by their indexes.
pub fn library_numbers(plan: &Plan) -> Vec<usize> {
    let numbers = plan.classes[..lib::TABLES].iter();
    numbers.map(super::plan::ClassPlan::number).collect()
}
