//! Comprehensive tests for resumable `coroutine.yield` across all VM metamethods,
//! protected calls (`pcall`/`xpcall`), and resumable standard-library callbacks
//! (`tostring`, `table.sort`, `string.gsub`, `table.foreach`, `table.foreachi`, `table.move`),
//! plus GC stress, abandoned-coroutine memory reclamation, hostile limits, rejected boundaries,
//! and cross-seed / GC-stress / WASM determinism.

use std::sync::{Arc, Mutex};

use luagee::{Error, GcStress, Keys, Limit, Limits, Lua, Value, Vm};

const KEYS_A: Keys = Keys {
    hash: [0x1234_5678_9abc_def0, 0xfedc_ba98_7654_3210],
    random: 0x0bad_f00d_cafe_babe,
};

const KEYS_B: Keys = Keys {
    hash: [0xdead_beef_cafe_babe, 0x0123_4567_89ab_cdef],
    random: 0x0bad_f00d_cafe_babe,
};

const KEYS_C: Keys = Keys {
    hash: [0, 0],
    random: 0x0bad_f00d_cafe_babe,
};

const GC_MODES: [GcStress; 3] = [GcStress::Off, GcStress::Full, GcStress::Incremental];

#[test]
fn host_yield_results_resumes_metamethods_and_respects_native_boundaries() {
    for stress in GC_MODES {
        let mut lua = Lua::new(Limits::DEFAULT, KEYS_A).unwrap();
        lua.set_gc_stress(stress);
        let yield_values = lua
            .function(
                "yield_values",
                Arc::new(|vm, _| {
                    vm.yield_results(&[Value::Number(17.0), Value::Nil, Value::Boolean(false)])
                }),
            )
            .unwrap();
        lua.set_global("yield_values", yield_values).unwrap();
        let call_from_host = lua
            .function(
                "call_from_host",
                Arc::new(|vm, args| {
                    let function = vm.check_any(args, 0)?;
                    let results = vm.call(function, &[])?;
                    vm.results(&results)
                }),
            )
            .unwrap();
        lua.set_global("call_from_host", call_from_host).unwrap();
        lua.exec(
            "=host_yield",
            br##"
            local ok, err = pcall(yield_values)
            assert(not ok and err == "attempt to yield from outside a coroutine")

            local thread = coroutine.create(function()
                local object = setmetatable({}, {__add = yield_values})
                return 10 + (object + 1)
            end)
            local function expect_yield(...)
                local ok, number, hole, flag = ...
                assert(select("#", ...) == 4 and ok and number == 17 and hole == nil and flag == false)
            end
            expect_yield(coroutine.resume(thread))
            assert(coroutine.status(thread) == "suspended")
            local resumed, result = coroutine.resume(thread, 23, 99)
            assert(resumed and result == 33 and coroutine.status(thread) == "dead")

            thread = coroutine.create(function()
                call_from_host(yield_values)
            end)
            ok, err = coroutine.resume(thread)
            assert(not ok and err:find("attempt to yield across metamethod/C-call boundary", 1, true))
            assert(coroutine.status(thread) == "dead")
            "##,
        )
        .unwrap_or_else(|error| panic!("host yields under {stress:?}: {error}"));
    }
}

#[test]
fn errors_and_tracebacks_follow_lua_callers_across_continuation_boundaries() {
    for stress in GC_MODES {
        let mut lua = Lua::new(Limits::DEFAULT, KEYS_A).unwrap();
        lua.set_gc_stress(stress);
        lua.exec(
            "locations",
            br#"local function raise() error("wrong value", 2) end
            local function ordinary() raise() end
            local object = setmetatable({}, {__add = raise, __concat = raise})
            local function add() local value = object + object end
            local function concat() local value = object .. object end
            local function bad_tail() return table.sort(false) end
            local function call_tail() local result = bad_tail() end
            local ok, err = pcall(ordinary)
            assert(not ok and err == "locations:2: wrong value", err)
            ok, err = pcall(add)
            assert(not ok and err == "locations:4: wrong value", err)
            ok, err = pcall(concat)
            assert(not ok and err == "locations:5: wrong value", err)
            ok, err = pcall(raise)
            assert(not ok and err == "wrong value", err)
            ok, err = coroutine.resume(coroutine.create(raise))
            assert(not ok and err == "wrong value", err)
            ok, err = pcall(call_tail)
            assert(not ok and err == "locations:7: bad argument #1 to 'bad_tail' (table expected, got boolean)", err)
            ok, err = pcall(bad_tail)
            assert(not ok and err == "bad argument #1 to '?' (table expected, got boolean)", err)

            local function named() return (debug.traceback()) end
            local trace = named()
            assert(trace:find("in function 'named'", 1, true), trace)
            ok, trace = pcall(named)
            assert(ok and not trace:find("in function 'named'", 1, true), trace)
            "#,
        )
        .unwrap_or_else(|error| panic!("error locations under {stress:?}: {error}"));
        let boundary = lua.load("=boundary", b"return table.sort(false)").unwrap();
        assert!(matches!(
            lua.call(boundary, &[]),
            Err(Error::Runtime { message, .. }) if message == "bad argument #1 to '?' (table expected, got boolean)"
        ));
        let ordinary_tail = lua
            .load(
                "two_frames",
                b"local function invalid() return table.sort(false) end\nlocal result = invalid()\nreturn result",
            )
            .unwrap();
        assert!(matches!(
            lua.call(ordinary_tail, &[]),
            Err(Error::Runtime { message, .. }) if message == "two_frames:2: bad argument #1 to 'invalid' (table expected, got boolean)"
        ));
    }
}

#[test]
fn tostring_metamethod_forwards_multiple_results_through_protected_calls() {
    for stress in GC_MODES {
        run_capture(
            Limits::DEFAULT,
            KEYS_A,
            stress,
            r##"
            local boxed = setmetatable({}, {__tostring = function(self)
                local reply = coroutine.yield(self)
                return reply, nil, "tail"
            end})
            local thread = coroutine.create(function()
                return pcall(tostring, boxed)
            end)
            local ok, value = coroutine.resume(thread)
            assert(ok and value == boxed)
            local function check(...)
                local resumed, protected, first, hole, tail = ...
                assert(select("#", ...) == 5)
                assert(resumed and protected == true and first == 27 and hole == nil and tail == "tail")
            end
            check(coroutine.resume(thread, 27))
            assert(coroutine.status(thread) == "dead")
            "##,
        )
        .unwrap_or_else(|error| panic!("tostring under {stress:?}: {error}"));
    }
}

#[test]
fn concat_combines_primitive_runs_after_yielding_and_names_bad_operands() {
    for stress in GC_MODES {
        run_capture(
            Limits::DEFAULT,
            KEYS_A,
            stress,
            r#"
            local object = setmetatable({}, {__concat = function(left, right)
                assert(type(left) == "table" and right == "right")
                return coroutine.yield("concat")
            end})
            local prefix = setmetatable({}, {__concat = function(_, suffix)
                assert(suffix == "a2cmiddle")
                return "prefix:" .. suffix
            end})
            local thread = coroutine.create(function()
                local a, b, c, d = "a", 2, "c", "right"
                return prefix .. a .. b .. c .. object .. d
            end)
            local ok, value = coroutine.resume(thread)
            assert(ok and value == "concat")
            ok, value = coroutine.resume(thread, "middle")
            assert(ok and value == "prefix:a2cmiddle")

            local function bad_concat()
                do
                    local bad = false
                    bad = bad .. "joined"
                end
            end
            local success, message = pcall(bad_concat)
            assert(not success and message:find("attempt to concatenate local 'bad' (a boolean value)", 1, true), message)
            InvalidConcatOperand = false
            success, message = pcall(function() return InvalidConcatOperand .. "suffix" end)
            assert(not success and message:find("global 'InvalidConcatOperand' (a boolean value)", 1, true), message)
            "#,
        )
        .unwrap_or_else(|error| panic!("concat under {stress:?}: {error}"));
    }
}

#[test]
fn table_move_checks_equality_only_for_potential_rightward_overlap() {
    for stress in GC_MODES {
        run_capture(
            Limits::DEFAULT,
            KEYS_A,
            stress,
            r#"
            local calls = 0
            local mt = {__eq = function()
                calls = calls + 1
                return coroutine.yield("distinct tables")
            end}
            local source = setmetatable({"a", "b", "c"}, mt)
            local target = setmetatable({}, mt)
            table.move(source, 1, 3, 1, target)
            assert(calls == 0 and target[1] == "a" and target[3] == "c")
            table.move(source, 1, 3, 4, target)
            assert(calls == 0 and target[4] == "a" and target[6] == "c")
            local other = setmetatable({}, {__eq = function() error("wrong equality handler") end})
            table.move(source, 1, 3, 2, other)
            assert(calls == 0 and other[2] == "a" and other[4] == "c")
            local thread = coroutine.create(function()
                return rawequal(table.move(source, 1, 3, 3, target), target)
            end)
            local ok, value = coroutine.resume(thread)
            assert(ok and value == "distinct tables" and calls == 1)
            ok, value = coroutine.resume(thread, false)
            assert(ok and value and target[3] == "a" and target[4] == "b" and target[5] == "c")
            "#,
        )
        .unwrap_or_else(|error| panic!("table.move under {stress:?}: {error}"));
    }
}

