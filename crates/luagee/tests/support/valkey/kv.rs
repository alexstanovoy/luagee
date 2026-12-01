//! Pure-Rust deterministic in-memory Valkey KV store and command dispatcher.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::resp::RespValue;
use super::sha1::sha1_hex;

/// Maximum number of `EVAL` scripts retained in the LRU cache (matches Valkey's `EVAL_SCRIPTS_MAX_CACHED = 500`).
pub const EVAL_LRU_CAP: usize = 500;

/// Stored data types in the in-memory Valkey keyspace.
#[derive(Clone, Debug)]
pub enum KvValue {
    String(Vec<u8>),
    List(VecDeque<Vec<u8>>),
    Hash(Vec<(Vec<u8>, Vec<u8>)>),
    Set(BTreeSet<Vec<u8>>),
    ZSet(Vec<(Vec<u8>, f64)>),
    Stream(StreamData),
}

pub type StreamEntry = (String, Vec<(Vec<u8>, Vec<u8>)>);

#[derive(Clone, Debug, Default)]
pub struct StreamData {
    pub next_seq: u64,
    pub entries: Vec<StreamEntry>,
    pub groups: BTreeMap<Vec<u8>, usize>,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub value: KvValue,
    pub expires_at_ms: Option<i64>,
}

#[derive(Clone, Debug, Default)]
pub struct CmdStat {
    pub calls: u64,
    pub rejected_calls: u64,
    pub failed_calls: u64,
}

#[derive(Clone, Debug)]
pub struct AclUser {
    pub password: Option<Vec<u8>>,
    pub all_commands: bool,
    pub allowed_commands: BTreeSet<String>,
    pub allowed_categories: BTreeSet<String>,
    pub all_keys: bool,
    pub key_patterns: Vec<Vec<u8>>,
}

impl AclUser {
    pub fn admin() -> Self {
        Self {
            password: None,
            all_commands: true,
            allowed_commands: BTreeSet::new(),
            allowed_categories: BTreeSet::new(),
            all_keys: true,
            key_patterns: Vec::new(),
        }
    }

    pub fn empty() -> Self {
        Self {
            password: None,
            all_commands: false,
            allowed_commands: BTreeSet::new(),
            allowed_categories: BTreeSet::new(),
            all_keys: false,
            key_patterns: Vec::new(),
        }
    }

    pub fn allows_cmd(&self, cmd: &str) -> bool {
        if self.all_commands || self.allowed_commands.contains(cmd) {
            return true;
        }
        if self.allowed_categories.contains("scripting")
            && matches!(
                cmd,
                "eval"
                    | "eval_ro"
                    | "evalsha"
                    | "evalsha_ro"
                    | "fcall"
                    | "fcall_ro"
                    | "script"
                    | "function"
            )
        {
            return true;
        }
        false
    }

    pub fn allows_key(&self, key: &[u8]) -> bool {
        if self.all_keys {
            return true;
        }
        self.key_patterns
            .iter()
            .any(|pat| glob_match_bytes(pat, key))
    }
}

#[derive(Clone, Debug)]
pub struct LoadedFunction {
    pub library: String,
    pub name: String,
    pub no_writes: bool,
    pub allow_oom: bool,
}

/// Complete deterministic state of one in-memory Valkey server instance.
pub struct KvState {
    pub dbs: Vec<BTreeMap<Vec<u8>, Entry>>,
    pub client_db: usize,
    pub script_db: Option<usize>,
    pub now_ms: i64,
    pub script_frozen_ms: Option<i64>,
    pub active_expire: bool,
    pub maxmemory: u64,
    pub lua_enable_insecure_api: bool,
    pub disable_deny_scripts: bool,
    pub in_script: bool,
    pub script_readonly: bool,
    pub script_allow_oom: bool,
    pub script_dirty: bool,
    pub script_resp: u8,
    pub script_repl: u8,
    pub script_counted_errors: Vec<Vec<u8>>,
    pub eval_lru: Vec<(String, Vec<u8>)>,
    pub loaded_scripts: BTreeMap<String, Vec<u8>>,
    pub functions: BTreeMap<String, LoadedFunction>,
    pub users: BTreeMap<String, AclUser>,
    pub current_user: String,
    pub errorstats: BTreeMap<String, u64>,
    pub cmdstats: BTreeMap<String, CmdStat>,
    pub total_error_replies: u64,
    pub evicted_scripts: u64,
    pub logs: Vec<String>,
    pub client_resp: u8,
    pub readraw: bool,
    pub raw_queue: VecDeque<Vec<u8>>,
    pub prng_counter: u64,
}

impl KvState {
    pub fn new(lua_enable_insecure_api: bool) -> Self {
        let mut users = BTreeMap::new();
        users.insert("default".to_owned(), AclUser::admin());
        Self {
            dbs: (0..16).map(|_| BTreeMap::new()).collect(),
            client_db: 9,
            script_db: None,
            now_ms: 1_700_000_000_000,
            script_frozen_ms: None,
            active_expire: true,
            maxmemory: 0,
            lua_enable_insecure_api,
            disable_deny_scripts: false,
            in_script: false,
            script_readonly: false,
            script_allow_oom: false,
            script_dirty: false,
            script_resp: 2,
            script_repl: 3,
            script_counted_errors: Vec::new(),
            eval_lru: Vec::new(),
            loaded_scripts: BTreeMap::new(),
            functions: BTreeMap::new(),
            users,
            current_user: "default".to_owned(),
            errorstats: BTreeMap::new(),
            cmdstats: BTreeMap::new(),
            total_error_replies: 0,
            evicted_scripts: 0,
            logs: Vec::new(),
            client_resp: 2,
            readraw: false,
            raw_queue: VecDeque::new(),
            prng_counter: 1,
        }
    }

    pub fn effective_now_ms(&self) -> i64 {
        self.script_frozen_ms.unwrap_or(self.now_ms)
    }

    pub fn active_db_index(&self) -> usize {
        self.script_db.unwrap_or(self.client_db)
    }

    fn active_db(&self) -> &BTreeMap<Vec<u8>, Entry> {
        &self.dbs[self.active_db_index()]
    }

    fn active_db_mut(&mut self) -> &mut BTreeMap<Vec<u8>, Entry> {
        let idx = self.active_db_index();
        &mut self.dbs[idx]
    }

    fn expire_if_needed(&mut self, key: &[u8]) -> bool {
        let now = self.effective_now_ms();
        let expired = self
            .active_db()
            .get(key)
            .and_then(|e| e.expires_at_ms)
            .is_some_and(|ts| ts <= now);
        if expired {
            self.active_db_mut().remove(key);
        }
        expired
    }

    pub fn record_error_reply(&mut self, reply: &RespValue) {
        if let Some(code) = reply.error_code() {
            *self.errorstats.entry(code).or_default() += 1;
            self.total_error_replies += 1;
        }
    }

    pub fn cached_script_count(&self) -> usize {
        self.loaded_scripts.len() + self.eval_lru.len()
    }

    pub fn cache_eval_script(&mut self, source: &[u8]) -> String {
        let sha = sha1_hex(source);
        if self.loaded_scripts.contains_key(&sha) {
            return sha;
        }
        if let Some(pos) = self.eval_lru.iter().position(|(s, _)| s == &sha) {
            let entry = self.eval_lru.remove(pos);
            self.eval_lru.push(entry);
            return sha;
        }
        while self.eval_lru.len() >= EVAL_LRU_CAP {
            self.eval_lru.remove(0);
            self.evicted_scripts += 1;
        }
        self.eval_lru.push((sha.clone(), source.to_vec()));
        sha
    }

    pub fn cache_load_script(&mut self, source: &[u8]) -> String {
        let sha = sha1_hex(source);
        if let Some(pos) = self.eval_lru.iter().position(|(s, _)| s == &sha) {
            self.eval_lru.remove(pos);
        }
        self.loaded_scripts.insert(sha.clone(), source.to_vec());
        sha
    }

    pub fn lookup_script(&mut self, sha_raw: &[u8], touch_lru: bool) -> Option<(String, Vec<u8>)> {
        if sha_raw.len() != 40 || !sha_raw.iter().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let sha: String = sha_raw
            .iter()
            .map(|b| (b.to_ascii_lowercase()) as char)
            .collect();
        if let Some(src) = self.loaded_scripts.get(&sha) {
            return Some((sha, src.clone()));
        }
        let pos = self.eval_lru.iter().position(|(s, _)| s == &sha)?;
        if touch_lru {
            let entry = self.eval_lru.remove(pos);
            let src = entry.1.clone();
            self.eval_lru.push(entry);
            Some((sha, src))
        } else {
            Some((sha, self.eval_lru[pos].1.clone()))
        }
    }

    pub fn script_exists(&self, sha_raw: &[u8]) -> bool {
        if sha_raw.len() != 40 || !sha_raw.iter().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        let sha: String = sha_raw
            .iter()
            .map(|b| (b.to_ascii_lowercase()) as char)
            .collect();
        self.loaded_scripts.contains_key(&sha) || self.eval_lru.iter().any(|(s, _)| s == &sha)
    }

    pub fn flush_scripts(&mut self) {
        self.loaded_scripts.clear();
        self.eval_lru.clear();
    }

