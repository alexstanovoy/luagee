//! Measures fuel prices on finite, prepared calls. Run with:
//! cargo run --locked --release -p luagee --example fuel_price
//! Add `-- --ordinary` to measure the common inputs alone.

use std::hint::black_box;
use std::time::Instant;

use luagee::{Keys, Limits, Lua};

const BUDGET: u64 = 250_000;
const SAMPLES: usize = 5;
const CALLS: u64 = 128;

struct Case<'a> {
    name: &'static str,
    setup: &'a str,
    body: &'a str,
    extended: bool,
    memory: Option<usize>,
}

const fn call(name: &'static str, body: &'static str) -> Case<'static> {
    prepared(name, "", body)
}

const fn prepared<'a>(name: &'static str, setup: &'a str, body: &'a str) -> Case<'a> {
    Case {
        name,
        setup,
        body,
        extended: false,
        memory: None,
    }
}

const fn extended<'a>(name: &'static str, setup: &'a str, body: &'a str) -> Case<'a> {
    Case {
        extended: true,
        ..prepared(name, setup, body)
    }
}

const fn extended_capped<'a>(
    name: &'static str,
    setup: &'a str,
    body: &'a str,
    memory: usize,
) -> Case<'a> {
    Case {
        extended: true,
        memory: Some(memory),
        ..prepared(name, setup, body)
    }
}

const TEXT: &str = "local text = string.rep('Hello world! ', 256)";
const ARRAY: &str = "local items = {} for i = 1, 256 do items[i] = i end";
const SMALL_TABLE: &str = "local t = {10, 20, 30, answer = 42}";
const COROUTINE: &str = "local co = coroutine.create(function() return 42 end)";
const MODULE: &str = "package.preload.sample = function() return {answer = 42} end";
const COMPARE: &str = "local function cmp(a, b) return a < b end";
const FORMATS: &str = "local formats = string.format";
const WIDE: &str = "local formats = string.format local positive, negative = 1e300, 4.9e-324";

