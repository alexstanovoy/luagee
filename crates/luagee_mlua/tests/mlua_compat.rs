//! Comprehensive integration tests for `luagee_mlua`:
//! converters, tables, metamethods, `UserData`, `RegistryKey`/GC unpinning, deep reentrancy,
//! `Error::Limit`, `app_data`, coroutines, deterministic `pairs`, Redis `EVAL` scenario,
//! Bevy-like ECS `UserData` scenario, panic retirement, and multi-thread `Send` determinism.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use luagee_mlua::prelude::*;
use luagee_mlua::{
    AnyUserData, Error, Function, Keys, Limit, Limits, Lua, MathMode, MetaMethod, ModuleName,
    MultiValue, Nil, Result, Table, ThreadStatus, UserData, UserDataFields, UserDataMethods, Value,
    Variadic,
};

#[test]
fn converters_pack_unpack_and_multivalue() -> Result<()> {
    let lua = Lua::new();

    // Primitives & pack/unpack.
    assert_eq!(lua.pack(true)?, Value::Boolean(true));
    assert_eq!(lua.pack(42i64)?, Value::Integer(42));
    assert_eq!(lua.pack(3.5f64)?, Value::Number(3.5));
    assert_eq!(lua.unpack::<i64>(Value::Integer(42))?, 42);
    assert_eq!(lua.unpack::<i64>(Value::Number(42.0))?, 42);
    assert_eq!(lua.unpack::<i64>(Value::Number(-0.0))?, 0);
    assert_eq!(lua.unpack::<f64>(Value::Integer(42))?, 42.0);
    assert_eq!(lua.unpack::<Option<i64>>(Nil)?, None);
    assert_eq!(lua.unpack::<Option<i64>>(Value::Integer(7))?, Some(7));
    assert!(!lua.unpack::<bool>(Nil)?);
    assert!(!lua.unpack::<bool>(Value::Boolean(false))?);
    assert!(lua.unpack::<bool>(Value::Integer(0))?);

    // Reject fractional, NaN, inf, and out-of-range f64 for i64/u64.
    assert!(lua.unpack::<i64>(Value::Number(1.5)).is_err());
    assert!(lua.unpack::<i64>(Value::Number(f64::NAN)).is_err());
    assert!(lua.unpack::<i64>(Value::Number(f64::INFINITY)).is_err());
    assert!(
        lua.unpack::<i64>(Value::Number(9_223_372_036_854_775_808.0))
            .is_err()
    );
    assert_eq!(
        lua.unpack::<i64>(Value::Number(-9_223_372_036_854_775_808.0))?,
        i64::MIN
    );
    assert!(lua.unpack::<u64>(Value::Integer(-1)).is_err());
    assert!(lua.unpack::<u8>(Value::Integer(256)).is_err());

    // String coercion and raw bytes.
    let raw = lua.create_string(b"\x00\xffhello")?;
    assert_eq!(raw.as_bytes(), b"\x00\xffhello");
    assert_eq!(raw.len(), 7);
    assert!(raw.to_str().is_err());
    assert_eq!(lua.unpack::<String>(Value::Integer(123))?, "123");
    let num_str = lua.create_string("456")?;
    assert_eq!(lua.unpack::<i32>(Value::String(num_str))?, 456);

    // Vec, BTreeMap, MultiValue, Variadic, tuples.
    let mut mv = lua.pack_multi((10i64, "hi", true, Variadic::from(vec![1i64, 2, 3])))?;
    assert_eq!(mv.len(), 6);
    mv.push_back(Value::Integer(99));
    assert_eq!(mv.pop_back(), Some(Value::Integer(99)));
    let _empty = MultiValue::new();
    let (a, b, c, rest): (i64, String, bool, Variadic<i64>) = lua.unpack_multi(mv)?;
    assert_eq!(
        (a, b, c, rest.into_vec()),
        (10, "hi".to_owned(), true, vec![1, 2, 3])
    );

    let seq: Vec<i64> = lua.load("return {10, 20, 30}").eval()?;
    assert_eq!(seq, vec![10, 20, 30]);

    let mut map = BTreeMap::new();
    map.insert("a".to_owned(), 1i64);
    map.insert("b".to_owned(), 2i64);
    lua.globals().set("m", map.clone())?;
    let roundtrip: BTreeMap<String, i64> = lua.globals().get("m")?;
    assert_eq!(roundtrip, map);

    // Multi-value Lua return.
    let (x, y, z): (i64, String, Option<bool>) = lua.load("return 7, 'ok'").eval()?;
    assert_eq!((x, y, z), (7, "ok".to_owned(), None));

    // Prelude aliases work cleanly.
    let _: LuaValue = LuaNil;
    Ok(())
}

#[test]
fn table_api_metatables_and_deterministic_pairs() -> Result<()> {
    let lua = Lua::new();
    let t = lua.create_table_with_capacity(4, 4)?;
    assert!(t.is_empty()?);
    assert_eq!(t.raw_len(), 0);
    assert_eq!(t.len()?, 0);

    t.push("first")?;
    t.push("second")?;
    t.push("third")?;
    assert!(!t.is_empty()?);
    assert_eq!(t.raw_len(), 3);
    assert_eq!(t.len()?, 3);
    assert!(t.contains_key(2)?);
    assert!(!t.contains_key(99)?);
    assert_eq!(t.pop::<String>()?, "third");
    assert_eq!(t.len()?, 2);

    let seq: Vec<String> = t.sequence_values::<String>().collect::<Result<_>>()?;
    assert_eq!(seq, vec!["first", "second"]);

    // Metatable __index and __newindex on Table::get / Table::set vs raw_get / raw_set.
    let backing = lua.create_table()?;
    let log = lua.create_table()?;
    let mt = lua.create_table()?;
    let log_for_set = log.clone();
    mt.raw_set(
        "__newindex",
        lua.create_function(move |_, (_tbl, k, v): (Table, String, Value)| log_for_set.set(k, v))?,
    )?;
    mt.raw_set("__index", backing.clone())?;
    backing.raw_set("fallback", 777i64)?;

    let proxied = lua.create_table()?;
    proxied.set_metatable(Some(mt.clone()))?;
    assert_eq!(proxied.metatable()?, Some(mt));

    assert_eq!(proxied.get::<_, i64>("fallback")?, 777);
    assert_eq!(proxied.raw_get::<_, Option<i64>>("fallback")?, None);
    assert!(proxied.contains_key("fallback")?);

    proxied.set("intercepted", 99i64)?;
    assert_eq!(proxied.raw_get::<_, Option<i64>>("intercepted")?, None);
    assert_eq!(log.get::<_, i64>("intercepted")?, 99);

    proxied.set_metatable(None)?;
    assert_eq!(proxied.metatable()?, None);

    // clear() & is_empty().
    t.clear()?;
    assert!(t.is_empty()?);

    // Deterministic insertion-order Table::pairs across different hash keys!
    let collect_order = |hash: [u64; 2]| -> Result<Vec<(String, i64)>> {
        let l = Lua::new_with_keys(Keys { hash, random: 1 })?;
        let tbl = l.create_table_from([
            ("zebra", 1i64),
            ("alpha", 2),
            ("middle", 3),
            ("omega", 4),
            ("beta", 5),
        ])?;
        let mut out = Vec::new();
        tbl.for_each(|k: String, v: i64| {
            out.push((k, v));
            Ok(())
        })?;
        Ok(out)
    };
    let expected = vec![
        ("zebra".to_owned(), 1),
        ("alpha".to_owned(), 2),
        ("middle".to_owned(), 3),
        ("omega".to_owned(), 4),
        ("beta".to_owned(), 5),
    ];
    assert_eq!(collect_order([1, 2])?, expected);
    assert_eq!(collect_order([0xdead_beef, 0xcafe_babe])?, expected);
    assert_eq!(collect_order([u64::MAX, 0])?, expected);
    Ok(())
}