    /// Checks whether a command name is known and permitted by the current user's ACL.
    pub fn acl_check_cmd(&self, args: &[Vec<u8>]) -> Result<bool, String> {
        if args.is_empty() {
            return Err("ERR Invalid command passed to server.acl_check_cmd()".to_owned());
        }
        let cmd = String::from_utf8_lossy(&args[0]).to_ascii_lowercase();
        if !is_known_command(&cmd) {
            return Err("ERR Invalid command passed to server.acl_check_cmd()".to_owned());
        }
        let user = self
            .users
            .get(&self.current_user)
            .expect("current user exists");
        if !user.allows_cmd(&cmd) {
            return Ok(false);
        }
        if let Some(key) = command_primary_key(&cmd, args) {
            if !user.allows_key(key) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Executes a non-eval Valkey command from either the client or inside a Lua script.
    pub fn execute_command(&mut self, args: &[Vec<u8>]) -> RespValue {
        if args.is_empty() {
            return RespValue::err(b"ERR empty command".to_vec());
        }
        let cmd = String::from_utf8_lossy(&args[0]).to_ascii_lowercase();
        if !is_known_command(&cmd) {
            let reply = if self.in_script {
                RespValue::err(
                    format!("ERR Unknown command called from script: {cmd}").into_bytes(),
                )
            } else {
                RespValue::err(format!("ERR unknown command '{cmd}'").into_bytes())
            };
            self.record_inner_error(&reply);
            return reply;
        }

        if self.in_script && cmd == "cluster" && !self.disable_deny_scripts {
            let reply = RespValue::err(b"ERR This command is not allowed from script".to_vec());
            self.cmdstats.entry(cmd).or_default().rejected_calls += 1;
            self.record_inner_error(&reply);
            return reply;
        }

        let is_write = is_write_command(&cmd);
        let deny_oom = is_deny_oom_command(&cmd);

        if self.in_script && self.script_readonly && is_write {
            let reply = RespValue::err(
                b"ERR Write commands are not allowed from read-only scripts.".to_vec(),
            );
            self.cmdstats.entry(cmd).or_default().rejected_calls += 1;
            self.record_inner_error(&reply);
            return reply;
        }

        if self.maxmemory > 0
            && deny_oom
            && (!self.in_script || (!self.script_allow_oom && !self.script_dirty))
        {
            let reply =
                RespValue::err(b"OOM command not allowed when used memory > 'maxmemory'.".to_vec());
            self.cmdstats.entry(cmd).or_default().rejected_calls += 1;
            self.record_inner_error(&reply);
            return reply;
        }

        if let Err(arity_err) = check_arity(&cmd, args.len(), self.in_script) {
            self.cmdstats.entry(cmd).or_default().rejected_calls += 1;
            self.record_inner_error(&arity_err);
            return arity_err;
        }

        self.cmdstats.entry(cmd.clone()).or_default().calls += 1;
        let reply = self.dispatch_checked(&cmd, args);
        if reply.is_error() {
            self.cmdstats.entry(cmd).or_default().failed_calls += 1;
            self.record_inner_error(&reply);
        } else if self.in_script && is_write {
            self.script_dirty = true;
        }
        reply
    }

    fn record_inner_error(&mut self, reply: &RespValue) {
        self.record_error_reply(reply);
        if self.in_script {
            if let RespValue::Error(msg) = reply {
                self.script_counted_errors.push(msg.clone());
            }
        }
    }

    fn dispatch_checked(&mut self, cmd: &str, args: &[Vec<u8>]) -> RespValue {
        match cmd {
            "ping" => {
                if args.len() == 1 {
                    RespValue::pong()
                } else {
                    RespValue::bulk(args[1].clone())
                }
            }
            "echo" => RespValue::bulk(args[1].clone()),
            "select" => self.cmd_select(&args[1]),
            "flushdb" => {
                self.active_db_mut().clear();
                RespValue::ok()
            }
            "flushall" => {
                for db in &mut self.dbs {
                    db.clear();
                }
                RespValue::ok()
            }
            "set" => self.cmd_set(&args[1..]),
            "setnx" => self.cmd_setnx(&args[1], &args[2]),
            "setex" => self.cmd_setex(&args[1], &args[2], &args[3], false),
            "psetex" => self.cmd_setex(&args[1], &args[2], &args[3], true),
            "get" => self.cmd_get(&args[1]),
            "getex" => self.cmd_getex(&args[1..]),
            "mget" => self.cmd_mget(&args[1..]),
            "mset" => self.cmd_mset(&args[1..]),
            "del" => self.cmd_del(&args[1..]),
            "exists" => self.cmd_exists(&args[1..]),
            "type" => self.cmd_type(&args[1]),
            "incr" => self.cmd_incrby(&args[1], 1),
            "decr" => self.cmd_incrby(&args[1], -1),
            "incrby" => match parse_i64(&args[2]) {
                Some(delta) => self.cmd_incrby(&args[1], delta),
                None => RespValue::err(b"ERR value is not an integer or out of range".to_vec()),
            },
            "decrby" => match parse_i64(&args[2]) {
                Some(delta) => self.cmd_incrby(&args[1], -delta),
                None => RespValue::err(b"ERR value is not an integer or out of range".to_vec()),
            },
            "incrbyfloat" => self.cmd_incrbyfloat(&args[1], &args[2]),
            "expire" => self.cmd_expire(&args[1], &args[2], false, false),
            "pexpire" => self.cmd_expire(&args[1], &args[2], true, false),
            "expireat" => self.cmd_expire(&args[1], &args[2], false, true),
            "pexpireat" => self.cmd_expire(&args[1], &args[2], true, true),
            "ttl" => self.cmd_ttl(&args[1], false),
            "pttl" => self.cmd_ttl(&args[1], true),
            "expiretime" => self.cmd_expiretime(&args[1], false),
            "pexpiretime" => self.cmd_expiretime(&args[1], true),
            "randomkey" => self.cmd_randomkey(),
            "time" => self.cmd_time(),
            "dump" => self.cmd_dump(&args[1]),
            "restore" => self.cmd_restore(&args[1..]),
            "lpush" => self.cmd_push(&args[1], &args[2..], true),
            "rpush" => self.cmd_push(&args[1], &args[2..], false),
            "lpop" => self.cmd_pop(&args[1], true),
            "rpop" => self.cmd_pop(&args[1], false),
            "llen" => self.cmd_llen(&args[1]),
            "lrange" => self.cmd_lrange(&args[1], &args[2], &args[3]),
            "blpop" => self.cmd_bpop(&args[1..args.len() - 1], true),
            "brpop" => self.cmd_bpop(&args[1..args.len() - 1], false),
            "brpoplpush" => self.cmd_blmove(&args[1], &args[2], false, true),
            "blmove" => {
                let from_left = args[3].eq_ignore_ascii_case(b"left");
                let to_left = args[4].eq_ignore_ascii_case(b"left");
                self.cmd_blmove(&args[1], &args[2], from_left, to_left)
            }
            "hset" => self.cmd_hset(&args[1], &args[2..]),
            "hget" => self.cmd_hget(&args[1], &args[2]),
            "hmget" => self.cmd_hmget(&args[1], &args[2..]),
            "hgetall" => self.cmd_hgetall(&args[1]),
            "hincrby" => self.cmd_hincrby(&args[1], &args[2], &args[3]),
            "hdel" => self.cmd_hdel(&args[1], &args[2..]),
            "sadd" => self.cmd_sadd(&args[1], &args[2..]),
            "srem" => self.cmd_srem(&args[1], &args[2..]),
            "smembers" => self.cmd_smembers(&args[1]),
            "spop" => self.cmd_spop(&args[1], args.get(2)),
            "sort" => self.cmd_sort(&args[1..]),
            "zadd" => self.cmd_zadd(&args[1], &args[2..]),
            "zrange" => self.cmd_zrange(&args[1], &args[2], &args[3]),
            "zmpop" => self.cmd_zmpop(&args[1..]),
            "bzpopmin" => self.cmd_bzpop(&args[1..args.len() - 1], true),
            "bzpopmax" => self.cmd_bzpop(&args[1..args.len() - 1], false),
            "xgroup" => self.cmd_xgroup(&args[1..]),
            "xadd" => self.cmd_xadd(&args[1..]),
            "xread" => self.cmd_xread(&args[1..]),
            "xreadgroup" => self.cmd_xreadgroup(&args[1..]),
            "geoadd" => self.cmd_geoadd(&args[1]),
            "wait" => RespValue::Integer(0),
            "waitaof" => RespValue::Array(vec![RespValue::Integer(0), RespValue::Integer(0)]),
            "hello" => self.cmd_hello(&args[1..]),
            "config" => self.cmd_config(&args[1..]),
            "info" => self.cmd_info(args.get(1)),
            "acl" => self.cmd_acl(&args[1..]),
            "auth" => self.cmd_auth(&args[1..]),
            "debug" => self.cmd_debug(&args[1..]),
            _ => RespValue::err(format!("ERR unknown command '{cmd}'").into_bytes()),
        }
    }

    fn cmd_select(&mut self, db_arg: &[u8]) -> RespValue {
        let Some(db) = parse_i64(db_arg) else {
            return RespValue::err(b"ERR value is not an integer or out of range".to_vec());
        };
        if !(0..16).contains(&db) {
            return RespValue::err(b"ERR DB index is out of range".to_vec());
        }
        if let Some(ref mut sdb) = self.script_db {
            *sdb = db as usize;
        } else {
            self.client_db = db as usize;
        }
        RespValue::ok()
    }

    fn cmd_set(&mut self, args: &[Vec<u8>]) -> RespValue {
        let key = &args[0];
        let val = &args[1];
        self.expire_if_needed(key);
        let mut nx = false;
        let mut xx = false;
        let mut keep_ttl = false;
        let mut ttl_ms: Option<i64> = None;
        let mut i = 2;
        while i < args.len() {
            let opt = String::from_utf8_lossy(&args[i]).to_ascii_uppercase();
            match opt.as_str() {
                "NX" => nx = true,
                "XX" => xx = true,
                "KEEPTTL" => keep_ttl = true,
                "EX" => {
                    i += 1;
                    let Some(s) = args.get(i).and_then(|a| parse_i64(a)) else {
                        return RespValue::err(
                            b"ERR value is not an integer or out of range".to_vec(),
                        );
                    };
                    ttl_ms = Some(
                        self.effective_now_ms()
                            .saturating_add(s.saturating_mul(1000)),
                    );
                }
                "PX" => {
                    i += 1;
                    let Some(ms) = args.get(i).and_then(|a| parse_i64(a)) else {
                        return RespValue::err(
                            b"ERR value is not an integer or out of range".to_vec(),
                        );
                    };
                    ttl_ms = Some(self.effective_now_ms().saturating_add(ms));
                }
                "EXAT" => {
                    i += 1;
                    let Some(s) = args.get(i).and_then(|a| parse_i64(a)) else {
                        return RespValue::err(
                            b"ERR value is not an integer or out of range".to_vec(),
                        );
                    };
                    ttl_ms = Some(s.saturating_mul(1000));
                }
                "PXAT" => {
                    i += 1;
                    let Some(ms) = args.get(i).and_then(|a| parse_i64(a)) else {
                        return RespValue::err(
                            b"ERR value is not an integer or out of range".to_vec(),
                        );
                    };
                    ttl_ms = Some(ms);
                }
                _ => return RespValue::err(b"ERR syntax error".to_vec()),
            }
            i += 1;
        }
        let exists = self.active_db().contains_key(key);
        if (nx && exists) || (xx && !exists) {
            return RespValue::Null;
        }
        let expires_at_ms = if keep_ttl {
            self.active_db().get(key).and_then(|e| e.expires_at_ms)
        } else {
            ttl_ms
        };
        self.active_db_mut().insert(
            key.clone(),
            Entry {
                value: KvValue::String(val.clone()),
                expires_at_ms,
            },
        );
        RespValue::ok()
    }

    fn cmd_setnx(&mut self, key: &[u8], val: &[u8]) -> RespValue {
        self.expire_if_needed(key);
        if self.active_db().contains_key(key) {
            RespValue::Integer(0)
        } else {
            self.active_db_mut().insert(
                key.to_vec(),
                Entry {
                    value: KvValue::String(val.to_vec()),
                    expires_at_ms: None,
                },
            );
            RespValue::Integer(1)
        }
    }

    fn cmd_setex(&mut self, key: &[u8], ttl_arg: &[u8], val: &[u8], millis: bool) -> RespValue {
        let Some(ttl) = parse_i64(ttl_arg) else {
            return RespValue::err(b"ERR value is not an integer or out of range".to_vec());
        };
        if ttl <= 0 {
            return RespValue::err(b"ERR invalid expire time".to_vec());
        }
        let delta = if millis {
            ttl
        } else {
            ttl.saturating_mul(1000)
        };
        let exp = self.effective_now_ms().saturating_add(delta);
        self.active_db_mut().insert(
            key.to_vec(),
            Entry {
                value: KvValue::String(val.to_vec()),
                expires_at_ms: Some(exp),
            },
        );
        RespValue::ok()
    }

    fn cmd_get(&mut self, key: &[u8]) -> RespValue {
        self.expire_if_needed(key);
        match self.active_db().get(key) {
            None => RespValue::Null,
            Some(Entry {
                value: KvValue::String(b),
                ..
            }) => RespValue::bulk(b.clone()),
            Some(_) => wrongtype_err(),
        }
    }

    fn cmd_getex(&mut self, args: &[Vec<u8>]) -> RespValue {
        let key = &args[0];
        self.expire_if_needed(key);
        let now = self.effective_now_ms();
        let Some(entry) = self.active_db_mut().get_mut(key) else {
            return RespValue::Null;
        };
        let KvValue::String(ref bytes) = entry.value else {
            return wrongtype_err();
        };
        let out = bytes.clone();
        if args.len() >= 2 {
            let opt = String::from_utf8_lossy(&args[1]).to_ascii_uppercase();
            match opt.as_str() {
                "EX" if args.len() == 3 => {
                    if let Some(s) = parse_i64(&args[2]) {
                        entry.expires_at_ms = Some(now.saturating_add(s.saturating_mul(1000)));
                    }
                }
                "PX" if args.len() == 3 => {
                    if let Some(ms) = parse_i64(&args[2]) {
                        entry.expires_at_ms = Some(now.saturating_add(ms));
                    }
                }
                "PERSIST" => entry.expires_at_ms = None,
                _ => return RespValue::err(b"ERR syntax error".to_vec()),
            }
        }
        RespValue::bulk(out)
    }

    fn cmd_mget(&mut self, keys: &[Vec<u8>]) -> RespValue {
        let mut items = Vec::with_capacity(keys.len());
        for key in keys {
            self.expire_if_needed(key);
            match self.active_db().get(key) {
                Some(Entry {
                    value: KvValue::String(b),
                    ..
                }) => items.push(RespValue::bulk(b.clone())),
                _ => items.push(RespValue::Null),
            }
        }
        RespValue::Array(items)
    }

    fn cmd_mset(&mut self, args: &[Vec<u8>]) -> RespValue {
        if args.len() % 2 != 0 {
            return RespValue::err(b"ERR wrong number of arguments for 'mset' command".to_vec());
        }
        for pair in args.chunks_exact(2) {
            self.active_db_mut().insert(
                pair[0].clone(),
                Entry {
                    value: KvValue::String(pair[1].clone()),
                    expires_at_ms: None,
                },
            );
        }
        RespValue::ok()
    }

    fn cmd_del(&mut self, keys: &[Vec<u8>]) -> RespValue {
        let mut removed = 0i64;
        for key in keys {
            self.expire_if_needed(key);
            if self.active_db_mut().remove(key).is_some() {
                removed += 1;
            }
        }
        RespValue::Integer(removed)
    }

    fn cmd_exists(&mut self, keys: &[Vec<u8>]) -> RespValue {
        let mut count = 0i64;
        for key in keys {
            self.expire_if_needed(key);
            if self.active_db().contains_key(key) {
                count += 1;
            }
        }
        RespValue::Integer(count)
    }

    fn cmd_type(&mut self, key: &[u8]) -> RespValue {
        self.expire_if_needed(key);
        let name = match self.active_db().get(key) {
            None => "none",
            Some(Entry { value, .. }) => match value {
                KvValue::String(_) => "string",
                KvValue::List(_) => "list",
                KvValue::Hash(_) => "hash",
                KvValue::Set(_) => "set",
                KvValue::ZSet(_) => "zset",
                KvValue::Stream(_) => "stream",
            },
        };
        RespValue::SimpleString(name.as_bytes().to_vec())
    }

    fn cmd_incrby(&mut self, key: &[u8], delta: i64) -> RespValue {
        self.expire_if_needed(key);
        let current = match self.active_db().get(key) {
            None => 0i64,
            Some(Entry {
                value: KvValue::String(b),
                ..
            }) => match parse_i64(b) {
                Some(n) => n,
                None => {
                    return RespValue::err(b"ERR value is not an integer or out of range".to_vec());
                }
            },
            Some(_) => return wrongtype_err(),
        };
        let Some(next) = current.checked_add(delta) else {
            return RespValue::err(b"ERR increment or decrement would overflow".to_vec());
        };
        let ttl = self.active_db().get(key).and_then(|e| e.expires_at_ms);
        self.active_db_mut().insert(
            key.to_vec(),
            Entry {
                value: KvValue::String(next.to_string().into_bytes()),
                expires_at_ms: ttl,
            },
        );
        RespValue::Integer(next)
    }

    fn cmd_incrbyfloat(&mut self, key: &[u8], delta_arg: &[u8]) -> RespValue {
        self.expire_if_needed(key);
        let Some(delta) = std::str::from_utf8(delta_arg)
            .ok()
            .and_then(|s| s.parse::<f64>().ok())
        else {
            return RespValue::err(b"ERR value is not a valid float".to_vec());
        };
        let current = match self.active_db().get(key) {
            None => 0.0f64,
            Some(Entry {
                value: KvValue::String(b),
                ..
            }) => match std::str::from_utf8(b)
                .ok()
                .and_then(|s| s.parse::<f64>().ok())
            {
                Some(n) => n,
                None => return RespValue::err(b"ERR value is not a valid float".to_vec()),
            },
            Some(_) => return wrongtype_err(),
        };
        let next = luagee::number::add(current, delta);
        if !next.is_finite() {
            return RespValue::err(b"ERR increment would produce NaN or Infinity".to_vec());
        }
        let text = luagee::number::format(next);
        let ttl = self.active_db().get(key).and_then(|e| e.expires_at_ms);
        self.active_db_mut().insert(
            key.to_vec(),
            Entry {
                value: KvValue::String(text.as_bytes().to_vec()),
                expires_at_ms: ttl,
            },
        );
        RespValue::bulk(text.into_bytes())
    }

    fn cmd_expire(&mut self, key: &[u8], arg: &[u8], millis: bool, absolute: bool) -> RespValue {
        self.expire_if_needed(key);
        let Some(v) = parse_i64(arg) else {
            return RespValue::err(b"ERR value is not an integer or out of range".to_vec());
        };
        if !self.active_db().contains_key(key) {
            return RespValue::Integer(0);
        }
        let now = self.effective_now_ms();
        let target = if absolute {
            if millis { v } else { v.saturating_mul(1000) }
        } else {
            let delta = if millis { v } else { v.saturating_mul(1000) };
            now.saturating_add(delta)
        };
        if target <= now {
            self.active_db_mut().remove(key);
        } else if let Some(entry) = self.active_db_mut().get_mut(key) {
            entry.expires_at_ms = Some(target);
        }
        RespValue::Integer(1)
    }

    fn cmd_ttl(&mut self, key: &[u8], millis: bool) -> RespValue {
        self.expire_if_needed(key);
        let now = self.effective_now_ms();
        match self.active_db().get(key) {
            None => RespValue::Integer(-2),
            Some(Entry {
                expires_at_ms: None,
                ..
            }) => RespValue::Integer(-1),
            Some(Entry {
                expires_at_ms: Some(exp),
                ..
            }) => {
                let rem = exp.saturating_sub(now).max(0);
                if millis {
                    RespValue::Integer(rem)
                } else {
                    RespValue::Integer((rem + 500) / 1000)
                }
            }
        }
    }

    fn cmd_expiretime(&mut self, key: &[u8], millis: bool) -> RespValue {
        self.expire_if_needed(key);
        match self.active_db().get(key) {
            None => RespValue::Integer(-2),
            Some(Entry {
                expires_at_ms: None,
                ..
            }) => RespValue::Integer(-1),
            Some(Entry {
                expires_at_ms: Some(exp),
                ..
            }) => {
                if millis {
                    RespValue::Integer(*exp)
                } else {
                    RespValue::Integer(*exp / 1000)
                }
            }
        }
    }

    fn cmd_randomkey(&mut self) -> RespValue {
        let keys: Vec<Vec<u8>> = self.active_db().keys().cloned().collect();
        if keys.is_empty() {
            return RespValue::Null;
        }
        let idx = (self.prng_counter as usize) % keys.len();
        self.prng_counter = self.prng_counter.wrapping_add(1);
        RespValue::bulk(keys[idx].clone())
    }

    fn cmd_time(&self) -> RespValue {
        let ms = self.effective_now_ms();
        let secs = ms / 1000;
        let usecs = (ms % 1000) * 1000;
        RespValue::Array(vec![
            RespValue::bulk(secs.to_string().into_bytes()),
            RespValue::bulk(usecs.to_string().into_bytes()),
        ])
    }

    fn cmd_dump(&mut self, key: &[u8]) -> RespValue {
        self.expire_if_needed(key);
        match self.active_db().get(key) {
            None => RespValue::Null,
            Some(Entry {
                value: KvValue::String(b),
                ..
            }) => {
                let mut payload = b"DUMP0:".to_vec();
                payload.extend_from_slice(b);
                RespValue::bulk(payload)
            }
            Some(_) => RespValue::bulk(b"DUMP0:".to_vec()),
        }
    }

    fn cmd_restore(&mut self, args: &[Vec<u8>]) -> RespValue {
        let key = &args[0];
        let Some(ttl) = parse_i64(&args[1]) else {
            return RespValue::err(b"ERR Invalid TTL value, must be >= 0".to_vec());
        };
        let payload = &args[2];
        let replace = args[3..].iter().any(|a| a.eq_ignore_ascii_case(b"replace"));
        let absttl = args[3..].iter().any(|a| a.eq_ignore_ascii_case(b"absttl"));
        self.expire_if_needed(key);
        if self.active_db().contains_key(key) && !replace {
            return RespValue::err(b"BUSYKEY Target key name already exists.".to_vec());
        }
        let Some(data) = payload.strip_prefix(b"DUMP0:") else {
            return RespValue::err(b"ERR DUMP payload version or checksum are wrong".to_vec());
        };
        let expires_at_ms = if ttl == 0 {
            None
        } else if absttl {
            Some(ttl)
        } else {
            Some(self.effective_now_ms().saturating_add(ttl))
        };
        self.active_db_mut().insert(
            key.clone(),
            Entry {
                value: KvValue::String(data.to_vec()),
                expires_at_ms,
            },
        );
        RespValue::ok()
    }

    fn cmd_push(&mut self, key: &[u8], values: &[Vec<u8>], left: bool) -> RespValue {
        self.expire_if_needed(key);
        let entry = self
            .active_db_mut()
            .entry(key.to_vec())
            .or_insert_with(|| Entry {
                value: KvValue::List(VecDeque::new()),
                expires_at_ms: None,
            });
        let KvValue::List(ref mut list) = entry.value else {
            return wrongtype_err();
        };
        for val in values {
            if left {
                list.push_front(val.clone());
            } else {
                list.push_back(val.clone());
            }
        }
        RespValue::Integer(list.len() as i64)
    }

    fn cmd_pop(&mut self, key: &[u8], left: bool) -> RespValue {
        self.expire_if_needed(key);
        let Some(entry) = self.active_db_mut().get_mut(key) else {
            return RespValue::Null;
        };
        let KvValue::List(ref mut list) = entry.value else {
            return wrongtype_err();
        };
        let popped = if left {
            list.pop_front()
        } else {
            list.pop_back()
        };
        if list.is_empty() {
            self.active_db_mut().remove(key);
        }
        match popped {
            Some(v) => RespValue::bulk(v),
            None => RespValue::Null,
        }
    }

    fn cmd_llen(&mut self, key: &[u8]) -> RespValue {
        self.expire_if_needed(key);
        match self.active_db().get(key) {
            None => RespValue::Integer(0),
            Some(Entry {
                value: KvValue::List(l),
                ..
            }) => RespValue::Integer(l.len() as i64),
            Some(_) => wrongtype_err(),
        }
    }

    fn cmd_lrange(&mut self, key: &[u8], start_arg: &[u8], stop_arg: &[u8]) -> RespValue {
        self.expire_if_needed(key);
        let (Some(start), Some(stop)) = (parse_i64(start_arg), parse_i64(stop_arg)) else {
            return RespValue::err(b"ERR value is not an integer or out of range".to_vec());
        };
        let Some(entry) = self.active_db().get(key) else {
            return RespValue::Array(Vec::new());
        };
        let KvValue::List(ref list) = entry.value else {
            return wrongtype_err();
        };
        let len = list.len() as i64;
        let s = if start < 0 {
            (len + start).max(0)
        } else {
            start
        };
        let e = if stop < 0 {
            len + stop
        } else {
            stop.min(len - 1)
        };
        if s > e || s >= len {
            return RespValue::Array(Vec::new());
        }
        let items = (s as usize..=e as usize)
            .map(|i| RespValue::bulk(list[i].clone()))
            .collect();
        RespValue::Array(items)
    }

    fn cmd_bpop(&mut self, keys: &[Vec<u8>], left: bool) -> RespValue {
        for key in keys {
            self.expire_if_needed(key);
            if let Some(entry) = self.active_db_mut().get_mut(key) {
                let KvValue::List(ref mut list) = entry.value else {
                    return wrongtype_err();
                };
                if let Some(v) = if left {
                    list.pop_front()
                } else {
                    list.pop_back()
                } {
                    if list.is_empty() {
                        self.active_db_mut().remove(key);
                    }
                    return RespValue::Array(vec![
                        RespValue::bulk(key.clone()),
                        RespValue::bulk(v),
                    ]);
                }
            }
        }
        RespValue::Null
    }

    fn cmd_blmove(&mut self, src: &[u8], dst: &[u8], from_left: bool, to_left: bool) -> RespValue {
        self.expire_if_needed(src);
        let popped = {
            let Some(entry) = self.active_db_mut().get_mut(src) else {
                return RespValue::Null;
            };
            let KvValue::List(ref mut list) = entry.value else {
                return wrongtype_err();
            };
            let v = if from_left {
                list.pop_front()
            } else {
                list.pop_back()
            };
            let empty = list.is_empty();
            (v, empty)
        };
        let (Some(val), empty) = popped else {
            return RespValue::Null;
        };
        if empty {
            self.active_db_mut().remove(src);
        }
        let dst_entry = self
            .active_db_mut()
            .entry(dst.to_vec())
            .or_insert_with(|| Entry {
                value: KvValue::List(VecDeque::new()),
                expires_at_ms: None,
            });
        let KvValue::List(ref mut list) = dst_entry.value else {
            return wrongtype_err();
        };
        if to_left {
            list.push_front(val.clone());
        } else {
            list.push_back(val.clone());
        }
        RespValue::bulk(val)
    }

    fn cmd_hset(&mut self, key: &[u8], pairs: &[Vec<u8>]) -> RespValue {
        if pairs.is_empty() || pairs.len() % 2 != 0 {
            return RespValue::err(b"ERR wrong number of arguments for 'hset' command".to_vec());
        }
        self.expire_if_needed(key);
        let entry = self
            .active_db_mut()
            .entry(key.to_vec())
            .or_insert_with(|| Entry {
                value: KvValue::Hash(Vec::new()),
                expires_at_ms: None,
            });
        let KvValue::Hash(ref mut map) = entry.value else {
            return wrongtype_err();
        };
        let mut added = 0i64;
        for kv in pairs.chunks_exact(2) {
            if let Some(existing) = map.iter_mut().find(|(k, _)| k == &kv[0]) {
                existing.1 = kv[1].clone();
            } else {
                map.push((kv[0].clone(), kv[1].clone()));
                added += 1;
            }
        }
        RespValue::Integer(added)
    }

    fn cmd_hget(&mut self, key: &[u8], field: &[u8]) -> RespValue {
        self.expire_if_needed(key);
        match self.active_db().get(key) {
            None => RespValue::Null,
            Some(Entry {
                value: KvValue::Hash(map),
                ..
            }) => match map.iter().find(|(k, _)| k == field) {
                Some((_, v)) => RespValue::bulk(v.clone()),
                None => RespValue::Null,
            },
            Some(_) => wrongtype_err(),
        }
    }

    fn cmd_hmget(&mut self, key: &[u8], fields: &[Vec<u8>]) -> RespValue {
        self.expire_if_needed(key);
        let map = match self.active_db().get(key) {
            None => None,
            Some(Entry {
                value: KvValue::Hash(m),
                ..
            }) => Some(m),
            Some(_) => return wrongtype_err(),
        };
        let items = fields
            .iter()
            .map(|f| match map.and_then(|m| m.iter().find(|(k, _)| k == f)) {
                Some((_, v)) => RespValue::bulk(v.clone()),
                None => RespValue::Null,
            })
            .collect();
        RespValue::Array(items)
    }

    fn cmd_hgetall(&mut self, key: &[u8]) -> RespValue {
        self.expire_if_needed(key);
        let pairs = match self.active_db().get(key) {
            None => Vec::new(),
            Some(Entry {
                value: KvValue::Hash(m),
                ..
            }) => m
                .iter()
                .map(|(k, v)| (RespValue::bulk(k.clone()), RespValue::bulk(v.clone())))
                .collect(),
            Some(_) => return wrongtype_err(),
        };
        RespValue::Map(pairs)
    }

    fn cmd_hincrby(&mut self, key: &[u8], field: &[u8], delta_arg: &[u8]) -> RespValue {
        self.expire_if_needed(key);
        let Some(delta) = parse_i64(delta_arg) else {
            return RespValue::err(b"ERR value is not an integer or out of range".to_vec());
        };
        let entry = self
            .active_db_mut()
            .entry(key.to_vec())
            .or_insert_with(|| Entry {
                value: KvValue::Hash(Vec::new()),
                expires_at_ms: None,
            });
        let KvValue::Hash(ref mut map) = entry.value else {
            return wrongtype_err();
        };
        let current = match map.iter().find(|(k, _)| k == field) {
            None => 0i64,
            Some((_, v)) => match parse_i64(v) {
                Some(n) => n,
                None => return RespValue::err(b"ERR hash value is not an integer".to_vec()),
            },
        };
        let Some(next) = current.checked_add(delta) else {
            return RespValue::err(b"ERR increment or decrement would overflow".to_vec());
        };
        let encoded = next.to_string().into_bytes();
        if let Some(existing) = map.iter_mut().find(|(k, _)| k == field) {
            existing.1 = encoded;
        } else {
            map.push((field.to_vec(), encoded));
        }
        RespValue::Integer(next)
    }

    fn cmd_hdel(&mut self, key: &[u8], fields: &[Vec<u8>]) -> RespValue {
        self.expire_if_needed(key);
        let Some(entry) = self.active_db_mut().get_mut(key) else {
            return RespValue::Integer(0);
        };
        let KvValue::Hash(ref mut map) = entry.value else {
            return wrongtype_err();
        };
        let mut removed = 0i64;
        for f in fields {
            if let Some(pos) = map.iter().position(|(k, _)| k == f) {
                map.remove(pos);
                removed += 1;
            }
        }
        if map.is_empty() {
            self.active_db_mut().remove(key);
        }
        RespValue::Integer(removed)
    }

    fn cmd_sadd(&mut self, key: &[u8], members: &[Vec<u8>]) -> RespValue {
        self.expire_if_needed(key);
        let entry = self
            .active_db_mut()
            .entry(key.to_vec())
            .or_insert_with(|| Entry {
                value: KvValue::Set(BTreeSet::new()),
                expires_at_ms: None,
            });
        let KvValue::Set(ref mut set) = entry.value else {
            return wrongtype_err();
        };
        let mut added = 0i64;
        for m in members {
            if set.insert(m.clone()) {
                added += 1;
            }
        }
        RespValue::Integer(added)
    }

    fn cmd_srem(&mut self, key: &[u8], members: &[Vec<u8>]) -> RespValue {
        self.expire_if_needed(key);
        let Some(entry) = self.active_db_mut().get_mut(key) else {
            return RespValue::Integer(0);
        };
        let KvValue::Set(ref mut set) = entry.value else {
            return wrongtype_err();
        };
        let mut removed = 0i64;
        for m in members {
            if set.remove(m) {
                removed += 1;
            }
        }
        if set.is_empty() {
            self.active_db_mut().remove(key);
        }
        RespValue::Integer(removed)
    }

    fn cmd_smembers(&mut self, key: &[u8]) -> RespValue {
        self.expire_if_needed(key);
        match self.active_db().get(key) {
            None => RespValue::Set(Vec::new()),
            Some(Entry {
                value: KvValue::Set(set),
                ..
            }) => RespValue::Set(set.iter().cloned().map(RespValue::bulk).collect()),
            Some(_) => wrongtype_err(),
        }
    }

    fn cmd_spop(&mut self, key: &[u8], count_arg: Option<&Vec<u8>>) -> RespValue {
        self.expire_if_needed(key);
        let Some(entry) = self.active_db_mut().get_mut(key) else {
            return if count_arg.is_some() {
                RespValue::Array(Vec::new())
            } else {
                RespValue::Null
            };
        };
        let KvValue::Set(ref mut set) = entry.value else {
            return wrongtype_err();
        };
        if let Some(c_arg) = count_arg {
            let count = parse_i64(c_arg).unwrap_or(0).max(0) as usize;
            let mut out = Vec::new();
            for _ in 0..count {
                if let Some(m) = set.pop_first() {
                    out.push(RespValue::bulk(m));
                } else {
                    break;
                }
            }
            if set.is_empty() {
                self.active_db_mut().remove(key);
            }
            RespValue::Array(out)
        } else {
            let popped = set.pop_first();
            if set.is_empty() {
                self.active_db_mut().remove(key);
            }
            match popped {
                Some(m) => RespValue::bulk(m),
                None => RespValue::Null,
            }
        }
    }

    fn cmd_sort(&mut self, args: &[Vec<u8>]) -> RespValue {
        let key = &args[0];
        self.expire_if_needed(key);
        let mut items: Vec<Vec<u8>> = match self.active_db().get(key) {
            None => return RespValue::Array(Vec::new()),
            Some(Entry {
                value: KvValue::List(l),
                ..
            }) => l.iter().cloned().collect(),
            Some(Entry {
                value: KvValue::Set(s),
                ..
            }) => s.iter().cloned().collect(),
            Some(Entry {
                value: KvValue::ZSet(z),
                ..
            }) => z.iter().map(|(m, _)| m.clone()).collect(),
            Some(_) => return wrongtype_err(),
        };

        let mut desc = false;
        let mut alpha = false;
        let mut by_constant = false;
        let mut gets: Vec<Vec<u8>> = Vec::new();
        let mut i = 1;
        while i < args.len() {
            let opt = String::from_utf8_lossy(&args[i]).to_ascii_uppercase();
            match opt.as_str() {
                "DESC" => desc = true,
                "ASC" => desc = false,
                "ALPHA" => alpha = true,
                "BY" => {
                    i += 1;
                    if let Some(pat) = args.get(i) {
                        by_constant = !pat.contains(&b'*');
                    }
                }
                "GET" => {
                    i += 1;
                    if let Some(pat) = args.get(i) {
                        gets.push(pat.clone());
                    }
                }
                _ => {}
            }
            i += 1;
        }

        if by_constant {
            // Valkey guarantees deterministic lexicographical order for `SORT BY <constant>` inside scripts.
            if self.in_script {
                items.sort();
            }
        } else if alpha {
            items.sort();
            if desc {
                items.reverse();
            }
        } else {
            let mut parsed = Vec::with_capacity(items.len());
            for item in items {
                let Some(n) = std::str::from_utf8(&item)
                    .ok()
                    .and_then(|s| s.parse::<f64>().ok())
                else {
                    return RespValue::err(
                        b"ERR One or more scores can't be converted into double".to_vec(),
                    );
                };
                parsed.push((n, item));
            }
            parsed.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            if desc {
                parsed.reverse();
            }
            items = parsed.into_iter().map(|(_, item)| item).collect();
        }

        if gets.is_empty() {
            RespValue::Array(items.into_iter().map(RespValue::bulk).collect())
        } else {
            let mut out = Vec::with_capacity(items.len() * gets.len());
            for item in items {
                for pat in &gets {
                    if pat == b"#" {
                        out.push(RespValue::bulk(item.clone()));
                    } else if let Some(star) = pat.iter().position(|&b| b == b'*') {
                        let mut lookup = Vec::with_capacity(pat.len() + item.len());
                        lookup.extend_from_slice(&pat[..star]);
                        lookup.extend_from_slice(&item);
                        lookup.extend_from_slice(&pat[star + 1..]);
                        self.expire_if_needed(&lookup);
                        match self.active_db().get(&lookup) {
                            Some(Entry {
                                value: KvValue::String(b),
                                ..
                            }) => out.push(RespValue::bulk(b.clone())),
                            _ => out.push(RespValue::Null),
                        }
                    } else {
                        out.push(RespValue::Null);
                    }
                }
            }
            RespValue::Array(out)
        }
    }

    fn cmd_zadd(&mut self, key: &[u8], args: &[Vec<u8>]) -> RespValue {
        if args.is_empty() || args.len() % 2 != 0 {
            return RespValue::err(b"ERR syntax error".to_vec());
        }
        self.expire_if_needed(key);
        let entry = self
            .active_db_mut()
            .entry(key.to_vec())
            .or_insert_with(|| Entry {
                value: KvValue::ZSet(Vec::new()),
                expires_at_ms: None,
            });
        let KvValue::ZSet(ref mut zset) = entry.value else {
            return wrongtype_err();
        };
        let mut added = 0i64;
        for pair in args.chunks_exact(2) {
            let Some(score) = std::str::from_utf8(&pair[0])
                .ok()
                .and_then(|s| s.parse::<f64>().ok())
            else {
                return RespValue::err(b"ERR value is not a valid float".to_vec());
            };
            let member = &pair[1];
            if let Some(existing) = zset.iter_mut().find(|(m, _)| m == member) {
                existing.1 = score;
            } else {
                zset.push((member.clone(), score));
                added += 1;
            }
        }
        zset.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        RespValue::Integer(added)
    }

    fn cmd_zrange(&mut self, key: &[u8], start_arg: &[u8], stop_arg: &[u8]) -> RespValue {
        self.expire_if_needed(key);
        let (Some(start), Some(stop)) = (parse_i64(start_arg), parse_i64(stop_arg)) else {
            return RespValue::err(b"ERR value is not an integer or out of range".to_vec());
        };
        let Some(entry) = self.active_db().get(key) else {
            return RespValue::Array(Vec::new());
        };
        let KvValue::ZSet(ref zset) = entry.value else {
            return wrongtype_err();
        };
        let len = zset.len() as i64;
        let s = if start < 0 {
            (len + start).max(0)
        } else {
            start
        };
        let e = if stop < 0 {
            len + stop
        } else {
            stop.min(len - 1)
        };
        if s > e || s >= len {
            return RespValue::Array(Vec::new());
        }
        let items = (s as usize..=e as usize)
            .map(|i| RespValue::bulk(zset[i].0.clone()))
            .collect();
        RespValue::Array(items)
    }

    fn cmd_zmpop(&mut self, args: &[Vec<u8>]) -> RespValue {
        let Some(numkeys) = parse_i64(&args[0]) else {
            return RespValue::err(b"ERR numkeys should be greater than 0".to_vec());
        };
        let numkeys = numkeys.max(0) as usize;
        if args.len() < 1 + numkeys + 1 {
            return RespValue::err(b"ERR syntax error".to_vec());
        }
        let min = args[1 + numkeys].eq_ignore_ascii_case(b"min");
        for key in &args[1..1 + numkeys] {
            self.expire_if_needed(key);
            if let Some(entry) = self.active_db_mut().get_mut(key) {
                let KvValue::ZSet(ref mut zset) = entry.value else {
                    return wrongtype_err();
                };
                if !zset.is_empty() {
                    let (member, score) = if min {
                        zset.remove(0)
                    } else {
                        zset.pop().unwrap()
                    };
                    if zset.is_empty() {
                        self.active_db_mut().remove(key);
                    }
                    return RespValue::Array(vec![
                        RespValue::bulk(key.clone()),
                        RespValue::Array(vec![RespValue::Array(vec![
                            RespValue::bulk(member),
                            RespValue::bulk(luagee::number::format(score).into_bytes()),
                        ])]),
                    ]);
                }
            }
        }
        RespValue::Null
    }

    fn cmd_bzpop(&mut self, keys: &[Vec<u8>], min: bool) -> RespValue {
        for key in keys {
            self.expire_if_needed(key);
            if let Some(entry) = self.active_db_mut().get_mut(key) {
                let KvValue::ZSet(ref mut zset) = entry.value else {
                    return wrongtype_err();
                };
                if !zset.is_empty() {
                    let (member, score) = if min {
                        zset.remove(0)
                    } else {
                        zset.pop().unwrap()
                    };
                    if zset.is_empty() {
                        self.active_db_mut().remove(key);
                    }
                    return RespValue::Array(vec![
                        RespValue::bulk(key.clone()),
                        RespValue::bulk(member),
                        RespValue::bulk(luagee::number::format(score).into_bytes()),
                    ]);
                }
            }
        }
        RespValue::Null
    }

    fn cmd_xgroup(&mut self, args: &[Vec<u8>]) -> RespValue {
        if args.len() >= 4 && args[0].eq_ignore_ascii_case(b"create") {
            let key = &args[1];
            let group = &args[2];
            let id = &args[3];
            let mkstream = args[4..]
                .iter()
                .any(|a| a.eq_ignore_ascii_case(b"mkstream"));
            if !self.active_db().contains_key(key) {
                if !mkstream {
                    return RespValue::err(
                        b"ERR The XGROUP subcommand requires the key to exist".to_vec(),
                    );
                }
                self.active_db_mut().insert(
                    key.clone(),
                    Entry {
                        value: KvValue::Stream(StreamData::default()),
                        expires_at_ms: None,
                    },
                );
            }
            let Some(entry) = self.active_db_mut().get_mut(key) else {
                return RespValue::Null;
            };
            let KvValue::Stream(ref mut stream) = entry.value else {
                return wrongtype_err();
            };
            let offset = if id == b"$" { stream.entries.len() } else { 0 };
            stream.groups.insert(group.clone(), offset);
            return RespValue::ok();
        }
        RespValue::err(b"ERR unknown xgroup subcommand".to_vec())
    }

    fn cmd_xadd(&mut self, args: &[Vec<u8>]) -> RespValue {
        let key = &args[0];
        let id_arg = &args[1];
        let kv_args = &args[2..];
        if kv_args.is_empty() || kv_args.len() % 2 != 0 {
            return RespValue::err(b"ERR wrong number of arguments for 'xadd' command".to_vec());
        }
        let now = self.effective_now_ms();
        let entry = self
            .active_db_mut()
            .entry(key.to_vec())
            .or_insert_with(|| Entry {
                value: KvValue::Stream(StreamData::default()),
                expires_at_ms: None,
            });
        let KvValue::Stream(ref mut stream) = entry.value else {
            return wrongtype_err();
        };
        let id = if id_arg == b"*" {
            let seq = stream.next_seq;
            stream.next_seq += 1;
            format!("{now}-{seq}")
        } else {
            String::from_utf8_lossy(id_arg).into_owned()
        };
        let fields = kv_args
            .chunks_exact(2)
            .map(|c| (c[0].clone(), c[1].clone()))
            .collect();
        stream.entries.push((id.clone(), fields));
        RespValue::bulk(id.into_bytes())
    }

    fn cmd_xread(&mut self, args: &[Vec<u8>]) -> RespValue {
        let Some(streams_pos) = args.iter().position(|a| a.eq_ignore_ascii_case(b"streams")) else {
            return RespValue::err(b"ERR syntax error".to_vec());
        };
        let rest = &args[streams_pos + 1..];
        if rest.is_empty() || rest.len() % 2 != 0 {
            return RespValue::err(b"ERR Unbalanced XREAD list of streams".to_vec());
        }
        let half = rest.len() / 2;
        let keys = &rest[..half];
        let ids = &rest[half..];
        let mut results = Vec::new();
        for (key, id) in keys.iter().zip(ids.iter()) {
            if id == b"$" {
                continue;
            }
            if let Some(Entry {
                value: KvValue::Stream(stream),
                ..
            }) = self.active_db().get(key)
            {
                let id_str = String::from_utf8_lossy(id);
                let matched: Vec<RespValue> = stream
                    .entries
                    .iter()
                    .filter(|(eid, _)| eid.as_str() > id_str.as_ref())
                    .map(|(eid, fields)| {
                        let mut flat = Vec::with_capacity(fields.len() * 2);
                        for (k, v) in fields {
                            flat.push(RespValue::bulk(k.clone()));
                            flat.push(RespValue::bulk(v.clone()));
                        }
                        RespValue::Array(vec![
                            RespValue::bulk(eid.as_bytes().to_vec()),
                            RespValue::Array(flat),
                        ])
                    })
                    .collect();
                if !matched.is_empty() {
                    results.push(RespValue::Array(vec![
                        RespValue::bulk(key.clone()),
                        RespValue::Array(matched),
                    ]));
                }
            }
        }
        if results.is_empty() {
            RespValue::Null
        } else {
            RespValue::Array(results)
        }
    }

    fn cmd_xreadgroup(&mut self, args: &[Vec<u8>]) -> RespValue {
        if args.len() < 4 || !args[0].eq_ignore_ascii_case(b"group") {
            return RespValue::err(b"ERR syntax error".to_vec());
        }
        let group = args[1].clone();
        let Some(streams_pos) = args.iter().position(|a| a.eq_ignore_ascii_case(b"streams")) else {
            return RespValue::err(b"ERR syntax error".to_vec());
        };
        let rest = &args[streams_pos + 1..];
        if rest.is_empty() || rest.len() % 2 != 0 {
            return RespValue::err(b"ERR syntax error".to_vec());
        }
        let half = rest.len() / 2;
        let keys = &rest[..half];
        let ids = &rest[half..];
        let mut results = Vec::new();
        for (key, id) in keys.iter().zip(ids.iter()) {
            if let Some(Entry {
                value: KvValue::Stream(stream),
                ..
            }) = self.active_db_mut().get_mut(key)
            {
                let cursor = stream.groups.get(&group).copied().unwrap_or(0);
                let slice = if id == b">" {
                    &stream.entries[cursor..]
                } else {
                    &stream.entries[..]
                };
                if !slice.is_empty() {
                    let matched: Vec<RespValue> = slice
                        .iter()
                        .map(|(eid, fields)| {
                            let mut flat = Vec::with_capacity(fields.len() * 2);
                            for (k, v) in fields {
                                flat.push(RespValue::bulk(k.clone()));
                                flat.push(RespValue::bulk(v.clone()));
                            }
                            RespValue::Array(vec![
                                RespValue::bulk(eid.as_bytes().to_vec()),
                                RespValue::Array(flat),
                            ])
                        })
                        .collect();
                    if id == b">" {
                        stream.groups.insert(group.clone(), stream.entries.len());
                    }
                    results.push(RespValue::Array(vec![
                        RespValue::bulk(key.clone()),
                        RespValue::Array(matched),
                    ]));
                }
            }
        }
        if results.is_empty() {
            RespValue::Null
        } else {
            RespValue::Array(results)
        }
    }

    fn cmd_geoadd(&mut self, key: &[u8]) -> RespValue {
        self.expire_if_needed(key);
        if let Some(Entry { value, .. }) = self.active_db().get(key) {
            if !matches!(value, KvValue::ZSet(_)) {
                return wrongtype_err();
            }
        }
        RespValue::Integer(1)
    }

    fn cmd_hello(&mut self, args: &[Vec<u8>]) -> RespValue {
        if let Some(proto) = args.first() {
            match proto.as_slice() {
                b"2" => self.client_resp = 2,
                b"3" => self.client_resp = 3,
                _ => return RespValue::err(b"NOPROTO unsupported protocol version".to_vec()),
            }
        }
        RespValue::Map(vec![
            (RespValue::bulk(b"server"), RespValue::bulk(b"valkey")),
            (
                RespValue::bulk(b"proto"),
                RespValue::Integer(i64::from(self.client_resp)),
            ),
        ])
    }

    fn cmd_config(&mut self, args: &[Vec<u8>]) -> RespValue {
        let sub = String::from_utf8_lossy(&args[0]).to_ascii_lowercase();
        match sub.as_str() {
            "set" if args.len() >= 3 => {
                let param = String::from_utf8_lossy(&args[1]).to_ascii_lowercase();
                let val = String::from_utf8_lossy(&args[2]).to_ascii_lowercase();
                match param.as_str() {
                    "maxmemory" => {
                        self.maxmemory = parse_memory_bytes(&val).unwrap_or(0);
                    }
                    "lua-enable-insecure-api" => {
                        self.lua_enable_insecure_api = matches!(val.as_str(), "yes" | "1" | "true");
                    }
                    _ => {}
                }
                RespValue::ok()
            }
            "get" if args.len() >= 2 => {
                let param = String::from_utf8_lossy(&args[1]).to_ascii_lowercase();
                let val = match param.as_str() {
                    "maxmemory" => self.maxmemory.to_string(),
                    "lua-enable-insecure-api" => if self.lua_enable_insecure_api {
                        "yes"
                    } else {
                        "no"
                    }
                    .to_owned(),
                    _ => String::new(),
                };
                RespValue::Array(vec![
                    RespValue::bulk(param.into_bytes()),
                    RespValue::bulk(val.into_bytes()),
                ])
            }
            "resetstat" => {
                self.errorstats.clear();
                self.cmdstats.clear();
                self.total_error_replies = 0;
                self.evicted_scripts = 0;
                RespValue::ok()
            }
            _ => RespValue::ok(),
        }
    }

    fn cmd_info(&self, _section: Option<&Vec<u8>>) -> RespValue {
        let mut lines = Vec::new();
        lines.push(format!(
            "number_of_cached_scripts:{}",
            self.cached_script_count()
        ));
        lines.push(format!("evicted_scripts:{}", self.evicted_scripts));
        lines.push(format!("total_error_replies:{}", self.total_error_replies));
        lines.push("arch_bits:64".to_owned());
        lines.push("mem_allocator:rust-std".to_owned());
        for (code, count) in &self.errorstats {
            lines.push(format!("errorstat_{code}:count={count}"));
        }
        for (cmd, stat) in &self.cmdstats {
            lines.push(format!(
                "cmdstat_{cmd}:calls={},usec=0,usec_per_call=0.00,rejected_calls={},failed_calls={}",
                stat.calls, stat.rejected_calls, stat.failed_calls
            ));
        }
        RespValue::bulk(lines.join("\r\n").into_bytes())
    }

    fn cmd_acl(&mut self, args: &[Vec<u8>]) -> RespValue {
        if args.len() >= 2 && args[0].eq_ignore_ascii_case(b"setuser") {
            let name = String::from_utf8_lossy(&args[1]).into_owned();
            let user = self.users.entry(name).or_insert_with(AclUser::empty);
            for rule in &args[2..] {
                let s = String::from_utf8_lossy(rule);
                if let Some(pw) = s.strip_prefix('>') {
                    user.password = Some(pw.as_bytes().to_vec());
                } else if let Some(cat) = s.strip_prefix("+@") {
                    user.allowed_categories.insert(cat.to_ascii_lowercase());
                } else if let Some(cmd) = s.strip_prefix('+') {
                    user.allowed_commands.insert(cmd.to_ascii_lowercase());
                } else if let Some(pat) = s.strip_prefix('~') {
                    if pat == "*" {
                        user.all_keys = true;
                    } else {
                        user.key_patterns.push(pat.as_bytes().to_vec());
                    }
                }
            }
            return RespValue::ok();
        }
        RespValue::ok()
    }

    fn cmd_auth(&mut self, args: &[Vec<u8>]) -> RespValue {
        let (name, pass) = if args.len() >= 2 {
            (String::from_utf8_lossy(&args[0]).into_owned(), &args[1])
        } else {
            ("default".to_owned(), &args[0])
        };
        if let Some(user) = self.users.get(&name) {
            if user.password.as_ref().is_none_or(|p| p == pass) {
                self.current_user = name;
                return RespValue::ok();
            }
        }
        RespValue::err(b"WRONGPASS invalid username-password pair".to_vec())
    }

    fn cmd_debug(&mut self, args: &[Vec<u8>]) -> RespValue {
        let sub = String::from_utf8_lossy(&args[0]).to_ascii_lowercase();
        match sub.as_str() {
            "set-disable-deny-scripts" if args.len() >= 2 => {
                self.disable_deny_scripts = args[1] != b"0";
                RespValue::ok()
            }
            "set-active-expire" if args.len() >= 2 => {
                self.active_expire = args[1] != b"0";
                RespValue::ok()
            }
            "sleep" if args.len() >= 2 => {
                let secs = std::str::from_utf8(&args[1])
                    .ok()
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(0.0);
                let ms = luagee::number::truncate(luagee::number::mul(secs, 1000.0)).max(1);
                // Advances wall clock without moving `script_frozen_ms`, matching Valkey's frozen script clock.
                self.now_ms = self.now_ms.saturating_add(ms);
                RespValue::ok()
            }
            "object" if args.len() >= 2 => {
                if self.active_expire {
                    self.expire_if_needed(&args[1]);
                }
                if self.active_db().contains_key(&args[1]) {
                    RespValue::SimpleString(b"Value at:0x0 refcount:1 encoding:raw".to_vec())
                } else {
                    RespValue::err(b"ERR no such key".to_vec())
                }
            }
            "protocol" if args.len() >= 2 => {
                let kind = String::from_utf8_lossy(&args[1]).to_ascii_lowercase();
                match kind.as_str() {
                    "bignum" => {
                        RespValue::BigNumber(b"1234567999999999999999999999999999999".to_vec())
                    }
                    "map" => RespValue::Map(vec![
                        (RespValue::Integer(0), RespValue::Bool(false)),
                        (RespValue::Integer(1), RespValue::Bool(true)),
                        (RespValue::Integer(2), RespValue::Bool(false)),
                    ]),
                    "set" => RespValue::Set(vec![
                        RespValue::Integer(0),
                        RespValue::Integer(1),
                        RespValue::Integer(2),
                    ]),
                    "double" => RespValue::Double("3.141".parse().expect("valid f64")),
                    "null" => RespValue::Null,
                    "verbatim" => RespValue::Verbatim {
                        format: *b"txt",
                        data: b"This is a verbatim\nstring".to_vec(),
                    },
                    "true" => RespValue::Bool(true),
                    "false" => RespValue::Bool(false),
                    "attrib" => RespValue::Attribute {
                        attrs: vec![(
                            RespValue::bulk(b"key-popularity"),
                            RespValue::Array(vec![
                                RespValue::bulk(b"key:123"),
                                RespValue::Integer(90),
                            ]),
                        )],
                        value: Box::new(RespValue::bulk(
                            b"Some real reply following the attribute",
                        )),
                    },
                    _ => RespValue::err(b"ERR Wrong protocol type name".to_vec()),
                }
            }
            _ => RespValue::ok(),
        }
    }
}

fn wrongtype_err() -> RespValue {
    RespValue::err(b"WRONGTYPE Operation against a key holding the wrong kind of value".to_vec())
}

fn parse_i64(bytes: &[u8]) -> Option<i64> {
    std::str::from_utf8(bytes).ok()?.trim().parse::<i64>().ok()
}

fn parse_memory_bytes(s: &str) -> Option<u64> {
    if let Some(n) = s.strip_suffix("mb") {
        return n.parse::<u64>().ok().map(|v| v * 1024 * 1024);
    }
    if let Some(n) = s.strip_suffix("kb") {
        return n.parse::<u64>().ok().map(|v| v * 1024);
    }
    if let Some(n) = s.strip_suffix("gb") {
        return n.parse::<u64>().ok().map(|v| v * 1024 * 1024 * 1024);
    }
    s.parse::<u64>().ok()
}

pub fn is_known_command(cmd: &str) -> bool {
    matches!(
        cmd,
        "ping"
            | "echo"
            | "select"
            | "flushdb"
            | "flushall"
            | "set"
            | "setnx"
            | "setex"
            | "psetex"
            | "get"
            | "getex"
            | "mget"
            | "mset"
            | "del"
            | "exists"
            | "type"
            | "incr"
            | "decr"
            | "incrby"
            | "decrby"
            | "incrbyfloat"
            | "expire"
            | "pexpire"
            | "expireat"
            | "pexpireat"
            | "ttl"
            | "pttl"
            | "expiretime"
            | "pexpiretime"
            | "randomkey"
            | "time"
            | "dump"
            | "restore"
            | "lpush"
            | "rpush"
            | "lpop"
            | "rpop"
            | "llen"
            | "lrange"
            | "blpop"
            | "brpop"
            | "brpoplpush"
            | "blmove"
            | "hset"
            | "hget"
            | "hmget"
            | "hgetall"
            | "hincrby"
            | "hdel"
            | "sadd"
            | "srem"
            | "smembers"
            | "spop"
            | "sort"
            | "zadd"
            | "zrange"
            | "zmpop"
            | "bzpopmin"
            | "bzpopmax"
            | "xgroup"
            | "xadd"
            | "xread"
            | "xreadgroup"
            | "geoadd"
            | "wait"
            | "waitaof"
            | "cluster"
            | "hello"
            | "config"
            | "info"
            | "acl"
            | "auth"
            | "debug"
            | "eval"
            | "eval_ro"
            | "evalsha"
            | "evalsha_ro"
            | "script"
            | "function"
            | "fcall"
            | "fcall_ro"
    )
}

fn is_write_command(cmd: &str) -> bool {
    matches!(
        cmd,
        "set"
            | "setnx"
            | "setex"
            | "psetex"
            | "mset"
            | "del"
            | "incr"
            | "decr"
            | "incrby"
            | "decrby"
            | "incrbyfloat"
            | "expire"
            | "pexpire"
            | "expireat"
            | "pexpireat"
            | "restore"
            | "lpush"
            | "rpush"
            | "lpop"
            | "rpop"
            | "blpop"
            | "brpop"
            | "brpoplpush"
            | "blmove"
            | "hset"
            | "hincrby"
            | "hdel"
            | "sadd"
            | "srem"
            | "spop"
            | "zadd"
            | "zmpop"
            | "bzpopmin"
            | "bzpopmax"
            | "xgroup"
            | "xadd"
            | "geoadd"
            | "flushdb"
            | "flushall"
    )
}

fn is_deny_oom_command(cmd: &str) -> bool {
    matches!(
        cmd,
        "set"
            | "setnx"
            | "setex"
            | "psetex"
            | "mset"
            | "incr"
            | "decr"
            | "incrby"
            | "decrby"
            | "incrbyfloat"
            | "restore"
            | "lpush"
            | "rpush"
            | "hset"
            | "hincrby"
            | "sadd"
            | "zadd"
            | "xadd"
            | "geoadd"
    )
}

fn command_primary_key<'a>(cmd: &str, args: &'a [Vec<u8>]) -> Option<&'a [u8]> {
    match cmd {
        "ping" | "echo" | "select" | "flushdb" | "flushall" | "randomkey" | "time" | "wait"
        | "waitaof" | "cluster" | "hello" | "config" | "info" | "acl" | "auth" | "debug" => None,
        _ => args.get(1).map(Vec::as_slice),
    }
}