const BASE: &[Case<'static>] = &[
    call("assert", "return assert(42, 'message', true)"),
    call("collectgarbage.count", "return collectgarbage('count')"),
    prepared(
        "collectgarbage.step",
        SMALL_TABLE,
        "collectgarbage('step'); return t[1]",
    ),
    call("dofile", "return dofile('sample')"),
    call("error", "return error('sample error', 0)"),
    extended(
        "collectgarbage.step",
        ARRAY,
        "collectgarbage(); return items[1]",
    ),
    extended(
        "collectgarbage.ephemeron.reverse",
        "local e = setmetatable({}, {__mode = 'k'})\n\
         local keys = {}\n\
         for i = 1, 4097 do keys[i] = {} end\n\
         for i = 4096, 1, -1 do e[keys[i]] = keys[i + 1] end\n\
         local head = keys[1]\n\
         keys = nil",
        "local _ = head; local _ = e; collectgarbage(); return e[head]",
    ),
    extended(
        "collectgarbage.ephemeron.pow2_waitlist",
        "local e = setmetatable({}, {__mode = 'k'})\n\
         local live, last = {}, {}\n\
         do\n\
           local w, drop, u, x = {}, {}, {}, {}\n\
           for i = 1, 4096 do local k = {}; w[i] = k; e[k] = u end\n\
           for i = 1, 2048 do\n\
             local l, k = {}, {}; live[i] = l; drop[i] = k\n\
             e[l] = w[i]; e[k] = x\n\
           end\n\
           e[last] = { w, drop, u, x }\n\
         end",
        "local _ = live; local _ = last; local _ = e; collectgarbage(); return e[last]",
    ),
    extended_capped(
        "collectgarbage.churn.near_cap",
        "local live = {}\n\
         for i = 1, 16000 do live[i] = {} end",
        "for i = 1, 2048 do live[1] = {} end; return #live",
        2_050_000,
    ),
    call("gcinfo", "return gcinfo()"),
    call("getfenv", "return getfenv(1)"),
    prepared(
        "getmetatable",
        "local t = setmetatable({}, {__index = {42}})",
        "return getmetatable(t)",
    ),
    call("ipairs", "return ipairs({42})"),
    prepared(
        "ipairs.iterator",
        "local step, t, i = ipairs({42})",
        "return step(t, i)",
    ),
    prepared("load", "local source = 'return 42'", "return load(source)"),
    prepared(
        "load.reader",
        "local piece = 'return 42'",
        "local s = piece; return load(function() local v = s; s = nil; return v end)",
    ),
    call("loadstring", "return loadstring('return 42')"),
    call("module", "module('sample', package.seeall); return 42"),
    prepared("next", SMALL_TABLE, "return next(t, 1)"),
    extended(
        "pcall.next.invalid_key",
        SMALL_TABLE,
        "return pcall(next, t, 'missing')",
    ),
    extended(
        "getfenv.deep_stack",
        "local function deep(n)\n\
           if n == 0 then\n\
             local e\n\
             for i = 1, 20000 do e = getfenv(9000) end\n\
             return e\n\
           end\n\
           local r = deep(n - 1)\n\
           return r\n\
         end",
        "return deep(9600)",
    ),
    extended(
        "pcall.error.deep_stack",
        "local function deep(n)\n\
           if n == 0 then\n\
             local ok\n\
             for i = 1, 10000 do ok = pcall(error, 'x', 9000) end\n\
             return ok\n\
           end\n\
           local r = deep(n - 1)\n\
           return r\n\
         end",
        "return deep(9600)",
    ),
    prepared("pairs", SMALL_TABLE, "return pairs(t)"),
    call("pcall", "return pcall(type, 42)"),
    call("pcall.error", "return pcall(error, 'sample', 0)"),
    call("print", "print('hello', 42)"),
    call("rawequal", "return rawequal(42, 42)"),
    prepared("rawget", SMALL_TABLE, "return rawget(t, 'answer')"),
    prepared("rawset", SMALL_TABLE, "rawset(t, 'answer', 43)"),
    prepared("require.cached", MODULE, "return require('sample')"),
    prepared(
        "require.preload",
        MODULE,
        "package.loaded.sample = nil; return require('sample')",
    ),
    call("select", "return select(2, 10, 20, 30, 40)"),
    call("select.count", "return select('#', 10, 20, 30)"),
    call("setfenv", "local f = function() end; return setfenv(f, {})"),
    call("setmetatable", "return setmetatable({}, {})"),
    call("tonumber", "return tonumber('123.456e10')"),
    call("tonumber.base", "return tonumber('aabbccddeeff', 16)"),
    call("tostring", "return tostring(123.456)"),
    call("tostring.integer", "return tostring(42)"),
    extended("tostring", "", "return tostring(1e300)"),
    call("type", "return type(42)"),
    prepared("unpack", ARRAY, "return unpack(items)"),
    call(
        "xpcall",
        "return xpcall(function() error('sample') end, type)",
    ),
    call(
        "package.seeall",
        "local t = {}; package.seeall(t); return t",
    ),
];

