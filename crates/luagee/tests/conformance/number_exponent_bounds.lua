for _, text in ipairs({"1e1048575", "1e1048576", "1e-1048576", "0x1p+1048575", "0x1p+1048576", "-0x1p-1048576", "1e000001048575", "0x0p1048576"}) do
    local read = loadstring("return " .. text)
    print(text, tonumber(text), read and read())
end
