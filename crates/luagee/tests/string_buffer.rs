//! Comprehensive tests for LuaJIT 2.1 `string.buffer` (`require("string.buffer")`):
//! API semantics, exact `lj_serialize.c` wire-format interoperability against reference LuaJIT `-joff`,
//! memory/fuel/depth/corrupt-input hardening, GC stress, and hash-key independence.

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use luagee::{Error, GcStress, Keys, Limit, Limits, Lua, Value};

const KEYS: Keys = Keys {
    hash: [0x1111_2222_3333_4444, 0x5555_6666_7777_8888],
    random: 42,
};

fn lua_with(limits: Limits) -> Lua {
    Lua::new(limits, KEYS).expect("interpreter")
}

fn lua() -> Lua {
    lua_with(Limits::DEFAULT)
}

#[test]
fn lazy_preload_and_module_surface() {
    let mut lua = lua();
    let out = lua
        .exec(
            "surface",
            br#"
            assert(string.buffer == nil, "string.buffer must not pollute string table eagerly")
            assert(package.loaded["string.buffer"] == nil)
            assert(type(package.preload["string.buffer"]) == "function")
            local buf = require("string.buffer")
            assert(type(buf) == "table")
            assert(package.loaded["string.buffer"] == buf)
            assert(require("string.buffer") == buf)
            assert(string.buffer == nil)
            assert(type(buf.new) == "function")
            assert(type(buf.encode) == "function")
            assert(type(buf.decode) == "function")
            local b = buf.new()
            assert(type(b) == "userdata")
            assert(getmetatable(b) == "buffer")
            -- FFI-only raw-pointer methods are intentionally omitted in sandbox.
            assert(b.ref == nil and b.reserve == nil and b.commit == nil and b.putcdata == nil)
            return #b, tostring(b), b:tostring()
            "#,
        )
        .expect("runs");
    assert_eq!(out[0], Value::Number(0.0));
    assert_eq!(lua.bytes(out[1]), Some(&b""[..]));
    assert_eq!(lua.bytes(out[2]), Some(&b""[..]));
}

