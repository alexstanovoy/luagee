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

/// Functions that each fill a table with what `makers` constructors make, records and a few objects, ask all of them for
/// the fields of each, and change some.
fn many_constructors(functions: usize, makers: usize) -> String {
    let mut lua = "local total, kept = 0, {}\n".to_owned();
    for f in 0..functions {
        writeln!(lua, "kept[{}] = function(all)", f + 1).expect("text");
        for m in 0..makers {
            let own = f * makers + m;
            let method = match m % 9 {
                0 => format!(", run = function(self, x) return self.kind * x + {own} end"),
                1 => ", name = 'x', next = {}".to_owned(),
                _ => String::new(),
            };
            let field = m % 5;
            writeln!(
                lua,
                "  all[#all + 1] = {{ kind = {m}, f{f}_{field} = {own}{method} }}"
            )
            .expect("text");
        }
        writeln!(
            lua,
            "  for i, o in ipairs(all) do
    total = total + o.kind + (o.f{f}_0 or 1) + (o.f{f}_1 or 2) + (o.f{f}_2 or 3) + (o.f{f}_3 or 4) + (o.f{f}_4 or 5)
    if o.run then total = total + o:run(i) end
    if o.next then o.next.last = o.name .. i end
    if i % 4 == 0 then o.kind, o.late_{f} = o.kind + 0.5, i end
  end
  return all
end"
        )
        .expect("text");
    }
    lua + "for round = 1, 3 do
  for i, fill in ipairs(kept) do
    local all = fill({})
    for _, o in ipairs(all) do
      total = total + o.kind
      if o.next then total = total + #o.next.last end
    end
    print(round, i, #all, total)
  end
end
"
}

#[test]
fn tables_of_more_constructors_than_are_kept_apart_keep_their_own_fields() {
    let programs = [("some", 1, 40), ("many", 2, 80)].map(|(name, functions, makers)| {
        let text = many_constructors(functions, makers);
        program(&format!("constructors_{name}"), text)
    });
    check_all_modes("analysis_constructors", &programs);
}
