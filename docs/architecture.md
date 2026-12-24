# GWM Architecture

> **Scope:** one hardware-tuned Hyprland workstation with a single idempotent installer.
> **Stack:** Hyprland (Lua ≥ 0.57.0 / Hyprlang 0.53.x) + uwsm + greetd/tuigreet + Quickshell 0.3.2 + Blood 0.0.19 + PipeWire/WirePlumber DSP.

This document is the implementation reference for the repository. It replaces the retired custom Wayland compositor and Python daemon architecture: there is no custom compositor, no C++ Hyprland plugins, and no Python runtime daemon left in the tree.

---

## 1. Target Workstation & Hardware Decisions

| Area | Hardware | Architectural consequence |
| :--- | :--- | :--- |
| CPU | AMD Ryzen 9 7900X (dual CCD Zen 4) | CCD0 `0-5,12-17` isolated for games via `game.slice` / `gwm-game`; CCD1 `6-11,18-23` isolated for desktop `session.slice` and pinned PipeWire/WirePlumber; `amd_pstate=active` (no `amd_prefcore=disable`) plus NVMe/PCIe/USB/irqaffinity cmdline flags (§9.1); `irqbalance` masked; xHCI IRQs spread across CCD1 (18–21 on the 7900X) |
| Board | MSI MAG B650 Tomahawk WiFi | In-tree `nct6683 force=1` for NCT6687D telemetry (no out-of-tree DKMS); `r8169` for RTL8125BG 2.5GbE with EEE disabled by a udev rule + settle/retry oneshot unit |
| GPU | NVIDIA RTX 4070 Ti SUPER (Ada) | Wayland `nvidia-open` (or `nvidia-open-dkms` on custom kernels) + DRM modeset; minimal uwsm env; Hyprland VRAM profile `GLVidHeapReuseRatio=0`; stable `/dev/dri/nvidia-dgpu` udev symlink; `NVreg_UseKernelSuspendNotifiers=1` + `/var/tmp` temp path |
| Primary display | LG 27GS95QE-B 2560×1440@240 10-bit WOLED (`DP-1`) | `scale=1`, `cm=srgb`, EDID HDR luminance peak 604 / MaxFALL 277; zero-chrome solo canvas; true-black background; `vrr=3` per-monitor; native `$TIME` `hyprlock` on `HDMI-A-1`, pure black canvas on `DP-1` |
| Secondary display | AOC 27B3HA2 1920×1080@100 IPS (`HDMI-A-1`) | `scale=1`, top-aligned `2560x0`, `bitdepth=8`, `vrr=0`; hosts all persistent Quickshell chrome (bar, drawers, toasts, lock UI) |
| Audio | Beyerdynamic MMX 330 PRO on Realtek ALC4080 USB (`0db0:422d`) | Fixed-rate 48 kHz `Mic1` mono mic chain (`Line1` disabled), three virtual playback sinks, always-on studio-mic source; SPA `audio.format = "S24LE"` (packed 3-byte 24-bit, ALSA `S24_3LE`); WirePlumber disables unused NVIDIA HDMI audio and ALC4080 endpoints; `session.suspend-timeout-seconds=0`; audio services in `Slice=session.slice` |
| Storage / memory | 64 GiB DDR5, NVMe ext4 | zram (`zstd`, `min(ram/4, 16384)`) with `zswap.enabled=0`, `vm.swappiness=180`; dynamic NVMe `noatime` added by the installer via `findmnt` |
| Input | 8K polling keyboard/mouse | flat 1:1 pointer acceleration, Caps→Escape; `gwm-perfd --pin-xhci-irqs` dynamically pins PCI `0c03` xHCI IRQ affinity |

### Key design constraints

- **No C++ plugins, no custom shaders/blur/shadows** — aesthetic is Obsidian flat dark (`#000000` canvas, `#0D0D10` surfaces, `#1E1E2E` 1 px borders, 10 px rounding, ≤ ~80 ms `crisp` bezier).
- **No tearing / `allow_tearing`** — direct scanout is game content only (`direct_scanout=2`), avoiding HW-cursor/direct-scanout conflicts on Hyprland 0.57.x.
- **VRR only where safe** — global `misc.vrr=0`, `DP-1` `vrr=3`, `HDMI-A-1` `vrr=0`; rules enable `content=game` on Steam/Lutris/`.exe`/Gamescope (Gamescope does **not** set `no_vrr=true`; Hyprland owns DRM for nested Gamescope) and force `content=none, no_vrr=true` on browsers/media players.
- **OLED care** — persistent UI is off the WOLED; `DP-1` solo/maximized windows remove gaps/borders/rounding; lock is `loginctl lock-session` → `hyprlock --no-fade-in` with no UI on `DP-1`; DPMS-off uses `gwmctl dpms off` (Hyprland IPC `hl.dsp.dpms`/`dpms`, `wlopm` fallback) at 310 s.
- **Single-user, explicit-install ownership** — no per-user hardcoded names; every installed file is tracked in a ledger with backups.

---

## 2. Session & Process Topology

```text
systemd (system)
  ├─ greetd.service ── /etc/greetd/config.toml + /etc/pam.d/greetd
  │     └─ tuigreet (greeter user: greeter [Arch] / _greetd [Ubuntu])
  │           └─ uwsm start -e -D Hyprland hyprland.desktop
  │                 └─ Hyprland (0.57.0+ Lua | 0.53.x Hyprlang)
  │                      ├─ systemd --user session
  │                      │    ├─ graphical-session.target
  │                      │    │    ├─ gwm-quickshell.service   → @QUICKSHELL_BIN@ -c gwm (via ~/.config/quickshell/gwm)
  │                      │    │    ├─ gwmd.service              → /usr/local/bin/gwmd
  │                      │    │    ├─ gwm-hypridle.service      → /usr/bin/hypridle
  │                      │    │    ├─ gwm-cliphist-{text,image}.service
  │                      │    │    ├─ gwm-hex.service           (optional, ConditionPathExists=@HEX_BIN@)
  │                      │    │    └─ hyprpolkitagent.service   (package unit, sole Polkit agent)
  │                      │    ├─ pipewire{,-pulse}.service.d/pipewire-ccd1.conf + wireplumber.service.d/
  │                      │    ├─ session.slice.d/50-ccd1.conf
  │                      │    ├─ game.slice (CCD0; gwm-game auto-escapes into it)
  │                      │    └─ /etc/systemd/user.conf.d/60-gwm-nofile.conf (DefaultLimitNOFILE=524288)
  │                      └─ Hyprland IPC sockets ($XDG_RUNTIME_DIR/hypr/$SIG/)
  ├─ gwm-perfd.service ── /usr/local/bin/gwm-perfd serve  (root, /run/gwm-perf/control.sock, peer-auth)
  ├─ gwm-xhci-irq-pin.service ── /usr/local/bin/gwm-perfd --pin-xhci-irqs (oneshot)
  ├─ 99-gwm-rtl8125-no-eee.service (oneshot ethtool EEE-off on r8169; waits for udev settle + retries)
  └─ fstrim.timer (enabled); irqbalance.service disabled + masked
```