#[test]
fn chunk_environment_loader_and_function_mut() -> Result<()> {
    let lua = Lua::new();

    // Isolated chunk environment.
    let env = lua.create_table()?;
    env.set("secret", 41i64)?;
    let f = lua
        .load("return secret + 1")
        .set_name("isolated.lua")
        .set_environment(env.clone())
        .into_function()?;
    assert_eq!(f.environment()?, Some(env));
    assert_eq!(f.call::<i64>(())?, 42);

    // Swap environment on existing Lua function.
    let env2 = lua.create_table()?;
    env2.set("secret", 99i64)?;
    assert!(f.set_environment(env2)?);
    assert_eq!(f.call::<i64>(())?, 100);

    // Native function environment returns None / false.
    let rust_fn = lua.create_function(|_, x: i64| Ok(x * 2))?;
    assert_eq!(rust_fn.environment()?, None);
    assert!(!rust_fn.set_environment(lua.globals())?);

    // Custom module loader via set_loader.
    lua.set_loader(|m: &ModuleName| match m.file().as_str() {
        "math/extra.lua" => Some(b"return { triple = function(x) return x * 3 end }".to_vec()),
        _ => None,
    });
    let tripled: i64 = lua
        .load("local m = require('math.extra'); return m.triple(14)")
        .eval()?;
    assert_eq!(tripled, 42);

    // create_function_mut tracks mutable state and rejects recursive re-entry without deadlocking.
    let mut counter = 0i64;
    let inc = lua.create_function_mut(move |_, delta: i64| {
        counter += delta;
        Ok(counter)
    })?;
    lua.globals().set("inc", inc)?;
    assert_eq!(lua.load("return inc(5) + inc(10)").eval::<i64>()?, 20);

    let reentrant_mut = lua.create_function_mut(|lua, depth: i64| -> Result<i64> {
        if depth > 0 {
            let self_fn: Function = lua.globals().get("reentrant_mut")?;
            self_fn.call::<i64>(depth - 1)
        } else {
            Ok(0)
        }
    })?;
    lua.globals().set("reentrant_mut", reentrant_mut)?;
    let (ok, err_msg): (bool, String) = lua.load("return pcall(reentrant_mut, 1)").eval()?;
    assert!(!ok);
    assert!(err_msg.contains("recursively"), "unexpected err: {err_msg}");
    Ok(())
}

#[test]
fn coroutines_thread_resume_and_status() -> Result<()> {
    let lua = Lua::new();
    let func = lua
        .load(
            r#"
            return function(start)
                local a = coroutine.yield(start + 1, "step1")
                local b = coroutine.yield(a + 10, "step2")
                return b * 2
            end
            "#,
        )
        .eval::<Function>()?;
    let th = lua.create_thread(func)?;
    assert_eq!(th.status(), ThreadStatus::Resumable);

    let (v1, s1): (i64, String) = th.resume(5i64)?;
    assert_eq!((v1, s1), (6, "step1".to_owned()));
    assert_eq!(th.status(), ThreadStatus::Resumable);

    let (v2, s2): (i64, String) = th.resume(20i64)?;
    assert_eq!((v2, s2), (30, "step2".to_owned()));
    assert_eq!(th.status(), ThreadStatus::Resumable);

    let done: i64 = th.resume(21i64)?;
    assert_eq!(done, 42);
    assert_eq!(th.status(), ThreadStatus::Finished);
    assert!(matches!(
        th.resume::<Value>(()),
        Err(Error::CoroutineUnresumable)
    ));

    // Errored coroutine transitions to ThreadStatus::Error.
    let failing = lua
        .load("return function() error('coro boom') end")
        .eval::<Function>()?;
    let bad_th = lua.create_thread(failing)?;
    let err = bad_th.resume::<()>(()).unwrap_err();
    assert!(err.to_string().contains("coro boom"));
    assert_eq!(bad_th.status(), ThreadStatus::Error);
    assert!(matches!(
        bad_th.resume::<()>(()),
        Err(Error::CoroutineUnresumable)
    ));
    Ok(())
}

#[test]
fn deep_reentrancy_rust_lua_rust_lua_rust_and_captured_handles() -> Result<()> {
    let lua = Lua::new();

    // Shared captured table created OUTSIDE any callback!
    let shared_log = lua.create_table()?;
    let log_for_cb1 = shared_log.clone();
    let log_for_cb2 = shared_log.clone();
    let log_for_cb3 = shared_log.clone();

    // Level 3 Rust callback (deepest): reads captured table, creates new table & string, evaluates dynamic chunk!
    let cb3 = lua.create_function(move |lua, n: i64| {
        log_for_cb3.push(format!("cb3:{n}"))?;
        let t = lua.create_table()?;
        let tag = lua.create_string("deep")?;
        t.set("tag", tag)?;
        let computed: i64 = lua.load(format!("return {n} * 3 + 1")).eval()?;
        t.set("val", computed)?;
        Ok(t)
    })?;
    lua.globals().set("cb3", cb3)?;

    // Lua level 2 helper called by cb1.
    let lua2: Function = lua
        .load(
            r#"
            return function(tbl, cb2)
                return cb2(tbl.seed + 10)
            end
            "#,
        )
        .eval()?;

    // Level 2 Rust callback: creates userdata, calls Lua level 3 which calls cb3!
    let lua3: Function = lua
        .load(
            r#"
            return function(x)
                local res = cb3(x + 5)
                return res.val, res.tag
            end
            "#,
        )
        .eval()?;
    let cb2 = lua.create_function(move |lua, x: i64| {
        log_for_cb2.push(format!("cb2:{x}"))?;
        let ud = lua.create_any_userdata(x * 2)?;
        let doubled = *ud.borrow::<i64>()?;
        let (val, tag): (i64, String) = lua3.call(doubled)?;
        Ok((val, tag))
    })?;

    // Level 1 Rust callback: mutates captured table, creates table, invokes captured lua2 passing cb2!
    let cb1 = lua.create_function(move |lua, seed: i64| {
        log_for_cb1.push(format!("cb1:{seed}"))?;
        let payload = lua.create_table()?;
        payload.set("seed", seed)?;
        let (val, tag): (i64, String) = lua2.call((payload, cb2.clone()))?;
        Ok((val + 1, tag))
    })?;
    lua.globals().set("cb1", cb1)?;

    // Top-level Rust -> Lua1 -> cb1 -> Lua2 -> cb2 -> Lua3 -> cb3 -> Lua4!
    let (final_val, final_tag): (i64, String) = lua.load("return cb1(7)").eval()?;
    // seed=7 -> lua2 passes 17 -> cb2 doubles to 34 -> lua3 passes 39 -> cb3 computes 39*3+1=118 -> cb1 adds 1 = 119.
    assert_eq!(final_val, 119);
    assert_eq!(final_tag, "deep");

    let trace: Vec<String> = shared_log.sequence_values().collect::<Result<_>>()?;
    assert_eq!(trace, vec!["cb1:7", "cb2:17", "cb3:39"]);
    Ok(())
}

