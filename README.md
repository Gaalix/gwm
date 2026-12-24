# gwm — Hyprland OLED Workstation (Blood 0.0.19 + Quickshell 0.3.2)

A single-workstation, hardware-tuned Hyprland desktop installed idempotently from this repository. The legacy custom compositor and Python daemons are gone: **Hyprland** provides the compositor, **uwsm + greetd/tuigreet** the session, **Quickshell 0.3.2** the Mission Control shell on the secondary display, **Blood 0.0.19** the native system tools, and **PipeWire/WirePlumber + LADSPA/LV2** the MMX 330 PRO audio DSP.

No C++ compositor plugins, no hardcoded personal usernames, no removable-media mount paths, no per-run scripts: everything is rendered from templates into immutable config releases by one installer.

---

## Target Hardware

| Component | Specification | Notes |
| :--- | :--- | :--- |
| **CPU** | AMD Ryzen 9 7900X (dual-CCD Zen 4) | CCD0 `0-5,12-17` for games (`game.slice`); CCD1 `6-11,18-23` for desktop/audio (`session.slice`); `irqbalance` masked and xHCI IRQs pinned to CCD1 |
| **Motherboard** | MSI MAG B650 Tomahawk WiFi | NCT6687D SuperIO via in-tree `nct6683 force=1`; RTL8125BG 2.5GbE via `r8169`; Realtek ALC4080 USB audio `0db0:422d` (`Mic1` ADC, rear `Speaker` DAC; `Line1` disabled) |
| **GPU** | NVIDIA GeForce RTX 4070 Ti SUPER (Ada, 16 GB) | `nvidia-open` (or `nvidia-open-dkms` on custom kernels) + DRM modeset; `NVreg_UseKernelSuspendNotifiers=1`; Wayland free-buffer-pool cap |
| **Primary display (`DP-1`)** | LG UltraGear 27GS95QE-B, 27" 2560×1440 @ 240 Hz 10-bit RWBG WOLED | `scale=1`, `cm=srgb`, peak 604 nits / MaxFALL 277; zero-chrome WOLED canvas |
| **Secondary display (`HDMI-A-1`)** | AOC 27B3HA2, 27" 1920×1080 @ 100 Hz 8-bit IPS | `scale=1`, `position=2560x0` (top-aligned), `vrr=0`; Mission Control bar + drawers |
| **Audio** | Beyerdynamic MMX 330 PRO on Realtek ALC4080 USB audio | 3 virtual playback sinks + 1 always-on studio-mic source (`effect_input.mmx330_studio_mic`) |
| **Memory / storage** | 64 GiB DDR5, NVMe (ext4) | zram (`min(ram/4, 16384)`, zstd) + `zswap.enabled=0`; dynamic NVMe `noatime` |
| **Input** | 8K polling keyboard/mouse | flat 1:1 pointer acceleration, Caps→Escape |

**Supported systems**

| System | Role | Hyprland profile | Audio / DSP |
| :--- | :--- | :--- | :--- |
| **CachyOS / Arch Linux** | Primary | Hyprland ≥ 0.57.0 → Lua `hyprland.lua` (tested on 0.57.2) | PipeWire 1.6.12: SOFA `normalize = true`; `deepfilternet-ladspa`, `libmysofa`, AUR `ladspa-bs2b` (optional `hex-bin`); packages from `pacman` |
| **Ubuntu 26.04 LTS** | Secondary | Hyprland 0.53.3 → Hyprlang `hyprland.conf` | PipeWire 1.6.2: SOFA normalize omitted; Quickshell 0.3.2 source-built; SHA256-verified DeepFilterNet v0.5.6 `.so`; APT packages |

> **CachyOS ISO install note:** in the desktop selection, uncheck `cachyos-hypr-noctalia` and skip `cachyos-hyprland-settings` and `linux-cachyos-rc`; run `./install.sh --apply` after first login or from the live/chroot environment for a clean baseline.

---

## Fresh-System Install

Clone this repository (anywhere; resolved via `readlink -f`), then from its root:

```bash
# 1. Inspect what will happen (no changes)
./install.sh --dry-run

# 2. Full idempotent install as root (packages, Blood, assets, config release,
#    system tuning, audio, desktop, greetd + PAM)
sudo ./install.sh --apply

# 3. Fast iterative sync (Blood rebuild + new config release + user reloads;
#    does NOT touch packages, greetd/PAM, or kernel/system tuning)
sudo ./install.sh --sync

# 4. Inspect the result / verify on the running desktop
./install.sh --status
gwmctl doctor --strict
```

Reboot after `--apply` so the kernel cmdline, modules, udev rules, sysctl, NVIDIA profile and zram take effect. Log in through `greetd` → `tuigreet` → `uwsm start -e -D Hyprland hyprland.desktop`. **Log out with `uwsm stop`** (Power Menu → Logout does this), never `hyprctl dispatch exit`.

