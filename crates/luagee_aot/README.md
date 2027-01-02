# `luagee_aot`

An ahead-of-time compiler from Lua 5.1 / LuaJIT-dialect source to safe Rust. It reads a program and every module the program can load, and writes one Rust module that does the same. There is no interpreter behind the result, unless the program loads code that nobody can know before it runs: then it brings along what runs that, and only that, over the same values.

- **Safe**: the compiler, the runtime and every line of generated code are under `#![forbid(unsafe_code)]`.
- **Deterministic**: a compiled program prints what [`luagee`](../luagee) prints, whatever the hash seed, the moment of a collection or the processor.
- **Fuel, if asked for**: `--fuel` makes a program count what it does and stop at a limit. Without it neither the generated code nor the runtime has a single instruction for that.
- **Bounded memory**: what a program holds is counted, and a program that would hold more than its limit ends before it does. With fuel, no program can take more of a machine than it was given. The compiler itself has no limits: compile the source of strangers where that does no harm.

## Use

From the command line:

```sh
cargo run --release -p luagee_aot -- -o hello hello.lua   # an executable
cargo run --release -p luagee_aot -- --emit hello.lua     # the Rust module itself
```

`--path DIR` adds a folder to look for modules in, `--fuel` counts fuel, `-O LEVEL`, `--cpu` and `--target` are rustc's; `--help` lists the rest. The tool replaces no file but an executable, and writes a project only into a folder of its own. An executable built with `--fuel` stops with `out of fuel` after `LUAGEE_AOT_FUEL` units.

A program may hold 256 MiB, as on the interpreter. `--memory BYTES` builds one that may hold another amount, `LUAGEE_AOT_MEMORY` chooses for one run, and a host's `Limits::memory` for its interpreter. What needs more stops with `out of memory`.

`^`, `math.sin`, `math.log` and their kin give the same bits everywhere, as the interpreter's do. `--math-mode native` builds a program that takes them from the system instead, `LUAGEE_AOT_MATH=native` or `deterministic` chooses for one run, and a host's `Limits::math_mode` for its interpreter.

In a Rust host, [`compile::compile_hosted`](src/compile/mod.rs) makes a module of the chunks the host loads, and [`luagee_aot_rt::host`](../luagee_aot_rt/src/host.rs) (also re-exported as `luagee_aot::host`) runs it. Its types and methods have the names and the meaning of the interpreter's, so a host changes what it imports:

```rust,ignore
use luagee_aot_rt::host::{Keys, Limits, Lua}; // was: use luagee::{Keys, Limits, Lua};

mod scripts; // generated

let mut lua = Lua::open(&scripts::PROGRAM, Limits::DEFAULT, keys);
let chunk = lua.load("bot.lua", BOT_SOURCE)?; // what was compiled from this name and text
lua.call(chunk, &[])?;
```

The compiler is told what the host gives (`Host::gives`: functions and values, by name) and what it takes by name (`Host::takes`). The host can call the functions it was handed or takes, and no others: their code relies on what their other callers pass. Lua's calls are native calls here, so a host runs programs on a thread with `host::stack_size(&limits)` bytes of stack.

Generated crates link the runtime crate [`luagee_aot_rt`](../luagee_aot_rt) directly rather than `luagee_aot` or `luagee`: closed-mode programs depend only on `luagee_aot_rt` and `luagee_core` (neither `luagee` nor `luagee_syntax`), and open-mode programs add `luagee_aot_rt`'s `open` feature (pulling in `luagee_syntax`, still without `luagee`).

| Feature (`luagee_aot_rt`) | Default | |
|---|---|---|
| `fs` | no | An executable that loads code finds files in the folders `LUAGEE_AOT_PATH` lists; what `luagee-aot` builds enables it. A runtime without it has nothing that reads a file, and a host's programs never look for one: they have what `set_loader` gives. |
| `fuel` | no | Programs compiled with `--fuel` can count. Without it they do not build. |
| `open` | no | Enables dynamic `load`/`loadstring`/`require` and the fallback evaluator (pulls in `luagee_syntax`). Programs compiled in open mode do not build without it. |
| `send` | no | Interpreters may move between threads; a coroutine's resume then costs several times more. |

