local info = debug.getinfo(1, "S")
return {
    source = info.source,
    short_src = info.short_src,
    fail = function()
        error("dotted_boom")
    end,
}
