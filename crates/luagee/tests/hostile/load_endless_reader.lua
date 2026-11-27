-- expect: limit module_size
-- Return enough bytes per callback to reach the source cap before the fuel cap.
return load(function() return "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx" end)