`luagee_aot` enables `compiler` and `fs` by default and forwards `fs`, `fuel`, `open`, and `send` to `luagee_aot_rt`.

Requires Rust 1.101.

## Code that shows only when the program runs

A program is compiled whole when all its code can be known: `require`, `dofile`, `loadfile`, `loadstring` and `load` of constants, of expressions the compiler can evaluate, of names built from known parts (a `require` whose beginning is known brings every module that begins so), and of files relative to whatever a host's function always returns. Most programs are of this kind, and nothing below is in them: no interpreter, no parser, no check whether something was replaced.

Any other program is compiled all the same, and brings along what loads and runs the rest. The compiler says what made it do so:

```text
note: main.lua:2: source text that is not a constant: `"return " .. n`
note: main.lua:7: require of a module whose name is not a constant: `tostring(math.random(3))`
```

Such a program can do whatever the interpreter can: load any text, by a function that reads it, too; look for modules whose names it computes, with searchers of its own in `package.loaders`; ask for the environment of any level, and set it. What it loads works on the same tables, functions, coroutines and globals as what was compiled, under the same limits on fuel, memory and sources, and nothing is ever copied from one to the other. Loaded code takes one to five times as long as on the interpreter: it is there to be right, not fast.

Compiled code is the same as in a program that loads nothing, and about as fast; only the first chunk that is loaded costs something once, the more the bigger the program. It takes for granted what the analysis found of the program itself: that a global always holds one function, a field always a whole number. So what loaded code stores is checked, not what compiled code reads. As long as it fits, nothing happens. Once it does not, the functions that count on it are left where they are, at the end of the operation in which it happened, and go on in the evaluator that runs loaded code, with the same variables, for the rest of the program's run. They do what the interpreter would, only more slowly. The other functions stay compiled.

What counts as fitting depends on the program: where it stores one value in one place, that value; elsewhere a value of the same kind, so a program that sets a speed to 5 and to 6 does not mind a 7. To see what did not fit, run it with `LUAGEE_AOT_EXPLAIN=1`; a Rust host asks with `Lua::explain`:

```text
luagee: global `update` was a function of main.lua:12, set to a function at mod.lua:3; 14 functions now run in the evaluator
```

Name what is meant to change, and compiled code takes nothing about it for granted from the start: `--varies OnTick,Config.debug`, or `Options::varies`. A global that the program calls but never sets, as a hook, needs no such help. A module that is not there when the program is built, and that it only tries with `pcall(require, ...)`, counts as absent: if whoever runs the program may have it, name `package.loaded.NAME`.

`--closed` refuses these programs instead, with the same words as errors. Do that where code must not come from anywhere but the build. For a Rust host that is what happens unless it asks for more: `compile_hosted` refuses them if neither `Host::loads_more` nor `Options::open` is set. A call that is in the source but that the program never makes can be vouched for with `--unreached FILE:LINE`; if it is made after all, it raises an error.

A program looks for files it was not compiled with in the folders `LUAGEE_AOT_PATH` lists, and nowhere else: not where it is started, and not where its executable lies, as anybody may have put a file there. Whoever sets that variable chooses code the program runs. A host gives files with `set_loader`, as on the interpreter, and its `load` takes any source if the compiler was told so (`Host::loads_more`). Files that were compiled with the program are part of it: they are found first, no loader is asked for them, and they count against no limit on sources. `--modules COUNT` raises how many sources a program may load in its life.

A module `require` does not find is an error of the run, as programs test for modules with `pcall`.

## How it works

