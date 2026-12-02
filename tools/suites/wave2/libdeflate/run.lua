local survey = require("survey")
local codec = require("LibDeflate")
local roundtrip = require("roundtrip")
local prefix = "inputs.reference."
local items = require(prefix .. "item_strings")
local dictionary_text = require("inputs.wowdict")
local dictionary = codec:CreateDictionary(dictionary_text, 32768, codec:Adler32(dictionary_text))

for _, flavor in ipairs({"deflate", "zlib", "deflate_with_dict", "zlib_with_dict"}) do
  survey.case("upstream zlib reference " .. flavor, function()
    local encoded = require(prefix .. "item_strings_" .. flavor)
    local plain, remaining
    if flavor == "deflate" then
      plain, remaining = codec:DecompressDeflate(encoded)
    elseif flavor == "zlib" then
      plain, remaining = codec:DecompressZlib(encoded)
    elseif flavor == "deflate_with_dict" then
      plain, remaining = codec:DecompressDeflateWithDict(encoded, dictionary)
    else
      plain, remaining = codec:DecompressZlibWithDict(encoded, dictionary)
    end
    assert(plain == items and remaining == 0, "reference stream mismatch")
  end)
end

survey.case("upstream WeakAuras print framing", function()
  local plain = require(prefix .. "decode_6bit_weakaura")
  local encoded = require(prefix .. "encode_6bit_weakaura")
  assert(codec:EncodeForPrint(plain) == encoded, "EncodeForPrint mismatch")
  assert(codec:DecodeForPrint(encoded) == plain, "DecodeForPrint mismatch")
end)

for _, name in ipairs(roundtrip.names) do
  survey.case("DEFLATE and zlib round trips " .. name, function()
    local input = require("inputs." .. name)
    local deflate = codec:CompressDeflate(input, roundtrip.options)
    local zlib = codec:CompressZlib(input, roundtrip.options)
    assert(codec:DecompressDeflate(deflate) == input, "DEFLATE round trip")
    assert(codec:DecompressZlib(zlib) == input, "zlib round trip")
    print(("STREAM\t%s\t%d\t%08x\t%s\t%s"):format(name, #input, codec:Adler32(input),
      survey.hex(deflate), survey.hex(zlib)))
  end)
end
survey.finish()