- `uwsm` exports the session environment (`~/.config/uwsm/env`, `env-hyprland`) and activates graphical-session units; logout must be `uwsm stop` (Power Menu Logout), not `hyprctl dispatch exit`.
- User bus/session services are reloaded by the installer only when `/run/user/<uid>/bus` exists; offline installs still create enablement wants symlinks.
- System services have no `After=multi-user.target` cycle; `gwm-perfd` starts after `local-fs.target nvidia-persistenced.service`, receives `GWM_ALLOWED_USER=@USER@`, and its `ExecStopPost` reverts tuning. `gwmd.service` orders `After=graphical-session.target pipewire.service wireplumber.service` and `Wants=` both audio services; the user units run in `session.slice`.
- Kernel cmdline, bootloader config, `modprobe.d` initramfs, `fstrim.timer`, `irqbalance` masking and the system-wide `user.conf.d` drop-in are owned by `system_apply` (`--apply` only; `--sync` leaves system tuning untouched).

---

## 3. Configuration & Release Model

### 3.1 Template tokens

All files under `config/` are text templates rendered by `installer/lib.sh`:

| Token | Value |
| :--- | :--- |
| `@DATA_ROOT@` | `/usr/local/share/gwm/current` (or `GWM_CURRENT_LINK` override) |
| `@HOME@` | target user's home from `getent passwd` |
| `@USER@` / `@GROUP@` | target user and primary group |
| `@GREETER_USER@` | `greeter` (Arch/CachyOS) or `_greetd` (Ubuntu) |
| `@BS2B_SO@` | verified BS2B LADSPA plugin path |
| `@DEEPFILTER_SO@` | verified DeepFilterNet LADSPA plugin path |
| `@SOFA_NORMALIZE@` | standalone line in `20-mmx330-sinks.conf`: emits `normalize = true` on PipeWire ≥ 1.6.8, removes the line on older versions |
| `@QUICKSHELL_BIN@` | resolved Quickshell binary path: `/usr/bin/quickshell` if executable, else `/usr/local/bin/quickshell` (Ubuntu source build) |
| `@HEX_BIN@` | resolved dictation binary path: first executable of `/usr/bin/hex`, `/usr/local/bin/hex`, `${TARGET_HOME}/.local/bin/hex`, default `/usr/bin/hex` |

Rendering is done in `awk` with literal replacement (no regex/sed replacement hazards). `assert_no_hardcoded_paths` rejects rendered output containing forbidden personal/removable-path literals or any unrendered GWM token (`DATA_ROOT`, `HOME`, `USER`, `GROUP`, `GREETER_USER`, `BS2B_SO`, `DEEPFILTER_SO`, `SOFA_NORMALIZE`, `QUICKSHELL_BIN`, `HEX_BIN`). PipeWire runtime placeholders such as `@DEFAULT_AUDIO_SINK@` are not in the replacement set and are left intact.

### 3.2 Immutable config releases

```text
/usr/local/share/gwm/
├── releases/
│   ├── 20261224T081757Z-e05075a/   # rendered config/ tree (immutable snapshot)
│   └── 20261224T081833Z-e05075a/
└── current -> releases/20261224T081833Z-e05075a
```

- `--apply` and `--sync` both create a fresh `<UTC timestamp>-<git sha>` release directory.
- Staging copies files and preserves symlinks verbatim (including all 36 symlinks under `config/share/icons/Obsidian`), rendering only regular files.
- Every user-facing config symlink targets `/usr/local/share/gwm/current/<subpath>` (e.g. `~/.config/hypr/hyprland.conf`, `~/.config/pipewire/pipewire.conf.d/20-mmx330-sinks.conf`, `~/.config/quickshell/gwm`, `~/.config/systemd/user/*.service`, `/etc/fonts/conf.d/99-gwm-oled.conf`).
- Flipping `current` is atomic (`ln -s` to a temp link + `mv -Tf`), so `--sync` updates all symlinked files at once. System files under `/etc/` are copied as real files and backed up in the ledger, with one deliberate exception: `/etc/fonts/conf.d/99-gwm-oled.conf` is a symlink to `@DATA_ROOT@/fontconfig/99-gwm-oled.conf` (via `deploy_file_link`), so the fontconfig override follows release flips.
- `@DATA_ROOT@` paths inside files resolve through `current`, keeping GTK CSS imports, Qt6ct colors, Quickshell config dir, and desktop entries release-aware.
- The release directory mirrors `config/`: e.g. `current/quickshell/shell.qml`, `current/ghostty/config`, `current/audio/...`, `current/system/...`.

### 3.3 Install ledger & backups

`/var/lib/gwm/install-ledger.json` records the first-seen pre-install state so rollback is exact and idempotent across repeated `--apply`/`--sync` runs:

```json
{
  "schema": "1",
  "created_at": "…", "updated_at": "…",
  "repo_root": "/path/to/gwm",
  "distro_family": "arch|ubuntu", "distro_id": "…", "distro_version": "…",
  "target_user": "…", "target_group": "…", "target_home": "/home/…",
  "release": "<latest release id>",
  "previous_current": "<pre-existing symlink target or empty>",
  "current_preexisted": "0|1",
  "releases_root_preexisted": "0|1",
  "previous_dm": "<prior display-manager unit or empty>",
  "previous_dm_link": "<prior display-manager.service target or empty>",
  "display_manager_preexisted": "0|1",
  "greetd_enabled_before": "0|1",
  "files": [
    {"path": "/etc/…", "existed": "1", "backup": "/var/lib/gwm/backups/files/<hash>_<name>", "mode": "644"}
  ],
  "created_paths": [],
  "enabled_system_units": [{"system_unit": "gwm-perfd.service"}],
  "enabled_user_units": [{"user_unit": "gwm-quickshell.service"}],
  "added_groups": [{"added_group": "<user>:i2c"}],
  "releases": [{"release": "…", "release_path": "/usr/local/share/gwm/releases/…"}]
}
```

- `backup_file` copies the original file/symlink/directory once (`cp -a`) into `/var/lib/gwm/backups/files/` and records `existed=1`; absent destinations are recorded `existed=0` so rollback removes them.
- `previous_dm*` scalars are captured with `ledger_set_once` **before** `systemctl disable` can remove the symlink. No display-manager name is assumed. `current_preexisted`, `releases_root_preexisted`, and `display_manager_preexisted` are flushed immediately when recorded; a pre-existing non-symlink `current` path is also backed up.
- Every mutation flushes the ledger atomically after recording, so a partial install remains rollback-able.
- `--dry-run` performs all rendering/validation into a temporary release directory and never writes the ledger or system paths.

### 3.4 Rollback guarantees

`installer/rollback.sh` loads the ledger and:

1. Disables every recorded system unit plus `greetd.service`, `gwm-perfd.service`, `gwm-xhci-irq-pin.service`, `99-gwm-rtl8125-no-eee.service`; disables recorded and fallback user units, removes offline `*.wants/<unit>` symlinks, and stops active user units when the user bus exists.
2. Removes the `# BEGIN GWM GNOME-KEYRING` … `# END GWM GNOME-KEYRING` block from `/etc/pam.d/greetd`.
3. Restores `/etc/systemd/system/display-manager.service` to the recorded prior symlink and re-enables the recorded prior unit (or removes the link only when `display_manager_preexisted` was explicitly recorded as `"0"`; missing scalars default to `"unknown"` and leave the path untouched).
4. Restores every backed-up file/directory/symlink atomically (copy to sibling temp path + `mv -Tf`, directory swap with rollback on failure) and deletes paths recorded as not pre-existing (including the backed-up `irqbalance.service` mask link); restores `current` to `previous_current` (or removes it and the release tree only when `*_preexisted == "0"`); removes the user from `i2c` only if the installer added them.
5. Regenerates bootloader configuration when restored/deleted paths touched GRUB, Limine, systemd-boot, or `/etc/kernel/cmdline` (`update-grub`/`grub-mkconfig`, `limine-update`/`limine-mkinitcpio`, `sdboot-manage gen`/`kernel-install add`), then reloads systemd/udev/sysctl and prints the resulting display-manager/greetd state.
6. Moves the completed ledger to `/var/lib/gwm/install-ledger.rolled-back-<UTC timestamp>.json`; backups under `/var/lib/gwm/backups/` remain for auditability and a later re-apply starts from a fresh ledger.

