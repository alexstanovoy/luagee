//! Offline, project-authored (MIT) deterministic tests for SupCom FAF-style Lua 5.1 engine patterns:
//!   - Multi-inheritance class hierarchies, diamond method resolution, and metatable state machines (`ChangeState`)
//!   - Weak-value `TrashBag` (`__mode = "v"`) automatic reclamation and idempotent `Destroy()` teardown
//!   - Weak-key ephemeron caches (`__mode = "k"`), including multi-hop rooted chains and unrooted self/mutual cycles
//!   - Weak-value (`__mode = "v"`) and weak-kv (`__mode = "kv"`) memoization caches
//!   - Deterministic entity lifecycle simulation with pinned golden SHA-256 hashes verified across:
//!     * `Keys::hash` Seed A vs Seed B (bit-identical digest and fuel)
//!     * `GcStress::Off` vs `GcStress::Incremental` (bit-identical digest)
//!     * Native x86-64 vs `wasm32-wasip1` (via `examples/corpus.rs` in `tools/wasm.sh corpus`).

#![forbid(unsafe_code)]

use luagee::{GcStress, Keys, Limits, Lua, MathMode, TableId, Value, Vm};

const LIMITS: Limits = Limits::DEFAULT
    .with_fuel_per_call(1 << 28)
    .with_fuel_per_tick(1 << 29)
    .with_memory(32 << 20)
    .with_math_mode(MathMode::Deterministic);

const HASH_A: [u64; 2] = [0x1122_3344_5566_7788, 0x99aa_bbcc_ddee_ff00];
const HASH_B: [u64; 2] = [0xf0e1_d2c3_b4a5_9687, 0x0f1e_2d3c_4b5a_6978];
const RANDOM_SEED: u64 = 0xfa01_fa02_fa03_fa04;

/// Golden SHA-256 digest and fuel pin for the offline FAF-pattern lifecycle workload.
const GOLDEN_SHA256: &str = "4737586562d74b142d8919bb28898520228a7daef55c62176c07f7469f3da387";
const GOLDEN_FUEL: u64 = 38_273;

const FAF_PATTERNS_SCRIPT: &str = r##"
-- Minimal original class + state-machine + TrashBag + ephemeron simulation engine (pure Lua 5.1).
local function make_class(...)
    local bases = { ... }
    return function(spec)
        local cls = {}
        for _, base in ipairs(bases) do
            for k, v in pairs(base) do
                if k ~= "__index" and k ~= "__states" then
                    cls[k] = v
                end
            end
        end
        for k, v in pairs(spec) do
            cls[k] = v
        end
        cls.__index = cls
        -- Link state tables to inherit from class.
        for k, v in pairs(cls) do
            if type(v) == "table" and v.__is_state then
                local st = {}
                for sk, sv in pairs(v) do st[sk] = sv end
                st.__index = st
                setmetatable(st, { __index = cls })
                cls[k] = st
            end
        end
        return setmetatable(cls, {
            __call = function(c, ...)
                local obj = setmetatable({}, c)
                if c.__init then c.__init(obj, ...) end
                return obj
            end,
        })
    end
end

local function make_state(spec)
    spec.__is_state = true
    return spec
end

local function change_state(obj, st)
    if obj.OnExitState then obj:OnExitState() end
    setmetatable(obj, st)
    if obj.OnEnterState then obj:OnEnterState() end
end

