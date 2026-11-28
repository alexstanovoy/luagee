//! The table library, with LuaJIT's 5.1 extras (`foreach`, `foreachi`, `getn`, `maxn`); every element moved or
//! compared is paid in fuel.

use crate::table::NextError;
use crate::value::{LocalHandle, SlotVal};
use crate::vm::{Args, LuaError, Vm};

pub(super) fn open(vm: &mut Vm) -> Result<(), LuaError> {
    let library = vm.library(
        "table",
        &[
            ("concat", concat),
            ("foreach", foreach),
            ("foreachi", foreachi),
            ("getn", getn),
            ("insert", insert),
            ("maxn", maxn),
            ("move", move_range),
            ("remove", remove),
            ("sort", sort),
        ],
    )?;
    // LuaJIT 2.1's extension modules: `require "table.new"` and `require "table.clear"` give the function and put it
    // in `table`, through package.preload as in LuaJIT.
    let SlotVal::Table(package) = vm.get_field(vm.loaded, "package")? else {
        unreachable!("the base library opens package first")
    };
    let SlotVal::Table(preload) = vm.get_field(package, "preload")? else {
        unreachable!("package has its preload table")
    };
    for (module, name, f) in [
        ("table.new", "new", new as super::Native),
        ("table.clear", "clear", clear),
    ] {
        let function = vm.native(name, f, Vec::new())?;
        let field = vm.new_string_slot(name.as_bytes())?;
        let loader = vm.native(
            module,
            extension,
            vec![SlotVal::Table(library), field, function],
        )?;
        vm.set_field(preload, module, loader)?;
    }
    Ok(())
}

/// The loader of an extension module: puts its function in `table` and returns it.
fn extension(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let (SlotVal::Table(library), field, function) = (
        vm.native_upvalue(args, 0),
        vm.native_upvalue(args, 1),
        vm.native_upvalue(args, 2),
    ) else {
        unreachable!("an extension loader is made with the table library")
    };
    vm.raw_set_checked(library, field, function)?;
    vm.results_slots(&[function])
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
    Ok(0)
}

fn get(vm: &Vm, t: LocalHandle, i: i64) -> SlotVal {
    vm.heap.tables.get(t).get_int(i, &vm.heap.hasher)
}

fn set(vm: &mut Vm, t: LocalHandle, i: i64, value: SlotVal) -> Result<(), LuaError> {
    vm.raw_set_checked(t, SlotVal::Number(i as f64), value)?;
    Ok(())
}

fn length(vm: &Vm, t: LocalHandle) -> i64 {
    vm.heap.table(t).border() as i64
}

fn getn(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    // LuaJIT's fast path sees a missing argument as nil.
    if args.count == 0 {
        return Err(vm.arg_error(args, 0, "table expected, got nil"));
    }
    let t = vm.check_table_local(args, 0)?;
    let n = length(vm, t);
    vm.results_slots(&[SlotVal::Number(n as f64)])
}

fn maxn(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let t = vm.check_table_local(args, 0)?;
    // The scan stops where the fuel left stops paying for it, and is paid as it went.
    let per_fuel = crate::vm::VALUES_PER_FUEL;
    let affordable = vm.heap.fuel.affordable(per_fuel);
    let Some((most, visited)) = vm.heap.table(t).max_integer_key(affordable) else {
        return Err(vm.heap.fuel.exhaust());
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
            set(vm, t, n + 1, value)?;
        }
        3 => {
            let position = vm.check_integer(args, 1)?;
            let value = vm.arg_slot(args, 2);
            if position <= n {
                // Every element from `position` to `n` moves: paid before one moves.
                let moves = (i128::from(n) - i128::from(position) + 1)
                    .clamp(0, i128::from(u64::MAX)) as u64;
                vm.charge_fuel(moves)?;
                for i in (position..=n).rev() {
                    let moved = get(vm, t, i);
                    set(vm, t, i + 1, moved)?;
                }
            }
            set(vm, t, position, value)?;
        }
        _ => return Err(vm.error("wrong number of arguments to 'insert'")),
    }
    Ok(0)
}

