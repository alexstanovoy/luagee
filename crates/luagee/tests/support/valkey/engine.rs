//! `luagee`-backed Valkey scripting engine with readonly global protection, `redis`/`server` API,
//! shebang flags, `EVAL`/`EVALSHA`/`FUNCTION`/`FCALL`, and deterministic `MathMode::Deterministic`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use luagee::{Error, Keys, Limits, Lua, LuaError, MathMode, TableId, Value, Vm};

use super::kv::{KvState, LoadedFunction};
use super::resp::{RespValue, lua_to_resp, resp_to_lua, sanitize_single_line};
use super::sha1::sha1_hex;
use super::{json, msgpack, struct_lib};

/// Limits for the Valkey scripting engine (high enough for 100k-item cmsgpack smoke tests and 10k EVAL loops,
/// while still enforcing hard bounds against runaway scripts).
pub const VALKEY_LIMITS: Limits = Limits::DEFAULT
    .with_fuel_per_call(1 << 30)
    .with_fuel_per_tick(1 << 32)
    .with_memory(128 << 20)
    .with_module_count(1 << 16)
    .with_scripts_size(64 << 20)
    .with_math_mode(MathMode::Deterministic);

/// Deterministic keys for the Valkey scripting VM.
pub const VALKEY_KEYS: Keys = Keys {
    hash: [0x5641_4c4b_4559_0001, 0x5641_4c4b_4559_0002],
    random: 0x5641_4c4b_4559_524e,
};

const SANDBOX_SETUP: &str = r#"
local cjson_raw, cmsgpack_raw, struct_raw, redis_raw, insecure = ...

local orig_pairs = pairs
local orig_next = next
local orig_rawget = rawget
local orig_rawset = rawset
local orig_setmetatable = setmetatable
local orig_getmetatable = getmetatable
local orig_loadstring = loadstring
local orig_setfenv = setfenv
local orig_getfenv = getfenv
local orig_type = type
local orig_tostring = tostring
local orig_error = error

local real_map = {}
local real_meta = {}

local function readonly_err()
    orig_error("Attempt to modify a readonly table", 2)
end

local function make_readonly(target, wrap_meta)
    local proxy = {}
    real_map[proxy] = target
    local mt = {
        __index = target,
        __newindex = readonly_err,
    }
    orig_setmetatable(proxy, mt)
    if wrap_meta ~= false then
        real_meta[proxy] = make_readonly(mt, false)
    end
    return proxy
end

local string_mt_proxy = make_readonly(orig_getmetatable(""), false)

local real_G = {}
local proxy_G = {}

local function safe_pairs(t)
    return orig_pairs(real_map[t] or t)
end

local function safe_next(t, k)
    return orig_next(real_map[t] or t, k)
end

local function safe_rawget(t, k)
    return orig_rawget(real_map[t] or t, k)
end

local function safe_rawset(t, k, v)
    if real_map[t] then
        orig_error("Attempt to modify a readonly table", 2)
    end
    return orig_rawset(t, k, v)
end

local function safe_setmetatable(t, mt)
    if real_map[t] then
        orig_error("Attempt to modify a readonly table", 2)
    end
    return orig_setmetatable(t, mt)
end

local function safe_getmetatable(v)
    if orig_type(v) == "string" then
        return string_mt_proxy
    end
    local rm = real_meta[v]
    if rm then
        return rm
    end
    return orig_getmetatable(v)
end

local function safe_loadstring(code, name)
    local fn, err = orig_loadstring(code, name)
    if fn then
        orig_setfenv(fn, proxy_G)
    end
    return fn, err
end

local copy_fns = {
    "assert", "collectgarbage", "error", "ipairs", "pcall", "rawequal",
    "select", "tonumber", "tostring", "type", "unpack", "xpcall", "_VERSION"
}
for _, name in ipairs(copy_fns) do
    real_G[name] = orig_rawget(_G, name)
end

real_G.pairs = safe_pairs
real_G.next = safe_next
real_G.rawget = safe_rawget
real_G.rawset = safe_rawset
real_G.setmetatable = safe_setmetatable
real_G.getmetatable = safe_getmetatable
real_G.loadstring = safe_loadstring

if insecure then
    real_G.getfenv = orig_getfenv
    real_G.setfenv = orig_setfenv
end

real_G.coroutine = make_readonly(orig_rawget(_G, "coroutine"))
real_G.math = make_readonly(orig_rawget(_G, "math"))
real_G.string = make_readonly(orig_rawget(_G, "string"))
real_G.table = make_readonly(orig_rawget(_G, "table"))
real_G.bit = make_readonly(orig_rawget(_G, "bit"))
real_G.os = make_readonly({ clock = function() return 0 end })
real_G.cjson = make_readonly(cjson_raw)
real_G.cmsgpack = make_readonly(cmsgpack_raw)
real_G.struct = make_readonly(struct_raw)

local redis_proxy = make_readonly(redis_raw)
real_G.redis = redis_proxy
real_G.server = redis_proxy
real_G._G = proxy_G

real_map[proxy_G] = real_G
local g_mt = {
    __index = function(_, k)
        local v = orig_rawget(real_G, k)
        if v == nil then
            orig_error("Script attempted to access nonexistent global variable '" .. orig_tostring(k) .. "'", 2)
        end
        return v
    end,
    __newindex = readonly_err,
}
orig_setmetatable(proxy_G, g_mt)
real_meta[proxy_G] = make_readonly(g_mt, false)

return real_G, proxy_G
"#;

#[derive(Clone, Debug, Default)]
struct ShebangFlags {
    has_shebang: bool,
    no_writes: bool,
    allow_oom: bool,
    library_name: Option<String>,
}

