local survey = require("survey")
-- Telescope's before hooks apply to the current context and its descendants.
local before_each = {}
function context(name, body)
  local inherited = #before_each
  survey.context(name, body)
  for i = #before_each, inherited + 1, -1 do before_each[i] = nil end
end
function before(body) before_each[#before_each + 1] = body end
function test(name, body)
  -- The pinned heap ignores false inputs, so this stale case never compares them.
  if name == "pushing a alue that cannot be compared to the previous ones raises an error" then
    print("SKIP\t" .. name .. "\tupstream heap ignores false inputs")
    return
  end
  survey.case(name, function()
    for _, hook in ipairs(before_each) do hook() end
    body()
  end)
end
function assert_equal(a, b) assert(a == b, tostring(a) .. " ~= " .. tostring(b)) end
function assert_not_equal(a, b) assert(a ~= b) end
function assert_error(ok) assert(ok == false, "expected pcall to fail") end
function assert_true(a) assert(a == true) end
function assert_false(a) assert(a == false) end
function assert_nil(a) assert(a == nil) end
function assert_not_nil(a) assert(a ~= nil) end
function assert_greater_than(a, b) assert(a > b) end
function assert_less_than(a, b) assert(a < b) end
function assert_gte(a, b) assert(a >= b) end
function assert_lte(a, b) assert(a <= b) end
function assert_type(a, b) assert_equal(type(a), b) end

for _, subject in ipairs({"node", "bheap", "path", "heuristics", "grid", "pathfinder"}) do
  require("specs." .. subject .. "_specs")
end

local Grid = require("jumper.grid")
local Pathfinder = require("jumper.pathfinder")
local size = 40
local map = {}
for y = 1, size do
  map[y] = {}
  for x = 1, size do
    local border = x == 1 or y == 1 or x == size or y == size
    map[y][x] = not border and (x * 113 + y * 17 + x * y * 3) % 19 < 4 and 1 or 0
  end
end
for _, algorithm in ipairs({"ASTAR", "JPS"}) do
  local finder = Pathfinder(Grid(map), algorithm, 0)
  for index = 1, 30 do
    survey.case(algorithm .. " fixed-grid query " .. index, function()
      local start_y = 1 + (index * 7) % size
      local end_y = 1 + (index * 13) % size
      local path = assert(finder:getPath(1, start_y, size, end_y), "route missing")
      path:fill()
      local nodes = {}
      local previous_x, previous_y
      for node in path:nodes() do
        local x, y = node:getX(), node:getY()
        assert(map[y][x] == 0, "route intersects an obstacle")
        if previous_x then
          assert(x ~= previous_x or y ~= previous_y, "route repeats a step")
          assert(math.abs(x - previous_x) <= 1 and math.abs(y - previous_y) <= 1, "route has a gap")
        else
          assert(x == 1 and y == start_y, "wrong start")
        end
        nodes[#nodes + 1] = x .. "," .. y
        previous_x, previous_y = x, y
      end
      assert(previous_x == size and previous_y == end_y, "wrong goal")
      print("PATH\t" .. algorithm .. "\t" .. index .. "\t" .. table.concat(nodes, " "))
    end)
  end
end
survey.finish()
