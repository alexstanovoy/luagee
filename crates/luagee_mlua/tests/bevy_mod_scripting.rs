//! Deterministic `makspll/bevy_mod_scripting` (`bevy_mod_scripting_lua`) ECS test suite over `luagee_mlua`.
//!
//! Runs all 50 vendored, unmodified, MIT-licensed upstream `bevy_mod_scripting` Lua test scripts from
//! `tests/suites/bevy_mod_scripting/` (pinned commit `002a7e4c91a1639ec2e28ce0d84bfa469d50b3cf`, verified
//! against `SHA256SUMS`) plus a deterministic multi-script ECS simulation (`on_spawn`, `on_update`,
//! `on_collision`, script hot-reload, and cross-thread `Send` migration of live `luagee_mlua::Lua` VMs).
//!
//! Verifies AND pins golden SHA-256 hashes across:
//!   1. Hash-key independence (`Keys::hash` Seed A vs Seed B -> bit-identical SHA-256 & fuel)
//!   2. GC determinism (`GcStress::Off` vs `GcStress::Incremental` -> bit-identical SHA-256)
//!   3. Cross-thread `Send` migration (single-thread vs `std::thread::scope` worker threads -> bit-identical SHA-256 & fuel)
//!   4. Cross-architecture WASM determinism (native x86-64 vs `wasm32-wasip1` under `wasmtime` via `examples/bevy_suite.rs`
//!      in `tools/wasm.sh corpus` -> bit-identical SHA-256 & fuel).

#![forbid(unsafe_code)]
#![allow(clippy::float_arithmetic)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use luagee_mlua::prelude::*;
use luagee_mlua::{GcStress, Keys, Limits, MathMode};

const BMS_LIMITS: Limits = Limits::DEFAULT
    .with_fuel_per_call(1 << 28)
    .with_fuel_per_tick(1 << 30)
    .with_memory(64 << 20)
    .with_scripts_size(16 << 20)
    .with_math_mode(MathMode::Deterministic);

const HASH_A: [u64; 2] = [0x4245_5659_5f4d_5331, 0x0102_0304_0506_0708];
const HASH_B: [u64; 2] = [0xcafe_babe_dead_beef, 0xfeed_face_8765_4321];
const RANDOM_SEED: u64 = 0xbe01_be02_be03_be04;

/// Golden SHA-256 and fuel pins (enforced across native single/MT Send, Seed A/B, GC stress, and `wasm32-wasip1`).
const GOLDEN_SHA256: &str = "225028a2d3b0b239ddb94513e4a2735d341b5cafe74a4224627883e233fb1bbe";
const GOLDEN_FUEL: u64 = 69_742;

fn suites_root() -> PathBuf {
    if cfg!(target_os = "wasi") {
        return PathBuf::from("/mlua_suites/bevy_mod_scripting");
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/suites/bevy_mod_scripting")
}

// =================================================================================================
// Core Mock-ECS Data Model (100% Pure Rust, Deterministic BTreeMap/BTreeSet, Zero External Crates)
// =================================================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Entity {
    index: u32,
    generation: u32,
}

impl LuaUserData for Entity {
    fn add_methods<M: LuaUserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("index", |_, this, ()| Ok(this.index));
        methods.add_meta_method(LuaMetaMethod::Eq, |_, this, other: LuaAnyUserData| {
            let o = other.borrow::<Entity>()?;
            Ok(*this == *o)
        });
        methods.add_meta_method(LuaMetaMethod::ToString, |_, this, ()| {
            Ok(format!("Entity({}v{})", this.index, this.generation))
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Vec3 {
    x: f64,
    y: f64,
    z: f64,
}

impl LuaUserData for Vec3 {
    fn add_fields<F: LuaUserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("x", |_, this| Ok(this.x));
        fields.add_field_method_set("x", |_, this, v: f64| {
            this.x = v;
            Ok(())
        });
        fields.add_field_method_get("y", |_, this| Ok(this.y));
        fields.add_field_method_set("y", |_, this, v: f64| {
            this.y = v;
            Ok(())
        });
        fields.add_field_method_get("z", |_, this| Ok(this.z));
        fields.add_field_method_set("z", |_, this, v: f64| {
            this.z = v;
            Ok(())
        });
    }

    fn add_methods<M: LuaUserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_function(LuaMetaMethod::Add, |lua, (a, b): (LuaValue, LuaValue)| {
            let out = match (a, b) {
                (LuaValue::UserData(ua), LuaValue::UserData(ub)) => {
                    let va = *ua.borrow::<Vec3>()?;
                    let vb = *ub.borrow::<Vec3>()?;
                    Vec3 {
                        x: va.x + vb.x,
                        y: va.y + vb.y,
                        z: va.z + vb.z,
                    }
                }
                (LuaValue::UserData(u), s) | (s, LuaValue::UserData(u)) => {
                    let v = *u.borrow::<Vec3>()?;
                    let k = s
                        .as_number()
                        .ok_or_else(|| LuaError::runtime("expected Vec3 or number"))?;
                    Vec3 {
                        x: v.x + k,
                        y: v.y + k,
                        z: v.z + k,
                    }
                }
                _ => return Err(LuaError::runtime("invalid Vec3 add operands")),
            };
            lua.create_userdata(out)
        });
        methods.add_meta_function(LuaMetaMethod::Sub, |lua, (a, b): (LuaValue, LuaValue)| {
            let out = match (a, b) {
                (LuaValue::UserData(ua), LuaValue::UserData(ub)) => {
                    let va = *ua.borrow::<Vec3>()?;
                    let vb = *ub.borrow::<Vec3>()?;
                    Vec3 {
                        x: va.x - vb.x,
                        y: va.y - vb.y,
                        z: va.z - vb.z,
                    }
                }
                (LuaValue::UserData(u), s) => {
                    let v = *u.borrow::<Vec3>()?;
                    let k = s
                        .as_number()
                        .ok_or_else(|| LuaError::runtime("expected number"))?;
                    Vec3 {
                        x: v.x - k,
                        y: v.y - k,
                        z: v.z - k,
                    }
                }
                (s, LuaValue::UserData(u)) => {
                    let v = *u.borrow::<Vec3>()?;
                    let k = s
                        .as_number()
                        .ok_or_else(|| LuaError::runtime("expected number"))?;
                    Vec3 {
                        x: k - v.x,
                        y: k - v.y,
                        z: k - v.z,
                    }
                }
                _ => return Err(LuaError::runtime("invalid Vec3 sub operands")),
            };
            lua.create_userdata(out)
        });
        methods.add_meta_function(LuaMetaMethod::Mul, |lua, (a, b): (LuaValue, LuaValue)| {
            let out = match (a, b) {
                (LuaValue::UserData(ua), LuaValue::UserData(ub)) => {
                    let va = *ua.borrow::<Vec3>()?;
                    let vb = *ub.borrow::<Vec3>()?;
                    Vec3 {
                        x: va.x * vb.x,
                        y: va.y * vb.y,
                        z: va.z * vb.z,
                    }
                }
                (LuaValue::UserData(u), s) | (s, LuaValue::UserData(u)) => {
                    let v = *u.borrow::<Vec3>()?;
                    let k = s
                        .as_number()
                        .ok_or_else(|| LuaError::runtime("expected Vec3 or number"))?;
                    Vec3 {
                        x: v.x * k,
                        y: v.y * k,
                        z: v.z * k,
                    }
                }
                _ => return Err(LuaError::runtime("invalid Vec3 mul operands")),
            };
            lua.create_userdata(out)
        });
        methods.add_meta_function(LuaMetaMethod::Div, |lua, (a, b): (LuaValue, LuaValue)| {
            let out = match (a, b) {
                (LuaValue::UserData(ua), LuaValue::UserData(ub)) => {
                    let va = *ua.borrow::<Vec3>()?;
                    let vb = *ub.borrow::<Vec3>()?;
                    Vec3 {
                        x: va.x / vb.x,
                        y: va.y / vb.y,
                        z: va.z / vb.z,
                    }
                }
                (LuaValue::UserData(u), s) => {
                    let v = *u.borrow::<Vec3>()?;
                    let k = s
                        .as_number()
                        .ok_or_else(|| LuaError::runtime("expected number"))?;
                    Vec3 {
                        x: v.x / k,
                        y: v.y / k,
                        z: v.z / k,
                    }
                }
                (s, LuaValue::UserData(u)) => {
                    let v = *u.borrow::<Vec3>()?;
                    let k = s
                        .as_number()
                        .ok_or_else(|| LuaError::runtime("expected number"))?;
                    Vec3 {
                        x: k / v.x,
                        y: k / v.y,
                        z: k / v.z,
                    }
                }
                _ => return Err(LuaError::runtime("invalid Vec3 div operands")),
            };
            lua.create_userdata(out)
        });
        methods.add_meta_function(LuaMetaMethod::Mod, |lua, (a, b): (LuaValue, LuaValue)| {
            let out = match (a, b) {
                (LuaValue::UserData(ua), LuaValue::UserData(ub)) => {
                    let va = *ua.borrow::<Vec3>()?;
                    let vb = *ub.borrow::<Vec3>()?;
                    Vec3 {
                        x: va.x.rem_euclid(vb.x),
                        y: va.y.rem_euclid(vb.y),
                        z: va.z.rem_euclid(vb.z),
                    }
                }
                (LuaValue::UserData(u), s) => {
                    let v = *u.borrow::<Vec3>()?;
                    let k = s
                        .as_number()
                        .ok_or_else(|| LuaError::runtime("expected number"))?;
                    Vec3 {
                        x: v.x.rem_euclid(k),
                        y: v.y.rem_euclid(k),
                        z: v.z.rem_euclid(k),
                    }
                }
                _ => return Err(LuaError::runtime("invalid Vec3 mod operands")),
            };
            lua.create_userdata(out)
        });
        methods.add_meta_method(LuaMetaMethod::Unm, |lua, this, ()| {
            lua.create_userdata(Vec3 {
                x: -this.x,
                y: -this.y,
                z: -this.z,
            })
        });
        methods.add_meta_method(LuaMetaMethod::Eq, |_, this, other: LuaAnyUserData| {
            let o = other.borrow::<Vec3>()?;
            Ok(this.x == o.x && this.y == o.y && this.z == o.z)
        });
        methods.add_meta_method(LuaMetaMethod::ToString, |_, this, ()| {
            Ok(format!("Vec3({}, {}, {})", this.x, this.y, this.z))
        });
    }
}

#[derive(Clone, Copy, Debug)]
struct Quat {
    x: f64,
    y: f64,
    z: f64,
    w: f64,
}

impl LuaUserData for Quat {
    fn add_fields<F: LuaUserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("x", |_, this| Ok(this.x));
        fields.add_field_method_get("y", |_, this| Ok(this.y));
        fields.add_field_method_get("z", |_, this| Ok(this.z));
        fields.add_field_method_get("w", |_, this| Ok(this.w));
    }

    fn add_methods<M: LuaUserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_function(
            LuaMetaMethod::Sub,
            |_, (a, _b): (LuaValue, LuaValue)| -> LuaResult<LuaValue> {
                if a.as_number().is_some() {
                    return Err(LuaError::runtime(
                        "type Quat does not implement `rsub` metamethod",
                    ));
                }
                Err(LuaError::runtime("Quat subtraction unsupported"))
            },
        );
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct SimpleType {
    inner: String,
}

impl LuaUserData for SimpleType {
    fn add_fields<F: LuaUserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("inner", |_, this| Ok(this.inner.clone()));
    }