### Installer Flags

| Flag | Effect |
| :--- | :--- |
| `--apply` | Full install: distro packages, Blood 0.0.19 + four binaries, assets, immutable config release, system tuning, audio, desktop, greetd + PAM. Idempotent. |
| `--sync` | Rebuild/install Blood binaries, stage and atomically flip `/usr/local/share/gwm/current`, refresh audio/desktop user configs and user units, restart PipeWire/WirePlumber and the user session units (`gwm-quickshell`, `gwmd`, `gwm-hypridle`, `gwm-cliphist-*`), reload Hyprland. Packages, greetd, PAM and kernel/system tuning are left untouched. |
| `--status` | Read-only report: distro, target user, current release, ledger summary, packages, Blood/binaries, PipeWire/Hyprland/Quickshell versions, `.so`/SOFA/cursor assets, system units, and `gwmctl doctor --strict` when installed. Works unprivileged as the target user. |
| `--rollback` | Read `/var/lib/gwm/install-ledger.json`, disable greetd + gwm units, remove the PAM marker block, restore the recorded prior display manager and all backed-up files, regenerate bootloader config, restore the previous config release, and archive the ledger. |
| `--dry-run` | Validate/render and print planned actions without modifying the system. Alone it implies `--apply`; combine with `--apply`, `--sync`, or `--rollback`. |
| `--skip-packages` | Skip `pacman`/`apt` package installation. |
| `--skip-blood` | Skip Blood bootstrap/build/binary installation. |
| `--with-hex` / `--skip-hex` | Install Anomaly Hex voice dictation (`hex-bin` from AUR on Arch, plus `wtype`) and enable `gwm-hex.service`. **Enabled by default**; pass `--skip-hex` to opt out (service remains `ConditionPathExists=@HEX_BIN@`-gated). |
| `--skip-opencode` | Skip OpenCode CLI + Desktop (`opencode-desktop-bin` on Arch) + Kit Langton skills (`skills.kitlangton.com`) + Blood skill + `~/.config/opencode/{AGENTS.md,opencode.json}` setup (enabled by default on `--apply` and `--sync`). |
| `--skip-devtools` | Skip Google Chrome, `nvm` v0.42.0 + latest LTS Node.js + `pnpm`, and Docker socket/group setup (enabled by default on `--apply`). |
| `--with-1password` / `--skip-1password` | Install 1Password (AUR `1password` with PGP key import on Arch; official `.deb` on Ubuntu) and enable `gwm-1password.service` (`--silent`, minimized to tray after Quickshell starts). **Enabled by default**; pass `--skip-1password` to opt out. |
| `--help`, `-h` | Show usage. |

Useful environment overrides:

- `BLOOD_ARCHIVE=/path/to/blood-0.0.19.tar.gz` with `BLOOD_ARCHIVE_SHA256=<hex>` (or a `<archive>.sha256` sidecar) for offline Blood bootstrap instead of the official installer. The complete archive (including `std-store/`, `blood-dev`, and `share/`) is extracted into `~/.blood/toolchains/v0.0.19`.
- `QUICKSHELL_SOURCE_DIR=/path` to build Quickshell 0.3.2 from a local source checkout on Ubuntu.
- `APPLE_CURSOR_ARCHIVE=/path/macOS-White.tar.xz` for offline cursor installation (SHA256 still verified).
- `GWM_LEDGER_FILE=/path` to relocate the ledger for testing.

### What the Installer Does