| Step | Source | |
|---|---|---|
| Parse & validate | [`luagee_syntax`](../luagee_syntax) | Shared single-pass lexer, parser, AST, and static validator. |
| Resolve | [`hir.rs`](src/compile/hir.rs) | Names become variables, chunks are linked. |
| Analyse | [`flow/`](src/compile/flow) | A fixpoint over the whole program: what each variable, parameter, result, field and element can hold, with ranges for numbers and the exact tables, functions and strings where they are few. |
| Plan | [`plan.rs`](src/compile/plan.rs) | Integers, doubles or tagged values for each place; slots for fields; which calls can collect, fail or yield. |
| Print | [`emit/`](src/compile/emit) | Rust, one function for each of Lua's. |
| Run | [`luagee_aot_rt/src/rt/`](../luagee_aot_rt/src/rt) | Tagged 8-byte values, objects in arenas, a mark-and-sweep collector, the library. |
| Load | [`luagee_aot_rt/src/rt/dynamic/`](../luagee_aot_rt/src/rt/dynamic) | For programs that need it (behind feature `open`): `luagee_syntax` parses and validates a source in one pass, its tree becomes a list of instructions, and those run on the same stack and values. |
| Watch | [`luagee_aot_rt/src/rt/facts.rs`](../luagee_aot_rt/src/rt/facts.rs) | For these programs, too: what every place may hold and which functions count on it, checked when loaded code or a host stores something. The compiler writes that down, and every function as instructions, to go on with where compiled code no longer holds. |

rustc and LLVM do everything else; there is no code generator, no register allocator and no intermediate language of our own. Types come from the analysis alone, never from a profile or from annotations. Where a type is not known the code checks it and goes on with a general operation. Only code that is loaded can make a type untrue.

What makes the difference in speed:

- **Calls are direct.** A call goes to a Rust function whose parameters are `i64`, `f64` or `bool` where that is what they always are, and rustc inlines it.
- **Integers are integers.** A number whose range is known to stay within 2^51 is an `i64`; loops over them vectorise. A counter whose range is not known is one, too: where a double would begin to round, so does the operation that adds to it.
- **Fields are slots.** Tables that can meet in one place share a layout: a field is at one offset, and reading it takes no lookup.
- **Loops hold what they use.** A read that no round of a loop can change is made once, before it, and a loop that works on arrays holds them in local variables, so rustc sees that they do not overlap.
- **Tables are stored as their use allows.** The interpreter's order of keys and its `#t` decide how arrays and maps grow, but in a program that knows all its code a table that is never listed or measured may start its array at any small index and keep short gaps in it. In `t[k] = (t[k] or 0) + 1` the write goes to where the read found the key.
- **Constant patterns are code.** `string.find`, `match`, `gmatch` and `gsub` with a constant pattern become a matching function.
- **Coroutines are `async` functions.** Rust makes the state machine; a resume is a call.
- **The collector only looks where code asks.** It is polled at the ends of loops, at the start of recursive functions and where one that makes text returns, so everything between keeps its objects in registers.

## Fuel

A program compiled with `--fuel` pays the exact same canonical fuel as the `luagee` interpreter: AST-segment costs from `luagee_syntax::fuel` (with sound counted-loop batching for integer loops) plus semantic runtime costs from `luagee_core::fuel` (independent of Rust `size_of` or internal heap layout). No `pcall` catches the end of the fuel, and nothing the host can see happens after it. Any program that does not observe garbage collection and stays within AOT's native tail-call stack bound spends the exact same `u64` fuel across `luagee` and `luagee_aot` (`--closed`, `--open`, and `LUAGEE_AOT_LEAVE=1`), across hash seeds, across incremental GC stress, at mid-segment host `Vm::fuel_left()` checkpoints, and at every exhaustion boundary `0..=exact_cost`. Under `--fuel`, optimizations that would drop, fold, or shift fuel or call depth are disabled; non-`--fuel` AOT remains unaffected.

## Memory