    fn add_methods<M: LuaUserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(LuaMetaMethod::Eq, |_, this, other: LuaAnyUserData| {
            let o = other.borrow::<SimpleType>()?;
            Ok(this.inner == o.inner)
        });
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TypeReg {
    full_name: String,
    short_name: String,
    namespace: String,
    is_rust_event: bool,
}

impl LuaUserData for TypeReg {
    fn add_methods<M: LuaUserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("short_name", |_, this, ()| Ok(this.short_name.clone()));
        methods.add_method("namespace", |_, this, ()| Ok(this.namespace.clone()));
        methods.add_method("full_name", |_, this, ()| Ok(this.full_name.clone()));
        methods.add_meta_method(LuaMetaMethod::Eq, |_, this, other: LuaAnyUserData| {
            let o = other.borrow::<TypeReg>()?;
            Ok(this.full_name == o.full_name)
        });
        methods.add_meta_method(LuaMetaMethod::ToString, |_, this, ()| {
            Ok(format!("TypeReg({})", this.full_name))
        });
        // `struct_type.new({ foo = 5 })` works on registrations representing constructible types.
        methods.add_meta_method(LuaMetaMethod::Index, |lua, this, key: String| {
            if key == "new" {
                let full = this.full_name.clone();
                let ctor =
                    lua.create_function(move |l, spec: LuaTable| construct_type(l, &full, spec))?;
                return Ok(LuaValue::Function(ctor));
            }
            Ok(LuaValue::Nil)
        });
    }
}

#[derive(Clone, Debug)]
struct ScriptNamedSet {
    full_name: String,
}

impl LuaUserData for ScriptNamedSet {
    fn add_methods<M: LuaUserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("name", |_, this, ()| {
            Ok(format!("ScriptNamedSet(\"{}\")", this.full_name))
        });
    }
}

/// Reflected dynamic value stored inside mock ECS components, resources, and event payloads.
#[derive(Clone, Debug)]
enum DynVal {
    Nil,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Entity(Entity),
    Vec3(Vec3),
    VecInt(Arc<Mutex<Vec<i64>>>),
    VecStr(Arc<Mutex<Vec<String>>>),
    StrMap(Arc<Mutex<BTreeMap<String, String>>>),
    StrSet(Arc<Mutex<BTreeSet<String>>>),
    SimpleMap(Arc<Mutex<BTreeMap<String, String>>>),
    Struct(Arc<Mutex<BTreeMap<String, DynVal>>>),
    Tuple(Arc<Mutex<Vec<DynVal>>>),
}

impl DynVal {
    fn to_lua(&self, lua: &Lua) -> LuaResult<LuaValue> {
        match self {
            DynVal::Nil => Ok(LuaValue::Nil),
            DynVal::Bool(b) => Ok(LuaValue::Boolean(*b)),
            DynVal::Int(i) => Ok(LuaValue::Integer(*i)),
            DynVal::Float(f) => Ok(LuaValue::Number(*f)),
            DynVal::Str(s) => Ok(LuaValue::String(lua.create_string(s)?)),
            DynVal::Entity(e) => Ok(LuaValue::UserData(lua.create_userdata(*e)?)),
            DynVal::Vec3(v) => Ok(LuaValue::UserData(lua.create_userdata(*v)?)),
            DynVal::VecInt(v) => Ok(LuaValue::UserData(
                lua.create_userdata(ReflectVecInt(Arc::clone(v)))?,
            )),
            DynVal::VecStr(v) => Ok(LuaValue::UserData(
                lua.create_userdata(ReflectVecStr(Arc::clone(v)))?,
            )),
            DynVal::StrMap(m) => Ok(LuaValue::UserData(
                lua.create_userdata(ReflectStrMap(Arc::clone(m)))?,
            )),
            DynVal::StrSet(s) => Ok(LuaValue::UserData(
                lua.create_userdata(ReflectStrSet(Arc::clone(s)))?,
            )),
            DynVal::SimpleMap(m) => Ok(LuaValue::UserData(
                lua.create_userdata(ReflectSimpleMap(Arc::clone(m)))?,
            )),
            DynVal::Struct(map) => Ok(LuaValue::UserData(
                lua.create_userdata(ReflectStruct(Arc::clone(map)))?,
            )),
            DynVal::Tuple(items) => Ok(LuaValue::UserData(
                lua.create_userdata(ReflectTuple(Arc::clone(items)))?,
            )),
        }
    }

    fn from_lua(val: LuaValue) -> LuaResult<Self> {
        match val {
            LuaValue::Nil => Ok(DynVal::Nil),
            LuaValue::Boolean(b) => Ok(DynVal::Bool(b)),
            LuaValue::Integer(i) => Ok(DynVal::Int(i)),
            LuaValue::Number(f) => {
                if f.fract() == 0.0 && f >= i64::MIN as f64 && f < 9_223_372_036_854_775_808.0 {
                    Ok(DynVal::Int(f as i64))
                } else {
                    Ok(DynVal::Float(f))
                }
            }
            LuaValue::String(s) => Ok(DynVal::Str(s.to_string_lossy().into_owned())),
            LuaValue::UserData(ud) => {
                if let Ok(e) = ud.borrow::<Entity>() {
                    Ok(DynVal::Entity(*e))
                } else if let Ok(v) = ud.borrow::<Vec3>() {
                    Ok(DynVal::Vec3(*v))
                } else if let Ok(s) = ud.borrow::<ReflectStruct>() {
                    Ok(DynVal::Struct(Arc::clone(&s.0)))
                } else if let Ok(t) = ud.borrow::<ReflectTuple>() {
                    Ok(DynVal::Tuple(Arc::clone(&t.0)))
                } else if let Ok(v) = ud.borrow::<ReflectVecInt>() {
                    Ok(DynVal::VecInt(Arc::clone(&v.0)))
                } else if let Ok(v) = ud.borrow::<ReflectVecStr>() {
                    Ok(DynVal::VecStr(Arc::clone(&v.0)))
                } else if let Ok(m) = ud.borrow::<ReflectStrMap>() {
                    Ok(DynVal::StrMap(Arc::clone(&m.0)))
                } else {
                    Err(LuaError::runtime("unsupported userdata in DynVal"))
                }
            }
            LuaValue::Table(t) => {
                let mut map = BTreeMap::new();
                for pair in t.pairs::<LuaValue, LuaValue>() {
                    let (k, v) = pair?;
                    map.insert(k.to_string(), DynVal::from_lua(v)?);
                }
                Ok(DynVal::Struct(Arc::new(Mutex::new(map))))
            }
            _ => Ok(DynVal::Nil),
        }
    }

    fn hash_into(&self, h: &mut Sha256) {
        match self {
            DynVal::Nil => h.update(b"N;"),
            DynVal::Bool(b) => h.update(if *b { b"B1;" } else { b"B0;" }),
            DynVal::Int(i) => h.update(format!("I{i};").as_bytes()),
            DynVal::Float(f) => {
                h.update(b"F");
                h.update(&f.to_bits().to_le_bytes());
                h.update(b";");
            }
            DynVal::Str(s) => {
                h.update(format!("S{}:", s.len()).as_bytes());
                h.update(s.as_bytes());
                h.update(b";");
            }
            DynVal::Entity(e) => h.update(format!("E{}v{};", e.index, e.generation).as_bytes()),
            DynVal::Vec3(v) => {
                h.update(b"V3(");
                h.update(&v.x.to_bits().to_le_bytes());
                h.update(&v.y.to_bits().to_le_bytes());
                h.update(&v.z.to_bits().to_le_bytes());
                h.update(b");");
            }
            DynVal::VecInt(v) => {
                h.update(b"VI[");
                for x in v.lock().unwrap().iter() {
                    h.update(format!("{x},").as_bytes());
                }
                h.update(b"]");
            }
            DynVal::VecStr(v) => {
                h.update(b"VS[");
                for x in v.lock().unwrap().iter() {
                    h.update(format!("{}:{x},", x.len()).as_bytes());
                }
                h.update(b"]");
            }
            DynVal::StrMap(m) | DynVal::SimpleMap(m) => {
                h.update(b"M{");
                for (k, v) in m.lock().unwrap().iter() {
                    h.update(format!("{}:{k}={}:{v},", k.len(), v.len()).as_bytes());
                }
                h.update(b"}");
            }
            DynVal::StrSet(s) => {
                h.update(b"SET{");
                for k in s.lock().unwrap().iter() {
                    h.update(format!("{}:{k},", k.len()).as_bytes());
                }
                h.update(b"}");
            }
            DynVal::Struct(m) => {
                h.update(b"ST{");
                for (k, v) in m.lock().unwrap().iter() {
                    h.update(format!("{}:{k}=", k.len()).as_bytes());
                    v.hash_into(h);
                    h.update(b",");
                }
                h.update(b"}");
            }
            DynVal::Tuple(v) => {
                h.update(b"TP(");
                for x in v.lock().unwrap().iter() {
                    x.hash_into(h);
                    h.update(b",");
                }
                h.update(b")");
            }
        }
    }
}

#[derive(Clone)]
struct ReflectVecInt(Arc<Mutex<Vec<i64>>>);

impl LuaUserData for ReflectVecInt {
    fn add_methods<M: LuaUserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("len", |_, this, ()| Ok(this.0.lock().unwrap().len() as i64));
        methods.add_method("push", |_, this, val: i64| {
            this.0.lock().unwrap().push(val);
            Ok(())
        });
        methods.add_method("pop", |_, this, ()| Ok(this.0.lock().unwrap().pop()));
        methods.add_method("insert", |_, this, (idx, val): (usize, i64)| {
            let mut v = this.0.lock().unwrap();
            let pos = idx.saturating_sub(1).min(v.len());
            v.insert(pos, val);
            Ok(())
        });
        methods.add_method("remove", |_, this, idx: usize| {
            let mut v = this.0.lock().unwrap();
            let pos = idx.saturating_sub(1);
            if pos >= v.len() {
                return Err(LuaError::runtime("vec index out of bounds"));
            }
            Ok(v.remove(pos))
        });
        methods.add_method("clear", |_, this, ()| {
            this.0.lock().unwrap().clear();
            Ok(())
        });
        methods.add_meta_method(LuaMetaMethod::Len, |_, this, ()| {
            Ok(this.0.lock().unwrap().len() as i64)
        });
        methods.add_meta_method(LuaMetaMethod::Index, |_, this, key: LuaValue| {
            if let Some(i) = key.as_usize() {
                if i >= 1 {
                    let v = this.0.lock().unwrap();
                    if let Some(&val) = v.get(i - 1) {
                        return Ok(LuaValue::Integer(val));
                    }
                }
            }
            Ok(LuaValue::Nil)
        });
    }
}

#[derive(Clone)]
struct ReflectVecStr(Arc<Mutex<Vec<String>>>);

impl LuaUserData for ReflectVecStr {
    fn add_methods<M: LuaUserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("len", |_, this, ()| Ok(this.0.lock().unwrap().len() as i64));
        methods.add_meta_method(LuaMetaMethod::Index, |lua, this, key: LuaValue| {
            if let Some(i) = key.as_usize() {
                if i >= 1 {
                    let v = this.0.lock().unwrap();
                    if let Some(s) = v.get(i - 1) {
                        return Ok(LuaValue::String(lua.create_string(s)?));
                    }
                }
            }
            Ok(LuaValue::Nil)
        });
    }
}

#[derive(Clone)]
struct ReflectStrMap(Arc<Mutex<BTreeMap<String, String>>>);

impl LuaUserData for ReflectStrMap {
    fn add_methods<M: LuaUserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("len", |_, this, ()| Ok(this.0.lock().unwrap().len() as i64));
        methods.add_method("map_get", |lua, this, k: String| {
            match this.0.lock().unwrap().get(&k) {
                Some(v) => Ok(LuaValue::String(lua.create_string(v)?)),
                None => Ok(LuaValue::Nil),
            }
        });
        methods.add_meta_method(LuaMetaMethod::Index, |lua, this, key: String| {
            match this.0.lock().unwrap().get(&key) {
                Some(v) => Ok(LuaValue::String(lua.create_string(v)?)),
                None => Ok(LuaValue::Nil),
            }
        });
        methods.add_meta_method(
            LuaMetaMethod::NewIndex,
            |_, this, (key, val): (String, String)| {
                this.0.lock().unwrap().insert(key, val);
                Ok(())
            },
        );
    }
}

#[derive(Clone)]
struct ReflectStrSet(Arc<Mutex<BTreeSet<String>>>);