fn remove(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    // LuaJIT's fast path sees a missing argument as nil.
    if args.count == 0 {
        return Err(vm.arg_error(args, 0, "table expected, got nil"));
    }
    let t = vm.check_table_local(args, 0)?;
    let n = length(vm, t);
    let position = vm.opt_integer(args, 1, n)?;
    // LuaJIT removes nothing (and returns nothing) outside 1..n.
    if position < 1 || position > n {
        return Ok(0);
    }
    let removed = get(vm, t, position);
    vm.charge_fuel((n - position).max(0) as u64)?;
    for i in position..n {
        let moved = get(vm, t, i + 1);
        set(vm, t, i, moved)?;
    }
    if position <= n {
        set(vm, t, n, SlotVal::Nil)?;
    }
    vm.results_slots(&[removed])
}

/// LuaJIT's extension uses raw signed-32-bit keys, even when the loop controls are doubles.
fn move_range(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    if args.count == 0 {
        return Err(vm.arg_error(args, 0, "table expected, got nil"));
    }
    let source = vm.check_table_local(args, 0)?;
    let first = move_control(vm, args, 1)?;
    let last = move_control(vm, args, 2)?;
    let target = move_control(vm, args, 3)?;
    let destination = if vm.arg_slot(args, 4) == SlotVal::Nil {
        source
    } else {
        vm.check_table_local(args, 4)?
    };
    if last >= first {
        let backward = target > first
            && target <= last
            && vm.equal(SlotVal::Table(destination), SlotVal::Table(source))?;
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
    }
    vm.results_slots(&[SlotVal::Table(destination)])
}

fn move_control(vm: &mut Vm, args: Args, argument: usize) -> Result<f64, LuaError> {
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
    let separator: std::rc::Rc<[u8]> = match vm.opt_string_local(args, 1)? {
        Some(s) => vm.heap.string_rc(s),
        None => std::rc::Rc::from(&[][..]),
    };
    let first = vm.opt_integer(args, 2, 1)?;
    let last = match vm.arg_slot(args, 3) {
        SlotVal::Nil => length(vm, t),
        _ => vm.check_integer(args, 3)?,
    };
    vm.with_buf(|vm, out| {
        for i in first..=last {
            vm.charge_fuel(1)?;
            match get(vm, t, i) {
                SlotVal::String(s) => {
                    let piece = vm.heap.string_rc(s);
                    out.extend(vm, &piece)?;
                }
                SlotVal::Number(n) => out.extend_number(vm, n)?,
                other => {
                    let message = format!(
                        "invalid value ({}) at index {i} in table for 'concat'",
                        other.type_name()
                    );
                    return Err(vm.error(message));
                }
            }
            if i < last {
                out.extend(vm, &separator)?;
            }
        }
        vm.push_string(out.as_slice())
    })
}

fn foreach(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let t = vm.check_table_local(args, 0)?;
    let f = vm.arg_slot(args, 1);
    let mut vm = vm.root_guard();
    let key_slot = vm.push_root(SlotVal::Nil)?;
    let mut key = SlotVal::Nil;
    loop {
        // Each entry and each empty slot stepped over costs a fuel, paid for before the walk reaches it.
        vm.charge_fuel(1)?;
        let affordable = vm.heap.fuel.affordable(1);
        let heap = &vm.heap;
        let (found, skipped) = match heap.table(t).next(key, || heap.key_hash(key), affordable) {
            Ok(step) => step,
            Err(NextError::Unaffordable) => return Err(vm.heap.fuel.exhaust()),
            Err(NextError::InvalidKey) => return Ok(0),
        };
        if skipped > 0 {
            vm.charge_fuel(skipped as u64)?;
        }
        let Some((k, v)) = found else { return Ok(0) };
        // Keep `k` rooted across the callback so deleting `t[k]` and collecting cannot sweep it.
        vm.set_root(key_slot, k);
        let result = vm.call_meta(f, &[k, v])?;
        if result != SlotVal::Nil {
            return vm.results_slots(&[result]);
        }
        key = k;
    }
}