---

## 4. Installer Implementation

`install.sh` is the only entrypoint. It resolves `REPO_ROOT` with `readlink -f`, sources `installer/*.sh` as libraries, parses flags, detects the distro and target user, and dispatches `apply`, `sync`, `status`, or `rollback`.

### 4.1 Detection

- **Distro**: reads `/etc/os-release` (`ID`, `ID_LIKE`, `VERSION_ID`, `PRETTY_NAME`). Arch/CachyOS (`ID` is `arch` or `cachyos`, or `ID_LIKE` contains `arch`) → `DISTRO_FAMILY=arch`, `GREETER_USER=greeter`; Ubuntu/Debian (`ID` is `ubuntu` or `ID_LIKE` contains `ubuntu` or `debian`) → `DISTRO_FAMILY=ubuntu`, `GREETER_USER=_greetd` with a warning if `VERSION_ID` is not `26.04*`; any other distro aborts.
- **Target user**: `SUDO_USER` else `id -un`; if that resolves to root (direct root invocation), picks the first regular login user (uid 1000–59999, login shell) from `getent passwd`. Home/uid/gid/shell/group always come from NSS (`getent passwd`, `getent group`); no literal paths.
- **Root**: required for real `--apply`/`--sync`/`--rollback`; `--status` and all `--dry-run` paths work unprivileged (`run_as_user` runs directly with the deterministic env when `EUID != 0 && TARGET_UID == EUID`, avoiding a failing `runuser`).

### 4.2 Module responsibilities

| Module | Responsibility |
| :--- | :--- |
| `installer/lib.sh` | Logging, `run_cmd`/`run_as_user` (dry-run aware; direct env path for unprivileged same-user runs), version compare, `detect_runtime_bins` (`QUICKSHELL_BIN`/`HEX_BIN`), `render_template`, `assert_no_hardcoded_paths`, ledger load/flush/record helpers, `backup_file`, deploy-copy/link/query helpers, symlink-preserving release stage/commit/cleanup, `fetch_file` |
| `installer/packages-arch.sh` | Official package list via `pacman -Syu --needed --noconfirm` (chooses `nvidia-open-dkms` on custom kernels, else `nvidia-open`), AUR `ladspa-bs2b` via `paru`/`yay`/`pikaur`/`trizen` or `makepkg` fallback as target user, optional `hex-bin` (AUR) and `1password` attempts |
| `installer/packages-ubuntu.sh` | APT package list (`libpam-gnome-keyring`, `playerctl`, `libnotify-bin`, `kde-style-breeze`, `nvidia-vaapi-driver`, etc.) with best-effort per-package fallback and `\|\| warn` guard; Quickshell **0.3.2** source build (CMake/Ninja, Qt 6, `libcli11-dev`, `libjemalloc-dev`, `-DCRASH_HANDLER=OFF`, installs `/usr/local/bin/quickshell` + `qs` symlink), DeepFilterNet **v0.5.6** LADSPA plugin with pinned SHA256 `2ca3205c…e2236` → `/usr/local/lib/ladspa/libdeep_filter_ladspa.so` (deletes and re-fetches corrupt cached copy once) |
| `installer/blood.sh` | Blood **0.0.19** bootstrap: existing binary → `BLOOD_ARCHIVE` (required SHA256/sidecar; complete tree extracted into `~/.blood/toolchains/v0.0.19` preserving `std-store/`, `blood-dev`, `share/`, with `~/.blood/default` and `~/.blood/bin/{blood,blood-dev}` symlinks) → official installer; runs as target user; builds four tools with `--release --opt 3 --lto thin` into `~/.cache/gwm/blood`; installs `/usr/local/bin/*` 0755 |
| `installer/assets.sh` | `macOS-White` cursor v2.0.1 download/cache/repo fallback with pinned SHA256 `3d2f731a…783856` (refetch corrupt cached archive once), extraction to `/usr/share/icons/macOS-White`, `all-resize → all-scroll`; SOFA size check; resolves `BS2B_SO`/`DEEPFILTER_SO` per distro and exports them; optional `hex` detection |
| `installer/system.sh` | Copies `config/system/{sysctl.d,modules-load.d,modprobe.d,udev,nvidia}` to `/etc`, `zram-generator.conf` to `/etc/systemd/zram-generator.conf`, `systemd/user.conf.d/60-gwm-nofile.conf` to `/etc/systemd/user.conf.d/`, system units/drop-ins to `/etc/systemd/system/`, `network/*.service`; links user units into `~/.config/systemd/user/`; GRUB drop-in + sourcing shim, Limine `/etc/default/limine` block, systemd-boot `/etc/kernel/cmdline`; rebuilds initramfs when `modprobe.d` changed; disables/masks `irqbalance.service`; enables `fstrim.timer`; i2c group; NVMe ext4 `noatime` via `findmnt` + `lsblk -no PKNAME` with atomic `/etc/fstab` replace; enables/restarts services; sysctl/udev/systemd reload |
| `installer/audio.sh` | Parses `pipewire --version` (fallback 1.6.12 Arch / 1.6.2 Ubuntu), sets `SOFA_NORMALIZE`, validates staged sink config, links audio config groups into `~/.config/pipewire/{pipewire,client,pipewire-pulse}.conf.d`, `~/.config/wireplumber/wireplumber.conf.d`, and `pipewire-ccd1.conf` into `~/.config/systemd/user/{pipewire,pipewire-pulse,wireplumber}.service.d/`, restarts all three user services when bus is live |
| `installer/desktop.sh` | Hyprland version → `lua` (≥0.57.0) or `legacy`; links Hyprland/lock/idle, uwsm env + chromium/chrome/brave/electron flags, portals, Ghostty, GTK3/4, Qt6ct, KDE, Obsidian themes/icons/apps/colors/KIO, Quickshell `gwm`, fontconfig symlink; enables user units (online `systemctl --user` or offline wants symlinks; `gwm-hex` gated on `HEX_BIN`); reloads session units incl. hypridle/cliphist; deploy greetd config, create greeter user if needed, PAM seed/validation/dedupe/atomic install, display-manager switch |
| `installer/rollback.sh` | Ledger-driven atomic restore, bootloader regeneration, ledger archival (see §3.4) |

### 4.3 Apply vs Sync

```text
--apply: preflight → packages → blood → assets → detect versions (audio/Hyprland/runtime bins)
         → stage/render release → validate audio → flip current
         → system_apply → audio_apply → desktop_apply (user + greetd/PAM/DM)
--sync : preflight → blood (unless --skip-blood) → assets resolve/cursor check → detect versions
         → stage/render release → validate audio → flip current
         → system_deploy_user_units → audio_apply
         → desktop_apply_user (user configs/units/reload only; no greetd/PAM/system/tuning)
```

