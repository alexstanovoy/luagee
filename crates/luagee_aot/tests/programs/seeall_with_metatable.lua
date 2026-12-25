-- `package.seeall` updates an existing metatable's `__index` and creates one when absent.
word = "found"

local meta = {}
local own = setmetatable({}, meta)
print("before", own.word, meta.__index == _G)
package.seeall(own)
print("after", own.word, meta.__index == _G, getmetatable(own) == meta)

-- An existing `__index` is replaced by `_G`, and other tables sharing the metatable see it too.
local shared = { __index = { word = "before" } }
local first = setmetatable({}, shared)
local second = setmetatable({}, shared)
print("shared_before", first.word, second.word, shared.__index == _G)
package.seeall(first)
print("shared_after", first.word, second.word, shared.__index == _G)

-- A table without a metatable gets a fresh one whose `__index` is `_G`.
local bare = {}
print("bare_before", bare.word, getmetatable(bare))
package.seeall(bare)
print("bare_after", bare.word, getmetatable(bare).__index == _G)

-- A delayed `setmetatable` pointing `__index` to `_G` must not leak globals before it runs.
local delayed = {}
print("delayed_before", delayed.word)
setmetatable(delayed, { __index = _G })
print("delayed_after", delayed.word)

-- A multi-hop `__index` chain whose outer metatable is attached later must yield nil beforehand.
local leaf = { answer = 42 }
local mid = setmetatable({}, { __index = leaf })
local outer = {}
print("chain_before", outer.answer)
setmetatable(outer, { __index = mid })
print("chain_after", outer.answer)

-- `_G` itself used as a metatable attached later.
__index = { tag = "global_mt" }
local gmt = {}
print("gmt_before", gmt.tag)
setmetatable(gmt, _G)
print("gmt_after", gmt.tag)
__index = nil