The limit is the interpreter's `Limits::memory`, with its meaning: a collection that finds more alive ends the program, and between collections it may hold a quarter more. Tables, strings, closures, captured variables, coroutines with their code and stacks, buffers and what a host's objects say they retain all count, as does the room the runtime keeps for later. So does a text that is not done yet, whatever code of the program runs in the middle of it: the `__tostring` a format calls, the function of a `gsub`, the one that gives `load` its source. Whatever can be large is checked before it is allocated, so a program ends by its own limit and not by the system's. No `pcall` catches that; a host gets `Error::Limit(Limit::Memory)` and can go on with the interpreter, whose next call collects what the last one left.

In a program that loads code, that code and what checks it count as well, as do the facts compiled code goes by and the instructions of functions that were left, and so does, while a source is read, its syntax tree: about as much as the interpreter counts for one.

Making an object costs nothing more for all that: the collector counted bytes before there was a limit. What grows seldom (arenas, tables, stacks) looks at the limit when it grows, and text only from 64 KiB on. Programs need about as much memory as on the interpreter, and most need less.

## Where it differs from the interpreter

- **Work without an effect is left out**: a pure call whose result nobody uses is not made. One that makes a text is, as the text may be too long.
- **Calls in tail position take native stack.** A function that calls itself in tail position is compiled to a loop and runs without bound. Other tail calls (mutual recursion, indirect dispatch, `__call`, `tostring`) consume native stack frames bounded proportionally to `Limits::call_depth` and caller frame size: at default `call_depth = 10,000`, tiny non-yielding dispatchers (e.g. mutual recursion or one-line state machines) reach up to ~800,000 tail calls, larger non-yielding functions (message loops, lexers, 40-statement helpers) reach ~200,000–600,000 tail calls (and proportionally less at smaller host `call_depth` limits), tail calls between functions that can yield reach ~12,500 frames (each async tail call costs a full call frame), and left-everywhere mode reaches up to ~400,000 frames on mixed evaluated-to-compiled tail transitions, then raise `stack overflow`. Non-tail Lua call depth (`Limits::call_depth`, enforced cumulatively across active coroutines and host callbacks) and native C-reentry depth (`MAX_C_DEPTH = 200`) match the interpreter across ordinary recursion (including mixed tail-call dispatchers such as tree-walking interpreters and 40-statement helpers), except where very large tail-calling functions (e.g. hundreds of temporaries per tail frame) or long tail chains hit AOT's native stack ceiling before `Limits::call_depth`. A call that was compiled away takes no part in that.
- **`tostring` of tables and functions, `%p` and `collectgarbage("count")`** give other (deterministic) values, and the collector runs at other moments. Weak tables and finalizers work, but a value that a chunk's variable always holds and functions use outlives the variable's block. In a program that loads code, a finalizer that is loaded code or leads to it runs only where such code may run anyway: in it, at `collectgarbage` and `newproxy`, and between a host's calls. So does one of the program's own once something it goes by was changed, or one of loaded code is before it in the queue; until then it runs whenever the collector finds something for it. Where the program itself has neither weak tables nor finalizers, its compiled code lets go of what nothing reads any more and keeps some of what is gone until the function ends. The first of either that loaded code makes sends the functions that do so to the evaluator: most of those that allocate. A metatable that loaded code gives a table does the same if the program adds names to it that it computes, since `__mode` may be one of them. What such a function kept goes once the code that made the change returns to it, and not in a collection before that. A program that makes a weak table itself, however small, keeps them.
- **The callbacks of `table.sort` and `string.gsub` cannot yield.**
- **Tracebacks and `debug.getinfo` levels** are kept in programs that use them, or with `--trace`. A program that loads code keeps the calls during which loaded code may run, as that may ask.
- **`package.loaders`** is empty in a program that knows all its code.
- **A NaN is lost in `math.min(c, math.min(x, c))`** when both are the same `c`: LLVM, 23.1.8 and before, takes it for the inner call, so a NaN `x` gives NaN and not `c`. `math.max` is no different, nor are the same tests written with `if`.
- **A `for` loop whose limit may be any number** counts at least 2^48 rounds, which takes days, and then ends with an error.
- **While a module loads**, `package.loaded` has nothing under its name. A module that requires itself, by way of others or not, gets the interpreter's error.
- **With `--fuel`**, fuel consumption is bit-identical to the interpreter for all programs that do not observe garbage collection and stay within AOT's native tail-call stack bound (including mid-segment `Vm::fuel_left()` checkpoints and exact exhaustion boundaries). Without `--fuel`, compiled code does not meter fuel.
- **A host** calls what the program handed over or what it takes by name, and nothing else. It cannot give a program the table of its globals, where the compiler left only some of them. Neither holds for a program that may load more. While one of its functions runs, nothing is collected, and what it does outside a call costs no fuel.