struct RegisteredFn {
    name: String,
    callback: Value,
    no_writes: bool,
    allow_oom: bool,
}

/// The Valkey scripting engine wrapping a `luagee::Lua` VM and shared `KvState`.
pub struct ValkeyEngine {
    pub lua: Lua,
    pub call_fuel: u64,
    pub kv: Arc<Mutex<KvState>>,
    real_g: TableId,
    proxy_g: TableId,
    runner: Value,
    last_reply: Arc<Mutex<Option<RespValue>>>,
    current_sha: Arc<Mutex<String>>,
    pending_regs: Arc<Mutex<Option<Vec<RegisteredFn>>>>,
    compiled_eval: BTreeMap<String, Value>,
    compiled_funcs: BTreeMap<String, Value>,
    limits: Limits,
    keys: Keys,
}

impl ValkeyEngine {
    pub fn new(lua_enable_insecure_api: bool) -> Result<Self, Error> {
        Self::with_config(VALKEY_LIMITS, VALKEY_KEYS, lua_enable_insecure_api)
    }

    pub fn with_config(
        limits: Limits,
        keys: Keys,
        lua_enable_insecure_api: bool,
    ) -> Result<Self, Error> {
        let kv = Arc::new(Mutex::new(KvState::new(lua_enable_insecure_api)));
        Self::build(kv, limits, keys)
    }

    /// Rebuilds the underlying `luagee::Lua` VM (used by `SCRIPT FLUSH` and `CONFIG SET lua-enable-insecure-api`).
    pub fn reset_vm(&mut self) -> Result<(), Error> {
        let kv = Arc::clone(&self.kv);
        let mut rebuilt = Self::build(kv, self.limits, self.keys)?;
        rebuilt.call_fuel = self.call_fuel;
        *self = rebuilt;
        Ok(())
    }

    fn build(kv: Arc<Mutex<KvState>>, limits: Limits, keys: Keys) -> Result<Self, Error> {
        let mut lua = Lua::new(limits, keys)?;
        let last_reply: Arc<Mutex<Option<RespValue>>> = Arc::new(Mutex::new(None));
        let current_sha: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let pending_regs: Arc<Mutex<Option<Vec<RegisteredFn>>>> = Arc::new(Mutex::new(None));

        let (cjson_t, _null) = json::build_table(&mut lua)?;
        lua.pin(Value::Table(cjson_t))?;
        let cmsgpack_t = msgpack::build_table(&mut lua)?;
        lua.pin(Value::Table(cmsgpack_t))?;
        let struct_t = struct_lib::build_table(&mut lua)?;
        lua.pin(Value::Table(struct_t))?;
        let redis_t = build_redis_table(&mut lua, Arc::clone(&kv), Arc::clone(&pending_regs))?;
        lua.pin(Value::Table(redis_t))?;

        let insecure = kv.lock().unwrap().lua_enable_insecure_api;
        let setup_chunk = lua.load("valkey_sandbox", SANDBOX_SETUP.as_bytes())?;
        let setup_res = lua.call(
            setup_chunk,
            &[
                Value::Table(cjson_t),
                Value::Table(cmsgpack_t),
                Value::Table(struct_t),
                Value::Table(redis_t),
                Value::Boolean(insecure),
            ],
        )?;
        let Value::Table(real_g) = setup_res.first().copied().unwrap_or(Value::Nil) else {
            return Err(Error::Runtime {
                message: "valkey sandbox setup did not return real_G".to_owned(),
                traceback: Vec::new(),
            });
        };
        let Value::Table(proxy_g) = setup_res.get(1).copied().unwrap_or(Value::Nil) else {
            return Err(Error::Runtime {
                message: "valkey sandbox setup did not return proxy_G".to_owned(),
                traceback: Vec::new(),
            });
        };
        lua.pin(Value::Table(real_g))?;
        lua.pin(Value::Table(proxy_g))?;
        lua.unpin(Value::Table(cjson_t))?;
        lua.unpin(Value::Table(cmsgpack_t))?;
        lua.unpin(Value::Table(struct_t))?;
        lua.unpin(Value::Table(redis_t))?;

        let kv_run = Arc::clone(&kv);
        let reply_slot = Arc::clone(&last_reply);
        let sha_slot = Arc::clone(&current_sha);
        let runner = lua.function(
            "valkey_runner",
            Arc::new(move |vm, args| {
                let func = vm.check_any(args, 0)?;
                let mut call_args = Vec::new();
                for i in 1..args.len() {
                    call_args.push(vm.arg(args, i));
                }
                match vm.call(func, &call_args) {
                    Ok(values) => {
                        let ret = values.first().copied().unwrap_or(Value::Nil);
                        let resp_ver = kv_run.lock().unwrap().script_resp;
                        let resp = lua_to_resp(vm, ret, resp_ver)?;
                        *reply_slot.lock().unwrap() = Some(resp);
                        Ok(0)
                    }
                    Err(LuaError::Limit(limit)) => Err(LuaError::Limit(limit)),
                    Err(LuaError::Runtime(thrown)) => {
                        let sha = sha_slot.lock().unwrap().clone();
                        let reply = format_thrown_error(vm, thrown.value, &sha)?;
                        *reply_slot.lock().unwrap() = Some(reply);
                        Ok(0)
                    }
                    Err(error) => Err(error),
                }
            }),
        )?;
        lua.pin(runner)?;
        lua.collect()?;

        Ok(Self {
            lua,
            call_fuel: 0,
            kv,
            real_g,
            proxy_g,
            runner,
            last_reply,
            current_sha,
            pending_regs,
            compiled_eval: BTreeMap::new(),
            compiled_funcs: BTreeMap::new(),
            limits,
            keys,
        })
    }

