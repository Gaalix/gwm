# `gwm` Architecture

`gwm` is a single-machine Wayland compositor and desktop environment written in Rust on top of Smithay `0.7`, built for one fixed workstation:

- **CPU / Memory:** AMD Ryzen 9 7900X (dual-CCD Zen 4, compiled natively with `target-cpu=znver4` via `.cargo/config.toml`), 64 GiB DDR5-6000. CCD 1 (`6-11,18-23`) runs `gwm` and PipeWire; CCD 0 (`0-5,12-17`) runs games.
- **GPU:** NVIDIA GeForce RTX 4070 Ti SUPER (`/dev/dri/card1`).
- **Primary Display (`DP-1`, EDID `GSM5C7C`):** LG UltraGear 27GS95QE, 27" `2560x1440 @ 240 Hz` WOLED (~110 PPI, RWBG). Zero-chrome focus canvas (`#000000` true black, maximized default, direct scanout, fullscreen-only VRR).
- **Secondary Display (`HDMI-A-1`, EDID `9987`):** AOC 27B3HA2, 27" `1920x1080 @ 100 Hz` IPS (~82 PPI, RGB). Mission Control (`#0D0D10` elevated surface, Quickshell top bar, 4 drawers, notification toasts, comms, media).
- **Audio:** MSI MAG B650 TOMAHAWK WIFI Realtek ALC4080 (`USB 0db0:422d`) driving a Beyerdynamic MMX 330 PRO headset via PipeWire `filter-chain` DSP and WirePlumber rules.

Targeting one known hardware setup avoids dynamic GPU hotplug matrices, power-profile daemons, and generic settings frameworks. Every module stays small, explicit, and easy to reason about.

---

## 1. Workspace & Crate Split

```text
gwm/
├── Cargo.toml                     # 3-crate workspace manifest, shared deps, and lint policy
├── rustfmt.toml                   # Stable-only formatting rules
├── .cargo/config.toml             # clang + mold + target-cpu=znver4
├── configs/                       # In-repo session configs (never touches ~/.config/ unless synced)
│   ├── audio/                     # MMX 330 PRO PipeWire DSP, PEQ, WirePlumber, CCD 1 systemd drop-in
│   ├── dconf/                     # Session-scoped dconf profile and Obsidian override database
│   ├── ghostty/                   # Ghostty Obsidian config and GTK4 headerbar CSS
│   ├── greetd/                    # greetd/tuigreet config and standalone gwm-session.sh launcher
│   ├── gtk/                       # GTK3 and GTK4 Obsidian themes (32px headerbars)
│   ├── gwm/config.toml            # Reference full config (autostart, startup_apps, shaders, runtime, keys, rules)
│   ├── kde/                       # kdeglobals and dolphinrc overrides
│   ├── qt6ct/                     # Qt6 platform theme and Obsidian color scheme
│   ├── quickshell/                # Quickshell desktop (shell.qml, bar/, components/, drawers/, overlays/, services/, theme/)
│   ├── scripts/                   # Session harnesses, greetd cutover, audio sync/watcher, game wrapper, shell supervisor
│   ├── share/                     # Desktop entries, Obsidian icon/GTK/KDE themes, KIO service menus
│   └── xdg-desktop-portal/        # Portal routing (kde file picker, wlr screencast/screenshot, gtk settings, gnome-keyring)
└── crates/
    ├── gwm-core/                  # Pure domain logic, layout/snap/switcher math, config/memory/IPC schemas
    ├── gwm/                       # Thin Smithay 0.7 compositor binary, rendering, shaders, RT, and backends
    └── gwmctl/                    # Lightweight NDJSON IPC CLI client (zero Smithay dependency)
```

### `crates/gwm-core` (Pure Domain Core)

Zero Wayland, Smithay, GPU, or OS I/O dependencies (only `slotmap`, `thiserror`, `serde`, `serde_json`, and `toml`). Owns all canonical domain types, schemas, and geometry math:

- `ids.rs`: Generational IDs and state enums (`OutputId`, `WindowId`, `WorkspaceId`, `MonitorRole`, `OutputPresence`).
- `geometry.rs`: Typed geometry (`LogicalPoint`, `LogicalSize`, `LogicalRect`, `NormalizedRect`), cross-monitor window auto-rescaling (`rescale_window_for_output_transition`), and snap preset rectangles (`snap_rect`).
- `topology.rs`: Display topology (`Topology`), per-output usable work-area bounds (`usable_bounds`), DPMS presence state, and proportional bezel seam cursor mapping (`map_cursor_move`).
- `window.rs`: Window state machine (`WindowMode`, `WindowRecord`, `WindowArena`), dialog awareness, and MRU focus tracking.
- `decoration.rs`: Single source of truth for Obsidian server-side decoration geometry (`SsdLayout`, `SSD_TITLEBAR_HEIGHT = 32`, `SSD_CORNER_RADIUS = 10`, `SSD_BORDER_WIDTH = 1`, `SsdButton`, `SsdHit`).
- `snap.rs`: Live edge drag-snapping and top-center snap layouts pill hit-testing (`evaluate_drag_snap`, `SnapDropZone`).
- `switcher.rs`: Hold-Alt MRU window switcher state machine (`WindowSwitcherState`).
- `memory.rs`: Percentage-based window placement persistence (`PersistedMode`, `WindowMemoryStore`, `resolve_initial_placement` with rule/memory/dialog/`+24px` cascade precedence).
- `config.rs`: Pure `config.toml` schema and zero-allocation keybinding matcher (`GwmConfig`, `InputConfig`, `IdleConfig`, `ShaderConfig`, `RuntimeConfig`, `StartupAppConfig`, `KeybindingSpec`, `KeyAction`, `WindowRule`).
- `ipc.rs`: Shared NDJSON IPC DTOs (`IpcRequest`, `IpcResponse`, `IpcEvent`, `OutputSnapshot`, `WindowSnapshot`, `MemorySnapshot`, `StateSnapshot`, `ShaderState`, `ShaderPatch`, `OverlayKind`, `OsdKind`, `DpmsAction`, `MonitorTarget`).
- `error.rs`: Typed domain error enum (`CoreError`).

`gwm-core` remains 100% deterministically unit-testable with `cargo test -p gwm-core` without a display server.

### `crates/gwm` (Smithay `0.7` Compositor)

Bridges `gwm-core` to Wayland clients and display/input hardware via Smithay `0.7` and `calloop`. Contains no duplicated domain geometry math: seam mapping, auto-rescaling, snapping, SSD hit-testing, placement resolution, and monitor swaps delegate directly to `gwm-core`.