## Tests

`cargo test -p luagee_aot --profile test-release` compiles programs and runs them: without and with fuel, under other hash seeds, and with a collection at every chance. Then what was collected stays empty instead of being used again, and a program stops where it goes on with it all the same. What they print is compared with what is recorded, or with the interpreter's output for the same text.

- **Programs of others**: the interpreter's conformance corpus, the PUC-Rio, Luau and LuaJIT suites it borrows, and every benchmark. Programs that must know all their code leave out the lines listed in [`tests/skips.txt`](tests/skips.txt), which must still be refused; the same files run whole where they may load code.
- **All of those once more as code that is loaded**: one small program is given each source when it starts, and may know nothing of it. [`tests/loaded`](tests/loaded) has programs for the border between the two: values, errors, metatables, coroutines, environments and modules that go through it both ways. [`tests/changed`](tests/changed) has small ones in which loaded code replaces a function, a field, a metatable, part of the library or an environment while compiled functions that use it are under way.
- **Compiled code left everywhere**: programs built to leave a function wherever that is possible do so at every, every second, third and seventh place, though nothing changed. They must print the same and spend the same fuel. That is done with the corpora and suites above, and with a program for each kind of expression and statement ([`tests/left`](tests/left)). Those, and LuaJIT's cases, are also run by loaded code: as a function the program itself calls once, and in a branch it never takes.
- **Programs for the corners** that a compiler has and an interpreter has not, in [`tests/programs`](tests/programs).
- **Random programs**, one generator for each thing that can go wrong: patterns, tables filled from any place on and in any order, loops over tables that change under them, fields and metatables that come and go, statements that change in one part what another part reads, lists of values of every length that go into calls and come out of them, nested loops left by every way there is, loaded code that stores anything anywhere in the middle of whatever compiled code does, objects kept in every way while others are collected, library calls with arguments of every kind, and numbers at the edges of doubles. `LUAGEE_AOT_DICE=N` makes others.
- **Programs that want all the memory there is**: the interpreter's hostile corpus, and a program for each way to ask for more, texts begun in the middle of others among them, under a limit of the system's own (`ulimit -v`) a little above theirs; and programs that make garbage in every place there is, in 2 MiB.
- **A Rust host's tests**, the same for a compiled program and for the interpreter; and the tool's own, for what it says and writes.
- **Cross-engine fuel-parity measurement** (`--test fuel_parity`): compares exact fuel spent by the interpreter and by compiled programs across closed, open, left-everywhere controls, hash seeds, GC stress, and hosted mid-segment `fuel_left` checkpoints. `LUAGEE_FUEL_DRIFT_REPORT=PATH` writes a deterministic TSV report (relative paths resolve from the workspace root), and `LUAGEE_FUEL_PARITY_STRICT=1` fails on any non-zero drift for programs that do not observe garbage collection.

`LUAGEE_AOT_OPEN=1` compiles every program of these tests as one that may load more: they must do the same.

`tools/wasm.sh aot` runs the programs on 32-bit WebAssembly.