Both flows are idempotent: package installs use `--needed`/per-package checks, existing Blood 0.0.19 is reused, symlinks are replaced in place, ledger backups are recorded once, PAM blocks are stripped/re-added (seeded from an existing PAM file with a verified auth base), and release directories are unique.

### 4.4 Status & verification

`./install.sh --status` reports OS/user paths, current release, ledger summary, package completeness, Blood version, four binaries, PipeWire/Hyprland/Quickshell versions, resolved assets, system unit enablement, and (when installed) runs `gwmctl doctor --strict` (works unprivileged as the target user). `gwmctl doctor` checks Hyprland/gwmd/perfd sockets (gwmd/perfd round-trips use a ~2 s poll timeout and require nonempty valid JSON), `/dev/ntsync`, `amd_pstate == "active"`, and binaries (`Hyprland`, `quickshell`, `uwsm`, `wlopm`, `hyprlock`, `hypridle`, `wpctl`, `pw-cli`, `grim`, `slurp`, `wl-copy`, `cliphist`, `ghostty`, `hyprctl`, `playerctl`, `notify-send`, `pw-metadata`); `--strict` fails on any missing binary, socket failure, missing NTSync, or non-active `amd_pstate`.

---

## 5. Hyprland Configuration Profiles

Two equivalent profiles share the same semantics; the installer selects one by `Hyprland --version`:

| Profile | Path | Target | Syntax notes |
| :--- | :--- | :--- | :--- |
| **Lua** | `config/hypr/lua/hyprland.lua` → `~/.config/hypr/hyprland.lua` | Hyprland ≥ 0.57.0 (CachyOS/Arch) | `hl.monitor`, `hl.config`, `hl.curve`, `hl.animation`, `hl.workspace_rule`, `hl.window_rule`, `hl.layer_rule`, `hl.bind`, `hl.dsp.*`; Hyprland 0.57+ no longer loads `hyprland.conf` |
| **Legacy** | `config/hypr/legacy/hyprland.conf` → `~/.config/hypr/hyprland.conf` | Hyprland 0.53.x (Ubuntu 26.04) | Hyprlang `monitorv2` (`sdr_eotf=0`), `windowrule { match:… }`, `layerrule no_anim`, `bind`, `misc:vfr=true` |

Switching profiles removes a stale GWM-managed symlink for the other file; unmanaged user files are not deleted. Both profiles are free of keys unknown to their target Hyprland version (legacy drops `sdr_eotf = default`, `decoration:glow/motion_blur/wobble`, `render:use_fp16`, `misc:session_lock_blur`).

### 5.1 Shared behavior

- `monitorv2`/`hl.monitor` uses `sdr_min_luminance=0.005`, `sdr_max_luminance=203`, `min_luminance=0`, `max_luminance=604`, `max_avg_luminance=277` for the LG WOLED EDID. `HDMI-A-1` is `1920x1080@100`, `bitdepth=8`, `position=2560x0`; `2560x180` remains an optional commented bezel-center choice.
- `layout=master`, `mfact=0.65`, `new_status=slave`, `gaps_in=1`, `gaps_out=0`, `border_size=1`, `rounding=10`, `rounding_power=2.0`, no blur/shadow (Lua also disables glow/motion blur/wobble).
- `render`: `cm_enabled=true`, `cm_auto_hdr=1`, `direct_scanout=2`, `new_render_scheduling=false` (Lua adds `use_fp16=2`; legacy omits it); `general.allow_tearing=false`.
- `input`: flat acceleration, `kb_options=caps:escape`, `repeat_delay=200`, `repeat_rate=25`; cursor `no_hardware_cursors=2`, `use_cpu_buffer=2`, `no_break_fs_vrr=2`.
- Workspaces `1-4` bound to `DP-1`, `6` bound to `HDMI-A-1`; workspace/rule selectors `w[tv1] m[DP-1]` and `f[1] m[DP-1]` zero out gaps/borders/rounding for solo/maximized canvas.
- Window rules: Steam (`steam_app_*`), Lutris, `.exe`, and Gamescope get `content=game` (Gamescope adds `fullscreen=true`, no `no_vrr`); browsers/media players get `content=none` + `no_vrr`; portal/Polkit dialogs float.
- Layer rule disables animations for Quickshell `gwm`/`mission-control` namespaces (`layerrule = no_anim on, match:namespace …` in legacy).
- `hypridle.conf`: lock at 300 s via `loginctl lock-session` (`lock_cmd = pidof hyprlock || hyprlock --no-fade-in`), DPMS-off at 310 s via `gwmctl dpms off`, resume via `gwmctl dpms on`, `inhibit_sleep=2`, all ignore-inhibit flags false.
- `hyprlock.conf`: immediate render, no animations, pure `#000000` background everywhere; native `$TIME` clock (no per-second fork), date label updated every 60 s, escaped `##` Pango colors, and password field only on `HDMI-A-1`; no invalid `font_weight` key.
- Keybinds: `SUPER+Q` uses `hl.dsp.window.close()` in Lua and `killactive` in legacy (graceful close, never `SIGKILL`); `SUPER+Space` passes `all` to `togglePalette`; `ALT+Tab`/`ALT+SHIFT+Tab` use `cycle_next({ next = false })` + `alter_zorder top` in Lua and native `hyprctl --batch 'cyclenext; alterzorder top,active'` in legacy; Lua repeatable/media binds use `{ repeating = true, locked = true }`; legacy layout binds use native `layoutmsg`.

### 5.2 Dispatch compatibility

Quickshell's `HyprIpc.qml` detects `Hyprland.usingLua` and branches between targeted Lua dispatch (`hl.dsp.window.close`, `hl.dsp.focus`, `hl.dsp.window.fullscreen/float/move` with `window = "address:…"`) and legacy dispatchers (`closewindow`, `focuswindow`, `fullscreen`, `togglefloating`, `movewindow mon:…`, batched where needed). It normalizes bare `activewindowv2` hex addresses with `0x`, accepts named/special workspace objects without numeric `id`, ignores empty `hyprctl clients -j` output, and routes `snapWindow` to `gwmctl snap <preset> <address>` so snapping is never racing focus.

Requests sent to Hyprland's `.socket.sock` are adapted by `gwm_core.hypr_ipc` using `detect_dispatch_mode_status` (`j/status` `configProvider` `"lua"` vs `"hyprlang"`, falling back to `j/version` ≥ 0.57): Lua payloads are single-wrapped `dispatch hl.dsp.window.float({ action = "enable"|"disable" })` (never `"set"`), `hl.dsp.window.resize/move`, `hl.dsp.window.move({ monitor = …, follow = … })`, and `hl.dsp.dpms({ action = "on"|"off" })`; legacy payloads keep `resizewindowpixel`/`movewindowpixel`/`movewindow mon:…` forms. Hyprland socket discovery scans `$XDG_RUNTIME_DIR/hypr/*` when `HYPRLAND_INSTANCE_SIGNATURE` is stale/unset, and replies are capped at 4 MiB.

---

## 6. Quickshell Mission Control (0.3.2)