const STRINGS: &[Case<'static>] = &[
    prepared("string.byte", TEXT, "return string.byte(text, 1, 256)"),
    call(
        "string.char",
        "return string.char(65, 66, 67, 68, 69, 70, 71, 72)",
    ),
    prepared(
        "string.find.plain",
        TEXT,
        "return string.find(text, 'world!', 1, true)",
    ),
    prepared(
        "string.find.pattern",
        TEXT,
        "return string.find(text, '(%a+) world')",
    ),
    prepared("string.format.f", FORMATS, "return formats('%.2f', 1.125)"),
    prepared("string.format.e", FORMATS, "return formats('%.6e', 1.125)"),
    prepared("string.format.g", FORMATS, "return formats('%g', 1.125)"),
    prepared("string.format.a", FORMATS, "return formats('%a', 1.125)"),
    prepared("string.format.d", FORMATS, "return formats('%d', 12345678)"),
    prepared(
        "string.format.x",
        FORMATS,
        "return formats('%#x', 12345678)",
    ),
    prepared("string.format.i", FORMATS, "return formats('%i', -12)"),
    prepared("string.format.u", FORMATS, "return formats('%u', 12)"),
    prepared("string.format.o", FORMATS, "return formats('%#o', 511)"),
    prepared("string.format.c", FORMATS, "return formats('%c', 65)"),
    prepared("string.format.p", FORMATS, "return formats('%p', formats)"),
    prepared("string.format.q", TEXT, "return string.format('%q', text)"),
    prepared("string.format.s", TEXT, "return string.format('%s', text)"),
    extended(
        "string.format.f",
        WIDE,
        "return formats('%99.99f', positive)",
    ),
    extended(
        "string.format.e",
        WIDE,
        "return formats('%99.99e', negative)",
    ),
    extended(
        "string.format.g",
        WIDE,
        "return formats('%99.99g', positive)",
    ),
    extended(
        "string.format.a",
        WIDE,
        "return formats('%99.99A', negative)",
    ),
    extended(
        "string.format.g.precision99",
        WIDE,
        "return formats('%.99g', positive)",
    ),
    extended(
        "string.format.e.precision99",
        WIDE,
        "return formats('%.99e', negative)",
    ),
    extended(
        "string.format.f.precision99",
        WIDE,
        "return formats('%99.99f', positive)",
    ),
    extended("string.format.d", FORMATS, "return formats('%99.99d', -1)"),
    extended("string.format.x", FORMATS, "return formats('%99.99X', 1)"),
    extended(
        "string.format.q",
        "local text = string.rep('\\0001\\n', 1024)",
        "return string.format('%q', text)",
    ),
    extended(
        "string.format.s",
        TEXT,
        "return string.format('%99.3s', text)",
    ),
    prepared("string.gmatch", TEXT, "return string.gmatch(text, '(%a+)')"),
    prepared(
        "string.gmatch.iterator",
        TEXT,
        "local step = string.gmatch(text, '(%a+)'); return step()",
    ),
    prepared(
        "string.gsub",
        TEXT,
        "return string.gsub(text, '(%a+) world', '%1')",
    ),
    prepared("string.len", TEXT, "return string.len(text)"),
    extended(
        "string.match",
        TEXT,
        "return string.match(text, '(Hello) (%a+)')",
    ),
    extended(
        "string.find.plain",
        TEXT,
        "return string.find(text, 'missing', 1, true)",
    ),
    extended(
        "string.find.pattern",
        TEXT,
        "return string.find(text, '(%a+) (%a+)!', 1)",
    ),
    prepared("string.lower", TEXT, "return string.lower(text)"),
    prepared(
        "string.match",
        TEXT,
        "return string.match(text, '(%a+) world')",
    ),
    call("string.rep", "return string.rep('abc', 1024, '.')"),
    prepared("string.reverse", TEXT, "return string.reverse(text)"),
    prepared("string.sub", TEXT, "return string.sub(text, 2, -2)"),
    prepared("string.upper", TEXT, "return string.upper(text)"),
];

