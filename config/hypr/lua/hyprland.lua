-- ~/.config/hypr/hyprland.lua  (Hyprland >= 0.57.2, launched via uwsm)
-- gwm — Obsidian OLED workstation config (LG 27GS95QE-B DP-1 WOLED + AOC HDMI-A-1 IPS)
-- Zero C++ plugins. Pure Hyprland Lua config.

-- ─────────────────────────────────────────────────────────────────────────────
-- 1. Monitors (scale=1 on both; top-aligned for smooth top-bar travel)
-- ─────────────────────────────────────────────────────────────────────────────
hl.monitor({
  output            = "DP-1",
  mode              = "2560x1440@240",
  position          = "0x0",
  scale             = 1,
  bitdepth          = 10,
  cm                = "srgb",     -- desktop pure sRGB (NOT "auto", which selects wide gamut at 10bpc)
  sdr_eotf          = "default",
  sdrbrightness     = 1.0,
  sdrsaturation     = 1.0,
  sdr_min_luminance = 0.005,      -- true-black WOLED SDR->HDR
  sdr_max_luminance = 203,        -- BT.2408 / calibrated SDR white
  min_luminance     = 0,
  max_luminance     = 604,        -- LG 27GS95QE-B EDID peak
  max_avg_luminance = 277,        -- LG 27GS95QE-B EDID MaxFALL
  vrr               = 3,          -- fullscreen game/video only (set 0 if dark-scene VRR flicker bothers)
})

hl.monitor({
  output   = "HDMI-A-1",
  mode     = "1920x1080@100",
  position = "2560x0",            -- or "2560x180" for physical bezel centering
  scale    = 1,
  bitdepth = 8,                   -- 6-bit+FRC IPS; never request 10bpc
  cm       = "srgb",
  vrr      = 0,                   -- mixed-refresh NVIDIA secondary stays fixed-rate
})