#[test]
fn table_move_refuses_a_stalled_endpoint_before_writing() {
    for stress in GC_MODES {
        let mut lua = Lua::new(Limits::DEFAULT, KEYS_A).unwrap();
        lua.set_gc_stress(stress);
        let entry = lua
            .exec(
                "=move",
                br#"
                local source = {[-2147483648] = "copied"}
                destination = {"untouched"}
                return function() table.move(source, 2^53, 2^53 + 2, 1, destination) end
                "#,
            )
            .unwrap()[0];
        assert!(matches!(
            lua.call(entry, &[]),
            Err(Error::Limit(Limit::FuelPerCall | Limit::FuelPerTick))
        ));
        lua.begin_tick();
        lua.exec("=check_move", br#"assert(destination[1] == "untouched")"#)
            .unwrap();
    }
}

#[test]
fn foreachi_visits_a_singleton_and_skips_empty_arrays() {
    for stress in GC_MODES {
        run_capture(
            Limits::DEFAULT,
            KEYS_A,
            stress,
            r##"
            local function visit(index, value)
                return coroutine.yield(index, value)
            end
            assert(select("#", table.foreachi({}, visit)) == 0)
            local thread = coroutine.create(function()
                return table.foreachi({41}, visit)
            end)
            local ok, index, value = coroutine.resume(thread)
            assert(ok and index == 1 and value == 41)
            local resumed, stop = coroutine.resume(thread, false)
            assert(resumed and stop == false and coroutine.status(thread) == "dead")
            "##,
        )
        .unwrap_or_else(|error| panic!("table.foreachi under {stress:?}: {error}"));
    }
}

#[test]
fn primitive_sort_handles_partition_edges_for_numbers_and_strings() {
    for stress in GC_MODES {
        run_capture(
            Limits::DEFAULT.with_fuel_per_call(5_000_000).with_fuel_per_tick(5_000_000),
            KEYS_A,
            stress,
            r#"
            local inputs = {
                {2, 1}, {1, 2}, {3, 1, 2}, {4, 3, 2, 1}, {1, 2, 3, 4},
                {4, 4, 4, 4}, {4, 2, 1, 7, 6, 3, 5}, {3, 2, 3, 2, 1, 2, 3, 1},
                {"long prefix---c", "long prefix---a", "long prefix---e", "long prefix---b",
                 "long prefix---d", "long prefix---b"},
            }
            for _, input in ipairs(inputs) do
                local expected = {}
                for i = 1, #input do
                    local value, j = input[i], i
                    while j > 1 and value < expected[j - 1] do
                        expected[j] = expected[j - 1]
                        j = j - 1
                    end
                    expected[j] = value
                end
                table.sort(input)
                assert(#input == #expected)
                for i = 1, #expected do assert(input[i] == expected[i], "wrong sorted value at " .. i) end
            end
            "#,
        )
        .unwrap_or_else(|error| panic!("primitive sort under {stress:?}: {error}"));
    }
}

#[test]
fn sort_continuations_switch_back_to_primitives_and_release_finished_scan_values() {
    for stress in GC_MODES {
        run_capture(
            Limits::DEFAULT,
            KEYS_A,
            stress,
            r#"
            local values
            local mt = {__lt = function()
                assert(coroutine.yield("metamethod") == "continue")
                return false
            end}
            values = {setmetatable({}, mt), 2, setmetatable({}, mt)}
            local thread = coroutine.create(function() table.sort(values) end)
            local ok, phase = coroutine.resume(thread)
            assert(ok and phase == "metamethod")
            values[1], values[3] = 1, 3
            assert(coroutine.resume(thread, "continue"))
            assert(coroutine.status(thread) == "dead" and table.concat(values, ",") == "1,2,3")

            values = {{rank=2}, {rank=1}, {rank=3}, {rank=5}, {rank=4}}
            local observed = setmetatable({values[4]}, {__mode = "v"})
            local calls = 0
            table.sort(values, function(left, right)
                calls = calls + 1
                if calls == 7 then
                    values[3] = {rank = 5}
                elseif calls == 8 then
                    collectgarbage("collect")
                    assert(observed[1] == nil, "finished scan retained its old operand")
                end
                return left.rank < right.rank
            end)
            assert(calls == 9)
            for i = 1, 5 do assert(values[i].rank == i) end

            values = {{rank=3}, {rank=6}, {rank=2}, {rank=4}, {rank=1}, {rank=7}, {rank=5}}
            observed[1] = values[2]
            calls = 0
            table.sort(values, function(left, right)
                calls = calls + 1
                if calls == 6 then
                    assert(values[5].rank == 6)
                    values[5] = {rank = 6}
                    collectgarbage("collect")
                    assert(observed[1] == nil, "completed swap retained its old operand")
                end
                return left.rank < right.rank
            end)
            for i = 1, 7 do assert(values[i].rank == i) end
            "#,
        )
        .unwrap_or_else(|error| panic!("sort continuations under {stress:?}: {error}"));
    }
}

#[test]
fn gsub_counts_fast_replacements_and_advances_past_empty_table_matches() {
    for stress in GC_MODES {
        run_capture(
            Limits::DEFAULT,
            KEYS_A,
            stress,
            r#"
            local text, count = string.gsub("ababa", "a", 17, 2)
            assert(text == "17b17ba" and count == 2)
            text, count = string.gsub("ababa", "a", {a = "x"}, 2)
            assert(text == "xbxba" and count == 2)
            text, count = string.gsub("ab", "()", setmetatable({[1] = "<", [3] = ">"}, {}))
            assert(text == "<ab>" and count == 3)
            text, count = string.gsub("ab", "()", setmetatable({}, {__index = { [1] = "<", [3] = ">" }}))
            assert(text == "<ab>" and count == 3)
            "#,
        )
        .unwrap_or_else(|error| panic!("gsub under {stress:?}: {error}"));
    }
}

#[test]
fn resumed_comparisons_keep_named_locals_and_release_each_temporary_operand() {
    run_capture(
        Limits::DEFAULT,
        KEYS_A,
        GcStress::Full,
        r#"
        local finalized = 0
        local anchor = newproxy(true)
        local mt = getmetatable(anchor)
        mt.__gc = function() finalized = finalized + 1 end
        mt.__eq = function() return coroutine.yield("compare") end
        local function make() return newproxy(anchor) end
        local function run(case)
            local keep, left, right = 313, anchor, make()
            if case == 1 then
                if make() == right then return finalized, keep, left, right end
            elseif case == 2 then
                if left == make() then return finalized, keep, left, right end
            else
                if left == right then return finalized, keep, left, right end
            end
        end
        for case = 1, 3 do
            collectgarbage("collect")
            local before = finalized
            local thread = coroutine.create(run)
            local ok, event = coroutine.resume(thread, case)
            assert(ok and event == "compare")
            local resumed, count, keep, left, right = coroutine.resume(thread, true)
            assert(resumed and keep == 313 and rawequal(left, anchor) and type(right) == "userdata")
            local expected = before + (case <= 2 and 1 or 0)
            assert(count == expected, "wrong operand lifetime at case " .. case)
        end
        "#,
    )
    .unwrap();
}

#[test]
fn bytecode_reads_preserve_receivers_through_cold_fields_and_cached_tombstones() {
    for stress in GC_MODES {
        run_capture(
            Limits::DEFAULT,
            KEYS_A,
            stress,
            r#"
            local function method(self, offset) return self.answer + offset end
            local object = {first = 0, answer = 17, method = method}
            local function call(amount) return object:method(amount) end
            assert(call(2) == 19)
            assert(call(3) == 20)
            local function read(target)
                local untouched, field = 31, target.answer
                return untouched, field
            end
            for _ = 1, 2 do
                local untouched, field = read(object)
                assert(untouched == 31 and field == 17)
            end
            object.method = nil
            setmetatable(object, {__index = {method = method}})
            assert(call(6) == 23)
            local writes = 0
            getmetatable(object).__newindex = function() writes = writes + 1 end
            object.answer = 31
            object.missing = true
            assert(writes == 1 and call(6) == 37 and rawget(object, "missing") == nil)

            local observed = setmetatable({}, {__mode = "v"})
            local function receiver()
                local table = {}
                observed[1] = table
                return table
            end
            local function argument()
                collectgarbage("collect")
                assert(observed[1] ~= nil, "method receiver lost before evaluating arguments")
                return 19
            end
            local function absent()
                -- Give SELF a high destination register in a small caller.
                local a,b,c,d,e,f,g,h,i,j,k,l,m,n,o,p,q,r,s,t,u,v,w,x,y,z
                local actual_argument = argument
                return receiver():absent(actual_argument())
            end
            local ok, err = pcall(absent)
            assert(not ok and err:find("attempt to call method 'absent' (a nil value)", 1, true), err)

            local sparse = setmetatable({11, 22, 33}, {__index = function(_, key)
                assert(key == 2)
                return 20
            end})
            sparse[2] = nil
            local index = 2
            assert(sparse[index] == 20)
            "#,
        )
        .unwrap_or_else(|error| panic!("method lookup under {stress:?}: {error}"));
    }
}

#[test]
fn primitive_coercion_and_comparison_preserve_operands_and_argument_errors() {
    for stress in GC_MODES {
        run_capture(
            Limits::DEFAULT,
            KEYS_A,
            stress,
            r#"
            local function arithmetic(text, rhs)
                local bonus, sum, negative = 10, text + rhs, -text
                return sum + bonus, negative
            end
            local function compare(a, b, equal)
                return a < b, b < a, a < equal, a <= equal, a <= b, b <= a
            end
            local total, negative = arithmetic("12", 7)
            assert(total == 29 and negative == -12)
            for _, values in ipairs({{1, 2, 1}, {"alpha", "beta", "alpha"}}) do
                local lt, reversed, same, le, lower, higher = compare(unpack(values))
                assert(lt and not reversed and not same and le and lower and not higher)
            end

            local function invalid(operation)
                local invalid = false
                local result
                if operation == 1 then result = 3 + invalid
                elseif operation == 2 then result = -invalid
                elseif operation == 3 then result = #invalid
                elseif operation == 4 then result = invalid.field
                else invalid.field = 12 end
                return result
            end
            for operation = 1, 5 do
                local ok, message = pcall(invalid, operation)
                assert(not ok and message:find("local 'invalid' (a boolean value)", 1, true), message)
            end
            InvalidOperand = false
            local operations = {
                function() return InvalidOperand + 3 end,
                function() return -InvalidOperand end,
                function() return #InvalidOperand end,
                function() return InvalidOperand.property end,
                function() do local object = false; object.property = 12 end end,
            }
            for i, operation in ipairs(operations) do
                local ok, message = pcall(operation)
                local name = i < 5 and "global 'InvalidOperand'" or "local 'object'"
                assert(not ok and message:find(name, 1, true), message)
            end
            local function invalid_literal(value) return value + "not numeric" end
            local ok, message = pcall(invalid_literal, 3)
            assert(not ok and message:find("attempt to perform arithmetic on a string value", 1, true), message)
            -- The local ends immediately after the failing instruction.
            local scoped = {
                function() do local operand = false; operand = operand + 3 end end,
                function() do local operand = false; operand = -operand end end,
                function() do local operand = false; operand = #operand end end,
                function() do local operand = false; operand = operand.field end end,
            }
            for _, operation in ipairs(scoped) do
                ok, message = pcall(operation)
                assert(not ok and message:find("local 'operand' (a boolean value)", 1, true), message)
            end
            "#,
        )
        .unwrap_or_else(|error| panic!("primitive operations under {stress:?}: {error}"));
    }
}

#[test]
fn error_handler_can_collect_after_a_tail_callee_fails_to_enter() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS_A).unwrap();
    let lower_depth = lua
        .function(
            "lower_depth",
            Arc::new(|vm, _| {
                vm.set_limits(Limits::DEFAULT.with_call_depth(0))?;
                Ok(0)
            }),
        )
        .unwrap();
    let inspect = lua
        .function(
            "inspect",
            Arc::new(|vm, args| {
                let error = vm.check_any(args, 0)?;
                let activation = vm.debug_info_at(0).expect("failing Lua frame");
                let function = activation.func.expect("failing Lua function");
                vm.gc_collect()?;
                let metadata = vm
                    .debug_info_of(function)
                    .expect("failing frame still roots its function");
                assert_eq!(metadata.linedefined, activation.linedefined);
                vm.set_limits(Limits::DEFAULT)?;
                vm.results(&[error])
            }),
        )
        .unwrap();
    lua.set_global("lower_depth", lower_depth).unwrap();
    lua.set_global("inspect", inspect).unwrap();
    lua.exec(
        "tail_error",
        br#"
        local function target() error("unexpected tail call") end
        local ok, err = xpcall(function()
            lower_depth()
            return target()
        end, inspect)
        assert(not ok and err:find("stack overflow", 1, true), err)
        "#,
    )
    .unwrap();
}