    /// Executes a top-level client command against this Valkey instance.
    pub fn execute(&mut self, args: &[Vec<u8>]) -> Result<RespValue, Error> {
        if args.is_empty() {
            return Ok(RespValue::err(b"ERR empty command".to_vec()));
        }
        let cmd = String::from_utf8_lossy(&args[0]).to_ascii_lowercase();
        match cmd.as_str() {
            "eval" => self.cmd_eval(&args[1..], false),
            "eval_ro" => self.cmd_eval(&args[1..], true),
            "evalsha" => self.cmd_evalsha(&args[1..], false),
            "evalsha_ro" => self.cmd_evalsha(&args[1..], true),
            "script" => self.cmd_script(&args[1..]),
            "function" => self.cmd_function(&args[1..]),
            "fcall" => self.cmd_fcall(&args[1..], false),
            "fcall_ro" => self.cmd_fcall(&args[1..], true),
            "config" => {
                let prev_insecure = self.kv.lock().unwrap().lua_enable_insecure_api;
                let reply = self.kv.lock().unwrap().execute_command(args);
                let new_insecure = self.kv.lock().unwrap().lua_enable_insecure_api;
                if prev_insecure != new_insecure {
                    self.reset_vm()?;
                }
                Ok(reply)
            }
            _ => Ok(self.kv.lock().unwrap().execute_command(args)),
        }
    }

    fn cmd_script(&mut self, args: &[Vec<u8>]) -> Result<RespValue, Error> {
        if args.is_empty() {
            return Ok(RespValue::err(
                b"ERR wrong number of arguments for 'script' command".to_vec(),
            ));
        }
        let sub = String::from_utf8_lossy(&args[0]).to_ascii_lowercase();
        match sub.as_str() {
            "load" if args.len() == 2 => {
                let source = &args[1];
                let flags = match parse_shebang(source, false) {
                    Ok((f, _)) => f,
                    Err(e) => return Ok(e),
                };
                let body = strip_shebang(source);
                if let Err(err) = self.lua.load("user_script", body) {
                    return Ok(RespValue::err(
                        format!("ERR Error compiling script: {err}").into_bytes(),
                    ));
                }
                let _ = flags;
                let sha = self.kv.lock().unwrap().cache_load_script(source);
                Ok(RespValue::bulk(sha.into_bytes()))
            }
            "exists" => {
                let kv = self.kv.lock().unwrap();
                let res = args[1..]
                    .iter()
                    .map(|sha| RespValue::Integer(i64::from(kv.script_exists(sha))))
                    .collect();
                Ok(RespValue::Array(res))
            }
            "show" if args.len() == 2 => {
                if let Some((_, src)) = self.kv.lock().unwrap().lookup_script(&args[1], false) {
                    Ok(RespValue::bulk(src))
                } else {
                    Ok(RespValue::err(
                        b"NOSCRIPT No matching script. Please use EVAL.".to_vec(),
                    ))
                }
            }
            "flush" => {
                self.kv.lock().unwrap().flush_scripts();
                self.reset_vm()?;
                Ok(RespValue::ok())
            }
            _ => Ok(RespValue::err(
                format!("ERR Unknown SCRIPT subcommand '{sub}'").into_bytes(),
            )),
        }
    }

    fn cmd_eval(&mut self, args: &[Vec<u8>], read_only: bool) -> Result<RespValue, Error> {
        let cmd_name = if read_only { "eval_ro" } else { "eval" };
        if args.len() < 2 {
            let reply = RespValue::err(
                format!("ERR wrong number of arguments for '{cmd_name}' command").into_bytes(),
            );
            self.record_eval_stat(cmd_name, &reply, true);
            return Ok(reply);
        }
        let source = &args[0];
        let (keys, argv) = match parse_keys_argv(&args[1..]) {
            Ok(pair) => pair,
            Err(reply) => {
                self.record_eval_stat(cmd_name, &reply, true);
                return Ok(reply);
            }
        };
        let sha = self.kv.lock().unwrap().cache_eval_script(source);
        let reply = self.run_eval_source(cmd_name, &sha, source, keys, argv, read_only)?;
        Ok(reply)
    }

    fn cmd_evalsha(&mut self, args: &[Vec<u8>], read_only: bool) -> Result<RespValue, Error> {
        let cmd_name = if read_only { "evalsha_ro" } else { "evalsha" };
        if args.len() < 2 {
            let reply = RespValue::err(
                format!("ERR wrong number of arguments for '{cmd_name}' command").into_bytes(),
            );
            self.record_eval_stat(cmd_name, &reply, true);
            return Ok(reply);
        }
        let Some((sha, source)) = self.kv.lock().unwrap().lookup_script(&args[0], true) else {
            let reply = RespValue::err(b"NOSCRIPT No matching script. Please use EVAL.".to_vec());
            self.record_eval_stat(cmd_name, &reply, false);
            return Ok(reply);
        };
        let (keys, argv) = match parse_keys_argv(&args[1..]) {
            Ok(pair) => pair,
            Err(reply) => {
                self.record_eval_stat(cmd_name, &reply, true);
                return Ok(reply);
            }
        };
        self.run_eval_source(cmd_name, &sha, &source, keys, argv, read_only)
    }

