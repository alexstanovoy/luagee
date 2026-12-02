local sum = 0
for i = 1, 150000 do
    local text = string.format("row=%03d; x=%d; tag=%s", i % 1000, i % 173, "a_b")
    text = string.gsub(text, "([a-z]+)=", string.upper)
    local parts = {}
    for word in string.gmatch(text, "[%w_]+") do
        parts[#parts + 1] = word
    end
    local joined = table.concat(parts, ":")
    sum = (sum + #joined + string.byte(joined, 5)) % 1000000007
end
print(sum)