1. **Detection** — reads `/etc/os-release` (Arch/CachyOS via `ID=arch|cachyos` or `ID_LIKE` containing `arch` → `DISTRO_FAMILY=arch`; Ubuntu/Debian via `ID=ubuntu` or `ID_LIKE` containing `ubuntu`/`debian` → `distro_family=ubuntu`, warning if not 26.04; other distros abort), resolves `REPO_ROOT` via `readlink -f`, resolves `TARGET_USER` from `SUDO_USER` or `id -un` plus `getent passwd`, derives `TARGET_GROUP`, `TARGET_HOME`, and picks `greeter` vs `_greetd` as `GREETER_USER`.
2. **Packages** — `installer/packages-arch.sh` installs the Hyprland/Quickshell/uwsm/greetd/ghostty/dolphin/NVIDIA/audio/font/tooling set with `pacman -Syu --needed --noconfirm` (choosing `nvidia-open-dkms` on custom kernels) and installs AUR `ladspa-bs2b` (helper or `makepkg` fallback). `installer/packages-ubuntu.sh` installs the APT equivalent with per-package best-effort fallback, builds **Quickshell 0.3.2** against Qt 6 from source (`libcli11-dev`, `libjemalloc-dev`, `-DCRASH_HANDLER=OFF`, installing to `/usr/local/bin/quickshell` plus a `qs` symlink), and installs the **SHA256-verified DeepFilterNet v0.5.6** LADSPA plugin to `/usr/local/lib/ladspa/libdeep_filter_ladspa.so` (refetching a corrupt cached copy once).
3. **Blood 0.0.19** — reuses an existing `blood 0.0.19`, or installs from `BLOOD_ARCHIVE` (SHA256-verified; full toolchain extracted into `~/.blood/toolchains/v0.0.19` with `~/.blood/default` and `~/.blood/bin/{blood,blood-dev}` symlinks) or the official v0.0.19 installer as the target user. Builds `gwmd`, `gwmctl`, `gwm-perfd`, `gwm-game` with `--release --opt 3 --lto thin` into `~/.cache/gwm/blood` and installs them to `/usr/local/bin/` (0755).
4. **Assets** — installs `ful1e5/apple_cursor` v2.0.1 `macOS-White` (SHA256 `3d2f731a…b783856`) to `/usr/share/icons/macOS-White` with the `all-resize → all-scroll` symlink; installs SHA256-verified `wireproxy` v1.1.3 to `/usr/local/bin/wireproxy` for optional Twitch 2K playlist-only split-routing (dormant until `~/.config/wireproxy/wg.conf` is placed); verifies `/usr/share/libmysofa/MIT_KEMAR_normal_pinna.sofa`; resolves and exports `BS2B_SO` and `DEEPFILTER_SO`.
5. **Config release** — renders every file under `config/` through `installer/lib.sh` (tokens `@DATA_ROOT@`, `@HOME@`, `@USER@`, `@GROUP@`, `@GREETER_USER@`, `@BS2B_SO@`, `@DEEPFILTER_SO@`, `@SOFA_NORMALIZE@`, `@QUICKSHELL_BIN@`, `@HEX_BIN@`), preserves symlinks verbatim (including all 36 Obsidian icon symlinks), asserts zero hardcoded personal/removable paths, and stages it at `/usr/local/share/gwm/releases/<timestamp>-<gitsha>`, then atomically flips `/usr/local/share/gwm/current`.
6. **System tuning** — sysctl, modules-load, modprobe (NCT6683 + NVIDIA), udev (NTSync, i2c/DDC, USB HID/ALC4080/xHCI autosuspend, stable `/dev/dri/nvidia-dgpu`, RTL8125 EEE), NVIDIA VRAM profile, zram-generator, RTL8125 EEE-off udev rule + settle/retry service, systemd system/user units plus `/etc/systemd/user.conf.d/60-gwm-nofile.conf`, kernel cmdline for GRUB (drop-in + sourcing shim), Limine (`/etc/default/limine` block) and systemd-boot (`/etc/kernel/cmdline`), initramfs rebuild when `modprobe.d` changes, disables and masks `irqbalance.service`, enables `fstrim.timer`, adds the user to `i2c`, and adds `noatime` dynamically to NVMe ext4 mounts (resolving LUKS/LVM via `lsblk`) with an atomic `/etc/fstab` update via `findmnt`.
7. **Audio** — detects PipeWire version; enables `normalize = true` in the SOFA nodes only on ≥ 1.6.8; links PipeWire/client/pipewire-pulse/WirePlumber configs and the `pipewire-ccd1.conf` drop-in into `~/.config/systemd/user/{pipewire,pipewire-pulse,wireplumber}.service.d/`, and restarts the three user audio services when a session is active.
8. **Desktop** — chooses Lua (Hyprland ≥ 0.57.0) vs Hyprlang profile by `Hyprland --version`; links Hyprland/hyprlock/hypridle, uwsm env, Chromium/chrome/brave/Electron flags, portals, GTK, Qt6ct, KDE, Ghostty, Obsidian theme/icons/desktop entries/color schemes/KIO menus, Quickshell `gwm`, and the fontconfig override symlink; enables user units (online or offline wants symlinks); deploys greetd config, creates/uses the greeter user, seeds PAM from `/etc/pam.d/greetd` or `/usr/lib/pam.d/greetd`, verifies a required auth base, installs the marker-managed `pam_gnome_keyring.so` block atomically without duplicates, and switches `display-manager.service` to greetd (recording the prior DM without assuming its name).
9. **OpenCode & Agent Skills** — `installer/packages-arch.sh` installs **OpenCode Desktop** (`opencode-desktop-bin` from AUR on Arch/CachyOS), and `installer/opencode.sh` installs the **OpenCode CLI** (`~/.opencode/bin/opencode` via `https://opencode.ai/install`), fetches `https://skills.kitlangton.com/.well-known/skills.json` and syncs all SHA-256-verified skills + reference docs (`swarm`, `api-design`, `simplify`, `first-principles`, `decisions`, `catch-up`, `pr-brief`, `effect/*.md`) into `~/.agents/skills/`, symlinks `~/.agents/skills/blood` from the installed Blood toolchain, links `~/.config/opencode/AGENTS.md`, and safely merges `experimental.codemode_agents = true` into `~/.config/opencode/opencode.json` (preserving any existing user MCP/provider settings).
10. **Dev Tools, Browser & Gaming Essentials** — auto-enables `[multilib]` on Arch, installs `google-chrome` (AUR on Arch, official `.deb` on Ubuntu), `github-cli`/`gh`, `aws-cli-v2`, `base-devel`/`build-essential`, `cmake`, `ninja`, `meson`, `pkgconf`, `ripgrep`, `fd`, `fzf`, `jq`, `unzip`, `zip`, `openssh`, `docker` (socket-activated via `docker.socket` + `docker` group), `openrazer-driver-dkms` + `openrazer-daemon` + `python-openrazer` + AUR `razergenie` (Razer Viper V3 Pro 8K polling/DPI/battery GUI + `plugdev` group + explicit USB no-autosuspend udev rules), `mpv`, `gamescope`, `mangohud`, `steam`, `lib32-mangohud`, and `nvm` v0.42.0 + latest LTS Node.js + `pnpm` (symlinked at `~/.local/share/gwm-node/current` and added to `config/uwsm/env` `PATH`).

