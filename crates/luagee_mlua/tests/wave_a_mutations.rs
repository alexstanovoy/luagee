use luagee_mlua::{
    AnyUserData, GcStress, Lua, MetaMethod, Result, UserData, UserDataFields, UserDataMethods,
};

#[test]
fn gc_stress_full_charges_for_collection_during_script_execution() -> Result<()> {
    let lua = Lua::new();
    let probe = lua.load("return 42").into_function()?;
    let run = || -> Result<u64> {
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        assert_eq!(probe.call::<i32>(())?, 42);
        Ok(before - lua.tick_fuel_left())
    };

    let normal_fuel = run()?;
    lua.set_gc_stress(GcStress::Full);
    assert!(run()? > normal_fuel);
    lua.set_gc_stress(GcStress::Off);
    assert_eq!(run()?, normal_fuel);
    Ok(())
}

#[test]
fn app_data_guards_format_the_borrowed_value() {
    let lua = Lua::new();
    lua.set_app_data(42u32);

    assert_eq!(format!("{:?}", lua.app_data_ref::<u32>().unwrap()), "42");
    {
        let mut value = lua.app_data_mut::<u32>().unwrap();
        assert_eq!(format!("{value:?}"), "42");
        *value = 43;
    }
    assert_eq!(lua.remove_app_data::<u32>(), Some(43));
}

#[test]
fn userdata_index_and_newindex_dispatch_to_registered_fallback_functions() -> Result<()> {
    struct Record(i32);
    impl UserData for Record {
        fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
            fields.add_meta_field_with(MetaMethod::Index, |lua| {
                lua.create_function(|_, (record, field): (AnyUserData, String)| {
                    let value = record.borrow::<Record>()?.0;
                    Ok((field == "total").then_some(value))
                })
            });
            fields.add_meta_field_with(MetaMethod::NewIndex, |lua| {
                lua.create_function(|_, (record, field, value): (AnyUserData, String, i32)| {
                    assert_eq!(field, "total");
                    record.borrow_mut::<Record>()?.0 = value;
                    Ok(())
                })
            });
        }
    }

    let lua = Lua::new();
    let record = lua.create_userdata(Record(10))?;
    lua.globals().set("record", record.clone())?;
    let (initial, updated, unknown): (i32, i32, Option<i32>) = lua
        .load("local initial = record.total; record.total = 74; return initial, record.total, record.unknown")
        .eval()?;
    assert_eq!((initial, updated, unknown), (10, 74, None));
    assert_eq!(record.borrow::<Record>()?.0, 74);
    Ok(())
}

#[test]
fn userdata_registry_installs_static_meta_fields_and_mutable_functions() -> Result<()> {
    struct Counter;
    impl UserData for Counter {
        fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
            fields.add_meta_field(MetaMethod::Len, 7);
        }

        fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
            let mut count = 0i32;
            methods.add_function_mut("next", move |_, ()| {
                count += 1;
                Ok(count)
            });
            let mut count = 10i32;
            methods.add_meta_function_mut(MetaMethod::Call, move |_, _: AnyUserData| {
                count += 1;
                Ok(count)
            });
        }
    }

    let lua = Lua::new();
    let first = lua.create_userdata(Counter)?;
    let second = lua.create_userdata(Counter)?;
    let metatable = first.metatable()?.unwrap();
    assert_eq!(metatable.raw_get::<_, i32>("__len")?, 7);
    assert_eq!(second.metatable()?, Some(metatable));

    lua.globals().set("first", first)?;
    lua.globals().set("second", second)?;
    let result: (i32, i32, i32, i32) = lua
        .load("return first.next(), second.next(), first(), second()")
        .eval()?;
    assert_eq!(result, (1, 2, 11, 12));
    Ok(())
}

#[test]
fn gc_metamethod_name_matches_lua_across_conversions() {
    let gc = MetaMethod::Gc;
    assert_eq!(gc.name(), "__gc");
    assert_eq!(gc.as_ref(), "__gc");
    assert_eq!(<&str>::from(gc), "__gc");
    assert_eq!(gc.to_string(), "__gc");
}