- `main.rs`: CLI (`clap`: `--winit`/`--udev`, `--config`, `--state-file`, `--autostart`), `tracing` setup, backend dispatch, top-level `anyhow::Result`.
- `error.rs`: `CompositorError` (`thiserror`).
- `config.rs`: Loads, validates, and live-reloads `config.toml` with `GwmConfig::default()` fallback; spawns detached child processes scoped to `WAYLAND_DISPLAY` and `GWM_SOCKET`, resetting CPU affinity and `SCHED_OTHER` inside `pre_exec`.
- `memory.rs`: Loads `window_memory.json` (or `window_memory.dev.json` in `--winit`) and runs a 300 ms debounced worker thread with atomic write/sync/rename and clean shutdown flush.
- `ipc.rs`: Non-blocking `calloop` Unix domain socket server (`$XDG_RUNTIME_DIR/gwm/<WAYLAND_DISPLAY>.sock`) handling `IpcRequest` and broadcasting `IpcEvent` NDJSON streams to Quickshell and `gwmctl` subscribers.
- `state.rs`: Split-borrow-friendly `CompositorState` grouping core state, desktop state, protocol state, deferred initial `xdg_toplevel::configure`, layer focus, switcher state, and IPC broadcast.
- `input.rs`: Config-driven keybinding dispatch, SSD titlebar/button hit-testing, layer keyboard/pointer interactivity, popup grab dismissal, and proportional seam warping via `Topology::map_cursor_move`.
- `window_ops.rs`: Interactive `PointerGrab` implementations for live cross-monitor auto-rescale move/resize drags, edge drag-snap previews, and debounced memory persistence on grab completion.
- `cursor.rs`: Themed `XCursor` (`macOS-White`, 24px) loading, caching, and `wp_cursor_shape_v1` mapping.
- `decorations.rs`: Cached `MemoryRenderBuffer` rendering of 32px Obsidian titlebars (`#0D0D10` focused / `#09090C` unfocused, `Inter` title text via `ab_glyph`, analytic-SDF window-control buttons) plus GLES rounded-corner surface clipping and 1px `#1E1E2E` hairline border rendering.
- `render.rs`: Shared 6-layer front-to-back GLES render-element builder (cursor, `Layer::Overlay`, `Layer::Top`, windows + SSD + popups, `Layer::Bottom`/`Background`, per-output background) consumed by both `udev` and `winit`.
- `shaders.rs`: Per-output GLES post-process shader pipeline (`DP-1` Display-P3 to sRGB gamut clamp and smooth linear-light OLED idle dimming; `HDMI-A-1` 5-tap CAS sharpening) using cached offscreen `GlesTexture` + `DamageBag`, plus direct scanout, VRR, and async-tearing eligibility logic.
- `rt.rs`: Isolated safe wrappers around `sched_getaffinity`, `sched_setaffinity`, `sched_setscheduler` (`SCHED_RR | SCHED_RESET_ON_FORK`), and `mlockall`, with non-fatal degradation when capabilities are absent.
- `protocols/`: Wayland protocol handlers:
  - `mod.rs`: `wl_compositor`, `wl_shm`, `xdg-shell` + popup grabs, `wl_seat`, `wl_data_device`, `wl_output`, and visual-impact commit classification for zero-idle-GPU redraw scheduling.
  - `layer_shell.rs`: `zwlr_layer_shell_v1` with asymmetric `HDMI-A-1` chrome vs `DP-1` overlay routing and `usable_bounds` updates.
  - `decoration.rs`: `zxdg_decoration_manager_v1` negotiating `ServerSide` Obsidian frames.
  - `dmabuf.rs`, `drm_syncobj.rs`: `zwp_linux_dmabuf_v1` and `linux-drm-syncobj-v1` explicit synchronization.
  - `pointer_constraints.rs`, `tearing_control.rs`: `zwp_pointer_constraints_v1`, `zwp_relative_pointer_manager_v1`, and `wp_tearing_control_manager_v1`.
  - `screencopy.rs`, `data_control.rs`: `zwlr_screencopy_manager_v1` (for `grim`/`slurp` and `xdg-desktop-portal-wlr`) and `ext_data_control_v1` (for `wl-clipboard`/`cliphist`).
  - `companion.rs`: `wp_viewporter`, `wp_single_pixel_buffer_v1`, `zwp_primary_selection_v1`, `zwp_idle_inhibit_v1`, and `xdg_activation_v1`.
  - `xwayland.rs`: `smithay::xwayland` window management and X11/Wayland clipboard bridging.
- `backend/`:
  - `winit.rs`: Nested dual-monitor development harness (`1280x720` + `960x540`).
  - `udev.rs`: Native DRM/KMS + `libseat` + `libinput` backend on `/dev/dri/card1` with decoupled 240 Hz and 100 Hz vblank loops, solo/fullscreen direct scanout, fullscreen-only VRR, idle DPMS timer, and zero-scramble output parking.

### `crates/gwmctl` (Lightweight IPC CLI)

Depends only on `gwm-core`, `clap`, `serde`, `serde_json`, and `anyhow` (zero Wayland or Smithay dependencies). Auto-discovers the active compositor socket (`--socket`, `GWM_SOCKET`, `$XDG_RUNTIME_DIR/gwm/$WAYLAND_DISPLAY.sock`, or sole `.sock` in `$XDG_RUNTIME_DIR/gwm/`).

Commands: `outputs`, `windows`, `focus`, `close`, `swap-outputs`, `move-output`, `snap`, `maximize`, `minimize`, `fullscreen`, `switcher-select`, `switcher-cancel`, `toggle-overlay`, `osd`, `memory list|forget`, `shader status|srgb|sharpen|idle-dim`, `reload`, `dpms`, `quit`, and `subscribe` (with `--json` for machine-readable NDJSON output).

---

## 2. Desktop Shell, Theming, Portals & Audio Stack

### Quickshell Desktop (`configs/quickshell/`)

