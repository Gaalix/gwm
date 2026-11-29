# `gwm` Architecture & Engineering Constitution

`gwm` is a single-machine Wayland compositor in Rust + Smithay `0.7`, engineered specifically for a fixed desktop workstation:

- **CPU / Memory:** AMD Ryzen 9 7900X (dual-CCD Zen 4, compiled natively with `target-cpu=znver4` via `.cargo/config.toml`), 64 GiB DDR5-6000
- **GPU:** NVIDIA GeForce RTX 4070 Ti SUPER (`/dev/dri/card1`)
- **Primary Display (`DP-1`, EDID `GSM5C7C`):** LG UltraGear 27GS95QE — 27" `2560x1440 @ 240 Hz` WOLED (~110 PPI, RWBG). **Zero-chrome active focus canvas** (`#000000` true black, 100% maximized default, solo direct-scanout friendly).
- **Secondary Display (`HDMI-A-1`, EDID `9987`):** AOC 27B3HA2 — 27" `1920x1080 @ 100 Hz` IPS (~82 PPI, RGB). **Chrome-heavy mission control** (`#0D0D10` elevated surface, top bar, media controls, comms, all notifications).

Targeting one known hardware setup avoids dynamic GPU hotplug matrices, power-profile daemons, and settings frameworks. Every module stays small, explicit, and easy to reason about.

---

## 1. Workspace & Crate Split

```text
gwm/
├── Cargo.toml            # 3-crate workspace manifest, shared deps, and lint policy
├── rustfmt.toml          # Stable-only formatting rules
├── .cargo/config.toml    # clang + mold + target-cpu=znver4
├── configs/              # In-repo bring-up configs (never touches ~/.config/)
│   ├── gwm/config.toml   # Reference full config (commands, keybindings, autostart, rules)
│   ├── waybar/           # HDMI-A-1 Mission Control bar (custom/gwm, MPRIS, tray, clock)
│   ├── fuzzel/           # DP-1 #0D0D10 Hover Command Palette HUD (Inter)
│   ├── mako/             # HDMI-A-1 notification daemon (#0D0D10, Inter)
│   └── scripts/          # gwm-palette.sh (Fuzzel dmenu) & dev-session.sh (winit harness)
└── crates/
    ├── gwm-core/         # Pure domain logic, config/memory/IPC schemas (ZERO Wayland / Smithay)
    ├── gwm/              # Thin Smithay 0.7 compositor binary & backend adapters
    └── gwmctl/           # Lightweight NDJSON IPC CLI client (ZERO Smithay dependency)
```

### `crates/gwm-core` (Pure Domain Core)
- **Zero Wayland, Smithay, GPU, or OS I/O dependencies.** Only `slotmap`, `thiserror`, `serde`, `serde_json`, and `toml`.
- Owns all canonical domain types, schemas, and math:
  - Generational IDs & enums (`OutputId`, `WindowId`, `WorkspaceId`, `MonitorRole`, `OutputPresence`, `WindowMode`, `SnapPreset`).
  - Typed geometry (`LogicalPoint`, `LogicalSize`, `LogicalRect`, `NormalizedRect`).
  - Display topology (`Topology`), per-output usable work-area bounds (`usable_bounds`), and proportional bezel seam cursor mapping (`map_cursor_move`).
  - Cross-monitor window auto-rescaling (`rescale_window_for_output_transition`), snap presets (`snap_rect`), dialog awareness, MRU focus cycling, and window tracking (`WindowArena`).
  - Percentage-based window placement persistence (`memory`: `PersistedMode`, `WindowMemoryStore`, `resolve_initial_placement` with 5-step rule/memory/dialog/`+24px` cascade precedence).
  - Pure `config.toml` schema & zero-allocation keybinding matcher (`config`: `GwmConfig`, `KeybindingSpec`, `KeyAction`, `WindowRule`).
  - Shared `NDJSON` IPC protocol DTOs (`ipc`: `IpcRequest`, `IpcResponse`, `IpcEvent`, `OutputSnapshot`, `WindowSnapshot`, `MemorySnapshot`, `StateSnapshot`, `MonitorTarget`).