### Rollback

```bash
sudo ./install.sh --rollback --dry-run   # preview
sudo ./install.sh --rollback             # execute
```

Rollback is driven entirely by `/var/lib/gwm/install-ledger.json`:

- Disables `greetd.service`, `gwm-perfd.service`, `gwm-xhci-irq-pin.service`, `99-gwm-rtl8125-no-eee.service`, any other recorded system units, and the enabled user units (removing offline wants symlinks too).
- Removes the `# BEGIN GWM GNOME-KEYRING` … `# END GWM GNOME-KEYRING` block from `/etc/pam.d/greetd`.
- Restores the previous `/etc/systemd/system/display-manager.service` symlink and re-enables the prior display-manager unit exactly as recorded at install time — no distro display manager is hardcoded.
- Restores every file/unit/symlink/directory backed up in `/var/lib/gwm/backups/files/` atomically (copy to a sibling temp path + `mv -Tf`) and deletes paths the install created; missing `*_preexisted` ledger scalars are treated as unknown and are never deleted. A pre-existing non-symlink `current` path is backed up.
- Removes the user from `i2c` only if the installer added them; restores the previous `/usr/local/share/gwm/current` (or removes it and the newly created `releases/` tree only when recorded as not pre-existing); restores/removes the backed-up `irqbalance.service` mask link; regenerates GRUB/Limine/systemd-boot configuration when bootloader files changed; reloads systemd/udev/sysctl.
- Archives the completed ledger to `/var/lib/gwm/install-ledger.rolled-back-<UTC timestamp>.json`; backups remain under `/var/lib/gwm/backups/` for auditability.

### Uninstall Note

Packages installed via `pacman`/`apt`, the Blood toolchain under `~/.blood`, source-built Quickshell on Ubuntu, and downloaded assets in `/var/cache/gwm` are not removed by `--rollback`; the installer leaves them installed so you can re-apply quickly. Remove them with your package manager if desired.

---

## Keybindings

Identical semantics in both Hyprland profiles (`config/hypr/lua/hyprland.lua` and `config/hypr/legacy/hyprland.conf`; Super is Mod4). `layout = master`, default 65/35 split, 1 px `#1E1E2E` border, 10 px rounding, zero-chrome solo/maximized canvas on `DP-1`.

| Shortcut | Action |
| :--- | :--- |
| `Super + Return` | Launch Ghostty |
| `Super + E` | Launch Dolphin |
| `Super + Space` | Toggle Command Palette (`qs -c gwm ipc call shell togglePalette all`) |
| `Super + Shift + V` | Toggle clipboard history (Quickshell) |
| `Super + Escape` | Toggle Power Menu — Lock (`loginctl lock-session`), Display Off (`gwmctl dpms off`), Suspend (`systemctl suspend`), Reboot, Power Off, Reload (`hyprctl reload`), Logout (`uwsm stop`) |
| `Super + Q` | Close focused window gracefully (`hl.dsp.window.close()` in Lua; legacy `killactive`, not `SIGKILL`) |
| `Super + M` | Toggle maximize (fullscreen mode 1) |
| `Super + F` | Toggle fullscreen |
| `Super + V` | Toggle floating |
| `Super + 1` / `2` / `3` | Master layout: exact 0.65 / swap with master / exact 0.50 |
| `Super + O` | Move focused window to `HDMI-A-1` (follow off) |
| `Super + Shift + O` | Move focused window to `DP-1` and focus it |
| `Super + H` / `L` / `K` / `J` | Focus left / right / up / down |
| `Super + Left` / `Right` / `Up` / `Down` | `gwmctl snap half_left` / `half_right` / `top_half` / `bottom_half` (floating windows) |
| `Super + Shift + Left` / `Right` | `gwmctl snap dev_split_left` / `dev_split_right` (65/35) |
| `Super + Shift + S` | Region screenshot (`gwmctl screenshot region` → `grim`/`slurp`/`wl-copy`) |
| `Print` | Output screenshot (`gwmctl screenshot output`) |
| `Alt + Tab` / `Alt + Shift + Tab` | Native Hyprland `cycle_next` / `cycle_next({ next = false })` + `alter_zorder top` (legacy `hyprctl --batch cyclenext; alterzorder top,active`) |
| `Alt + Space` | Hex dictation toggle (optional) |
| `Alt + Shift + V` | Hex paste-last (optional) |
| `XF86AudioRaiseVolume` / `LowerVolume` / `Mute` | `wpctl` volume/mute + gaming-guarded `gwmctl osd volume` / `mute` |
| `XF86AudioPlay` / `Next` / `Prev` | `playerctl` media + gaming-guarded `gwmctl osd media` |

