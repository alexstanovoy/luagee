//! What only generated code calls: table constructors, value lists, the steps of `pairs`.

use super::call::Args;
use super::error::{R, Site, Thrown};
use super::explain::Explaining;
use super::memory::bytes_of;
use super::value::{NIL, Value};
use super::{Limits, MARGIN, MathMode, Tm, Vm, fuel, lib};
use luagee_core::{Limit, module_name, shown};

/// Where a `pairs` loop is: a position, good as long as the array part keeps its length.
#[derive(Clone, Copy, Debug)]
pub struct Cursor {
    position: usize,
    len: usize,
    key: Value,
}

impl Default for Cursor {
    fn default() -> Cursor {
        Cursor {
            position: 0,
            len: usize::MAX,
            key: NIL,
        }
    }
}

/// An integer argument that is not there: no number is this one.
pub const UNSET: i64 = i64::MIN + 1;

impl Vm {
    /// The next key and value of a `pairs` loop.
    #[inline(always)]
    pub fn advance(&mut self, t: Value, at: &mut Cursor) -> R<Option<(Value, Value)>> {
        let table = &self.tables[t.at()];
        if at.len != table.arr.len() && at.position > 0 {
            // The loop's body grew the array part: find the key again.
            let Some(pos) = table.position(at.key, self.seed) else {
                return Ok(None);
            };
            at.position = pos;
        }
        let from = at.position;
        let found = table.at(from);
        let slots = table.slots();
        let arr_len = table.arr.len();
        let Some((key, value, position)) = found else {
            let skipped = slots.saturating_sub(from);
            if skipped > 0 {
                self.pay(skipped)?;
            }
            return Ok(None);
        };
        let skipped = position - from - 1;
        if skipped > 0 {
            self.pay(skipped)?;
        }
        *at = Cursor {
            position,
            len: arr_len,
            key,
        };
        Ok(Some((key, value)))
    }

    /// Sets a constant field kept as a hash entry.
    #[inline]
    pub fn put_field(&mut self, t: Value, key: Value, hint: usize, value: Value) -> R<()> {
        if key != super::Tm::Mode.name() {
            let watching = self.is_watching();
            let table = &mut self.tables[t.at()];
            let track_revive = watching && table.has_slots() && value != NIL;
            if let Some(entry) = table.hash.get_mut(hint)
                && entry.key == key
                && !(track_revive && entry.value == NIL)
            {
                entry.value = value;
                return Ok(());
            }
        }
        self.put(t, key, value)
    }

    /// A table with room for `keys` hash entries, holding `items` at 1..n.
    pub fn make_table(&mut self, layout: u32, more: usize, items: &[Value], keys: usize) -> Value {
        let t = self.table_of(items);
        let table = &mut self.tables[t.at()];
        table.layout = layout;
        table.more = self.x.spare.fields(more);
        table.hash = self.x.spare.hash(keys);
        let storage = bytes_of(&table.more) + bytes_of(&table.hash);
        self.allocated(storage);
        t
    }

    /// Fills the reserved table of a constructor that runs once.
    pub fn init_table(
        &mut self,
        index: usize,
        layout: u32,
        more: usize,
        items: &[Value],
        keys: usize,
    ) {
        if self.tables[index].has_custom_order() {
            let freed = self.x.orders.remove(index);
            self.count_aside(freed);
        }
        let table = &mut self.tables[index];
        table.flags = 0;
        table.layout = layout;
        table.more = vec![NIL; more].into();
        table.hash = self.x.spare.hash(keys);
        table.arr = items.to_vec();
        // A collection does not count it among what lives: it is there for good.
        let storage = table.storage();
        self.count_aside(storage);
    }

    /// Stores values on the stack in a new table after its first `count` items (open trailing multi-result).
    pub fn extend(
        &mut self,
        t: Value,
        count: usize,
        pending: usize,
        base: usize,
        n: usize,
    ) -> R<()> {
        let copy = luagee_core::fuel::open_table_extend(pending.saturating_add(n));
        if copy > 0 {
            self.pay(copy)?;
        }
        self.extend_fixed(t, count, base, n)
    }

    /// Stores a statically sized chunk of positional constructor items into `t` (no extra copy fuel).
    pub fn extend_fixed(&mut self, t: Value, count: usize, base: usize, n: usize) -> R<()> {
        self.admit(n * size_of::<Value>())?;
        self.allocated((n * 8) as isize);
        let table = &mut self.tables[t.at()];
        let values = &self.stack[base..base + n];
        let whole = values.iter().position(|v| *v == NIL).unwrap_or(n);
        let whole = if table.arr.len() == count && !table.is_numbered() {
            whole
        } else {
            0
        };
        table.arr.extend_from_slice(&values[..whole]);
        for i in whole..n {
            self.put_int(t, (count + i + 1) as i64, self.stack[base + i])?;
        }
        Ok(())
    }