impl LuaUserData for ReflectStrSet {
    fn add_methods<M: LuaUserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("len", |_, this, ()| Ok(this.0.lock().unwrap().len() as i64));
        methods.add_meta_method(LuaMetaMethod::Index, |lua, this, key: String| {
            if this.0.lock().unwrap().contains(&key) {
                Ok(LuaValue::String(lua.create_string(&key)?))
            } else {
                Ok(LuaValue::Nil)
            }
        });
    }
}

#[derive(Clone)]
struct ReflectSimpleMap(Arc<Mutex<BTreeMap<String, String>>>);

impl LuaUserData for ReflectSimpleMap {
    fn add_methods<M: LuaUserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(LuaMetaMethod::Index, |lua, this, key: LuaAnyUserData| {
            let st = key.borrow::<SimpleType>()?;
            match this.0.lock().unwrap().get(&st.inner) {
                Some(v) => Ok(LuaValue::String(lua.create_string(v)?)),
                None => Ok(LuaValue::Nil),
            }
        });
        methods.add_meta_method(
            LuaMetaMethod::NewIndex,
            |_, this, (key, val): (LuaAnyUserData, String)| {
                let st = key.borrow::<SimpleType>()?;
                this.0.lock().unwrap().insert(st.inner.clone(), val);
                Ok(())
            },
        );
    }
}

#[derive(Clone)]
struct ReflectStruct(Arc<Mutex<BTreeMap<String, DynVal>>>);

impl LuaUserData for ReflectStruct {
    fn add_methods<M: LuaUserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(LuaMetaMethod::Index, |lua, this, key: String| {
            let val = this.0.lock().unwrap().get(&key).cloned();
            match val {
                Some(v) => v.to_lua(lua),
                None => Ok(LuaValue::Nil),
            }
        });
        methods.add_meta_method(
            LuaMetaMethod::NewIndex,
            |_, this, (key, val): (String, LuaValue)| {
                let mut map = this.0.lock().unwrap();
                // Preserve specialized reflected collection types when replacing fields on resources!
                match (map.get(&key), val) {
                    (Some(DynVal::VecInt(vec_arc)), LuaValue::Table(tbl)) => {
                        let mut items = Vec::new();
                        for v in tbl.sequence_values::<i64>() {
                            items.push(v?);
                        }
                        *vec_arc.lock().unwrap() = items;
                    }
                    (Some(DynVal::StrMap(map_arc)), LuaValue::Table(tbl)) => {
                        let mut new_m = BTreeMap::new();
                        for pair in tbl.pairs::<String, String>() {
                            let (k, v) = pair?;
                            new_m.insert(k, v);
                        }
                        *map_arc.lock().unwrap() = new_m;
                    }
                    (Some(DynVal::StrSet(set_arc)), LuaValue::Table(tbl)) => {
                        let mut new_s = BTreeSet::new();
                        for item in tbl.sequence_values::<String>() {
                            new_s.insert(item?);
                        }
                        *set_arc.lock().unwrap() = new_s;
                    }
                    (_, other) => {
                        map.insert(key, DynVal::from_lua(other)?);
                    }
                }
                Ok(())
            },
        );
    }
}

#[derive(Clone)]
struct ReflectTuple(Arc<Mutex<Vec<DynVal>>>);

impl LuaUserData for ReflectTuple {
    fn add_methods<M: LuaUserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(LuaMetaMethod::Index, |lua, this, key: LuaValue| {
            if let Some(i) = key.as_usize() {
                if i >= 1 {
                    let v = this.0.lock().unwrap();
                    if let Some(item) = v.get(i - 1) {
                        return item.to_lua(lua);
                    }
                }
            }
            Ok(LuaValue::Nil)
        });
    }
}

#[derive(Clone)]
struct QueryBuilder {
    components: Vec<String>,
    without: Vec<String>,
}

impl LuaUserData for QueryBuilder {
    fn add_methods<M: LuaUserDataMethods<Self>>(methods: &mut M) {
        methods.add_method_mut("component", |lua, this, reg: LuaAnyUserData| {
            let r = reg.borrow::<TypeReg>()?;
            this.components.push(r.full_name.clone());
            lua.create_userdata(this.clone())
        });
        methods.add_method_mut("without", |lua, this, reg: LuaAnyUserData| {
            let r = reg.borrow::<TypeReg>()?;
            this.without.push(r.full_name.clone());
            lua.create_userdata(this.clone())
        });
        methods.add_method("build", |lua, this, ()| {
            let matches = run_query(lua, &this.components, &this.without);
            let out = lua.create_table_with_capacity(matches.len(), 0)?;
            for (idx, (entity, comps)) in matches.into_iter().enumerate() {
                let row = lua.create_table_with_capacity(1 + comps.len(), 0)?;
                row.raw_set(1i64, lua.create_userdata(entity)?)?;
                for (ci, c) in comps.into_iter().enumerate() {
                    row.raw_set((ci + 2) as i64, c.to_lua(lua)?)?;
                }
                out.raw_set((idx + 1) as i64, row)?;
            }
            Ok(out)
        });
        methods.add_method("iter", |lua, this, ()| {
            let matches = run_query(lua, &this.components, &this.without);
            let mut pos = 0usize;
            lua.create_function_mut(move |l, ()| {
                if pos >= matches.len() {
                    return Ok(LuaMultiValue::new());
                }
                let (entity, ref comps) = matches[pos];
                pos += 1;
                let mut mv = LuaMultiValue::with_capacity(1 + comps.len());
                mv.push_back(LuaValue::UserData(l.create_userdata(entity)?));
                for c in comps {
                    mv.push_back(c.to_lua(l)?);
                }
                Ok(mv)
            })
        });
    }
}

fn run_query(lua: &Lua, components: &[String], without: &[String]) -> Vec<(Entity, Vec<DynVal>)> {
    let ctx = lua.app_data_ref::<ScriptCtx>().expect("ScriptCtx");
    let world = ctx.world.lock().unwrap();
    let mut results = Vec::new();
    for (&entity, comps) in &world.entities {
        if without.iter().any(|w| comps.contains_key(w)) {
            continue;
        }
        let mut row = Vec::with_capacity(components.len());
        let mut ok = true;
        for req in components {
            if let Some(val) = comps.get(req) {
                row.push(val.clone());
            } else {
                ok = false;
                break;
            }
        }
        if ok {
            results.push((entity, row));
        }
    }
    results
}

// =================================================================================================
// Shared Mock ECS World, Observers, Exports, & Multi-Script Manager
// =================================================================================================

#[derive(Clone)]
struct ObserverEntry {
    entity: Entity,
    event_type: String,
    script_id: String,
    callback_name: String,
    component_filter: Option<Vec<String>>,
}

#[derive(Clone)]
struct QueuedObserverCall {
    script_id: String,
    callback_name: String,
    payload: DynVal,
}

#[derive(Clone)]
struct ExportedEntry {
    owner_script: String,
    callback_name: String,
}

struct EcsWorld {
    next_entity_id: u32,
    entities: BTreeMap<Entity, BTreeMap<String, DynVal>>,
    parents: BTreeMap<Entity, Entity>,
    children: BTreeMap<Entity, Vec<Entity>>,
    resources: BTreeMap<String, DynVal>,
    types: BTreeMap<String, TypeReg>,
    observers: Vec<ObserverEntry>,
    queued_events: Vec<QueuedObserverCall>,
    /// `namespace -> name -> ExportedEntry`
    exports: BTreeMap<String, BTreeMap<String, ExportedEntry>>,
    /// `full_name ("ns.name") -> (owner_script, ScriptNamedSet)`
    system_sets: BTreeMap<String, (String, ScriptNamedSet)>,
    /// Which script is currently executing (for self-call export rejection).
    running_script: Option<String>,
    /// Live script VMs (for cross-script export invocation) keyed by script_id.
    script_vms: BTreeMap<String, Lua>,
}

impl EcsWorld {
    fn new_with_defaults() -> Self {
        let mut w = Self {
            next_entity_id: 1,
            entities: BTreeMap::new(),
            parents: BTreeMap::new(),
            children: BTreeMap::new(),
            resources: BTreeMap::new(),
            types: BTreeMap::new(),
            observers: Vec::new(),
            queued_events: Vec::new(),
            exports: BTreeMap::new(),
            system_sets: BTreeMap::new(),
            running_script: None,
            script_vms: BTreeMap::new(),
        };

        let builtins = [
            (
                "test_utils::test_data::TestComponent",
                "TestComponent",
                "test_utils",
                false,
            ),
            (
                "test_utils::test_data::CompWithFromWorldAndComponentData",
                "CompWithFromWorldAndComponentData",
                "test_utils",
                false,
            ),
            (
                "test_utils::test_data::CompWithDefaultAndComponentData",
                "CompWithDefaultAndComponentData",
                "test_utils",
                false,
            ),
            (
                "test_utils::test_data::TestResource",
                "TestResource",
                "test_utils",
                false,
            ),
            (
                "test_utils::test_data::TestResourceWithVariousFields",
                "TestResourceWithVariousFields",
                "test_utils",
                false,
            ),
            (
                "test_utils::test_data::SimpleStruct",
                "SimpleStruct",
                "test_utils",
                false,
            ),
            (
                "test_utils::test_data::SimpleTupleStruct",
                "SimpleTupleStruct",
                "test_utils",
                false,
            ),
            (
                "bevy_transform::components::transform::Transform",
                "Transform",
                "bevy_transform",
                false,
            ),
            ("bevy_ecs::lifecycle::AddEvent", "AddEvent", "ecs", true),
        ];
        for (full, short, ns, is_rust_event) in builtins {
            w.types.insert(
                full.to_owned(),
                TypeReg {
                    full_name: full.to_owned(),
                    short_name: short.to_owned(),
                    namespace: ns.to_owned(),
                    is_rust_event,
                },
            );
        }

        // Seed entity 1 with `TestComponent`.
        let e1 = w.spawn();
        let mut tc = BTreeMap::new();
        tc.insert(
            "strings".to_owned(),
            DynVal::VecStr(Arc::new(Mutex::new(vec!["Initial".to_owned()]))),
        );
        w.entities.get_mut(&e1).unwrap().insert(
            "test_utils::test_data::TestComponent".to_owned(),
            DynVal::Struct(Arc::new(Mutex::new(tc))),
        );

        // Seed entity 2 with `CompWithFromWorldAndComponentData`.
        let e2 = w.spawn();
        w.entities.get_mut(&e2).unwrap().insert(
            "test_utils::test_data::CompWithFromWorldAndComponentData".to_owned(),
            DynVal::Tuple(Arc::new(Mutex::new(vec![DynVal::Str(
                "Default".to_owned(),
            )]))),
        );

        // Seed `TestResource`.
        let mut tr = BTreeMap::new();
        tr.insert(
            "bytes".to_owned(),
            DynVal::VecInt(Arc::new(Mutex::new(vec![0, 1]))),
        );
        w.resources.insert(
            "test_utils::test_data::TestResource".to_owned(),
            DynVal::Struct(Arc::new(Mutex::new(tr))),
        );

        // Seed `TestResourceWithVariousFields`.
        let mut vf = BTreeMap::new();
        vf.insert("string".to_owned(), DynVal::Str(String::new()));
        vf.insert("bool".to_owned(), DynVal::Bool(false));
        vf.insert("int".to_owned(), DynVal::Int(0));
        vf.insert("float".to_owned(), DynVal::Float(0.0));
        vf.insert(
            "vec_usize".to_owned(),
            DynVal::VecInt(Arc::new(Mutex::new(vec![1, 2, 3, 4, 5]))),
        );
        let mut sm = BTreeMap::new();
        sm.insert("foo".to_owned(), "bar".to_owned());
        vf.insert(
            "string_map".to_owned(),
            DynVal::StrMap(Arc::new(Mutex::new(sm))),
        );
        vf.insert(
            "string_set".to_owned(),
            DynVal::StrSet(Arc::new(Mutex::new(BTreeSet::new()))),
        );
        let mut stm = BTreeMap::new();
        stm.insert("foo".to_owned(), "bar".to_owned());
        vf.insert(
            "simple_type_map".to_owned(),
            DynVal::SimpleMap(Arc::new(Mutex::new(stm))),
        );
        w.resources.insert(
            "test_utils::test_data::TestResourceWithVariousFields".to_owned(),
            DynVal::Struct(Arc::new(Mutex::new(vf))),
        );

        w
    }