#[allow(clippy::float_arithmetic)]
mod userdata_fixtures {
    use super::*;

    #[derive(Clone, Debug, PartialEq)]
    pub struct Vec2 {
        pub x: f64,
        pub y: f64,
        pub tag: String,
    }

    impl UserData for Vec2 {
        fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
            fields.add_field("KIND", "Vec2");
            fields.add_field_method_get("x", |_, this| Ok(this.x));
            fields.add_field_method_set("x", |_, this, val: f64| {
                this.x = val;
                Ok(())
            });
            fields.add_field_method_get("y", |_, this| Ok(this.y));
            fields.add_field_method_set("y", |_, this, val: f64| {
                this.y = val;
                Ok(())
            });
            fields.add_field_function_get("tag", |_, ud| Ok(ud.borrow::<Vec2>()?.tag.clone()));
            fields.add_field_function_set("tag", |_, ud, val: String| {
                ud.borrow_mut::<Vec2>()?.tag = val;
                Ok(())
            });
        }

        fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
            methods.add_method("dot", |_, this, other: AnyUserData| {
                let o = other.borrow::<Vec2>()?;
                Ok(this.x * o.x + this.y * o.y)
            });
            methods.add_method_mut("scale", |_, this, factor: f64| {
                this.x *= factor;
                this.y *= factor;
                Ok(())
            });
            methods.add_function("make", |lua, (x, y): (f64, f64)| {
                lua.create_userdata(Vec2 {
                    x,
                    y,
                    tag: "made".to_owned(),
                })
            });
            methods.add_meta_method(MetaMethod::Add, |lua, this, other: AnyUserData| {
                let o = other.borrow::<Vec2>()?;
                lua.create_userdata(Vec2 {
                    x: this.x + o.x,
                    y: this.y + o.y,
                    tag: "sum".to_owned(),
                })
            });
            methods.add_meta_method(MetaMethod::Sub, |lua, this, other: AnyUserData| {
                let o = other.borrow::<Vec2>()?;
                lua.create_userdata(Vec2 {
                    x: this.x - o.x,
                    y: this.y - o.y,
                    tag: "sub".to_owned(),
                })
            });
            methods.add_meta_function(MetaMethod::Mul, |lua, (a, b): (Value, Value)| {
                let (v, s) = match (a, b) {
                    (Value::UserData(ud), Value::Number(s)) => (ud, s),
                    (Value::Number(s), Value::UserData(ud)) => (ud, s),
                    _ => return Err(Error::runtime("expected Vec2 and number")),
                };
                let v = v.borrow::<Vec2>()?;
                lua.create_userdata(Vec2 {
                    x: v.x * s,
                    y: v.y * s,
                    tag: "mul".to_owned(),
                })
            });
            methods.add_meta_method(MetaMethod::Div, |lua, this, s: f64| {
                lua.create_userdata(Vec2 {
                    x: this.x / s,
                    y: this.y / s,
                    tag: "div".to_owned(),
                })
            });
            methods.add_meta_method(MetaMethod::Mod, |lua, this, s: f64| {
                lua.create_userdata(Vec2 {
                    x: this.x % s,
                    y: this.y % s,
                    tag: "mod".to_owned(),
                })
            });
            methods.add_meta_method(MetaMethod::Pow, |_, this, exp: f64| {
                Ok(this.x.powf(exp) + this.y.powf(exp))
            });
            methods.add_meta_method(MetaMethod::Unm, |lua, this, ()| {
                lua.create_userdata(Vec2 {
                    x: -this.x,
                    y: -this.y,
                    tag: "neg".to_owned(),
                })
            });
            methods.add_meta_method(MetaMethod::Concat, |_, this, other: String| {
                Ok(format!("({},{}){}", this.x, this.y, other))
            });
            methods.add_meta_method(MetaMethod::Len, |_, this, ()| {
                Ok((this.x * this.x + this.y * this.y).sqrt())
            });
            methods.add_meta_method(MetaMethod::Eq, |_, this, other: AnyUserData| {
                let o = other.borrow::<Vec2>()?;
                Ok(this.x == o.x && this.y == o.y)
            });
            methods.add_meta_method(MetaMethod::Lt, |_, this, other: AnyUserData| {
                let o = other.borrow::<Vec2>()?;
                Ok((this.x * this.x + this.y * this.y) < (o.x * o.x + o.y * o.y))
            });
            methods.add_meta_method(MetaMethod::Le, |_, this, other: AnyUserData| {
                let o = other.borrow::<Vec2>()?;
                Ok((this.x * this.x + this.y * this.y) <= (o.x * o.x + o.y * o.y))
            });
            methods.add_meta_method(MetaMethod::Call, |_, this, scale: f64| {
                Ok((this.x * scale, this.y * scale))
            });
            methods.add_meta_method(MetaMethod::ToString, |_, this, ()| {
                Ok(format!("Vec2({}, {})", this.x, this.y))
            });
            methods.add_meta_method(MetaMethod::Index, |_, this, key: String| {
                if key == "sum" {
                    Ok(Value::Number(this.x + this.y))
                } else {
                    Ok(Value::Nil)
                }
            });
            methods.add_meta_method_mut(
                MetaMethod::NewIndex,
                |_, this, (key, val): (String, f64)| {
                    if key == "both" {
                        this.x = val;
                        this.y = val;
                        Ok(())
                    } else {
                        Err(Error::runtime(format!("unknown key {key}")))
                    }
                },
            );
        }
    }
}

