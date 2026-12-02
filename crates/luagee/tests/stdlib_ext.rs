//! Tests for LuaJIT / OpenResty `table.*` extensions (`table.nkeys`, `table.isempty`, `table.isarray`,
//! `table.clone`), sandboxed `loadfile`, and Lua 5.1 `package.loaders`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use luagee::{Error, GcStress, Keys, Limit, Limits, Loader, Lua, ModuleName, Value};

const KEYS: Keys = Keys {
    hash: [0xaaaa_bbbb_cccc_dddd, 0x1234_5678_9abc_def0],
    random: 7,
};

struct MapLoader {
    modules: BTreeMap<String, Vec<u8>>,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Loader for MapLoader {
    fn load(&mut self, module: &ModuleName) -> Option<Vec<u8>> {
        let key = module.to_string();
        self.seen.lock().unwrap().push(key.clone());
        self.modules.get(&key).cloned()
    }
}

fn map_loader(entries: &[(&str, &[u8])]) -> (MapLoader, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut modules = BTreeMap::new();
    for &(k, v) in entries {
        modules.insert(k.to_owned(), v.to_vec());
    }
    (
        MapLoader {
            modules,
            seen: Arc::clone(&seen),
        },
        seen,
    )
}

#[test]
fn table_extensions_semantics_and_lazy_preload() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    let out = lua
        .exec(
            "table_ext",
            br#"
            -- Lazy preload: absent from `table` until required.
            assert(table.nkeys == nil and table.isempty == nil and table.isarray == nil and table.clone == nil)
            local nkeys = require("table.nkeys")
            local isempty = require("table.isempty")
            local isarray = require("table.isarray")
            local clone = require("table.clone")
            assert(table.nkeys == nkeys and package.loaded["table.nkeys"] == nkeys)
            assert(table.isempty == isempty and package.loaded["table.isempty"] == isempty)
            assert(table.isarray == isarray and package.loaded["table.isarray"] == isarray)
            assert(table.clone == clone and package.loaded["table.clone"] == clone)

            -- nkeys & isempty
            assert(nkeys({}) == 0 and isempty({}) == true)
            assert(nkeys({ 10, 20, 30 }) == 3 and isempty({ 10, 20, 30 }) == false)
            assert(nkeys({ a = 1, b = 2 }) == 2 and isempty({ a = 1 }) == false)
            assert(nkeys({ 10, 20, a = 1, [100] = 2 }) == 4)
            local cleared = { 1, 2, 3, a = 4, b = 5 }
            cleared[2] = nil
            assert(nkeys(cleared) == 4 and isempty(cleared) == false)
            require("table.clear")(cleared)
            assert(nkeys(cleared) == 0 and isempty(cleared) == true)

            -- isarray: exact OpenResty / LuaJIT semantics
            assert(isarray({}) == true)
            assert(isarray({ 10, 20 }) == true)
            assert(isarray({ [1] = 1, [3] = 3 }) == false)
            assert(isarray({ a = 1 }) == false)
            assert(isarray({ [0] = 1 }) == false)
            assert(isarray({ [-1] = 1 }) == false)
            assert(isarray({ [1.5] = 1 }) == false)
            assert(isarray({ [2] = 2 }) == false)
            assert(isarray({ 1, 2, a = 3 }) == false)
            -- Trailing nil removed is still a contiguous array; internal hole is not.
            local t = { 1, 2, 3 }
            t[3] = nil
            assert(isarray(t) == true)
            t[1] = nil
            assert(isarray(t) == false)
            t[2] = nil
            assert(isarray(t) == true) -- empty again
            -- Deleted hash key leaves pure array:
            local h = { 10, 20, foo = "bar" }
            assert(isarray(h) == false)
            h.foo = nil
            assert(isarray(h) == true)
            -- Backward-constructed contiguous array migrates into array part:
            local back = {}
            back[3] = "c"; back[2] = "b"; back[1] = "a"
            assert(isarray(back) == true and nkeys(back) == 3)
            -- Cleared table is empty -> isarray == true:
            assert(isarray(cleared) == true)

            -- clone: shallow copy, preserves array+hash+holes+order, does NOT copy metatable
            local inner = { nested = 99 }
            local mt = { __index = function() return "meta" end }
            local src = setmetatable({ 10, nil, 30, z = inner, a = "hi", m = false }, mt)
            src.a = nil
            src.a = "updated"
            local copy = clone(src)
            assert(copy ~= src)
            assert(getmetatable(copy) == nil)
            assert(copy[1] == 10 and copy[2] == nil and copy[3] == 30)
            assert(copy.z == inner) -- shallow!
            assert(copy.a == "updated" and copy.m == false)
            assert(nkeys(copy) == nkeys(src))
            -- Mutating copy does not mutate src and vice versa (and copy has no __index metatable):
            copy[1] = 999
            copy.extra = 1
            assert(src[1] == 10 and rawget(src, "extra") == nil and src.extra == "meta" and copy.missing == nil)
            -- Insertion order preserved:
            local k_src, k_copy = {}, {}
            for k in pairs(src) do k_src[#k_src + 1] = tostring(k) end
            for k in pairs(copy) do if k ~= "extra" then k_copy[#k_copy + 1] = tostring(k) end end
            assert(table.concat(k_src, ",") == table.concat(k_copy, ","))

            -- Non-table argument errors:
            for name, fn in pairs({ nkeys = nkeys, isempty = isempty, isarray = isarray, clone = clone }) do
                local ok1, e1 = pcall(fn)
                assert(not ok1 and e1:find("table expected, got no value", 1, true), name .. ": " .. tostring(e1))
                local ok2, e2 = pcall(fn, 123)
                assert(not ok2 and e2:find("table expected, got number", 1, true), name .. ": " .. tostring(e2))
                local ok3, e3 = pcall(fn, "str")
                assert(not ok3 and e3:find("table expected, got string", 1, true), name .. ": " .. tostring(e3))
            end
            return true
            "#,
        )
        .expect("runs");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn table_extensions_fuel_memory_gc_and_hash_key_determinism() {
    // 1. Fuel bound on cleared huge table:
    for fn_name in ["nkeys", "isempty", "isarray", "clone"] {
        let mut lua = Lua::new(
            Limits::DEFAULT
                .with_fuel_per_call(2_000_000)
                .with_fuel_per_tick(4_000_000),
            KEYS,
        )
        .expect("lua");
        lua.exec(
            "setup",
            br#"
            local clear = require("table.clear")
            big = {}
            for i = 1, 50000 do big[i] = i end
            clear(big)
            "#,
        )
        .expect("setup");
        lua.set_limits(
            Limits::DEFAULT
                .with_fuel_per_call(1_000)
                .with_fuel_per_tick(1_000),
        )
        .expect("tighten fuel");
        lua.begin_tick();
        let src = format!("local f = require('table.{fn_name}'); return f(big)");
        let err = lua.exec("scan", src.as_bytes());
        assert_eq!(
            err,
            Err(Error::Limit(Limit::FuelPerCall)),
            "table.{fn_name} must be fuel-bounded on huge cleared tables"
        );
    }

    // 2. Memory bound on table.clone:
    let mut mem_lua = Lua::new(Limits::DEFAULT.with_memory(256 << 10), KEYS).expect("lua");
    let err = mem_lua.exec(
        "clone_oom",
        br#"
        local clone = require("table.clone")
        local base = {}
        for i = 1, 1000 do base[i] = i end
        local copies = {}
        for i = 1, 200 do copies[i] = clone(base) end
        "#,
    );
    assert_eq!(err, Err(Error::Limit(Limit::Memory)));

    // 3. GC stress safety when cloning tables holding weak/ephemeral values:
    for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
        let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
        lua.set_gc_stress(stress);
        let out = lua
            .exec(
                "gc_clone",
                br#"
                local clone = require("table.clone")
                local src = setmetatable({}, { __mode = "v" })
                local keep = {}
                for i = 1, 40 do
                    local obj = { v = i }
                    keep[i] = obj
                    src["k" .. i] = obj
                end
                local strong = clone(src)
                keep = nil
                src = nil
                collectgarbage()
                collectgarbage()
                local sum = 0
                for i = 1, 40 do sum = sum + strong["k" .. i].v end
                return sum
                "#,
            )
            .expect("gc safe");
        assert_eq!(out, vec![Value::Number(820.0)], "{stress:?}");
    }

    // 4. Hash-key independence (identical output, fuel, and memory across seeds):
    let prog = br#"
        local nkeys = require("table.nkeys")
        local isempty = require("table.isempty")
        local isarray = require("table.isarray")
        local clone = require("table.clone")
        local t = { 1, 2, 3, c = "C", a = "A", b = "B" }
        t.a = nil; t.d = "D"
        local c = clone(t)
        local ks = {}
        for k, v in pairs(c) do ks[#ks + 1] = tostring(k) .. "=" .. tostring(v) end
        print(nkeys(c), isempty(c), isarray(c), table.concat(ks, ","))
    "#;
    let run = |hash: [u64; 2]| {
        let printed = Arc::new(Mutex::new(Vec::new()));
        let sink = printed.clone();
        let mut lua = Lua::new(Limits::DEFAULT, Keys { hash, random: 1 }).expect("lua");
        lua.set_print(Box::new(move |b| sink.lock().unwrap().extend_from_slice(b)));
        lua.exec("det", prog).expect("runs");
        (
            std::mem::take(&mut *printed.lock().unwrap()),
            Limits::DEFAULT.fuel_per_tick - lua.tick_fuel_left(),
            lua.memory(),
        )
    };
    let a = run([1, 2]);
    let b = run([0xdead_beef_cafe_babe, 0x9999_8888_7777_6666]);
    assert_eq!(a, b);
}

#[test]
fn loadfile_sandbox_semantics_errors_and_limits() {
    let (loader, seen) = map_loader(&[
        (
            "good",
            b"local a, b = ...; return (a or 0) + (b or 0), debug.getinfo(1, 'S').source",
        ),
        ("sub/mod", b"GLOBAL_FROM_LOADFILE = 77; return 'ok'"),
        ("syntax_err", b"return 1 +"),
        ("bytecode", b"\x1bLuaQ\x00\x01\x04\x08"),
    ]);
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    lua.set_loader(loader);

    let out = lua
        .exec(
            "loadfile_basic",
            br#"
            -- Compiles without executing until called:
            local fn, err = loadfile("sub/mod")
            assert(type(fn) == "function" and err == nil)
            assert(GLOBAL_FROM_LOADFILE == nil)
            assert(fn() == "ok" and GLOBAL_FROM_LOADFILE == 77)

            -- Arguments and `@name` chunk source:
            local fn2 = assert(loadfile("good"))
            local sum, src = fn2(19, 23)
            assert(sum == 42 and src == "@good", tostring(src))

            -- Missing file returns (nil, err), does NOT raise:
            local m, merr = loadfile("does_not_exist")
            assert(m == nil and type(merr) == "string" and merr:find("not found", 1, true), tostring(merr))

            -- Syntax error returns (nil, err):
            local s, serr = loadfile("syntax_err")
            assert(s == nil and type(serr) == "string" and serr:find("syntax_err", 1, true), tostring(serr))

            -- Bytecode rejected cleanly as (nil, err):
            local bc, bcerr = loadfile("bytecode")
            assert(bc == nil and type(bcerr) == "string" and bcerr:find("bytecode", 1, true), tostring(bcerr))

            -- nil / no-arg stdin rejected cleanly as (nil, err):
            local st1, sterr1 = loadfile()
            local st2, sterr2 = loadfile(nil)
            assert(st1 == nil and sterr1:find("stdin", 1, true), tostring(sterr1))
            assert(st2 == nil and sterr2:find("stdin", 1, true), tostring(sterr2))

            -- Non-string arg raises type error:
            local ok_bad, e_bad = pcall(loadfile, {})
            assert(not ok_bad and e_bad:find("string expected, got table", 1, true), tostring(e_bad))
            return true
            "#,
        )
        .expect("runs");
    assert_eq!(out, vec![Value::Boolean(true)]);

    // Traversal / invalid names must return (nil, err) and NEVER reach Loader::load!
    seen.lock().unwrap().clear();
    let out = lua
        .exec(
            "loadfile_traversal",
            br#"
            for _, bad in ipairs({
                "/etc/passwd", "../secret", "a\\b", "C:/win", "", "a\0b", "\255", string.rep("x", 257)
            }) do
                local f, e = loadfile(bad)
                assert(f == nil and type(e) == "string" and e:find("bad module name", 1, true), tostring(e))
            end
            return true
            "#,
        )
        .expect("runs");
    assert_eq!(out, vec![Value::Boolean(true)]);
    assert!(
        seen.lock().unwrap().is_empty(),
        "invalid loadfile names must never call Loader::load, saw: {:?}",
        seen.lock().unwrap()
    );

    // Uncatchable Limits propagate out of loadfile (cannot be swallowed by pcall):
    let (big_loader, _) = map_loader(&[("huge", &vec![b' '; 2048])]);
    let mut lim_lua = Lua::new(Limits::DEFAULT.with_module_size(1024), KEYS).expect("lua");
    lim_lua.set_loader(big_loader);
    let err = lim_lua.exec("mod_size", b"return pcall(loadfile, 'huge')");
    assert_eq!(err, Err(Error::Limit(Limit::ModuleSize)));

    let (cnt_loader, _) = map_loader(&[("m", b"return 1")]);
    let mut cnt_lua = Lua::new(Limits::DEFAULT.with_module_count(2), KEYS).expect("lua");
    cnt_lua.set_loader(cnt_loader);
    let err = cnt_lua.exec("mod_cnt", b"loadfile('m'); loadfile('m')");
    assert_eq!(err, Err(Error::Limit(Limit::ModuleCount)));
}

#[test]
fn module_loaders_accept_the_longest_name_and_preserve_invalid_name_diagnostics() {
    let longest = "x".repeat(ModuleName::MAX_LENGTH);
    let (loader, seen) = map_loader(&[(&longest, b"return true")]);
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    lua.set_loader(loader);
    let maximum = lua.string(longest.as_bytes()).expect("maximum module name");
    lua.set_global("maximum", maximum).expect("set maximum");

    lua.exec(
        "loader_name_boundary",
        br#"
        assert(assert(loadfile(maximum))() == true)
        assert(dofile(maximum) == true)
        assert(require(maximum) == true)
        local overlong = maximum .. "x"
        local f, err = loadfile(overlong)
        assert(f == nil and err:find("bytes at most", 1, true), tostring(err))
        local ok
        ok, err = pcall(dofile, overlong)
        assert(not ok and err:find("bytes at most", 1, true), tostring(err))
        err = package.loaders[2](overlong)
        assert(err:find("bytes at most", 1, true), err)
        err = package.loaders[2]("bad:name")
        assert(err == "\n\tbad module name 'bad:name': a module name may not have ':'", err)
        "#,
    )
    .expect("module name boundary");
    assert_eq!(*seen.lock().expect("loader log"), vec![longest; 3]);
}

#[test]
fn module_loaders_charge_fuel_for_each_sixteen_bytes_of_the_name() {
    let short = "abcdefgh";
    let long = "abcdefghijklmnop";
    let (loader, _) = map_loader(&[(short, b"return true"), (long, b"return true")]);
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    lua.set_loader(loader);
    let functions = lua
        .exec(
            "loader_fuel_setup",
            br#"
            local function module() return true end
            for _, name in ipairs({"abcdefgh", "abcdefghijklmnop"}) do
                package.preload[name] = module
                package.loaded[name] = true
            end
            return loadfile, package.loaders[1], package.loaders[2], require, dofile
            "#,
        )
        .expect("module loader fixtures");
    let short = lua.string(short.as_bytes()).expect("short module name");
    let long = lua.string(long.as_bytes()).expect("long module name");

    let cases = [
        ("loadfile", 29),
        ("preload searcher", 3),
        ("host searcher", 29),
        ("cached require", 3),
        ("dofile", 31),
    ];
    assert_eq!(functions.len(), cases.len());
    for ((label, base_fuel), function) in cases.into_iter().zip(functions) {
        let mut fuel_for = |name| {
            let (result, spent) =
                lua.call_with_budget(function, &[name], 10_000, Limit::FuelPerCall, false);
            assert_eq!(result.expect(label).len(), 1);
            spent
        };
        assert_eq!(fuel_for(short), base_fuel, "{label} below 16 bytes");
        assert_eq!(fuel_for(long), base_fuel + 1, "{label} at 16 bytes");
    }
}

#[test]
fn require_charges_fuel_for_the_complete_not_found_diagnostic() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    lua.exec("empty_loaders", b"package.loaders = {}")
        .expect("empty package.loaders");
    let require = lua.global("require").expect("require");
    let name = lua.string(b"missing").expect("module name");
    let (result, spent) = lua.call_with_budget(require, &[name], 10_000, Limit::FuelPerCall, false);
    let Err(Error::Runtime { message, .. }) = result else {
        panic!("expected module-not-found error, got {result:?}");
    };
    assert_eq!(message, "module 'missing' not found:");
    assert_eq!(spent, 6);
}

#[test]
fn collectgarbage_step_is_synchronous_and_returns_the_completion_flag() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    lua.exec(
        "collectgarbage_step",
        br#"
        local calls = 0
        do
            local proxy = newproxy(true)
            getmetatable(proxy).__gc = function() calls = calls + 1 end
        end
        assert(calls == 0)
        assert(collectgarbage("step") == true)
        assert(calls == 1)
        assert(collectgarbage("collect") == 0)
        assert(calls == 1)
        "#,
    )
    .expect("collectgarbage finishes finalizers synchronously");
}

#[test]
fn collectgarbage_accepts_compatibility_options() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    let expected_count = lua.memory() as u64 / 1024;
    let results = lua
        .exec(
            "collectgarbage_options",
            br#"
            return collectgarbage("count"), collectgarbage("stop"),
                   collectgarbage("restart"), collectgarbage("setpause", 50),
                   collectgarbage("setstepmul", 150)
            "#,
        )
        .expect("recognized collectgarbage options");
    let [Value::Number(count), rest @ ..] = results.as_slice() else {
        panic!("expected a memory count, got {results:?}");
    };
    assert!(
        *count >= expected_count as f64,
        "memory reporting is in KiB"
    );
    assert_eq!(
        rest,
        [
            Value::Number(0.0),
            Value::Number(0.0),
            Value::Number(200.0),
            Value::Number(200.0)
        ]
    );
}