    fn spawn(&mut self) -> Entity {
        let e = Entity {
            index: self.next_entity_id,
            generation: 1,
        };
        self.next_entity_id += 1;
        self.entities.insert(e, BTreeMap::new());
        e
    }

    fn despawn(&mut self, e: Entity) {
        self.entities.remove(&e);
        if let Some(p) = self.parents.remove(&e) {
            if let Some(ch) = self.children.get_mut(&p) {
                ch.retain(|&c| c != e);
            }
        }
        if let Some(ch) = self.children.remove(&e) {
            for c in ch {
                self.parents.remove(&c);
            }
        }
        self.observers.retain(|o| o.entity != e);
    }

    fn despawn_recursive(&mut self, e: Entity) {
        let ch = self.children.get(&e).cloned().unwrap_or_default();
        for c in ch {
            self.despawn_recursive(c);
        }
        self.despawn(e);
    }

    fn unload_script_exports(&mut self, script_id: &str) {
        for map in self.exports.values_mut() {
            map.retain(|_, entry| entry.owner_script != script_id);
        }
        self.exports.retain(|_, map| !map.is_empty());
        self.system_sets.retain(|_, (owner, _)| owner != script_id);
        self.observers.retain(|o| o.script_id != script_id);
    }

    fn default_component_value(&self, full_name: &str) -> DynVal {
        match full_name {
            "test_utils::test_data::CompWithFromWorldAndComponentData"
            | "test_utils::test_data::CompWithDefaultAndComponentData" => DynVal::Tuple(Arc::new(
                Mutex::new(vec![DynVal::Str("Default".to_owned())]),
            )),
            "test_utils::test_data::TestComponent" => {
                let mut m = BTreeMap::new();
                m.insert(
                    "strings".to_owned(),
                    DynVal::VecStr(Arc::new(Mutex::new(vec!["Initial".to_owned()]))),
                );
                DynVal::Struct(Arc::new(Mutex::new(m)))
            }
            _ => {
                let mut m = BTreeMap::new();
                m.insert("data".to_owned(), DynVal::Nil);
                DynVal::Struct(Arc::new(Mutex::new(m)))
            }
        }
    }

    fn hash_state(&self, h: &mut Sha256) {
        h.update(format!("W:next={};", self.next_entity_id).as_bytes());
        for (e, comps) in &self.entities {
            h.update(format!("E{}v{}{{", e.index, e.generation).as_bytes());
            for (k, v) in comps {
                h.update(format!("{}:{k}=", k.len()).as_bytes());
                v.hash_into(h);
                h.update(b",");
            }
            h.update(b"}");
        }
        h.update(b"R{");
        for (k, v) in &self.resources {
            h.update(format!("{}:{k}=", k.len()).as_bytes());
            v.hash_into(h);
            h.update(b",");
        }
        h.update(b"}");
    }
}

struct ScriptCtx {
    script_id: String,
    world: Arc<Mutex<EcsWorld>>,
    callbacks: Mutex<BTreeMap<String, LuaRegistryKey>>,
}

fn construct_type(lua: &Lua, full_name: &str, spec: LuaTable) -> LuaResult<LuaValue> {
    match full_name {
        "test_utils::test_data::SimpleStruct" => {
            let foo_val: i64 = spec.get::<_, Option<i64>>("foo")?.unwrap_or(0);
            let mut m = BTreeMap::new();
            m.insert("foo".to_owned(), DynVal::Int(foo_val));
            Ok(LuaValue::UserData(
                lua.create_userdata(ReflectStruct(Arc::new(Mutex::new(m))))?,
            ))
        }
        "test_utils::test_data::SimpleTupleStruct" => {
            let first: LuaValue = match spec.raw_get::<i64, LuaValue>(1)? {
                LuaValue::Nil => spec.raw_get::<&str, LuaValue>("1")?,
                v => v,
            };
            let v = if first.is_nil() {
                DynVal::Int(0)
            } else {
                DynVal::from_lua(first)?
            };
            Ok(LuaValue::UserData(lua.create_userdata(ReflectTuple(
                Arc::new(Mutex::new(vec![v])),
            ))?))
        }
        other => Err(LuaError::runtime(format!("cannot construct type {other}"))),
    }
}

fn make_bms_lua(
    script_id: &str,
    world: Arc<Mutex<EcsWorld>>,
    hash: [u64; 2],
    gc_stress: GcStress,
) -> LuaResult<Lua> {
    let keys = Keys {
        hash,
        random: RANDOM_SEED,
    };
    let lua = Lua::new_with_limits_and_keys(BMS_LIMITS, keys)?;
    lua.set_gc_stress(gc_stress);
    lua.set_app_data(ScriptCtx {
        script_id: script_id.to_owned(),
        world: Arc::clone(&world),
        callbacks: Mutex::new(BTreeMap::new()),
    });

    // `register_callback(name, fn)`
    lua.globals().set(
        "register_callback",
        lua.create_function(|lua, (name, cb): (String, LuaFunction)| {
            let key = lua.create_registry_value(cb)?;
            let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
            ctx.callbacks.lock().unwrap().insert(name, key);
            Ok(())
        })?,
    )?;

    // `export_namespace(ns, export_name, callback_name)`
    lua.globals().set(
        "export_namespace",
        lua.create_function(|lua, (ns, name, cb_name): (String, String, String)| {
            if !ns.starts_with("script.") {
                return Err(LuaError::runtime(format!(
                    "export namespace '{ns}' must start with 'script.'"
                )));
            }
            let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
            let mut w = ctx.world.lock().unwrap();
            let ns_map = w.exports.entry(ns.clone()).or_default();
            if let Some(existing) = ns_map.get(&name) {
                if existing.owner_script != ctx.script_id {
                    return Err(LuaError::runtime(format!(
                        "'{ns}.{name}' is already exported by script '{}'",
                        existing.owner_script
                    )));
                }
            }
            ns_map.insert(
                name,
                ExportedEntry {
                    owner_script: ctx.script_id.clone(),
                    callback_name: cb_name,
                },
            );
            Ok(())
        })?,
    )?;

    // `import_namespace(ns)`
    lua.globals().set(
        "import_namespace",
        lua.create_function(|lua, ns: String| build_namespace(lua, &ns))?,
    )?;

    // `assert_throws(fn, needle)` BMS test helper.
    lua.load(
        r#"
        function assert_throws(fn, expected)
            local ok, err = pcall(fn)
            assert(not ok, "expected function to throw an error containing '" .. tostring(expected) .. "'")
            if expected then
                assert(string.find(tostring(err), expected, 1, true),
                    "expected error containing '" .. tostring(expected) .. "', got: " .. tostring(err))
            end
        end
        "#,
    )
    .exec()?;

    Ok(lua)
}

fn build_namespace(lua: &Lua, ns: &str) -> LuaResult<LuaTable> {
    match ns {
        "math" => build_math_ns(lua),
        "bms" => build_bms_ns(lua),
        "ecs" => build_ecs_ns(lua),
        "test_utils" => build_test_utils_ns(lua),
        other => build_dynamic_script_ns(lua, other),
    }
}

fn build_math_ns(lua: &Lua) -> LuaResult<LuaTable> {
    let ns = lua.create_table()?;
    let vec3 = lua.create_table()?;
    vec3.set(
        "new",
        lua.create_function(|lua, (x, y, z): (f64, f64, f64)| {
            lua.create_userdata(Vec3 { x, y, z })
        })?,
    )?;
    ns.set("Vec3", vec3)?;

    let quat = lua.create_table()?;
    quat.set(
        "identity",
        lua.create_function(|lua, ()| {
            lua.create_userdata(Quat {
                x: 0.0,
                y: 0.0,
                z: 0.0,
                w: 1.0,
            })
        })?,
    )?;
    ns.set("Quat", quat)?;
    Ok(ns)
}

fn build_ecs_ns(lua: &Lua) -> LuaResult<LuaTable> {
    let ns = lua.create_table()?;
    let add_evt = lua.create_userdata(TypeReg {
        full_name: "bevy_ecs::lifecycle::AddEvent".to_owned(),
        short_name: "AddEvent".to_owned(),
        namespace: "ecs".to_owned(),
        is_rust_event: true,
    })?;
    ns.set("AddEvent", add_evt)?;
    Ok(ns)
}

fn build_test_utils_ns(lua: &Lua) -> LuaResult<LuaTable> {
    let ns = lua.create_table()?;
    let simple_type = lua.create_table()?;
    simple_type.set(
        "new",
        lua.create_function(|lua, spec: LuaTable| {
            let inner: String = spec.get("inner")?;
            lua.create_userdata(SimpleType { inner })
        })?,
    )?;
    ns.set("SimpleType", simple_type)?;

    let simple_struct = lua.create_table()?;
    simple_struct.set(
        "new",
        lua.create_function(|lua, spec: LuaTable| {
            construct_type(lua, "test_utils::test_data::SimpleStruct", spec)
        })?,
    )?;
    ns.set("SimpleStruct", simple_struct)?;

    let simple_tuple = lua.create_table()?;
    simple_tuple.set(
        "new",
        lua.create_function(|lua, spec: LuaTable| {
            construct_type(lua, "test_utils::test_data::SimpleTupleStruct", spec)
        })?,
    )?;
    ns.set("SimpleTupleStruct", simple_tuple)?;

    let test_comp = lua.create_table()?;
    test_comp.set(
        "new",
        lua.create_function(|lua, spec: LuaTable| {
            let mut strings = Vec::new();
            if let Ok(LuaValue::Table(st)) = spec.get::<_, LuaValue>("strings") {
                for s in st.sequence_values::<String>() {
                    strings.push(s?);
                }
            }
            let mut m = BTreeMap::new();
            m.insert(
                "strings".to_owned(),
                DynVal::VecStr(Arc::new(Mutex::new(strings))),
            );
            lua.create_userdata(ReflectStruct(Arc::new(Mutex::new(m))))
        })?,
    )?;
    ns.set("TestComponent", test_comp)?;

    ns.set(
        "global_hello_world",
        lua.create_function(|_, ()| Ok("hi!".to_owned()))?,
    )?;
    ns.set(
        "_entity_from_index",
        lua.create_function(|lua, idx: u32| {
            lua.create_userdata(Entity {
                index: idx,
                generation: 1,
            })
        })?,
    )?;
    ns.set(
        "into_script_function",
        lua.create_function(|lua, f: LuaFunction| {
            let key = Arc::new(lua.create_registry_value(f)?);
            lua.create_function(move |l, args: LuaMultiValue| {
                let func: LuaFunction = l.registry_value(&key)?;
                func.call::<LuaMultiValue>(args)
            })
        })?,
    )?;
    ns.set(
        "make_hashmap",
        lua.create_function(|lua, tbl: LuaTable| {
            let out = lua.create_table()?;
            for pair in tbl.pairs::<LuaValue, LuaValue>() {
                let (k, v) = pair?;
                out.raw_set(k, v)?;
            }
            Ok(out)
        })?,
    )?;
    ns.set(
        "make_vec_i64",
        lua.create_function(|lua, tbl: LuaTable| {
            let items: Vec<i64> = tbl.sequence_values::<i64>().collect::<LuaResult<_>>()?;
            lua.create_sequence_from(items)
        })?,
    )?;
    ns.set(
        "make_vec_string",
        lua.create_function(|lua, tbl: LuaTable| {
            let items: Vec<String> = tbl.sequence_values::<String>().collect::<LuaResult<_>>()?;
            lua.create_sequence_from(items)
        })?,
    )?;
    ns.set(
        "make_vec_entity",
        lua.create_function(|lua, tbl: LuaTable| {
            let mut entities = Vec::new();
            for item in tbl.sequence_values::<LuaAnyUserData>() {
                let ud = item?;
                entities.push(*ud.borrow::<Entity>()?);
            }
            let out = lua.create_table_with_capacity(entities.len(), 0)?;
            for (i, e) in entities.into_iter().enumerate() {
                out.raw_set((i + 1) as i64, lua.create_userdata(e)?)?;
            }
            Ok(out)
        })?,
    )?;
    Ok(ns)
}