#[test]
fn userdata_all_metamethods_fields_borrows_and_take() -> Result<()> {
    use userdata_fixtures::Vec2;

    let lua = Lua::new();
    let v1 = lua.create_userdata(Vec2 {
        x: 3.0,
        y: 4.0,
        tag: "a".to_owned(),
    })?;
    let v2 = lua.create_userdata(Vec2 {
        x: 1.0,
        y: 2.0,
        tag: "b".to_owned(),
    })?;
    lua.globals().set("v1", v1.clone())?;
    lua.globals().set("v2", v2.clone())?;

    // Verify all 16 metamethods, fields, getters/setters, and self-ops (v1 + v1, v1 == v1!).
    lua.load(
        r#"
        assert(v1.KIND == "Vec2")
        assert(v1.x == 3 and v1.y == 4 and v1.tag == "a")
        assert(v1.sum == 7)
        assert(tostring(v1) == "Vec2(3, 4)")
        assert(#v1 == 5)
        assert(v1:dot(v2) == 11)
        assert(v1:dot(v1) == 25) -- simultaneous shared borrow of same userdata!
        assert(v1 == v1)         -- simultaneous shared borrow in __eq!
        local dbl = v1 + v1      -- simultaneous shared borrow in __add!
        assert(dbl.x == 6 and dbl.y == 8)
        local diff = v1 - v2
        assert(diff.x == 2 and diff.y == 2)
        local m1 = v1 * 2
        local m2 = 2 * v1
        assert(m1 == m2 and m1.x == 6 and m1.y == 8)
        local d = m1 / 2
        assert(d == v1)
        local md = v1 % 2
        assert(md.x == 1 and md.y == 0)
        assert((v2 ^ 2) == 5)
        local neg = -v2
        assert(neg.x == -1 and neg.y == -2)
        assert((v1 .. "!") == "(3,4)!")
        assert(v2 < v1 and v2 <= v1 and v1 <= v1)
        local cx, cy = v2(10)
        assert(cx == 10 and cy == 20)

        -- Mutating setters, custom __newindex, and method_mut.
        v2.x = 5
        v2.tag = "updated"
        assert(v2.x == 5 and v2.tag == "updated")
        v2.both = 9
        assert(v2.x == 9 and v2.y == 9)
        v2:scale(2)
        assert(v2.x == 18 and v2.y == 18)

        -- Static function on UserData.
        local v3 = v1.make(7, 8)
        assert(v3.x == 7 and v3.y == 8 and v3.tag == "made")
        "#,
    )
    .exec()?;

    // Rust-side borrow rules, AnyUserData, and take().
    assert!(v1.is::<Vec2>());
    assert!(!v1.is::<String>());
    assert!(matches!(
        v1.borrow::<String>(),
        Err(Error::UserDataTypeMismatch)
    ));
    {
        let r1 = v1.borrow::<Vec2>()?;
        let r2 = v1.borrow::<Vec2>()?;
        assert_eq!(r1.x, 3.0);
        assert_eq!(r2.y, 4.0);
        assert!(matches!(
            v1.borrow_mut::<Vec2>(),
            Err(Error::UserDataBorrowMutError)
        ));
    }
    {
        let _w = v1.borrow_mut::<Vec2>()?;
        assert!(matches!(
            v1.borrow::<Vec2>(),
            Err(Error::UserDataBorrowError)
        ));
    }

    let opaque = lua.create_any_userdata("hello_any".to_owned())?;
    assert!(opaque.is::<String>());
    assert_eq!(opaque.take::<String>()?, "hello_any");
    assert!(matches!(
        opaque.borrow::<String>(),
        Err(Error::UserDataDestructed)
    ));
    Ok(())
}

#[test]
fn registry_key_and_handle_drop_unpin_without_gc_leaks() -> Result<()> {
    let lua = Lua::new_with_limits(Limits::DEFAULT.with_memory(2 << 20))?;
    lua.gc_collect()?;
    let baseline = lua.used_memory();

    // Pin a large string via RegistryKey, confirm memory grows, remove/drop key, confirm GC reclaims it!
    let key = {
        let big = lua.create_string(vec![b'x'; 128 * 1024])?;
        lua.create_registry_value(big)?
    };
    lua.gc_collect()?;
    let while_pinned = lua.used_memory();
    assert!(
        while_pinned >= baseline + 100 * 1024,
        "pinned string should stay alive: baseline={baseline}, while_pinned={while_pinned}"
    );
    let retrieved: LuaString = lua.registry_value(&key)?;
    assert_eq!(retrieved.len(), 128 * 1024);
    drop(retrieved);
    lua.remove_registry_value(key)?;
    lua.gc_collect()?;
    let after_remove = lua.used_memory();
    assert!(
        after_remove < baseline + 32 * 1024,
        "removed registry value should be reclaimed: baseline={baseline}, after={after_remove}"
    );

    // Dropping RegistryKey without explicit remove_registry_value also unpins via Drop.
    {
        let big2 = lua.create_string(vec![b'y'; 128 * 1024])?;
        let _auto_key = lua.create_registry_value(big2)?;
    }
    lua.gc_collect()?;
    assert!(lua.used_memory() < baseline + 32 * 1024);

    // Creating and dropping 5,000 temporary Table handles recycles registry slots without leaking!
    for i in 0..5_000 {
        let t = lua.create_table()?;
        t.raw_set("i", i as i64)?;
    }
    lua.gc_collect()?;
    let after_churn = lua.used_memory();
    assert!(
        after_churn < baseline + 64 * 1024,
        "registry slots should be recycled cleanly: baseline={baseline}, after_churn={after_churn}"
    );
    Ok(())
}

#[test]
fn sandbox_limits_fuel_and_memory_propagate_through_callbacks() -> Result<()> {
    // Invalid limits rejected cleanly.
    assert!(matches!(
        Lua::new_with_limits(Limits::DEFAULT.with_memory(1024)),
        Err(Error::InvalidLimits(_))
    ));

    // Fuel limit is uncatchable by pcall, even across Rust callback -> Lua reentry!
    let lua = Lua::new_with_limits(
        Limits::DEFAULT
            .with_fuel_per_call(2_000)
            .with_fuel_per_tick(10_000),
    )?;
    let spin_lua: Function = lua.load("return function() while true do end end").eval()?;
    let call_spin = lua.create_function(move |_, ()| spin_lua.call::<()>(()))?;
    lua.globals().set("call_spin", call_spin)?;

    let err = lua.load("return pcall(call_spin)").exec().unwrap_err();
    assert!(
        matches!(err, Error::Limit(Limit::FuelPerCall)),
        "expected FuelPerCall, got {err:?}"
    );

    // Memory limit triggers Error::Limit(Limit::Memory) and cannot be caught by pcall.
    let mem_lua = Lua::new_with_limits(
        Limits::DEFAULT
            .with_memory(256 << 10)
            .with_fuel_per_call(5_000_000)
            .with_fuel_per_tick(5_000_000),
    )?;
    let mem_err = mem_lua
        .load("return pcall(function() local t = {} for i = 1, 100000 do t[i] = string.rep('a', 100) end end)")
        .exec()
        .unwrap_err();
    assert!(
        matches!(mem_err, Error::Limit(Limit::Memory)),
        "expected Limit::Memory, got {mem_err:?}"
    );

    // SyntaxError incomplete_input flag.
    let syn_err = lua.load("if true then").exec().unwrap_err();
    assert!(matches!(
        syn_err,
        Error::SyntaxError {
            incomplete_input: true,
            ..
        }
    ));
    Ok(())
}

#[test]
fn app_data_shared_and_mutable_access() -> Result<()> {
    #[derive(Debug, PartialEq)]
    struct Config {
        prefix: String,
        hits: usize,
    }

    let lua = Lua::new();
    assert!(lua.app_data_ref::<Config>().is_none());
    assert!(
        lua.set_app_data(Config {
            prefix: "srv".to_owned(),
            hits: 0,
        })
        .is_none()
    );

    // Multiple simultaneous app_data_ref borrows succeed.
    {
        let a = lua.app_data_ref::<Config>().unwrap();
        let b = lua.app_data_ref::<Config>().unwrap();
        assert_eq!(a.prefix, b.prefix);
    }

    // Mutate inside callback.
    let hit = lua.create_function(|lua, msg: String| {
        let mut cfg = lua.app_data_mut::<Config>().expect("config");
        cfg.hits += 1;
        Ok(format!("{}:{}:{}", cfg.prefix, cfg.hits, msg))
    })?;
    lua.globals().set("hit", hit)?;

    let r1: String = lua.load("return hit('a')").eval()?;
    let r2: String = lua.load("return hit('b')").eval()?;
    assert_eq!(r1, "srv:1:a");
    assert_eq!(r2, "srv:2:b");

    let removed = lua.remove_app_data::<Config>().unwrap();
    assert_eq!(removed.hits, 2);
    assert!(lua.app_data_ref::<Config>().is_none());
    Ok(())
}

#[test]
fn redis_like_eval_scenario_keys_argv_call_and_pcall() -> Result<()> {
    struct KvStore {
        data: Mutex<BTreeMap<String, String>>,
    }

    let lua = Lua::new_with_limits(
        Limits::DEFAULT
            .with_fuel_per_call(500_000)
            .with_math_mode(MathMode::Deterministic),
    )?;
    lua.set_app_data(KvStore {
        data: Mutex::new(BTreeMap::new()),
    });

    let dispatch = |lua: &Lua, cmd: String, args: Variadic<String>| -> Result<Value> {
        let store = lua.app_data_ref::<KvStore>().expect("store");
        let mut db = store.data.lock().unwrap();
        match cmd.to_ascii_uppercase().as_str() {
            "SET" => {
                if args.len() != 2 {
                    return Err(Error::runtime("ERR wrong number of arguments for 'SET'"));
                }
                db.insert(args[0].clone(), args[1].clone());
                lua.pack("OK")
            }
            "GET" => {
                if args.len() != 1 {
                    return Err(Error::runtime("ERR wrong number of arguments for 'GET'"));
                }
                match db.get(&args[0]) {
                    Some(v) => lua.pack(v.clone()),
                    None => Ok(Value::Boolean(false)),
                }
            }
            "INCRBY" => {
                if args.len() != 2 {
                    return Err(Error::runtime("ERR wrong number of arguments for 'INCRBY'"));
                }
                let delta: i64 = args[1]
                    .parse()
                    .map_err(|_| Error::runtime("ERR value is not an integer"))?;
                let cur: i64 = db
                    .get(&args[0])
                    .map(|s| s.parse::<i64>())
                    .transpose()
                    .map_err(|_| Error::runtime("ERR value is not an integer"))?
                    .unwrap_or(0);
                let next = cur + delta;
                db.insert(args[0].clone(), next.to_string());
                Ok(Value::Integer(next))
            }
            other => Err(Error::runtime(format!("ERR unknown command '{other}'"))),
        }
    };

    let redis = lua.create_table()?;
    redis.set(
        "call",
        lua.create_function(move |lua, (cmd, args): (String, Variadic<String>)| {
            dispatch(lua, cmd, args)
        })?,
    )?;
    redis.set(
        "pcall",
        lua.create_function(move |lua, (cmd, args): (String, Variadic<String>)| {
            match dispatch(lua, cmd, args) {
                Ok(val) => Ok(val),
                Err(err) => {
                    let tbl = lua.create_table()?;
                    tbl.set("err", err.to_string())?;
                    Ok(Value::Table(tbl))
                }
            }
        })?,
    )?;
    lua.globals().set("redis", redis)?;

    let keys = lua.create_sequence_from(["counter", "label"])?;
    let argv = lua.create_sequence_from(["10", "hello"])?;
    lua.globals().set("KEYS", keys)?;
    lua.globals().set("ARGV", argv)?;

    let (count, label, bad_err): (i64, String, String) = lua
        .load(
            r#"
            redis.call("SET", KEYS[2], ARGV[2])
            local n1 = redis.call("INCRBY", KEYS[1], ARGV[1])
            local n2 = redis.call("INCRBY", KEYS[1], "5")
            local bad = redis.pcall("NO_SUCH_CMD")
            assert(n1 == 10 and n2 == 15)
            return n2, redis.call("GET", KEYS[2]), bad.err
            "#,
        )
        .set_name("eval_script")
        .eval()?;
    assert_eq!(count, 15);
    assert_eq!(label, "hello");
    assert!(bad_err.contains("ERR unknown command"));
    Ok(())
}

#[test]
fn bevy_like_ecs_userdata_and_script_event_hooks() -> Result<()> {
    #[derive(Clone)]
    struct EntityHandle {
        id: u64,
    }

    struct EcsWorld {
        hp: Mutex<BTreeMap<u64, i64>>,
        events: Mutex<Vec<String>>,
    }

    impl UserData for EntityHandle {
        fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
            fields.add_field_method_get("id", |_, this| Ok(this.id));
            fields.add_field_method_get("hp", |lua, this| {
                let world = lua.app_data_ref::<EcsWorld>().expect("world");
                let hp = world.hp.lock().unwrap().get(&this.id).copied().unwrap_or(0);
                Ok(hp)
            });
            fields.add_field_method_set("hp", |lua, this, val: i64| {
                let world = lua.app_data_ref::<EcsWorld>().expect("world");
                world.hp.lock().unwrap().insert(this.id, val);
                Ok(())
            });
        }

        fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
            methods.add_method(
                "damage",
                |lua, this, (amount, on_death): (i64, Function)| {
                    let new_hp = {
                        let world = lua.app_data_ref::<EcsWorld>().expect("world");
                        let mut map = world.hp.lock().unwrap();
                        let entry = map.entry(this.id).or_insert(100);
                        *entry -= amount;
                        world
                            .events
                            .lock()
                            .unwrap()
                            .push(format!("dmg:{}:{}", this.id, amount));
                        *entry
                    };
                    if new_hp <= 0 {
                        // Reentrant callback into Lua while UserData method is active!
                        let ud = lua.create_userdata(this.clone())?;
                        let _: () = on_death.call(ud)?;
                    }
                    Ok(new_hp)
                },
            );
        }
    }

    let lua = Lua::new();
    let mut hp = BTreeMap::new();
    hp.insert(7, 50);
    lua.set_app_data(EcsWorld {
        hp: Mutex::new(hp),
        events: Mutex::new(Vec::new()),
    });

    let hero = lua.create_userdata(EntityHandle { id: 7 })?;
    lua.globals().set("hero", hero)?;

    let died: bool = lua
        .load(
            r#"
            local dead = false
            local function on_death(e)
                dead = (e.id == 7 and e.hp <= 0)
                e.hp = 0
            end
            assert(hero.hp == 50)
            hero:damage(20, on_death)
            assert(not dead and hero.hp == 30)
            hero:damage(40, on_death)
            assert(dead and hero.hp == 0)
            return dead
            "#,
        )
        .eval()?;
    assert!(died);

    let world = lua.app_data_ref::<EcsWorld>().expect("world");
    assert_eq!(*world.events.lock().unwrap(), vec!["dmg:7:20", "dmg:7:40"]);
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn multithreaded_send_preserves_state_handles_and_determinism() -> Result<()> {
    let run_pipeline = |cross_thread: bool| -> Result<(Vec<u64>, usize, u64)> {
        let limits = Limits::DEFAULT
            .with_fuel_per_call(1_000_000)
            .with_fuel_per_tick(4_000_000)
            .with_math_mode(MathMode::Deterministic);
        let keys = Keys {
            hash: [0x1234, 0x5678],
            random: 0xabcd,
        };
        let lua = Lua::new_with_limits_and_keys(limits, keys)?;
        let counter = Arc::new(AtomicUsize::new(0));
        let counter_cb = Arc::clone(&counter);
        let bump = lua.create_function(move |_, x: i64| {
            let prev = counter_cb.fetch_add(1, Ordering::Relaxed) as i64;
            Ok(x + prev)
        })?;
        lua.globals().set("bump", bump)?;

        let state = lua.create_table()?;
        state.set("acc", 0.0f64)?;
        lua.globals().set("state", state.clone())?;

        let step: Function = lua
            .load(
                r#"
                return function(n)
                    state.acc = state.acc + math.sin(n * 0.125) + bump(n) + math.random(1, 100)
                    return state.acc
                end
                "#,
            )
            .eval()?;
        let reg = lua.create_registry_value(step)?;

        let step_a = |lua: &Lua, reg: &luagee_mlua::RegistryKey| -> Result<f64> {
            let f: Function = lua.registry_value(reg)?;
            f.call(3i64)
        };
        let step_b = |lua: &Lua, state: &Table| -> Result<f64> {
            let acc: f64 = state.get("acc")?;
            let extra: f64 = lua.load("return math.cos(0.5) + bump(9)").eval()?;
            let combined: f64 = lua
                .load("local a, b = ...; return a + b")
                .into_function()?
                .call((acc, extra))?;
            state.set("acc", combined)?;
            Ok(combined)
        };

        let r1 = step_a(&lua, &reg)?;
        let (lua, reg, state, r2) = if cross_thread {
            std::thread::spawn(move || -> Result<_> {
                let r2 = step_a(&lua, &reg)?;
                Ok((lua, reg, state, r2))
            })
            .join()
            .expect("thread 1")?
        } else {
            let r2 = step_a(&lua, &reg)?;
            (lua, reg, state, r2)
        };

        let (lua, r3) = if cross_thread {
            std::thread::spawn(move || -> Result<_> {
                let _keep = reg;
                let r3 = step_b(&lua, &state)?;
                Ok((lua, r3))
            })
            .join()
            .expect("thread 2")?
        } else {
            let _keep = reg;
            let r3 = step_b(&lua, &state)?;
            (lua, r3)
        };

        Ok((
            vec![r1.to_bits(), r2.to_bits(), r3.to_bits()],
            counter.load(Ordering::Relaxed),
            lua.tick_fuel_left(),
        ))
    };

    let single = run_pipeline(false)?;
    let threaded = run_pipeline(true)?;
    assert_eq!(single, threaded);
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn callback_panic_retires_interpreter_cleanly_without_deadlock() -> Result<()> {
    let lua = Lua::new();
    let boom = lua.create_function(|_, ()| -> Result<()> {
        panic!("intentional callback panic");
    })?;
    lua.globals().set("boom", boom)?;

    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = lua.load("boom()").exec();
    }));
    assert!(caught.is_err());

    // Subsequent calls must NOT deadlock or panic; interpreter is cleanly retired.
    let after = lua.load("return 1 + 1").eval::<i64>();
    assert!(
        matches!(after, Err(Error::RuntimeError(ref msg)) if msg.contains("retired")),
        "expected retired error, got {after:?}"
    );
    Ok(())
}

