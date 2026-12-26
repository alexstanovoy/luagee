//! The table library, with LuaJIT's 5.1 extras (`foreach`, `foreachi`, `getn`, `maxn`); every element moved or
//! compared is paid in fuel.

use crate::heap::ResumableBuiltin;
use crate::value::{LocalHandle, SlotVal};
use crate::vm::{Args, LuaError, Vm};

pub(super) fn open(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    let library = vm.library_with_resumable(
        "table",
        &[
            ("concat", concat),
            ("getn", getn),
            ("insert", insert),
            ("maxn", maxn),
            ("remove", remove),
        ],
        &[
            ("foreach", ResumableBuiltin::TableForeach),
            ("foreachi", ResumableBuiltin::TableForeachi),
            ("move", ResumableBuiltin::TableMove),
            ("sort", ResumableBuiltin::TableSort),
        ],
    )?;
    register_preloads(vm, library)?;
    Ok(library)
}

/// Registers lazy `package.preload["table.*"]` extension loaders when `package.preload` is present.
pub(super) fn register_preloads(vm: &mut Vm, library: LocalHandle) -> Result<(), LuaError> {
    // LuaJIT 2.1 / OpenResty extension modules: `require "table.new"`, `"table.clear"`, `"table.nkeys"`,
    // `"table.isempty"`, `"table.isarray"`, `"table.clone"` return the function and attach it to `table`,
    // registered lazily through `package.preload` so unused extensions keep cold-start memory tiny.
    if let SlotVal::Table(package) = vm.get_field(vm.loaded, "package")? {
        if let SlotVal::Table(preload) = vm.get_field(package, "preload")? {
            let lib_uv = vec![SlotVal::Table(library)];
            for (module, loader_fn) in [
                ("table.new", load_new as super::Native),
                ("table.clear", load_clear),
                ("table.nkeys", load_nkeys),
                ("table.isempty", load_isempty),
                ("table.isarray", load_isarray),
                ("table.clone", load_clone),
            ] {
                let loader = vm.native(module, loader_fn, lib_uv.clone())?;
                vm.set_field(preload, module, loader)?;
            }
        }
    }
    Ok(())
}

/// Instantiates a lazy table extension on `require`, attaches it to `table`, and returns it.
fn load_extension(
    vm: &mut Vm,
    args: Args,
    name: &'static str,
    f: super::Native,
) -> Result<usize, LuaError> {
    let SlotVal::Table(library) = vm.native_upvalue(args, 0) else {
        unreachable!("an extension loader is made with the table library")
    };
    let function = vm.native(name, f, Vec::new())?;
    vm.set_field(library, name, function)?;
    vm.results_slots(&[function])
}

fn load_new(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    load_extension(vm, args, "new", new)
}

fn load_clear(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    load_extension(vm, args, "clear", clear)
}

fn load_nkeys(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    load_extension(vm, args, "nkeys", nkeys)
}

fn load_isempty(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    load_extension(vm, args, "isempty", isempty)
}

fn load_isarray(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    load_extension(vm, args, "isarray", isarray)
}

fn load_clone(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    load_extension(vm, args, "clone", clone)
}

/// The most array items or other keys `table.new` reserves room for: its sizes are hints, and a script must not make
/// the interpreter reserve storage it never fills.
const NEW_HINT: i64 = 1 << 12;

/// `table.new(narray, nhash)`: an empty table, with room reserved as the hints ask (up to a bound).
fn new(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let array = vm.check_integer(args, 0)?.clamp(0, NEW_HINT) as usize;
    let hash = vm.check_integer(args, 1)?.clamp(0, NEW_HINT) as usize;
    let table = vm.allocate_table(array, hash)?;
    vm.results_slots(&[SlotVal::Table(table)])
}

/// `table.clear(t)`: removes every key, keeping the table's storage.
fn clear(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let t = vm.check_table_local(args, 0)?;
    vm.charge_fuel(vm.heap.table(t).slots() as u64 / crate::vm::VALUES_PER_FUEL as u64)?;
    vm.heap.tables.get_mut(t).clear();
    if vm.heap.phase == crate::heap::Phase::Marking {
        vm.heap.weak_dirty = true;
        vm.heap.weak_modes_dirty = true;
    }
    Ok(0)
}

/// `table.nkeys(t)`: total number of non-nil keys (array + hash) in `t`.
fn nkeys(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let t = vm.check_table_local(args, 0)?;
    let per_fuel = crate::vm::VALUES_PER_FUEL;
    let affordable = vm.heap.fuel.affordable(per_fuel);
    let Some((count, visited)) = vm.heap.table(t).nkeys(affordable) else {
        return Err(LuaError::Limit(vm.heap.fuel.exhaust()));
    };
    vm.charge_fuel((visited / per_fuel) as u64)?;
    vm.results_slots(&[SlotVal::Number(count as f64)])
}

