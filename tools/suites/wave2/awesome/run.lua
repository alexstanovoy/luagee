local survey = require("survey")
local check = assert
local object = require("gears.object")
local cache = require("gears.cache")
local topological = require("gears.sort.topological")

-- The three fetched spec files use this subset of Busted.
local before_hooks, after_hooks = {}, {}
local spec_assert = survey.asserter()
spec_assert.is = { equal = spec_assert.equal, same = spec_assert.same }
function spec_assert.is_true(value) spec_assert.equal(true, value) end
function spec_assert.is_false(value) spec_assert.equal(false, value) end
function spec_assert.has_error(body)
  check(not pcall(body), "expected the callback to raise an error")
end
spec_assert.has = { errors = spec_assert.has_error }
assert = spec_assert

function describe(name, body)
  local before_count, after_count = #before_hooks, #after_hooks
  survey.context(name, body)
  for i = #before_hooks, before_count + 1, -1 do before_hooks[i] = nil end
  for i = #after_hooks, after_count + 1, -1 do after_hooks[i] = nil end
end

function before_each(body) before_hooks[#before_hooks + 1] = body end
function after_each(body) after_hooks[#after_hooks + 1] = body end

function it(name, body)
  survey.case(name, function()
    for _, hook in ipairs(before_hooks) do hook() end
    local ok, err = pcall(body)
    for i = #after_hooks, 1, -1 do after_hooks[i]() end
    check(ok, err)
  end)
end

require("spec.gears.object_spec")
require("spec.gears.cache_spec")

-- The sort spec puts assertions directly inside its nested describe blocks.
local describe_context = describe
function describe(name, body)
  describe = it
  describe_context(name, body)
  describe = describe_context
end
require("spec.gears.sort_topological_spec")
assert = check

survey.case("signal delivery before, during and after finalization", function()
  local source = object()
  local events = {}
  local function record(event) events[#events + 1] = event end
  source:connect_signal("probe", function(_, phase) record("strong/" .. phase) end)

  local function emit_with_live_listener()
    local owner = newproxy(true)
    local function listener(_, phase)
      check(type(owner) == "userdata")
      record("weak/" .. phase)
    end
    local mt = getmetatable(owner)
    mt.listener = listener
    mt.__gc = function()
      record("finalize")
      source:emit_signal("probe", "during-gc")
    end
    source:weak_connect_signal("probe", listener)
    collectgarbage("collect")
    source:emit_signal("probe", "live")
    -- Use the owner after emitting so it stays live in the reference VMs.
    check(getmetatable(owner) == mt)
  end

  emit_with_live_listener()
  collectgarbage("collect")
  source:emit_signal("probe", "after-gc")
  collectgarbage("collect")
  local trace = table.concat(events, ",")
  check(trace == "strong/live,weak/live,finalize,strong/during-gc,strong/after-gc", trace)
  print("SIGNAL\t" .. trace)
end)

survey.case("topological order and cycle witness", function()
  local graph = topological()
  graph:append("build", { "source" })
  graph:append("test", { "build" })
  graph:append("package", { "build", "test" })
  local order = table.concat(check(graph:sort()), ",")
  check(order == "source,build,test,package", order)
  graph:append("build", { "build" })
  local result, cycle = graph:sort()
  check(result == nil and cycle == "build")
  print("SORT\t" .. order .. "\tcycle=" .. cycle)
end)

survey.finish()