#[test]
fn userdata_with_field_getters_setters_and_meta_fallback_does_not_leak_vm() -> Result<()> {
    use std::sync::atomic::AtomicBool;

    struct DropProbe(Arc<AtomicBool>);
    impl Drop for DropProbe {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    struct FancyUd {
        x: i64,
    }
    impl UserData for FancyUd {
        fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
            fields.add_field("tag", "fancy");
            fields.add_field_method_get("x", |_, this| Ok(this.x));
            fields.add_field_method_set("x", |_, this, v: i64| {
                this.x = v;
                Ok(())
            });
            fields.add_meta_field_with(MetaMethod::Index, |lua| {
                let fb = lua.create_table()?;
                fb.raw_set("fallback", 777i64)?;
                Ok(fb)
            });
            fields.add_meta_field_with(MetaMethod::NewIndex, |lua| lua.create_table());
        }

        fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
            methods.add_method("double", |_, this, ()| Ok(this.x * 2));
        }
    }

    let dropped = Arc::new(AtomicBool::new(false));
    {
        let lua = Lua::new();
        lua.set_app_data(DropProbe(Arc::clone(&dropped)));
        let ud = lua.create_userdata(FancyUd { x: 21 })?;
        lua.globals().set("ud", ud)?;
        let out: (i64, i64, String, i64) = lua
            .load("ud.x = 30; ud.extra = 99; return ud.x, ud:double(), ud.tag, ud.fallback")
            .eval()?;
        assert_eq!(out, (30, 60, "fancy".to_owned(), 777));
    }
    assert!(
        dropped.load(Ordering::SeqCst),
        "LuaInner leaked due to strong Arc<LuaInner> cycle in userdata __index/__newindex closure"
    );
    Ok(())
}