fn foreachi(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let t = vm.check_table_local(args, 0)?;
    let f = vm.arg_slot(args, 1);
    let n = length(vm, t);
    for i in 1..=n {
        let value = get(vm, t, i);
        let result = vm.call_meta(f, &[SlotVal::Number(i as f64), value])?;
        if result != SlotVal::Nil {
            return vm.results_slots(&[result]);
        }
    }
    Ok(0)
}

// --- sort: Lua 5.1's quicksort, comparisons through the comparator or `<`. -----------------------------------

fn less(vm: &mut Vm, comparator: SlotVal, a: SlotVal, b: SlotVal) -> Result<bool, LuaError> {
    vm.charge_fuel(1)?;
    if comparator == SlotVal::Nil {
        vm.less_than(a, b)
    } else {
        Ok(vm.call_meta(comparator, &[a, b])?.is_truthy())
    }
}

fn sort(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let t = vm.check_table_local(args, 0)?;
    let comparator = vm.arg_slot(args, 1);
    if !matches!(comparator, SlotVal::Nil | SlotVal::Function(_)) {
        return Err(vm.arg_type_error(args, 1, "function"));
    }
    let n = length(vm, t);
    // The pivot is kept rooted while comparators run, so the collector sees it.
    let mut vm = vm.root_guard();
    let pivot_slot = vm.push_root(SlotVal::Nil)?;
    let mut ranges = vec![(1i64, n)];
    while let Some((mut low, mut high)) = ranges.pop() {
        while low < high {
            let (a, b) = (get(&vm, t, low), get(&vm, t, high));
            if less(&mut vm, comparator, b, a)? {
                swap(&mut vm, t, low, high)?;
            }
            if high - low == 1 {
                break;
            }
            let middle = (low + high) / 2;
            let (a, b) = (get(&vm, t, middle), get(&vm, t, low));
            if less(&mut vm, comparator, a, b)? {
                swap(&mut vm, t, middle, low)?;
            } else {
                let (a, b) = (get(&vm, t, high), get(&vm, t, middle));
                if less(&mut vm, comparator, a, b)? {
                    swap(&mut vm, t, middle, high)?;
                }
            }
            if high - low == 2 {
                break;
            }
            let pivot = get(&vm, t, middle);
            vm.set_root(pivot_slot, pivot);
            swap(&mut vm, t, middle, high - 1)?;
            let (mut i, mut j) = (low, high - 1);
            loop {
                i += 1;
                while {
                    let v = get(&vm, t, i);
                    less(&mut vm, comparator, v, pivot)?
                } {
                    if i >= high {
                        return Err(vm.error("invalid order function for sorting"));
                    }
                    i += 1;
                }
                j -= 1;
                while {
                    let v = get(&vm, t, j);
                    less(&mut vm, comparator, pivot, v)?
                } {
                    if j <= low {
                        return Err(vm.error("invalid order function for sorting"));
                    }
                    j -= 1;
                }
                if j < i {
                    break;
                }
                swap(&mut vm, t, i, j)?;
            }
            swap(&mut vm, t, high - 1, i)?;
            // Sort the smaller part next, the larger one later, so the pending ranges stay few.
            if i - low < high - i {
                ranges.push((i + 1, high));
                high = i - 1;
            } else {
                ranges.push((low, i - 1));
                low = i + 1;
            }
        }
    }
    Ok(0)
}

fn swap(vm: &mut Vm, t: LocalHandle, i: i64, j: i64) -> Result<(), LuaError> {
    let (a, b) = (get(vm, t, i), get(vm, t, j));
    set(vm, t, i, b)?;
    set(vm, t, j, a)
}