    /// Puts values in front of `n` others already on the stack.
    pub fn gather(&mut self, first: &[Value], base: usize, n: usize) -> R<Args> {
        let to = self.top;
        let count = first.len() + n;
        let end = to.max(base) + count;
        if end + MARGIN > self.stack.len() {
            self.stretch(end)?;
        }
        self.stack.copy_within(base..base + n, to + first.len());
        self.stack[to..to + first.len()].copy_from_slice(first);
        Ok(Args { base: to, n: count })
    }

    /// Moves a function's results to where its caller looks for them. What it was given lies below that: as much again may
    /// be more than there is room for.
    #[inline]
    pub fn place(&mut self, to: usize, base: usize, n: usize) -> R<usize> {
        if to != base {
            let end = to + n;
            if end + MARGIN > self.stack.len() {
                self.stretch(end)?;
            }
            self.stack.copy_within(base..base + n, to);
        }
        Ok(n)
    }

    /// Whether `v.name` can be read at all.
    #[inline(always)]
    pub fn is_indexed(&self, v: Value) -> bool {
        v.is_table() || v.is_str() || self.metamethod(v, Tm::Index) != NIL
    }

    /// The check before an index, where only a table will do.
    #[inline(never)]
    pub fn expect_table(&mut self, v: Value, site: &Site) -> R<()> {
        if v.is_table() {
            Ok(())
        } else {
            Err(self.fail_on(site, 0, "index", v))
        }
    }

    /// Stores constants: a table, a key and a value at a time.
    pub fn put_all(&mut self, stores: &[Value]) -> R<()> {
        let (stores, _) = stores.as_chunks();
        stores
            .iter()
            .try_for_each(|&[t, key, value]| self.put(t, key, value))
    }

    #[cold]
    pub fn not_callable(&mut self, f: Value, site: &Site) -> Thrown {
        self.fail_on(site, 0, "call", f)
    }

    /// The error of a failed `assert(...)`.
    #[cold]
    pub fn assertion(&mut self, values: &[Value], site: &Site) -> Thrown {
        let thrown = match values.get(1) {
            None => self.error("assertion failed!"),
            Some(&message) => self.asserted(message),
        };
        self.at(thrown, site)
    }

    /// `table.concat(t, separator, first, last)`, up to the end when `last` is [`UNSET`].
    pub fn concat_all(&mut self, t: Value, separator: Value, first: i64, last: i64) -> R<Value> {
        let last = (last != UNSET).then_some(last);
        let (scratch, len) = separator.short_bytes();
        if separator.is_short() {
            return self.table_concat(t, &scratch[..len], first, last);
        }
        let separator = self.bytes(separator, &mut [0; 8]).to_vec();
        self.table_concat(t, &separator, first, last)
    }

    /// `module(name)`: the module's table, made and named if there is none.
    pub fn module(&mut self, name: Value, site: &Site) -> R<Value> {
        let name = if name.is_str() {
            name
        } else if name.is_num() {
            self.num_to_str(name.f())?
        } else {
            return Err(self.arg_error(0, format!("string expected, got {}", name.type_name())));
        };
        self.pay(luagee_core::fuel::base_module_name(self.str_len(name)))?;
        let mut t = self.get(lib::LOADED, name);
        if !t.is_table() {
            // `a.b.c` is a field of a field of a global; tables on the way are made.
            t = self.environment();
            let text = self.str_bytes(name);
            for part in text.split(|b| *b == b'.') {
                let key = self.str(part);
                let mut next = self.get(t, key);
                if next == NIL {
                    self.pay(luagee_core::fuel::TABLE_COST)?;
                    next = self.table_with(0, 1)?;
                    self.put_any(t, key, next)?;
                }
                if !next.is_table() {
                    let shown = shown(&text);
                    return Err(self.error(format!("name conflict for module '{shown}'")));
                }
                t = next;
            }
            self.put_any(lib::LOADED, name, t)?;
        }
        self.holding(&[name, t, NIL], |vm, held| {
            let key = vm.str(b"_NAME");
            if vm.index(t, key, site)? == NIL {
                let m_key = vm.str(b"_M");
                vm.set_index_slow(t, m_key, t, site)?;
                let name_key = vm.str(b"_NAME");
                vm.set_index_slow(t, name_key, name, site)?;
                let text = vm.str_bytes(name);
                let package = text.iter().rposition(|b| *b == b'.').map_or(0, |at| at + 1);
                let package = vm.str(&text[..package]);
                vm.stack[held + 2] = package;
                let pkg_key = vm.str(b"_PACKAGE");
                vm.set_index_slow(t, pkg_key, package, site)?;
            }
            Ok(t)
        })
    }