fn build_bms_ns(lua: &Lua) -> LuaResult<LuaTable> {
    let ns = lua.create_table()?;
    let world = lua.create_table()?;

    world.set(
        "spawn",
        lua.create_function(|lua, ()| {
            let e = {
                let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
                let mut w = ctx.world.lock().unwrap();
                w.spawn()
            };
            lua.create_userdata(e)
        })?,
    )?;
    world.set(
        "has_entity",
        lua.create_function(|lua, ud: LuaAnyUserData| {
            let e = *ud.borrow::<Entity>()?;
            let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
            let w = ctx.world.lock().unwrap();
            Ok(w.entities.contains_key(&e))
        })?,
    )?;
    world.set(
        "despawn",
        lua.create_function(|lua, ud: LuaAnyUserData| {
            let e = *ud.borrow::<Entity>()?;
            let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
            ctx.world.lock().unwrap().despawn(e);
            Ok(())
        })?,
    )?;
    world.set(
        "despawn_recursive",
        lua.create_function(|lua, ud: LuaAnyUserData| {
            let e = *ud.borrow::<Entity>()?;
            let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
            ctx.world.lock().unwrap().despawn_recursive(e);
            Ok(())
        })?,
    )?;
    world.set(
        "push_children",
        lua.create_function(|lua, (parent_ud, list): (LuaAnyUserData, LuaTable)| {
            let parent = *parent_ud.borrow::<Entity>()?;
            let mut kids = Vec::new();
            for item in list.sequence_values::<LuaAnyUserData>() {
                kids.push(*item?.borrow::<Entity>()?);
            }
            let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
            let mut w = ctx.world.lock().unwrap();
            for &c in &kids {
                w.parents.insert(c, parent);
            }
            w.children.entry(parent).or_default().extend(kids);
            Ok(())
        })?,
    )?;
    world.set(
        "insert_children",
        lua.create_function(
            |lua, (parent_ud, index, list): (LuaAnyUserData, usize, LuaTable)| {
                let parent = *parent_ud.borrow::<Entity>()?;
                let mut kids = Vec::new();
                for item in list.sequence_values::<LuaAnyUserData>() {
                    kids.push(*item?.borrow::<Entity>()?);
                }
                let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
                let mut w = ctx.world.lock().unwrap();
                for &c in &kids {
                    w.parents.insert(c, parent);
                }
                let entry = w.children.entry(parent).or_default();
                let pos = index.saturating_sub(1).min(entry.len());
                for (offset, c) in kids.into_iter().enumerate() {
                    entry.insert(pos + offset, c);
                }
                Ok(())
            },
        )?,
    )?;
    world.set(
        "get_children",
        lua.create_function(|lua, parent_ud: LuaAnyUserData| {
            let parent = *parent_ud.borrow::<Entity>()?;
            let kids = {
                let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
                let w = ctx.world.lock().unwrap();
                w.children.get(&parent).cloned().unwrap_or_default()
            };
            let out = lua.create_table_with_capacity(kids.len(), 0)?;
            for (i, c) in kids.into_iter().enumerate() {
                out.raw_set((i + 1) as i64, lua.create_userdata(c)?)?;
            }
            Ok(out)
        })?,
    )?;
    world.set(
        "get_parent",
        lua.create_function(|lua, child_ud: LuaAnyUserData| {
            let child = *child_ud.borrow::<Entity>()?;
            let parent = {
                let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
                let w = ctx.world.lock().unwrap();
                w.parents.get(&child).copied()
            };
            match parent {
                Some(p) => Ok(LuaValue::UserData(lua.create_userdata(p)?)),
                None => Ok(LuaValue::Nil),
            }
        })?,
    )?;
    world.set(
        "get_type_by_name",
        lua.create_function(|lua, full_name: String| {
            let reg = {
                let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
                let w = ctx.world.lock().unwrap();
                w.types.get(&full_name).cloned()
            };
            match reg {
                Some(r) => Ok(LuaValue::UserData(lua.create_userdata(r)?)),
                None => Ok(LuaValue::Nil),
            }
        })?,
    )?;
    world.set(
        "_get_entity_with_test_component",
        lua.create_function(|lua, short_name: String| {
            let full = format!("test_utils::test_data::{short_name}");
            let found = {
                let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
                let w = ctx.world.lock().unwrap();
                w.entities
                    .iter()
                    .find(|(_, comps)| comps.contains_key(&full))
                    .map(|(&e, _)| e)
            };
            match found {
                Some(e) => Ok(LuaValue::UserData(lua.create_userdata(e)?)),
                None => Ok(LuaValue::Nil),
            }
        })?,
    )?;
    world.set(
        "get_component",
        lua.create_function(|lua, (ent_ud, ty_ud): (LuaAnyUserData, LuaAnyUserData)| {
            let e = *ent_ud.borrow::<Entity>()?;
            let ty = ty_ud.borrow::<TypeReg>()?.full_name.clone();
            let val = {
                let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
                let w = ctx.world.lock().unwrap();
                w.entities.get(&e).and_then(|c| c.get(&ty)).cloned()
            };
            match val {
                Some(v) => v.to_lua(lua),
                None => Ok(LuaValue::Nil),
            }
        })?,
    )?;
    world.set(
        "has_component",
        lua.create_function(|lua, (ent_ud, ty_ud): (LuaAnyUserData, LuaAnyUserData)| {
            let e = *ent_ud.borrow::<Entity>()?;
            let ty = ty_ud.borrow::<TypeReg>()?.full_name.clone();
            let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
            let w = ctx.world.lock().unwrap();
            Ok(w.entities.get(&e).is_some_and(|c| c.contains_key(&ty)))
        })?,
    )?;
    world.set(
        "insert_component",
        lua.create_function(
            |lua, (ent_ud, ty_ud, val): (LuaAnyUserData, LuaAnyUserData, LuaValue)| {
                let e = *ent_ud.borrow::<Entity>()?;
                let ty = ty_ud.borrow::<TypeReg>()?.full_name.clone();
                let dyn_v = DynVal::from_lua(val)?;
                let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
                let mut w = ctx.world.lock().unwrap();
                if let Some(comps) = w.entities.get_mut(&e) {
                    comps.insert(ty.clone(), dyn_v);
                }
                queue_add_component_observers(&mut w, e, &ty);
                Ok(())
            },
        )?,
    )?;
    world.set(
        "add_default_component",
        lua.create_function(|lua, (ent_ud, ty_ud): (LuaAnyUserData, LuaAnyUserData)| {
            let e = *ent_ud.borrow::<Entity>()?;
            let ty = ty_ud.borrow::<TypeReg>()?.full_name.clone();
            let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
            let mut w = ctx.world.lock().unwrap();
            let def = w.default_component_value(&ty);
            if let Some(comps) = w.entities.get_mut(&e) {
                comps.insert(ty.clone(), def);
            }
            queue_add_component_observers(&mut w, e, &ty);
            Ok(())
        })?,
    )?;
    world.set(
        "remove_component",
        lua.create_function(|lua, (ent_ud, ty_ud): (LuaAnyUserData, LuaAnyUserData)| {
            let e = *ent_ud.borrow::<Entity>()?;
            let ty = ty_ud.borrow::<TypeReg>()?.full_name.clone();
            let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
            let mut w = ctx.world.lock().unwrap();
            if let Some(comps) = w.entities.get_mut(&e) {
                comps.remove(&ty);
            }
            Ok(())
        })?,
    )?;
    world.set(
        "get_resource",
        lua.create_function(|lua, ty_ud: LuaAnyUserData| {
            let ty = ty_ud.borrow::<TypeReg>()?.full_name.clone();
            let val = {
                let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
                let w = ctx.world.lock().unwrap();
                w.resources.get(&ty).cloned()
            };
            match val {
                Some(v) => v.to_lua(lua),
                None => Ok(LuaValue::Nil),
            }
        })?,
    )?;
    world.set(
        "has_resource",
        lua.create_function(|lua, ty_ud: LuaAnyUserData| {
            let ty = ty_ud.borrow::<TypeReg>()?.full_name.clone();
            let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
            let w = ctx.world.lock().unwrap();
            Ok(w.resources.contains_key(&ty))
        })?,
    )?;
    world.set(
        "remove_resource",
        lua.create_function(|lua, ty_ud: LuaAnyUserData| {
            let ty = ty_ud.borrow::<TypeReg>()?.full_name.clone();
            let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
            ctx.world.lock().unwrap().resources.remove(&ty);
            Ok(())
        })?,
    )?;
    world.set(
        "query",
        lua.create_function(|lua, ()| {
            lua.create_userdata(QueryBuilder {
                components: Vec::new(),
                without: Vec::new(),
            })
        })?,
    )?;
    world.set(
        "register_new_component",
        lua.create_function(|lua, (ns_name, short): (String, String)| {
            let reg = {
                let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
                let mut w = ctx.world.lock().unwrap();
                if w.exports
                    .get(&ns_name)
                    .is_some_and(|m| m.contains_key(&short))
                {
                    return Err(LuaError::runtime(format!(
                        "'{ns_name}.{short}' is already exported as a function"
                    )));
                }
                let full = format!("{ns_name}::{short}");
                let reg = TypeReg {
                    full_name: full.clone(),
                    short_name: short,
                    namespace: ns_name,
                    is_rust_event: false,
                };
                w.types.entry(full).or_insert_with(|| reg.clone()).clone()
            };
            lua.create_userdata(reg)
        })?,
    )?;
    world.set(
        "register_new_event",
        lua.create_function(
            |lua, (ns_name, short, _allow): (String, String, Option<bool>)| {
                let reg = {
                    let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
                    let mut w = ctx.world.lock().unwrap();
                    let full = format!("{ns_name}::{short}");
                    let reg = TypeReg {
                        full_name: full.clone(),
                        short_name: short,
                        namespace: ns_name,
                        is_rust_event: false,
                    };
                    w.types.entry(full).or_insert_with(|| reg.clone()).clone()
                };
                lua.create_userdata(reg)
            },
        )?,
    )?;
    world.set(
        "register_new_system_set",
        lua.create_function(|lua, (ns_name, short): (String, String)| {
            let set = {
                let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
                let mut w = ctx.world.lock().unwrap();
                let full = format!("{ns_name}.{short}");
                let set = ScriptNamedSet {
                    full_name: full.clone(),
                };
                w.system_sets
                    .insert(full, (ctx.script_id.clone(), set.clone()));
                set
            };
            lua.create_userdata(set)
        })?,
    )?;
    world.set(
        "get_system_set_by_name",
        lua.create_function(|lua, full: String| {
            let found = {
                let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
                let w = ctx.world.lock().unwrap();
                w.system_sets.get(&full).map(|(_, s)| s.clone())
            };
            match found {
                Some(s) => Ok(LuaValue::UserData(lua.create_userdata(s)?)),
                None => Ok(LuaValue::Nil),
            }
        })?,
    )?;
    world.set(
        "add_observer",
        lua.create_function(
            |lua, (evt_ud, cb_name, filter): (LuaAnyUserData, String, Option<LuaTable>)| {
                let evt_ty = evt_ud.borrow::<TypeReg>()?.full_name.clone();
                let comp_filter = match filter {
                    Some(tbl) => {
                        let mut list = Vec::new();
                        for item in tbl.sequence_values::<LuaAnyUserData>() {
                            list.push(item?.borrow::<TypeReg>()?.full_name.clone());
                        }
                        Some(list)
                    }
                    None => None,
                };
                let obs_ent = {
                    let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
                    let mut w = ctx.world.lock().unwrap();
                    let ent = w.spawn();
                    w.observers.push(ObserverEntry {
                        entity: ent,
                        event_type: evt_ty,
                        script_id: ctx.script_id.clone(),
                        callback_name: cb_name,
                        component_filter: comp_filter,
                    });
                    ent
                };
                lua.create_userdata(obs_ent)
            },
        )?,
    )?;
    world.set(
        "trigger_event",
        lua.create_function(
            |lua, (evt_ud, payload): (LuaAnyUserData, Option<LuaValue>)| {
                let evt = evt_ud.borrow::<TypeReg>()?.clone();
                if evt.is_rust_event && payload.is_none() {
                    return Err(LuaError::runtime(format!(
                        "Rust event '{}' needs an event value",
                        evt.short_name
                    )));
                }
                let dyn_payload = match payload {
                    Some(v) => DynVal::from_lua(v)?,
                    None => DynVal::Nil,
                };
                let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
                let mut w = ctx.world.lock().unwrap();
                let matching: Vec<(String, String)> = w
                    .observers
                    .iter()
                    .filter(|o| o.event_type == evt.full_name)
                    .map(|o| (o.script_id.clone(), o.callback_name.clone()))
                    .collect();
                for (sid, cb) in matching {
                    w.queued_events.push(QueuedObserverCall {
                        script_id: sid,
                        callback_name: cb,
                        payload: dyn_payload.clone(),
                    });
                }
                Ok(())
            },
        )?,
    )?;

    ns.set("world", world)?;

    // `DynamicComponent.new({ data = ... })`
    let dyn_comp = lua.create_table()?;
    dyn_comp.set(
        "new",
        lua.create_function(|lua, spec: LuaTable| {
            let data = DynVal::from_lua(spec.get::<_, LuaValue>("data")?)?;
            let mut m = BTreeMap::new();
            m.insert("data".to_owned(), data);
            lua.create_userdata(ReflectStruct(Arc::new(Mutex::new(m))))
        })?,
    )?;
    ns.set("DynamicComponent", dyn_comp)?;

    // `bms.construct(type_reg, spec)`
    ns.set(
        "construct",
        lua.create_function(|lua, (ty_ud, spec): (LuaAnyUserData, LuaTable)| {
            let full = ty_ud.borrow::<TypeReg>()?.full_name.clone();
            construct_type(lua, &full, spec)
        })?,
    )?;

    // `bms.ScriptTypeRegistration` (rejects `.new` lookup cleanly)
    let str_reg = lua.create_table()?;
    let str_reg_mt = lua.create_table()?;
    str_reg_mt.raw_set(
        "__index",
        lua.create_function(|_, (_t, key): (LuaTable, String)| -> LuaResult<LuaValue> {
            Err(LuaError::runtime(format!(
                "ScriptTypeRegistration does not expose '{key}'"
            )))
        })?,
    )?;
    str_reg.set_metatable(Some(str_reg_mt))?;
    ns.set("ScriptTypeRegistration", str_reg)?;

    // `bms.pack_args(...)` and `bms.unpack_args(tbl)`
    ns.set(
        "pack_args",
        lua.create_function(|lua, args: LuaMultiValue| {
            let tbl = lua.create_table_with_capacity(args.len(), 0)?;
            for (i, v) in args.into_iter().enumerate() {
                tbl.raw_set((i + 1) as i64, v)?;
            }
            Ok(tbl)
        })?,
    )?;
    ns.set(
        "unpack_args",
        lua.create_function(|_, tbl: LuaTable| {
            let mut mv = LuaMultiValue::new();
            for item in tbl.sequence_values::<LuaValue>() {
                mv.push_back(item?);
            }
            Ok(mv)
        })?,
    )?;

    Ok(ns)
}