fn check_arity(cmd: &str, argc: usize, in_script: bool) -> Result<(), RespValue> {
    let ok = match cmd {
        "ping" => argc == 1 || argc == 2,
        "echo" | "select" | "get" | "type" | "incr" | "decr" | "ttl" | "pttl" | "expiretime"
        | "pexpiretime" | "dump" | "llen" | "hgetall" | "smembers" => argc == 2,
        "setnx" | "incrby" | "decrby" | "incrbyfloat" | "expire" | "pexpire" | "expireat"
        | "pexpireat" | "hget" => argc == 3,
        "setex" | "psetex" | "lrange" | "hincrby" | "brpoplpush" => argc == 4,
        "blmove" => argc == 6,
        "set" | "mset" | "lpush" | "rpush" | "hset" | "hmget" | "hdel" | "sadd" | "srem"
        | "zadd" | "wait" => argc >= 3,
        "waitaof" => argc == 4,
        "getex" | "mget" | "del" | "exists" | "sort" | "lpop" | "rpop" | "spop" => argc >= 2,
        "blpop" | "brpop" | "bzpopmin" | "bzpopmax" => argc >= 3,
        "zrange" => argc >= 4,
        "zmpop" => argc >= 4,
        "restore" => argc >= 4,
        "xgroup" | "xadd" | "xread" | "xreadgroup" | "geoadd" => argc >= 2,
        "flushdb" | "flushall" | "randomkey" | "time" | "hello" | "info" => argc >= 1,
        "config" | "acl" | "auth" | "debug" | "cluster" => argc >= 2,
        _ => true,
    };
    if ok {
        Ok(())
    } else if in_script {
        Err(RespValue::err(
            b"ERR Wrong number of args calling command from script".to_vec(),
        ))
    } else {
        Err(RespValue::err(
            format!("ERR wrong number of arguments for '{cmd}' command").into_bytes(),
        ))
    }
}