    /// `setfenv(1, env)` of the function that asks.
    pub fn set_globals(&mut self, me: Value, env: Value) -> R<()> {
        if !env.is_table() {
            return Err(self.arg_error(1, format!("table expected, got {}", env.type_name())));
        }
        self.funcs[me.at()].env = env.at() as u32;
        Ok(())
    }

    /// The error of `load` for what is neither text nor a function.
    #[cold]
    pub fn not_source(&mut self, given: Value) -> Thrown {
        self.arg_error(0, format!("function expected, got {}", given.type_name()))
    }

    /// What `dofile` and `loadfile` say of a name that is none of the program's files.
    #[cold]
    pub fn no_file(&mut self, given: Value, opening: bool) -> R<Value> {
        self.pay(luagee_core::fuel::base_module_name(self.str_len(given)))?;
        let mut scratch = [0; 8];
        let name = self.bytes(given, &mut scratch);
        let shown = shown(name);
        let why = module_name(name).err();
        let why = why.unwrap_or_else(|| format!("module '{shown}' not found"));
        let text = if opening {
            format!("cannot open '{shown}': {why}")
        } else {
            why
        };
        Ok(self.str(text.as_bytes()))
    }

    /// The error of a `for` over integers that went on for days, up to the last one it counts to.
    #[cold]
    #[inline(never)]
    pub fn endless(&mut self, site: &Site) -> Thrown {
        self.fail(site, "'for' loop of too many rounds")
    }

    /// The error of a call that the program was compiled without.
    #[cold]
    pub fn reached(&mut self) -> Thrown {
        self.error("this call was compiled as one the program never gets to")
    }
}

/// The body of a function no call reaches.
#[cold]
pub fn uncalled(vm: &mut Vm, _: Value, _: Args) -> R<usize> {
    Err(vm.error("a call the compiler did not foresee"))
}

/// The math mode of a name, as a command line or a variable gives it.
#[must_use]
pub fn math_mode(name: &str) -> Option<MathMode> {
    match name {
        "deterministic" => Some(MathMode::Deterministic),
        "native" => Some(MathMode::Native),
        _ => None,
    }
}

/// How a program runs as a process. No result depends on the seed, or on when the collector runs: tests change both to
/// show it.
struct Settings {
    seed: u64,
    /// Everything dead is collected at every chance.
    stress: bool,
    /// Compiled code that can be left is at every so many places; 0: only where it must be.
    leaves: u32,
    /// To tell why compiled code goes on in the evaluator.
    explains: bool,
    /// How much fuel there is, for a program that counts it, and whether to tell what it spent.
    fuel: i64,
    tells: bool,
    limits: Limits,
    stack: usize,
    per_call: usize,
}

impl Settings {
    fn from_environment(program: &super::Program) -> Settings {
        let number = |name| std::env::var(name).ok();
        let mut limits = program.limits;
        limits.memory = number("LUAGEE_AOT_MEMORY")
            .and_then(|bytes| bytes.parse().ok())
            .map_or(limits.memory, |bytes: usize| bytes.max(Limits::MIN_MEMORY));
        limits.math_mode = number("LUAGEE_AOT_MATH")
            .and_then(|name| math_mode(&name))
            .unwrap_or(limits.math_mode);
        Settings {
            seed: number("LUAGEE_AOT_SEED")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0x5bd1_e995_9d1b_5fc7),
            stress: std::env::var_os("LUAGEE_AOT_STRESS").is_some(),
            leaves: number("LUAGEE_AOT_LEAVE")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
            explains: number("LUAGEE_AOT_EXPLAIN").is_some_and(|value| value == "1"),
            fuel: number("LUAGEE_AOT_FUEL")
                .and_then(|s| s.parse().ok())
                .unwrap_or(fuel::ENDLESS),
            tells: std::env::var_os("LUAGEE_BENCH_STATS").is_some(),
            limits,
            stack: 0,
            per_call: 0,
        }
    }
}

/// How a shell shows the end of a program that a signal ended because nobody reads what it writes.
const UNREAD: i32 = 141;

impl Vm {
    /// Writes to the standard output of a standalone compiled executable.
    pub(super) fn write_out(&self, bytes: &[u8]) {
        use std::io::{ErrorKind, Write};
        let written = std::io::stdout().write_all(bytes);
        if written.is_err_and(|error| error.kind() == ErrorKind::BrokenPipe) {
            std::process::exit(UNREAD);
        }
    }
}

/// Runs a program as a process: its output goes to stdout, an error nobody caught to stderr.
pub fn run(
    program: &'static super::Program,
    args: impl Iterator<Item = String>,
) -> std::process::ExitCode {
    run_with_stack(program, args, crate::host::CALL_STACK)
}