fn build_dynamic_script_ns(lua: &Lua, ns_name: &str) -> LuaResult<LuaTable> {
    let (exported_names, sets) = {
        let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
        let w = ctx.world.lock().unwrap();
        let ex: Vec<String> = w
            .exports
            .get(ns_name)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        let prefix = format!("{ns_name}.");
        let ss: Vec<(String, ScriptNamedSet)> = w
            .system_sets
            .iter()
            .filter_map(|(k, (_, v))| {
                k.strip_prefix(&prefix)
                    .map(|short| (short.to_owned(), v.clone()))
            })
            .collect();
        if ex.is_empty() && ss.is_empty() {
            let suggestions: Vec<String> = w.exports.keys().cloned().collect();
            let hint = if suggestions.is_empty() {
                String::new()
            } else {
                format!(" (available: {})", suggestions.join(", "))
            };
            return Err(LuaError::runtime(format!(
                "namespace '{ns_name}' does not exist{hint}"
            )));
        }
        (ex, ss)
    };

    let tbl = lua.create_table()?;
    for name in exported_names {
        let ns_owned = ns_name.to_owned();
        let name_owned = name.clone();
        // Lookup happens dynamically by path on every call so hot-reload invalidates & re-binds transparently!
        let proxy = lua.create_function(move |caller_lua, args: LuaMultiValue| {
            let (owner_vm, cb_name) = {
                let ctx = caller_lua.app_data_ref::<ScriptCtx>().expect("ctx");
                let w = ctx.world.lock().unwrap();
                let Some(entry) = w.exports.get(&ns_owned).and_then(|m| m.get(&name_owned)) else {
                    return Err(LuaError::runtime(format!(
                        "exported function '{ns_owned}.{name_owned}' does not exist (anymore)"
                    )));
                };
                if w.running_script.as_deref() == Some(entry.owner_script.as_str()) {
                    return Err(LuaError::runtime(format!(
                        "script '{}' is currently running and cannot be re-entered via export",
                        entry.owner_script
                    )));
                }
                let Some(vm) = w.script_vms.get(&entry.owner_script).cloned() else {
                    return Err(LuaError::runtime(format!(
                        "exported function '{ns_owned}.{name_owned}' does not exist (anymore)"
                    )));
                };
                (vm, entry.callback_name.clone())
            };
            // Convert arguments via DynVal across isolated script VMs.
            let dyn_args: Vec<DynVal> = args
                .into_iter()
                .map(DynVal::from_lua)
                .collect::<LuaResult<_>>()?;
            let mut callee_args = LuaMultiValue::with_capacity(dyn_args.len());
            for a in dyn_args {
                callee_args.push_back(a.to_lua(&owner_vm)?);
            }
            let callee_fn = resolve_script_callback(&owner_vm, &cb_name)?;
            let results: LuaMultiValue = callee_fn.call(callee_args)?;
            let mut out = LuaMultiValue::with_capacity(results.len());
            for r in results {
                out.push_back(DynVal::from_lua(r)?.to_lua(caller_lua)?);
            }
            Ok(out)
        })?;
        tbl.raw_set(name, proxy)?;
    }
    for (short, set) in sets {
        tbl.raw_set(short, lua.create_userdata(set)?)?;
    }
    Ok(tbl)
}

fn queue_add_component_observers(w: &mut EcsWorld, entity: Entity, comp_full: &str) {
    let matches: Vec<(String, String)> = w
        .observers
        .iter()
        .filter(|o| {
            o.event_type == "bevy_ecs::lifecycle::AddEvent"
                && o.component_filter
                    .as_ref()
                    .is_none_or(|f| f.iter().any(|c| c == comp_full))
        })
        .map(|o| (o.script_id.clone(), o.callback_name.clone()))
        .collect();
    for (sid, cb) in matches {
        let mut evt = BTreeMap::new();
        evt.insert("entity".to_owned(), DynVal::Entity(entity));
        w.queued_events.push(QueuedObserverCall {
            script_id: sid,
            callback_name: cb,
            payload: DynVal::Struct(Arc::new(Mutex::new(evt))),
        });
    }
}

fn resolve_script_callback(lua: &Lua, name: &str) -> LuaResult<LuaFunction> {
    let maybe_reg = {
        let ctx = lua.app_data_ref::<ScriptCtx>().expect("ctx");
        let map = ctx.callbacks.lock().unwrap();
        map.get(name).map(|k| lua.registry_value::<LuaFunction>(k))
    };
    if let Some(res) = maybe_reg {
        return res;
    }
    lua.globals().get::<_, LuaFunction>(name)
}

fn flush_queued_observers(world: &Arc<Mutex<EcsWorld>>, fuel: &mut u64) -> LuaResult<()> {
    loop {
        let batch = {
            let mut w = world.lock().unwrap();
            if w.queued_events.is_empty() {
                break;
            }
            std::mem::take(&mut w.queued_events)
        };
        for ev in batch {
            let vm = {
                let w = world.lock().unwrap();
                w.script_vms.get(&ev.script_id).cloned()
            };
            let Some(vm) = vm else { continue };
            let cb = resolve_script_callback(&vm, &ev.callback_name)?;
            let arg = ev.payload.to_lua(&vm)?;
            {
                world.lock().unwrap().running_script = Some(ev.script_id.clone());
            }
            vm.begin_tick();
            let before = vm.tick_fuel_left();
            let res: LuaResult<()> = cb.call(arg);
            *fuel = fuel.saturating_add(before.saturating_sub(vm.tick_fuel_left()));
            {
                world.lock().unwrap().running_script = None;
            }
            res?;
        }
    }
    Ok(())
}

// =================================================================================================
// Running All 50 Vendored Upstream `bevy_mod_scripting` Scripts + Multi-Script `Send` ECS Simulation
// =================================================================================================

/// Single-script upstream BMS fixtures (all 45 standalone scripts).
const STANDALONE_BMS_SCRIPTS: &[&str] = &[
    "add/vec3.lua",
    "sub/vec3.lua",
    "mul/vec3.lua",
    "div/vec3.lua",
    "mod/vec3.lua",
    "unm/vec3.lua",
    "eq/vec3.lua",
    "push/vec.lua",
    "pop/vec.lua",
    "insert/vec.lua",
    "remove/vec.lua",
    "clear/vec.lua",
    "len/vec.lua",
    "set/set_primitives_works.lua",
    "hashmap/can_pass_and_return_hashmap.lua",
    "map_get/can_get_hashmap_value.lua",
    "construct/construct_struct.lua",
    "new_constructor/new_struct.lua",
    "vec_order/vec_order_preserved.lua",
    "vec_order/vec_order_entities.lua",
    "get_component/component_with_component_data.lua",
    "has_component/with_component_data.lua",
    "insert_component/component_no_default_or_from_world_data_inserts.lua",
    "remove_component/with_component_data_removes_component.lua",
    "get_resource/with_resource_data_returns_resource.lua",
    "has_resource/existing_with_resource_data.lua",
    "remove_resource/with_resource_data_removes_resource.lua",
    "despawn/despawns_only_root.lua",
    "despawn_recursive/despawns_recursively.lua",
    "get_parent/has_parent_returns_it.lua",
    "get_children/has_children_returns_them.lua",
    "push_children/adds_children_to_existing_enttity.lua",
    "insert_children/adds_children_at_correct_index.lua",
    "query/empty_query_returns_nothing.lua",
    "query/query_returns_all_entities_matching.lua",
    "query/query_can_access_components.lua",
    "query/dynamic_component_query.lua",
    "register_new_component/new_component_can_be_set.lua",
    "register_new_event/script_events_reach_matching_observers.lua",
    "trigger_event/dispatches_rust_and_script_events.lua",
    "add_observer/lifecycle_observer_runs_for_component.lua",
    "callback_to_dynamic_function/can_convert_lua_fn_to_dynamic_function.lua",
    "variadics/variadics.lua",
    "globals/dynamic_globals_are_in_scope.lua",
    "api_availability/api_available_on_callback_and_on_load.lua",
];