- Must remain 100% deterministically unit-testable with `cargo test -p gwm-core` on any machine without a display server.

### `crates/gwm` (Thin Smithay `0.7` Compositor)
- Bridges `gwm-core` to Wayland clients and display/input hardware via Smithay `0.7` and `calloop`.
- Contains **no domain geometry math** — delegates seam mapping, auto-rescaling, snapping, placement resolution, and monitor swaps directly to `gwm-core`.
- Structured around cohesive, single-responsibility modules:
  - `main.rs` — CLI (`clap`: `--winit`/`--udev`, `--config`, `--state-file`, `--autostart`), `tracing` setup, backend selection, top-level `anyhow::Result`.
  - `error.rs` — `CompositorError` (`thiserror`).
  - `config.rs` — Loads/validates/live-reloads `config.toml` with `GwmConfig::default()` fallback; spawns detached child processes with `WAYLAND_DISPLAY` and `GWM_SOCKET` scoped strictly to this compositor instance.
  - `memory.rs` — Loads `window_memory.json` (or `window_memory.dev.json` in `--winit`) and runs a dedicated 300 ms debounced worker thread with atomic write/sync/rename and clean shutdown flush.
  - `ipc.rs` — Non-blocking `calloop` Unix domain socket server (`$XDG_RUNTIME_DIR/gwm/<WAYLAND_DISPLAY>.sock`) handling `IpcRequest` and broadcasting `IpcEvent` NDJSON streams to subscribers.
  - `state.rs` — Split-borrow-friendly `CompositorState` (`CoreState` + `DesktopState` + Smithay protocol states + deferred initial `xdg_toplevel::configure` + layer focus + IPC broadcaster).
  - `protocols/` — Wayland protocol delegates (`xdg-shell` + popup grabs, `zwlr_layer_shell_v1` with smart asymmetric `DP-1`/`HDMI-A-1` routing in `layer_shell.rs`, `zxdg_decoration_manager_v1` server-side borderless preference in `decoration.rs`, `wl_compositor`, `wl_shm`, seat/data-device, output; later `drm_syncobj`, XWayland).
  - `input.rs` — Config-driven keybinding dispatch, layer keyboard/pointer interactivity, popup grab dismissal, and proportional seam warping via `Topology::map_cursor_move`.
  - `window_ops.rs` — Interactive `PointerGrab` implementations (live cross-monitor auto-rescale move/resize grabs triggering debounced memory persistence on completion).
  - `backend/` — Pluggable backend adapters: `winit.rs` (nested dev with 4 layer-shell planes, popups, and solo-maximized `DP-1` border omission) and `udev.rs` (Phase 3 native DRM/KMS on `card1`).

### `crates/gwmctl` (Lightweight IPC CLI)
- Depends **only** on `gwm-core`, `clap`, `serde`, `serde_json`, and `anyhow` — zero Wayland or Smithay dependencies for fast compilation.
- Auto-discovers the active compositor socket (`--socket` → `GWM_SOCKET` → `$XDG_RUNTIME_DIR/gwm/$WAYLAND_DISPLAY.sock` → sole `.sock` in `$XDG_RUNTIME_DIR/gwm/`).
- Exposes every compositor control/query command (`outputs`, `windows`, `focus`, `close`, `swap-outputs`, `move-output`, `snap`, `maximize`, `fullscreen`, `memory list|forget`, `reload`, `quit`, `subscribe [--waybar]`) with `--json` and Waybar custom-module output modes.

---

## 2. Single Source of Truth & Zero Duplication