    fn run_eval_source(
        &mut self,
        cmd_name: &str,
        sha: &str,
        source: &[u8],
        keys: &[Vec<u8>],
        argv: &[Vec<u8>],
        read_only: bool,
    ) -> Result<RespValue, Error> {
        let (flags, body) = match parse_shebang(source, false) {
            Ok(parsed) => parsed,
            Err(reply) => {
                self.record_eval_stat(cmd_name, &reply, false);
                return Ok(reply);
            }
        };

        // Shebang scripts with default flags (neither allow-oom nor no-writes) reject immediately under OOM.
        if flags.has_shebang
            && !flags.allow_oom
            && !flags.no_writes
            && self.kv.lock().unwrap().maxmemory > 0
        {
            let reply =
                RespValue::err(b"OOM command not allowed when used memory > 'maxmemory'.".to_vec());
            self.record_eval_stat(cmd_name, &reply, true);
            return Ok(reply);
        }

        let chunk = if let Some(&cached) = self.compiled_eval.get(sha) {
            cached
        } else {
            let loaded = match self.lua.load("user_script", body) {
                Ok(fn_val) => fn_val,
                Err(err) => {
                    let reply = RespValue::err(
                        format!("ERR Error compiling script (new function): {err}").into_bytes(),
                    );
                    self.record_eval_stat(cmd_name, &reply, false);
                    return Ok(reply);
                }
            };
            self.lua.set_env(loaded, self.proxy_g)?;
            self.lua.pin(loaded)?;
            self.compiled_eval.insert(sha.to_owned(), loaded);
            loaded
        };

        // Keep compiled chunk cache aligned with LRU evictions to avoid unbounded pinned roots.
        if self.compiled_eval.len() > 600 {
            let kv = self.kv.lock().unwrap();
            let stale: Vec<String> = self
                .compiled_eval
                .keys()
                .filter(|k| !kv.script_exists(k.as_bytes()))
                .cloned()
                .collect();
            drop(kv);
            for k in stale {
                if let Some(v) = self.compiled_eval.remove(&k) {
                    let _ = self.lua.unpin(v);
                }
            }
        }

        let keys_tbl = build_lua_array(&mut self.lua, keys)?;
        let argv_tbl = build_lua_array(&mut self.lua, argv)?;
        self.lua
            .vm()
            .raw_set_field(self.real_g, b"KEYS", Value::Table(keys_tbl))
            .map_err(map_lua_err)?;
        self.lua
            .vm()
            .raw_set_field(self.real_g, b"ARGV", Value::Table(argv_tbl))
            .map_err(map_lua_err)?;

        let reply = self.invoke_in_script_context(
            cmd_name,
            sha,
            chunk,
            &[],
            read_only || flags.no_writes,
            flags.allow_oom || flags.no_writes,
        )?;
        Ok(reply)
    }

    fn cmd_function(&mut self, args: &[Vec<u8>]) -> Result<RespValue, Error> {
        if args.is_empty() {
            return Ok(RespValue::err(
                b"ERR wrong number of arguments for 'function' command".to_vec(),
            ));
        }
        let sub = String::from_utf8_lossy(&args[0]).to_ascii_lowercase();
        match sub.as_str() {
            "load" => {
                let mut i = 1;
                let mut replace = false;
                if args
                    .get(i)
                    .is_some_and(|a| a.eq_ignore_ascii_case(b"replace"))
                {
                    replace = true;
                    i += 1;
                }
                let Some(code) = args.get(i) else {
                    return Ok(RespValue::err(
                        b"ERR wrong number of arguments for 'function|load' command".to_vec(),
                    ));
                };
                let (flags, body) = match parse_shebang(code, true) {
                    Ok(p) => p,
                    Err(e) => return Ok(e),
                };
                let lib_name = flags.library_name.unwrap_or_else(|| "lib".to_owned());
                let chunk = match self.lua.load("user_function", body) {
                    Ok(fn_val) => fn_val,
                    Err(err) => {
                        return Ok(RespValue::err(
                            format!("ERR Error compiling function: {err}").into_bytes(),
                        ));
                    }
                };
                self.lua.set_env(chunk, self.proxy_g)?;
                *self.pending_regs.lock().unwrap() = Some(Vec::new());
                self.lua.begin_tick();
                let before = self.lua.tick_fuel_left();
                let load_res = self.lua.call(chunk, &[]);
                self.call_fuel += before - self.lua.tick_fuel_left();
                let regs = self.pending_regs.lock().unwrap().take().unwrap_or_default();
                if let Err(err) = load_res {
                    for r in regs {
                        let _ = self.lua.unpin(r.callback);
                    }
                    return Ok(RespValue::err(format!("ERR {err}").into_bytes()));
                }
                if !replace {
                    let kv = self.kv.lock().unwrap();
                    if kv.functions.values().any(|f| f.library == lib_name) {
                        for r in regs {
                            let _ = self.lua.unpin(r.callback);
                        }
                        return Ok(RespValue::err(
                            format!("ERR Library '{lib_name}' already exists").into_bytes(),
                        ));
                    }
                }
                // Remove old functions of this library when replacing.
                let old_names: Vec<String> = self
                    .kv
                    .lock()
                    .unwrap()
                    .functions
                    .iter()
                    .filter(|(_, f)| f.library == lib_name)
                    .map(|(k, _)| k.clone())
                    .collect();
                for old in old_names {
                    self.kv.lock().unwrap().functions.remove(&old);
                    if let Some(cb) = self.compiled_funcs.remove(&old) {
                        let _ = self.lua.unpin(cb);
                    }
                }
                for reg in regs {
                    let key = reg.name.to_ascii_lowercase();
                    if let Some(prev) = self.compiled_funcs.insert(key.clone(), reg.callback) {
                        let _ = self.lua.unpin(prev);
                    }
                    self.kv.lock().unwrap().functions.insert(
                        key,
                        LoadedFunction {
                            library: lib_name.clone(),
                            name: reg.name,
                            no_writes: reg.no_writes,
                            allow_oom: reg.allow_oom,
                        },
                    );
                }
                Ok(RespValue::bulk(lib_name.into_bytes()))
            }
            "flush" => {
                self.kv.lock().unwrap().functions.clear();
                self.reset_vm()?;
                Ok(RespValue::ok())
            }
            "delete" if args.len() == 2 => {
                let lib = String::from_utf8_lossy(&args[1]).into_owned();
                let to_remove: Vec<String> = self
                    .kv
                    .lock()
                    .unwrap()
                    .functions
                    .iter()
                    .filter(|(_, f)| f.library.eq_ignore_ascii_case(&lib))
                    .map(|(k, _)| k.clone())
                    .collect();
                if to_remove.is_empty() {
                    return Ok(RespValue::err(b"ERR Library not found".to_vec()));
                }
                for k in to_remove {
                    self.kv.lock().unwrap().functions.remove(&k);
                    if let Some(cb) = self.compiled_funcs.remove(&k) {
                        let _ = self.lua.unpin(cb);
                    }
                }
                Ok(RespValue::ok())
            }
            _ => Ok(RespValue::err(
                format!("ERR unknown subcommand '{sub}'").into_bytes(),
            )),
        }
    }