/// `table.isempty(t)`: `true` iff `t` has zero non-nil keys.
fn isempty(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let t = vm.check_table_local(args, 0)?;
    let per_fuel = crate::vm::VALUES_PER_FUEL;
    let affordable = vm.heap.fuel.affordable(per_fuel);
    let Some((empty, visited)) = vm.heap.table(t).is_empty_bounded(affordable) else {
        return Err(LuaError::Limit(vm.heap.fuel.exhaust()));
    };
    vm.charge_fuel((visited / per_fuel) as u64)?;
    vm.results_slots(&[SlotVal::Boolean(empty)])
}

/// `table.isarray(t)`: `true` iff `t` is empty or contains only contiguous positive integer keys `1..=n`.
fn isarray(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let t = vm.check_table_local(args, 0)?;
    let per_fuel = crate::vm::VALUES_PER_FUEL;
    let affordable = vm.heap.fuel.affordable(per_fuel);
    let Some((array, visited)) = vm.heap.table(t).is_array_bounded(affordable) else {
        return Err(LuaError::Limit(vm.heap.fuel.exhaust()));
    };
    vm.charge_fuel((visited / per_fuel) as u64)?;
    vm.results_slots(&[SlotVal::Boolean(array)])
}

/// `table.clone(t)`: shallow copy of `t` (array + hash entries, no metatable).
fn clone(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let t = vm.check_table_local(args, 0)?;
    let per_fuel = crate::vm::VALUES_PER_FUEL;
    let affordable = vm.heap.fuel.affordable(per_fuel);
    let Some((array_end, live_hash, visited)) = vm.heap.table(t).live_shape(affordable) else {
        return Err(LuaError::Limit(vm.heap.fuel.exhaust()));
    };
    vm.charge_fuel((visited / per_fuel) as u64)?;
    let copy_work = array_end.saturating_add(live_hash);
    vm.charge_fuel(crate::vm::ALLOCATION_FUEL + (copy_work / per_fuel) as u64)?;
    crate::work::visit(crate::work::Work::Slots, copy_work);
    let cloned = vm.heap.clone_table(t, array_end, live_hash)?;
    vm.results_slots(&[SlotVal::Table(cloned)])
}

pub(crate) fn get(vm: &Vm, t: LocalHandle, i: i64) -> SlotVal {
    vm.heap.tables.get(t).get_int(i, &vm.heap.hasher)
}

pub(crate) fn set(vm: &mut Vm, t: LocalHandle, i: i64, value: SlotVal) -> Result<(), LuaError> {
    vm.raw_set_checked(t, SlotVal::Number(i as f64), value)?;
    Ok(())
}

pub(crate) fn length(vm: &Vm, t: LocalHandle) -> i64 {
    vm.heap.table(t).border() as i64
}

/// LuaJIT's fast path sees a missing first table argument as `nil` rather than `no value`.
pub(crate) fn check_table_nil(vm: &mut Vm, args: Args) -> Result<LocalHandle, LuaError> {
    if args.count == 0 {
        return Err(vm.arg_error(args, 0, "table expected, got nil"));
    }
    vm.check_table_local(args, 0)
}

fn getn(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let t = check_table_nil(vm, args)?;
    let n = length(vm, t);
    vm.results_slots(&[SlotVal::Number(n as f64)])
}

fn maxn(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let t = vm.check_table_local(args, 0)?;
    // The scan stops where the fuel left stops paying for it, and is paid as it went.
    let per_fuel = crate::vm::VALUES_PER_FUEL;
    let affordable = vm.heap.fuel.affordable(per_fuel);
    let Some((most, visited)) = vm.heap.table(t).max_integer_key(affordable) else {
        return Err(LuaError::Limit(vm.heap.fuel.exhaust()));
    };
    vm.charge_fuel((visited / per_fuel) as u64)?;
    vm.results_slots(&[SlotVal::Number(most)])
}