#[test]
fn top_level_table_inspection_and_env_setup_work_with_zero_fuel_per_call() -> Result<()> {
    let lua = Lua::new_with_limits(Limits::DEFAULT.with_fuel_per_call(0))?;
    let t = lua.create_table()?;
    t.raw_set("a", 1i64)?;
    t.raw_set("b", 2i64)?;
    assert!(!t.is_empty()?, "non-empty table must not report is_empty()");
    let pairs: Vec<(String, i64)> = t.pairs::<String, i64>().collect::<Result<_>>()?;
    assert_eq!(pairs, vec![("a".to_owned(), 1), ("b".to_owned(), 2)]);
    let env = lua.create_table()?;
    let f = lua.load("return x").set_environment(env).into_function()?;
    assert!(f.environment()?.is_some());
    Ok(())
}

#[test]
fn default_math_mode_is_deterministic_and_weak_tables_ephemerons_work() -> Result<()> {
    let lua = Lua::new();
    assert_eq!(lua.limits().math_mode, luagee_mlua::MathMode::Deterministic);

    // Weak values and ephemerons (`__mode = "k"` with value referencing key).
    let (v_after, k_chain_alive, k_cycle_dead): (bool, i64, bool) = lua
        .load(
            r#"
            local wv = setmetatable({}, { __mode = "v" })
            wv.keep = { "kept" }
            local anchor = wv.keep
            wv.drop = { "dropped" }

            local eph = setmetatable({}, { __mode = "k" })
            local root = { "root" }
            local mid = { "mid" }
            local leaf = { 42 }
            eph[root] = mid
            eph[mid] = leaf
            -- Unrooted key-value self-cycle must be collected under ephemeron semantics:
            do
                local k = {}
                eph[k] = { back = k }
            end
            mid = nil
            leaf = nil
            collectgarbage("collect")

            local count = 0
            for _ in pairs(eph) do count = count + 1 end
            assert(anchor ~= nil)
            return wv.drop == nil, eph[eph[root]][1], count == 2
            "#,
        )
        .eval()?;
    assert!(v_after, "weak value should have been collected");
    assert_eq!(k_chain_alive, 42, "rooted ephemeron chain must survive");
    assert!(k_cycle_dead, "unrooted ephemeron cycle must be collected");
    Ok(())
}

