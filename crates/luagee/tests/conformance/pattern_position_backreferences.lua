-- A position capture reports an offset, so it cannot match a substring backreference.
print(string.match("a", "^()%1"))
print(string.find("a", "^()%1"))
print(string.gsub("a", "()%1", "x"))
