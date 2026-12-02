local text = "Aéλ中🙂z"
local sum = 0
for i = 1, 150000 do
    local count = assert(utf8.len(text))
    local offset = assert(utf8.offset(text, 1 + i % count))
    sum = (sum + utf8.codepoint(text, offset)) % 1000000007
    for pos, cp in utf8.codes(text) do
        sum = (sum + pos + cp) % 1000000007
    end
end
print(sum)