const TABLES: &[Case<'static>] = &[
    prepared(
        "table.clear",
        "local clear = require('table.clear')",
        "return clear({1,2,3,4,5,6,7,8})",
    ),
    prepared("table.concat", ARRAY, "return table.concat(items, ',')"),
    prepared(
        "table.foreach",
        ARRAY,
        "return table.foreach(items, function() end)",
    ),
    prepared(
        "table.foreachi",
        ARRAY,
        "return table.foreachi(items, function() end)",
    ),
    extended(
        "table.clear",
        "local clear = require('table.clear')",
        "return clear({1, 2, 3, a = true, b = false})",
    ),
    extended(
        "table.foreach",
        ARRAY,
        "return table.foreach(items, coroutine.running)",
    ),
    prepared("table.getn", ARRAY, "return table.getn(items)"),
    prepared(
        "table.insert",
        ARRAY,
        "table.insert(items, 1, 42); return table.remove(items)",
    ),
    prepared("table.maxn", SMALL_TABLE, "return table.maxn(t)"),
    prepared("table.move", ARRAY, "return table.move(items, 1, 255, 2)"),
    prepared(
        "table.new",
        "local new = require('table.new')",
        "return new(32, 32)",
    ),
    extended(
        "table.new",
        "local new = require('table.new')",
        "return new(0, 4096)",
    ),
    prepared(
        "table.remove",
        ARRAY,
        "table.remove(items, 1); table.insert(items, 42)",
    ),
    prepared(
        "table.sort",
        COMPARE,
        "return table.sort({9,1,8,2,7,3,6,4,5}, cmp)",
    ),
    extended(
        "table.thrash.pow2",
        "local t = {}\n\
         for i = 1, 4096 do t[-i] = i end\n\
         local del, ins = 1, 4097",
        "t[-del] = nil; t[-ins] = ins; del = del + 1; ins = ins + 1; return t[-ins + 1]",
    ),
    extended(
        "table.thrash.pow2_65535",
        "local t = {}\n\
         for i = 1, 65535 do t[-i] = i end\n\
         local del, ins = 1, 65536",
        "t[-del] = nil; t[-ins] = ins; del = del + 1; ins = ins + 1; return t[-ins + 1]",
    ),
    extended(
        "table.long_string_key_lookup",
        "local s = string.rep('k', 262144)\n\
         local t = { [s] = 1 }",
        "return t[s]",
    ),
    extended_capped(
        "table.open_vararg_churn_near_cap",
        "local live = {}\n\
         for i = 1, 60000 do live[i] = {} end\n\
         local args = {}\n\
         for i = 1, 1000 do args[i] = i end\n\
         local function pack(...) return { ... } end",
        "return #pack(unpack(args))",
        7_000_000,
    ),
];

const NUMERIC: &[Case<'static>] = &[
    call("bit.arshift", "return bit.arshift(2147483648, 31)"),
    call("bit.band", "return bit.band(1, 3, 7, 15, 31, 63, 127, 255)"),
    call("bit.bnot", "return bit.bnot(42)"),
    call("bit.bor", "return bit.bor(1, 2, 4, 8, 16, 32, 64, 128)"),
    call("bit.bswap", "return bit.bswap(12345678)"),
    call("bit.bxor", "return bit.bxor(1, 2, 3, 4, 5, 6, 7, 8)"),
    call("bit.lshift", "return bit.lshift(1, 31)"),
    call("bit.rol", "return bit.rol(12345678, 29)"),
    call("bit.ror", "return bit.ror(12345678, 29)"),
    call("bit.rshift", "return bit.rshift(12345678, 7)"),
    call("bit.tobit", "return bit.tobit(2147483648)"),
    call("bit.tohex", "return bit.tohex(12345678)"),
    extended("bit.tohex", "", "return bit.tohex(12345678, -254)"),
    call("math.abs", "return math.abs(-42)"),
    call("math.acos", "return math.acos(0.9)"),
    call("math.asin", "return math.asin(0.9)"),
    call("math.atan", "return math.atan(0.9)"),
    call("math.atan2", "return math.atan2(1.2, -0.9)"),
    call("math.ceil", "return math.ceil(0.9)"),
    call("math.cos", "return math.cos(1e30)"),
    call("math.cosh", "return math.cosh(42)"),
    call("math.deg", "return math.deg(0.9)"),
    call("math.exp", "return math.exp(42)"),
    call("math.floor", "return math.floor(-0.9)"),
    call("math.fmod", "return math.fmod(1e30, 0.125)"),
    extended("math.fmod", "", "return math.fmod(1e300, 1e-300)"),
    call("math.frexp", "return math.frexp(1e-310)"),
    call("math.ldexp", "return math.ldexp(1.125, -1024)"),
    call("math.log", "return math.log(42, 2)"),
    call("math.log10", "return math.log10(42)"),
    call("math.max", "return math.max(1, 2, 3, 4, 5, 6, 7, 8)"),
    call("math.min", "return math.min(8, 7, 6, 5, 4, 3, 2, 1)"),
    call("math.modf", "return math.modf(-42.125)"),
    call("math.pow", "return math.pow(1.01, 123.45)"),
    call("math.rad", "return math.rad(45)"),
    call("math.random", "return math.random(-1000, 1000)"),
    call("math.randomseed", "return math.randomseed(42)"),
    call("math.sin", "return math.sin(1e30)"),
    call("math.sinh", "return math.sinh(42)"),
    call("math.sqrt", "return math.sqrt(42)"),
    call("math.tan", "return math.tan(1e30)"),
    call("math.tanh", "return math.tanh(0.9)"),
];