fn insert(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let t = vm.check_table_local(args, 0)?;
    let n = length(vm, t);
    match args.count {
        2 => {
            let value = vm.arg_slot(args, 1);
            let n_idx = n as usize;
            let tbl = vm.heap.tables.get_mut(t);
            if n_idx < tbl.array().len() {
                vm.charge_fuel(1)?;
                vm.heap.barrier(value);
                if vm.heap.phase == crate::heap::Phase::Marking
                    && vm.heap.weak_mode(t) != crate::table::WeakMode::Strong
                {
                    vm.heap.weak_dirty = true;
                }
                vm.heap.tables.get_mut(t).array_mut()[n_idx] = value;
            } else if !value.is_nil() && vm.heap.fuel.left >= 2 && tbl.try_append_fast(n_idx, value)
            {
                vm.heap.fuel.left -= 2;
                vm.heap.barrier(value);
                if vm.heap.phase == crate::heap::Phase::Marking
                    && vm.heap.weak_mode(t) != crate::table::WeakMode::Strong
                {
                    vm.heap.weak_dirty = true;
                }
            } else {
                set(vm, t, n + 1, value)?;
            }
        }
        3 => {
            let position = vm.check_integer(args, 1)?;
            let value = vm.arg_slot(args, 2);
            if position <= n {
                // Every element from `position` to `n` moves: paid before one moves.
                let moves = (i128::from(n) - i128::from(position) + 1)
                    .clamp(0, i128::from(u64::MAX)) as u64;
                vm.charge_fuel(moves)?;
                if position >= 1 {
                    let pos_idx = (position - 1) as usize;
                    let n_idx = n as usize;
                    // Write the tail element `t[n + 1] = t[n]` through the full budgeted path so
                    // array growth, hash migration, sparse demotion, and memory limits stay exact.
                    let last = vm.heap.tables.get(t).array()[n_idx - 1];
                    set(vm, t, n + 1, last)?;
                    let remaining = moves - 1;
                    if remaining > 0 {
                        if n_idx <= vm.heap.tables.get(t).array().len() {
                            vm.charge_fuel(remaining)?;
                            if vm.heap.phase == crate::heap::Phase::Marking {
                                if vm.heap.weak_mode(t) != crate::table::WeakMode::Strong {
                                    vm.heap.weak_dirty = true;
                                }
                                for idx in pos_idx..n_idx - 1 {
                                    let moved = vm.heap.tables.get(t).array()[idx];
                                    vm.heap.barrier(moved);
                                }
                            }
                            vm.heap
                                .tables
                                .get_mut(t)
                                .array_mut()
                                .copy_within(pos_idx..n_idx - 1, pos_idx + 1);
                        } else {
                            // Sparse array was demoted to hash during `set(vm, t, n + 1, last)`.
                            for i in (position..n).rev() {
                                let moved = get(vm, t, i);
                                set(vm, t, i + 1, moved)?;
                            }
                        }
                    }
                } else {
                    for i in (position..=n).rev() {
                        let moved = get(vm, t, i);
                        set(vm, t, i + 1, moved)?;
                    }
                }
            }
            set(vm, t, position, value)?;
        }
        _ => return Err(vm.error("wrong number of arguments to 'insert'")),
    }
    Ok(0)
}

fn remove(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let t = check_table_nil(vm, args)?;
    let n = length(vm, t);
    let position = vm.opt_integer(args, 1, n)?;
    // LuaJIT removes nothing (and returns nothing) outside 1..n.
    if position < 1 || position > n {
        return Ok(0);
    }
    let pos_idx = (position - 1) as usize;
    let n_idx = n as usize;
    let removed = vm.heap.tables.get(t).array()[pos_idx];
    let moves = (n - position) as u64;
    // Exact fuel parity: upfront shift fuel (`moves`) + `moves` writes + final nil write (`1`).
    vm.charge_fuel(moves.saturating_mul(2).saturating_add(1))?;
    if vm.heap.phase == crate::heap::Phase::Marking {
        if vm.heap.weak_mode(t) != crate::table::WeakMode::Strong {
            vm.heap.weak_dirty = true;
        }
        for idx in (pos_idx + 1)..n_idx {
            let moved = vm.heap.tables.get(t).array()[idx];
            vm.heap.barrier(moved);
        }
    }
    let arr = vm.heap.tables.get_mut(t).array_mut();
    if pos_idx + 1 < n_idx {
        arr.copy_within(pos_idx + 1..n_idx, pos_idx);
    }
    arr[n_idx - 1] = SlotVal::Nil;
    vm.results_slots(&[removed])
}

