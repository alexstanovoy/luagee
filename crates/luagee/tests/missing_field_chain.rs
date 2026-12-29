//! The hot loop's out-of-line `__index` walk must be indistinguishable from the general path.
use luagee::{Error, Keys, Limit, Limits, Lua, Value};
use std::sync::{Arc, Mutex};

const FUEL: u64 = 1 << 20;

/// `(head of a chain with `hops` `__index` tables, function reading its absent field three times)`.
fn chain(hops: u32) -> (Lua, Value, Value) {
    let keys = Keys {
        hash: [17, 19],
        random: 23,
    };
    let mut lua = Lua::new(Limits::DEFAULT.with_fuel_per_call(FUEL), keys).unwrap();
    let source = format!(
        "local o = {{}} for _ = 1, {hops} do o = setmetatable({{}}, {{__index = o}}) end
         return o, function(o) local a = o.absent local b = o.absent local c = o.absent return a, b, c end"
    );
    let made = lua.exec("=chain", source.as_bytes()).unwrap();
    lua.pin(made[0]).unwrap();
    lua.pin(made[1]).unwrap();
    (lua, made[0], made[1])
}

fn read(lua: &mut Lua, read: Value, head: Value, budget: u64) -> (Result<Vec<Value>, Error>, u64) {
    lua.call_with_budget(read, &[head], budget, Limit::FuelPerCall, false)
}

#[test]
fn missing_field_chain_needs_its_exact_fuel_cost() {
    for hops in [0, 1, 2, 3, 4, 15, 16, 17] {
        let (mut lua, head, function) = chain(hops);
        let (result, cost) = read(&mut lua, function, head, FUEL);
        assert_eq!(result.unwrap(), [Value::Nil; 3], "{hops} hops");
        for budget in 0..cost {
            let (result, _) = read(&mut lua, function, head, budget);
            assert!(
                matches!(result, Err(Error::Limit(Limit::FuelPerCall))),
                "{hops} hops succeeded on {budget} of {cost} fuel"
            );
        }
        assert!(
            read(&mut lua, function, head, cost).0.is_ok(),
            "{hops} hops at exact cost"
        );
    }
}

#[test]
fn observer_reports_every_missing_field_read_through_a_chain() {
    for hops in [0, 1, 3, 15, 16] {
        let (mut lua, head, function) = chain(hops);
        let (_, unobserved_cost) = read(&mut lua, function, head, FUEL);
        let Value::Table(watched) = head else {
            unreachable!("a chain head is a table")
        };
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        lua.vm()
            .observe_missing_reads(
                &[watched],
                Some(Arc::new(move |_, key| {
                    sink.lock().unwrap().push(key.to_vec())
                })),
            )
            .unwrap();
        let (_, observed_cost) = read(&mut lua, function, head, FUEL);
        assert_eq!(
            *seen.lock().unwrap(),
            vec![b"absent".to_vec(); 3],
            "{hops} hops"
        );
        assert_eq!(observed_cost, unobserved_cost, "{hops} hops");
    }
}