    fn cmd_fcall(&mut self, args: &[Vec<u8>], read_only: bool) -> Result<RespValue, Error> {
        let cmd_name = if read_only { "fcall_ro" } else { "fcall" };
        if args.len() < 2 {
            let reply = RespValue::err(
                format!("ERR wrong number of arguments for '{cmd_name}' command").into_bytes(),
            );
            self.record_eval_stat(cmd_name, &reply, true);
            return Ok(reply);
        }
        let fn_key = String::from_utf8_lossy(&args[0]).to_ascii_lowercase();
        let Some(meta) = self.kv.lock().unwrap().functions.get(&fn_key).cloned() else {
            let reply = RespValue::err(b"ERR Function not found".to_vec());
            self.record_eval_stat(cmd_name, &reply, false);
            return Ok(reply);
        };
        let Some(&cb) = self.compiled_funcs.get(&fn_key) else {
            let reply = RespValue::err(b"ERR Function not found".to_vec());
            self.record_eval_stat(cmd_name, &reply, false);
            return Ok(reply);
        };
        let (keys, argv) = match parse_keys_argv(&args[1..]) {
            Ok(pair) => pair,
            Err(reply) => {
                self.record_eval_stat(cmd_name, &reply, true);
                return Ok(reply);
            }
        };
        let keys_tbl = build_lua_array(&mut self.lua, keys)?;
        let argv_tbl = build_lua_array(&mut self.lua, argv)?;
        self.invoke_in_script_context(
            cmd_name,
            &meta.name,
            cb,
            &[Value::Table(keys_tbl), Value::Table(argv_tbl)],
            read_only || meta.no_writes,
            meta.allow_oom || meta.no_writes,
        )
    }

    fn invoke_in_script_context(
        &mut self,
        cmd_name: &str,
        sha: &str,
        func: Value,
        extra_args: &[Value],
        read_only: bool,
        allow_oom: bool,
    ) -> Result<RespValue, Error> {
        {
            let mut kv = self.kv.lock().unwrap();
            kv.in_script = true;
            kv.script_db = Some(kv.client_db);
            kv.script_frozen_ms = Some(kv.now_ms);
            kv.script_readonly = read_only;
            kv.script_allow_oom = allow_oom;
            kv.script_dirty = false;
            kv.script_resp = 2;
            kv.script_counted_errors.clear();
        }
        *self.current_sha.lock().unwrap() = sha.to_owned();
        *self.last_reply.lock().unwrap() = None;

        let mut call_args = Vec::with_capacity(1 + extra_args.len());
        call_args.push(func);
        call_args.extend_from_slice(extra_args);

        self.lua.begin_tick();
        let before = self.lua.tick_fuel_left();
        let call_res = self.lua.call(self.runner, &call_args);
        self.call_fuel += before - self.lua.tick_fuel_left();

        let counted_inner = {
            let mut kv = self.kv.lock().unwrap();
            kv.in_script = false;
            kv.script_db = None;
            kv.script_frozen_ms = None;
            kv.script_readonly = false;
            kv.script_allow_oom = false;
            kv.script_dirty = false;
            std::mem::take(&mut kv.script_counted_errors)
        };

        call_res?;

        let reply = self
            .last_reply
            .lock()
            .unwrap()
            .take()
            .unwrap_or(RespValue::Null);
        {
            let mut kv = self.kv.lock().unwrap();
            let stat = kv.cmdstats.entry(cmd_name.to_owned()).or_default();
            stat.calls += 1;
            if let RespValue::Error(ref msg) = reply {
                stat.failed_calls += 1;
                if !counted_inner.iter().any(|c| c == msg) {
                    kv.record_error_reply(&reply);
                }
            }
        }
        Ok(reply)
    }

    fn record_eval_stat(&mut self, cmd_name: &str, reply: &RespValue, rejected: bool) {
        let mut kv = self.kv.lock().unwrap();
        let stat = kv.cmdstats.entry(cmd_name.to_owned()).or_default();
        if rejected {
            stat.rejected_calls += 1;
        } else {
            stat.calls += 1;
            if reply.is_error() {
                stat.failed_calls += 1;
            }
        }
        if reply.is_error() {
            kv.record_error_reply(reply);
        }
    }
}