-- Weak-value TrashBag: unrooted objects vanish under GC before Destroy() iterates remaining live objects.
local TrashBag = make_class() {
    __mode = "v",
    Add = function(self, item)
        self[#self + 1] = item
        return item
    end,
    Destroy = function(self)
        for k, item in pairs(self) do
            self[k] = nil
            if item and item.Destroy then
                item:Destroy()
            end
        end
    end,
    Empty = function(self)
        return next(self) == nil
    end,
}

local destroyed_log = {}
local state_trace = {}

local Effect = make_class() {
    __init = function(self, id, kind)
        self.id = id
        self.kind = kind
        self.hits = 0
    end,
    Destroy = function(self)
        self.hits = self.hits + 1
        destroyed_log[#destroyed_log + 1] = self.kind .. "#" .. self.id .. ":" .. self.hits
    end,
}

local Armored = make_class() {
    armor = 15,
    Mitigate = function(self, dmg)
        return math.floor(dmg * 100 / (100 + self.armor))
    end,
}

local Powered = make_class() {
    energy = 200,
    Drain = function(self, amt)
        self.energy = self.energy - amt
        return self.energy
    end,
}

local Unit = make_class(Armored, Powered) {
    armor = 30,
    __init = function(self, id)
        self.id = id
        self.hp = 180
        self.alive = true
        self.Trash = TrashBag()
    end,
    OnEnterState = function(self)
        state_trace[#state_trace + 1] = "+" .. self.id .. ":" .. (self.tag or "base")
    end,
    OnExitState = function(self)
        state_trace[#state_trace + 1] = "-" .. self.id .. ":" .. (self.tag or "base")
    end,
    Idle = make_state { tag = "idle" },
    Active = make_state { tag = "active", armor = 50 },
    Wreck = make_state {
        tag = "wreck",
        OnEnterState = function(self)
            self.alive = false
            state_trace[#state_trace + 1] = "wreck:" .. self.id
        end,
    },
    Hit = function(self, raw)
        local d = self:Mitigate(raw)
        self.hp = self.hp - d
        if self.hp <= 0 and self.alive then
            change_state(self, self.Wreck)
        end
        return d
    end,
    Destroy = function(self)
        self.alive = false
        self.Trash:Destroy()
    end,
}

-- Ephemeron weak-key registry (values hold references BACK to their key and to chained keys!),
-- plus weak-value cache and weak-kv memo table.
local eph_meta = setmetatable({}, { __mode = "k" })
local weak_val_cache = setmetatable({}, { __mode = "v" })
local weak_kv_cache = setmetatable({}, { __mode = "kv" })

local live_units = {}
local anchored_effects = {}
local anchored_vals = {}
local anchored_kv_k = {}
local anchored_kv_v = {}
local dmg_sum = 0

for i = 1, 32 do
    local u = Unit(i)
    local kept_fx = u.Trash:Add(Effect(i * 10 + 1, "kept"))
    do
        local temp_fx = u.Trash:Add(Effect(i * 10 + 2, "transient"))
        assert(temp_fx.id > 0)
    end
    anchored_effects[#anchored_effects + 1] = kept_fx

    -- 3-hop ephemeron chain anchored only at `u`, with cyclic back-references to every key!
    local hop1 = { unit_id = i, hop = 1 }
    local hop2 = { unit_id = i, hop = 2 }
    eph_meta[u] = { owner = u, next_hop = hop1, angle = math.sin(i * 0.25) }
    eph_meta[hop1] = { owner = hop1, prev = u, next_hop = hop2 }
    eph_meta[hop2] = { owner = hop2, prev = hop1, score = i * 13 + 7 }

    -- Unrooted self-referencing ephemeron cycle (MUST be collected).
    do
        local ghost_a = { ghost = i }
        local ghost_b = { ghost = -i }
        eph_meta[ghost_a] = { back = ghost_a, mate = ghost_b }
        eph_meta[ghost_b] = { back = ghost_b, mate = ghost_a }
    end

    -- Weak-value cache entry (keep multiples of 4 anchored).
    local cv = { payload = i * 3 }
    weak_val_cache["k" .. i] = cv
    if i % 4 == 0 then anchored_vals[#anchored_vals + 1] = cv end

    -- Weak-kv cache entry (keep multiples of 8 anchored on both ends).
    local kk = { id = i }
    local kv = { val = i * 11 }
    weak_kv_cache[kk] = kv
    if i % 8 == 0 then
        anchored_kv_k[#anchored_kv_k + 1] = kk
        anchored_kv_v[#anchored_kv_v + 1] = kv
    end

    change_state(u, u.Idle)
    change_state(u, u.Active)
    dmg_sum = dmg_sum + u:Hit(40 + (i * 19) % 180)
    u:Drain(15)

    if i % 2 == 1 then
        live_units[#live_units + 1] = u
    else
        collectgarbage("collect")
        collectgarbage("collect")
        u:Destroy()
        assert(u.Trash:Empty(), "TrashBag must be empty after Destroy()")
        u:Destroy()
    end
end

collectgarbage("collect")
collectgarbage("collect")

local function count_entries(t)
    local n = 0
    for _ in pairs(t) do n = n + 1 end
    return n
end

local eph_count = count_entries(eph_meta)
local wv_count = count_entries(weak_val_cache)
local wkv_count = count_entries(weak_kv_cache)

-- 16 live units * 3 hops = 48 ephemeron entries; all 16 dead units' 3-hop chains + 32*2 ghost cycles MUST be collected!
assert(eph_count == 48, "expected 48 rooted ephemeron entries, got " .. eph_count)
assert(wv_count == 8, "expected 8 rooted weak-v entries, got " .. wv_count)
assert(wkv_count == 4, "expected 4 rooted weak-kv entries, got " .. wkv_count)

local chain_scores = {}
local angle_sum = 0
for idx = 1, #live_units do
    local u = live_units[idx]
    local m0 = assert(eph_meta[u], "missing hop0 for unit " .. u.id)
    local m1 = assert(eph_meta[m0.next_hop], "missing hop1 for unit " .. u.id)
    local m2 = assert(eph_meta[m1.next_hop], "missing hop2 for unit " .. u.id)
    chain_scores[idx] = m2.score
    angle_sum = angle_sum + m0.angle
end

-- Confirm all 16 destroyed even units only destroyed their `kept` effect (all `transient` effects were GC-reclaimed!).
assert(#destroyed_log == 16, "expected 16 kept effects destroyed, got " .. #destroyed_log)
for i = 1, #destroyed_log do
    assert(destroyed_log[i]:sub(1, 5) == "kept#", "unexpected transient destroy: " .. destroyed_log[i])
end

PATTERNS_RESULT = {
    live = #live_units,
    eph_count = eph_count,
    wv_count = wv_count,
    wkv_count = wkv_count,
    dmg_sum = dmg_sum,
    angle_sum = angle_sum,
    chain_scores = chain_scores,
    destroyed_log = destroyed_log,
    state_trace = state_trace,
}
"##;

fn run_workload(hash: [u64; 2], gc_stress: GcStress) -> (String, u64) {
    let keys = Keys {
        hash,
        random: RANDOM_SEED,
    };
    let mut lua = Lua::new(LIMITS, keys).expect("Lua::new");
    lua.set_gc_stress(gc_stress);
    lua.begin_tick();
    let before = lua.tick_fuel_left();
    lua.exec("faf_patterns", FAF_PATTERNS_SCRIPT.as_bytes())
        .expect("faf_patterns script must succeed");
    let fuel = before.saturating_sub(lua.tick_fuel_left());

    let res = lua.global("PATTERNS_RESULT").expect("PATTERNS_RESULT");
    let Value::Table(tbl) = res else {
        panic!("PATTERNS_RESULT must be a table");
    };
    let mut hasher = Sha256::new();
    let mut stack = Vec::new();
    hash_table(lua.vm(), tbl, &mut stack, &mut hasher);
    (hasher.finalize_hex(), fuel)
}

fn hash_table(vm: &mut Vm, tbl: TableId, ancestors: &mut Vec<TableId>, hasher: &mut Sha256) {
    if let Some(pos) = ancestors.iter().position(|&t| t == tbl) {
        hasher.update(format!("C{pos};").as_bytes());
        return;
    }
    ancestors.push(tbl);
    hasher.update(b"T{");
    let mut key = Value::Nil;
    while let Some((k, v)) = vm.raw_next(tbl, key).expect("raw_next") {
        hash_value(vm, k, ancestors, hasher);
        hasher.update(b"=");
        hash_value(vm, v, ancestors, hasher);
        hasher.update(b",");
        key = k;
    }
    hasher.update(b"}");
    ancestors.pop();
}

fn hash_value(vm: &mut Vm, val: Value, ancestors: &mut Vec<TableId>, hasher: &mut Sha256) {
    match val {
        Value::Nil => hasher.update(b"N;"),
        Value::Boolean(b) => hasher.update(if b { b"B1;" } else { b"B0;" }),
        Value::Number(n) => {
            hasher.update(b"F");
            let bits = if n.is_nan() {
                0x7ff8_0000_0000_0000u64
            } else {
                n.to_bits()
            };
            hasher.update(&bits.to_le_bytes());
            hasher.update(b";");
        }
        Value::String(_) => {
            let bytes = vm.bytes(val).unwrap_or_default();
            hasher.update(format!("S{}:", bytes.len()).as_bytes());
            hasher.update(bytes);
            hasher.update(b";");
        }
        Value::Table(t) => hash_table(vm, t, ancestors, hasher),
        Value::Function(_) => hasher.update(b"Fn;"),
        Value::Userdata(_) => hasher.update(b"Ud;"),
        Value::Thread(_) => hasher.update(b"Th;"),
        Value::Cell(_) => hasher.update(b"Cl;"),
    }
}

/// Runs all offline FAF-pattern determinism contracts (invoked by `cargo test` and `examples/corpus.rs` under WASI).
pub fn contracts() {
    let (sha_a, fuel_a) = run_workload(HASH_A, GcStress::Off);
    let (sha_b, fuel_b) = run_workload(HASH_B, GcStress::Off);
    let (sha_gc, _) = run_workload(HASH_A, GcStress::Incremental);

    assert_eq!(sha_a, sha_b, "hash-key independence failed");
    assert_eq!(fuel_a, fuel_b, "fuel independence across hash keys failed");
    assert_eq!(sha_a, sha_gc, "GC stress determinism failed");

    if !GOLDEN_SHA256.is_empty() {
        assert_eq!(
            sha_a, GOLDEN_SHA256,
            "golden SHA-256 pin mismatch for faf_patterns"
        );
    } else {
        println!("faf_patterns: sha256={sha_a} fuel={fuel_a}");
    }
    if GOLDEN_FUEL != 0 {
        assert_eq!(
            fuel_a, GOLDEN_FUEL,
            "golden fuel pin mismatch for faf_patterns"
        );
    }
}

#[test]
fn faf_style_trashbag_class_and_ephemeron_patterns_are_deterministic() {
    contracts();
}

/// Pure-Rust FIPS 180-4 SHA-256 (zero external crates).
struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09_e667,
                0xbb67_ae85,
                0x3c6e_f372,
                0xa54f_f53a,
                0x510e_527f,
                0x9b05_688c,
                0x1f83_d9ab,
                0x5be0_cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, chunk) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for (&ki, &wi) in Self::K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(ki)
                .wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.update(&[0x80]);
        let pad_zeros = if self.buf_len <= 56 {
            56 - self.buf_len
        } else {
            120 - self.buf_len
        };
        let zeros = [0u8; 64];
        let mut left = pad_zeros;
        while left > 0 {
            let step = left.min(64);
            self.update(&zeros[..step]);
            left -= step;
        }
        self.update(&bit_len.to_be_bytes());

        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(64);
        for word in self.state {
            for byte in word.to_be_bytes() {
                out.push(HEX[(byte >> 4) as usize] as char);
                out.push(HEX[(byte & 0x0f) as usize] as char);
            }
        }
        out
    }
}
