//! Regression tests for Lua 5.1 / LuaJIT 2.1 conformance edge cases (items 11–18).

use luagee::{GcStress, Keys, Limits, Lua, Value};

const KEYS: Keys = Keys {
    hash: [193, 271],
    random: 42,
};

fn new_lua() -> Lua {
    Lua::new(Limits::DEFAULT, KEYS).expect("valid limits")
}

#[test]
fn debug_getinfo_reports_definition_end_lines() {
    let mut lua = new_lua();
    let output = lua
        .exec(
            "lines",
            br#"
        local function lines(f)
            local info = debug.getinfo(f, 'S')
            return info.linedefined, info.lastlinedefined
        end
        local main = assert(loadstring('return function()\nreturn 42\nend\n\n', '@meta'))
        local main_start, main_end = lines(main)
        local nested_start, nested_end = lines(main())
        local native_start, native_end = lines(assert)
        return main_start, main_end, nested_start, nested_end, native_start, native_end
    "#,
        )
        .unwrap();
    assert_eq!(output, [0.0, 5.0, 1.0, 3.0, -1.0, -1.0].map(Value::Number));
}

#[test]
fn tailcall_to_resumable_builtins_pops_caller_frame() {
    let mut lua = new_lua();
    let out = lua
        .exec(
            "tail_resumable",
            b"
            local outer_env = {
                tag = 'outer',
                pcall = pcall,
                xpcall = xpcall,
                getfenv = getfenv,
                tostring = tostring,
                setmetatable = setmetatable,
                debug = debug,
                table = table,
                string = string,
                error = error,
            }
            local function tail_pcall()
                return pcall(function() return getfenv(2), getfenv(3) end)
            end
            setfenv(tail_pcall, outer_env)
            local ok, e2, e3 = tail_pcall()
            assert(ok == true)
            assert(e2 ~= outer_env and e2 == _G, 'tail-called pcall must not expose caller env at level 2')
            assert(e3 ~= outer_env and e3 == _G, 'tail-called pcall must pop caller frame at level 3')

            local function tail_tostring()
                local obj = setmetatable({}, {
                    __tostring = function() return debug.traceback('ts') end
                })
                return tostring(obj)
            end
            local tb = tail_tostring()
            assert(tb:find('tail_tostring', 1, true) == nil, 'tail-called tostring leaked caller frame: ' .. tb)

            -- Error inside tail-called pcall still unwinds cleanly and returns (false, err).
            local function tail_pcall_err()
                return pcall(function() error('boom') end)
            end
            local ok_e, msg_e = tail_pcall_err()
            assert(ok_e == false and tostring(msg_e):find('boom', 1, true) ~= nil)

            -- Tail-called pcall inside a metamethod returns cleanly to the metamethod's caller.
            local mt = {
                __add = function()
                    return pcall(function() return 77 end)
                end
            }
            local x = setmetatable({}, mt)
            assert((x + 1) == true)

            -- Tail-called table.sort / string.gsub pop caller frame too.
            local function tail_sort()
                return table.sort({ 3, 1, 2 }, function(a, b)
                    local st = debug.traceback('sort')
                    assert(st:find('tail_sort', 1, true) == nil, 'tail-called table.sort leaked caller: ' .. st)
                    return a < b
                end)
            end
            tail_sort()

            local function tail_gsub()
                return string.gsub('ab', '%a', function(ch)
                    local st = debug.traceback('gsub')
                    assert(st:find('tail_gsub', 1, true) == nil, 'tail-called string.gsub leaked caller: ' .. st)
                    return ch:upper()
                end)
            end
            local s, n = tail_gsub()
            assert(s == 'AB' and n == 2)
            return true
            ",
        )
        .expect("tailcall resumable builtins");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn pcall_missing_arg_error_uses_callee_alias() {
    let mut lua = new_lua();
    let out = lua
        .exec(
            "pcall_alias",
            b"
            local myp = pcall
            local ok, err = pcall(function() myp() end)
            assert(ok == false)
            assert(tostring(err):find(\"bad argument #1 to 'myp'\", 1, true) ~= nil, 'got: ' .. tostring(err))
            return true
            ",
        )
        .expect("pcall alias");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn setfenv_and_getfenv_edge_cases_and_per_coroutine_env() {
    for stress in [GcStress::Off, GcStress::Incremental] {
        let mut lua = new_lua();
        lua.set_gc_stress(stress);
        let out = lua
            .exec(
                "fenv_edges",
                b"
                -- setfenv(nil, {}) must error (number expected, got nil).
                local ok_nil, err_nil = pcall(setfenv, nil, {})
                assert(ok_nil == false and tostring(err_nil):find('number expected', 1, true) ~= nil, tostring(err_nil))

                -- setfenv(0/0, {}) and setfenv(1/0, {}) and getfenv(0/0) must error.
                local orig_G = getfenv(0)
                local ok_nan = pcall(setfenv, 0/0, { bad = true })
                assert(ok_nan == false and getfenv(0) == orig_G, 'setfenv(0/0, t) must error and not mutate _G')
                local ok_inf = pcall(setfenv, 1/0, { bad = true })
                assert(ok_inf == false and getfenv(0) == orig_G, 'setfenv(1/0, t) must error and not mutate _G')
                local ok_gnan = pcall(getfenv, 0/0)
                assert(ok_gnan == false, 'getfenv(0/0) must error')

                -- pcall(setfenv, 1, env) targets pcall (native) and must error, not mutate Lua caller!
                local ok_ps, err_ps = pcall(setfenv, 1, { hijacked = true })
                assert(ok_ps == false and tostring(err_ps):find('cannot change environment', 1, true) ~= nil, tostring(err_ps))
                assert(hijacked == nil and getfenv(1) == orig_G)

                -- pcall(getfenv, 1) returns _G, pcall(getfenv, 2) returns Lua caller's custom env.
                local custom = { tag = 'caller', pcall = pcall, getfenv = getfenv, setfenv = setfenv, assert = assert }
                local function probe_caller()
                    setfenv(1, custom)
                    local ok1, g1 = pcall(getfenv, 1)
                    local ok2, g2 = pcall(getfenv, 2)
                    assert(ok1 and g1 == orig_G)
                    assert(ok2 and g2 == custom)
                end
                probe_caller()

                -- setfenv(0, t) inside a coroutine mutates only that coroutine's env, not main thread _G.
                local co_env = {
                    tag = 'co_env',
                    x = 777,
                    getfenv = getfenv,
                    setfenv = setfenv,
                    print = print,
                    loadstring = loadstring,
                    coroutine = coroutine,
                    collectgarbage = collectgarbage,
                }
                local co = coroutine.create(function()
                    setfenv(0, co_env)
                    collectgarbage('collect')
                    local g0 = getfenv(0)
                    local gp = getfenv(print)
                    local lx = loadstring('return x')()
                    local child = coroutine.create(function()
                        return getfenv(0) == co_env
                    end)
                    local ok_c, child_same = coroutine.resume(child)
                    return g0 == co_env, gp == co_env, lx, ok_c and child_same
                end)
                local ok_co, is_co, is_gp, lx, child_same = coroutine.resume(co)
                assert(ok_co == true and is_co == true and is_gp == true and lx == 777 and child_same == true)
                assert(getfenv(0) == orig_G, 'coroutine setfenv(0, t) must not mutate main thread _G')
                return true
                ",
            )
            .expect("fenv edges");
        assert_eq!(out, vec![Value::Boolean(true)], "stress={stress:?}");

        // Host Vm::set_fenv / get_fenv on a coroutine thread must not mutate main globals.
        let co_val = lua
            .exec(
                "make_co",
                b"return coroutine.create(function() return getfenv(0) end)",
            )
            .expect("co")[0];
        let co_env = lua.new_table().expect("co_env");
        let main_g = lua.globals();
        assert_eq!(lua.vm().get_fenv(co_val), Some(main_g));
        assert!(lua.vm().set_fenv(co_val, co_env).expect("set_fenv"));
        assert_eq!(lua.vm().get_fenv(co_val), Some(co_env));
        assert_eq!(
            lua.globals(),
            main_g,
            "set_fenv on coroutine must not mutate main globals"
        );
    }
}

#[test]
fn require_uses_unforgeable_loading_sentinel() {
    let mut lua = new_lua();
    let out = lua
        .exec(
            "require_sentinel",
            b"
            package.loaded['x_forge'] = package.loaded
            local r = require('x_forge')
            assert(r == package.loaded)
            return true
            ",
        )
        .expect("require unforgeable sentinel");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn tonumber_with_base_accepts_leading_plus() {
    let mut lua = new_lua();
    let out = lua
        .exec(
            "tonumber_plus",
            b"
            assert(tonumber('+ff', 16) == 255)
            assert(tonumber('+101', 2) == 5)
            assert(tonumber('+0xff', 16) == 255)
            assert(tonumber(' +42 ', 10) == 42)
            assert(tonumber('+', 16) == nil)
            assert(tonumber('-+1', 16) == nil)
            return true
            ",
        )
        .expect("tonumber leading plus");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn pairs_captures_builtin_next_not_global_next() {
    let mut lua = new_lua();
    let out = lua
        .exec(
            "pairs_next",
            b"
            local saved = _G.next
            _G.next = function() error('hijacked') end
            local sum = 0
            for _, v in pairs({ a = 10, b = 20, c = 30 }) do
                sum = sum + v
            end
            _G.next = saved
            assert(sum == 60)
            return true
            ",
        )
        .expect("pairs captures builtin next");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn load_reader_coerces_numeric_chunks_to_string() {
    let mut lua = new_lua();
    let out = lua
        .exec(
            "load_reader_num",
            b"
            local chunks = { 'return ', 123, ' + ', 4.5 }
            local i = 0
            local fn, err = load(function()
                i = i + 1
                return chunks[i]
            end)
            assert(fn ~= nil, tostring(err))
            assert(fn() == 127.5)
            return true
            ",
        )
        .expect("load reader number coercion");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn debug_traceback_and_getinfo_conformance() {
    let mut lua = new_lua();
    let out = lua
        .exec(
            "debug_conformance",
            b"
            -- debug.traceback('') must start with a leading newline.
            local tb_empty = debug.traceback('')
            assert(tb_empty:sub(1, 17) == '\\nstack traceback:', 'got: ' .. string.format('%q', tb_empty:sub(1, 25)))
            assert(debug.traceback():sub(1, 16) == 'stack traceback:')
            assert(debug.traceback(nil) == nil)
            assert(debug.traceback(false) == false)

            -- debug.traceback(co, 'hi') formats coroutine stack.
            local co = coroutine.create(function()
                local function inner_yield()
                    coroutine.yield('paused')
                end
                inner_yield()
            end)
            assert(coroutine.resume(co) == true)
            local tb_co = debug.traceback(co, 'hi')
            assert(type(tb_co) == 'string', 'expected string, got ' .. type(tb_co))
            assert(tb_co:sub(1, 19) == 'hi\\nstack traceback:', 'got: ' .. tb_co)
            assert(tb_co:find('inner_yield', 1, true) ~= nil, 'missing coroutine frame: ' .. tb_co)
            local tb_co_nomsg = debug.traceback(co)
            assert(type(tb_co_nomsg) == 'string' and tb_co_nomsg:sub(1, 16) == 'stack traceback:')
            assert(tb_co_nomsg:find('inner_yield', 1, true) ~= nil)
            assert(debug.traceback(co, false) == false)
            assert(debug.traceback(co, nil) == nil)

            -- debug.getinfo(0).func must return debug.getinfo.
            local info0 = debug.getinfo(0)
            assert(info0 ~= nil and info0.func == debug.getinfo, 'expected debug.getinfo(0).func == debug.getinfo')
            return true
            ",
        )
        .expect("debug traceback and getinfo");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn tail_called_getfenv_sees_the_surviving_lua_or_protected_caller() {
    let mut lua = new_lua();
    let values = lua
        .exec(
            "tail_env",
            br"
        local get = getfenv
        local function tail() return get(1) end
        local function outer() local env = tail(); return env end
        local caller_env = {}
        setfenv(tail, {})
        setfenv(outer, caller_env)
        local ok, protected_env = pcall(tail)
        return outer() == caller_env, ok, protected_env == _G
    ",
        )
        .unwrap();
    assert_eq!(values, vec![Value::Boolean(true); 3]);
}