`gwmctl snap <preset> [address]` accepts all of the above presets plus `top_left`, `top_right`, `bottom_left`, `bottom_right`, `maximize` (aliases with hyphens and `left`/`right`/`top`/`bottom`/`max` are also accepted).

---

## Desktop, Theming & OLED Care

- **Quickshell Mission Control** (`config/quickshell/`, deployed to `~/.config/quickshell/gwm` and launched by `gwm-quickshell.service` as `@QUICKSHELL_BIN@ -c gwm`, never `-p`): `Hyprland`/`HyprIpc.qml` native IPC adapter (`usingLua` dispatch branch for 0.57.x vs 0.53.x, address normalization, targeted window actions, active-output routing), Mission Control bar (running windows, media pill, tray, CPU/MEM/GPU metrics, volume, clock), four drawers, Command Palette (`togglePalette all`), OSD pill, Power Menu, Dictation pill. Polkit uses the package **`hyprpolkitagent`** as the sole agent; there is no `PolkitDialog`.
- **Obsidian theme** (`config/share/`, `config/gtk/`, `config/qt6ct/`, `config/kde/`, `config/ghostty/`): true-black `#000000` canvas, `#0D0D10` surfaces, `#1E1E2E` 1 px borders, `#5E9EFF` accent; Inter + JetBrains Mono + Noto Color Emoji. Light/dark GTK/Qt6ct/KDE/Ghostty assets are linked into `~/.local/share` and `~/.config` (GTK CSS imports resolve through `@DATA_ROOT@`).
- **Cursor**: `macOS-White` v2.0.1 in `/usr/share/icons/macOS-White` with `all-resize → all-scroll`; `XSM` env (`XCURSOR_THEME`, `HYPRCURSOR_THEME`) sets it at 24 px.
- **WOLED fontconfig** (`config/fontconfig/99-gwm-oled.conf` → `/etc/fonts/conf.d/99-gwm-oled.conf`, a symlink through `/usr/local/share/gwm/current` — the one `/etc` exception to copied files): `rgba=none` (enum 5) to disable RGB/BGR fringes on the RWBG subpixel layout, `hintstyle=hintslight`, `lcdfilter=lcdnone`, `autohint=false`, no `embeddedbitmap=false` so Noto Color Emoji still renders; `binding="same"` aliases prefer Inter / JetBrains Mono / Noto Color Emoji over DejaVu/Noto.
- **Portals** (`config/xdg-desktop-portal/hyprland-portals.conf`): Hyprland ScreenCast/Screenshot/GlobalShortcuts/InputCapture, KDE file picker, GTK settings, gnome-keyring Secret; `RemoteDesktop=none`. Chromium/Electron flags (`--password-store=gnome-libsecret`) are linked as `chromium-flags.conf`, `chrome-flags.conf`, `brave-flags.conf`, and `electron-flags.conf`.
- **OLED protection**: `DP-1` is zero-chrome when solo/maximized, window background is `#000000`, and all persistent chrome (bar, drawers, toasts, lock UI) lives on `HDMI-A-1`. `hypridle` locks at 300 s (`loginctl lock-session` → `hyprlock --no-fade-in`; pure black on `DP-1`, native `$TIME` clock/input only on `HDMI-A-1`, `inhibit_sleep=2`) and powers off displays at 310 s via `gwmctl dpms off` (Hyprland IPC `hl.dsp.dpms` / legacy `dpms`, `wlopm` fallback) with `on-resume = gwmctl dpms on`. `misc.key_press_enables_dpms` and `mouse_move_enables_dpms` wake from DPMS because Hyprland's own DPMS state is updated.

---

## Audio DSP Stack

