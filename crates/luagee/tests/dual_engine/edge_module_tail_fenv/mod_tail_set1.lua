return setfenv(1, setmetatable({ who = "new" }, { __index = _G }))
