-- A chunk that only its host runs, always with globals of its own.
state = (state or 0) + 1
return state
