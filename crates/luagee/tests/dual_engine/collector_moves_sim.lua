-- expect: ok
-- contract: observes_gc
-- Objects moved across tables, upvalues, metatables, environments, coroutines, and error values
-- while garbage collection runs repeatedly.

local objs = {}
local nextid = 0
local function mk(extra)
    nextid = nextid + 1
    local id = nextid
    local s = "obj_" .. id .. "_" .. tostring(extra)
    local t = { id = id, tag = s }
    objs[id] = s
    return t
end

local up_box = mk("up0")
local function swap_up(v)
    local prev = up_box
    up_box = v
    return prev
end

local env_holder = { keep = mk("env0") }
local function env_reader()
    return keep.tag
end
setfenv(env_reader, env_holder)

local meta_target = setmetatable({}, { __index = { item = mk("mt0") } })
local co_holder = coroutine.create(function()
    local held = mk("co0")
    for round = 1, 8 do
        local incoming = coroutine.yield(held.tag)
        held = incoming
    end
    return held.tag
end)

local ok0, first_tag = coroutine.resume(co_holder)
assert(ok0 and first_tag == objs[4])

local bag = {}
for i = 1, 8 do
    local a = mk("loop_" .. i)
    local b = swap_up(a)
    bag[i] = b
    env_holder.keep = mk("env_" .. i)
    assert(env_reader() == env_holder.keep.tag)
    getmetatable(meta_target).__index.item = mk("mt_" .. i)
    assert(meta_target.item.tag == objs[meta_target.item.id])

    -- Move object through error value caught by pcall.
    local eobj = mk("err_" .. i)
    local ok_e, caught = pcall(function() error(eobj) end)
    assert(not ok_e and caught == eobj and caught.tag == objs[eobj.id])

    collectgarbage("collect")

    local ok_r, co_tag = coroutine.resume(co_holder, mk("co_" .. i))
    assert(ok_r and type(co_tag) == "string")
end

collectgarbage("collect")
local sum = 0
for i = 1, #bag do
    assert(bag[i].tag == objs[bag[i].id])
    sum = sum + bag[i].id
end
assert(up_box.tag == objs[up_box.id])
print("collector_moves_sim", nextid, sum, up_box.id)