Target: MMX 330 PRO on the Realtek ALC4080 USB audio (`0db0:422d`), deployed into `~/.config/pipewire/pipewire.conf.d/`, `client.conf.d/`, `pipewire-pulse.conf.d/`, `~/.config/wireplumber/wireplumber.conf.d/`, and all three service drop-in directories `~/.config/systemd/user/{pipewire,pipewire-pulse,wireplumber}.service.d/`.

| Node | Role |
| :--- | :--- |
| `effect_input.mmx330_music` (default, prio 2000) | Stereo Harman PEQ + BS2B crossfeed (700 Hz, 4.5 dB) → `bs2b.so` |
| `effect_input.mmx330_cinema` (prio 1900) | 7.1 downmix → 7× PipeWire SOFA spatializers (`MIT_KEMAR_normal_pinna.sofa`, `normalize = true` only on PipeWire ≥ 1.6.8) with 120 Hz LFE low-pass fanned directly to both mixers (no `lfe_copy`) → Harman PEQ |
| `effect_input.mmx330_game` (prio 1800) | Low-latency stereo Harman PEQ for game mode |
| `effect_input.mmx330_studio_mic` (prio 2500, always-on) | Virtual source from ALC4080 `Mic1`: 85 Hz HPF → +14 dB preamp → DeepFilterNet LADSPA (`deep_filter_mono`, 15 dB limit) → vocal EQ → LSP LV2 expander/compressor/limiter |

- PipeWire defaults: 48 kHz, allowed rates `44100 48000 88200 96000`, quantum 512 (min 128, max 2048); `gwmd` drops `clock.force-quantum` to 128 while games run (~2.67 ms @ 48 kHz) and restores `0` on exit. Client and Pulse streams use resample quality 6; Spotify gets stable 1024-frame buffering rules.
- WirePlumber disables the NVIDIA HDMI audio card and unused ALC4080 endpoints (`SPDIF`, `Headphones`, `Line1`), keeps the rear Speaker DAC and `Mic1` ADC awake (`session.suspend-timeout-seconds = 0`), locks the SPA format to `S24LE` (packed 3-byte 24-bit, equivalent to ALSA `S24_3LE`) on Speaker and `Mic1` (fixed 48 kHz), and lowers raw ALSA `priority.session=500` so virtual nodes win default selection.
- `config/audio/systemd/pipewire-ccd1.conf` sets `Slice=session.slice`, `LimitRTPRIO=95`, `LimitMEMLOCK=infinity` and is deployed into all three service drop-ins (`pipewire.service.d`, `pipewire-pulse.service.d`, `wireplumber.service.d`), pinning audio to CCD1 via `session.slice`'s `AllowedCPUs=6-11,18-23`.
- Installer path tokens: Arch/CachyOS `BS2B_SO=/usr/lib/ladspa/bs2b.so`, `DEEPFILTER_SO=/usr/lib/ladspa/libdeep_filter_ladspa.so`; Ubuntu 26.04 `BS2B_SO=/usr/lib/x86_64-linux-gnu/ladspa/bs2b.so`, `DEEPFILTER_SO=/usr/local/lib/ladspa/libdeep_filter_ladspa.so`.
- Manual check: `wpctl status`, `gwmctl audio profile music|cinema|game`, `gwmctl audio status`, `gwmctl osd volume`. The Studio Mic is always-on; there is no `audio profile mic`. PipeWire 1.6.2 on Ubuntu intentionally omits `normalize = true`; `--sync`/`--apply` will not deploy a config with unsupported SOFA keys.

---

## System Tuning Summary

