-- Modules are part of the program.
local shapes = require("modules.shapes")
return shapes.area(3, 4), require("modules.shapes") == shapes, package.loaded["modules.shapes"] == shapes
