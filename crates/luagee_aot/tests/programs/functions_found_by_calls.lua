-- What finds the function, and the arguments that turn out not to matter, still runs, in order.
local function get_loadstring() print("finds loadstring") return loadstring end
local function get_getfenv() print("finds getfenv") return getfenv end
local function get_gmatch() print("finds gmatch") return string.gmatch end
local function get_require() print("finds require") return require end
local function get_ipairs() print("finds ipairs") return ipairs end
local function get_pairs() print("finds pairs") return pairs end
local function level() print("level") return 1 end
local function name() print("name") return "chunk" end
local function pattern() print("pattern") return "." end
local function text() print("text") return "ab" end
local function module() print("module") return "bit" end
local function more() print("more") return "ignored" end

assert(get_loadstring()("return 1"))()
print(get_loadstring()("return 2", name())())
print(type(getfenv(level())), type(get_getfenv()(level())))
local _ = getfenv(level())
_ = get_getfenv()(1)
print(type(getfenv(level(), more())))
for c in get_gmatch()("ab", ".") do print(c) end
for c in get_gmatch()(text(), pattern()) do print(c) end
for c in string.gmatch(text(), pattern(), more()) do print(c) end
for c in text():gmatch(pattern()) do print(c) end
local string_of = { library = string }
local function library() print("library") return string_of.library end
for c in library().gmatch("cd", ".") do print(c) end
for i, v in get_ipairs()({ "x" }) do print(i, v) end
for k, v in get_pairs()({ y = 1 }) do print(k, v) end
print(get_require()("bit") == bit, require(module()) == bit, get_require()(module(), more()) == bit)
_ = require(module())
print((text()):upper(), (text()):gsub(pattern(), more()))
