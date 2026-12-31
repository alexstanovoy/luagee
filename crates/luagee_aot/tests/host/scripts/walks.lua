-- Calls its function once. Every instance of this chunk has globals of its own, and its host all that is in them.
function Walk(n)
  return n + 1
end

return Walk(1)
