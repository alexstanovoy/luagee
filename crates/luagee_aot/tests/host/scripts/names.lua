-- Functions that rely on each other and on a table, for a host that changes them.
Name = "program"
Defaults = { size = 1 }

function Who()
  return Name
end

function Greeting()
  return "hello " .. Who()
end

function Color()
  return Defaults.color
end