- **Kernel cmdline**: `amd_pstate=active preempt=full transparent_hugepage=madvise zswap.enabled=0 nvme_core.default_ps_max_latency_us=0 pcie_aspm.policy=performance usbcore.autosuspend=-1 irqaffinity=6-11,18-23` (no `amd_prefcore=disable`). The installer writes `/etc/default/grub.d/99-gwm-kernel.cfg` (ensuring `/etc/default/grub` sources `/etc/default/grub.d/*.cfg`) + `update-grub`/`grub-mkconfig` for GRUB; updates the `KERNEL_CMDLINE` block in `/etc/default/limine` + `limine-update`/`limine-mkinitcpio` (or prints flags if only `/boot/limine.conf` exists) for Limine; writes/merges `/etc/kernel/cmdline` for systemd-boot; and rebuilds initramfs when `modprobe.d` changes.
- **Sysctl** (`/etc/sysctl.d/99-gwm-workstation.conf`): dirty writeback caps, `vm.swappiness=180`, `vm.page-cluster=0`, `vm.watermark_boost_factor=0`, `vm.max_map_count=1048576`, BBR + `fq`, generous inotify limits. No `kernel.split_lock_mitigate=0`.
- **Modules/modprobe** (`ntsync`, `nct6683 force=1`, `i2c-dev`, `tcp_bbr`, `sch_fq`; NVIDIA `NVreg_UseKernelSuspendNotifiers=1 NVreg_TemporaryFilePath=/var/tmp`).
- **udev**: `/dev/ntsync` mode 0666 (Wine/Proton 10+ auto-enables NTSync), i2c group for DDC/CI, no runtime autosuspend on ALC4080, Keychron 8K devices, all USB HID (class 03), and PCI xHCI (`0x0c03*`); stable `/dev/dri/nvidia-dgpu` symlink for the NVIDIA DRM card (`99-gwm-nvidia-drm.rules`); RTL8125 EEE-off rule (`99-gwm-rtl8125-no-eee.rules`).
- **NVIDIA**: `nvidia-application-profiles-rc.d` `GLVidHeapReuseRatio=0` profile for Hyprland; minimal uwsm env (`LIBVA_DRIVER_NAME=nvidia`, `__GLX_VENDOR_LIBRARY_NAME=nvidia`, `NVD_BACKEND=direct`, `QT_QPA_PLATFORM="wayland;xcb"`; no `GBM_BACKEND=nvidia-drm`); optional `AQ_DRM_DEVICES=/dev/dri/nvidia-dgpu` documented in `env-hyprland`.
- **Storage / network**: zram-generator (`zstd`, `swap-priority=100`); NVMe ext4 mounts get `noatime` via `findmnt` (resolving LUKS/LVM backing devices via `lsblk -no PKNAME`), atomic `/etc/fstab` replacement, and remount; `99-gwm-rtl8125-no-eee.service` waits for `systemd-udev-settle.service` and retries `ethtool --set-eee <iface> eee off` for `r8169` interfaces, paired with `99-gwm-rtl8125-no-eee.rules`; `fstrim.timer` enabled.
- **CPU affinity & limits**: `session.slice` drop-in `AllowedCPUs=6-11,18-23` (CCD1); `game.slice` `AllowedCPUs=0-5,12-17` (CCD0); `gwm-game` auto-escapes `session.slice` into `game.slice` (`app.slice` for `--all-cores`); audio services pinned via `Slice=session.slice`; `/etc/systemd/user.conf.d/60-gwm-nofile.conf` sets `DefaultLimitNOFILE=524288` (with `user@.service.d/10-cpuset.conf` delegating `cpuset`); `irqbalance.service` is disabled and masked; `gwm-xhci-irq-pin.service` runs `gwm-perfd --pin-xhci-irqs` to spread PCI `0c03` xHCI MSI-X IRQs across CCD1 CPUs (18–21 on the 7900X).

---

## Blood 0.0.19 Toolchain

All four tools are single native binaries built from `blood/` with Blood 0.0.19 (`--release --opt 3 --lto thin`) and installed to `/usr/local/bin/`. `gwm_core` contains pure domain/parsing modules (`hypr_ipc`, `snap`, `memory`, `game_match`, `protocol`, plus `gwm_core_tests`); `gwm_native` isolates the tiny C FFI shim (`src/lib.blood`, `c/gwn_sched.c` affinity/env/exec, `gwn_nvml.c` `dlopen` NVML).

| Binary | Purpose & Common Commands |
| :--- | :--- |
| `gwmd` | User-session companion daemon uniting Hyprland `.socket2` events (live socket discovery + reconnect), game PID/audio/perf orchestration with startup stale-state reset and reassertion, wired floating-window memory (`$XDG_STATE_HOME/gwm/window_memory.json` restore/cascade/persist, reload on SIGHUP), DP-1 resolution by monitor name, quantum 128 while gaming, nonblocking client reads, and Quickshell state push. Socket: `$XDG_RUNTIME_DIR/gwm/gwmd.sock`. |
| `gwmctl` | Fast CLI: `status`; `snap <preset> [address]` (mode-aware Lua/Legacy; floats and clears fullscreen/maximized before sizing, verifies `ok`); `monitor-move <monitor> [--follow] [address]`; `audio profile <music\|cinema\|game>` / `audio status`; `perf set <desktop\|game\|toggle>` (routes through `gwmd` when online, else `gwm-perfd`) / `perf status`; `dpms off\|on` (Hyprland IPC primary: `hl.dsp.dpms` / legacy `dpms`, `wlopm` fallback); `osd [volume\|mute\|media] [--value <n>] [--muted] [label]`; `screenshot region\|output`; `doctor [--strict]`. |
| `gwm-perfd` | Root hardware tuning daemon (`gwm-perfd serve` on `/run/gwm-perf/control.sock`, 0660, peer UID authorization via `GWM_ALLOWED_USER` + root with rejected `uid`/`gid`/`pid` logged, nonblocking 2 s-deadline client handles, 15 s drift reconcile): Ryzen governor/EPP/min-freq per CCD (strict order `scaling_governor` → `energy_performance_preference` → `scaling_min_freq`, dynamic CCD topology discovery with 7900X fallback) plus NVIDIA power limit and opt-in clock offsets via modern `nvmlDeviceSetClockOffsets` (applies GPU tuning only when `enable_gpu_tuning = true`, restores captured baseline on desktop/`--revert`); read-before-write sysfs diffing and cached NVML/applied state; `--set desktop\|game` routes through the daemon socket; `--status`; `--revert`; `--pin-xhci-irqs` discovers PCI class `0c03` controllers, validates online CCD1 target CPUs, and exits non-zero if zero IRQs are pinned or any write fails. Config: `/etc/gwm-perf.conf` (partial JSON defaults). |
| `gwm-game` | Zero-fork launcher (`gwm-game %command%` in Steam): if its current CPU mask lacks the desired CPUs (e.g. inherited `session.slice` cpuset), re-execs itself via `systemd-run --user --scope --slice=game.slice --collect` (or `--slice=app.slice` with `--all-cores`), then pins to CCD0 (`0-5,12-17`) and verifies affinity (hard failure if CCD0 pinning fails); sets default `WINE_CPU_TOPOLOGY=12:...` only when unset and after pinning succeeds; sets `DXVK_SHADER_CACHE=1`, `DXVK_SHADER_CACHE_PATH` (when unset: `$XDG_CACHE_HOME/dxvk` or `$HOME/.cache/dxvk`), `DXVK_HDR=1` (when unset), and `GWM_GAME_MODE=1`; registers `$XDG_RUNTIME_DIR/gwm-games/<pid>.pid` (`pid`, `starttime`, `prog`) and unlinks it if `execvp` fails; notifies `gwmd` (`game_begin`), then `execvp`s the game. |

