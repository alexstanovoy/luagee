-- What a jump skips never happened, for all that reads it later.
goto skip
M = 123
::skip::
local function f() return M end
print(type(f()), f())

local t = {}
local function read() return t.a, t.b, t.c end
do
    goto past
    t.a = 1
    ::past::
end
if #{ 1 } == 1 then goto after end
t.b = 2
::after::
print(read()) print(type(t.a), t.b == nil)

for i = 1, 2 do
    if i == 1 then goto continue end
    N = "set at " .. i
    ::continue::
    print(i, N, type(N))
end
while true do
    do break end
    t.c = 3
end
print(read())

local function early(leave)
    local made = {}
    local function get() return made.x end
    if leave then return get end
    made.x = "made"
    return get
end
print(early(true)(), early(false)())

-- Backwards: what stands behind the label runs again.
local n = 0
::again::
n = n + 1
if n > 1 then P = n end
print(n, P, type(P))
if n < 3 then goto again end
print(P)

local function returns() do return end Q = 1 end
returns()
print(Q, type(Q))
local function loops()
    repeat
        if n then break end
        R = "unreached"
    until true
    return R
end
print(loops(), type(R))
do
    goto one
    ::two::
    S = (S or 0) + 1
    goto three
    ::one::
    print("one", S)
    goto two
    ::three::
end
print(S)