`gwm-shell.sh` supervises `quickshell -p configs/quickshell/shell.qml` with raised `RLIMIT_NOFILE` (65536) and backoff restart while `GWM_SOCKET` stays alive. `shell.qml` binds surfaces by connector (`DP-1` / `NESTED-DP-1` vs `HDMI-A-1` / `NESTED-HDMI-A-1`):

- **Mission Control (`HDMI-A-1`):** `bar/MissionControlBar.qml` (grouped running windows, media pill, DBusMenu system tray, hardware metrics, audio, clock, DS/VRR indicators), four mutually exclusive drawers (`drawers/MediaDrawer.qml`, `NotificationDrawer.qml`, `CalendarDrawer.qml`, `ControlCenterDrawer.qml`), and `drawers/NotificationToasts.qml`.
- **Zero-Chrome Overlays (`DP-1`):** `overlays/CommandPalette.qml`, `WindowSwitcher.qml`, `PowerMenu.qml`, `PolkitDialog.qml`, `SnapOverlay.qml`, and gaming-guarded `OsdPill.qml` (reroutes to `HDMI-A-1` when `DP-1` holds a fullscreen window).
- **Shared Primitives & Services:** `components/` (`DrawerSurface`, `IconButton`, `NotificationCard`, `Slider`, `MenuRow`), `theme/Theme.qml`, and `services/` (`GwmIpc`, `AudioService`, `MediaService`, `NetworkService`, `NotificationService`, `ClipboardService`, `PinnedAppsService`, `SystemMetrics`).

### Session Isolation, Theming & Portals

Both `configs/greetd/gwm-session.sh` and `configs/scripts/tty3-session.sh` scope all desktop configuration strictly to the `gwm` session via `XDG_CONFIG_DIRS`, `XDG_DATA_DIRS`, `XDG_CURRENT_DESKTOP="gwm:GNOME"`, `QT_QPA_PLATFORMTHEME="qt6ct"`, and `DCONF_PROFILE`:

- **GTK3 / GTK4:** 32px headerbars aligned to `SSD_TITLEBAR_HEIGHT`, with matching active (`#D0D0DC`) and backdrop (`#6E6E80`) titlebutton greys.
- **Qt6 / KDE / Ghostty:** `qt6ct` (`obsidian.conf`), `kdeglobals` / `dolphinrc`, `Obsidian` icon overlay, and Ghostty `#000000` / `#0D0D10` GTK4 headerbar styling.
- **Portals & dconf:** `configs/xdg-desktop-portal/gwm-portals.conf` routes FileChooser to `kde` (Dolphin/KIO `KFileWidget`), ScreenCast and Screenshot to `wlr`, Settings to `gtk`, Secret to `gnome-keyring`, and disables GNOME-only portal interfaces; `configs/dconf/` enforces dark color-scheme, Obsidian GTK/icon themes, `macOS-White` cursor, and `:minimize,maximize,close` button layout.

### PipeWire / WirePlumber Audio Stack (`configs/audio/`)

- `pipewire/10-mmx330-clock.conf`: Dynamic sample-rate switching across 44.1 / 48 / 88.2 / 96 kHz with a 512-sample default quantum and 256-sample floor.
- `pipewire/20-mmx330-sinks.conf`: Three `libpipewire-module-filter-chain` virtual sinks (`effect_input.mmx330_music` with Harman PEQ + BS2B crossfeed at priority 2000; `effect_input.mmx330_cinema` with 7.1 MIT KEMAR SOFA HRTF + Harman PEQ at priority 1900; `effect_input.mmx330_game` with low-latency stereo Harman PEQ at priority 1800) targeting the Realtek ALC4080 rear Speaker DAC.
- `pipewire/30-mmx330-mic.conf`: Studio Mic filter-chain (`effect_output.mmx330_studio_mic`, 48 kHz mono): 85 Hz HPF, +14 dB float preamp, DeepFilterNet LADSPA, vocal EQ, LSP mono downward expander, compressor, and `-1.0 dBFS` limiter.
- `wireplumber/51-mmx330-alc4080.conf`: Disables unused NVIDIA HDMI audio and unused ALC4080 endpoints, keeps rear DAC/ADC awake (`session.suspend-timeout-seconds = 0`, `S24_3LE`), and lowers raw ALSA session priority below the virtual profiles.
- `systemd/pipewire-ccd1.conf`: Pins PipeWire to CCD 1 (`6-11,18-23`) with `LimitRTPRIO=95` and `LimitMEMLOCK=infinity`.
- `configs/scripts/gwm-audio-watcher.py`, `gwm-audio-sync.sh`, and `gwm-game-run.sh`: Automatic game-mode switching (`mmx330_game` + `clock.force-quantum = 256` with 4-second idle restoration), idempotent `~/.config/` symlink deployment, and CCD 0 game pinning.

