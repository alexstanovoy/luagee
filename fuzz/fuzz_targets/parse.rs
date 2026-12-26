//! Any bytes as source, only compiled: the parser and compiler end in a function or a syntax error (or a source
//! bound), never a panic, say the same about the same bytes every time, and agree with `luagee_syntax::parse_and_check`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use luagee::{Error, Keys, Limit, Value};
use luagee_fuzz::{LIMITS, interpreter};

const KEYS: Keys = Keys {
    hash: [1, 2],
    random: 3,
};

fn compilation(result: Result<Value, Error>) -> Result<(), Error> {
    result.map(|value| {
        assert!(
            matches!(value, Value::Function(_)),
            "compilation returned {value:?}"
        )
    })
}

fuzz_target!(|data: &[u8]| {
    let (mut lua, _) = interpreter(KEYS);
    let first = lua.load("fuzz", data);
    let mut fuel = luagee_syntax::Fuel {
        left: u64::MAX,
        limit: Limit::FuelPerCall,
    };
    match &first {
        Ok(_) => {
            luagee_syntax::parse_and_check(data, &LIMITS, &mut fuel)
                .expect("parse_and_check rejected source that Lua::load accepted");
        }
        Err(Error::Syntax { line, message, .. }) => {
            let err = luagee_syntax::parse_and_check(data, &LIMITS, &mut fuel)
                .expect_err("parse_and_check accepted source that Lua::load rejected");
            assert_eq!(
                err.format_for_chunk("fuzz"),
                Some((*line, message.clone())),
                "parse_and_check disagreed with Lua::load"
            );
        }
        Err(Error::Limit(Limit::ModuleSize | Limit::ScriptsSize | Limit::Memory)) => {
            if data.len() <= LIMITS.module_size {
                let _ = luagee_syntax::parse_and_check(data, &LIMITS, &mut fuel);
            }
        }
        Err(error) => {
            panic!("compiling ended in neither a function nor a syntax error: {error:?}");
        }
    }
    let (mut again, _) = interpreter(KEYS);
    let second = again.load("fuzz", data);
    assert_eq!(
        compilation(first),
        compilation(second),
        "the same source compiled differently"
    );
    assert_eq!(lua.memory(), again.memory(), "compilation memory changed");
    assert_eq!(
        lua.tick_fuel_left(),
        again.tick_fuel_left(),
        "compilation fuel changed"
    );
});
