-- Hyprland in tpd: the desktop of a tpd session, on the VM's virtio-gpu display or nested in
-- tpd's fullscreen window. Installed as /etc/skel/.config/hypr/hyprland.lua;
-- ~/.config/hypr/hyprland.lua is the user's copy.
-- Logging out is tpd's Ctrl+Alt+Backspace (Hyprland exiting on its own leaves an empty session).
-- Reference: Hyprland's example, $hyprland/share/hypr/hyprland.lua.

local terminal = "ghostty"
local menu     = "fuzzel"

-- The display (or tpd's window): its size, at the scale its DPI asks for.
hl.monitor({ output = "", mode = "preferred", position = "auto", scale = "auto" })

-- On the VM's own display (TPD_LINUX_DISPLAY, tpd-linux run) the cursor is drawn into the frame:
-- libkrun's virtio-gpu has no cursor plane. Nested in tpd, tpd draws the cursor Hyprland sets.
if os.getenv("TPD_LINUX_DISPLAY") == "virtio-gpu" then
    hl.config({ cursor = { no_hardware_cursors = 1 } })
end

hl.env("XCURSOR_SIZE", "24")
hl.env("HYPRCURSOR_SIZE", "24")

local mainMod = "SUPER" -- Command on Mac keyboards

hl.bind(mainMod .. " + Return", hl.dsp.exec_cmd(terminal))
hl.bind(mainMod .. " + D",      hl.dsp.exec_cmd(menu))
hl.bind(mainMod .. " + Q",      hl.dsp.window.close())
hl.bind(mainMod .. " + V",      hl.dsp.window.float({ action = "toggle" }))
hl.bind(mainMod .. " + F",      hl.dsp.window.fullscreen())
hl.bind(mainMod .. " + J",      hl.dsp.layout("togglesplit"))

hl.bind(mainMod .. " + left",  hl.dsp.focus({ direction = "left" }))
hl.bind(mainMod .. " + right", hl.dsp.focus({ direction = "right" }))
hl.bind(mainMod .. " + up",    hl.dsp.focus({ direction = "up" }))
hl.bind(mainMod .. " + down",  hl.dsp.focus({ direction = "down" }))

for i = 1, 10 do
    local key = i % 10 -- 10 maps to key 0
    hl.bind(mainMod .. " + " .. key,         hl.dsp.focus({ workspace = i }))
    hl.bind(mainMod .. " + SHIFT + " .. key, hl.dsp.window.move({ workspace = i }))
end

hl.bind(mainMod .. " + mouse:272", hl.dsp.window.drag(),   { mouse = true })
hl.bind(mainMod .. " + mouse:273", hl.dsp.window.resize(), { mouse = true })

hl.on("hyprland.start", function ()
    hl.exec_cmd(terminal)
end)
