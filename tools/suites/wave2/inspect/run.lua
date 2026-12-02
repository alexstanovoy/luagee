local survey = require("survey")
local check = assert
local inspect = require("inspect")
local cleanup
describe, assert = survey.context, survey.asserter()
function finally(callback) cleanup = callback end
function it(label, test)
  survey.case(label, function()
    cleanup = nil
    local ok, err = pcall(test)
    if cleanup then cleanup() end
    check(ok, err)
  end)
end

-- Match the non-FFI upstream spec profile on every engine.
local original_ffi = package.preload.ffi
package.preload.ffi = function() error("cdata excluded from shared profile", 0) end
require("spec.inspect_spec")
package.preload.ffi = original_ffi
assert = check

survey.case("render perf.lua big fixture via string.buffer", function()
  check(require("string.buffer").new)
  -- Use perf.lua's hybrid table with a fixed number of renders for each sample.
  local big = {}
  for i = 1, 1000 do big[i] = i end
  for i = 1, 1000 do big["a" .. i] = 1 end
  local result
  for _ = 1, 40 do
    local rendered = inspect(big)
    check(not result or rendered == result, "changed formatting within the run")
    result = rendered
  end
  print(result)
end)
survey.finish()