-- ─────────────────────────────────────────────────────────────────────────────
-- 2. Core Configuration
-- ─────────────────────────────────────────────────────────────────────────────
hl.config({
  general = {
    layout           = "master",
    gaps_in          = 1,         -- 1px divider between split panes
    gaps_out         = 0,
    border_size      = 1,
    col              = { active_border = "#1E1E2E", inactive_border = "#1E1E2E" },
    resize_on_border = false,
    allow_tearing    = false,     -- DROPPED: conflicts with DS + HW cursors on 0.57.x
    snap             = { enabled = false },
  },
  master = {
    new_status  = "slave",
    mfact       = 0.65,           -- exact 65/35 dev split default
    orientation = "left",
    new_on_top  = false,
  },
  decoration = {
    rounding              = 10,
    rounding_power        = 2.0,  -- circular radius matching Obsidian
    border_part_of_window = true,
    active_opacity        = 1.0,
    inactive_opacity      = 1.0,
    dim_inactive          = false,
    blur                  = { enabled = false },
    shadow                = { enabled = false },
    glow                  = { enabled = false },
    motion_blur           = { enabled = false },
    wobble                = { enabled = false },
  },
  render = {
    cm_enabled            = true,
    cm_auto_hdr           = 1,    -- automatic HDR10 on fullscreen HDR content (cm_fs_passthrough removed in 0.55)
    use_fp16              = 2,    -- FP16 in HDR
    direct_scanout        = 2,    -- game content only (per-game escape: content="video")
    new_render_scheduling = false,-- avoid stutter regressions (#10979)
  },
  input = {
    accel_profile = "flat",       -- 1:1 raw 8K mouse input (never force_no_accel)
    sensitivity   = 0.0,
    kb_layout     = "us",
    kb_options    = "caps:escape",
    repeat_delay  = 200,
    repeat_rate   = 25,
    follow_mouse  = 1,
  },
  cursor = {
    no_hardware_cursors = 2,      -- auto; keep HW cursor planes for DS
    use_cpu_buffer      = 2,      -- auto CPU-buffered HW cursors on NVIDIA
    no_break_fs_vrr     = 2,
  },
  misc = {
    background_color          = "#000000", -- true-black OLED canvas
    disable_hyprland_logo     = true,
    force_default_wallpaper   = 0,
    disable_splash_rendering  = true,
    vrr                       = 0,         -- per-monitor override on DP-1 only
    vfr                       = true,
    key_press_enables_dpms    = true,
    mouse_move_enables_dpms   = true,
    session_lock_xray         = false,
    session_lock_blur         = false,
    on_focus_under_fullscreen = 1,
  },
  xwayland = {
    force_zero_scaling = true,
  },
  group = {
    auto_group = false,
    groupbar   = { enabled = false },
  },
})

-- ─────────────────────────────────────────────────────────────────────────────
-- 3. Crisp 240 Hz Animations (~80 ms); Quickshell owns its own layer motion
-- ─────────────────────────────────────────────────────────────────────────────
hl.curve("crisp", { type = "bezier", points = { { 0.16, 1.0 }, { 0.30, 1.0 } } })
hl.animation({ leaf = "windowsIn",   enabled = true,  speed = 0.8, bezier = "crisp", style = "popin 98%" })
hl.animation({ leaf = "windowsOut",  enabled = true,  speed = 0.6, bezier = "crisp", style = "popin 98%" })
hl.animation({ leaf = "windowsMove", enabled = true,  speed = 1.0, bezier = "crisp" })
hl.animation({ leaf = "layersIn",    enabled = true,  speed = 0.8, bezier = "crisp", style = "fade" })
hl.animation({ leaf = "layersOut",   enabled = true,  speed = 0.6, bezier = "crisp", style = "fade" })
hl.animation({ leaf = "workspaces",  enabled = true,  speed = 0.8, bezier = "crisp", style = "fade" })
hl.animation({ leaf = "border",      enabled = false })

-- ─────────────────────────────────────────────────────────────────────────────
-- 4. Monitor-Bound Workspaces & Zero-Chrome Solo Canvas on DP-1
-- ─────────────────────────────────────────────────────────────────────────────
hl.workspace_rule({ workspace = "1", monitor = "DP-1", default = true, persistent = true })
hl.workspace_rule({ workspace = "2", monitor = "DP-1" })
hl.workspace_rule({ workspace = "3", monitor = "DP-1" })
hl.workspace_rule({ workspace = "4", monitor = "DP-1" })
hl.workspace_rule({ workspace = "6", monitor = "HDMI-A-1", default = true, persistent = true })

hl.workspace_rule({ workspace = "w[tv1] m[DP-1]", gaps_in = 0, gaps_out = 0 })
hl.workspace_rule({ workspace = "f[1] m[DP-1]",   gaps_in = 0, gaps_out = 0 })
hl.window_rule({ name = "dp1-solo-zero-chrome", match = { workspace = "w[tv1] m[DP-1]", float = false }, border_size = 0, rounding = 0 })
hl.window_rule({ name = "dp1-max-zero-chrome",  match = { workspace = "f[1] m[DP-1]",   float = false }, border_size = 0, rounding = 0 })

-- ─────────────────────────────────────────────────────────────────────────────
-- 5. Smart VRR & Direct Scanout Rules (prevent YouTube/browser VRR flicker!)
-- ─────────────────────────────────────────────────────────────────────────────
hl.window_rule({ name = "vrr-games-steam",  match = { class = "^steam_app_.*$" }, content = "game" })
hl.window_rule({ name = "vrr-games-lutris", match = { class = "^lutris[-_].*$" }, content = "game" })
hl.window_rule({ name = "vrr-games-exe",    match = { class = ".*\\.exe$" },      content = "game" })
hl.window_rule({ name = "vrr-gamescope",    match = { class = "^gamescope$" },    content = "game", fullscreen = true })
hl.window_rule({ name = "vrr-block-media",  match = { class = "^(firefox|chromium|google-chrome|brave-browser|zen|mpv|vlc)$" }, content = "none", no_vrr = true })
hl.window_rule({ name = "float-dialogs",    match = { class = "^(xdg-desktop-portal-kde|org\\.kde\\.polkit-kde-authentication-agent-1|hyprpolkitagent)$" }, float = true })

-- ─────────────────────────────────────────────────────────────────────────────
-- 6. Layer Rules (Quickshell surfaces)
-- ─────────────────────────────────────────────────────────────────────────────
hl.layer_rule({ name = "qs-no-anim", match = { namespace = "^(gwm|mission-control)" }, no_anim = true })

-- ─────────────────────────────────────────────────────────────────────────────
-- 7. Keybinds (clean, deduplicated; Super+Shift+Q footgun removed)
-- ─────────────────────────────────────────────────────────────────────────────
-- Launchers & Quickshell IPC
hl.bind("SUPER + Return",        hl.dsp.exec_cmd("ghostty"))
hl.bind("SUPER + E",             hl.dsp.exec_cmd("dolphin"))
hl.bind("SUPER + Space",         hl.dsp.exec_cmd("qs -c gwm ipc call shell togglePalette all"))
hl.bind("SUPER + SHIFT + V",     hl.dsp.exec_cmd("qs -c gwm ipc call shell toggleClipboard"))
hl.bind("SUPER + Escape",        hl.dsp.exec_cmd("qs -c gwm ipc call shell togglePowerMenu"))

-- Window lifecycle
hl.bind("SUPER + Q",             hl.dsp.window.close())
hl.bind("SUPER + M",             hl.dsp.window.fullscreen({ mode = "maximized" }))
hl.bind("SUPER + F",             hl.dsp.window.fullscreen({ mode = "fullscreen" }))
hl.bind("SUPER + V",             hl.dsp.window.float({ action = "toggle" }))

-- Master layout splits
hl.bind("SUPER + 1",             hl.dsp.layout("mfact exact 0.65"))
hl.bind("SUPER + 2",             hl.dsp.layout("swapwithmaster auto"))
hl.bind("SUPER + 3",             hl.dsp.layout("mfact exact 0.50"))

-- Move / follow across monitors
hl.bind("SUPER + O",             hl.dsp.window.move({ monitor = "HDMI-A-1", follow = false }))
hl.bind("SUPER + SHIFT + O",     hl.dsp.window.move({ monitor = "DP-1", follow = true }))

-- Vim-style focus
hl.bind("SUPER + H",             hl.dsp.focus({ direction = "l" }))
hl.bind("SUPER + L",             hl.dsp.focus({ direction = "r" }))
hl.bind("SUPER + K",             hl.dsp.focus({ direction = "u" }))
hl.bind("SUPER + J",             hl.dsp.focus({ direction = "d" }))

-- Floating snap presets (gwmctl)
hl.bind("SUPER + Left",          hl.dsp.exec_cmd("/usr/local/bin/gwmctl snap half_left"))
hl.bind("SUPER + Right",         hl.dsp.exec_cmd("/usr/local/bin/gwmctl snap half_right"))
hl.bind("SUPER + Up",            hl.dsp.exec_cmd("/usr/local/bin/gwmctl snap top_half"))
hl.bind("SUPER + Down",          hl.dsp.exec_cmd("/usr/local/bin/gwmctl snap bottom_half"))
hl.bind("SUPER + SHIFT + Left",  hl.dsp.exec_cmd("/usr/local/bin/gwmctl snap dev_split_left"))
hl.bind("SUPER + SHIFT + Right", hl.dsp.exec_cmd("/usr/local/bin/gwmctl snap dev_split_right"))

-- Screenshots
hl.bind("SUPER + SHIFT + S",     hl.dsp.exec_cmd("/usr/local/bin/gwmctl screenshot region"))
hl.bind("Print",                 hl.dsp.exec_cmd("/usr/local/bin/gwmctl screenshot output"))

-- Native Alt+Tab cycling + raise to top
hl.bind("ALT + Tab", function()
  hl.dispatch(hl.dsp.window.cycle_next())
  hl.dispatch(hl.dsp.window.alter_zorder({ mode = "top" }))
end)
hl.bind("ALT + SHIFT + Tab", function()
  hl.dispatch(hl.dsp.window.cycle_next({ next = false }))
  hl.dispatch(hl.dsp.window.alter_zorder({ mode = "top" }))
end)

-- Hex voice dictation
hl.bind("ALT + Space",           hl.dsp.exec_cmd("hex dictation toggle"))
hl.bind("ALT + SHIFT + V",       hl.dsp.exec_cmd("hex paste-last"))

-- Volume / media with gaming-guarded OSD
hl.bind("XF86AudioRaiseVolume", hl.dsp.exec_cmd("wpctl set-volume -l 1.0 @DEFAULT_AUDIO_SINK@ 5%+ && /usr/local/bin/gwmctl osd volume"), { repeating = true, locked = true })
hl.bind("XF86AudioLowerVolume", hl.dsp.exec_cmd("wpctl set-volume @DEFAULT_AUDIO_SINK@ 5%- && /usr/local/bin/gwmctl osd volume"), { repeating = true, locked = true })
hl.bind("XF86AudioMute",        hl.dsp.exec_cmd("wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle && /usr/local/bin/gwmctl osd mute"), { locked = true })
hl.bind("XF86AudioPlay",        hl.dsp.exec_cmd("playerctl play-pause && /usr/local/bin/gwmctl osd media"), { locked = true })
hl.bind("XF86AudioNext",        hl.dsp.exec_cmd("playerctl next && /usr/local/bin/gwmctl osd media"), { locked = true })
hl.bind("XF86AudioPrev",        hl.dsp.exec_cmd("playerctl previous && /usr/local/bin/gwmctl osd media"), { locked = true })