#[test]
fn a_native_newindex_error_names_the_receiver_at_the_faulting_instruction() {
    for stress in GC_MODES {
        let mut lua = Lua::new(Limits::DEFAULT, KEYS_A).unwrap();
        lua.set_gc_stress(stress);
        let reject = lua
            .function(
                "reject",
                Arc::new(|vm, _| Err(vm.error("attempt to write a string value"))),
            )
            .unwrap();
        lua.set_global("reject_write", reject).unwrap();
        lua.exec(
            "reject_newindex",
            br#"
            getmetatable("").__newindex = reject_write
            local function write()
                do
                    local receiver = "value"
                    receiver.field = 13
                end
            end
            local ok, message = pcall(write)
            assert(not ok and message:find("attempt to write local 'receiver' (a string value)", 1, true), message)
            "#,
        )
        .unwrap_or_else(|error| panic!("named __newindex error under {stress:?}: {error}"));
    }
}

#[test]
fn ordinary_returns_pad_a_missing_result_and_drop_an_ignored_result() {
    run_capture(
        Limits::DEFAULT,
        KEYS_A,
        GcStress::Full,
        r#"
        local function empty(unused)
            do local expired = 23 end
            return
        end
        local padded = empty(17)
        assert(padded == nil)

        local finalized = false
        local function allocate()
            local proxy = newproxy(true)
            getmetatable(proxy).__gc = function() finalized = true end
            return proxy
        end
        local function discard()
            allocate()
            return finalized
        end
        assert(discard(), "an ignored return remained on the stack")
        "#,
    )
    .unwrap();
}

#[test]
fn error_handler_keeps_failed_finalizer_locals_alive_until_unwind() {
    for stress in GC_MODES {
        run_capture(
            Limits::DEFAULT,
            KEYS_A,
            stress,
            r#"
            local observed = setmetatable({}, {__mode = "v"})
            local ok, result = xpcall(function()
                local proxy = newproxy(true)
                getmetatable(proxy).__gc = function()
                    local payload = {}
                    observed[1] = payload
                    error("finalizer failed", 0)
                end
                proxy = nil
                collectgarbage("collect")
            end, function(message)
                collectgarbage("collect")
                assert(observed[1] ~= nil, "finalizer frame was unwound before the handler")
                return message
            end)
            assert(not ok and result == "finalizer failed", result)
            collectgarbage("collect")
            assert(observed[1] == nil)
            "#,
        )
        .unwrap_or_else(|error| panic!("finalizer unwind under {stress:?}: {error}"));
    }
}

#[test]
fn wide_constant_indices_preserve_global_and_method_results() {
    use std::fmt::Write as _;

    let mut lua = Lua::new(
        Limits::DEFAULT
            .with_fuel_per_call(5_000_000)
            .with_fuel_per_tick(10_000_000),
        KEYS_A,
    )
    .unwrap();
    let mut source = String::from("do local filler = {");
    for number in 0..=u16::MAX {
        write!(source, "{number},").unwrap();
    }
    source.push_str(
        r#"} end
        local before, picked = 13, WideGlobal
        WideWritten = picked
        local object = {value = 37}
        function object:wide_method(offset) return self.value + offset end
        return before, picked, object:wide_method(5)
        "#,
    );
    lua.set_global("WideGlobal", Value::Number(17.0)).unwrap();
    assert_eq!(
        lua.exec("wide_constants", source.as_bytes()).unwrap(),
        [
            Value::Number(13.0),
            Value::Number(17.0),
            Value::Number(42.0)
        ]
    );
    assert_eq!(
        lua.exec("check_wide_write", b"return WideWritten").unwrap(),
        [Value::Number(17.0)]
    );
}

#[test]
fn dead_coroutines_release_results_while_the_thread_handle_stays_live() {
    for stress in GC_MODES {
        run_capture(
            Limits::DEFAULT,
            KEYS_A,
            stress,
            r##"
            local watched = setmetatable({}, {__mode = "v"})
            local thread = coroutine.create(function()
                local object, hole, flag = coroutine.yield("ready")
                watched[1] = object
                return object, hole, flag
            end)
            local ok, phase = coroutine.resume(thread)
            assert(ok and phase == "ready")
            local function complete(...)
                local resumed, object, hole, flag = ...
                assert(select("#", ...) == 4 and resumed and type(object) == "table" and hole == nil and flag == false)
            end
            complete(coroutine.resume(thread, {}, nil, false))
            collectgarbage("collect")
            assert(coroutine.status(thread) == "dead" and watched[1] == nil)

            local tail = coroutine.create(function() return coroutine.yield("tail") end)
            ok, phase = coroutine.resume(tail)
            assert(ok and phase == "tail")
            complete(coroutine.resume(tail, {}, nil, false))
            "##,
        )
        .unwrap_or_else(|error| panic!("dead coroutine storage under {stress:?}: {error}"));
    }
}

#[test]
fn completed_comparison_does_not_root_its_discarded_result() {
    let source = r#"
        local observed = setmetatable({}, {__mode = "v"})
        local mt = {__eq = function()
            coroutine.yield("compare")
            local result = {}
            observed[1] = result
            return result
        end}
        local a, b = setmetatable({}, mt), setmetatable({}, mt)
        local thread = coroutine.create(function()
            if a == b then
                local allocation = {}
                return observed[1] == nil
            end
            return false
        end)
        local ok, value = coroutine.resume(thread)
        assert(ok and value == "compare")
        ok, value = coroutine.resume(thread)
        assert(ok and value, "discarded comparison result survived collection")
    "#;
    run_capture(Limits::DEFAULT, KEYS_A, GcStress::Full, source).unwrap();
}

#[test]
fn sort_preserves_comparison_operands_when_the_callback_mutates_the_table() {
    let source = r#"
        local values = {2, 1}
        local thread = coroutine.create(function()
            table.sort(values, function(a, b)
                coroutine.yield(a, b)
                return a < b
            end)
        end)
        local ok, a, b = coroutine.resume(thread)
        assert(ok and a == 1 and b == 2)
        values[1], values[2] = 88, 99
        assert(coroutine.resume(thread))
        assert(values[1] == 1 and values[2] == 2, "swap lost the compared values")

        values = {1, 2, 3}
        local comparisons = 0
        table.sort(values, function(a, b)
            comparisons = comparisons + 1
            if comparisons == 2 then values[2] = 100 end
            if comparisons == 3 then assert(a == 3 and b == 2, "middle value was reread") end
            return a < b
        end)
        assert(comparisons == 3 and values[2] == 100)
    "#;
    run_capture(Limits::DEFAULT, KEYS_A, GcStress::Full, source).unwrap();
}

#[test]
fn protected_handler_and_foreach_callbacks_must_be_functions() {
    let source = r#"
        local ran = false
        local function body() ran = true end
        local callable = setmetatable({}, {__call = body})
        for _, builtin in ipairs({xpcall, table.foreach, table.foreachi}) do
            local arg = builtin == xpcall and body or {}
            for _, callback in ipairs({false, callable}) do
                local ok, message = pcall(builtin, arg, callback)
                assert(not ok and message:find("function expected", 1, true), "accepted nonfunction callback")
            end
            local ok, message = pcall(builtin, arg)
            assert(not ok and message:find("function expected", 1, true), "accepted missing callback")
            ok, message = pcall(builtin, arg, nil)
            assert(not ok and message:find("function expected", 1, true), "accepted nil callback")
        end
        assert(not ran)
    "#;
    run_capture(Limits::DEFAULT, KEYS_A, GcStress::Off, source).unwrap();
}

