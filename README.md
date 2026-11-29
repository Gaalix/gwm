# gwm

A personal, single-machine Wayland compositor and desktop environment written in Rust on top of [Smithay](https://github.com/Smithay/smithay) `0.7`.

> [!NOTE]
> **Personal project — view only.** This repository is public purely so anyone curious can browse the code, architecture, and desktop configs. It is engineered specifically for one fixed desktop workstation, carries **no license** (all rights reserved), and does **not** accept issues, pull requests, or external contributions.

## Target Machine

`gwm` intentionally hardcodes one known desktop workstation rather than carrying dynamic multi-GPU, laptop power-profile, or general-purpose settings abstractions:

| Component | Spec | Role / Node |
| :--- | :--- | :--- |
| **CPU** | AMD Ryzen 9 7900X (Zen 4) | Compiled natively with `target-cpu=znver4` |
| **Memory** | 64 GiB DDR5-6000 | — |
| **GPU** | NVIDIA GeForce RTX 4070 Ti SUPER | `/dev/dri/card1` |
| **Primary Display (`DP-1`)** | LG UltraGear 27GS95QE — 27" `2560×1440 @ 240 Hz` WOLED | Zero-chrome active focus canvas (`#000000` true black, solo-maximized default) |
| **Secondary Display (`HDMI-A-1`)** | AOC 27B3HA2 — 27" `1920×1080 @ 100 Hz` IPS | Mission Control (Waybar top bar, MPRIS, notifications, comms) |

## Highlights

- **Proportional Dual-Monitor Seam Mapping:** Maps pointer Y-coordinates across the shared 27" physical bezel between `1440p` and `1080p` so there is no dead zone along the edge.
- **Live Cross-Monitor Auto-Rescaling:** Rescales dragged windows in real time (`0.75×` / `1.333×`) while keeping the grab anchor steady, plus instant single-key output swapping.
- **Percentage-Based Window Memory:** Persists normalized per-app geometry (`NormalizedRect` + output EDID + mode) via a debounced atomic writer thread and applies bounds on initial `xdg_toplevel::configure`.
- **Asymmetric Layer-Shell Routing:** Pins persistent chrome (Waybar, Mako notifications) to the `HDMI-A-1` IPS panel while keeping `DP-1` WOLED chrome-free except for an on-demand centered Fuzzel command palette overlay.
- **Dual Backends (`--winit` & `--udev`):** Includes a nested `winit` dual-monitor development harness alongside a native `udev` / DRM / KMS / `libseat` / `libinput` backend with decoupled per-CRTC vblank loops, DPMS output parking, `linux-drm-syncobj-v1` explicit sync, `pointer-constraints`, and `XWayland`.
- **NDJSON Unix Socket IPC (`gwmctl`):** Lightweight zero-Smithay CLI for querying/controlling windows, outputs, snap presets, memory, config reloads, and live Waybar status streaming.

## Repository Layout

```text
gwm/
├── Cargo.toml            # 3-crate workspace manifest and strict clippy/lint policy
├── rustfmt.toml          # Stable rustfmt rules
├── .cargo/config.toml    # clang + mold + target-cpu=znver4
├── ARCHITECTURE.md       # Architecture & engineering constitution
├── docs/                 # Master plan & hardware/UX design notes
├── configs/              # In-repo Waybar, Fuzzel, Mako, gwm config, and session scripts
└── crates/
    ├── gwm-core/         # Pure domain logic, topology, memory, config, and IPC schemas
    ├── gwm/              # Smithay 0.7 Wayland compositor binary (winit + udev backends)
    └── gwmctl/           # Lightweight NDJSON IPC CLI client
```

## Documentation

- [ARCHITECTURE.md](ARCHITECTURE.md) — Crate split, invariants, lint policy, and design rules.
- [Personal Linux Desktop Environment & Wayland Compositor Master Plan](docs/Personal%20Linux%20Desktop%20Environment%20%26%20Wayland%20Compositor%20Master%20Plan.md) — Full hardware rationale, typography pipeline, visual design blueprint, and phased roadmap.