1. **No magic monitor coordinates.** Hardcoded display dimensions (`2560`, `1440`, `1080`, `1280`, `720`, `960`, `540`) and bezel boundaries are permitted **only** inside `Topology` preset constructors (`Topology::hardware_default()` and `Topology::nested_dev()`). Every other module derives bounds, seams, and scale ratios from `Topology`.
2. **One geometry implementation.** Cursor seam edge-mapping, cross-monitor window rescaling, snap preset layout, and normalized percentage conversion live once in `gwm-core` and are reused identically by `winit`, `udev`, interactive pointer grabs, window persistence, and IPC.
3. **One authoritative window/output model.** `gwm-core::Topology` and `gwm-core::WindowArena` are the source of truth for logical bounds, usable work-area bounds, window mode, and output ownership. Smithay's `Space<Window>` and protocol objects are synchronized projections of that state—never parallel copies with divergent logic.
4. **Check before writing.** Before adding a helper, coordinate conversion, or state map in `crates/gwm`, check whether it belongs in `gwm-core` or already exists there.

---

## 3. Idiomatic Rust Patterns

- **Generational Arenas (`slotmap`):** Outputs, windows, and workspaces are stored in `SlotMap<K, V>` with distinct `new_key_type!` wrappers (`OutputId`, `WindowId`, `WorkspaceId`). Never pass raw `usize` indices, never key hot-path maps by string names, and never risk ABA/stale-handle bugs across Wayland destroy events.
- **Typed Coordinate Spaces:** Keep coordinate spaces distinct in the type system:
  - `LogicalPoint` / `LogicalSize` / `LogicalRect` — global compositor logical space across outputs.
  - `OutputLocal*` — coordinates relative to a specific output's origin `(0, 0)`.
  - `NormalizedRect` — resolution-independent `[0.0, 1.0]` percentages relative to an output's `usable_bounds` (used for cross-monitor transfer and `window_memory.json`).
- **State-Machine Enums (Illegal States Unrepresentable):**
  - `WindowMode` keeps `Floating`, `Snapped`, `Maximized`, and `Fullscreen` strictly distinct, and `PersistedMode` excludes `Fullscreen` by construction. Maximizing a dev app on `DP-1` must **never** trigger fullscreen-only OLED VRR or gaming notification routing.
  - `OutputPresence` (`Active`, `DpmsParked`, `Disconnected`) decouples physical monitor power/link state from logical topology. Parking an output on DPMS sleep preserves every window's logical coordinates—guaranteeing zero layout scrambling on wake.
- **Split-Borrow-Friendly State:** Group fields in `CompositorState` by ownership domain (`core`, `desktop`, `protocols`, input/pointer state) so `calloop` callbacks and Smithay handlers borrow disjoint fields simultaneously (`&mut state.core`, `&mut state.desktop`). Do **not** build God-structs that require cloning whole maps to satisfy the borrow checker, and do **not** introduce `Rc<RefCell<...>>` webs.

---

## 4. Production Safety & Performance Discipline

Enforced workspace-wide via `[workspace.lints]` in root `Cargo.toml`:

- **Zero Runtime Panics:** `clippy::unwrap_used`, `clippy::expect_used`, `clippy::panic`, `clippy::todo`, `clippy::unimplemented`, and `clippy::dbg_macro` are **`deny`** across all crates. They may be relaxed **only** inside `#[cfg(test)]` modules (`#[cfg_attr(test, allow(...))]`).
- **Structured Errors:** Use `thiserror` for typed domain errors (`CoreError`, `CompositorError`). Restrict `anyhow::Result` strictly to binary entrypoints (`crates/gwm/src/main.rs` and `crates/gwmctl/src/main.rs`).
- **Observability:** Use `tracing` (`error!`, `warn!`, `info!`, `debug!`, `trace!`) exclusively in `crates/gwm`. Never use `println!` or `eprintln!` in compositor or core runtime code (CLI stdout output belongs strictly to `crates/gwmctl`).
- **Unsafe Discipline:** `unsafe_code = "warn"` and `clippy::undocumented_unsafe_blocks = "deny"`. Any future `unsafe` block (e.g., `mlockall`, `sched_setaffinity`, `SCHED_RR`, or raw DRM/EGL FFI) must live in a minimal safe wrapper with an explicit `// SAFETY:` comment documenting invariants.
- **Hot-Path Zero-Allocation Discipline:** The 240 Hz frame budget on `DP-1` is `4.17 ms`. Pointer motion, seam mapping, keybinding matching, interactive drag grabs, and render damage passes must avoid per-event heap allocations: prefer `Copy` geometry/ID types, slice/iterator borrows, pre-allocated arenas, and Smithay's `OutputDamageTracker`.
- **Clean Builds & Formatting:** Every change must pass:
  ```bash
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  cargo build --workspace
  ```