---

## 3. Single Source of Truth & Zero Duplication

1. **No magic monitor coordinates.** Hardcoded display dimensions (`2560`, `1440`, `1080`, `1280`, `720`, `960`, `540`) and bezel boundaries live only inside `Topology` preset constructors (`Topology::hardware_default()` and `Topology::nested_dev()`). Every other module derives bounds, seams, and scale ratios from `Topology`.
2. **One geometry implementation.** Cursor seam edge-mapping, cross-monitor window rescaling, snap preset layout, drag-snap evaluation, SSD layout/hit-testing, and normalized percentage conversion live once in `gwm-core` and are reused identically by `winit`, `udev`, pointer grabs, rendering, window persistence, and IPC.
3. **One authoritative window/output model.** `gwm-core::Topology` and `gwm-core::WindowArena` are the source of truth for logical bounds, usable work-area bounds, window mode, and output ownership. Smithay's `Space<Window>` and protocol objects are synchronized projections of that state, never parallel copies with divergent logic.
4. **Check before writing.** Before adding a helper, coordinate conversion, or state map in `crates/gwm`, check whether it belongs in `gwm-core` or already exists there.

---

## 4. Idiomatic Rust Patterns

- **Generational Arenas (`slotmap`):** Outputs, windows, and workspaces are stored in `SlotMap<K, V>` with distinct `new_key_type!` wrappers (`OutputId`, `WindowId`, `WorkspaceId`). Never pass raw `usize` indices, never key hot-path maps by string names, and never risk ABA or stale-handle bugs across Wayland destroy events.
- **Typed Coordinate Spaces:** Keep coordinate spaces distinct in the type system:
  - `LogicalPoint` / `LogicalSize` / `LogicalRect`: global compositor logical space across outputs.
  - `OutputLocal*`: coordinates relative to a specific output's origin `(0, 0)`.
  - `NormalizedRect`: resolution-independent `[0.0, 1.0]` percentages relative to an output's `usable_bounds` (used for cross-monitor transfer and `window_memory.json`).
- **State-Machine Enums (Illegal States Unrepresentable):**
  - `WindowMode` keeps `Floating`, `Snapped`, `Maximized`, and `Fullscreen` strictly distinct, and `PersistedMode` excludes `Fullscreen` by construction. Maximizing a dev app on `DP-1` must never trigger fullscreen-only OLED VRR or gaming notification routing.
  - `OutputPresence` (`Active`, `DpmsParked`, `Disconnected`) decouples physical monitor power/link state from logical topology. Parking an output on DPMS sleep preserves every window's logical coordinates so wake never scrambles layouts.
- **Split-Borrow-Friendly State:** Group fields in `CompositorState` by ownership domain (`core`, `desktop`, `protocols`, input/pointer state) so `calloop` callbacks and Smithay handlers borrow disjoint fields simultaneously (`&mut state.core`, `&mut state.desktop`). Avoid God-structs that force cloning maps and avoid `Rc<RefCell<...>>` webs.

---

## 5. Production Safety & Performance Discipline

Enforced workspace-wide via `[workspace.lints]` in root `Cargo.toml`:

- **Zero Runtime Panics:** `clippy::unwrap_used`, `clippy::expect_used`, `clippy::panic`, `clippy::todo`, `clippy::unimplemented`, and `clippy::dbg_macro` are `deny` across all crates. They may be relaxed only inside `#[cfg(test)]` modules (`#[cfg_attr(test, allow(...))]`).
- **Structured Errors:** Use `thiserror` for typed domain errors (`CoreError`, `CompositorError`). Restrict `anyhow::Result` strictly to binary entrypoints (`crates/gwm/src/main.rs` and `crates/gwmctl/src/main.rs`).
- **Observability:** Use `tracing` (`error!`, `warn!`, `info!`, `debug!`, `trace!`) exclusively in `crates/gwm`. Never use `println!` or `eprintln!` in compositor or core runtime code (CLI stdout output belongs strictly to `crates/gwmctl`).
- **Unsafe Discipline:** `unsafe_code = "warn"` and `clippy::undocumented_unsafe_blocks = "deny"`. Every `unsafe` block (`rt.rs`, raw DRM/EGL FFI, child `pre_exec`) lives in a minimal safe wrapper with an explicit `// SAFETY:` comment documenting invariants.
- **Hot-Path Zero-Allocation Discipline:** The 240 Hz frame budget on `DP-1` is `4.17 ms`. Pointer motion, seam mapping, keybinding matching, interactive drag grabs, and render damage passes avoid per-event heap allocations via `Copy` geometry/ID types, slice/iterator borrows, pre-allocated arenas, cached offscreen textures, and Smithay's `OutputDamageTracker`.
- **Verification Gates:** Every Rust change must pass:
  ```bash
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  cargo build --workspace
  ```

---

## 6. Implementation Phases

| Phase | Modules / Components | Status & Integration |
| :--- | :--- | :--- |
| **Phase 1 (Complete)**<br>Nested Dual-Monitor Prototype | `gwm-core` (`ids`, `geometry`, `topology`, `window`, `error`)<br>`gwm` (`state`, `protocols`, `input`, `window_ops`, `backend/winit`) | `Topology::nested_dev()` (`1280x720` + `960x540`, 4:3 scale ratio) exercises seam edge-mapping, live auto-rescale drags, and `xdg-shell` clients inside a nested `winit` window. |
| **Phase 2 (Complete)**<br>Persistence, Layer Shell, Config & IPC | `gwm-core` (`memory`, `config`, `ipc`, `usable_bounds`)<br>`gwm` (`config`, `memory`, `ipc`, `protocols/layer_shell`, `protocols/decoration`)<br>`crates/gwmctl` | `memory.rs` persists `NormalizedRect` + output EDID + `PersistedMode` on a 300 ms debounced atomic writer thread and seeds initial bounds on deferred first-commit `xdg_toplevel::configure`. `layer_shell.rs` routes persistent chrome to `HDMI-A-1` and overlays to `DP-1`. `ipc.rs` + `gwmctl` expose NDJSON control and live event subscriptions. |
| **Phase 3 (Complete)**<br>Native DRM/NVIDIA Bring-Up | `gwm/src/backend/udev.rs`, `render.rs`, `cursor.rs`<br>`gwm/src/protocols/` (`dmabuf`, `drm_syncobj`, `pointer_constraints`, `screencopy`, `data_control`, `companion`, `xwayland`) | Native `/dev/dri/card1` bring-up via `udev` + `DrmCompositor` matching `DP-1` and `HDMI-A-1` against `Topology::hardware_default()`, decoupled 240 Hz / 100 Hz vblank loops, DPMS output parking, explicit sync, `XWayland`, and companion desktop protocols. |
| **Phase 4 (Current / Daily Driver)**<br>Quickshell Desktop, Obsidian SSD, Shaders, RT, Cutover & Audio DSP | `gwm-core` (`decoration`, `snap`, `switcher`)<br>`gwm` (`decorations.rs`, `shaders.rs`, `rt.rs`, `protocols/tearing_control.rs`)<br>`configs/quickshell/` (bar, `components/`, 4 drawers, overlays, services)<br>`configs/gtk/`, `kde/`, `qt6ct/`, `ghostty/`, `dconf/`, `xdg-desktop-portal/`, `greetd/`, `audio/` | Full Quickshell desktop replacing legacy Phase 2 daemons, 32px Obsidian SSD + GLES rounded corners + aligned 32px GTK3/GTK4 headerbars, per-output GLES shaders (sRGB clamp, OLED idle dim, IPS CAS sharpening), direct scanout + fullscreen VRR + async tearing, Dual-CCD pinning + `SCHED_RR` (`SCHED_RESET_ON_FORK`) + `mlockall`, standalone `greetd`/`tuigreet` cutover (`cutover-greetd.sh`), session-scoped portals/`dconf`, and the Beyerdynamic MMX 330 PRO PipeWire/WirePlumber DSP + `gwm-audio-watcher.py` stack. |