fn run_standalone_script(
    root: &Path,
    rel: &str,
    hash: [u64; 2],
    gc_stress: GcStress,
) -> Result<(Vec<u8>, u64), String> {
    let source = std::fs::read(root.join(rel)).map_err(|e| format!("read {rel}: {e}"))?;
    let world = Arc::new(Mutex::new(EcsWorld::new_with_defaults()));
    let lua = make_bms_lua(rel, Arc::clone(&world), hash, gc_stress)
        .map_err(|e| format!("{rel}: init: {e}"))?;
    world
        .lock()
        .unwrap()
        .script_vms
        .insert(rel.to_owned(), lua.clone());

    let mut fuel = 0u64;
    lua.begin_tick();
    let before = lua.tick_fuel_left();
    lua.load(source.as_slice())
        .set_name(rel)
        .exec()
        .map_err(|e| format!("{rel}: load: {e}"))?;
    fuel = fuel.saturating_add(before.saturating_sub(lua.tick_fuel_left()));

    let mut out_hasher = Sha256::new();
    out_hasher.update(format!("SCRIPT:{rel}:").as_bytes());
    for cb_name in ["on_test", "on_test_post_update", "on_test_last"] {
        if let Ok(LuaValue::Function(f)) = lua.globals().get::<_, LuaValue>(cb_name) {
            {
                world.lock().unwrap().running_script = Some(rel.to_owned());
            }
            lua.begin_tick();
            let b = lua.tick_fuel_left();
            let res: LuaValue = f.call(()).map_err(|e| format!("{rel}::{cb_name}: {e}"))?;
            fuel = fuel.saturating_add(b.saturating_sub(lua.tick_fuel_left()));
            {
                world.lock().unwrap().running_script = None;
            }
            out_hasher.update(format!("{cb_name}={res};").as_bytes());
            flush_queued_observers(&world, &mut fuel)
                .map_err(|e| format!("{rel}::flush({cb_name}): {e}"))?;
        }
    }

    world.lock().unwrap().hash_state(&mut out_hasher);
    // Drop cyclic reference to VM cleanly.
    world.lock().unwrap().script_vms.clear();
    Ok((out_hasher.finalize_hex().into_bytes(), fuel))
}