#[test]
fn callback_reentrant_loop_does_not_leak_vm_stack_slots() -> Result<()> {
    let lua = Lua::new_with_limits(
        Limits::DEFAULT
            .with_fuel_per_call(20_000_000)
            .with_fuel_per_tick(40_000_000),
    )?;
    let mt = lua.create_table()?;
    mt.raw_set(
        "__index",
        lua.load("return function(_, k) return k end")
            .eval::<Function>()?,
    )?;
    let proxy = lua.create_table()?;
    proxy.set_metatable(Some(mt))?;
    let inc: Function = lua.load("return function(x) return x + 1 end").eval()?;

    let proxy_cb = proxy.clone();
    let inc_cb = inc.clone();
    let looper = lua.create_function(move |_lua, n: i64| -> Result<i64> {
        let mut acc = 0i64;
        for i in 1..=n {
            let v: i64 = proxy_cb.get(i)?;
            let bumped: i64 = inc_cb.call(v)?;
            acc += bumped;
        }
        Ok(acc)
    })?;
    lua.globals().set("looper", looper)?;
    // 5000 iterations far exceeds Lua stack growth if slots were leaked per call/index.
    let total: i64 = lua.load("return looper(5000)").eval()?;
    assert_eq!(total, (1..=5000i64).map(|i| i + 1).sum::<i64>());
    Ok(())
}

#[test]
fn mutable_userdata_method_drops_borrow_before_into_lua_conversion() -> Result<()> {
    struct SelfReadingResult {
        ud: AnyUserData,
    }
    impl IntoLua for SelfReadingResult {
        fn into_lua(self, _lua: &Lua) -> Result<Value> {
            let val = self.ud.borrow::<CounterUd>()?.n;
            Ok(Value::Integer(val))
        }
    }

    struct CounterUd {
        n: i64,
    }
    impl UserData for CounterUd {
        fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
            methods.add_method_mut("bump_and_echo", |_lua, this, ud: AnyUserData| {
                this.n += 5;
                Ok(SelfReadingResult { ud })
            });
        }
    }

    let lua = Lua::new();
    let ud = lua.create_userdata(CounterUd { n: 10 })?;
    lua.globals().set("c", ud)?;
    let out: i64 = lua.load("return c:bump_and_echo(c)").eval()?;
    assert_eq!(out, 15);
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn nested_reentrant_callback_panic_caught_in_outer_callback_retires_cleanly() -> Result<()> {
    let lua = Lua::new();
    let inner_panic = lua.create_function(|_, ()| -> Result<()> {
        panic!("nested inner panic");
    })?;
    lua.globals().set("inner_panic", inner_panic)?;

    let outer = lua.create_function(|lua, ()| -> Result<i64> {
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = lua.load("inner_panic()").exec();
        }));
        assert!(caught.is_err());
        // Interpreter must now report retired rather than panicking or deadlocking.
        let probe = lua.load("return 1").eval::<i64>();
        assert!(
            matches!(probe, Err(Error::RuntimeError(ref m)) if m.contains("retired")),
            "expected retired inside outer callback, got {probe:?}"
        );
        Ok(42)
    })?;
    lua.globals().set("outer", outer)?;

    // Even though outer caught the Rust panic and returned Ok(42), Lua execution must abort as retired!
    let res = lua.load("return pcall(outer)").eval::<(bool, String)>();
    assert!(
        matches!(res, Err(Error::RuntimeError(ref m)) if m.contains("retired")),
        "expected outer Lua call to abort as retired, got {res:?}"
    );
    Ok(())
}

