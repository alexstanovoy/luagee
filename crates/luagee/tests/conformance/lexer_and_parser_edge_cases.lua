-- Lexer syntax errors: invalid long string delimiter and escape edge cases.
local error_cases = {
    { "long_delim", "return [=x", "invalid long string delimiter" },
    { "eof_escape", 'return "\\', "unfinished string near '<eof>'" },
    { "bad_escape", 'return "\\q"', "invalid escape sequence" },
    { "unicode_no_brace", 'return "\\ux41}"', "invalid escape sequence" },
    { "unicode_empty", 'return "\\u{}"', "invalid escape sequence" },
    { "unicode_unclosed", 'return "\\u{41"', "invalid escape sequence" },
}
for _, case in ipairs(error_cases) do
    local fn, err = loadstring(case[2])
    print(case[1], fn == nil, err ~= nil and err:find(case[3], 1, true) ~= nil)
end

-- Leading-zero decimal scientific literals use e/E exponents, not hex p/P.
print(0e+1, 0e-1, 0.5e-1, 0E+2)

-- A shadowed local in an ended block must not hide capture of an outer local.
local outer = 10
do
    local outer = 20
    assert(outer == 20)
end
local function read_outer()
    return outer
end
outer = 15
print(read_outer())
