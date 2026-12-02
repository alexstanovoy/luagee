local survey = require("survey")
local check = assert
-- Ignore process environment. These tests compile Lua strings.
os = { getenv = function() return nil end }
local tl = require("tl")
package.preload["teal.api.v2"] = function() return tl end
package.preload["spec.util"] = function()
  -- Same whitespace normalization as spec/util.lua's assert_line_by_line.
  local function normalize(text)
    return (text:gsub("[ \t]+", " "):gsub("\n[ \t]+", "\n"):gsub("^%s+", ""):gsub("%s+$", ""))
  end
  return { assert_line_by_line = function(a, b) assert.equal(normalize(a), normalize(b)) end }
end
describe, it, assert = survey.context, survey.case, survey.asserter()
require("spec.api.v2.gen_spec")
assert = check

-- Exercise the compiler and checker on a leaf of Teal's implementation.
for _, name in ipairs({"util", "attributes"}) do
  survey.case("compile teal/" .. name .. ".tl", function()
    local input = require("inputs." .. name)
    local generated
    for _ = 1, 6 do
      local options = {defaults = {gen_target = "5.1", gen_compat = "off"}}
      local output, result = tl.gen(input, tl.new_env(options))
      check(output, result and result.syntax_errors[1] and result.syntax_errors[1].msg)
      check(#result.type_errors == 0, result.type_errors[1] and result.type_errors[1].msg)
      check(loadstring(output, "@generated/" .. name .. ".lua"))
      check(not generated or generated == output, "output changed in this run")
      generated = output
    end
    print(("LUA\t%s\t%d"):format(name, #generated))
    print(generated)
  end)
end
survey.finish()
