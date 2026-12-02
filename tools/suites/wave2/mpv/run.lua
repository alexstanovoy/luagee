local assdraw = require("mp.assdraw")
local options = require("mp.options")
local msg = require("mp.msg")

local path = assdraw.ass_new()
path:an(7)
path:pos(2.5, -1.25)
path:draw_start()
path:round_rect_cw(-3.25, -1.125, 4.5, 3.875, 0.75, 1.5)
path:draw_stop()
path:new_event()
local detail = assdraw.ass_new()
detail.scale = 2
detail:draw_start()
detail:hexagon_ccw(-0.625, -1.125, 2.625, 3.875, 0.75, 1.25)
detail:rect_ccw(0, 0, 1, 2)
detail:draw_stop()
path:merge(detail)
msg.info("ASS " .. path.text)

local settings = {enabled = false, size = 5, label = "default"}
local updates = {}

local function describe()
  return ("%s|%g|%s"):format(tostring(settings.enabled), settings.size, settings.label)
end

mpv_initial_options = {
  ["wave2-enabled"] = "yes",
  ["wave2-size"] = "24",
  ["wave2-label"] = "initial",
  ["wave2-unknown"] = "ignored",
  ["other-label"] = "also ignored",
}
options.read_options(settings, nil, function(changed)
  local keys = {}
  for key, flag in pairs(changed) do
    assert(flag == true)
    keys[#keys + 1] = key
  end
  table.sort(keys)
  updates[#updates + 1] = table.concat(keys, ",") .. " " .. describe()
  msg.info("update " .. updates[#updates])
end)
mpv_initial_options = nil
assert(describe() == "true|24|initial")
msg.info("initial " .. describe())

local override = {["wave2-size"] = "12.5", ["wave2-label"] = "initial", ["wave2-enabled"] = "no"}
mpv_updates = {override, override, {["wave2-size"] = "bad"}, {}}

function mpv_verify_updates()
  assert(#updates == 2, "only changed option sets should notify")
  assert(updates[1] == "enabled,size false|12.5|initial")
  assert(updates[2] == "label,size false|5|default")
  assert(describe() == "false|5|default")
end