fn build_redis_table(
    lua: &mut Lua,
    kv: Arc<Mutex<KvState>>,
    pending_regs: Arc<Mutex<Option<Vec<RegisteredFn>>>>,
) -> Result<TableId, Error> {
    let table = lua.vm().new_table().map_err(map_lua_err)?;
    lua.pin(Value::Table(table))?;

    let kv_call = Arc::clone(&kv);
    let call_fn = lua.function(
        "redis.call",
        Arc::new(move |vm, args| lua_redis_call(vm, args, &kv_call, true)),
    )?;

    let kv_pcall = Arc::clone(&kv);
    let pcall_fn = lua.function(
        "redis.pcall",
        Arc::new(move |vm, args| lua_redis_call(vm, args, &kv_pcall, false)),
    )?;

    let error_reply = lua.function(
        "redis.error_reply",
        Arc::new(|vm, args| {
            let s = vm.check_string(args, 0)?;
            let raw = vm.bytes(Value::String(s)).unwrap_or_default();
            let trimmed = raw.strip_prefix(b"-").unwrap_or(raw);
            let sanitized = sanitize_single_line(trimmed);
            let msg = if sanitized.is_empty() {
                b"ERR".to_vec()
            } else {
                sanitized
            };
            let t = vm.new_table()?;
            let v = vm.new_string(&msg)?;
            vm.raw_set_field(t, b"err", v)?;
            vm.results(&[Value::Table(t)])
        }),
    )?;

    let status_reply = lua.function(
        "redis.status_reply",
        Arc::new(|vm, args| {
            let s = vm.check_string(args, 0)?;
            let raw = vm.bytes(Value::String(s)).unwrap_or_default();
            let sanitized = sanitize_single_line(raw);
            let t = vm.new_table()?;
            let v = vm.new_string(&sanitized)?;
            vm.raw_set_field(t, b"ok", v)?;
            vm.results(&[Value::Table(t)])
        }),
    )?;

    let sha1hex_fn = lua.function(
        "redis.sha1hex",
        Arc::new(|vm, args| {
            if args.len() != 1 {
                return Err(vm.error("ERR wrong number of arguments"));
            }
            let bytes = match vm.arg(args, 0) {
                v @ Value::String(_) => vm.bytes(v).unwrap_or_default().to_vec(),
                Value::Number(n) => luagee::number::format(n).into_bytes(),
                _ => return Err(vm.error("ERR wrong argument type")),
            };
            vm.charge_fuel(4 + (bytes.len() / 16) as u64)?;
            let digest = sha1_hex(&bytes);
            let s = vm.new_string(digest.as_bytes())?;
            vm.results(&[s])
        }),
    )?;

    let kv_log = Arc::clone(&kv);
    let log_fn = lua.function(
        "redis.log",
        Arc::new(move |vm, args| {
            if args.len() < 2 {
                return Err(vm.error("ERR server.log() requires two arguments or more."));
            }
            let level = vm.check_integer(args, 0)?;
            if !(0..=3).contains(&level) {
                return Err(vm.error("ERR Invalid log level."));
            }
            let mut msg = String::from("<lua> ");
            for i in 1..args.len() {
                if i > 1 {
                    msg.push(' ');
                }
                match vm.arg(args, i) {
                    v @ Value::String(_) => {
                        let clean = sanitize_single_line(vm.bytes(v).unwrap_or_default());
                        msg.push_str(&String::from_utf8_lossy(&clean));
                    }
                    Value::Number(n) => msg.push_str(&luagee::number::format(n)),
                    _ => {}
                }
            }
            kv_log.lock().unwrap().logs.push(msg);
            Ok(0)
        }),
    )?;

    let kv_resp = Arc::clone(&kv);
    let setresp_fn = lua.function(
        "redis.setresp",
        Arc::new(move |vm, args| {
            if args.len() != 1 {
                return Err(vm.error("ERR server.setresp() requires one argument."));
            }
            let ver = vm.check_integer(args, 0)?;
            if ver != 2 && ver != 3 {
                return Err(vm.error("ERR RESP version must be 2 or 3."));
            }
            kv_resp.lock().unwrap().script_resp = ver as u8;
            Ok(0)
        }),
    )?;

    let replicate_commands = lua.function(
        "redis.replicate_commands",
        Arc::new(|vm, _| vm.results(&[Value::Boolean(true)])),
    )?;

    let kv_repl = Arc::clone(&kv);
    let set_repl = lua.function(
        "redis.set_repl",
        Arc::new(move |vm, args| {
            if args.len() != 1 {
                return Err(vm.error("ERR server.set_repl() requires one argument."));
            }
            let flags = vm.check_integer(args, 0)?;
            if !(0..=3).contains(&flags) {
                return Err(vm.error("ERR Invalid replication flags."));
            }
            kv_repl.lock().unwrap().script_repl = flags as u8;
            Ok(0)
        }),
    )?;

    let kv_acl = Arc::clone(&kv);
    let acl_check_cmd = lua.function(
        "redis.acl_check_cmd",
        Arc::new(move |vm, args| {
            let cmd_args = extract_command_args(vm, args)?;
            match kv_acl.lock().unwrap().acl_check_cmd(&cmd_args) {
                Ok(allowed) => vm.results(&[Value::Boolean(allowed)]),
                Err(msg) => Err(vm.error(msg)),
            }
        }),
    )?;

    let breakpoint_fn = lua.function("redis.breakpoint", Arc::new(|_, _| Ok(0)))?;
    let debug_fn = lua.function("redis.debug", Arc::new(|_, _| Ok(0)))?;

    let regs_slot = Arc::clone(&pending_regs);
    let register_fn = lua.function(
        "redis.register_function",
        Arc::new(move |vm, args| {
            let mut guard = regs_slot.lock().unwrap();
            let Some(ref mut regs) = *guard else {
                return Err(vm.error(
                    "ERR server.register_function can only be called during FUNCTION LOAD",
                ));
            };
            let (name, callback, no_writes, allow_oom) = if args.len() == 1 {
                let tbl = vm.check_table(args, 0)?;
                let name_v = vm.raw_get_field(tbl, b"function_name")?;
                let cb_v = vm.raw_get_field(tbl, b"callback")?;
                let name = match name_v {
                    Value::String(_) => {
                        String::from_utf8_lossy(vm.bytes(name_v).unwrap_or_default()).into_owned()
                    }
                    _ => return Err(vm.error("ERR function_name must be a string")),
                };
                if !matches!(cb_v, Value::Function(_)) {
                    return Err(vm.error("ERR callback must be a function"));
                }
                let mut no_writes = false;
                let mut allow_oom = false;
                if let Value::Table(flags_t) = vm.raw_get_field(tbl, b"flags")? {
                    let mut idx = 1usize;
                    loop {
                        let fv = vm.raw_get(flags_t, Value::Number(idx as f64))?;
                        if matches!(fv, Value::Nil) {
                            break;
                        }
                        if let Some(fb) = vm.bytes(fv) {
                            if fb == b"no-writes" {
                                no_writes = true;
                            } else if fb == b"allow-oom" {
                                allow_oom = true;
                            }
                        }
                        idx += 1;
                    }
                }
                (name, cb_v, no_writes, allow_oom)
            } else if args.len() == 2 {
                let name_id = vm.check_string(args, 0)?;
                let name =
                    String::from_utf8_lossy(vm.bytes(Value::String(name_id)).unwrap_or_default())
                        .into_owned();
                let cb = vm.check_any(args, 1)?;
                if !matches!(cb, Value::Function(_)) {
                    return Err(vm.error("ERR callback must be a function"));
                }
                (name, cb, false, false)
            } else {
                return Err(vm.error("ERR wrong number of arguments to register_function"));
            };
            vm.pin(callback)?;
            regs.push(RegisteredFn {
                name,
                callback,
                no_writes,
                allow_oom,
            });
            Ok(0)
        }),
    )?;

    let entries: &[(&[u8], Value)] = &[
        (b"call", call_fn),
        (b"pcall", pcall_fn),
        (b"error_reply", error_reply),
        (b"status_reply", status_reply),
        (b"sha1hex", sha1hex_fn),
        (b"log", log_fn),
        (b"setresp", setresp_fn),
        (b"replicate_commands", replicate_commands),
        (b"set_repl", set_repl),
        (b"acl_check_cmd", acl_check_cmd),
        (b"breakpoint", breakpoint_fn),
        (b"debug", debug_fn),
        (b"register_function", register_fn),
        (b"LOG_DEBUG", Value::Number(0.0)),
        (b"LOG_VERBOSE", Value::Number(1.0)),
        (b"LOG_NOTICE", Value::Number(2.0)),
        (b"LOG_WARNING", Value::Number(3.0)),
        (b"REPL_NONE", Value::Number(0.0)),
        (b"REPL_AOF", Value::Number(1.0)),
        (b"REPL_REPLICA", Value::Number(2.0)),
        (b"REPL_SLAVE", Value::Number(2.0)),
        (b"REPL_ALL", Value::Number(3.0)),
    ];
    for &(name, val) in entries {
        lua.vm()
            .raw_set_field(table, name, val)
            .map_err(map_lua_err)?;
    }
    lua.unpin(Value::Table(table))?;
    Ok(table)
}

