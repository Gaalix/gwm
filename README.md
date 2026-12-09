# gwm

A personal, single-machine Wayland compositor and desktop environment written in Rust on top of [Smithay](https://github.com/Smithay/smithay) `0.7`.

## Target Machine

`gwm` hardcodes one known workstation instead of carrying dynamic multi-GPU, laptop power-profile, or general settings abstractions.

| Component | Spec | Role / Node |
| :--- | :--- | :--- |
| **CPU** | AMD Ryzen 9 7900X (dual-CCD Zen 4, `target-cpu=znver4`) | CCD 1 (`6-11,18-23`) for `gwm` + PipeWire; CCD 0 (`0-5,12-17`) for games |
| **Memory** | 64 GiB DDR5-6000 | Locked compositor RSS (`mlockall`) and PipeWire DSP buffers |
| **GPU** | NVIDIA GeForce RTX 4070 Ti SUPER | `/dev/dri/card1` (DRM/KMS, EGL/GLES, `linux-drm-syncobj-v1`) |
| **Primary Display (`DP-1`)** | LG UltraGear 27GS95QE, 27" `2560x1440 @ 240 Hz` WOLED (EDID `GSM5C7C`) | Zero-chrome focus canvas (`#000000` black, maximized default, direct scanout, fullscreen VRR) |
| **Secondary Display (`HDMI-A-1`)** | AOC 27B3HA2, 27" `1920x1080 @ 100 Hz` IPS (EDID `9987`) | Mission Control (Quickshell top bar, 4 drawers, notification toasts, comms, media) |
| **Audio** | MSI MAG B650 TOMAHAWK WIFI Realtek ALC4080 (`USB 0db0:422d`) + Beyerdynamic MMX 330 PRO | Rear Speaker DAC (`S24_3LE`, 44.1-96 kHz) and rear Mic ADC (48 kHz mono DSP) |

## Current Status

`gwm` is running in daily-driver Phase 4 state across both nested `winit` development and native DRM/KMS (`greetd` + `tuigreet` or isolated TTY3).

### Compositor (`crates/gwm`, `crates/gwm-core`, `crates/gwmctl`)

- Dual backends: a nested `--winit` dual-monitor harness (`1280x720` + `960x540`, preserving the 4:3 physical scale ratio) and a native `--udev` DRM/KMS + `libseat` + `libinput` backend with decoupled 240 Hz / 100 Hz vblank loops and zero-scramble DPMS output parking.
- Asymmetric dual-monitor geometry: proportional Y-axis seam mapping across the shared 27" bezel between 1440p and 1080p, live cross-monitor auto-rescaling (`0.75x` / `1.333x`) during pointer drags, edge drag-snapping with a top-center snap layouts pill, single-key output swapping, and debounced percentage-based window placement memory (`window_memory.json`).
- Rendering and presentation: per-output GLES post-process shaders (`DP-1` Display-P3 to sRGB gamut clamp and smooth OLED idle dimming; `HDMI-A-1` 5-tap CAS sharpening), zero-border direct scanout for solo/fullscreen windows on `DP-1`, conditional fullscreen-only VRR, and `wp-tearing-control-v1`.
- Protocols and runtime hardening: `xdg-shell`, `zwlr_layer_shell_v1`, `zxdg_decoration_manager_v1`, `linux-drm-syncobj-v1`, `pointer-constraints`, `wlr-screencopy`, `ext-data-control`, `wp_viewporter`, `zwp_idle_inhibit_v1`, `xdg_activation_v1`, and `XWayland`. On startup, `gwm` pins itself to CCD 1, requests `SCHED_RR` with `SCHED_RESET_ON_FORK`, locks RSS via `mlockall`, and restores default CPU affinity and `SCHED_OTHER` for spawned child apps.
- NDJSON Unix socket IPC (`gwmctl`): zero-Smithay CLI for querying/controlling outputs, windows, snap presets, window memory, live shaders, DPMS, config reload, overlays, OSD, and live state streaming to Quickshell.

### Quickshell Desktop (`configs/quickshell/`)

Persistent shell chrome is pinned to `HDMI-A-1` while `DP-1` remains clear until an on-demand overlay is invoked.

- `HDMI-A-1` hosts the `MissionControlBar` (running window groups, media pill, system tray with DBusMenu popups, CPU/MEM/GPU metrics, volume, clock, DS/VRR status badges), four mutually exclusive drawers (`MediaDrawer`, `NotificationDrawer`, `CalendarDrawer`, `ControlCenterDrawer`), and hover-pausing `NotificationToasts`.
- `DP-1` hosts on-demand overlays: `CommandPalette` (`all`, `apps`, `windows`, `actions`, and `clipboard` modes), hold-Alt `WindowSwitcher`, `PowerMenu` (with two-step confirmation for destructive actions), `PolkitDialog`, `SnapOverlay`, and a gaming-guarded `OsdPill` that automatically reroutes to `HDMI-A-1` whenever `DP-1` has a fullscreen window.
- Shared Obsidian UI primitives live under `configs/quickshell/components/` (`DrawerSurface`, `IconButton`, `NotificationCard`, `Slider`, `MenuRow`), backed by `theme/Theme.qml` and `services/` (`GwmIpc`, `AudioService`, `MediaService`, `NetworkService`, `NotificationService`, `ClipboardService`, `PinnedAppsService`, `SystemMetrics`).

### Obsidian OLED Theme

A unified dark palette (`#000000` OLED canvas, `#0D0D10` elevated surfaces, `#5E9EFF` accent, `Inter` / `JetBrains Mono`) is applied across every toolkit via session-scoped `XDG_CONFIG_DIRS`, `XDG_DATA_DIRS`, `DCONF_PROFILE`, and `xdg-desktop-portal` (`gwm-portals.conf`) without mutating `~/.config/`:

- Compositor server-side decorations (`32px` Obsidian titlebars, `10px` rounded corners when floating or snapped, `1px #1E1E2E` frame, SDF window buttons).
- GTK3 and GTK4 themes aligned to `32px` headerbars and matching button greys (`#D0D0DC` active, `#6E6E80` backdrop).
- Qt6 (`qt6ct`), KDE (`kdeglobals`, `dolphinrc`, `Obsidian.colors`, Dolphin Ghostty service menu), `Obsidian` window-control icon overlay, and Ghostty terminal config.

### Audio Stack (`configs/audio/` & `configs/scripts/gwm-audio-*`)

PipeWire `filter-chain` DSP and WirePlumber rules are tuned specifically for the Beyerdynamic MMX 330 PRO wired to the motherboard Realtek ALC4080 rear jacks:

- Three virtual playback sinks routed to the rear Speaker DAC (`S24_3LE`, dynamic 44.1/48/88.2/96 kHz): `mmx330_music` (default, Harman Over-Ear PEQ + BS2B crossfeed), `mmx330_cinema` (7.1 MIT KEMAR SOFA HRTF + Harman PEQ), and `mmx330_game` (low-latency stereo Harman PEQ).
- One virtual capture source (`mmx330_studio_mic`, 48 kHz mono): 85 Hz high-pass filter, +14 dB float preamp, DeepFilterNet LADSPA noise suppression, vocal EQ, and LSP downward expander, compressor, and `-1.0 dBFS` limiter.
- WirePlumber disables unused NVIDIA HDMI audio and unused ALC4080 endpoints, disables sink/source suspend to prevent pops, and sets raw ALSA priority below the virtual profiles. A systemd user drop-in pins PipeWire to CCD 1 with realtime limits.
- `gwm-audio-watcher.py` combines explicit game PIDs registered by `gwm-game-run.sh` with `gwm` IPC and `/proc` scanning (with launcher/browser/editor/media exclusions). When a game starts, it saves the active sink, switches to `effect_input.mmx330_game`, and locks `clock.force-quantum` to `256`; 4 seconds after the game exits, it restores the previous sink and quantum. `gwm-audio-sync.sh` manages `~/.config/` symlinks and mutes unused ALC4080 capture inputs, and `AudioService.qml` exposes profile/device switching in the Control Center drawer.

## Keybinding Cheat Sheet

Sourced directly from [configs/gwm/config.toml](configs/gwm/config.toml).

| Shortcut | Action |
| :--- | :--- |
| `Super + Space` | Toggle Command Palette (`all` mode) |
| `Super + Shift + Space` | Toggle Command Palette (`actions` mode) |
| `Super + V` | Toggle Clipboard History overlay |
| `Super + Shift + E` | Toggle Power Menu overlay |
| `Super + Return` | Launch Ghostty terminal |
| `Super + E` | Launch Dolphin file manager |
| `Alt + Tab` / `Alt + Shift + Tab` | Hold-Alt Window Switcher (next / previous) |
| `Super + S` or `Super + Tab` | Swap all windows between `DP-1` and `HDMI-A-1` |
| `Super + O` | Move focused window to the other monitor |
| `Super + M` | Toggle maximize |
| `Super + F` | Toggle fullscreen |
| `Super + Left` / `Right` / `Up` / `Down` | Snap to left half, right half, top half, or bottom half |
| `Super + Shift + Left` / `Right` | Snap to dev split left / dev split right |
| `Super + 1` / `2` | Snap to dev split left / dev split right |
| `Super + 3` / `4` | Snap to left half / right half |
| `Super + Q` | Close focused window |
| `Super + Shift + R` | Live-reload `config.toml` |
| `Super + Shift + Q` | Quit `gwm` |
| `Super + Shift + S` | Interactive region screenshot (`wlr-screencopy` + `grim`/`slurp`) |
| `Print` | Active output screenshot |
| `XF86AudioRaiseVolume` / `LowerVolume` / `Mute` | Volume up / down / mute (gaming-guarded OSD) |
| `XF86AudioPlay` / `Next` / `Prev` | MPRIS play/pause, next track, previous track |

## Running

### Nested Development (`winit`)

Builds the workspace and launches a nested dual-monitor `gwm --winit` window with Quickshell and `cliphist` attached:

```bash
./configs/scripts/dev-session.sh
```

Useful flags: `--release`, `--no-build`, `--no-quickshell`, `--no-cliphist`, `--autostart`, `--config <path>`, `--state-file <path>`.

### Native TTY3 Bring-Up (`udev`)

Switch to TTY3 (`Ctrl+Alt+F3`) and run `gwm --udev` with an isolated child environment that leaves any desktop session on TTY2 untouched:

```bash
./configs/scripts/tty3-session.sh --release
```

Logs write to `$XDG_STATE_HOME/gwm/tty3.log` (`~/.local/state/gwm/tty3.log`). Press `Ctrl+Alt+F2` to switch back to TTY2 or `Super+Shift+Q` to exit.

### Standalone `greetd` + `tuigreet` Cutover

Build release binaries first, then deploy binaries, `cap_sys_nice,cap_ipc_lock+ep` capabilities, self-contained configs under `/usr/local/share/gwm/configs`, user PipeWire/WirePlumber symlinks, and `greetd` configuration:

```bash
cargo build --workspace --release

# Preview or apply full cutover from GDM3 to greetd + tuigreet
./configs/scripts/cutover-greetd.sh --dry-run --apply
sudo ./configs/scripts/cutover-greetd.sh --apply

# Fast daily sync (binaries, capabilities, deployed configs, audio symlinks only)
sudo ./configs/scripts/cutover-greetd.sh --sync

# One-command rollback to GDM3 + GNOME
sudo ./configs/scripts/cutover-greetd.sh --rollback
```

For Steam or Lutris titles, pin games to CCD 0 and trigger immediate MMX 330 PRO Game audio routing via:

```text
/usr/local/bin/gwm-game-run %command%
```

## Repository Layout

```text
gwm/
├── Cargo.toml                     # 3-crate workspace manifest and lint policy
├── rustfmt.toml                   # Stable rustfmt rules
├── .cargo/config.toml             # clang + mold + target-cpu=znver4
├── ARCHITECTURE.md                # Crate split, invariants, subsystems, and phase history
├── configs/
│   ├── audio/                     # MMX 330 PRO PipeWire DSP, PEQ, WirePlumber, CCD 1 systemd drop-in
│   ├── dconf/                     # Session-scoped dconf profile and Obsidian override database
│   ├── ghostty/                   # Ghostty Obsidian config and GTK4 headerbar CSS
│   ├── greetd/                    # greetd/tuigreet config and standalone gwm-session.sh launcher
│   ├── gtk/                       # GTK3 and GTK4 Obsidian themes (32px headerbars)
│   ├── gwm/config.toml            # Reference compositor config (autostart, shaders, runtime, keys, rules)
│   ├── kde/                       # kdeglobals and dolphinrc overrides
│   ├── qt6ct/                     # Qt6 platform theme and Obsidian color scheme
│   ├── quickshell/                # Quickshell desktop (shell.qml, bar/, components/, drawers/, overlays/, services/, theme/)
│   ├── scripts/                   # Session harnesses, greetd cutover, audio sync/watcher, game wrapper, shell supervisor
│   ├── share/                     # Desktop entries, Obsidian icon/GTK/KDE theme assets, KIO service menus
│   └── xdg-desktop-portal/        # Portal routing (kde file picker, wlr screencast/screenshot, gtk settings, gnome-keyring)
└── crates/
    ├── gwm-core/                  # Pure domain logic: topology, geometry, SSD layout, snap, switcher, memory, config, IPC
    ├── gwm/                       # Smithay 0.7 Wayland compositor binary (winit + udev backends, shaders, RT)
    └── gwmctl/                    # Zero-Smithay NDJSON IPC CLI client
```

## Documentation

- [ARCHITECTURE.md](ARCHITECTURE.md): Crate boundaries, invariants, lint policy, subsystem design, and phased implementation history.
