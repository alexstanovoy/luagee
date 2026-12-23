-- Errors of loaded code have the interpreter's words and places, whichever side catches them.
local function load_source(text, name) return assert(loadstring(text .. " --" .. tostring(1), name)) end

for _, text in ipairs({
  "local x = nil return x.y", "return nope.field", "local t = {} t.a.b = 1", "return 1 + {}", "return ('x'):nope()",
  "return #nil", "string.rep()", "return 1 < '2'", "return {} < {}", "return nil > 1", "return {} .. 'x'", "return -{}",
  "for i = 1, 'x' do end", "for i = {}, 1 do end", "for i in 5 do end", "local t = {} t[nil] = 1", "local t = {} t[0/0] = 1",
  "return { [nil] = 1 }", "undefined()", "local f = 5 f()", "local t = {} t.f()", "local t = {} t:f()", "error('text')",
  "error('text', 0)", "error('text', 2)", "error({})", "error()", "local s = 'x' s.y.z = 1", "return math.floor('x')",
  "return ('x'):rep(1, {})", "return setmetatable(1, {})", "return ipairs()", "for k in next, 5 do end",
}) do
  local fine, message = pcall(load_source(text, "=chunk"))
  print(text, fine, type(message) == "table" and "a table" or message)
end
for _, text in ipairs({ "return +", "x = = 1", "x = ", "for i = 1 do end", "goto nowhere", "break", "local x = 'open",
  "return return", "x = }", "local function f() return ... end", "::a:: ::a::", "x = 08e", "--[[ open", "f(\n)", "a.b:c = 1" }) do
  local f, message = loadstring(text, "=chunk")
  print(text, type(f), message)
end
print(loadstring("x = = 1"))
print(loadstring("\n\nx = = 1 -- " .. ("long "):rep(30), ("a long name "):rep(10)))

-- The level of `error` counts the functions of both sides.
local function calls(f) f() return 1 end
print(pcall(calls, load_source("error('of the caller', 2)", "=chunk")))
print(pcall(load_source("local f = ... f() return 1", "@file.lua"), function() error("of the loaded caller", 2) end))
fails = function() error({ code = 5 }) end
print(select(2, pcall(load_source("fails()"))).code, load_source("return select(2, pcall(fails)).code")())
print(load_source("return pcall(error)")())

-- Handlers, tracebacks, and what `debug.getinfo` tells.
print(xpcall(load_source("local t = {} t.x.y = 1", "=chunk"), function(message) return "handled: " .. message end))
print(xpcall(function() load_source("error('deep')", "=inner")() end, load_source("return 'by loaded code: ' .. ...")))
print(debug.traceback("here"))
load_source([[
  local function inner()
    print(debug.traceback("inside", 1))
    local info = debug.getinfo(1, "Sl")
    print(info.currentline, info.linedefined, info.lastlinedefined, info.what, info.short_src, info.source)
  end
  inner()
]], "=chunk")()
local info = debug.getinfo(load_source("return 1\n", "@some/file.lua"))
print(info.source, info.short_src, info.linedefined, info.lastlinedefined, info.what)

-- Calls nested too deep, in loaded code alone and through both.
print(pcall(load_source("local function f() return 1 + f() end return f()", "=chunk")))
function outward(f) return 1 + f(f) end
local fine, message = pcall(load_source("local function f(g) return 1 + outward(g) end return f(f)", "=chunk"))
print(fine, message:match("stack overflow"))
print(select(2, loadstring("return " .. ("("):rep(300) .. "1" .. (")"):rep(300), "=chunk")))