const RUNTIME: &[Case<'static>] = &[
    call("coroutine.create", "return coroutine.create(type)"),
    call("coroutine.isyieldable", "return coroutine.isyieldable()"),
    call(
        "coroutine.resume",
        "return coroutine.resume(coroutine.create(function(x) return type(x) end), 42)",
    ),
    call("coroutine.running", "return coroutine.running()"),
    prepared("coroutine.status", COROUTINE, "return coroutine.status(co)"),
    call("coroutine.wrap", "return coroutine.wrap(type)"),
    call(
        "coroutine.wrap.iterator",
        "return coroutine.wrap(function(x) return type(x) end)(42)",
    ),
    call(
        "coroutine.yield",
        "return coroutine.resume(coroutine.create(function() coroutine.yield(42) end))",
    ),
    call("debug.getinfo", "return debug.getinfo(1)"),
    extended(
        "debug.getinfo.deep_stack",
        "local function deep(n)\n\
           if n == 0 then\n\
             local v\n\
             for i = 1, 15000 do v = debug.getinfo(20000) end\n\
             return v\n\
           end\n\
           local r = deep(n - 1)\n\
           return r\n\
         end",
        "return deep(9600)",
    ),
    extended(
        "debug.traceback.deep_stack",
        "local function deep(n)\n\
           if n == 0 then\n\
             local v\n\
             for i = 1, 12000 do v = debug.traceback('', 20000) end\n\
             return v\n\
           end\n\
           local r = deep(n - 1)\n\
           return r\n\
         end",
        "return deep(9600)",
    ),
    extended_capped(
        "debug.getinfo.churn_near_cap",
        "local live = {}\n\
         for i = 1, 60000 do live[i] = {} end",
        "local last; for i = 1, 256 do last = debug.getinfo(1) end; return last",
        7_000_000,
    ),
    extended_capped(
        "vm.captured_local_churn_near_cap",
        "local live = {}\n\
         for i = 1, 60000 do live[i] = {} end",
        "local s = 0\n\
         for i = 1, 256 do\n\
           local a, b, c, d, e, f, g, h = i, i, i, i, i, i, i, i\n\
           if false then return function() return a+b+c+d+e+f+g+h end end\n\
           s = s + a\n\
         end\n\
         return s",
        7_000_000,
    ),
    extended(
        "string.buffer.decode_1b",
        "local buffer = require('string.buffer')\n\
         local s = string.rep('\\0', 262144)\n\
         local b = buffer.new():set(s)\n\
         local decode = buffer.decode",
        "local ok = pcall(decode, s); local c = b:decode(); return ok, c",
    ),
    extended_capped(
        "string.buffer.put_relocate_near_cap",
        "local buffer = require('string.buffer')\n\
         local b = buffer.new()\n\
         local chunk = string.rep('x', 1024)\n\
         for i = 1, 1024 do b:put(chunk) end",
        "b:skip(262144); b:put('y'); b:put(string.rep('z', 262143)); return #b",
        3_145_728,
    ),
    prepared(
        "debug.traceback",
        "local function trace(n) if n == 0 then return debug.traceback() end local s = trace(n - 1); return s end",
        "return trace(25)",
    ),
    call("vm.return", ""),
    call(
        "vm.move.loadk.loadbool.loadnil",
        "local a = 42; local b, c = true; local d = a; return d, b, c",
    ),
    call(
        "vm.newcell.getcell.setcell.getupvalue.setupvalue.closure",
        "local x = 1; local f = function() x = x + 1 end; x = x + 1; f(); return x",
    ),
    call("vm.getglobal.setglobal", "sample = 42; return sample"),
    prepared(
        "vm.newtable.setlist.gettable.settable",
        SMALL_TABLE,
        "t[1] = 2; return {t[1], t[2], t[3]}",
    ),
    call("vm.selfmethod", "local t = {m = type}; return t:m()"),
    call(
        "vm.arith.neg.not.len.concat",
        "local a, b = 5, 2; return -(a+b-a*b/a+a%b+a^b), not a, #'foo', a..b",
    ),
    call(
        "vm.compare.test.jump",
        "local a, b = 11, 9; if a and b < a and a ~= b and b <= a then return true end",
    ),
    call(
        "vm.call.tailcall.return",
        "local f = type; local x = f(1); return f(x)",
    ),
    call(
        "vm.forprep.forloop",
        "local s = 0; for i = 1, 256 do s = s + i end; return s",
    ),
    call(
        "vm.foreachloop",
        "local s = 0; for _, v in pairs({1,2,3}) do s = s + v end; return s",
    ),
    call(
        "vm.vararg",
        "return (function(...) return ... end)(1,2,3,4,5,6,7,8)",
    ),
    prepared(
        "vm.index",
        "local t = {answer = 42}; for i = 1, 8 do t = setmetatable({}, {__index = t}) end",
        "return t.answer",
    ),
    prepared(
        "vm.newindex",
        "local sink = {}; local t = setmetatable({}, {__newindex = sink})",
        "t.answer = 42",
    ),
    prepared(
        "vm.call.metamethod",
        "local f = function() return 42 end; for i = 1, 8 do f = setmetatable({}, {__call = f}) end",
        "return f()",
    ),
    prepared(
        "compiler.lexer",
        "local src = string.rep('-- a comment about this chunk\\n', 128)..'return 1'",
        "return load(src)",
    ),
    prepared(
        "compiler.statements",
        "local src = string.rep('do local t = {a = 42, b = 7}; if t.a > t.b then a = t.a end end\\n', 64)",
        "return load(src)",
    ),
    prepared(
        "compiler.constants",
        "local parts = {}; for i = 1, 128 do parts[i] = 'a'..i..' = \\'key'..i..'\\'' end; local src = table.concat(parts, '\\n')",
        "return load(src)",
    ),
    prepared(
        "compiler.upvalues",
        "local src = 'local x,y,z=1,2,3; return function() return function() x,y,z=z,x,y; return x,y,z end end'",
        "return load(src)",
    ),
    prepared(
        "compiler.labels",
        "local src = 'do goto done end; ::done:: return true'",
        "return load(src)",
    ),
    extended(
        "compiler.gotos",
        "local src = 'do do '..string.rep('goto done; ', 80)..'end end ::done:: return true'",
        "return load(src)",
    ),
    extended(
        "compiler.expressions",
        r"local src = string.rep('a = (x + y * 4) / 8 - 4\n', 64)",
        "return load(src)",
    ),
    extended(
        "vm.index",
        "local t = {answer = 42}; for i = 1, 64 do t = setmetatable({}, {__index = t}) end",
        "return t.answer",
    ),
    extended(
        "vm.call.metamethod",
        "local f = function() return 42 end; for i = 1, 64 do f = setmetatable({}, {__call = f}) end",
        "return f()",
    ),
];

