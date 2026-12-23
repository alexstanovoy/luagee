-- `getfenv` takes a function or a level, and nothing else.
local get = getfenv
local function shown(ok, message) return ok, type(message) == "string" and (message:gsub("^.-:%d+: ", "")) or type(message) end
print(shown(pcall(get, "bad")))
print(shown(pcall(get, {})))
print(shown(pcall(get, true)))
print(shown(pcall(get, "x1")))
print(shown(pcall(get, newproxy())))
print(shown(pcall(get, coroutine.create(print))))
print(shown(pcall(get, "-1")))
print(shown(pcall(get, print)))
print(get() == _G, get(1) == _G, get(0) == _G, get(print) == _G, get(function() end) == _G)
-- Level 0, also as text and with a fraction, is the globals of all, whoever asks; other levels below 1 are none.
local set = setfenv
local function name(ok, given) if given == _G then return ok, "globals" end return shown(ok, given) end
for _, level in ipairs({ "0", " 0x0 ", "0.5", "-0.5", "-0", "0.999", "bad", "", "-1", "-1.5", "-1e300", "nan", "inf", "-inf" }) do
    print("text", level, name(pcall(get, level)))
end
print(name(pcall(get, 0))) print(name(pcall(get, 0.5))) print(name(pcall(get, -0.5))) print(name(pcall(get, -1)))
print(name(pcall(get, nil))) print(name(pcall(get)))
for _, level in ipairs({ "bad", "", "-1", "-1.5", "nan", "inf" }) do print("text", level, shown(pcall(set, level, {}))) end
print(shown(pcall(set, -1, {}))) print(shown(pcall(set, true, {}))) print(shown(pcall(set, nil, {})))
local function elsewhere()
    local pcall, get, set, name, print = pcall, get, setfenv, name, print
    set(1, { mine = true })
    print(name(pcall(get, "0"))) print(name(pcall(get, "0.5"))) print(name(pcall(get, "bad")))
    print(get(0).mine, get(1).mine, get().mine)
end
elsewhere()