fn lua_redis_call(
    vm: &mut Vm,
    args: luagee::Args,
    kv: &Arc<Mutex<KvState>>,
    raise_on_error: bool,
) -> Result<usize, LuaError> {
    if args.is_empty() {
        return Err(vm.error("ERR Please specify at least one argument for this redis lib call"));
    }
    let cmd_args = extract_command_args(vm, args)?;
    let (reply, resp_ver) = {
        let mut state = kv.lock().unwrap();
        let reply = state.execute_command(&cmd_args);
        let ver = state.script_resp;
        (reply, ver)
    };
    if raise_on_error {
        if let RespValue::Error(msg) = reply {
            let err_tbl = vm.new_table()?;
            let err_str = vm.new_string(&msg)?;
            vm.raw_set_field(err_tbl, b"err", err_str)?;
            return Err(LuaError::runtime(
                Value::Table(err_tbl),
                luagee::Traceback::default(),
                true,
            ));
        }
    }
    let lua_val = resp_to_lua(vm, &reply, resp_ver)?;
    vm.results(&[lua_val])
}

fn extract_command_args(vm: &mut Vm, args: luagee::Args) -> Result<Vec<Vec<u8>>, LuaError> {
    let n = args.len();
    vm.charge_fuel(1 + (n / 8) as u64)?;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        match vm.arg(args, i) {
            v @ Value::String(_) => out.push(vm.bytes(v).unwrap_or_default().to_vec()),
            Value::Number(num) => {
                // Exact integer formatting preserves 53-bit integers like 9007199254740991 (Valkey issue #1118).
                if let Some(int_val) = luagee::number::to_integer(num) {
                    out.push(int_val.to_string().into_bytes());
                } else {
                    out.push(format!("{num}").into_bytes());
                }
            }
            _ => {
                return Err(vm.error("ERR Command arguments must be strings or integers"));
            }
        }
    }
    Ok(out)
}