Source: `config/quickshell/`, rendered to release `quickshell/`, linked at `~/.config/quickshell/gwm`, and supervised by `gwm-quickshell.service` whose `ExecStart=@QUICKSHELL_BIN@ -c gwm` (`/usr/bin/quickshell` on Arch, `/usr/local/bin/quickshell` on Ubuntu; never `-p …`).

### 6.1 Structure

- `shell.qml`: `ShellRoot`; filters invalid screen names, resolves `primaryScreen` (`DP-1`, else active output, else first valid) and `secondaryScreen` (`HDMI-A-1` or the non-primary screen). Secondary chrome is guarded so the WOLED stays clean on single-output or hotplug transitions. Drawer/palette/power-menu state is mutually exclusive. Focused output for overlays/OSD resolves to `HDMI-A-1` when `HyprIpc.dp1HasFullscreen`, else `HyprIpc.activeOutput || "DP-1"`. `togglePalette(mode)` defaults empty mode to `"all"`; `PowerMenu` labels are Lock, Display Off, Suspend, Reboot, Power Off, Reload, Logout (danger actions require confirmation) and lock uses `loginctl lock-session`.
- `services/HyprIpc.qml`: singleton adapter over `Quickshell.Hyprland` plus plain snapshot state. It uses `Hyprland.dispatch`/`hyprctl`, refreshes monitors on `focusedmon`, filters stale/null-workspace toplevels (accepting `workspace.id ?? address ?? name`), ignores empty `clients -j`, normalizes `activewindowv2` addresses, and avoids binding `lastIpcObject`. It exposes targeted window focus/close/maximize/fullscreen/move helpers (`hl.dsp.window.close` for graceful close), `snapWindow(preset, address)`, `setDpms`, `requestOsd`, `lockSession`/`logoutSession`, and push-state properties (`audioProfile`, `perfProfile`, `gameModeActive`, `dp1HasFullscreen`, `activeOutput`).
- Services: `AudioService` (filters playback `appStreams` with `isSink`, excludes internal filter-chain legs; clamps volume 0–1.5; ALC4080 `Mic1` source preference), `MediaService` (canControl guards, seek via `seek(target - position)` with fallback), `NetworkService` (persists only saved radio preferences; stable monitor restart reset), `NotificationService` (`expireTimeout=0` never expires; toast timeout keeps history tracked, history eviction calls `expire`), `ClipboardService` (MIME-aware image copy, preview-finished signal advances palette queue, delete guard), `PinnedAppsService`, `BrightnessService` (checks `ddcutil` exit code, resets retry state, `--disable-dynamic-sleep`), `DictationService`, `SystemMetrics` (`max(Tccd1,Tccd2)`), plus shared `StateStore` for atomic writes. `qmldir` registers each singleton.
- `bar/`: `MissionControlBar` (top layer, 36 px reserved zone), `RunningWindowsStrip`, `MediaPill`, `SystemTrayStrip`, `TrayMenuPopup` (popup anchors updated on anchor changes).
- `drawers/`: `CalendarDrawer`, `ControlCenterDrawer`, `MediaDrawer`, `NotificationDrawer`, `NotificationToasts`.
- `overlays/`: `CommandPalette`, `DictationPill`, `OsdPill`, `PowerMenu`. `OsdPill` accepts live `volume`/`mute` values (`-1` means use `AudioService` live values; media with `<0` uses `MediaService.progress`).
- `components/` and `theme/`: `DrawerSurface` (`innerContentItem` avoids property shadowing), `IconButton`, `MenuRow`, `NotificationCard`, `Slider` (configurable `maximumValue`, output slider 1.5), `Theme.qml` (memoized SVG data URLs).

Removed from the legacy shell: `GwmIpc.qml`, `PolkitDialog.qml`, `SnapOverlay.qml`, `WindowSwitcher.qml`, `WindowMenuPopup.qml`, shell-owned Snap/Window overlays, and the 0×0 masked `keepMapped` hack.

### 6.2 IPC surfaces

| Surface | Path | Protocol |
| :--- | :--- | :--- |
| Hyprland command socket | `$XDG_RUNTIME_DIR/hypr/$SIG/.socket.sock` | Hyprland IPC requests (`j/…`, `dispatch …`, `[[BATCH]]`); discovery falls back to scanning `$XDG_RUNTIME_DIR/hypr/*`; reply cap 4 MiB |
| Hyprland event socket | `$XDG_RUNTIME_DIR/hypr/$SIG/.socket2.sock` | Line events `EVENT>>DATA\n` consumed by `gwmd` (with reconnect/backoff) and `HyprIpc` |
| gwmd daemon socket | `$XDG_RUNTIME_DIR/gwm/gwmd.sock` | NDJSON requests/status/audio profile/game notifications/perf sync; 0600, nonblocking client reads with 2 s deadline; replies with status JSON (Quickshell polls `gwmctl status` and sends OSD via `qs` IPC) (64 KiB line cap) |
| gwm-perfd control socket | `/run/gwm-perf/control.sock` | NDJSON `set/status/toggle/ping` (8 KiB line cap); root daemon, 0660, peer UID authorized against root + `GWM_ALLOWED_USER` (rejected peer `uid`/`gid`/`pid` logged), nonblocking client reads with 2 s deadlines |
| User game registry | `$XDG_RUNTIME_DIR/gwm-games/<pid>.pid` | Launcher PID registration (`pid`, `/proc/<pid>/stat` `starttime`, `prog`); validated against `/proc/<pid>` state/starttime, stale/malformed entries pruned, deduplicated against `j/clients` |

`gwmd` aggregates Hyprland events (filtering irrelevant event names and debouncing reconciles), game registry, audio default-sink changes, and **wired** floating-window memory (`$XDG_STATE_HOME/gwm/window_memory.json`: versioned store of floating/maximized/snapped windows, normalized to the monitor usable area; on `openwindow` an entry is denormalized and cascaded (+24 px) around existing windows and applied via mode-aware IPC; geometry/mode changes and `closewindow` upsert and atomically write, debounced/dirty-tracked; SIGHUP reloads). It resolves `DP-1` by monitor name from `j/monitors` (refreshed on `monitoradded`/`monitorremoved`) rather than hardcoded ID `0`, reconciles stale game state on startup and reasserts game profile while a game is active (persisting `prev_sink` in `$XDG_STATE_HOME/gwm/runtime_state.json`), drives PipeWire profile switching (`effect_input.mmx330_music|cinema|game`, `clock.force-quantum` 128 in game ~2.67 ms, restore previous sink safely), perf profile changes (`desktop`/`game`, verifying `gwm-perfd` status before latching), and answers Quickshell status/state queries. It does not claim DPMS workspace snapshots.

---

## 7. Blood 0.0.19 Workspace

```text
blood/
├── workspace.blood            # members: crates/gwm_core, crates/gwm_native, tools/{gwmd,gwmctl,gwm-perfd,gwm-game}
├── crates/
│   ├── gwm_core/              # pure library, zero FFI, unit tests
│   └── gwm_native/            # libc/NVML FFI shim via src/lib.blood + c/*.c + dl
└── tools/                     # four binaries
```

### 7.1 `gwm_core`

Pure Blood modules shared by all tools:

- `hypr_ipc.blood`: Unix-socket client over `std.sys.Unix`/`std.sys.Net`; parses `.socket2` events, builds batches, caps replies at 4 MiB, discovers live sockets under `$XDG_RUNTIME_DIR/hypr/*` when the env signature is stale/unset, and provides mode-aware Lua/legacy command builders (`detect_dispatch_mode_status` from `j/status` `configProvider`, `detect_dispatch_mode` from `j/version` ≥ 0.57; focus/float/unset-fullscreen/resize+move/move-to-monitor/DPMS; float uses `action = "enable"|"disable"`).
- `snap.blood`: `SnapPreset` parsing and exact gap-aware split math (`first + gap + second == extent`), monitor `reserved` area handling, and floating-window snap rectangles with right/bottom origin computed from `u.x + u.w - rw` / `u.y + u.h - bh` so oversized gaps clamp safely on-screen.
- `memory.blood`: versioned `window_memory.json` store for floating/maximized/snapped windows (clamping, percentage normalization/denormalization to monitor usable area, +24 px cascade collision avoidance, JSON encode/decode via `std.json`; entries are stored in insertion/upsert order, not sorted).
- `game_match.blood`: unified case-insensitive game/VRR matcher with strict precedence `deny → allow → built-in exclusions → heuristics (steam_app_*, gamescope, lutris-*, *.exe)`; reverse-DNS tail and `.exe` normalization applied to both app IDs and allow/deny list entries; built-in exclusions cover launchers/browsers/media/editors/desktop chrome and Wine/Proton helpers (`explorer`, `winedevice`, `services`, `cmd`, `conhost`, `rundll32`, `msiexec`, etc.); plus raw NUL-delimited `/proc/<pid>/environ` scanning for `SteamAppId=`, `HEROIC_APP_NAME=`, `LUTRIS_GAME_UUID=`, `GWM_GAME_MODE=1`.
- `protocol.blood`: NDJSON schemas (`GwmdStatus`, `PerfRequest`, `PerfStatus`, `PerfConfig` with field defaults `= 0`/`= false` so partial `/etc/gwm-perf.conf` decodes safely) and line-size limits for `gwmd` (64 KiB) and `gwm-perfd` (8 KiB).

`gwm_core_tests.blood` exercises socket/event parsing, Lua and legacy dispatch builders, snap invariants (including oversized gaps), memory round-trips, matcher precedence and Wine `.exe` helper exclusions, partial `PerfConfig` JSON, and empty-argument preservation. CI gate: `blood check && blood test && blood test --engine native --release && blood lint`.

### 7.2 `gwm_native`

- `package.blood`: links `c` + `dl` with `-O2 -Wall -Wextra -Werror -D_GNU_SOURCE`.
- `src/lib.blood`: typed Blood FFI definitions/constants (`RYZEN_7900X_CCD0_MASK`, `RYZEN_7900X_CCD1_MASK`) and safe helpers for env, chmod, and NUL-delimited `execvp`.
- `c/gwn_sched.c`/`gwn_sched.h`: CPU affinity (`sched_setaffinity`), CPU query, env validation, and `execvp` wrapper preserving every argument including empty strings.
- `c/gwn_nvml.c`/`gwn_nvml.h`: dynamically loads `libnvidia-ml.so.1` with `dlopen`/`dlsym` so there is no build-time NVIDIA header/link dependency; captures the pre-daemon power limit/offset baseline and restores it on revert/desktop, applies/reset offsets and locked clocks explicitly (including zero fields), modern `nvmlDeviceSetClockOffsets`/`GetClockOffsets` with compatibility fallback, power management limits, temperature V API, fan/clock/memory-clock reads, recovers from `NVML_ERROR_UNINITIALIZED`/`GPU_IS_LOST` by clearing readiness, and zeroes pointers on shutdown.

### 7.3 Tool responsibilities

- **`gwmd`** (`gwmd.service`): single-threaded poll reactor over Hyprland event socket (signature discovery + reconnect/backoff, stale-socket recovery), `gwmd.sock`, and signals; nonblocking client handles with short read deadlines. Resolves `DP-1` by name from `j/monitors` (refreshed on monitor hotplug) instead of monitor ID 0. On startup reconciles actual sink/perf state and resets stale game state; while a game is active it reasserts game profile/sink/quantum if `gwm-perfd` or the default sink drifts. Owns game-mode audio/perf orchestration (4 s grace restore, `wpctl` default sink with exit-status checks, `pw-dump`/`pw-cli` node lookup, quantum `128`, `gwm-perfd` notification, perf profile sync from `gwmctl perf set`), wired window-memory restore/persist/reload, PID registry validation (`/proc/<pid>` state/starttime, dedupe with `j/clients`, prune malformed/stale), and Quickshell status/state bridge (OSD is sent by Quickshell from `gwmctl osd`/`qs` IPC).
- **`gwmctl`**: stateless CLI over the sockets and Hyprland IPC: `status`; `snap <preset> [address]` (mode-aware Lua/legacy, optional target address, floats and clears fullscreen/maximized before sizing, checks reply `ok`); `monitor-move <monitor> [--follow] [address]`; `audio profile <music|cinema|game>` / `audio status`; `perf set <desktop|game|toggle>` (routes via `gwmd` when online, else `gwm-perfd`) / `perf status`; `dpms off|on` (Hyprland IPC `hl.dsp.dpms`/legacy `dpms` primary, `wlopm` fallback); `osd [volume|mute|media] [--value <n>] [--muted] [label]` (defaults live values with `-1`, propagates `qs` exit status); `screenshot region|output` (`grim`/`slurp`/`wl-copy`, validates `HOME`, wall-clock timestamp, fails on mkdir/grim errors, distinguishes slurp cancel, saves under `~/Pictures/Screenshots`, uses monitor scale/transform); `doctor [--strict]` (gwmd/perfd round-trips with ~2 s poll timeout and valid-JSON check, Hyprland IPC, `/dev/ntsync`, `amd_pstate`, required binaries).
- **`gwm-perfd`** (`gwm-perfd.service`, root): authorizes peer UID against root + `GWM_ALLOWED_USER` (numeric or resolved from `/etc/passwd`), logs rejected peer `uid`/`gid`/`pid` and rejects before reading, uses nonblocking client fds with 2 s read/write deadlines and `send_from` write loops, validates newline-terminated requests (rejects invalid/oversized JSON with `ok: false` plus a message), and backs off on `Poll.wait` errors instead of busy-looping. Reads `/etc/gwm-perf.conf` (partial JSON defaults), discovers CCD topology from `/sys/devices/system/cpu/cpu*/cache/index3/shared_cpu_list` + `present`/`online` (7900X fallback), applies CPU profiles in strict order (`scaling_governor` → `energy_performance_preference` → `scaling_min_freq`) with read-before-write comparisons and cached static frequencies, applies GPU tuning only when `enable_gpu_tuning` is true (restoring the captured baseline on desktop/`--revert` and clearing stale tuned state, including once at startup when tuning is enabled), tracks applied GPU config state, propagates CPU/GPU errors into `PerfStatus.ok`/`message`, reconciles every 15 s and on SIGHUP, routes `--set` through `/run/gwm-perf/control.sock` when alive (fallback direct), supports `--revert` from `ExecStopPost`, and `--pin-xhci-irqs` discovers PCI `0c03` controllers, derives online CCD1 target CPUs from topology (18–21 fallback on the 7900X), and exits non-zero if zero IRQs are pinned or any write fails.
- **`gwm-game`**: zero-fork launcher for Steam (`gwm-game %command%`); compares `get_cpus()` with the desired mask and, if CPUs are missing (e.g. launched under `session.slice` where `AllowedCPUs=6-11,18-23` blocks CCD0 affinity), re-execs itself via `systemd-run --user --scope --slice=game.slice --collect -- /proc/self/exe …` (or `--slice=app.slice` with `--all-cores`) using a `GWM_GAME_IN_SLICE=1` guard; pins CCD0 (`0-5,12-17`) unless `--all-cores`, verifies `get_cpus() == RYZEN_7900X_CCD0_MASK`, and hard-fails on mismatch; sets default `WINE_CPU_TOPOLOGY=12:0,1,2,3,4,5,12,13,14,15,16,17` only when unset and after successful pinning; sets `DXVK_SHADER_CACHE=1`, `DXVK_SHADER_CACHE_PATH` when unset (`$XDG_CACHE_HOME/dxvk` else `$HOME/.cache/dxvk`), `DXVK_HDR=1` when unset, and `GWM_GAME_MODE=1`; writes `$XDG_RUNTIME_DIR/gwm-games/<pid>.pid` atomically with `pid`, `/proc/self/stat` `starttime` (field 22 after last `)`), and `prog`; unlinks the file if `execvp` fails; notifies `gwmd` `game_begin`; then `execvp`s the game preserving PID.