/// Executes `table.move`'s bounded raw-key copy loop once direction (`backward`) is resolved.
pub(crate) fn move_copy_range(
    vm: &mut Vm,
    source: LocalHandle,
    destination: LocalHandle,
    first: f64,
    last: f64,
    target: f64,
    backward: bool,
) -> Result<(), LuaError> {
    let step = if backward { -1.0 } else { 1.0 };
    // One extra step covers rounding when a fractional control crosses an integer binade.
    let count = crate::number::add(crate::number::sub(last, first).floor(), 2.0);
    // A control that cannot advance would loop forever in the reference. Exhaust fuel before writing.
    let work = if !count.is_finite()
        || crate::number::add(first, step) == first
        || crate::number::add(last, step) == last
    {
        u64::MAX
    } else {
        count as u64
    };
    vm.charge_fuel(work)?;
    let difference = crate::number::sub(target, first);
    let mut index = if backward { last } else { first };
    for _ in 0..work {
        if (backward && index < first) || (!backward && index > last) {
            break;
        }
        let value = get(vm, source, move_key(index));
        set(
            vm,
            destination,
            move_key(crate::number::add(index, difference)),
            value,
        )?;
        let next = crate::number::add(index, step);
        if next == index {
            // Rounding can stall inside the range even when both endpoints can advance.
            vm.charge_fuel(u64::MAX)?;
        }
        index = next;
    }
    Ok(())
}

pub(crate) fn move_control(vm: &mut Vm, args: Args, argument: usize) -> Result<f64, LuaError> {
    if argument >= args.count {
        return Err(vm.arg_error(args, argument, "number expected, got nil"));
    }
    vm.check_number(args, argument)
}

fn move_key(index: f64) -> i64 {
    i64::from(crate::number::to_int32_indefinite(index))
}

fn concat(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let t = vm.check_table_local(args, 0)?;
    // Shared, not copied: the range may be empty and the separator never used.
    let separator = vm.opt_string_arc(args, 1)?;
    let separator = separator.as_deref().unwrap_or(b"");
    let first = vm.opt_integer(args, 2, 1)?;
    let last = match vm.arg_slot(args, 3) {
        SlotVal::Nil => length(vm, t),
        _ => vm.check_integer(args, 3)?,
    };
    vm.with_buf(|vm, out| {
        for i in first..=last {
            vm.charge_fuel(1)?;
            let value = get(vm, t, i);
            if !out.extend_value(vm, value)? {
                let message = format!(
                    "invalid value ({}) at index {i} in table for 'concat'",
                    value.type_name()
                );
                return Err(vm.error(message));
            }
            if i < last {
                out.extend(vm, separator)?;
            }
        }
        vm.push_string(out.as_slice())
    })
}

pub(crate) fn swap(vm: &mut Vm, t: LocalHandle, i: i64, j: i64) -> Result<(), LuaError> {
    let (a, b) = (get(vm, t, i), get(vm, t, j));
    set(vm, t, i, b)?;
    set(vm, t, j, a)
}

#[cfg(test)]
mod tests {
    use crate::{GcStress, Keys, Limits, Lua, Value};

    #[test]
    fn table_insert_and_remove_shifts_preserve_objects_order_and_gc_barriers() {
        for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
            let mut lua = Lua::new(
                Limits::DEFAULT,
                Keys {
                    hash: [31, 47],
                    random: 0,
                },
            )
            .unwrap();
            lua.set_gc_stress(stress);
            let out = lua
                .exec(
                    "table_shift",
                    br#"
                    local t = {}
                    for i = 1, 40 do
                        table.insert(t, { i })
                    end
                    assert(#t == 40)
                    -- Insert at front, middle, and tail.
                    table.insert(t, 1, { 0 })
                    table.insert(t, 21, { 999 })
                    table.insert(t, #t + 1, { 41 })
                    assert(t[1][1] == 0 and t[2][1] == 1 and t[21][1] == 999 and t[43][1] == 41)
                    -- Non-positive position uses hash fallback and shifts from 0..=#t0.
                    local t0 = { [0] = { -2 }, { 10 } }
                    table.insert(t0, 0, { -1 })
                    assert(t0[0][1] == -1 and t0[1][1] == -2 and t0[2][1] == 10)
                    -- Remove from front, middle, tail, and out-of-range.
                    assert(table.remove(t, 1)[1] == 0)
                    assert(table.remove(t, 20)[1] == 999)
                    assert(table.remove(t)[1] == 41)
                    assert(table.remove(t, 0) == nil)
                    assert(table.remove(t, 999) == nil)
                    assert(#t == 40)
                    for i = 1, 40 do
                        assert(t[i][1] == i, i)
                    end
                    -- Weak-value table shifted during GC still clears dead entries and preserves live ones.
                    local zero, a, pinned, c = { 0 }, { 1 }, { 77 }, { 3 }
                    local w = setmetatable({ a, pinned, c }, { __mode = "v" })
                    table.insert(w, 1, zero)
                    assert(table.remove(w, 1) == zero)
                    a, c = nil, nil
                    collectgarbage("collect")
                    assert(w[1] == nil and w[2] == pinned and w[3] == nil)
                    return true
                "#,
                )
                .unwrap();
            assert_eq!(out, vec![Value::Boolean(true)], "{stress:?}");
        }
    }
}
