local n = 0
return {
    name = ...,
    bump = function()
        n = n + 1
        return n
    end,
    count = function()
        return n
    end,
}