#[test]
fn userdata_meta_method_gc_deterministic_lifo_reentrant_resurrection_and_drop() -> Result<()> {
    struct FinalizedResource {
        id: i64,
        gc_log: Arc<Mutex<Vec<i64>>>,
        drop_log: Arc<Mutex<Vec<i64>>>,
    }

    impl Drop for FinalizedResource {
        fn drop(&mut self) {
            self.drop_log.lock().unwrap().push(self.id);
        }
    }

    impl UserData for FinalizedResource {
        fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
            methods.add_method("id", |_, this, ()| Ok(this.id));
            methods.add_meta_method_mut(MetaMethod::Gc, |lua, this, ()| {
                this.gc_log.lock().unwrap().push(this.id);
                // Reentrantly mutate Lua globals from inside `__gc`!
                let table: Table = lua.globals().get("gc_from_lua")?;
                table.push(this.id)?;
                Ok(())
            });
        }
    }

    let gc_log = Arc::new(Mutex::new(Vec::new()));
    let drop_log = Arc::new(Mutex::new(Vec::new()));

    let lua = Lua::new();
    lua.globals().set("gc_from_lua", lua.create_table()?)?;

    {
        let r1 = lua.create_userdata(FinalizedResource {
            id: 1,
            gc_log: Arc::clone(&gc_log),
            drop_log: Arc::clone(&drop_log),
        })?;
        let r2 = lua.create_userdata(FinalizedResource {
            id: 2,
            gc_log: Arc::clone(&gc_log),
            drop_log: Arc::clone(&drop_log),
        })?;
        let r3 = lua.create_userdata(FinalizedResource {
            id: 3,
            gc_log: Arc::clone(&gc_log),
            drop_log: Arc::clone(&drop_log),
        })?;
        lua.globals().set("r1", r1)?;
        lua.globals().set("r2", r2)?;
        lua.globals().set("r3", r3)?;
    }

    // Clear globals and run one GC cycle from Lua: `__gc` fires in strict LIFO [3, 2, 1].
    lua.load("r1, r2, r3 = nil; collectgarbage()").exec()?;
    assert_eq!(*gc_log.lock().unwrap(), vec![3, 2, 1]);
    let from_lua: Vec<i64> = lua.load("return gc_from_lua").eval()?;
    assert_eq!(from_lua, vec![3, 2, 1]);

    // Second GC cycle purely inside Lua collects the finalized userdata and runs Rust `Drop` (without re-running `__gc`).
    lua.load("collectgarbage()").exec()?;
    assert_eq!(*gc_log.lock().unwrap(), vec![3, 2, 1]);
    let mut dropped = drop_log.lock().unwrap().clone();
    dropped.sort();
    assert_eq!(dropped, vec![1, 2, 3]);

    // Resurrection inside MetaMethod::Gc keeps object alive and prevents second `__gc`.
    struct Resurrector {
        gc_count: Arc<AtomicUsize>,
    }
    impl UserData for Resurrector {
        fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
            methods.add_meta_function(MetaMethod::Gc, |lua, ud: AnyUserData| {
                let count = Arc::clone(&ud.borrow::<Resurrector>()?.gc_count);
                count.fetch_add(1, Ordering::SeqCst);
                lua.globals().set("saved_resurrector", ud)?;
                Ok(())
            });
        }
    }

    let count = Arc::new(AtomicUsize::new(0));
    {
        let r = lua.create_userdata(Resurrector {
            gc_count: Arc::clone(&count),
        })?;
        lua.globals().set("temp_res", r)?;
    }
    lua.load("temp_res = nil; collectgarbage()").exec()?;
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let alive: bool = lua.load("return saved_resurrector ~= nil").eval()?;
    assert!(alive);
    lua.load("saved_resurrector = nil; collectgarbage(); collectgarbage()")
        .exec()?;
    assert_eq!(count.load(Ordering::SeqCst), 1);

    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn userdata_meta_method_gc_send_across_threads_and_seed_determinism() -> Result<()> {
    struct StepItem {
        id: i64,
        log: Arc<Mutex<Vec<i64>>>,
    }
    impl UserData for StepItem {
        fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
            methods.add_meta_method(MetaMethod::Gc, |_, this, ()| {
                this.log.lock().unwrap().push(this.id);
                Ok(())
            });
        }
    }

    let run_with_keys = |keys: Keys| -> Result<Vec<i64>> {
        let log = Arc::new(Mutex::new(Vec::new()));
        let lua = Lua::new_with_limits_and_keys(
            Limits::DEFAULT
                .with_fuel_per_call(2_000_000)
                .with_fuel_per_tick(4_000_000),
            keys,
        )?;
        let log_for_ctor = Arc::clone(&log);
        let ctor = lua.create_function(move |lua, id: i64| {
            lua.create_userdata(StepItem {
                id,
                log: Arc::clone(&log_for_ctor),
            })
        })?;
        lua.globals().set("make_item", ctor)?;

        // Move the Lua handle across OS threads between creation and collection!
        let lua = std::thread::spawn(move || -> Result<Lua> {
            lua.load(
                r#"
                local keep = {}
                for i = 1, 40 do
                    local u = make_item(i)
                    if i % 2 == 0 then keep[#keep + 1] = u end
                end
                collectgarbage()
                keep = nil
                "#,
            )
            .exec()?;
            Ok(lua)
        })
        .join()
        .expect("worker thread 1 panicked")?;

        std::thread::spawn(move || -> Result<()> {
            lua.gc_collect()?;
            lua.gc_collect()?;
            Ok(())
        })
        .join()
        .expect("worker thread 2 panicked")?;

        let recorded = log.lock().unwrap().clone();
        Ok(recorded)
    };

    let out_a = run_with_keys(Keys {
        hash: [0x1111_2222_3333_4444, 0x5555_6666_7777_8888],
        random: 7,
    })?;
    let out_b = run_with_keys(Keys {
        hash: [0xdead_beef_cafe_babe, 0x0123_4567_89ab_cdef],
        random: 7,
    })?;

    // Odd ids 39, 37, ..., 1 finalized in first collect; even ids 40, 38, ..., 2 in second collect.
    let mut expected: Vec<i64> = (1..=40).rev().filter(|x| x % 2 == 1).collect();
    expected.extend((1..=40).rev().filter(|x| x % 2 == 0));
    assert_eq!(out_a, expected);
    assert_eq!(out_a, out_b);
    Ok(())
}

#[test]
fn callback_result_can_be_collected_after_lua_discards_it() -> Result<()> {
    let lua = Lua::new();
    lua.globals().set(
        "make_table",
        lua.create_function(|lua, ()| lua.create_table())?,
    )?;
    let reclaimed = lua
        .load(
            r#"
        local weak = setmetatable({}, { __mode = 'v' })
        weak[1] = make_table()
        collectgarbage()
        return weak[1] == nil
        "#,
        )
        .eval::<bool>()?;
    assert!(
        reclaimed,
        "the callback's dropped return handle still roots the table"
    );
    Ok(())
}
