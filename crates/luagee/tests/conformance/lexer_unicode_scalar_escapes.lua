for _, digits in ipairs({"0", "7F", "80", "7FF", "800", "D7FF", "D800", "DFFF", "E000", "10000", "10FFFF", "110000"}) do
    local read = loadstring('return "\\u{' .. digits .. '}"')
    if read then
        print(digits, string.byte(read(), 1, -1))
    else
        print(digits, "invalid escape")
    end
end