/// Simple ASCII glob matcher (`*`, `?`, `\c`) used by ACL key patterns and TCL `string match`.
pub fn glob_match_bytes(pat: &[u8], text: &[u8]) -> bool {
    glob_rec(pat, text)
}

fn glob_rec(pat: &[u8], text: &[u8]) -> bool {
    let mut p = 0;
    let mut t = 0;
    let mut star_p = None;
    let mut star_t = 0;

    while t < text.len() {
        if p < pat.len() && pat[p] == b'*' {
            star_p = Some(p);
            p += 1;
            star_t = t;
        } else if p < pat.len() && pat[p] == b'?' {
            p += 1;
            t += 1;
        } else if p + 1 < pat.len() && pat[p] == b'\\' {
            if pat[p + 1] == text[t] {
                p += 2;
                t += 1;
            } else if let Some(sp) = star_p {
                p = sp + 1;
                star_t += 1;
                t = star_t;
            } else {
                return false;
            }
        } else if p < pat.len() && pat[p] == text[t] {
            p += 1;
            t += 1;
        } else if let Some(sp) = star_p {
            p = sp + 1;
            star_t += 1;
            t = star_t;
        } else {
            return false;
        }
    }

    while p < pat.len() && pat[p] == b'*' {
        p += 1;
    }
    p == pat.len()
}