fn format_thrown_error(vm: &mut Vm, value: Value, sha: &str) -> Result<RespValue, LuaError> {
    let (raw_msg, from_error_table) = match value {
        Value::String(_) => (vm.bytes(value).unwrap_or_default().to_vec(), false),
        Value::Number(n) => (luagee::number::format(n).into_bytes(), false),
        Value::Table(t) => {
            // Raw lookup only: a thrown error table with a malicious `__index` must never run Lua.
            let err_field = vm.raw_get_field(t, b"err")?;
            match err_field {
                Value::String(_) => (vm.bytes(err_field).unwrap_or_default().to_vec(), true),
                Value::Number(n) => (luagee::number::format(n).into_bytes(), true),
                _ => (b"unknown error".to_vec(), false),
            }
        }
        _ => (b"unknown error".to_vec(), false),
    };
    let clean = sanitize_single_line(raw_msg.strip_prefix(b"-").unwrap_or(&raw_msg));
    let text = String::from_utf8_lossy(&clean);
    let prefixed = if has_error_code_prefix(&text) {
        text.into_owned()
    } else {
        format!("ERR {text}")
    };
    if from_error_table && !prefixed.contains("script: ") && !sha.is_empty() {
        // Keep inner command errors (like OOM exact matches) verbatim when they match a counted command error;
        // explicit `error({err=...})` gets `script: <sha>` appended.
        let exact_server_err = prefixed.starts_with("OOM ")
            || prefixed.starts_with("WRONGTYPE ")
            || prefixed.starts_with("ERR DB index is out of range")
            || prefixed.starts_with("ERR Write commands are not allowed");
        if exact_server_err {
            return Ok(RespValue::Error(prefixed.into_bytes()));
        }
    }
    let final_msg = if !sha.is_empty() && !prefixed.contains("script: ") {
        format!("{prefixed} script: {sha}, on @user_script:1.")
    } else {
        prefixed
    };
    Ok(RespValue::Error(final_msg.into_bytes()))
}

fn has_error_code_prefix(s: &str) -> bool {
    let first = s.split(' ').next().unwrap_or_default();
    first.len() >= 2
        && first
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

type KeysArgv<'a> = (&'a [Vec<u8>], &'a [Vec<u8>]);

fn parse_keys_argv(args: &[Vec<u8>]) -> Result<KeysArgv<'_>, RespValue> {
    let Some(numkeys) = std::str::from_utf8(&args[0])
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
    else {
        return Err(RespValue::err(
            b"ERR value is not an integer or out of range".to_vec(),
        ));
    };
    if numkeys < 0 {
        return Err(RespValue::err(
            b"ERR Number of keys can't be negative".to_vec(),
        ));
    }
    let numkeys = numkeys as usize;
    let rest = &args[1..];
    if numkeys > rest.len() {
        return Err(RespValue::err(
            b"ERR Number of keys can't be greater than number of args".to_vec(),
        ));
    }
    Ok((&rest[..numkeys], &rest[numkeys..]))
}

fn parse_shebang(source: &[u8], is_function: bool) -> Result<(ShebangFlags, &[u8]), RespValue> {
    if !source.starts_with(b"#!") {
        return Ok((ShebangFlags::default(), source));
    }
    let nl = source
        .iter()
        .position(|&b| b == b'\n')
        .unwrap_or(source.len());
    let header = String::from_utf8_lossy(&source[2..nl]);
    let mut tokens = header.split_whitespace();
    let engine = tokens.next().unwrap_or_default();
    if !engine.eq_ignore_ascii_case("lua") {
        return Err(RespValue::err(
            format!("ERR Could not find scripting engine '{engine}'").into_bytes(),
        ));
    }
    let mut flags = ShebangFlags {
        has_shebang: true,
        ..ShebangFlags::default()
    };
    for tok in tokens {
        let Some((k, v)) = tok.split_once('=') else {
            return Err(RespValue::err(
                format!("ERR Unknown lua shebang option: {tok}").into_bytes(),
            ));
        };
        match k {
            "flags" if !is_function => {
                for flag in v.split(',').filter(|s| !s.is_empty()) {
                    match flag {
                        "no-writes" => flags.no_writes = true,
                        "allow-oom" => flags.allow_oom = true,
                        "allow-stale" | "no-cluster" | "allow-cross-slot-keys" => {}
                        other => {
                            return Err(RespValue::err(
                                format!("ERR Unexpected flag in script shebang: {other}")
                                    .into_bytes(),
                            ));
                        }
                    }
                }
            }
            "name" if is_function => {
                flags.library_name = Some(v.to_owned());
            }
            other => {
                return Err(RespValue::err(
                    format!("ERR Unknown lua shebang option: {other}").into_bytes(),
                ));
            }
        }
    }
    let body = if nl < source.len() {
        &source[nl..]
    } else {
        b""
    };
    Ok((flags, body))
}

fn strip_shebang(source: &[u8]) -> &[u8] {
    if !source.starts_with(b"#!") {
        return source;
    }
    match source.iter().position(|&b| b == b'\n') {
        Some(nl) => &source[nl..],
        None => b"",
    }
}

fn build_lua_array(lua: &mut Lua, items: &[Vec<u8>]) -> Result<TableId, Error> {
    let vm = lua.vm();
    let tbl = vm.new_table().map_err(map_lua_err)?;
    for (i, item) in items.iter().enumerate() {
        let s = vm.new_string(item).map_err(map_lua_err)?;
        vm.raw_set(tbl, Value::Number((i + 1) as f64), s)
            .map_err(map_lua_err)?;
    }
    Ok(tbl)
}

fn map_lua_err(err: LuaError) -> Error {
    match err {
        LuaError::Limit(limit) => Error::Limit(limit),
        _ => Error::Runtime {
            message: "valkey host lua operation failed".to_owned(),
            traceback: Vec::new(),
        },
    }
}
