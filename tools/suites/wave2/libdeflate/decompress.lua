local codec = require("LibDeflate")
local roundtrip = require("roundtrip")
local streams = require("streams")

for _, name in ipairs(roundtrip.names) do
  local expected = require("inputs." .. name)
  local input = streams[name]
  local deflate, deflate_remaining = codec:DecompressDeflate(input.deflate)
  local zlib, zlib_remaining = codec:DecompressZlib(input.zlib)
  assert(deflate == expected and deflate_remaining == 0, name .. " DEFLATE decode changed")
  assert(zlib == expected and zlib_remaining == 0, name .. " zlib decode changed")
end

print("LIBDEFLATE-DECOMPRESS-OK")