/// Runs a standalone program compiled with optimizations (`-O1` and above) on a compact runtime
/// thread stack sized to fit default limits within a 1.5 GiB virtual-memory cap.
pub fn run_compact(
    program: &'static super::Program,
    args: impl Iterator<Item = String>,
) -> std::process::ExitCode {
    run_with_stack(program, args, crate::host::COMPACT_CALL_STACK)
}

/// Compact runtime thread stack size for standalone executables compiled with optimizations
/// (`-O1` and above).
#[must_use]
pub fn compact_stack_size(limits: &Limits) -> usize {
    crate::host::stack_size_with(limits, crate::host::COMPACT_CALL_STACK)
}

fn run_with_stack(
    program: &'static super::Program,
    args: impl Iterator<Item = String>,
    per_call: usize,
) -> std::process::ExitCode {
    let mut settings = Settings::from_environment(program);
    let args: Vec<Vec<u8>> = args.map(String::into_bytes).collect();
    if cfg!(target_family = "wasm") {
        let failed = run_main(program, &args, &settings);
        // The process ends here: giving its memory back piece by piece would only take time.
        std::process::exit(i32::from(failed));
    }
    let stack = crate::host::stack_size_with(&Limits::DEFAULT, per_call);
    settings.stack = stack;
    settings.per_call = per_call;
    let body = move || {
        let failed = run_main(program, &args, &settings);
        // The process ends here: giving its memory back piece by piece would only take time.
        std::process::exit(i32::from(failed));
    };
    // Lua's calls nest deeper than a main thread's stack may be. Pages it never reaches cost nothing.
    let thread = std::thread::Builder::new().stack_size(stack).spawn(body);
    match thread {
        Ok(handle) => match handle.join() {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(_) => {
                eprintln!("luagee: runtime thread panicked");
                std::process::ExitCode::FAILURE
            }
        },
        Err(err) => {
            eprintln!("luagee: failed to spawn runtime thread ({stack} bytes): {err}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// Runs a program's main chunk; whether it ended with an error.
fn run_main(program: &'static super::Program, args: &[Vec<u8>], settings: &Settings) -> bool {
    let mut vm = Vm::new(program, settings.seed);
    let _ = vm.set_stack_floor(settings.stack, settings.per_call);
    vm.x.is_process = true;
    vm.set_limits(&settings.limits);
    vm.set_stress(settings.stress);
    vm.leave_every(settings.leaves);
    if settings.explains {
        vm.x.explaining = Explaining::Printing;
    }
    vm.fuel.fill(settings.fuel);
    let depth_limit = settings
        .limits
        .call_depth
        .min(super::CALL_DEPTH / super::CALL);
    let lua_base = (super::CALL_DEPTH / super::CALL - depth_limit) * super::CALL;
    let stack_base = super::STACK_LIMIT - super::native_stack_budget(depth_limit);
    vm.depth = lua_base;
    vm.stack_depth = stack_base;
    vm.x.base_depth = lua_base;
    vm.x.resume_base = u64::from(lua_base) | (u64::from(stack_base) << 32);
    vm.x.c_depth = 1;
    let values: Vec<Value> = args.iter().map(|arg| vm.str(arg)).collect();
    let main = Value::func(program.main_index);
    let outcome = vm
        .pay(luagee_core::fuel::host_call_entry(values.len()))
        .and_then(|()| vm.args(&values))
        .and_then(|a| {
            vm.top = a.base + a.n;
            vm.entered(main);
            (program.main)(&mut vm, main, a)
        });
    let outcome = outcome.and_then(|_| vm.burn(0));
    let failed = outcome.is_err();
    if let Err(thrown) = outcome {
        let message = match (vm.caught(thrown), vm.ended()) {
            (Ok(error), _) => {
                let export_cost = if error.is_str() {
                    luagee_core::fuel::copy_bytes(vm.str_len(error))
                } else if error.is_num() {
                    luagee_core::number::default_format_fuel(error.f())
                } else {
                    0
                };
                if export_cost > 0 {
                    let _ = vm.pay(export_cost);
                }
                match vm.ended() {
                    Some(Limit::FuelPerCall | Limit::FuelPerTick) => "out of fuel".to_owned(),
                    _ => vm.uncaught(error),
                }
            }
            (Err(_), Some(Limit::Memory)) => "out of memory".to_owned(),
            (Err(_), None | Some(Limit::FuelPerCall | Limit::FuelPerTick)) => {
                "out of fuel".to_owned()
            }
            (Err(_), Some(limit)) => limit.to_string(),
        };
        vm.flush();
        eprintln!("{message}");
    }
    let spent = settings.fuel - vm.fuel.left().max(0);
    vm.flush();
    if program.counts && settings.tells {
        eprintln!("fuel={spent}");
    }
    failed
}