Typical checks:

```bash
gwmctl doctor --strict
gwmctl status
gwmctl perf status
gwmctl audio profile cinema
gwmctl snap dev_split_left
gwmctl monitor-move DP-1 --follow
gwmctl osd volume
gwmctl dpms off
gwm-game --all-cores ~/path/to/game   # or Steam launch option: gwm-game %command%
```

For Linux builds in `blood/`: `blood check && blood test && blood test --engine native --release && blood lint`.

---

## Repository Layout

```text
gwm/
├── install.sh                    # Single idempotent entrypoint (--apply/--sync/--status/--rollback/--dry-run)
├── installer/
│   ├── lib.sh                    # Logging, run_cmd/run_as_user, template rendering, path guard, ledger/backups, release staging
│   ├── packages-arch.sh          # Arch/CachyOS pacman packages + AUR ladspa-bs2b (optional hex-bin/1password)
│   ├── packages-ubuntu.sh        # Ubuntu 26.04 APT + Quickshell 0.3.2 build (CRASH_HANDLER=OFF) + verified DeepFilterNet v0.5.6 .so
│   ├── blood.sh                  # Blood 0.0.19 bootstrap (full offline toolchain extraction) + build/install of the four tools
│   ├── assets.sh                 # macOS-White cursor, SOFA verification, BS2B_SO/DEEPFILTER_SO resolution
│   ├── system.sh                 # sysctl/modprobe/udev/NVIDIA/zram/systemd/GRUB+Limine+systemd-boot/i2c/noatime/irqbalance
│   ├── audio.sh                  # PipeWire version detection + audio config/service-drop-in links + reload
│   ├── desktop.sh                # Hyprland profile selection, themes, Quickshell, user units, greetd/PAM/DM
│   └── rollback.sh               # Ledger-driven atomic restore of DM, PAM, units, files, bootloaders and config release
├── blood/
│   ├── workspace.blood
│   ├── crates/{gwm_core,gwm_native}/
│   └── tools/{gwmd,gwmctl,gwm-perfd,gwm-game}/
├── config/
│   ├── hypr/{lua/hyprland.lua,legacy/hyprland.conf,hyprlock.conf,hypridle.conf}
│   ├── uwsm/{env,env-hyprland,chromium-flags.conf}
│   ├── greetd/config.toml
│   ├── quickshell/               # Mission Control shell (services/HyprIpc.qml + StateStore.qml, bar/, drawers/, overlays/, components/, theme/)
│   ├── audio/{pipewire,pipewire-client,pipewire-pulse,wireplumber,systemd,peq}/
│   ├── system/{sysctl.d,modules-load.d,modprobe.d,udev,nvidia,network,systemd,kernel}/
│   ├── fontconfig/99-gwm-oled.conf
│   ├── ghostty/, gtk/, qt6ct/, kde/, share/
│   └── xdg-desktop-portal/hyprland-portals.conf
└── docs/architecture.md          # Detailed architecture & installer/rollback design
```

## Documentation

- [docs/architecture.md](docs/architecture.md) — full architecture: Hyprland profiles, Blood package/FFI design, Quickshell IPC, audio graph, tuning, installer pipeline, release/ledger model, rollback guarantees.
