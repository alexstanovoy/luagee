use luagee::{Keys, Limits, Lua, LuaError, Value};

const KEYS: Keys = Keys {
    hash: [17, 19],
    random: 0,
};

#[test]
fn freed_and_foreign_roots_cannot_overwrite_or_release_live_roots() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).unwrap();
    let keep_slab = lua.vm().alloc_root(Value::Nil).unwrap();
    let stale = lua.vm().alloc_root(Value::Nil).unwrap();
    lua.vm().free_root(stale);
    let table = lua.new_table().unwrap();
    let live = lua.vm().alloc_root(Value::Table(table)).unwrap();

    let mut other = Lua::new(Limits::DEFAULT, KEYS).unwrap();
    let _ = other.vm().alloc_root(Value::Nil).unwrap();
    let foreign = other.vm().alloc_root(Value::Nil).unwrap();

    for invalid in [stale, foreign] {
        assert_ne!(invalid, live);
        assert!(matches!(
            lua.vm().set_root(invalid, Value::Nil),
            Err(LuaError::Runtime(_))
        ));
        lua.vm().free_root(invalid);
    }
    lua.collect().unwrap();
    assert_eq!(lua.raw_get_unmetered(table, Value::Nil), Ok(Value::Nil));

    lua.vm().free_root(keep_slab);
    lua.vm().free_root(live);
    lua.collect().unwrap();
    let after_shrink = lua.vm().alloc_root(Value::Nil).unwrap();
    assert_ne!(keep_slab, after_shrink);
    assert!(matches!(
        lua.vm().set_root(keep_slab, Value::Nil),
        Err(LuaError::Runtime(_))
    ));
}
