local survey = require("survey")
local fennel = require("fennel")
local files = { "core", "loops", "mangling", "quoting", "parser", "fennelview" }
for _, file in ipairs(files) do
  survey.case("compile upstream test/" .. file .. ".fnl", function()
    local source = require("inputs.test." .. file)
    local generated
    for _ = 1, 4 do
      local lua = fennel.compileString(source, {
        filename = "test/" .. file .. ".fnl",
        allowedGlobals = false,
        useMetadata = false
      })
      assert(loadstring(lua, "@generated/" .. file .. ".lua"))
      assert(generated == nil or generated == lua, "compiler output varied within the run")
      generated = lua
    end
    print(("LUA\t%s\t%d"):format(file, #generated))
    print(generated)
  end)
end
local rejections = {
  { "mismatched-closing", "mismatched closing delimiter }, expected ]" },
  { "odd-table", "expected even number of values in table literal" },
}
for _, rejection in ipairs(rejections) do
  local file, diagnostic = rejection[1], rejection[2]
  survey.case("reject upstream test/bad/" .. file .. ".fnl", function()
    local source = require("inputs.test.bad." .. file)
    local ok, err = pcall(fennel.compileString, source, {filename = "test/bad/" .. file .. ".fnl"})
    assert(not ok and type(err) == "string" and err:find("Parse error: " .. diagnostic, 1, true), tostring(err))
  end)
end
survey.finish()
