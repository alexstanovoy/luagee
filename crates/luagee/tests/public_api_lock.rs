use std::borrow::Cow;

use luagee::{
    DebugInfo, FuncId, Keys, Limit, Limits, Loader, Lua, LuaError, ModuleName, ModuleSource,
    PcallOutcome, ResumeOutcome, RootId, StrId, TableId, ThreadId, ThreadStatusKind, Thrown,
    Traceback, UserdataId, Value, Vm,
};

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
    let live: RootId = lua.vm().alloc_root(Value::Table(table)).unwrap();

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

#[test]
fn public_handles_cross_threads_and_convert_to_values() {
    fn send<T: Send>() {}
    fn send_sync<T: Send + Sync>() {}
    fn converts<T: Into<Value>>() {}

    send::<Lua>();
    send::<Vm>();
    send::<Box<dyn Loader>>();
    send_sync::<Limit>();
    send_sync::<Limits>();
    send_sync::<Value>();
    send_sync::<TableId>();
    send_sync::<StrId>();
    send_sync::<FuncId>();
    send_sync::<ThreadId>();
    send_sync::<UserdataId>();
    send_sync::<RootId>();
    send_sync::<DebugInfo>();
    send_sync::<ThreadStatusKind>();
    send_sync::<PcallOutcome>();
    send_sync::<ResumeOutcome>();
    send_sync::<LuaError>();
    send_sync::<Thrown>();
    send_sync::<Traceback>();
    send_sync::<ModuleSource<'static>>();
    converts::<TableId>();
    converts::<StrId>();
    converts::<FuncId>();
    converts::<ThreadId>();
    converts::<UserdataId>();

    // This exhaustive match also prevents internal register types from escaping into Value.
    fn kind(value: Value) -> &'static str {
        match value {
            Value::Nil => "nil",
            Value::Boolean(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Table(_) => "table",
            Value::Function(_) => "function",
            Value::Userdata(_) => "userdata",
            Value::Thread(_) => "thread",
        }
    }

    let mut lua = Lua::new(Limits::DEFAULT, KEYS).unwrap();
    assert_eq!(kind(lua.globals().into()), "table");
    let entry = lua.load("entry", b"return 1").unwrap();
    let Value::Function(function) = entry else {
        panic!("Lua function")
    };
    assert_eq!(Value::from(function), entry);
    assert_eq!(kind(lua.create_thread(entry).unwrap().into()), "thread");
    let string = lua.string(b"hi").unwrap();
    let Value::String(id) = string else {
        panic!("Lua string")
    };
    assert_eq!(Value::from(id), string);
    let userdata = lua.userdata_typed((), None, 0).unwrap();
    let Value::Userdata(id) = userdata else {
        panic!("Lua userdata")
    };
    assert_eq!(Value::from(id), userdata);
}

#[test]
fn evolving_types_support_builders_and_matches_with_fallbacks() {
    let limits = Limits::DEFAULT
        .with_fuel_per_call(10_000)
        .with_call_depth(40);
    let mut lua = Lua::new(limits, KEYS).unwrap();
    assert_eq!(lua.limits(), limits);
    assert!(lua.memory() > 0);
    let function = lua.load("entry", b"return ...").unwrap();
    let DebugInfo {
        what, linedefined, ..
    } = lua.vm_ref().debug_info_of(function).unwrap();
    assert_eq!((what, linedefined), ("main", 0));

    let thread = lua.create_thread(function).unwrap();
    assert!(matches!(
        lua.vm_ref().thread_status(thread),
        Some(ThreadStatusKind::Fresh)
    ));
    assert!(matches!(
        lua.vm().resume_thread(thread, None, &[Value::Boolean(true)]),
        Ok(ResumeOutcome::Returned(values)) if values == [Value::Boolean(true)]
    ));
    let (outcome, _) = lua.pcall_with_handler(function, &[Value::Boolean(true)], Value::Nil);
    assert!(matches!(outcome, Ok(PcallOutcome::Ok(values)) if values == [Value::Boolean(true)]));

    fn display_as_error(error: &dyn std::error::Error) -> String {
        error.to_string()
    }
    let error = LuaError::runtime(Value::Number(42.0), Traceback::default(), false);
    assert_eq!(display_as_error(&error), "42");
    assert!(
        matches!(error, LuaError::Runtime(thrown) if matches!(*thrown, Thrown { value: Value::Number(42.0), .. }))
    );
    assert_eq!(
        display_as_error(&LuaError::Limit(Limit::Memory)),
        Limit::Memory.to_string()
    );
}

#[test]
fn module_loader_supports_legacy_owned_and_static_borrowed_source() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).unwrap();
    let module = "owned".parse::<ModuleName>().unwrap();
    let mut legacy = |_: &ModuleName| Some(b"return 42".to_vec());
    assert!(matches!(
        legacy.load_source(&module),
        Some(ModuleSource::Source(Cow::Owned(_)))
    ));
    lua.set_loader(legacy);
    assert_eq!(
        lua.exec("owned", b"return require('owned')"),
        Ok(vec![Value::Number(42.0)])
    );

    struct StaticLoader;
    impl Loader for StaticLoader {
        fn load(&mut self, _: &ModuleName) -> Option<Vec<u8>> {
            panic!("the VM should use the source entry point")
        }

        fn load_source(&mut self, _: &ModuleName) -> Option<ModuleSource<'static>> {
            Some(ModuleSource::Source(Cow::Borrowed(b"return 123")))
        }
    }
    lua.set_loader(StaticLoader);
    assert_eq!(
        lua.exec(
            "borrowed",
            b"return require('static'), dofile('static'), assert(loadfile('static'))()"
        ),
        Ok(vec![Value::Number(123.0); 3])
    );
}