fn run_multi_script_upstream_scenarios(
    root: &Path,
    hash: [u64; 2],
    gc_stress: GcStress,
    cross_thread: bool,
) -> Result<(Vec<u8>, u64), String> {
    let mut hasher = Sha256::new();
    let mut fuel = 0u64;

    // 1. Lifecycle scripts (`loading/lifecycle.lua` + `callback/callback.lua`)
    {
        let world = Arc::new(Mutex::new(EcsWorld::new_with_defaults()));
        let lc_src =
            std::fs::read(root.join("lifecycle/default/entity_script/loading/lifecycle.lua"))
                .map_err(|e| e.to_string())?;
        let cb_src =
            std::fs::read(root.join("lifecycle/default/entity_script/callback/callback.lua"))
                .map_err(|e| e.to_string())?;

        let lc_lua = make_bms_lua("lifecycle", Arc::clone(&world), hash, gc_stress)
            .map_err(|e| e.to_string())?;
        let cb_lua = make_bms_lua("callback", Arc::clone(&world), hash, gc_stress)
            .map_err(|e| e.to_string())?;

        let run_lc = move |lc: Lua, cb: Lua| -> Result<(String, u64), String> {
            let mut f = 0u64;
            lc.begin_tick();
            let b = lc.tick_fuel_left();
            lc.load(lc_src.as_slice())
                .exec()
                .map_err(|e| e.to_string())?;
            let r1: String = lc
                .globals()
                .get::<_, LuaFunction>("on_script_loaded")
                .map_err(|e| e.to_string())?
                .call(())
                .map_err(|e| e.to_string())?;
            let r2: String = lc
                .globals()
                .get::<_, LuaFunction>("on_script_unloaded")
                .map_err(|e| e.to_string())?
                .call(())
                .map_err(|e| e.to_string())?;
            let r3: String = lc
                .globals()
                .get::<_, LuaFunction>("on_script_reloaded")
                .map_err(|e| e.to_string())?
                .call("v2")
                .map_err(|e| e.to_string())?;
            f = f.saturating_add(b.saturating_sub(lc.tick_fuel_left()));

            cb.begin_tick();
            let b2 = cb.tick_fuel_left();
            cb.load(cb_src.as_slice())
                .exec()
                .map_err(|e| e.to_string())?;
            let r4: String = cb
                .globals()
                .get::<_, LuaFunction>("on_test")
                .map_err(|e| e.to_string())?
                .call("ping")
                .map_err(|e| e.to_string())?;
            f = f.saturating_add(b2.saturating_sub(cb.tick_fuel_left()));

            assert_eq!(r1, "loaded!");
            assert_eq!(r2, "unloaded!");
            assert_eq!(r3, "reloaded with: v2");
            assert_eq!(r4, "got: ping");
            Ok((format!("{r1}|{r2}|{r3}|{r4}"), f))
        };

        let (res_str, f_used) = if cross_thread && !cfg!(target_arch = "wasm32") {
            std::thread::scope(|s| {
                s.spawn(move || run_lc(lc_lua, cb_lua))
                    .join()
                    .expect("lc thread")
            })?
        } else {
            run_lc(lc_lua, cb_lua)?
        };
        hasher.update(format!("LC:{res_str};").as_bytes());
        fuel = fuel.saturating_add(f_used);
    }

    // 2. Cross-script exports (`export/lua/exports_are_callable_across_scripts.lua` run as two isolated scripts!)
    {
        let src = std::fs::read(root.join("export/lua/exports_are_callable_across_scripts.lua"))
            .map_err(|e| e.to_string())?;
        let world = Arc::new(Mutex::new(EcsWorld::new_with_defaults()));
        let vm_a = make_bms_lua("entity_a", Arc::clone(&world), hash, gc_stress)
            .map_err(|e| e.to_string())?;
        let vm_b = make_bms_lua("entity_b", Arc::clone(&world), hash, gc_stress)
            .map_err(|e| e.to_string())?;
        {
            let mut w = world.lock().unwrap();
            w.script_vms.insert("entity_a".to_owned(), vm_a.clone());
            w.script_vms.insert("entity_b".to_owned(), vm_b.clone());
        }

        vm_a.begin_tick();
        let b = vm_a.tick_fuel_left();
        vm_a.load(src.as_slice())
            .exec()
            .map_err(|e| e.to_string())?;
        world.lock().unwrap().running_script = Some("entity_a".to_owned());
        let r_a: String = vm_a
            .globals()
            .get::<_, LuaFunction>("on_test")
            .map_err(|e| e.to_string())?
            .call(())
            .map_err(|e| format!("export::entity_a: {e}"))?;
        world.lock().unwrap().running_script = None;
        fuel = fuel.saturating_add(b.saturating_sub(vm_a.tick_fuel_left()));

        vm_b.begin_tick();
        let b2 = vm_b.tick_fuel_left();
        vm_b.load(src.as_slice())
            .exec()
            .map_err(|e| e.to_string())?;
        world.lock().unwrap().running_script = Some("entity_b".to_owned());
        let r_b: String = vm_b
            .globals()
            .get::<_, LuaFunction>("on_test_post_update")
            .map_err(|e| e.to_string())?
            .call(())
            .map_err(|e| format!("export::entity_b: {e}"))?;
        world.lock().unwrap().running_script = None;
        fuel = fuel.saturating_add(b2.saturating_sub(vm_b.tick_fuel_left()));

        assert_eq!((r_a.as_str(), r_b.as_str()), ("exported", "called"));
        hasher.update(format!("EXP:{r_a}:{r_b};").as_bytes());
        world.lock().unwrap().script_vms.clear();
    }

    // 3. Hot-reload export invalidation & re-export (`export_reload/lua/{exporter,caller}.lua`)
    {
        let exp_src = std::fs::read(root.join("export_reload/lua/exporter.lua"))
            .map_err(|e| e.to_string())?;
        let cal_src =
            std::fs::read(root.join("export_reload/lua/caller.lua")).map_err(|e| e.to_string())?;
        let world = Arc::new(Mutex::new(EcsWorld::new_with_defaults()));
        let exp_vm = make_bms_lua("exporter", Arc::clone(&world), hash, gc_stress)
            .map_err(|e| e.to_string())?;
        let cal_vm = make_bms_lua("caller", Arc::clone(&world), hash, gc_stress)
            .map_err(|e| e.to_string())?;
        {
            let mut w = world.lock().unwrap();
            w.script_vms.insert("exporter".to_owned(), exp_vm.clone());
            w.script_vms.insert("caller".to_owned(), cal_vm.clone());
        }

        // Load & run exporter, then caller `on_test`
        exp_vm.begin_tick();
        let b = exp_vm.tick_fuel_left();
        exp_vm
            .load(exp_src.as_slice())
            .exec()
            .map_err(|e| e.to_string())?;
        world.lock().unwrap().running_script = Some("exporter".to_owned());
        let e1: String = exp_vm
            .globals()
            .get::<_, LuaFunction>("on_test")
            .map_err(|e| e.to_string())?
            .call(())
            .map_err(|e| format!("export_reload::exp1: {e}"))?;
        world.lock().unwrap().running_script = None;
        fuel = fuel.saturating_add(b.saturating_sub(exp_vm.tick_fuel_left()));

        cal_vm.begin_tick();
        let b2 = cal_vm.tick_fuel_left();
        cal_vm
            .load(cal_src.as_slice())
            .exec()
            .map_err(|e| e.to_string())?;
        world.lock().unwrap().running_script = Some("caller".to_owned());
        let c1: String = cal_vm
            .globals()
            .get::<_, LuaFunction>("on_test")
            .map_err(|e| e.to_string())?
            .call(())
            .map_err(|e| format!("export_reload::cal1: {e}"))?;
        world.lock().unwrap().running_script = None;
        fuel = fuel.saturating_add(b2.saturating_sub(cal_vm.tick_fuel_left()));

        // Simulate hot-reload of exporter: unload exports & system sets, run caller `on_test_post_update`
        world.lock().unwrap().unload_script_exports("exporter");
        cal_vm.begin_tick();
        let b3 = cal_vm.tick_fuel_left();
        world.lock().unwrap().running_script = Some("caller".to_owned());
        let c2: String = cal_vm
            .globals()
            .get::<_, LuaFunction>("on_test_post_update")
            .map_err(|e| e.to_string())?
            .call(())
            .map_err(|e| format!("export_reload::cal2: {e}"))?;
        world.lock().unwrap().running_script = None;
        fuel = fuel.saturating_add(b3.saturating_sub(cal_vm.tick_fuel_left()));

        // Re-load exporter (fresh VM), re-run `on_test`, then caller `on_test_last`!
        let exp_vm2 = make_bms_lua("exporter", Arc::clone(&world), hash, gc_stress)
            .map_err(|e| e.to_string())?;
        world
            .lock()
            .unwrap()
            .script_vms
            .insert("exporter".to_owned(), exp_vm2.clone());
        exp_vm2.begin_tick();
        let b4 = exp_vm2.tick_fuel_left();
        exp_vm2
            .load(exp_src.as_slice())
            .exec()
            .map_err(|e| e.to_string())?;
        world.lock().unwrap().running_script = Some("exporter".to_owned());
        let e2: String = exp_vm2
            .globals()
            .get::<_, LuaFunction>("on_test")
            .map_err(|e| e.to_string())?
            .call(())
            .map_err(|e| format!("export_reload::exp2: {e}"))?;
        world.lock().unwrap().running_script = None;
        fuel = fuel.saturating_add(b4.saturating_sub(exp_vm2.tick_fuel_left()));

        cal_vm.begin_tick();
        let b5 = cal_vm.tick_fuel_left();
        world.lock().unwrap().running_script = Some("caller".to_owned());
        let c3: String = cal_vm
            .globals()
            .get::<_, LuaFunction>("on_test_last")
            .map_err(|e| e.to_string())?
            .call(())
            .map_err(|e| format!("export_reload::cal3: {e}"))?;
        world.lock().unwrap().running_script = None;
        fuel = fuel.saturating_add(b5.saturating_sub(cal_vm.tick_fuel_left()));

        assert_eq!(
            (
                e1.as_str(),
                c1.as_str(),
                c2.as_str(),
                e2.as_str(),
                c3.as_str()
            ),
            ("exported", "called", "gone", "exported", "called again")
        );
        hasher.update(format!("RELOAD:{e1}:{c1}:{c2}:{e2}:{c3};").as_bytes());
        world.lock().unwrap().script_vms.clear();
    }

    // 4. Deterministic ECS game-tick simulation (`on_spawn`, `on_update`, `on_collision`, hot-reload, `Send` thread hops)
    {
        let world = Arc::new(Mutex::new(EcsWorld::new_with_defaults()));
        let vm = make_bms_lua("sim_ai", Arc::clone(&world), hash, gc_stress)
            .map_err(|e| e.to_string())?;

        let sim_v1 = r#"
            local world = import_namespace("bms").world
            local Vec3 = import_namespace("math").Vec3
            local DynComp = import_namespace("bms").DynamicComponent
            local Pos = world.register_new_component("script.sim", "Position")
            local Hp = world.register_new_component("script.sim", "Health")
            local log = {}
            function on_spawn(idx)
                local e = world.spawn()
                world.insert_component(e, Pos, DynComp.new({ data = Vec3.new(idx * 2, 0, idx) }))
                world.insert_component(e, Hp, DynComp.new({ data = 100 }))
                log[#log + 1] = "spawn:" .. e:index()
                return e
            end
            function on_update(dt)
                for e, pos in world.query():component(Pos):iter() do
                    local p = pos.data
                    local step = Vec3.new(math.cos(dt) * 0.5, math.sin(dt) * 0.25, 0.125)
                    pos.data = p + step
                end
            end
            function on_collision(a, b, dmg)
                local ha = world.get_component(a, Hp)
                local hb = world.get_component(b, Hp)
                ha.data = ha.data - dmg
                hb.data = hb.data - math.floor(dmg / 2)
                log[#log + 1] = "col:" .. a:index() .. ":" .. b:index() .. ":" .. ha.data .. ":" .. hb.data
            end
            function get_log() return table.concat(log, "|") end
        "#;

        vm.begin_tick();
        let b = vm.tick_fuel_left();
        vm.load(sim_v1)
            .set_name("sim_v1")
            .exec()
            .map_err(|e| e.to_string())?;
        let on_spawn = vm
            .create_registry_value(
                vm.globals()
                    .get::<_, LuaFunction>("on_spawn")
                    .map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
        let on_update = vm
            .create_registry_value(
                vm.globals()
                    .get::<_, LuaFunction>("on_update")
                    .map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
        let on_collision = vm
            .create_registry_value(
                vm.globals()
                    .get::<_, LuaFunction>("on_collision")
                    .map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
        let get_log = vm
            .create_registry_value(
                vm.globals()
                    .get::<_, LuaFunction>("get_log")
                    .map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
        fuel = fuel.saturating_add(b.saturating_sub(vm.tick_fuel_left()));

        // Spawn 6 entities on main thread, migrate live `Lua` + `RegistryKey` callbacks + `Entity` handles to thread 1
        // for `on_update` ticks, then migrate to thread 2 for `on_collision` + hot-reload!
        let mut ents = Vec::new();
        {
            let f: LuaFunction = vm.registry_value(&on_spawn).map_err(|e| e.to_string())?;
            for i in 1..=6i64 {
                vm.begin_tick();
                let b0 = vm.tick_fuel_left();
                let e: LuaAnyUserData = f.call(i).map_err(|e| e.to_string())?;
                fuel = fuel.saturating_add(b0.saturating_sub(vm.tick_fuel_left()));
                ents.push(e);
            }
        }

        let phase_update = move |vm: Lua,
                                 upd_key: LuaRegistryKey,
                                 ents: Vec<LuaAnyUserData>|
              -> Result<(Lua, Vec<LuaAnyUserData>, u64), String> {
            let mut f_used = 0u64;
            let f: LuaFunction = vm.registry_value(&upd_key).map_err(|e| e.to_string())?;
            for tick in 1..=8 {
                vm.begin_tick();
                let b0 = vm.tick_fuel_left();
                let _: () = f.call(f64::from(tick) * 0.125).map_err(|e| e.to_string())?;
                f_used = f_used.saturating_add(b0.saturating_sub(vm.tick_fuel_left()));
            }
            Ok((vm, ents, f_used))
        };

        let (vm, ents, f_upd) = if cross_thread && !cfg!(target_arch = "wasm32") {
            std::thread::scope(|s| {
                s.spawn(move || phase_update(vm, on_update, ents))
                    .join()
                    .expect("update thread")
            })?
        } else {
            phase_update(vm, on_update, ents)?
        };
        fuel = fuel.saturating_add(f_upd);

        let phase_collide = move |vm: Lua,
                                  col_key: LuaRegistryKey,
                                  log_key: LuaRegistryKey,
                                  ents: Vec<LuaAnyUserData>|
              -> Result<(String, u64), String> {
            let mut f_used = 0u64;
            let f: LuaFunction = vm.registry_value(&col_key).map_err(|e| e.to_string())?;
            for pair in ents.chunks_exact(2) {
                vm.begin_tick();
                let b0 = vm.tick_fuel_left();
                let _: () = f
                    .call((pair[0].clone(), pair[1].clone(), 24i64))
                    .map_err(|e| e.to_string())?;
                f_used = f_used.saturating_add(b0.saturating_sub(vm.tick_fuel_left()));
            }
            let lf: LuaFunction = vm.registry_value(&log_key).map_err(|e| e.to_string())?;
            vm.begin_tick();
            let b0 = vm.tick_fuel_left();
            let text: String = lf.call(()).map_err(|e| e.to_string())?;
            f_used = f_used.saturating_add(b0.saturating_sub(vm.tick_fuel_left()));
            Ok((text, f_used))
        };

        let (sim_log, f_col) = if cross_thread && !cfg!(target_arch = "wasm32") {
            std::thread::scope(|s| {
                s.spawn(move || phase_collide(vm, on_collision, get_log, ents))
                    .join()
                    .expect("collision thread")
            })?
        } else {
            phase_collide(vm, on_collision, get_log, ents)?
        };
        fuel = fuel.saturating_add(f_col);

        hasher.update(format!("SIM:{sim_log};").as_bytes());
        world.lock().unwrap().hash_state(&mut hasher);
    }

    Ok((hasher.finalize_hex().into_bytes(), fuel))
}

fn verify_vendored_sha256sums(root: &Path) {
    let manifest =
        std::fs::read_to_string(root.join("SHA256SUMS")).expect("bevy_mod_scripting SHA256SUMS");
    let mut verified = 0usize;
    for line in manifest.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (expected, rel) = line
            .split_once("  ")
            .expect("SHA256SUMS line format '<hex>  <path>'");
        let bytes = std::fs::read(root.join(rel))
            .unwrap_or_else(|e| panic!("missing vendored file {rel}: {e}"));
        let mut h = Sha256::new();
        h.update(&bytes);
        let actual = h.finalize_hex();
        assert_eq!(
            actual, expected,
            "SHA-256 mismatch for vendored bevy_mod_scripting/{rel}"
        );
        verified += 1;
    }
    assert_eq!(verified, 51, "expected 50 scripts + LICENSE in SHA256SUMS");
}

fn run_full_suite(hash: [u64; 2], gc_stress: GcStress, cross_thread: bool) -> (String, u64) {
    let root = suites_root();
    let mut hasher = Sha256::new();
    let mut total_fuel = 0u64;

    // Run all 45 standalone upstream scripts (in parallel across threads when `cross_thread == true` on native!).
    let standalone_results: Vec<(usize, Vec<u8>, u64)> =
        if cross_thread && !cfg!(target_arch = "wasm32") {
            let root_ref = &root;
            std::thread::scope(|scope| {
                let chunk_size = STANDALONE_BMS_SCRIPTS.len().div_ceil(4);
                let mut handles = Vec::new();
                for (chunk_idx, chunk) in STANDALONE_BMS_SCRIPTS.chunks(chunk_size).enumerate() {
                    let start = chunk_idx * chunk_size;
                    handles.push(scope.spawn(move || {
                        chunk
                            .iter()
                            .enumerate()
                            .map(|(off, &rel)| {
                                let (digest, fuel) =
                                    run_standalone_script(root_ref, rel, hash, gc_stress)
                                        .unwrap_or_else(|e| panic!("BMS script {rel} failed: {e}"));
                                (start + off, digest, fuel)
                            })
                            .collect::<Vec<_>>()
                    }));
                }
                let mut all = Vec::with_capacity(STANDALONE_BMS_SCRIPTS.len());
                for h in handles {
                    all.extend(h.join().expect("worker did not panic"));
                }
                all.sort_by_key(|(idx, _, _)| *idx);
                all
            })
        } else {
            STANDALONE_BMS_SCRIPTS
                .iter()
                .enumerate()
                .map(|(idx, &rel)| {
                    let (digest, fuel) = run_standalone_script(&root, rel, hash, gc_stress)
                        .unwrap_or_else(|e| panic!("BMS script {rel} failed: {e}"));
                    (idx, digest, fuel)
                })
                .collect()
        };

    for (_, digest, fuel) in standalone_results {
        hasher.update(&digest);
        total_fuel = total_fuel.saturating_add(fuel);
    }

    // Run the remaining 5 multi-script upstream files (`lifecycle.lua`, `callback.lua`,
    // `exports_are_callable_across_scripts.lua`, `exporter.lua`, `caller.lua`) + ECS game-tick sim!
    let (multi_digest, multi_fuel) =
        run_multi_script_upstream_scenarios(&root, hash, gc_stress, cross_thread)
            .expect("multi-script BMS scenarios must pass");
    hasher.update(&multi_digest);
    total_fuel = total_fuel.saturating_add(multi_fuel);

    (hasher.finalize_hex(), total_fuel)
}

/// Runs one complete single-threaded workload for the benchmark platform.
#[cfg(not(test))]
pub fn benchmark() {
    let (digest, fuel) = run_full_suite(HASH_A, GcStress::Off, false);
    assert_eq!(digest, GOLDEN_SHA256, "BMS golden SHA-256 mismatch");
    println!("bevy: sha256={digest} fuel={fuel}");
}

/// Runs the full `bevy_mod_scripting` determinism contract (invoked by `cargo test` and by
/// `examples/bevy_suite.rs` under `wasm32-wasip1` in `tools/wasm.sh corpus`).
pub fn contracts() {
    let root = suites_root();
    verify_vendored_sha256sums(&root);

    let (sha_single_a, fuel_single_a) = run_full_suite(HASH_A, GcStress::Off, false);
    let (sha_b, fuel_b) = run_full_suite(HASH_B, GcStress::Off, false);
    let (sha_gc, _) = run_full_suite(HASH_A, GcStress::Incremental, false);

    assert_eq!(sha_single_a, sha_b, "BMS hash-key independence failed");
    assert_eq!(fuel_single_a, fuel_b, "BMS fuel independence failed");
    assert_eq!(sha_single_a, sha_gc, "BMS GC stress determinism failed");

    if !cfg!(target_arch = "wasm32") {
        let (sha_mt_a, fuel_mt_a) = run_full_suite(HASH_A, GcStress::Off, true);
        let (sha_mt_b, fuel_mt_b) = run_full_suite(HASH_B, GcStress::Off, true);
        assert_eq!(
            sha_single_a, sha_mt_a,
            "BMS single-thread vs multi-thread Send determinism failed"
        );
        assert_eq!(fuel_single_a, fuel_mt_a, "BMS Send fuel determinism failed");
        assert_eq!(sha_single_a, sha_mt_b, "BMS Send Seed B determinism failed");
        assert_eq!(fuel_single_a, fuel_mt_b, "BMS Send Seed B fuel failed");
    }

    if !GOLDEN_SHA256.is_empty() {
        assert_eq!(sha_single_a, GOLDEN_SHA256, "BMS golden SHA-256 mismatch");
    }
    if GOLDEN_FUEL != 0 {
        assert_eq!(fuel_single_a, GOLDEN_FUEL, "BMS golden fuel mismatch");
    }

    let arch = if cfg!(target_os = "wasi") {
        "wasm32-wasip1"
    } else {
        "native"
    };
    println!(
        "bevy_mod_scripting ({arch}): 50 vendored upstream scripts + Send ECS sim passed, sha256={sha_single_a} fuel={fuel_single_a}"
    );
}

#[test]
fn bevy_mod_scripting_lua_ecs_suite_is_deterministic_across_seeds_gc_and_send() {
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