fn run_capture(
    limits: Limits,
    keys: Keys,
    stress: GcStress,
    source: &str,
) -> Result<(String, u64, usize), Error> {
    let mut lua = Lua::new(limits, keys)?;
    lua.set_gc_stress(stress);
    let printed = Arc::new(Mutex::new(Vec::new()));
    let sink = printed.clone();
    lua.set_print(Box::new(move |bytes| {
        sink.lock().unwrap().extend_from_slice(bytes);
    }));
    lua.exec("yield_continuations", source.as_bytes())?;
    let out = String::from_utf8(std::mem::take(&mut *printed.lock().unwrap())).expect("utf8");
    let fuel = limits.fuel_per_tick - lua.tick_fuel_left();
    let mem = lua.memory();
    Ok((out, fuel, mem))
}

#[test]
fn all_vm_metamethods_yield_resume_and_traceback_unwinding() {
    let script = r#"
        local function drive(fn, reply)
            local co = coroutine.create(fn)
            local yields = {}
            local send = nil
            while true do
                local r
                if send ~= nil then
                    r = {coroutine.resume(co, unpack(send))}
                else
                    r = {coroutine.resume(co)}
                end
                if not r[1] then
                    return false, r[2], yields
                end
                if coroutine.status(co) == "dead" then
                    return true, r, yields
                end
                yields[#yields + 1] = r[2]
                if reply then
                    send = {reply(r[2], #yields)}
                else
                    send = {r[2]}
                end
            end
        end

        -- 1. All arithmetic & unary metamethods with multiple yields per call
        local function num(v)
            return setmetatable({v = v}, {
                __add = function(a, b)
                    local x = coroutine.yield("add1")
                    local y = coroutine.yield("add2:" .. x)
                    return a.v + b.v + y
                end,
                __sub = function(a, b) return a.v - b.v + coroutine.yield("sub") end,
                __mul = function(a, b) return a.v * b.v + coroutine.yield("mul") end,
                __div = function(a, b) return a.v / b.v + coroutine.yield("div") end,
                __mod = function(a, b) return a.v % b.v + coroutine.yield("mod") end,
                __pow = function(a, b) return a.v ^ b.v + coroutine.yield("pow") end,
                __unm = function(a) return -a.v + coroutine.yield("unm") end,
            })
        end
        local ok, r, ys = drive(function()
            local a, b = num(12), num(5)
            return a + b, a - b, a * b, a / b, a % b, a ^ b, -a
        end, function(tag, i)
            if tag == "add1" then return "mid" end
            return i
        end)
        assert(ok)
        assert(r[2] == 19 and r[3] == 10 and r[4] == 64 and r[5] == 7.4 and r[6] == 8 and r[7] == 248839 and r[8] == -4)
        assert(table.concat(ys, ",") == "add1,add2:mid,sub,mul,div,mod,pow,unm")

        -- 2. __len (userdata) & multi-operand __concat (including error mid-chain after yielding)
        local u = newproxy(true)
        getmetatable(u).__len = function()
            return 10 + coroutine.yield("len")
        end
        local cat_mt = {
            __concat = function(a, b)
                local sa = type(a) == "table" and a.s or tostring(a)
                local sb = type(b) == "table" and b.s or tostring(b)
                local sep = coroutine.yield("cat:" .. sa .. ":" .. sb)
                if sep == "ERR" then error("concat_boom") end
                return setmetatable({s = sa .. sep .. sb}, getmetatable(type(a) == "table" and a or b))
            end,
        }
        local function bx(s) return setmetatable({s = s}, cat_mt) end
        local ok2, r2, ys2 = drive(function()
            local joined = bx("1") .. "2" .. 3 .. bx("4") .. bx("5")
            local ok_err, err_msg = pcall(function()
                return bx("X") .. bx("Y") .. bx("Z")
            end)
            return #u, joined.s, ok_err, (tostring(err_msg):gsub("^.-:%d+: ", ""))
        end, function(tag)
            if tag == "len" then return 7 end
            if tag == "cat:X:Y-Z" then return "ERR" end
            return "-"
        end)
        assert(ok2)
        assert(r2[2] == 17)
        assert(r2[3] == "1-2-3-4-5")
        assert(r2[4] == false and r2[5] == "concat_boom")
        assert(table.concat(ys2, ",") == "cat:4:5,cat:3:4-5,cat:2:3-4-5,cat:1:2-3-4-5,cat:Y:Z,cat:X:Y-Z,len")

        -- 3. Comparisons: __eq, ~=, __lt, >, __le, >=, and Lua 5.1 <= fallback via not __lt(b, a)
        local cmt = {
            __eq = function(a, b) coroutine.yield("eq") return a.v == b.v end,
            __lt = function(a, b) coroutine.yield("lt") return a.v < b.v end,
            __le = function(a, b) coroutine.yield("le") return a.v <= b.v end,
        }
        local fbmt = {
            __lt = function(a, b) coroutine.yield("fb_lt:" .. a.v .. ":" .. b.v) return a.v < b.v end,
        }
        local function cv(v) return setmetatable({v = v}, cmt) end
        local function fv(v) return setmetatable({v = v}, fbmt) end
        local ok3, r3, ys3 = drive(function()
            assert(cv(1) == cv(1))
            assert(not (cv(1) == cv(2)))
            assert(cv(1) ~= cv(2))
            assert(not (cv(2) ~= cv(2)))
            assert(cv(1) < cv(2))
            assert(cv(3) > cv(2))
            assert(cv(2) <= cv(2))
            assert(cv(3) >= cv(2))
            assert(fv(2) <= fv(2))
            assert(not (fv(3) <= fv(2)))
            assert(fv(3) >= fv(3))
            assert(not (fv(2) >= fv(3)))
            return "cmp_ok"
        end)
        assert(ok3 and r3[2] == "cmp_ok" and #ys3 == 12)

        -- 4. __index / __newindex chained + SelfMethod + global _G metatable
        local writes = {}
        local leaf = setmetatable({}, {
            __index = function(t, k)
                local tag = coroutine.yield("idx:" .. k)
                if k == "talk" then
                    return function(self, msg)
                        return self.id .. ":" .. msg .. ":" .. coroutine.yield("talk:" .. msg)
                    end
                end
                return k .. "=" .. tag
            end,
            __newindex = function(t, k, v)
                writes[#writes + 1] = k .. "=" .. v .. ":" .. coroutine.yield("newidx:" .. k)
            end,
        })
        local mid = setmetatable({}, {__index = leaf, __newindex = leaf})
        local obj = setmetatable({id = "O"}, {__index = mid, __newindex = mid})
        local env = setmetatable({
            assert = assert, coroutine = coroutine, setmetatable = setmetatable,
            obj = obj,
        }, {
            __index = function(t, k)
                return "G:" .. k .. ":" .. coroutine.yield("gidx:" .. k)
            end,
            __newindex = function(t, k, v)
                writes[#writes + 1] = "G:" .. k .. "=" .. v .. ":" .. coroutine.yield("gnew:" .. k)
            end,
        })
        local env_fn = setfenv(function()
            local a = obj.foo
            local b = obj:talk("hi")
            obj.bar = 99
            local g = missing_global
            assigned_global = 7
            return a, b, g
        end, env)
        local ok4, r4, ys4 = drive(env_fn, function(tag) return "ok(" .. tag .. ")" end)
        assert(ok4)
        assert(r4[2] == "foo=ok(idx:foo)")
        assert(r4[3] == "O:hi:ok(talk:hi)")
        assert(r4[4] == "G:missing_global:ok(gidx:missing_global)")
        assert(table.concat(writes, "|") == "bar=99:ok(newidx:bar)|G:assigned_global=7:ok(gnew:assigned_global)")
        assert(#ys4 == 6)

        -- 5. Chained __call (t1 -> t2 -> fn) + TAILCALL + generic for (TFORLOOP)
        local fn_call = function(t2, t1, arg)
            local x = coroutine.yield("chained_call:" .. arg)
            return t2.n .. ">" .. t1.n .. ":" .. arg .. ":" .. x
        end
        local c2 = setmetatable({n = "C2"}, {__call = fn_call})
        local c1 = setmetatable({n = "C1"}, {__call = c2})
        local function tail_invoke(x)
            return c1(x)
        end
        local function my_iter(lim, i)
            i = i + 1
            if i <= lim then
                return i, coroutine.yield("for:" .. i)
            end
        end
        local ok5, r5, ys5 = drive(function()
            local acc = {}
            for i, v in my_iter, 3, 0 do
                acc[#acc + 1] = i .. "=" .. v
            end
            return tail_invoke("Q"), table.concat(acc, ",")
        end, function(tag) return "R_" .. tag end)
        assert(ok5)
        assert(r5[2] == "C2>C1:Q:R_chained_call:Q")
        assert(r5[3] == "1=R_for:1,2=R_for:2,3=R_for:3")
        assert(#ys5 == 4)

        -- 6. Error traceback fidelity after yielding & resuming inside a metamethod
        local boom_tbl = setmetatable({}, {
            __add = function()
                coroutine.yield("about_to_error")
                error("post_yield_mm_error")
            end,
        })
        local function helper_add()
            local res = boom_tbl + 1
            return res
        end
        local ok6, r6 = drive(function()
            local captured_tb
            local ok_x, err_x = xpcall(function()
                local v = helper_add()
                return v
            end, function(e)
                captured_tb = debug.traceback(tostring(e), 1)
                return e
            end)
            return ok_x, err_x, captured_tb
        end)
        assert(ok6)
        assert(r6[2] == false)
        assert(tostring(r6[3]):find("post_yield_mm_error", 1, true))
        assert(r6[4]:find("helper_add", 1, true), "traceback missing caller helper_add: " .. tostring(r6[4]))
        assert(r6[4]:find("__add", 1, true), "traceback missing metamethod __add: " .. tostring(r6[4]))
        print("ALL_VM_MM_OK")
    "#;
    let (out, _, _) = run_capture(Limits::DEFAULT, KEYS_A, GcStress::Off, script).expect("runs");
    assert_eq!(out, "ALL_VM_MM_OK\n");
}

#[test]
fn pcall_xpcall_nested_yields_and_handler_boundary() {
    let script = r#"
        local mt = {
            __add = function(a, b)
                assert(coroutine.isyieldable())
                local v = coroutine.yield("mm:" .. a.v .. ":" .. b)
                if v == "err" then error("inner_mm_err") end
                return a.v + b + v
            end,
        }
        local box = setmetatable({v = 10}, mt)

        local co = coroutine.create(function()
            assert(coroutine.isyieldable())
            -- Nested pcall -> xpcall -> pcall -> __add -> yield x2
            local ok1, ok2, ok3, val = pcall(function()
                assert(coroutine.isyieldable())
                return xpcall(function()
                    assert(coroutine.isyieldable())
                    return pcall(function()
                        local x = box + 5
                        local y = coroutine.yield("after_mm:" .. x)
                        return x + y
                    end)
                end, function(e) return "unexpected:" .. tostring(e) end)
            end)
            assert(ok1 and ok2 and ok3 and val == 125)

            -- Error inside nested __add after yield unwinds cleanly to xpcall handler
            local ok4, handled = xpcall(function()
                return box + 1
            end, function(e)
                assert(not coroutine.isyieldable(), "xpcall error handler must not be yieldable")
                return "caught:" .. tostring(e):gsub("^.-:%d+: ", "")
            end)
            assert(ok4 == false and handled == "caught:inner_mm_err")

            -- Yielding inside xpcall error handler fails cleanly with "error in error handling"
            local ok5, err5 = xpcall(function()
                coroutine.yield("before_errh_yield")
                error("trigger_errh")
            end, function()
                coroutine.yield("illegal_in_errh")
                return "never"
            end)
            assert(ok5 == false and err5 == "error in error handling")

            -- Returning multiple values through pcall after yield
            local ok6, a, b, c = pcall(function()
                local x, y = coroutine.yield("multi")
                return x, y, x + y
            end)
            assert(ok6 and a == 3 and b == 4 and c == 7)
            return "nested_done"
        end)

        local s, v
        s, v = coroutine.resume(co); assert(s and v == "mm:10:5")
        s, v = coroutine.resume(co, 10); assert(s and v == "after_mm:25")
        s, v = coroutine.resume(co, 100); assert(s and v == "mm:10:1")
        s, v = coroutine.resume(co, "err"); assert(s and v == "before_errh_yield")
        s, v = coroutine.resume(co); assert(s and v == "multi")
        s, v = coroutine.resume(co, 3, 4); assert(s and v == "nested_done")
        assert(coroutine.status(co) == "dead")

        -- Direct coroutine.create(pcall) & coroutine.create(xpcall) & coroutine.create(coroutine.yield)
        local cp = coroutine.create(pcall)
        local r1, r2 = coroutine.resume(cp, function(k)
            local x = coroutine.yield(k + 1)
            return x * 2, x * 3
        end, 41)
        assert(r1 and r2 == 42)
        local r3, r4, r5, r6 = coroutine.resume(cp, 10)
        assert(r3 and r4 == true and r5 == 20 and r6 == 30)

        local cx = coroutine.create(xpcall)
        local x1, x2 = coroutine.resume(cx, function()
            coroutine.yield("xp_direct")
            error("xp_fail")
        end, function(e)
            return "X:" .. tostring(e):gsub("^.-:%d+: ", "")
        end)
        assert(x1 and x2 == "xp_direct")
        local x3, x4, x5 = coroutine.resume(cx)
        assert(x3 and x4 == false and x5 == "X:xp_fail")

        local cy = coroutine.create(coroutine.yield)
        local y1, y2, y3 = coroutine.resume(cy, "a", "b")
        assert(y1 and y2 == "a" and y3 == "b")
        local y4, y5, y6 = coroutine.resume(cy, "c", "d")
        assert(y4 and y5 == "c" and y6 == "d")

        print("PCALL_XPCALL_OK")
    "#;
    let (out, _, _) = run_capture(Limits::DEFAULT, KEYS_A, GcStress::Off, script).expect("runs");
    assert_eq!(out, "PCALL_XPCALL_OK\n");
}

#[test]
fn stdlib_callbacks_yield_tostring_sort_gsub_foreach_move() {
    let script = r#"
        local function drain(fn)
            local co = coroutine.create(fn)
            local n = 0
            local last_args = {}
            while true do
                local r = {coroutine.resume(co, unpack(last_args))}
                if not r[1] then return false, r[2], n end
                if coroutine.status(co) == "dead" then return true, r, n end
                n = n + 1
                last_args = {}
                for i = 2, #r do last_args[i - 1] = r[i] end
            end
        end

        -- 1. tostring (__tostring yielding, multiple returns, tailcall, error after yield)
        do
            local t = setmetatable({v = 5}, {
                __tostring = function(self)
                    local s = coroutine.yield("ts:" .. self.v)
                    return "val=" .. s, "extra"
                end,
            })
            local function tail_ts(x) return tostring(x) end
            local bad = setmetatable({}, {
                __tostring = function()
                    coroutine.yield("ts_err")
                    error("ts_boom")
                end,
            })
            local ok, r, n = drain(function()
                local a, b = tail_ts(t)
                local ok_e, e = pcall(tostring, bad)
                return a, b, ok_e, (tostring(e):gsub("^.-:%d+: ", ""))
            end)
            assert(ok and n == 2 and r[2] == "val=ts:5" and r[3] == "extra" and r[4] == false and r[5] == "ts_boom")
        end

        -- 2. table.sort: yielding Lua comparator (60 items, duplicates, reverse),
        --    yielding default < (__lt spilling from sort_default_fast!), mutation mid-sort,
        --    error after yield, inconsistent comparator after yield
        do
            local arr = {}
            for i = 1, 60 do
                arr[i] = ((i * 37) % 19) - 9
            end
            local ok, _, n = drain(function()
                table.sort(arr, function(a, b)
                    assert(coroutine.isyieldable())
                    coroutine.yield()
                    return a < b
                end)
                return true
            end)
            assert(ok and n > 60)
            for i = 2, #arr do assert(arr[i - 1] <= arr[i], "unsorted at " .. i) end

            -- Default < comparator with __lt metamethod (first compares numbers via fast path, then spills!)
            local item_mt = {
                __lt = function(a, b)
                    coroutine.yield("lt")
                    return a.k < b.k
                end,
            }
            local items = {}
            for i = 1, 25 do
                items[i] = setmetatable({k = (i * 13) % 25}, item_mt)
            end
            local ok_lt, _, n_lt = drain(function()
                table.sort(items)
                return true
            end)
            assert(ok_lt and n_lt > 20)
            for i = 2, #items do assert(items[i - 1].k <= items[i].k) end

            -- Comparator mutating table mid-sort + error after yield caught by pcall
            local mut = {5, 4, 3, 2, 1}
            local count = 0
            local ok_mut, r_mut = drain(function()
                local ok_e, err_e = pcall(table.sort, mut, function(a, b)
                    count = count + 1
                    coroutine.yield()
                    mut[1] = mut[1]
                    if count == 3 then error("sort_fail_after_yield") end
                    return a < b
                end)
                local ok_inc, err_inc = pcall(table.sort, {3, 1, 2, 4, 5}, function()
                    coroutine.yield()
                    return true
                end)
                return ok_e, (tostring(err_e):gsub("^.-:%d+: ", "")), ok_inc, (tostring(err_inc):gsub("^.-:%d+: ", ""))
            end)
            assert(ok_mut)
            assert(r_mut[2] == false and r_mut[3] == "sort_fail_after_yield")
            assert(r_mut[4] == false and r_mut[5] == "invalid order function for sorting")
        end

        -- 3. string.gsub: yielding function replacement (captures, position captures, max n,
        --    empty matches, anchored ^, nil/false/number return, invalid type error after yield),
        --    AND yielding metatable table (__index chained) replacement
        do
            local ok, r, n = drain(function()
                local s1, c1 = string.gsub("a=1, b=22, c=333", "(%a+)=(%d+)()", function(k, v, pos)
                    assert(coroutine.isyieldable())
                    coroutine.yield("fn:" .. k)
                    if k == "b" then return false end
                    if k == "c" then return tonumber(v) + pos end
                    return k:upper() .. ":" .. v
                end)
                local s2, c2 = string.gsub("abcdef", "%a", function(ch)
                    coroutine.yield()
                    return "[" .. ch .. "]"
                end, 3)
                local s3, c3 = string.gsub("ab", "()", function(p)
                    coroutine.yield()
                    return tostring(p)
                end)
                local s4, c4 = string.gsub("hello world", "^(%a+)", function(w)
                    coroutine.yield()
                    return w:upper()
                end)
                local leaf = setmetatable({}, {
                    __index = function(_, k)
                        coroutine.yield("tbl_idx:" .. k)
                        if k == "keep" then return nil end
                        return "<" .. k .. ">"
                    end,
                })
                local proxy = setmetatable({raw = "RAW"}, {__index = leaf})
                local s5, c5 = string.gsub("raw keep dyna", "%a+", proxy)
                local ok_bad, err_bad = pcall(string.gsub, "xyz", "%a", function()
                    coroutine.yield()
                    return {}
                end)
                return s1, c1, s2, c2, s3, c3, s4, c4, s5, c5, ok_bad, (tostring(err_bad):gsub("^.-:%d+: ", ""))
            end)
            assert(ok and n >= 10)
            assert(r[2] == "A:1, b=22, 350" and r[3] == 3)
            assert(r[4] == "[a][b][c]def" and r[5] == 3)
            assert(r[6] == "1a2b3" and r[7] == 3)
            assert(r[8] == "HELLO world" and r[9] == 1)
            assert(r[10] == "RAW keep <dyna>" and r[11] == 3)
            assert(r[12] == false and r[13] == "invalid replacement value (a table)")
        end

        -- 4. table.foreach, table.foreachi, table.move (__eq forward vs backward)
        do
            local ok, r, n = drain(function()
                local fi_log = {}
                local fi_ret = table.foreachi({"x", "y", "z"}, function(i, v)
                    coroutine.yield()
                    fi_log[#fi_log + 1] = i .. v
                    if i == 2 then return "early_fi" end
                end)
                local t = {a = 1, b = 2}
                local fe_sum = 0
                local fe_ret = table.foreach(t, function(k, v)
                    coroutine.yield()
                    fe_sum = fe_sum + v
                end)
                local eq_mt_true = {__eq = function() coroutine.yield() return true end}
                local eq_mt_false = {__eq = function() coroutine.yield() return false end}
                local s1, d1 = setmetatable({1, 2, 3, 4}, eq_mt_true), setmetatable({10, 20, 30, 40}, eq_mt_true)
                table.move(s1, 1, 3, 2, d1)
                local s2, d2 = setmetatable({1, 2, 3, 4}, eq_mt_false), setmetatable({10, 20, 30, 40}, eq_mt_false)
                table.move(s2, 1, 3, 2, d2)
                return table.concat(fi_log, ","), fi_ret, fe_sum, fe_ret == nil,
                    table.concat(d1, ","), table.concat(d2, ",")
            end)
            assert(ok and n == 6)
            assert(r[2] == "1x,2y" and r[3] == "early_fi" and r[4] == 3 and r[5] == true)
            assert(r[6] == "10,1,2,3" and r[7] == "10,1,2,3")
        end

        print("STDLIB_YIELD_OK")
    "#;
    let (out, _, _) = run_capture(Limits::DEFAULT, KEYS_A, GcStress::Off, script).expect("runs");
    assert_eq!(out, "STDLIB_YIELD_OK\n");
}

#[test]
fn gc_stress_collect_between_every_yield_and_resume() {
    let script = r#"
        local function gc_drive(fn)
            local co = coroutine.create(fn)
            local last = {}
            while true do
                collectgarbage("collect")
                local r = {coroutine.resume(co, unpack(last))}
                collectgarbage("collect")
                if not r[1] then error(r[2]) end
                if coroutine.status(co) == "dead" then return r end
                last = {}
                for i = 2, #r do last[i - 1] = r[i] end
            end
        end

        -- Every object held solely inside a suspended continuation must stay alive across full GC!
        local r = gc_drive(function()
            -- 1. xpcall handler only reachable through ContKind::Protect
            local ok_x, err_x = xpcall(function()
                coroutine.yield("xp_root")
                error("err_after_gc")
            end, (function()
                local tag = "XP_" .. string.rep("H", 20)
                return function(e) return tag .. ":" .. tostring(e):gsub("^.-:%d+: ", "") end
            end)())
            assert(ok_x == false and err_x == "XP_" .. string.rep("H", 20) .. ":err_after_gc")

            -- 2. MetaSelf receiver only reachable through ContKind::MetaSelf
            local self_res = (setmetatable({secret = "ALIVE_" .. string.rep("S", 16)}, {
                __index = function(_, k)
                    coroutine.yield("self_root")
                    return function(self, arg)
                        coroutine.yield("self_call")
                        return self.secret .. ":" .. arg
                    end
                end,
            })):run("ok")
            assert(self_res == "ALIVE_" .. string.rep("S", 16) .. ":ok")

            -- 3. MetaConcat operands only reachable on stack/continuation
            local cmt = {
                __concat = function(a, b)
                    coroutine.yield("cat_root")
                    return (type(a) == "table" and a.s or a) .. "+" .. (type(b) == "table" and b.s or b)
                end,
            }
            local cat_res = setmetatable({s = "L" .. string.rep("a", 8)}, cmt)
                .. setmetatable({s = "M" .. string.rep("b", 8)}, cmt)
                .. setmetatable({s = "R" .. string.rep("c", 8)}, cmt)
            assert(cat_res == "Laaaaaaaa+Mbbbbbbbb+Rcccccccc")

            -- 4. table.sort table, comparator closure, and pivot table only reachable through SortCont
            local sort_res = (function()
                local tbl = {}
                for i = 1, 12 do
                    tbl[i] = {v = 13 - i, label = "item_" .. (13 - i)}
                end
                table.sort(tbl, (function()
                    local bias = {offset = 0}
                    return function(a, b)
                        coroutine.yield("sort_root")
                        return a.v + bias.offset < b.v + bias.offset
                    end
                end)())
                return tbl[1].label .. ".." .. tbl[12].label
            end)()
            assert(sort_res == "item_1..item_12")

            -- 5. string.gsub freshly constructed subject, pattern, replacement closure & table only in GsubCont
            local gsub_fn_res = string.gsub(
                string.rep("ab", 6),
                "(" .. "a" .. ")(b)",
                (function()
                    local prefix = "P" .. string.rep("x", 10)
                    return function(a, b)
                        coroutine.yield("gsub_fn_root")
                        return prefix .. b .. a
                    end
                end)()
            )
            assert(gsub_fn_res == string.rep("Pxxxxxxxxxxba", 6))

            local gsub_tbl_res = string.gsub(
                "one two three",
                "%a+",
                setmetatable({}, {
                    __index = function(_, k)
                        coroutine.yield("gsub_tbl_root")
                        return "[" .. k .. "]"
                    end,
                })
            )
            assert(gsub_tbl_res == "[one] [two] [three]")

            -- 6. table.foreach key deleted from table mid-iteration while GC runs!
            local k1 = {id = "k1"}
            local k2 = {id = "k2"}
            local fe_tbl = {[k1] = 10, [k2] = 20}
            k1 = nil
            k2 = nil
            local seen = 0
            table.foreach(fe_tbl, function(k, v)
                fe_tbl[k] = nil
                coroutine.yield("fe_deleted_key")
                seen = seen + v
            end)
            assert(seen == 30)

            -- 7. table.move tables only reachable through TableMoveCont
            local moved = table.move(
                setmetatable({11, 22, 33}, {__eq = function() coroutine.yield("mv") return true end}),
                1, 2, 2,
                setmetatable({100, 200, 300}, {__eq = function() coroutine.yield("mv") return true end})
            )
            -- Note: two distinct metatables above don't share __eq, so test shared mt:
            local smt = {__eq = function() coroutine.yield("mv_shared") return true end}
            local moved2 = table.move(
                setmetatable({11, 22, 33}, smt),
                1, 2, 2,
                setmetatable({100, 200, 300}, smt)
            )
            assert(moved[2] == 11 and moved[3] == 22 and moved2[2] == 11 and moved2[3] == 22)

            return "GC_ROOTS_INTACT"
        end)
        assert(r[2] == "GC_ROOTS_INTACT")
        print("GC_STRESS_OK")
    "#;

    for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
        let mut limits = Limits::DEFAULT;
        if stress == GcStress::Full {
            limits.fuel_per_call = 100_000_000;
            limits.fuel_per_tick = 100_000_000;
        }
        let (out, _, _) = run_capture(limits, KEYS_A, stress, script)
            .unwrap_or_else(|e| panic!("failed under {stress:?}: {e:?}"));
        assert_eq!(out, "GC_STRESS_OK\n", "stress={stress:?}");
    }

    // Verify observe_missing_reads with yielding __index preserves exact fuel & captures missing reads
    let missing_script = br#"
        local co = coroutine.create(function()
            local a = watched.returns_nil
            local b = watched.returns_val
            local ok = pcall(function() return watched.throws_err end)
            assert(a == nil and b == 42 and not ok)
        end)
        while coroutine.status(co) ~= "dead" do
            local ok, err = coroutine.resume(co)
            assert(ok, err)
        end
    "#;
    let run_missing = |observe: bool| -> (u64, Vec<String>) {
        let mut lua = Lua::new(Limits::DEFAULT, KEYS_A).expect("lua");
        let watched = lua.new_table().expect("table");
        lua.set_global("watched", Value::Table(watched))
            .expect("set");
        let seen = Arc::new(Mutex::new(Vec::new()));
        if observe {
            let capture = seen.clone();
            lua.vm()
                .observe_missing_reads(
                    &[watched],
                    Some(Arc::new(move |_, name| {
                        capture
                            .lock()
                            .unwrap()
                            .push(String::from_utf8_lossy(name).into_owned());
                    })),
                )
                .expect("observe");
        }
        lua.exec(
            "setup",
            br#"
                setmetatable(watched, {
                    __index = function(_, k)
                        coroutine.yield("idx:" .. k)
                        if k == "returns_val" then return 42 end
                        if k == "throws_err" then error("idx_boom") end
                        return nil
                    end,
                })
            "#,
        )
        .expect("setup");
        let before = lua.tick_fuel_left();
        lua.exec("run", missing_script).expect("run");
        let spent = before - lua.tick_fuel_left();
        let mut reads = seen.lock().unwrap().clone();
        reads.sort();
        (spent, reads)
    };
    let (fuel_off, reads_off) = run_missing(false);
    let (fuel_on, reads_on) = run_missing(true);
    assert_eq!(
        fuel_off, fuel_on,
        "missing-read observation must not alter fuel"
    );
    assert!(reads_off.is_empty());
    assert_eq!(
        reads_on,
        vec!["returns_nil".to_string(), "throws_err".to_string()]
    );
}

#[test]
fn abandoned_coroutines_reclaim_all_continuation_memory_zero_leak() {
    // Tight 256 KiB memory cap: abandoning 1,000 suspended coroutines holding multi-KB gsub buffers,
    // sort range stacks, concat chains, xpcall handlers, foreach iterators, and table.move conts
    // MUST reclaim 100% of continuation memory across waves with zero leak.
    let mut limits = Limits::DEFAULT;
    limits.memory = 256 << 10;
    limits.fuel_per_call = 20_000_000;
    limits.fuel_per_tick = 20_000_000;
    let mut lua = Lua::new(limits, KEYS_A).expect("lua");
    let setup = br#"
        function run_wave(count)
            local eq_mt = {__eq = function() coroutine.yield("mv") return true end}
            local cat_mt = {__concat = function(a, b) coroutine.yield("cat") return "x" end}
            for i = 1, count do
                -- 1. Abandoned mid-string.gsub with ~2 KiB accumulated output
                local co1 = coroutine.create(function()
                    local big = string.rep("abcdefghij", 200) .. "Z" .. string.rep("klmnopqrst", 200)
                    return string.gsub(big, "Z", function()
                        coroutine.yield("mid_gsub")
                        return "!"
                    end)
                end)
                assert(coroutine.resume(co1))

                -- 2. Abandoned mid-table.sort with non-empty range stack
                local co2 = coroutine.create(function()
                    local t = {16, 15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1}
                    table.sort(t, function(a, b)
                        coroutine.yield("mid_sort")
                        return a < b
                    end)
                end)
                assert(coroutine.resume(co2))
                assert(coroutine.resume(co2))

                -- 3. Abandoned mid-__concat inside nested xpcall
                local co3 = coroutine.create(function()
                    return xpcall(function()
                        return setmetatable({}, cat_mt) .. "a" .. "b" .. setmetatable({}, cat_mt)
                    end, function(e) return e end)
                end)
                assert(coroutine.resume(co3))

                -- 4. Abandoned mid-table.foreach & table.move
                local co4 = coroutine.create(function()
                    table.foreach({a = 1, b = 2, c = 3}, function() coroutine.yield("fe") end)
                end)
                assert(coroutine.resume(co4))

                local co5 = coroutine.create(function()
                    local a, b = setmetatable({1, 2, 3}, eq_mt), setmetatable({4, 5, 6}, eq_mt)
                    table.move(a, 1, 2, 2, b)
                end)
                assert(coroutine.resume(co5))
            end
            collectgarbage("collect")
        end
    "#;
    lua.exec("setup", setup).expect("setup");

    // Warm up one wave (stabilizing reusable arena capacities), then collect with empty stack,
    // then run 20 waves * 10 * 5 = 1,000 abandoned coroutines, then 20 MORE waves (another 1,000)
    // and verify memory stays strictly flat across waves with zero leak!
    let run_wave_fn = lua.global("run_wave").expect("run_wave");
    lua.begin_tick();
    lua.call(run_wave_fn, &[Value::Number(10.0)])
        .expect("warmup");
    lua.collect().expect("collect warmup");
    lua.collect().expect("collect warmup 2");
    let baseline = lua.memory();

    for wave in 0..20 {
        lua.begin_tick();
        lua.call(run_wave_fn, &[Value::Number(10.0)])
            .unwrap_or_else(|e| {
                panic!("OOM or error on wave {wave} (mem={}): {e:?}", lua.memory())
            });
    }
    lua.collect().expect("collect after 1000");
    lua.collect().expect("collect after 1000 2");
    let after_1000 = lua.memory();

    for wave in 20..40 {
        lua.begin_tick();
        lua.call(run_wave_fn, &[Value::Number(10.0)])
            .unwrap_or_else(|e| {
                panic!("OOM or error on wave {wave} (mem={}): {e:?}", lua.memory())
            });
    }
    lua.collect().expect("collect after 2000");
    lua.collect().expect("collect after 2000 2");
    let after_2000 = lua.memory();
    // Reusable arena capacity has a 64-slot shrink floor (at most 64 * THREAD_BYTES retained for reuse),
    // so memory after 1,000 and 2,000 abandoned coroutines must stay strictly flat with zero monotonic growth.
    assert!(
        after_1000 <= baseline + 4096 && after_2000 <= baseline + 4096,
        "abandoned continuations leaked memory: baseline={baseline}, after_1000={after_1000}, after_2000={after_2000}"
    );
    assert!(
        after_2000 <= after_1000,
        "memory grew between 1,000 and 2,000 abandoned coroutines: baseline={baseline}, after_1000={after_1000}, after_2000={after_2000}"
    );
}

#[test]
fn hostile_limits_oom_fuel_depth_trampoline_and_min_memory() {
    // 1. Infinite yield/resume loop bounded by fuel
    {
        let mut limits = Limits::DEFAULT;
        limits.fuel_per_call = 20_000;
        limits.fuel_per_tick = 20_000;
        let err = run_capture(
            limits,
            KEYS_A,
            GcStress::Off,
            r#"
                local t = setmetatable({}, {__add = function() while true do coroutine.yield(1) end end})
                local co = coroutine.create(function() return t + 1 end)
                while true do assert(coroutine.resume(co)) end
            "#,
        )
        .unwrap_err();
        assert!(
            matches!(err, Error::Limit(Limit::FuelPerCall)),
            "got {err:?}"
        );
    }

    // 2. OOM inside string.gsub continuation output growth
    {
        let mut limits = Limits::DEFAULT;
        limits.memory = 128 << 10;
        let err = run_capture(
            limits,
            KEYS_A,
            GcStress::Off,
            r#"
                local co = coroutine.create(function()
                    local chunk = string.rep("x", 4096)
                    return string.gsub(string.rep("a", 100), "a", function()
                        coroutine.yield()
                        return chunk
                    end)
                end)
                while coroutine.status(co) ~= "dead" do
                    local ok, e = coroutine.resume(co)
                    if not ok then error(e) end
                end
            "#,
        )
        .unwrap_err();
        assert!(matches!(err, Error::Limit(Limit::Memory)), "got {err:?}");
    }

    // 3. Fuel exhaustion mid-table.sort and mid-string.gsub
    {
        let mut limits = Limits::DEFAULT;
        limits.fuel_per_call = 5_000;
        limits.fuel_per_tick = 5_000;
        let err = run_capture(
            limits,
            KEYS_A,
            GcStress::Off,
            r#"
                local t = {}
                for i = 1, 500 do t[i] = 501 - i end
                local co = coroutine.create(function()
                    table.sort(t, function(a, b) coroutine.yield() return a < b end)
                end)
                while coroutine.status(co) ~= "dead" do assert(coroutine.resume(co)) end
            "#,
        )
        .unwrap_err();
        assert!(
            matches!(err, Error::Limit(Limit::FuelPerCall)),
            "got {err:?}"
        );
    }

    // 4. Deep recursive metamethods + trampoline stress ({__tostring = tostring}, deep pcall(pcall, ...))
    //    must hit call_depth / fuel cleanly with ZERO Rust stack overflow (verified on 1 MiB native stack!).
    let deep_check = || {
        // Recursive __add, __index, __newindex, __call, deep pcall(pcall, ...)
        let mut deep_limits = Limits::DEFAULT;
        deep_limits.call_depth = 200;
        let (out, _, _) = run_capture(
            deep_limits,
            KEYS_A,
            GcStress::Off,
            r#"
                local mt = {}
                local t = setmetatable({}, mt)
                mt.__add = function(a, b) return a + b end
                local ok1, e1 = pcall(function() return t + 1 end)
                assert(not ok1 and tostring(e1):find("stack overflow", 1, true))

                mt.__index = function(x, k) return x[k] end
                local ok2, e2 = pcall(function() return t.missing end)
                assert(not ok2 and tostring(e2):find("stack overflow", 1, true))

                mt.__newindex = function(x, k, v) x[k] = v end
                local ok3, e3 = pcall(function() t.missing = 1 end)
                assert(not ok3 and tostring(e3):find("stack overflow", 1, true))

                mt.__call = function(x) return (x()) end
                local ok4, e4 = pcall(function() return t() end)
                assert(not ok4 and tostring(e4):find("stack overflow", 1, true))

                -- 400 nested pcalls via trampoline: exceeds call_depth (200 + 64 = 264) -> inner pcall raises
                -- "stack overflow", outer pcalls unwind cleanly returning (true, ..., false, "stack overflow")
                -- with zero Rust stack growth on a 1 MiB stack!
                local args = {}
                for i = 1, 400 do args[i] = pcall end
                local r5 = {pcall(unpack(args))}
                assert(
                    r5[1] == true and r5[#r5 - 1] == false and tostring(r5[#r5]):find("stack overflow", 1, true),
                    "unexpected r5: len=" .. tostring(#r5) .. " r1=" .. tostring(r5[1]) .. " prev=" .. tostring(r5[#r5 - 1]) .. " last=" .. tostring(r5[#r5])
                )

                print("DEEP_OK")
            "#,
        )
        .expect("deep recursion caught cleanly");
        assert_eq!(out, "DEEP_OK\n");

        // Self-tail-recursive {__tostring = tostring}: O(1) Rust stack, hits FuelPerCall cleanly
        let mut limits = Limits::DEFAULT;
        limits.fuel_per_call = 50_000;
        limits.fuel_per_tick = 50_000;
        let err = run_capture(
            limits,
            KEYS_A,
            GcStress::Off,
            r#"
                local t = setmetatable({}, {__tostring = tostring})
                return tostring(t)
            "#,
        )
        .unwrap_err();
        assert!(
            matches!(err, Error::Limit(Limit::FuelPerCall)),
            "got {err:?}"
        );
    };

    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(deep_check)
        .expect("spawn 1 MiB stack thread")
        .join()
        .expect("deep check thread");

    #[cfg(target_arch = "wasm32")]
    deep_check();

    // 5. Limits::MIN_MEMORY (64 KiB) works cleanly for resumable yields!
    {
        let mut limits = Limits::DEFAULT;
        limits.memory = Limits::MIN_MEMORY;
        let (out, _, _) = run_capture(
            limits,
            KEYS_A,
            GcStress::Off,
            r#"
                local t = setmetatable({v = 20}, {
                    __add = function(a, b) return a.v + b + coroutine.yield("m") end,
                })
                local co = coroutine.create(function()
                    local ok, sum = pcall(function() return t + 2 end)
                    local arr = {3, 1, 2}
                    table.sort(arr, function(a, b) coroutine.yield("s") return a < b end)
                    local s = string.gsub("ab", "%a", function(c) coroutine.yield("g") return c:upper() end)
                    return ok, sum, arr[1], arr[3], s
                end)
                local res
                while true do
                    local r = {coroutine.resume(co, 20)}
                    assert(r[1], r[2])
                    if coroutine.status(co) == "dead" then res = r break end
                end
                print(res[2], res[3], res[4], res[5], res[6])
            "#,
        )
        .expect("runs within MIN_MEMORY");
        assert_eq!(out, "true\t42\t1\t3\tAB\n");
    }
}

#[test]
fn rejected_yield_boundaries_finalizer_host_and_native() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS_A).expect("lua");
    let host_call = lua
        .function(
            "host_call",
            Arc::new(|vm: &mut Vm, args| {
                let f = vm.check_any(args, 0)?;
                let out = vm.call(f, &[])?;
                vm.results(&out)
            }),
        )
        .expect("host_call");
    lua.set_global("host_call", host_call).expect("set");

    let printed = Arc::new(Mutex::new(Vec::new()));
    let sink = printed.clone();
    lua.set_print(Box::new(move |bytes| {
        sink.lock().unwrap().extend_from_slice(bytes);
    }));

    lua.exec(
        "boundaries",
        br#"
            local function assert_rejected(label, fn)
                local co = coroutine.create(fn)
                local ok, err = coroutine.resume(co)
                assert(not ok, label .. ": expected rejection, got ok=" .. tostring(ok))
                assert(coroutine.status(co) == "dead", label .. ": expected dead coroutine")
                assert(
                    type(err) == "string" and err:find("attempt to yield across metamethod/C-call boundary", 1, true),
                    label .. ": unexpected error: " .. tostring(err)
                )
            end

            -- 1. Host Rust callback calling back into Lua
            assert_rejected("host_callback", function()
                host_call(function()
                    assert(not coroutine.isyieldable())
                    coroutine.yield("from_host")
                end)
            end)

            -- 2. __gc finalizer
            assert_rejected("gc_finalizer", function()
                local p = newproxy(true)
                getmetatable(p).__gc = function()
                    assert(not coroutine.isyieldable())
                    coroutine.yield("from_gc")
                end
                p = nil
                collectgarbage("collect")
            end)

            -- 3. string.format __tostring
            assert_rejected("string_format", function()
                string.format("%s", setmetatable({}, {
                    __tostring = function()
                        assert(not coroutine.isyieldable())
                        coroutine.yield("from_fmt")
                        return "x"
                    end,
                }))
            end)

            -- 4. print __tostring
            assert_rejected("print_tostring", function()
                print(setmetatable({}, {
                    __tostring = function()
                        assert(not coroutine.isyieldable())
                        coroutine.yield("from_print")
                        return "x"
                    end,
                }))
            end)

            -- 5. string.buffer buf:put __tostring
            assert_rejected("string_buffer_put", function()
                local sb = require("string.buffer")
                local b = sb.new()
                b:put(setmetatable({}, {
                    __tostring = function()
                        assert(not coroutine.isyieldable())
                        coroutine.yield("from_buf")
                        return "x"
                    end,
                }))
            end)

            -- 6. load(reader)
            assert_rejected("load_reader", function()
                assert(load(function()
                    assert(not coroutine.isyieldable())
                    coroutine.yield("from_load")
                    return nil
                end))
            end)

            -- 7. xpcall error handler (produces "error in error handling")
            local co = coroutine.create(function()
                return xpcall(function() error("e") end, function()
                    assert(not coroutine.isyieldable())
                    coroutine.yield("from_errh")
                end)
            end)
            local ok, xok, xerr = coroutine.resume(co)
            assert(ok and xok == false and xerr == "error in error handling")

            print("BOUNDARIES_OK")
        "#,
    )
    .expect("boundaries test runs");
    let out = String::from_utf8(std::mem::take(&mut *printed.lock().unwrap())).expect("utf8");
    assert_eq!(out, "BOUNDARIES_OK\n");
}

#[test]
fn cross_seed_gc_stress_and_wasm_determinism() {
    let script = r#"
        local function drive(fn)
            local co = coroutine.create(fn)
            local log = {}
            local step = 0
            while true do
                collectgarbage("collect")
                local r = {coroutine.resume(co, step)}
                if not r[1] then error(r[2]) end
                if coroutine.status(co) == "dead" then
                    return r, table.concat(log, ";")
                end
                step = step + 1
                log[#log + 1] = tostring(r[2])
            end
        end

        local mt = {
            __add = function(a, b) return a.v + b.v + coroutine.yield("add") end,
            __sub = function(a, b) return a.v - b.v + coroutine.yield("sub") end,
            __concat = function(a, b)
                local sa = type(a) == "table" and a.s or tostring(a)
                local sb = type(b) == "table" and b.s or tostring(b)
                return setmetatable({s = sa .. ":" .. sb .. ":" .. coroutine.yield("cat")}, getmetatable(type(a) == "table" and a or b))
            end,
            __lt = function(a, b) coroutine.yield("lt") return a.v < b.v end,
            __eq = function(a, b) coroutine.yield("eq") return a.v == b.v end,
            __index = function(_, k) return k .. "=" .. coroutine.yield("idx:" .. k) end,
            __tostring = function(self) return "T" .. self.v .. ":" .. coroutine.yield("ts") end,
        }
        local function box(v, s) return setmetatable({v = v, s = s or tostring(v)}, mt) end

        local r, trace = drive(function()
            local ok_p, sum = pcall(function()
                return (box(10) + box(20)) + (box(50) - box(8))
            end)
            local cat = (box(1, "A") .. "B" .. box(2, "C")).s
            local idx = box(0).hello
            local ts = tostring(box(9))
            local cmp = (box(1) <= box(2)) and (box(2) ~= box(3))
            local arr = {box(4), box(1), box(3), box(2)}
            table.sort(arr)
            local sorted = arr[1].v .. "," .. arr[2].v .. "," .. arr[3].v .. "," .. arr[4].v
            local gs, gn = string.gsub("ab12cd34", "(%a+)(%d+)", function(a, d)
                return a:upper() .. "[" .. d .. ":" .. coroutine.yield("gs") .. "]"
            end)
            local gt = string.gsub("x y", "%a", setmetatable({}, {
                __index = function(_, k) return k .. coroutine.yield("gt") end,
            }))
            local fi = {}
            table.foreachi({7, 8}, function(i, v)
                fi[#fi + 1] = i .. ":" .. (v + coroutine.yield("fi"))
            end)
            local m1, m2 = box(1), box(2)
            m1[1], m1[2], m1[3] = 10, 20, 30
            m2[1], m2[2], m2[3] = 1, 2, 3
            table.move(m1, 1, 2, 2, m2)
            return ok_p, sum, cat, idx, ts, cmp, sorted, gs, gn, gt, table.concat(fi, ","), m2[2], m2[3]
        end)

        print(r[2], r[3], r[4], r[5], r[6], r[7], r[8], r[9], r[10], r[11], r[12], r[13], r[14])
        print(trace)
    "#;

    let expected_out = concat!(
        "true\t75\tA:B:C:3:4\thello=5\tT9:6\ttrue\t1,2,3,4\tAB[12:15]CD[34:16]\t2\tx17 y18\t1:26,2:28\t10\t20\n",
        "add;sub;cat;cat;idx:hello;ts;lt;eq;lt;lt;lt;lt;lt;lt;gs;gs;gt;gt;fi;fi;eq\n",
    );

    let mut off_ref: Option<(u64, usize)> = None;
    for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
        let mut limits = Limits::DEFAULT;
        if stress == GcStress::Full {
            limits.fuel_per_call = 100_000_000;
            limits.fuel_per_tick = 100_000_000;
        }
        let mut stress_ref: Option<(u64, usize)> = None;
        for keys in [KEYS_A, KEYS_B, KEYS_C] {
            let (out, fuel, mem) = run_capture(limits, keys, stress, script)
                .unwrap_or_else(|e| panic!("failed stress={stress:?} keys={keys:?}: {e:?}"));
            assert_eq!(
                out, expected_out,
                "transcript mismatch stress={stress:?} keys={keys:?}"
            );
            if let Some((ref_fuel, ref_mem)) = stress_ref {
                assert_eq!(
                    fuel, ref_fuel,
                    "fuel differed across hash seeds under {stress:?}"
                );
                assert_eq!(
                    mem, ref_mem,
                    "memory differed across hash seeds under {stress:?}"
                );
            } else {
                stress_ref = Some((fuel, mem));
            }
        }
        if stress == GcStress::Off {
            off_ref = stress_ref;
        }
    }
    let (off_fuel, _) = off_ref.expect("GcStress::Off ran");
    assert!(off_fuel > 0, "workload spent fuel");
}