---

## 5. Extension Roadmap (Clean Plugin Seams)

The workspace is structured so later phases plug into dedicated seams without refactoring `gwm-core` or duplicating existing logic:

| Phase | New Modules / Crates | How It Plugs In |
| :--- | :--- | :--- |
| **Phase 1 (Complete)**<br>Nested Dual-Monitor Prototype | `gwm-core` (`ids`, `geometry`, `topology`, `window`, `error`)<br>`gwm` (`state`, `protocols`, `input`, `window_ops`, `backend/winit`) | `Topology::nested_dev()` (`1280x720` + `960x540`, exact 4:3 scale ratio) exercises seam edge-mapping, live auto-rescale drags, and `xdg-shell` clients inside a nested `winit` window. `--udev` returns `CompositorError::UdevNotImplementedYet`. |
| **Phase 2 (Active)**<br>Persistence, Layer Shell, Config & IPC | `gwm-core` (`memory`, `config`, `ipc`, `usable_bounds`)<br>`gwm` (`config`, `memory`, `ipc`, `protocols/layer_shell`, `protocols/decoration`)<br>`crates/gwmctl` & `configs/` (Waybar, Fuzzel, Mako, scripts) | `memory.rs` serializes `NormalizedRect` + output EDID + `PersistedMode` on a 300 ms debounced atomic writer thread and supplies initial bounds on deferred first-commit `xdg_toplevel::configure`.<br>`layer_shell.rs` (`zwlr_layer_shell_v1`) enforces smart asymmetric routing (`HDMI-A-1` chrome vs `DP-1` overlay HUD) and updates `Topology::usable_bounds`.<br>`decoration.rs` negotiates borderless `ServerSide` windows (`1px #1E1E2E` omitted when solo maximized/fullscreen on `DP-1`).<br>`ipc.rs` + `gwmctl` expose NDJSON control & `subscribe --waybar` streaming over `$XDG_RUNTIME_DIR/gwm/<WAYLAND_DISPLAY>.sock`. |
| **Phase 3**<br>Native TTY3 DRM/NVIDIA Bring-Up | `crates/gwm/src/backend/udev.rs`<br>`crates/gwm/src/protocols/` (`drm_syncobj`, `pointer_constraints`, `xwayland`) | `backend/udev.rs` binds `/dev/dri/card1` via Smithay's `udev` + `DrmCompositor`, matches `card1-DP-1` / `card1-HDMI-A-1` against `Topology::hardware_default()`, runs decoupled 240 Hz and 100 Hz vblank loops, and flips `OutputPresence::DpmsParked` on sleep/wake without touching window geometry. Adds `linux-drm-syncobj-v1` explicit sync and `smithay::xwayland`. |
| **Phase 4**<br>OLED Shaders, Direct Scanout & Hardening | `crates/gwm/src/shaders.rs`<br>`crates/gwm/src/rt.rs` (isolated `unsafe` wrappers) | Per-output GLES shaders (sRGB gamut clamp & optional 240 Hz CRT beam simulator on `DP-1`, subtle sharpening on `HDMI-A-1`, idle dimming), zero-border solo/fullscreen Direct Scanout + conditional fullscreen-only VRR + `wp-tearing-control-v1`, Dual-CCD pinning (`sched_setaffinity`), `SCHED_RR`, and `mlockall`. |