### 7.4 Installer build flow

`installer/blood.sh` discovers an existing Blood 0.0.19 in `~/.blood/bin/blood` or `PATH`; otherwise verifies/extracts `BLOOD_ARCHIVE` or downloads the official v0.0.19 installer as the target user. Archive mode removes any prior `~/.blood/toolchains/v0.0.19`, extracts the complete archive there (keeping `std-store/`, `blood-dev`, and `share/` sibling to the binary), links `~/.blood/default -> toolchains/v0.0.19` and `~/.blood/bin/{blood,blood-dev}`, and verifies `blood --version` matches 0.0.19. It creates `~/.cache/gwm/blood/{db,}` and runs from `$REPO_ROOT/blood`:

```sh
blood --db ~/.cache/gwm/blood/db build tools/<pkg> \
  --release --opt 3 --lto thin -o ~/.cache/gwm/blood/<binary>
```

The four outputs are installed to `/usr/local/bin` with mode 0755; pre-existing binaries are backed up in the ledger. The repo is not polluted (the cache database lives under the user's cache directory).

---

## 8. Audio DSP Architecture

`config/audio/` is rendered into user config drop-in directories through `current` symlinks:

| Repo source | Destination |
| :--- | :--- |
| `audio/pipewire/*.conf` | `~/.config/pipewire/pipewire.conf.d/` |
| `audio/pipewire-client/*.conf` | `~/.config/pipewire/client.conf.d/` |
| `audio/pipewire-pulse/*.conf` | `~/.config/pipewire/pipewire-pulse.conf.d/` |
| `audio/wireplumber/*.conf` | `~/.config/wireplumber/wireplumber.conf.d/` |
| `audio/systemd/*.conf` | `~/.config/systemd/user/{pipewire,pipewire-pulse,wireplumber}.service.d/` |

### 8.1 Playback

- `mmx330_music`: default; Harman over-ear PEQ → BS2B crossfeed (`@BS2B_SO@`) → ALC4080 rear Speaker DAC.
- `mmx330_cinema`: 7.1 downmix with seven per-channel SOFA spatializers using `/usr/share/libmysofa/MIT_KEMAR_normal_pinna.sofa`; 120 Hz LFE low-pass (`lfe_lpf`) fans out directly to `mixL:In 8` and `mixR:In 8` (the redundant `lfe_copy` node was removed); 8-to-2 mixers with headroom; Harman PEQ. `@SOFA_NORMALIZE@` is emitted only for PipeWire ≥ 1.6.8.
- `mmx330_game`: low-latency stereo Harman PEQ for game mode.
- `10-mmx330-clock.conf`: 48 kHz default, allowed rates 44.1/48/88.2/96 kHz, quantum 512 (min 128, max 2048); `gwmd` sets `clock.force-quantum` to `128` (~2.67 ms @ 48 kHz) while a game is active and restores `0` after.
- `10-mmx330-resample.conf` (client + Pulse): quality 6; Pulse rules keep Spotify at stable 1024-frame fragments.
- `pipewire-ccd1.conf`: `Slice=session.slice`, `LimitRTPRIO=95`, `LimitMEMLOCK=infinity`; deployed into all three service drop-in directories so pipewire, pipewire-pulse, and wireplumber inherit `session.slice`'s `AllowedCPUs=6-11,18-23`.

### 8.2 Capture

`mmx330_studio_mic` (`effect_input.mmx330_studio_mic`, always-on 48 kHz mono virtual source, priority 2500): captures ALC4080 UCM `Mic1` (`alsa_input.usb-Generic_USB_Audio-00.HiFi__Mic1__source`), then 85 Hz HPF → +14 dB preamp → `deep_filter_mono` at `@DEEPFILTER_SO@` (15 dB attenuation limit) → vocal EQ → LSP LV2 expander → compressor → `-1.0 dBFS` limiter. WirePlumber disables the NVIDIA HDMI audio card and unused ALC4080 endpoints (`HiFi__SPDIF__sink`, `HiFi__Headphones__sink`, `HiFi__Line1__source`), keeps the rear Speaker DAC and `Mic1` ADC awake (`session.suspend-timeout-seconds = 0`), locks SPA `audio.format = "S24LE"` (packed 3-byte 24-bit = ALSA `S24_3LE`, not `S24_3LE` as a SPA name) on Speaker and `Mic1` (the latter fixed at 48 kHz), and sets raw ALSA `priority.session=500` so the virtual nodes win default selection. There is no `audio profile mic`; the Studio Mic is always available.

### 8.3 Version gates

- PipeWire ≥ 1.6.8: `normalize = true` in the seven SOFA configs (CachyOS/Arch 1.6.x).
- PipeWire < 1.6.8: the line is removed from the rendered config; `audio_validate_staged` refuses to deploy if a normalize line remains (Ubuntu 26.04 1.6.2).
- Paths: Arch/CachyOS `/usr/lib/ladspa/bs2b.so`, `/usr/lib/ladspa/libdeep_filter_ladspa.so`; Ubuntu `/usr/lib/x86_64-linux-gnu/ladspa/bs2b.so`, `/usr/local/lib/ladspa/libdeep_filter_ladspa.so`. `installer/assets.sh` verifies these before release rendering.

---

## 9. System Tuning Details

### 9.1 Kernel / CPU / power

- Cmdline flags file `config/system/kernel/cmdline-flags.txt` (fallback `KERNEL_CMDLINE_FALLBACK` in `system.sh`) contains exactly: `amd_pstate=active preempt=full transparent_hugepage=madvise zswap.enabled=0 nvme_core.default_ps_max_latency_us=0 pcie_aspm.policy=performance usbcore.autosuspend=-1 irqaffinity=6-11,18-23`. It has no `amd_prefcore=disable` (preserves CPPC golden-core boost on the non-X3D 7900X).
- The installer configures all three bootloaders when detected: GRUB via `/etc/default/grub.d/99-gwm-kernel.cfg` + an idempotent `/etc/default/grub.d` source loop in `/etc/default/grub`, then `update-grub` or `grub-mkconfig -o /boot/grub/grub.cfg`; Limine via a marker-managed `KERNEL_CMDLINE` block in `/etc/default/limine` (backed up, atomic `mv -Tf`) then `limine-update`/`limine-mkinitcpio`, or a printed flag list if only `/boot/limine.conf` exists; systemd-boot via merging/writing `/etc/kernel/cmdline`. If no bootloader is detected it prints the exact flags.
- If any `modprobe.d` file changed, `system_apply` rebuilds initramfs (`limine-mkinitcpio`/`mkinitcpio -P`/`update-initramfs -u -k all`) so the NVIDIA suspend options are present in the initramfs image.
- `99-gwm-workstation.conf` (sysctl): `dirty_background_bytes=64 MiB`, `dirty_bytes=256 MiB`, `swappiness=180`, `page-cluster=0`, `watermark_boost_factor=0`, `max_map_count=1048576`, `default_qdisc=fq`, `tcp_congestion_control=bbr`, BBR/MTU/fastopen tweaks, inotify watches/instances.
- Modules-load: `ntsync`, `nct6683`, `i2c-dev`, `tcp_bbr`, `sch_fq`.
- Modprobe: `options nct6683 force=1`; NVIDIA `NVreg_UseKernelSuspendNotifiers=1 NVreg_TemporaryFilePath=/var/tmp`.
- NVIDIA VRAM profile JSON limits `GLVidHeapReuseRatio` to `0` for Hyprland; `99-gwm-nvidia-drm.rules` creates `/dev/dri/nvidia-dgpu` for the vendor `0x10de` DRM card (referenced as an optional `AQ_DRM_DEVICES` hint in `env-hyprland`).
- udev: `ntsync` mode 0666; `i2c-dev` group i2c mode 0660; `power/control=on` for ALC4080 (`0db0:422d`), Keychron 8K devices, all USB HID (`bInterfaceClass 03`), and all PCI xHCI class `0x0c03*`; RTL8125 EEE-off rule; NVIDIA DRM symlink rule.
- zram: `/etc/systemd/zram-generator.conf` (`[zram0]` size `min(ram / 4, 16384)`, zstd, priority 100) paired with `zswap.enabled=0`.
- Realtek RTL8125BG: `/etc/systemd/system/99-gwm-rtl8125-no-eee.service` waits for `systemd-udev-settle.service` and retries `ethtool --set-eee <iface> eee off` on `r8169` interfaces for up to 10 s; `99-gwm-rtl8125-no-eee.rules` also applies it at hotplug. `fstrim.timer` is enabled when present.
- System-wide file-descriptor limit: `/etc/systemd/user.conf.d/60-gwm-nofile.conf` sets `[Manager] DefaultLimitNOFILE=524288` (replacing the invalid `LimitNOFILE=` in `[Slice]`).

### 9.2 CPU slices and IRQs

- `/etc/systemd/system/user@.service.d/10-cpuset.conf`: delegates `cpuset`.
- `~/.config/systemd/user/session.slice.d/50-ccd1.conf`: `AllowedCPUs=6-11,18-23` (CCD1). `pipewire`, `pipewire-pulse`, and `wireplumber` explicitly join it via `Slice=session.slice` in `pipewire-ccd1.conf`.
- `~/.config/systemd/user/game.slice`: `AllowedCPUs=0-5,12-17` (CCD0). Because Hyprland inherits `session.slice`'s cpuset, `gwm-game` transparently re-execs into `game.slice` (`app.slice` with `--all-cores`) through `systemd-run --user --scope --collect` before pinning, then verifies affinity.
- `irqbalance.service` is disabled and masked if present (mask link backed up in the ledger) so it cannot overwrite xHCI IRQ affinities.
- `gwm-xhci-irq-pin.service` invokes `gwm-perfd --pin-xhci-irqs`, which scans `/sys/bus/pci/devices/*` for class `0c03*`, discovers online CCD1 target CPUs from sysfs `shared_cpu_list` topology (7900X fallback 18–21), distributes each controller's MSI-X (or legacy) IRQs, and exits non-zero if zero IRQs are pinned or any write fails.

### 9.3 Storage `noatime`

`installer/system.sh` reads `findmnt -rn -t ext4 -o SOURCE,TARGET,FSTYPE,UUID,PARTUUID`, filters NVMe devices (including LUKS/LVM sources resolved via `lsblk -no PKNAME`), rewrites matching `/etc/fstab` lines (by source, UUID, or PARTUUID) to include `noatime` into a temp file then atomically replaces `/etc/fstab` with `mv -Tf` (backed up in ledger), and remounts live targets with `mount -o remount,noatime`. No mountpoints are hardcoded.

### 9.4 Bootloader / display manager boundaries

The installer never guesses a display-manager name and supports GRUB, Limine, and systemd-boot for kernel cmdline. It edits bootloader configuration files directly for GRUB (drop-in + sourcing shim + regen), Limine (`/etc/default/limine` marker block + regen), and systemd-boot (`/etc/kernel/cmdline`), backed up in the ledger; rollback restores those files and regenerates the relevant bootloader. Prior DM unit and symlink target are read from `/etc/systemd/system/display-manager.service` at apply time and stored in the ledger for rollback.

---

## 10. Reliability & Security Notes

- **Dry-run purity**: release staging happens in a temporary directory; `run_cmd`, deploy helpers, ledger writes, and backup writes honor `DRY_RUN=1`.
- **No shell injection via templates**: tokens are substituted by `awk` literal replacement, not `eval`/sed expressions; release staging copies symlinks verbatim without rendering them (all 36 Obsidian icon symlinks survive).
- **Checksums**: cursor archive SHA256 `3d2f731ade1828d73b19681db9afc62e6f8d059185e870edda64f8bedb783856`; DeepFilterNet SO SHA256 `2ca3205c2911d389604a826a240e745597d50252b5cab81c8248252b335e2236`; Blood archive requires explicit SHA256 or sidecar. Corrupt cached cursor/DeepFilter downloads are discarded and re-fetched once.
- **Ledger & rollback integrity**: files are copied with `cp -a` before replacement; absent originals are tracked and removed on rollback; `previous_dm*` and `*_preexisted` scalars are captured and flushed before destructive operations; missing pre-existed scalars default to `"unknown"` so rollback never deletes `current`, `releases/`, or `display-manager.service` it did not create; restores use temp-file + atomic `mv -Tf`; the completed ledger is archived as `install-ledger.rolled-back-<timestamp>.json`.
- **Service hardening**: `gwm-perfd` and `gwmd` accept nonblocking clients with bounded read deadlines (no single stalled client blocks the poll loop); `gwm-perfd` authorizes peer UID against root/`GWM_ALLOWED_USER`, logging rejected `uid`/`gid`/`pid` before reading; PAM is never synthesized without a verified required auth base; `uwsm/env` quotes `QT_QPA_PLATFORM="wayland;xcb"`.
- **Offline install friendliness**: existing Blood 0.0.19, full offline Blood archives (complete toolchain with `std-store/`), local assets, cache directories, and pre-staged package caches are reused; user unit enablement falls back to offline wants symlinks when no user bus exists.
- **Distro isolation**: Arch/CachyOS and Ubuntu paths/versions diverge only through small detection helpers (`BS2B_SO`, `DEEPFILTER_SO`, `SOFA_NORMALIZE`, `HYPR_PROFILE`, `GREETER_USER`, `QUICKSHELL_BIN`, `HEX_BIN`); shared configs remain single-source.
