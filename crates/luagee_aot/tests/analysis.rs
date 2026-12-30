//! Programs with more functions and tables than the analysis follows one by one. Compiled, they do what they do in the
//! interpreter, and spend the same fuel.

#![cfg(feature = "compiler")]

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use std::fmt::Write;

use support::{Program, check_all_modes};

fn program(name: &str, text: String) -> Program {
    Program {
        name: name.to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: format!("{name}.lua"),
        text: text.into_bytes(),
    }
}

/// Calls that may reach any of `count` functions, those of two tables or library functions among them.
fn many_functions(count: usize) -> String {
    let mut lua = "local plain, picked = {}, {}\n".to_owned();
    for i in 0..count {
        writeln!(lua, "plain[{}] = function(x) return x + {i} end", i + 1).expect("text");
        if i % 3 == 0 {
            writeln!(
                lua,
                "picked[#picked + 1] = function(x) return x * 2 - {i} end"
            )
            .expect("text");
        }
    }
    lua + "picked[#picked + 1] = math.abs
local function pick(i)
  if i % 2 == 0 then return plain[i % #plain + 1] end
  return picked[i % #picked + 1]
end
local total = 0
for i = 1, 5000 do total = (total + pick(i)(i)) % 1000003 end
print(total, #plain, #picked)
local seen = {}
for _, f in ipairs(plain) do seen[f] = true end
for _, f in ipairs(picked) do seen[f] = true end
local count = 0
for f in pairs(seen) do count = count + (type(f) == 'function' and 1 or 0) end
print(count)
"
}

#[test]
fn calls_that_may_reach_hundreds_of_functions_reach_the_right_one() {
    let programs = [("few", 20), ("many", 250)]
        .map(|(name, count)| program(&format!("functions_{name}"), many_functions(count)));
    check_all_modes("analysis_functions", &programs);
}
