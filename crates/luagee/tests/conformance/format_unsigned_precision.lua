-- %u honors integer precision and disables zero-padding when precision is given, matching LuaJIT.
for _, fmt in ipairs({
  "%u", "%.5u", "%.0u", "%05.2u", "%5.2u", "%-5.2u", "%05u", "%5.0u", "%#u", "%#.4u",
}) do
  for _, v in ipairs({0, 1, 42, -1}) do
    print(fmt, v, "[" .. string.format(fmt, v) .. "]")
  end
end
