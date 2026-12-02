local codec = require("LibDeflate")
local roundtrip = require("roundtrip")
local streams = require("streams")

for _, name in ipairs(roundtrip.names) do
  local input = require("inputs." .. name)
  local expected = streams[name]
  assert(codec:CompressDeflate(input, roundtrip.options) == expected.deflate, name .. " DEFLATE bytes changed")
  assert(codec:CompressZlib(input, roundtrip.options) == expected.zlib, name .. " zlib bytes changed")
end

print("LIBDEFLATE-COMPRESS-OK")
