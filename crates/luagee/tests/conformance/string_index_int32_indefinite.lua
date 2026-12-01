for _, x in ipairs({1/0, -1/0, 0/0, 1e300, -1e300, 2^53, 2^31, -2^31, 2^32}) do
  print(
    tostring((string.match("16", "1", x))),
    tostring((string.find("16", "1", x))),
    string.sub("abc", x),
    string.sub("abc", x, 2),
    string.sub("abc", 1, x) == "",
    tostring((string.byte("abc", x))),
    tostring((string.byte("abc", x, 2))),
    tostring((string.byte("abc", 1, x)))
  )
end