struct SampleLoader;

impl luagee::Loader for SampleLoader {
    fn load(&mut self, _: &luagee::ModuleName) -> Option<Vec<u8>> {
        Some(b"return 42".to_vec())
    }
}

fn execute(case: &Case<'_>) -> (u128, u64) {
    let mut setup_limits = Limits::DEFAULT
        .with_fuel_per_call(BUDGET * 16)
        .with_fuel_per_tick(BUDGET * 16);
    if let Some(memory) = case.memory {
        setup_limits = setup_limits.with_memory(memory);
    }
    let mut lua = Lua::new(
        setup_limits,
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("an interpreter");
    lua.set_loader(SampleLoader);
    lua.set_print(Box::new(|_| {}));
    let source = format!("{}\nreturn function(...) {}\nend", case.setup, case.body);
    let function = lua
        .exec("sample", source.as_bytes())
        .unwrap_or_else(|err| panic!("{} setup: {err}", case.name))[0];
    lua.pin(function).expect("root the prepared callback");
    let mut call_limits = Limits::DEFAULT
        .with_fuel_per_call(BUDGET)
        .with_fuel_per_tick(BUDGET * CALLS);
    if let Some(memory) = case.memory {
        call_limits = call_limits.with_memory(memory);
    }
    lua.set_limits(call_limits).expect("call limits");
    let compile = case.name.starts_with("compiler.") || case.name.starts_with("load");
    if compile {
        let values = lua.call(function, &[]).expect("compile fixture runs");
        assert!(
            matches!(values.first(), Some(luagee::Value::Function(_))),
            "{} failed to compile: {:?}",
            case.name,
            values.get(1).and_then(|&value| lua.bytes(value))
        );
    }
    lua.begin_tick();
    let start = Instant::now();
    for _ in 0..CALLS {
        match black_box(lua.call(function, &[])) {
            Ok(values) => drop(values),
            Err(luagee::Error::Runtime { .. }) if case.name == "error" => {}
            Err(error) => panic!("{}: {error}", case.name),
        }
    }
    (
        start.elapsed().as_nanos(),
        BUDGET * CALLS - lua.tick_fuel_left(),
    )
}

fn measure(case: &Case<'_>) -> (u128, u64) {
    let (_, fuel) = execute(case);
    let mut elapsed = [0; SAMPLES];
    for sample in &mut elapsed {
        let (ns, spent) = execute(case);
        assert_eq!(spent, fuel, "deterministic fuel for {}", case.name);
        *sample = ns;
    }
    elapsed.sort_unstable();
    (elapsed[SAMPLES / 2], fuel)
}

type Rows = std::collections::BTreeMap<&'static str, (u128, u64)>;

fn record(rows: &mut Rows, case: &Case<'_>) {
    let (ns, fuel) = measure(case);
    let ratio = 1000 * ns / u128::from(fuel);
    let row = rows.entry(case.name).or_default();
    if ratio > row.0 {
        *row = (ratio, fuel);
    }
}

fn decimal_grid(rows: &mut Rows) {
    for (conversion, label) in [
        ('f', "string.format.f"),
        ('e', "string.format.e"),
        ('g', "string.format.g"),
    ] {
        for exponent in [
            -1074, -1022, -512, -64, -16, -12, 0, 8, 16, 64, 128, 256, 320, 512, 1023,
        ] {
            for precision in [0, 2, 6, 17, 32, 64, 99] {
                for width in [0, 99] {
                    let body = format!(
                        "return formats('%{width}.{precision}{conversion}', 0x1.123456789abcdp{exponent})"
                    );
                    record(rows, &extended(label, FORMATS, &body));
                }
            }
        }
    }
}

fn main() {
    let ordinary = std::env::args().skip(1).any(|arg| arg == "--ordinary");
    let mut rows = Rows::new();
    for case in [BASE, STRINGS, TABLES, NUMERIC, RUNTIME]
        .into_iter()
        .flatten()
    {
        if !ordinary || !case.extended {
            record(&mut rows, case);
        }
    }
    if !ordinary {
        decimal_grid(&mut rows);
    }
    let mut ranked: Vec<_> = rows.into_iter().collect();
    ranked.sort_by_key(|&(name, (ratio, _))| (std::cmp::Reverse(ratio), name));
    println!("| Case | ns/fuel | ms/250k fuel | Mean fuel/call |");
    println!("|---|---:|---:|---:|");
    for (name, (ratio, fuel)) in ranked {
        let micros = ratio / 4;
        println!(
            "| `{name}` | {}.{:03} | {}.{:03} | {}.{:02} |",
            ratio / 1000,
            ratio % 1000,
            micros / 1000,
            micros % 1000,
            fuel / CALLS,
            fuel % CALLS * 100 / CALLS
        );
    }
}