#[test]
fn put_putf_get_set_reset_free_skip_tostring_len_concat() {
    let mut lua = lua();
    let out = lua
        .exec(
            "methods",
            br#"
            local buffer = require("string.buffer")
            local b = buffer.new()
            assert(b:put("hello", " ", 42, " ", 1.5) == b)
            assert(#b == 12)
            assert(b:tostring() == "hello 42 1.5")
            assert(tostring(b) == "hello 42 1.5")
            assert(string.format("[%s]", b) == "[hello 42 1.5]")

            -- put from another buffer and __tostring metamethod
            local b2 = buffer.new(64)
            local custom = setmetatable({}, { __tostring = function() return "!" end })
            local custom_num = setmetatable({}, { __tostring = function() return 7 end })
            b2:put(b, custom, custom_num)
            assert(b2:tostring() == "hello 42 1.5!7")
            assert(#b == 12)

            -- self-put matches LuaJIT 2.1 error (direct and via __tostring metamethod)
            local ok_self, err_self = pcall(function() b:put(b) end)
            assert(not ok_self and err_self:find("cannot put buffer into itself", 1, true), tostring(err_self))
            local self_ts = setmetatable({}, { __tostring = function() return b end })
            local ok_self_ts, err_self_ts = pcall(function() b:put(self_ts) end)
            assert(not ok_self_ts and err_self_ts:find("cannot put buffer into itself", 1, true), tostring(err_self_ts))

            -- hostile __tostring mutating target buffer mid-put (free / set / put)
            local mut_buf = buffer.new():put("old")
            local mut_ts = setmetatable({}, {
                __tostring = function()
                    mut_buf:free():set("cow:")
                    return "appended"
                end,
            })
            mut_buf:put(mut_ts, "!")
            assert(mut_buf:tostring() == "cow:appended!")

            -- bad __tostring retry does not loop
            local bad_ts = setmetatable({}, { __tostring = function(x) return x end })
            local ok_ts, err_ts = pcall(function() b:put(bad_ts) end)
            assert(not ok_ts and err_ts:find("string/number/__tostring expected", 1, true), tostring(err_ts))

            -- putf with format specifiers and sneaky __tostring mutating buffer
            b:reset()
            assert(#b == 0)
            b:putf("x=%04d s=%-5s q=%q %%", 9, "ab", "a\nb")
            assert(b:tostring() == 'x=0009 s=ab    q="a\\\nb" %')
            local sneaky = setmetatable({}, { __tostring = function() b:free(); return "fresh" end })
            b:putf("(%s)", sneaky)
            assert(b:tostring() == "(fresh)")

            -- get() with multiple lengths, 0, nil, past EOF
            b:reset():put("abcdefgh")
            local g1, g2, g3, g4 = b:get(2, 0, 3, nil)
            assert(g1 == "ab" and g2 == "" and g3 == "cde" and g4 == "fgh" and #b == 0)
            assert(b:get() == "")
            local r1, r2 = b:put("xy"):get(10, 5)
            assert(r1 == "xy" and r2 == "" and #b == 0)

            -- skip()
            b:reset():put("0123456789")
            assert(b:skip(3) == b and b:tostring() == "3456789" and #b == 7)
            assert(b:skip(100) == b and #b == 0 and b:tostring() == "")

            -- set() zero-copy COW + write materialization + GC survival
            do
                local ephemeral = string.rep("Z", 500) .. "tail"
                b:set(ephemeral)
            end
            collectgarbage()
            collectgarbage()
            assert(#b == 504)
            assert(b:get(4) == "ZZZZ")
            assert(#b == 500)
            b:put("!") -- triggers COW materialization
            assert(#b == 501)
            local tail = b:skip(496):get()
            assert(tail == "tail!")

            -- reset() clears COW reference cleanly
            b:set("temp"):reset()
            assert(#b == 0 and b:tostring() == "")

            -- free() empties and chains
            assert(b:put("data"):free() == b)
            assert(#b == 0 and b:tostring() == "")
            b:put("reused")
            assert(b:tostring() == "reused")

            -- __concat in all directions (string, number, buffer, custom __concat, error)
            local c = buffer.new():put("mid")
            assert(c .. "_r" == "mid_r")
            assert("l_" .. c == "l_mid")
            assert(c .. c == "midmid")
            assert(c .. 99 == "mid99")
            assert(11 .. c == "11mid")
            local ct = setmetatable({}, { __concat = function(a, d) return tostring(a) .. "+" .. tostring(d) end })
            assert(c .. ct == "mid+" .. tostring(ct))
            assert(ct .. c == tostring(ct) .. "+mid")
            local ok_cat = pcall(function() return c .. {} end)
            assert(not ok_cat)

            -- argument validation matches LuaJIT 2.1
            assert(not pcall(function() b:get(-1) end))
            assert(not pcall(function() b:skip(-1) end))
            assert(not pcall(function() b:set(123) end))
            assert(not pcall(function() b:set(b2) end))
            assert(not pcall(function() buffer.new(-1) end))
            assert(not pcall(function() buffer.new("bad") end))
            assert(not pcall(function() buffer.new(10, nil) end))
            assert(not pcall(function() buffer.new({ dict = { 123 } }) end))
            assert(not pcall(function() buffer.new({ metatable = { "nope" } }) end))
            assert(not pcall(function() buffer.decode(123) end))
            return true
            "#,
        )
        .expect("runs");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn free_and_set_refund_memory_including_during_incremental_gc() {
    for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
        let mut lua = lua_with(Limits::DEFAULT.with_memory(4 << 20));
        lua.set_gc_stress(stress);
        lua.exec(
            "setup",
            br#"
            local buffer = require("string.buffer")
            b = buffer.new()
            "#,
        )
        .expect("setup");
        lua.collect().expect("baseline collect");
        let base_mem = lua.memory();

        lua.exec("fill", b"b:put(string.rep('A', 200000))")
            .expect("fill");
        let full_mem = lua.memory();
        assert!(
            full_mem >= base_mem + 200_000,
            "{stress:?}: buffer growth must be counted in lua.memory(): base={base_mem}, full={full_mem}"
        );

        lua.exec("free", b"b:free()").expect("free");
        let after_free = lua.memory();
        assert!(
            after_free <= full_mem - 200_000,
            "{stress:?}: b:free() must refund capacity immediately: full={full_mem}, after_free={after_free}"
        );

        // Verify exact recount on GC completion matches tracked memory (no drift across sweep).
        lua.collect().expect("post-free collect");
        let after_gc = lua.memory();
        assert!(
            after_gc < base_mem + (64 << 10),
            "{stress:?}: memory after collect should return near base: base={base_mem}, after_gc={after_gc}"
        );
    }
}

#[test]
fn buffer_capacity_tracks_compaction_growth_and_copy_on_write() {
    let mut lua = lua();
    lua.exec(
        "buffer_capacity",
        br#"
        local buffer = require("string.buffer")
        local function bytes() return collectgarbage("count") * 1024 end
        local chunk = string.rep("a", 32)
        local suffix = string.rep("b", 38)
        local ok, err = pcall(buffer.new, 0x7fffff01)
        assert(not ok and err:find("number out of range", 1, true))
        local empty = buffer.new()
        local hinted = buffer.new(0x7fffff00)
        local small = buffer.new(1)
        local cow = buffer.new():set(chunk)
        local unused = buffer.new()

        local full = bytes()
        cow:put(unused)
        assert(bytes() == full)
        hinted:free()
        assert(full - bytes() == 4096)
        full = bytes()
        small:free()
        assert(full - bytes() == 32)

        full = bytes()
        empty:put("")
        assert(full == bytes())
        empty:put(chunk)
        assert(bytes() - full == 32)

        -- Four bytes consumed qualifies for in-place compaction at capacity 32.
        full = bytes()
        empty:skip(4):put("bcde")
        assert(bytes() == full)
        assert(empty:tostring() == chunk:sub(5) .. "bcde")

        -- A single consumed byte leaves too little slack, so the next write grows.
        full = bytes()
        empty:skip(1):put("f")
        assert(bytes() - full == 32)
        assert(empty:tostring() == chunk:sub(6) .. "bcdef")

        full = bytes()
        empty:set(chunk)
        assert(full - bytes() == 64)
        full = bytes()
        empty:skip(1):put("g")
        assert(bytes() - full == 32)
        assert(empty:tostring() == chunk:sub(2) .. "g")

        hinted:put(chunk):skip(10)
        full = bytes()
        hinted:put(suffix)
        assert(bytes() - full == 32)
        assert(hinted:tostring() == chunk:sub(11) .. suffix)
        "#,
    )
    .expect("deterministic backing accounting");
}

#[test]
fn buffer_copy_and_concat_read_only_the_unconsumed_bytes() {
    let mut lua = lua();
    lua.exec(
        "buffer_copy",
        br#"
        local buffer = require("string.buffer")
        local owned = buffer.new():put("skip", string.rep("a", 4096), "tail"):skip(4)
        local cow = buffer.new():set("skipTAIL"):skip(4)
        local empty = buffer.new()
        local copy = buffer.new():put(owned, cow, empty)
        assert(copy:tostring() == string.rep("a", 4096) .. "tailTAIL")
        assert(cow .. empty == "TAIL")
        assert(empty .. cow == "TAIL")
        assert(owned:get(4096) == string.rep("a", 4096))
        assert(owned .. cow == "tailTAIL")
        assert(cow:get() == "TAIL")
        assert(cow:get() == "")
        cow:put("fresh")
        assert(cow:tostring() == "fresh")

        local proxy = newproxy(true)
        getmetatable(proxy).__tostring = function() return "from userdata" end
        assert(empty:put(proxy):get() == "from userdata")
        local ok, err = pcall(empty.put, proxy, "bad receiver")
        assert(not ok and err:find("buffer expected", 1, true))
        ok, err = pcall(empty.put, empty, {})
        assert(not ok and err:find("string/number/__tostring expected, got table", 1, true))
        ok, err = pcall(function() return {} .. empty end)
        assert(not ok and err:find("attempt to concatenate a table value", 1, true))
        "#,
    )
    .expect("copies preserve cursor and receiver semantics");
}

#[test]
fn buffer_bulk_put_and_fully_drained_owned_buffers_charge_only_for_live_bytes() {
    let mut lua = lua();
    let inputs = lua
        .exec(
            "buffer_copy_fuel",
            br#"
            local buffer = require("string.buffer")
            local text = string.rep("x", 32)
            local owned = buffer.new():put(text)
            local cow = buffer.new():set(text)
            local from_owned, from_cow = buffer.new(), buffer.new()
            local drained_by_skip = buffer.new():put(text):skip(#text)
            local drained_by_get = buffer.new():put(text)
            drained_by_get:get(#text)
            local drained_by_decode = buffer.new():put("\x3f" .. string.rep("d", 31))
            assert(#drained_by_decode:decode() == 31)
            return from_owned.put, from_owned, owned, from_cow, cow, text,
                buffer.new(32), drained_by_skip, drained_by_get, drained_by_decode
            "#,
        )
        .expect("buffers and methods");
    let mut fuel = |dest, source| {
        let (result, spent) = lua.call_with_budget(
            inputs[0],
            &[dest, source],
            10_000,
            Limit::FuelPerCall,
            false,
        );
        assert_eq!(result, Ok(vec![dest]));
        spent
    };
    assert_eq!(fuel(inputs[1], inputs[2]), fuel(inputs[3], inputs[4]));
    let empty = fuel(inputs[6], inputs[5]);
    assert_eq!(fuel(inputs[7], inputs[5]), empty);
    assert_eq!(fuel(inputs[8], inputs[5]), empty);
    assert_eq!(fuel(inputs[9], inputs[5]), empty);
}

#[test]
fn buffer_wire_ignores_deleted_keys_and_trailing_array_holes() {
    let mut lua = lua();
    lua.exec(
        "buffer_wire_shape",
        br#"
        local buffer = require("string.buffer")
        local source = { true, false, true, gone = true, keep = false }
        source[2] = nil
        source[3] = nil
        source.gone = nil
        assert(buffer.encode(source) == "\x0d\x02\x01\x02\x24keep\x01")

        local stream = buffer.new({ dict = {}, metatable = {} })
        assert(stream:encode({ x = true }):get() == "\x09\x01\x21x\x02")
        local zero_based = buffer.decode("\x0b\x02\x01\x01\x02\x22ok\x02")
        assert(zero_based[0] == false and zero_based[1] == true and zero_based.ok == true)
        "#,
    )
    .expect("wire shape follows live keys");
}

#[test]
fn encode_decode_all_types_streaming_dict_metatable_and_golden_luajit_wire_vectors() {
    let mut lua = lua();
    let out = lua
        .exec(
            "wire",
            br#"
            local buffer = require("string.buffer")

            local function to_hex(s)
                local out = {}
                for i = 1, #s do out[i] = string.format("%02x", s:byte(i)) end
                return table.concat(out, " ")
            end
            local function from_hex(h)
                return (h:gsub("%s+", ""):gsub("%x%x", function(x) return string.char(tonumber(x, 16)) end))
            end

            -- Exact LuaJIT 2.1 wire vectors verified against `luajit -joff`:
            assert(to_hex(buffer.encode(nil)) == "00")
            assert(to_hex(buffer.encode(false)) == "01")
            assert(to_hex(buffer.encode(true)) == "02")
            assert(to_hex(buffer.encode(-0.0)) == "07 00 00 00 00 00 00 00 80")
            assert(to_hex(buffer.encode({})) == "08")
            assert(to_hex(buffer.encode("")) == "20")
            assert(to_hex(buffer.encode("a")) == "21 61")

            -- U124 string length boundaries (0, 1, 191, 192, 8127, 8128):
            local cases = {
                { 0, "20" },
                { 1, "21" },
                { 191, "df" },
                { 192, "e0 00" },
                { 8127, "fe ff" },
                { 8128, "ff e0 1f 00 00" },
            }
            for _, c in ipairs(cases) do
                local s = string.rep("a", c[1])
                local enc = buffer.encode(s)
                local hdr = enc:sub(1, #enc - c[1])
                assert(to_hex(hdr) == c[2], "hdr mismatch for len=" .. c[1] .. ": " .. to_hex(hdr))
                assert(buffer.decode(enc) == s)
            end

            -- Decode LuaJIT 2.1 SER_TAG_INT (0x06) 32-bit signed integers (from LJ_DUALNUM builds):
            assert(buffer.decode(from_hex("06 2a 00 00 00")) == 42)
            assert(buffer.decode(from_hex("06 ff ff ff ff")) == -1)
            assert(buffer.decode(from_hex("06 00 00 00 80")) == -2147483648)

            -- Decode LuaJIT 2.1 0-based array (tag 0x0a) captured from `luajit -joff`:
            local z = buffer.decode(from_hex("0a 03 24 7a 65 72 6f 23 6f 6e 65 23 74 77 6f"))
            assert(z[0] == "zero" and z[1] == "one" and z[2] == "two" and #z == 2)

            -- Decode LuaJIT 2.1 mixed 1-based array + hash (tag 0x0d) captured from `luajit -joff`:
            local m = buffer.decode(from_hex("0d 03 03 07 00 00 00 00 00 00 24 40 07 00 00 00 00 00 00 34 40 21 62 02 21 63 01 21 61 21 78"))
            assert(m[1] == 10 and m[2] == 20 and m.a == "x" and m.b == true and m.c == false)

            -- Round-trip special floats (-0.0, inf, -inf, NaN):
            local nz = buffer.decode(buffer.encode(-0.0))
            assert(nz == 0 and 1 / nz == -math.huge)
            assert(buffer.decode(buffer.encode(math.huge)) == math.huge)
            assert(buffer.decode(buffer.encode(-math.huge)) == -math.huge)
            local nan_v = buffer.decode(buffer.encode(0 / 0))
            assert(nan_v ~= nan_v)

            -- Round-trip sparse array with holes and 0-key:
            local sparse = { [0] = "z", [1] = "a", [3] = "c", [10] = "j", k = "v" }
            local dec_sparse = buffer.decode(buffer.encode(sparse))
            assert(dec_sparse[0] == "z" and dec_sparse[1] == "a" and dec_sparse[2] == nil
                and dec_sparse[3] == "c" and dec_sparse[10] == "j" and dec_sparse.k == "v")

            -- Streaming encode + decode:
            local stream = buffer.new()
            stream:encode(nil):encode(true):encode(false):encode(3.25):encode("hi"):encode({1, a = 2})
            assert(stream:decode() == nil)
            assert(stream:decode() == true)
            assert(stream:decode() == false)
            assert(stream:decode() == 3.25)
            assert(stream:decode() == "hi")
            local last = stream:decode()
            assert(last[1] == 1 and last.a == 2 and #stream == 0)

            -- dict + metatable options (including `false` retired slot, duplicates, non-whitelisted mt ignored, GC survival):
            local mt1 = { tag = "mt1" }
            local mt_unlisted = { tag = "other" }
            local be, bd
            do
                local opts = {
                    dict = { "alpha", false, "beta", "alpha" },
                    metatable = { mt1, false },
                }
                be = buffer.new(opts)
                bd = buffer.new(opts)
            end
            collectgarbage()
            collectgarbage()
            local payload = setmetatable({
                alpha = 1,
                beta = 2,
                gamma = 3,
                inner = setmetatable({ alpha = "alpha" }, mt_unlisted),
            }, mt1)
            be:encode(payload)
            local wire = be:tostring()
            -- Exact LuaJIT dict+mt tag check: starts with SER_TAG_DICT_MT (0x0e) idx 0 (0x00)
            assert(wire:byte(1) == 0x0e and wire:byte(2) == 0x00)
            -- Decode with matching buffer:
            local out_tbl = bd:set(wire):decode()
            assert(getmetatable(out_tbl) == mt1)
            assert(getmetatable(out_tbl.inner) == nil)
            assert(out_tbl.alpha == 1 and out_tbl.beta == 2 and out_tbl.gamma == 3 and out_tbl.inner.alpha == "alpha")
            -- Decode dict+mt vector captured directly from `luajit -joff`:
            local lj_dict_mt = from_hex("0e 00 09 03 25 67 61 6d 6d 61 07 00 00 00 00 00 00 08 40 0f 02 07 00 00 00 00 00 00 00 40 0f 00 07 00 00 00 00 00 00 f0 3f")
            local from_lj = bd:set(lj_dict_mt):decode()
            assert(getmetatable(from_lj) == mt1 and from_lj.alpha == 1 and from_lj.beta == 2 and from_lj.gamma == 3)

            -- Depth limit (100 succeeds, 101 fails cleanly):
            local function nest(n)
                local x = 1
                for _ = 1, n do x = { x } end
                return x
            end
            local enc100 = buffer.encode(nest(100))
            local dec100 = buffer.decode(enc100)
            local cur = dec100
            for _ = 1, 100 do cur = cur[1] end
            assert(cur == 1)
            local ok101, err101 = pcall(buffer.encode, nest(101))
            assert(not ok101 and err101:find("too deep to serialize", 1, true), tostring(err101))

            -- Failed buf:encode rolls back partial bytes:
            local atomic = buffer.new():put("prefix:")
            local ok_bad, err_bad = pcall(function() atomic:encode({ 1, 2, fn = function() end }) end)
            assert(not ok_bad and err_bad:find("cannot serialize 'function'", 1, true), tostring(err_bad))
            assert(atomic:tostring() == "prefix:")

            -- Failed buf:decode preserves read cursor:
            local bad_stream = buffer.new():put("\0\x13")
            assert(bad_stream:decode() == nil)
            assert(#bad_stream == 1)
            local ok_dec, err_dec = pcall(function() return bad_stream:decode() end)
            assert(not ok_dec and err_dec:find("cannot deserialize tag 0x13", 1, true), tostring(err_dec))
            assert(#bad_stream == 1)
            return true
            "#,
        )
        .expect("runs");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn live_wire_interop_with_reference_luajit_when_available() {
    let luajit = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../temp/ref/luajit/src/luajit");
    if !luajit.exists() {
        // Offline / pre-ref-build cargo test runs still verify pinned LuaJIT golden vectors above.
        return;
    }

    // 1. Encode complex object + dict + metatable in luagee, decode & verify in real LuaJIT -joff!
    let mut lua = lua();
    let vals = lua
        .exec(
            "encode_for_luajit",
            br#"
            local buffer = require("string.buffer")
            local mt = { kind = "vec" }
            local opts = { dict = { "x", "y", false, "label" }, metatable = { mt } }
            local b = buffer.new(opts)
            local obj = setmetatable({
                10, 20, 30,
                x = -42.5,
                y = 0,
                label = string.rep("z", 250),
                nested = { [0] = "zero", ok = true, no = false, big = string.rep("q", 8200) },
            }, mt)
            b:encode(obj)
            local s = b:tostring()
            local hex = {}
            for i = 1, #s do hex[i] = string.format("%02x", s:byte(i)) end
            return table.concat(hex)
            "#,
        )
        .expect("luagee encode");
    let hex_from_luagee = std::str::from_utf8(lua.bytes(vals[0]).expect("hex"))
        .expect("ascii")
        .to_owned();

    let lj_decode_script = format!(
        r#"
        local buffer = require("string.buffer")
        local raw = ("{hex_from_luagee}"):gsub("%x%x", function(h) return string.char(tonumber(h, 16)) end)
        local mt = {{ kind = "vec" }}
        local opts = {{ dict = {{ "x", "y", false, "label" }}, metatable = {{ mt }} }}
        local b = buffer.new(opts)
        local obj = b:set(raw):decode()
        assert(#b == 0)
        assert(getmetatable(obj) == mt)
        assert(obj[1] == 10 and obj[2] == 20 and obj[3] == 30)
        assert(obj.x == -42.5 and obj.y == 0)
        assert(obj.label == string.rep("z", 250))
        assert(obj.nested[0] == "zero" and obj.nested.ok == true and obj.nested.no == false)
        assert(obj.nested.big == string.rep("q", 8200))

        -- Now encode back in LuaJIT -joff and emit hex to stdout for luagee to decode!
        local enc = buffer.new(opts):encode(obj):tostring()
        local out = {{}}
        for i = 1, #enc do out[i] = string.format("%02x", enc:byte(i)) end
        io.write(table.concat(out))
        "#
    );
    let output = Command::new(&luajit)
        .args(["-joff", "-e", &lj_decode_script])
        .output()
        .expect("run ref luajit");
    assert!(
        output.status.success(),
        "ref LuaJIT failed decoding luagee wire data: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let hex_from_luajit = String::from_utf8(output.stdout).expect("hex from luajit");

    // 2. Decode real LuaJIT -joff output back in luagee and verify every field!
    let verify_script = format!(
        r#"
        local buffer = require("string.buffer")
        local raw = ("{hex_from_luajit}"):gsub("%x%x", function(h) return string.char(tonumber(h, 16)) end)
        local mt = {{ kind = "vec" }}
        local opts = {{ dict = {{ "x", "y", false, "label" }}, metatable = {{ mt }} }}
        local b = buffer.new(opts)
        local obj = b:set(raw):decode()
        assert(#b == 0)
        assert(getmetatable(obj) == mt)
        assert(obj[1] == 10 and obj[2] == 20 and obj[3] == 30)
        assert(obj.x == -42.5 and obj.y == 0)
        assert(obj.label == string.rep("z", 250))
        assert(obj.nested[0] == "zero" and obj.nested.ok == true and obj.nested.no == false)
        assert(obj.nested.big == string.rep("q", 8200))
        return true
        "#
    );
    let verified = lua
        .exec("decode_from_luajit", verify_script.as_bytes())
        .expect("luagee decodes ref luajit wire data");
    assert_eq!(verified, vec![Value::Boolean(true)]);
}

#[test]
fn hostile_corrupt_decode_oom_fuel_and_cycles_never_panic_or_leak() {
    let mut lua = lua_with(
        Limits::DEFAULT
            .with_memory(2 << 20)
            .with_string_length(64 << 10)
            .with_fuel_per_call(2_000_000)
            .with_fuel_per_tick(10_000_000),
    );
    let out = lua
        .exec(
            "hostile_decode",
            br#"
            local buffer = require("string.buffer")
            local function from_hex(h)
                return (h:gsub("%s+", ""):gsub("%x%x", function(x) return string.char(tonumber(x, 16)) end))
            end
            local function expect_err(fn, substr)
                local ok, err = pcall(fn)
                assert(not ok, "expected error containing: " .. substr)
                assert(tostring(err):find(substr, 1, true), "got: " .. tostring(err) .. " expected: " .. substr)
            end

            -- Huge size hint clamped safely (no OOM).
            local hinted = buffer.new(1000000000)
            assert(#hinted == 0)

            -- Cyclic table encode fails with depth limit.
            local cyc = {}
            cyc.self = cyc
            expect_err(function() buffer.encode(cyc) end, "too deep to serialize")

            -- Unsupported types fail cleanly.
            expect_err(function() buffer.encode(function() end) end, "cannot serialize 'function'")
            expect_err(function() buffer.encode(coroutine.create(function() end)) end, "cannot serialize 'thread'")
            expect_err(function() buffer.encode(hinted) end, "cannot serialize 'userdata'")

            -- Corrupt / crafted hostile decode payloads:
            expect_err(function() buffer.decode("") end, "unexpected end of buffer")
            expect_err(function() buffer.decode("\0\0") end, "left-over data in buffer")
            expect_err(function() buffer.decode(from_hex("e0")) end, "unexpected end of buffer")
            expect_err(function() buffer.decode(from_hex("ff 01 02")) end, "unexpected end of buffer")
            -- Giant crafted string length (0xffffffff):
            expect_err(function() buffer.decode(from_hex("ff ff ff ff ff")) end, "unexpected end of buffer")
            -- Giant crafted narray (0x10000000) in 6 bytes:
            expect_err(function() buffer.decode(from_hex("0c ff 00 00 00 10")) end, "unexpected end of buffer")
            -- Giant crafted nhash (0x10000000) in 6 bytes:
            expect_err(function() buffer.decode(from_hex("09 ff 00 00 00 10")) end, "unexpected end of buffer")
            -- Truncated int/num:
            expect_err(function() buffer.decode(from_hex("06 01 02")) end, "unexpected end of buffer")
            expect_err(function() buffer.decode(from_hex("07 01 02 03 04")) end, "unexpected end of buffer")
            -- Unsupported / invalid tags (lightud, FFI int64/uint64/complex, reserved):
            expect_err(function() buffer.decode(from_hex("03")) end, "cannot deserialize tag 0x03")
            expect_err(function() buffer.decode(from_hex("10 00 00 00 00 00 00 00 00")) end, "cannot deserialize tag 0x10")
            expect_err(function() buffer.decode(from_hex("11 00 00 00 00 00 00 00 00")) end, "cannot deserialize tag 0x11")
            expect_err(function() buffer.decode(from_hex("12")) end, "cannot deserialize tag 0x12")
            -- Nested dict_mt tag 0x0e 0x00 0x0e:
            local bd = buffer.new({ dict = { "a", false }, metatable = { {}, false } })
            expect_err(function() bd:set(from_hex("0e 00 0e 00 08")):decode() end, "cannot deserialize tag 0x0e")
            -- Out-of-bounds / retired false dictionary indices:
            expect_err(function() bd:set(from_hex("0f 01")):decode() end, "cannot deserialize dictionary index 2")
            expect_err(function() bd:set(from_hex("0f 09")):decode() end, "cannot deserialize dictionary index 10")
            expect_err(function() bd:set(from_hex("0f ff ff ff ff ff")):decode() end, "cannot deserialize dictionary index 4294967296")
            expect_err(function() bd:set(from_hex("0e 01 08")):decode() end, "cannot deserialize dictionary index 2")
            -- Duplicate hash key in crafted payload: { ["a"]=1, ["a"]=2 } and { [0.0]=1, [-0.0]=2 }
            expect_err(function() buffer.decode(from_hex("09 02 21 61 06 01 00 00 00 21 61 06 02 00 00 00")) end, "duplicate table key")
            expect_err(function() buffer.decode(from_hex("09 02 07 00 00 00 00 00 00 00 00 02 07 00 00 00 00 00 00 00 80 02")) end, "duplicate table key")
            -- Nil hash key in crafted payload:
            expect_err(function() buffer.decode(from_hex("09 01 00 01")) end, "table index is nil")
            -- NaN hash key in crafted payload:
            expect_err(function() buffer.decode(from_hex("09 01 07 00 00 00 00 00 00 f8 7f 01")) end, "table index is NaN")
            -- Non-canonical NaN payloads decode and re-encode identically (zero NaN-payload leakage):
            local nan1 = buffer.decode(from_hex("07 bc 9a 78 56 34 12 f8 7f"))
            local nan2 = buffer.decode(from_hex("07 01 00 00 00 00 00 f8 ff"))
            assert(nan1 ~= nan1 and nan2 ~= nan2)
            assert(buffer.encode(nan1) == buffer.encode(nan2))
            assert(buffer.encode(nan1) == from_hex("07 00 00 00 00 00 00 f8 7f"))
            -- Boundary empty/1-slot array tags (0x0c 0x00, 0x0c 0x01, 0x0a 0x01 0x00):
            assert(next(buffer.decode(from_hex("0c 00"))) == nil)
            assert(next(buffer.decode(from_hex("0c 01"))) == nil)
            assert(next(buffer.decode(from_hex("0a 01 00"))) == nil)
            -- Deep nesting > 100 on decode:
            expect_err(function() buffer.decode(string.rep("\x0c\x02", 101) .. "\x00") end, "too deep to serialize")

            -- string_length overflow on buf:put:
            local b = buffer.new()
            local chunk = string.rep("x", 16384)
            b:put(chunk, chunk, chunk, chunk) -- 64 KiB exact
            expect_err(function() b:put("y") end, "string length overflow")
            assert(#b == 65536)
            return true
            "#,
        )
        .expect("runs");
    assert_eq!(out, vec![Value::Boolean(true)]);

    // Hostile buf:put loop hitting memory cap recovers cleanly!
    let mut mem_lua = lua_with(
        Limits::DEFAULT
            .with_memory(512 << 10)
            .with_string_length(4 << 20),
    );
    let err = mem_lua.exec(
        "oom_buf",
        br#"
        local buffer = require("string.buffer")
        local bufs = {}
        local piece = string.rep("M", 16384)
        for i = 1, 200 do
            bufs[i] = buffer.new():put(piece)
        end
        "#,
    );
    assert_eq!(err, Err(Error::Limit(Limit::Memory)));
    mem_lua.begin_tick();
    assert_eq!(
        mem_lua.exec("recover", b"return 1 + 1"),
        Ok(vec![Value::Number(2.0)])
    );

    // Hostile fuel exhaustion on huge encode:
    let mut fuel_lua = lua_with(
        Limits::DEFAULT
            .with_fuel_per_call(20_000)
            .with_fuel_per_tick(20_000),
    );
    let ferr = fuel_lua.exec(
        "fuel_enc",
        br#"
        local buffer = require("string.buffer")
        local t = {}
        for i = 1, 1000 do t["k" .. i] = i end
        for i = 1, 50 do buffer.encode(t) end
        "#,
    );
    assert_eq!(ferr, Err(Error::Limit(Limit::FuelPerCall)));
}

#[test]
fn deterministic_across_hash_keys_and_gc_stress() {
    let script = br#"
        local buffer = require("string.buffer")
        local mt = { kind = "det" }
        local opts = { dict = { "k3", "k1", "k2" }, metatable = { mt } }
        local b = buffer.new(opts)
        local t = setmetatable({ 10, 20, k3 = "three", k1 = 1, k2 = true, extra = 9.5 }, mt)
        t.k1 = nil
        t.k1 = 100
        b:encode(t)
        local wire = b:tostring()
        local hex = {}
        for i = 1, #wire do hex[i] = string.format("%02x", wire:byte(i)) end
        print("wire:" .. table.concat(hex))
        local dec = buffer.new(opts):set(wire):decode()
        local order = {}
        for k, v in pairs(dec) do order[#order + 1] = tostring(k) .. "=" .. tostring(v) end
        print("dec:" .. table.concat(order, ",") .. ":mt=" .. tostring(getmetatable(dec) == mt))
        local acc = buffer.new()
        for i = 1, 50 do acc:putf("%d:%s;", i, "v") end
        acc:skip(20)
        local a, rest = acc:get(15, nil)
        print("stream:" .. a .. "|" .. #rest)
    "#;

    let keys_list: [[u64; 2]; 6] = [
        [0, 0],
        [1, 2],
        [u64::MAX, u64::MAX],
        [0x0123_4567_89ab_cdef, 0xfedc_ba98_7654_3210],
        [0xdead_beef, 42],
        [7, 7],
    ];

    let run = |hash: [u64; 2], stress: GcStress| {
        let printed = Arc::new(Mutex::new(Vec::new()));
        let sink = printed.clone();
        let mut lua = Lua::new(Limits::DEFAULT, Keys { hash, random: 99 }).expect("lua");
        lua.set_gc_stress(stress);
        lua.set_print(Box::new(move |line| {
            sink.lock().unwrap().extend_from_slice(line)
        }));
        lua.exec("det", script).expect("runs");
        let fuel = Limits::DEFAULT.fuel_per_tick - lua.tick_fuel_left();
        let mem = lua.memory();
        let out = std::mem::take(&mut *printed.lock().unwrap());
        (out, fuel, mem)
    };

    let (ref_out, ref_fuel, ref_mem) = run(keys_list[0], GcStress::Off);
    for &hash in &keys_list[1..] {
        let (out, fuel, mem) = run(hash, GcStress::Off);
        assert_eq!(
            out, ref_out,
            "wire/output must not depend on hash seed {hash:?}"
        );
        assert_eq!(fuel, ref_fuel, "fuel must not depend on hash seed {hash:?}");
        assert_eq!(mem, ref_mem, "memory must not depend on hash seed {hash:?}");
    }
    for stress in [GcStress::Incremental, GcStress::Full] {
        let (out, _, _) = run(keys_list[0], stress);
        assert_eq!(out, ref_out, "output must match under {stress:?}");
    }
}