#[test]
fn package_loaders_protocol_custom_searchers_and_cycles() {
    let (loader, _) = map_loader(&[
        ("from_host", b"return 'host:' .. (...)"),
        ("pkg/sub", b"return 'sub:' .. (...)"),
        ("broken", b"return 1 +"),
        ("cyc_a", b"return require('cyc_b')"),
        ("cyc_b", b"return require('cyc_a')"),
    ]);
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    lua.set_loader(loader);

    let out = lua
        .exec(
            "loaders",
            br#"
            assert(type(package.loaders) == "table")
            assert(#package.loaders == 2)
            assert(type(package.loaders[1]) == "function")
            assert(type(package.loaders[2]) == "function")

            -- Direct searcher invocation:
            local miss = package.loaders[1]("absent")
            assert(miss == "\n\tno field package.preload['absent']", tostring(miss))
            package.preload["pre"] = function(n) return "pre:" .. n end
            assert(package.loaders[1]("pre") == package.preload["pre"])
            assert(require("pre") == "pre:pre")

            -- Host loader via package.loaders[2]:
            assert(require("from_host") == "host:from_host")
            assert(require("pkg.sub") == "sub:pkg.sub")

            -- Syntax error in host module raises immediately without falling through to later loaders:
            local fallback_ran = false
            table.insert(package.loaders, function(name)
                fallback_ran = true
                return "\n\tfallback:" .. name
            end)
            local ok_syn, err_syn = pcall(require, "broken")
            assert(not ok_syn and err_syn:find("error loading module 'broken'", 1, true), tostring(err_syn))
            assert(not fallback_ran)

            -- Missing module concatenates all searcher strings (and ignores non-string/non-function):
            table.insert(package.loaders, function() return {} end)
            table.insert(package.loaders, function() return 404 end)
            local ok_miss, err_miss = pcall(require, "nowhere")
            assert(not ok_miss)
            assert(err_miss:find("module 'nowhere' not found:", 1, true), tostring(err_miss))
            assert(err_miss:find("no field package.preload['nowhere']", 1, true), tostring(err_miss))
            assert(err_miss:find("no module 'nowhere'", 1, true), tostring(err_miss))
            assert(err_miss:find("fallback:nowhere", 1, true), tostring(err_miss))
            assert(err_miss:find("404", 1, true), tostring(err_miss))

            -- Insert custom searcher at position 1 (overrides preload and host!):
            table.insert(package.loaders, 1, function(name)
                if name == "virtual:demo" or name == "override_me" then
                    return function(n) return "custom:" .. n end
                end
                return "\n\tno custom " .. name
            end)
            package.preload["override_me"] = function() return "should_not_run" end
            assert(require("override_me") == "custom:override_me")
            assert(require("virtual:demo") == "custom:virtual:demo")
            -- Cached in package.loaded:
            assert(package.loaded["virtual:demo"] == "custom:virtual:demo")

            -- A loader with no return value keeps its explicit cache entry or caches true.
            local explicit = {}
            package.preload.explicit_cache = function(name) package.loaded[name] = explicit end
            assert(require("explicit_cache") == explicit)
            local calls = 0
            package.preload.side_effect = function() calls = calls + 1 end
            assert(require("side_effect") == true)
            assert(require("side_effect") == true and calls == 1)

            -- Circular require raises cleanly and clears sentinel for recovery:
            local ok_cyc, err_cyc = pcall(require, "cyc_a")
            assert(not ok_cyc and err_cyc:find("loop or previous error loading module 'cyc_a'", 1, true), tostring(err_cyc))
            assert(package.loaded["cyc_a"] == nil and package.loaded["cyc_b"] == nil)

            -- Invalid package.loaders type raises standard error:
            local saved = package.loaders
            package.loaders = "not_a_table"
            local ok_bad, err_bad = pcall(require, "unloaded_mod")
            assert(not ok_bad and err_bad:find("'package.loaders' must be a table", 1, true), tostring(err_bad))
            package.loaders = saved
            return true
            "#,
        )
        .expect("runs");
    assert_eq!(out, vec![Value::Boolean(true)]);

    // Hostile package.loaders: unbounded diagnostic concatenation respects string_length and memory limits.
    let mut sl_lua = Lua::new(
        Limits::DEFAULT
            .with_string_length(256)
            .with_memory(128 << 10),
        KEYS,
    )
    .expect("lua");
    let out = sl_lua
        .exec(
            "loaders_string_overflow",
            br#"
            local chunk = string.rep("x", 100)
            package.loaders = {
                function() return chunk end,
                function() return chunk end,
                function() return chunk end,
            }
            local ok, err = pcall(require, "missing")
            assert(not ok and tostring(err):find("string length overflow", 1, true), tostring(err))
            return true
            "#,
        )
        .expect("runs");
    assert_eq!(out, vec![Value::Boolean(true)]);

    // Hostile package.loaders: not-found message assembly must keep transient memory accounted
    // while interning the error string (no double-copy untracked peak beyond the memory cap).
    let mut mem_lua = Lua::new(
        Limits::DEFAULT
            .with_memory(256 << 10)
            .with_string_length(256 << 10),
        KEYS,
    )
    .expect("lua");
    let err = mem_lua.exec(
        "loaders_not_found_transient_mem",
        br#"
        -- Reserve ~160 KiB in a diagnostic string: peak (existing string + transient detail + interned error)
        -- exceeds the 256 KiB cap's 320 KiB ceiling if transient stays tracked through interning.
        local big = string.rep("E", 110000)
        package.loaders = { function() return big end }
        return pcall(require, "missing_big")
        "#,
    );
    assert_eq!(err, Err(Error::Limit(Limit::Memory)));

    // Empty package.loaders at MIN_STRING_LENGTH still formats the standard not-found error cleanly.
    let mut min_sl = Lua::new(
        Limits::DEFAULT.with_string_length(Limits::MIN_STRING_LENGTH),
        KEYS,
    )
    .expect("lua");
    let out = min_sl
        .exec(
            "min_sl_require",
            br#"
            package.loaders = {}
            return pcall(require, "m")
            "#,
        )
        .expect("runs");
    assert_eq!(out[0], Value::Boolean(false));
    let msg = std::str::from_utf8(min_sl.bytes(out[1]).expect("err string")).expect("utf8");
    assert!(
        msg.contains("module 'm' not found:"),
        "unexpected message at MIN_STRING_LENGTH: {msg}"
    );
}

#[test]
fn min_memory_cold_start_stays_well_under_64_kib() {
    let lua = Lua::new(Limits::DEFAULT.with_memory(Limits::MIN_MEMORY), KEYS)
        .expect("MIN_MEMORY (64 KiB) must construct cleanly");
    let cold_bytes = lua.memory();
    assert!(
        cold_bytes < Limits::MIN_MEMORY - (16 << 10),
        "cold-start memory ({cold_bytes} bytes) should keep >= 16 KiB headroom below MIN_MEMORY ({})",
        Limits::MIN_MEMORY
    );
}

#[test]
fn cross_platform_pinned_determinism_for_all_extensions() {
    let script = br#"
        local sb = require("string.buffer")
        local nkeys = require("table.nkeys")
        local isempty = require("table.isempty")
        local isarray = require("table.isarray")
        local clone = require("table.clone")

        local mt = { kind = "pinned" }
        local opts = { dict = { "k2", "k1" }, metatable = { mt } }
        local t = setmetatable({ 10, 20, k2 = "two", k1 = 1 }, mt)
        local c = clone(t)
        local enc = sb.new(opts):encode(t):tostring()
        local dec = sb.new(opts):set(enc):decode()
        local hex = {}
        for i = 1, #enc do hex[i] = string.format("%02x", enc:byte(i)) end
        local u = utf8.char(0x41, 0x20AC, 0x1F600)
        local f = assert(loadfile("helper"))
        print(
            nkeys(c), isempty(c), isarray({ 1, 2 }), isarray(c),
            getmetatable(dec) == mt, dec.k1, dec.k2,
            utf8.len(u), utf8.offset(u, -1), f(), require("helper"),
            table.concat(hex)
        )
    "#;
    let expected_out = "4\tfalse\ttrue\tfalse\ttrue\t1\ttwo\t3\t5\t100\t100\t0e000d03020700000000000024400700000000000034400f002374776f0f0107000000000000f03f\n";
    let mut reference: Option<(u64, usize)> = None;
    for hash in [
        KEYS.hash,
        [0xdead_beef_cafe_babe, 0x0123_4567_89ab_cdef],
        [0, 0],
    ] {
        let (loader, _) = map_loader(&[("helper", b"return 100")]);
        let mut lua = Lua::new(
            Limits::DEFAULT,
            Keys {
                hash,
                random: KEYS.random,
            },
        )
        .expect("lua");
        lua.set_loader(loader);
        let printed = Arc::new(Mutex::new(Vec::new()));
        let sink = printed.clone();
        lua.set_print(Box::new(move |b| sink.lock().unwrap().extend_from_slice(b)));
        lua.exec("pinned", script).expect("runs");
        let out = String::from_utf8(std::mem::take(&mut *printed.lock().unwrap())).expect("utf8");
        let fuel = Limits::DEFAULT.fuel_per_tick - lua.tick_fuel_left();
        let mem = lua.memory();
        assert_eq!(out, expected_out, "hash={hash:?}");
        assert_eq!(fuel, 1397, "pinned cross-platform fuel for hash={hash:?}");
        assert_eq!(mem, 70346, "pinned cross-platform memory for hash={hash:?}");
        if let Some((ref_fuel, ref_mem)) = reference {
            assert_eq!((fuel, mem), (ref_fuel, ref_mem));
        } else {
            reference = Some((fuel, mem));
        }
    }
}
