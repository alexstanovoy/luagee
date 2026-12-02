-- Fixed-result calls and varargs must nil-pad registers reused after an earlier block.
local function one()
    return 1
end
local function check_call_padding()
    do
        local poison = 42
        assert(poison == 42)
    end
    local a, b = one()
    return a, b
end
local function check_vararg_padding(...)
    do
        local poison = 42
        assert(poison == 42)
    end
    local a, b = ...
    return a, b
end
print("pad_call", check_call_padding())
print("pad_vararg", check_vararg_padding(7))

-- if/elseif without an else branch must skip remaining arms once an earlier arm matches.
local branch = 0
if true then
    branch = 1
elseif true then
    branch = 2
end
print("elseif_no_else", branch)

-- Parameter count limit matches LuaJIT's 200-local bound (including past 250 registers).
for _, count in ipairs({ 200, 201, 251 }) do
    local params = {}
    for i = 1, count do
        params[i] = "p" .. i
    end
    local src = "return function(" .. table.concat(params, ",") .. ") return p1, p" .. count .. " end"
    local fn, err = loadstring(src)
    if fn then
        local inner = fn()
        print("params", count, true, inner(11, 22))
    else
        print("params", count, false, err ~= nil and err:find("more than 200 local variables", 1, true) ~= nil)
    end
end

-- Goto leaving a block with a local must lower its active local count before matching an outer label.
do
    local fn, err = loadstring("do local a = 1; goto target end; local b = 2; ::target:: return b")
    print("goto_scope", fn == nil, err ~= nil and err:find("jumps into the scope of local 'b'", 1, true) ~= nil)
end

-- Long expression lists: trailing multi-value expansion, nil padding, and post-return repeat condition.
do
    local names = {}
    local vals = {}
    for i = 1, 130 do
        names[i] = "a" .. i
    end
    for i = 1, 129 do
        vals[i] = tostring(i)
    end
    local multi_fn = assert(loadstring(
        "local function f() return 130 end; local "
            .. table.concat(names, ",")
            .. " = "
            .. table.concat(vals, ",")
            .. ", f(); return a1, a129, a130"
    ))
    print("expr_multi", multi_fn())

    local pad_fn = assert(loadstring(
        "local "
            .. table.concat(names, ",")
            .. " = "
            .. table.concat(vals, ",")
            .. "; return a1, a129, a130"
    ))
    print("expr_pad", pad_fn())

    local base_locals = {}
    for i = 1, 20 do
        base_locals[i] = "l" .. i
    end
    local more_locals = {}
    for i = 1, 13 do
        more_locals[i] = "b" .. i
    end
    local offset_multi = assert(loadstring(
        "local function f() return 99 end; local "
            .. table.concat(base_locals, ",")
            .. "; local "
            .. table.concat(more_locals, ",")
            .. " = f(); return b1, b13"
    ))
    print("expr_offset_multi", offset_multi())

    local rep_locals = {}
    local rep_vals = {}
    for i = 1, 16 do
        rep_locals[i] = "r" .. i
        rep_vals[i] = tostring(i)
    end
    local repeat_return = assert(loadstring(
        "local function f() local "
            .. table.concat(rep_locals, ",")
            .. "; repeat return "
            .. table.concat(rep_vals, ",")
            .. " until global_flag == 1 end; return select('#', f()), select(16, f())"
    ))
    print("repeat_return", repeat_return())
end

-- Comparison temporaries on both LHS and RHS must be cleared so weak values are collectable.
do
    local w1 = setmetatable({ {} }, { __mode = "v" })
    while w1[1] ~= nil do
        collectgarbage()
    end
    local w2 = setmetatable({ {} }, { __mode = "v" })
    while nil ~= w2[1] do
        collectgarbage()
    end
    print("weak_eq", w1[1], w2[1])
end

-- Parallel assignment with constant-0 string key and shared overwritten key local.
do
    local function const_zero_key()
        local t, x = {}
        t.a, x = 10, 20
        return t.a, x
    end
    local a, x = const_zero_key()
    local t1, t2, i = {}, {}, 1
    t1[i], t2[i], i = 30, 40, 2
    print("parallel_keys", a, x, t1[1], t2[1], t1[2], t2[2], i)
end
