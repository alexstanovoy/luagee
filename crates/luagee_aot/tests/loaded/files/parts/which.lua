-- Whose globals a compiled module has.
made_by = who or "nobody"
return { who = who, globals = getfenv(1) }
