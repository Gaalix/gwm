//! Lightweight command-line IPC client for `gwm`.
//!
//! Communicates with the running compositor over its `NDJSON` Unix domain socket using
//! the shared DTOs from `gwm-core::ipc` with zero Wayland or Smithay dependencies.

use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand, ValueEnum};
use gwm_core::{
    DpmsAction, HdrMode, HdrPatch, HdrState, IpcEvent, IpcRequest, IpcResponse, LogicalRect,
    MemorySnapshot, MonitorRole, MonitorTarget, OsdKind, OutputPresence, OutputSnapshot,
    OverlayKind, PersistedMode, ShaderPatch, ShaderState, SnapDropZone, SnapPreset, StateSnapshot,
    VrrMode, VrrState, WindowMode, WindowSnapshot, decode_ndjson_line, encode_ndjson_line,
};
use serde::Serialize;

/// Command-line control & status client for the `gwm` Wayland compositor.
#[derive(Debug, Parser)]
#[command(
    name = "gwmctl",
    version,
    about = "Control and inspect a running gwm compositor"
)]
struct Cli {
    /// Emit raw JSON responses/events instead of human-readable text.
    #[arg(long, global = true)]
    json: bool,

    /// Explicit path to the compositor IPC Unix domain socket.
    #[arg(long, global = true, value_name = "PATH")]
    socket: Option<PathBuf>,

    /// Subcommand to execute.
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand, Eq, PartialEq)]
enum Command {
    /// List configured outputs and their logical / usable work-area bounds.
    Outputs,
    /// List managed windows, modes, outputs, and focus state.
    Windows,
    /// Focus a managed window by its numeric handle ID.
    Focus {
        /// Numeric window ID from `gwmctl windows`.
        id: u64,
    },
    /// Close a managed window (defaults to the currently focused window).
    Close {
        /// Optional numeric window ID; omits to close the focused window.
        id: Option<u64>,
    },
    /// Atomically swap all windows between primary (`DP-1`) and secondary (`HDMI-A-1`).
    SwapOutputs,
    /// Move the focused window (or `--window <id>`) to another output.
    MoveOutput {
        /// Destination display selector.
        target: CliMonitorTarget,
        /// Optional numeric window ID; omits to target the focused window.
        #[arg(long)]
        window: Option<u64>,
    },
    /// Snap the focused window (or `--window <id>`) to a layout preset.
    Snap {
        /// Snap preset to apply.
        preset: CliSnapPreset,
        /// Optional numeric window ID; omits to target the focused window.
        #[arg(long)]
        window: Option<u64>,
    },
    /// Toggle maximized state on the focused window (or `--window <id>`).
    Maximize {
        /// Optional numeric window ID; omits to target the focused window.
        #[arg(long)]
        window: Option<u64>,
    },
    /// Minimize a specific window (`gwmctl minimize --window <id>`).
    Minimize {
        /// Numeric window ID from `gwmctl windows`.
        #[arg(long)]
        window: u64,
    },
    /// Toggle fullscreen state on the focused window.
    Fullscreen,
    /// Select and commit a window in the active Alt+Tab window switcher.
    SwitcherSelect {
        /// Numeric window ID from `gwmctl windows`.
        window_id: u64,
    },
    /// Cancel the active Alt+Tab window switcher and restore origin focus.
    SwitcherCancel,
    /// Request the desktop shell to toggle an interactive overlay surface.
    ToggleOverlay {
        /// Overlay surface to toggle.
        overlay: CliOverlayKind,
        /// Optional initial mode/tab (e.g. `actions`, `clipboard`).
        #[arg(long)]
        mode: Option<String>,
    },
    /// Trigger an ephemeral volume, mute, or media OSD pill.
    Osd {
        /// OSD category (`volume`, `mute`, or `media`).
        kind: CliOsdKind,
        /// Optional percentage level (`0..=100`).
        #[arg(long)]
        value: Option<u8>,
        /// Optional muted state flag (`--muted` or `--muted=true|false`).
        #[arg(long, num_args = 0..=1, default_missing_value = "true")]
        muted: Option<bool>,
        /// Optional display label (e.g. audio sink or track name).
        #[arg(long)]
        label: Option<String>,
    },
    /// Inspect or prune persisted window placement memory.
    Memory {
        #[command(subcommand)]
        action: MemoryCommand,
    },
    /// Inspect or toggle live per-output GLES post-processing shaders.
    Shader {
        #[command(subcommand)]
        action: ShaderCommand,
    },
    /// Inspect or change `DP-1` WOLED smart VRR policy (`games`, `fullscreen`, or `off`).
    Vrr {
        #[command(subcommand)]
        action: VrrCommand,
    },
    /// Inspect or configure `DP-1` WOLED Fullscreen Auto-HDR10 (`status`, `mode`, `sdr-white`).
    Hdr {
        #[command(subcommand)]
        action: HdrCommand,
    },
    /// Live-reload `config.toml` without restarting the compositor.
    Reload,
    /// Control display power state (DPMS off/on/toggle) without scrambling windows.
    Dpms {
        /// Power action to perform (`off`, `on`, or `toggle`).
        action: CliDpmsAction,
        /// Optional monitor selector (`primary` or `secondary`; omits to target all outputs).
        target: Option<CliDpmsTarget>,
    },
    /// Manually lock the session via `commands.lock` (strictly manual, never idle-triggered).
    Lock,
    /// Request clean compositor shutdown.
    Quit,
    /// Stream live compositor state updates.
    Subscribe {
        /// Emit Waybar-compatible custom module JSON lines (`text`, `tooltip`, `class`).
        #[arg(long)]
        waybar: bool,
    },
}

#[derive(Debug, Subcommand, Eq, PartialEq)]
enum MemoryCommand {
    /// List all remembered window placement entries.
    List,
    /// Remove a remembered entry by Wayland `app_id`.
    Forget {
        /// Wayland `app_id` to forget.
        app_id: String,
    },
}

#[derive(Debug, Subcommand, Eq, PartialEq)]
enum ShaderCommand {
    /// Print current per-output GLES shader and OLED idle-dim state.
    Status,
    /// Control `DP-1` WOLED sRGB gamut clamp (`on`, `off`, or `toggle`).
    Srgb {
        /// Desired state (`on`, `off`, or `toggle`).
        action: CliShaderToggle,
    },
    /// Control `HDMI-A-1` IPS CAS sharpening (`on`, `off`, or `toggle`).
    Sharpen {
        /// Desired state (`on`, `off`, or `toggle`).
        action: CliShaderToggle,
    },
    /// Control `DP-1` OLED idle dimming (`on`, `off`, or `toggle`).
    IdleDim {
        /// Desired state (`on`, `off`, or `toggle`).
        action: CliShaderToggle,
    },
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
enum CliShaderToggle {
    On,
    Off,
    Toggle,
}

#[derive(Debug, Subcommand, Eq, PartialEq)]
enum VrrCommand {
    /// Print current `DP-1` VRR policy, allowlist, and hardware active state.
    Status,
    /// Switch `DP-1` VRR policy live (`games`, `fullscreen`, or `off`).
    Mode {
        /// Desired VRR activation policy.
        mode: CliVrrMode,
    },
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
enum CliVrrMode {
    Games,
    Fullscreen,
    Off,
}

impl From<CliVrrMode> for VrrMode {
    fn from(value: CliVrrMode) -> Self {
        match value {
            CliVrrMode::Games => Self::Games,
            CliVrrMode::Fullscreen => Self::Fullscreen,
            CliVrrMode::Off => Self::Off,
        }
    }
}

#[derive(Debug, Subcommand, Eq, PartialEq)]
enum HdrCommand {
    /// Print current `DP-1` Fullscreen Auto-HDR10 policy, capability, and live hardware status.
    Status,
    /// Switch `DP-1` Auto-HDR10 policy live (`fullscreen` or `off`).
    Mode {
        /// Desired Auto-HDR10 activation policy.
        mode: CliHdrMode,
    },
    /// Adjust SDR-in-HDR reference white luminance in cd/m² (`80..=400`, default `203`).
    SdrWhite {
        /// Target SDR reference white luminance in nits (`80..=400`).
        nits: u16,
    },
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
enum CliHdrMode {
    Fullscreen,
    Off,
}

impl From<CliHdrMode> for HdrMode {
    fn from(value: CliHdrMode) -> Self {
        match value {
            CliHdrMode::Fullscreen => Self::Fullscreen,
            CliHdrMode::Off => Self::Off,
        }
    }
}

impl HdrCommand {
    fn to_ipc_request(&self) -> IpcRequest {
        match self {
            Self::Status => IpcRequest::GetHdrState,
            Self::Mode { mode } => IpcRequest::SetHdrState {
                patch: HdrPatch {
                    mode: Some((*mode).into()),
                    sdr_white_nits: None,
                },
            },
            Self::SdrWhite { nits } => IpcRequest::SetHdrState {
                patch: HdrPatch {
                    mode: None,
                    sdr_white_nits: Some(*nits),
                },
            },
        }
    }
}

impl ShaderCommand {
    const fn needs_current_state(&self) -> bool {
        matches!(
            self,
            Self::Srgb {
                action: CliShaderToggle::Toggle
            } | Self::Sharpen {
                action: CliShaderToggle::Toggle
            } | Self::IdleDim {
                action: CliShaderToggle::Toggle
            }
        )
    }

    fn to_ipc_request(&self, current: Option<ShaderState>) -> IpcRequest {
        let resolve = |action: CliShaderToggle, current_flag: bool| match action {
            CliShaderToggle::On => true,
            CliShaderToggle::Off => false,
            CliShaderToggle::Toggle => !current_flag,
        };
        let state = current.unwrap_or_default();
        match self {
            Self::Status => IpcRequest::GetShaderState,
            Self::Srgb { action } => IpcRequest::SetShaderState {
                patch: ShaderPatch {
                    srgb_clamp: Some(resolve(*action, state.srgb_clamp)),
                    ..ShaderPatch::default()
                },
            },
            Self::Sharpen { action } => IpcRequest::SetShaderState {
                patch: ShaderPatch {
                    ips_sharpen: Some(resolve(*action, state.ips_sharpen)),
                    ..ShaderPatch::default()
                },
            },
            Self::IdleDim { action } => IpcRequest::SetShaderState {
                patch: ShaderPatch {
                    oled_idle_dim: Some(resolve(*action, state.oled_idle_dim)),
                    ..ShaderPatch::default()
                },
            },
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
enum CliMonitorTarget {
    Primary,
    Secondary,
    Other,
}

impl From<CliMonitorTarget> for MonitorTarget {
    fn from(value: CliMonitorTarget) -> Self {
        match value {
            CliMonitorTarget::Primary => Self::Primary,
            CliMonitorTarget::Secondary => Self::Secondary,
            CliMonitorTarget::Other => Self::Other,
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
enum CliDpmsAction {
    Off,
    On,
    Toggle,
}

impl From<CliDpmsAction> for DpmsAction {
    fn from(value: CliDpmsAction) -> Self {
        match value {
            CliDpmsAction::Off => Self::Off,
            CliDpmsAction::On => Self::On,
            CliDpmsAction::Toggle => Self::Toggle,
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
enum CliDpmsTarget {
    Primary,
    Secondary,
}

impl From<CliDpmsTarget> for MonitorTarget {
    fn from(value: CliDpmsTarget) -> Self {
        match value {
            CliDpmsTarget::Primary => Self::Primary,
            CliDpmsTarget::Secondary => Self::Secondary,
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
enum CliSnapPreset {
    Maximize,
    #[value(alias = "dev_split_left", alias = "left-65", alias = "left_65")]
    DevSplitLeft,
    #[value(alias = "dev_split_right", alias = "right-35", alias = "right_35")]
    DevSplitRight,
    #[value(alias = "half_left", alias = "left-half", alias = "left_half")]
    HalfLeft,
    #[value(alias = "half_right", alias = "right-half", alias = "right_half")]
    HalfRight,
    #[value(alias = "top_half", alias = "half-top", alias = "half_top")]
    TopHalf,
    #[value(alias = "bottom_half", alias = "half-bottom", alias = "half_bottom")]
    BottomHalf,
    #[value(alias = "top_left")]
    TopLeft,
    #[value(alias = "top_right")]
    TopRight,
    #[value(alias = "bottom_left")]
    BottomLeft,
    #[value(alias = "bottom_right")]
    BottomRight,
}

impl From<CliSnapPreset> for SnapPreset {
    fn from(value: CliSnapPreset) -> Self {
        match value {
            CliSnapPreset::Maximize => Self::Maximize,
            CliSnapPreset::DevSplitLeft => Self::DevSplitLeft,
            CliSnapPreset::DevSplitRight => Self::DevSplitRight,
            CliSnapPreset::HalfLeft => Self::HalfLeft,
            CliSnapPreset::HalfRight => Self::HalfRight,
            CliSnapPreset::TopHalf => Self::TopHalf,
            CliSnapPreset::BottomHalf => Self::BottomHalf,
            CliSnapPreset::TopLeft => Self::TopLeft,
            CliSnapPreset::TopRight => Self::TopRight,
            CliSnapPreset::BottomLeft => Self::BottomLeft,
            CliSnapPreset::BottomRight => Self::BottomRight,
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
enum CliOverlayKind {
    #[value(alias = "command_palette")]
    CommandPalette,
    Clipboard,
    #[value(alias = "power_menu")]
    PowerMenu,
    #[value(alias = "control_center")]
    ControlCenter,
    #[value(alias = "notification_center")]
    NotificationCenter,
}

impl From<CliOverlayKind> for OverlayKind {
    fn from(value: CliOverlayKind) -> Self {
        match value {
            CliOverlayKind::CommandPalette => Self::CommandPalette,
            CliOverlayKind::Clipboard => Self::Clipboard,
            CliOverlayKind::PowerMenu => Self::PowerMenu,
            CliOverlayKind::ControlCenter => Self::ControlCenter,
            CliOverlayKind::NotificationCenter => Self::NotificationCenter,
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
enum CliOsdKind {
    Volume,
    Mute,
    Media,
}

impl From<CliOsdKind> for OsdKind {
    fn from(value: CliOsdKind) -> Self {
        match value {
            CliOsdKind::Volume => Self::Volume,
            CliOsdKind::Mute => Self::Mute,
            CliOsdKind::Media => Self::Media,
        }
    }
}

/// Environment inputs for deterministic, testable IPC socket auto-discovery.
#[derive(Clone, Debug, Default)]
struct SocketDiscoveryEnv {
    cli_socket: Option<PathBuf>,
    gwm_socket: Option<PathBuf>,
    xdg_runtime_dir: Option<PathBuf>,
    wayland_display: Option<String>,
}

impl SocketDiscoveryEnv {
    fn from_process(cli_socket: Option<PathBuf>) -> Self {
        Self {
            cli_socket,
            gwm_socket: non_empty_env_path("GWM_SOCKET"),
            xdg_runtime_dir: non_empty_env_path("XDG_RUNTIME_DIR"),
            wayland_display: non_empty_env_string("WAYLAND_DISPLAY"),
        }
    }
}

fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .filter(|val| !val.is_empty())
        .map(PathBuf::from)
}

fn non_empty_env_string(key: &str) -> Option<String> {
    env::var(key).ok().filter(|val| !val.is_empty())
}

/// Resolves the `gwm` IPC socket path using the documented precedence order:
/// 1. `--socket <path>`
/// 2. `GWM_SOCKET`
/// 3. `$XDG_RUNTIME_DIR/gwm/$WAYLAND_DISPLAY.sock` (when it exists)
/// 4. The sole `*.sock` entry inside `$XDG_RUNTIME_DIR/gwm/`
fn discover_socket(env: &SocketDiscoveryEnv) -> Result<PathBuf> {
    if let Some(path) = &env.cli_socket {
        return Ok(path.clone());
    }

    if let Some(path) = &env.gwm_socket {
        return Ok(path.clone());
    }

    let Some(runtime_dir) = &env.xdg_runtime_dir else {
        bail!("could not locate gwm IPC socket: set --socket, GWM_SOCKET, or XDG_RUNTIME_DIR");
    };

    let sock_dir = runtime_dir.join("gwm");

    if let Some(display) = &env.wayland_display {
        let candidate = sock_dir.join(format!("{display}.sock"));
        if candidate.exists() {
            return Ok(candidate);
        }
    }

    let mut sockets = list_sock_files(&sock_dir)?;
    match sockets.len() {
        1 => sockets
            .pop()
            .ok_or_else(|| anyhow!("failed to select discovered socket")),
        0 => bail!(
            "no gwm IPC socket found in {} (is gwm running? pass --socket or set GWM_SOCKET)",
            sock_dir.display()
        ),
        count => {
            sockets.sort();
            let list = sockets
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "found {count} gwm IPC sockets in {} ({list}); disambiguate with --socket or GWM_SOCKET",
                sock_dir.display()
            );
        }
    }
}

fn list_sock_files(dir: &Path) -> Result<Vec<PathBuf>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("failed to read {}", dir.display()))? {
        let entry =
            entry.with_context(|| format!("failed to inspect entry in {}", dir.display()))?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("sock") {
            found.push(path);
        }
    }
    Ok(found)
}

impl Command {
    fn to_ipc_request(&self) -> IpcRequest {
        match self {
            Self::Outputs => IpcRequest::GetOutputs,
            Self::Windows => IpcRequest::GetWindows,
            Self::Focus { id } => IpcRequest::FocusWindow { window_id: *id },
            Self::Close { id } => IpcRequest::CloseWindow { window_id: *id },
            Self::SwapOutputs => IpcRequest::SwapOutputs,
            Self::MoveOutput {
                target,
                window: None,
            } => IpcRequest::MoveFocusedToOutput {
                target: (*target).into(),
            },
            Self::MoveOutput {
                target,
                window: Some(window_id),
            } => IpcRequest::MoveWindowToOutput {
                window_id: *window_id,
                target: (*target).into(),
            },
            Self::Snap {
                preset,
                window: None,
            } => IpcRequest::SnapFocused {
                preset: (*preset).into(),
            },
            Self::Snap {
                preset,
                window: Some(window_id),
            } => IpcRequest::SnapWindow {
                window_id: *window_id,
                preset: (*preset).into(),
            },
            Self::Maximize { window: None } => IpcRequest::ToggleMaximize,
            Self::Maximize {
                window: Some(window_id),
            } => IpcRequest::ToggleMaximizeWindow {
                window_id: *window_id,
            },
            Self::Minimize { window } => IpcRequest::MinimizeWindow { window_id: *window },
            Self::Fullscreen => IpcRequest::ToggleFullscreen,
            Self::SwitcherSelect { window_id } => IpcRequest::SwitcherSelect {
                window_id: *window_id,
            },
            Self::SwitcherCancel => IpcRequest::SwitcherCancel,
            Self::ToggleOverlay { overlay, mode } => IpcRequest::ToggleOverlay {
                overlay: (*overlay).into(),
                mode: mode.clone(),
            },
            Self::Osd {
                kind,
                value,
                muted,
                label,
            } => IpcRequest::TriggerOsd {
                kind: (*kind).into(),
                value: *value,
                muted: *muted,
                label: label.clone(),
            },
            Self::Memory {
                action: MemoryCommand::List,
            } => IpcRequest::GetMemory,
            Self::Memory {
                action: MemoryCommand::Forget { app_id },
            } => IpcRequest::ForgetMemory {
                app_id: app_id.clone(),
            },
            Self::Shader { action } => action.to_ipc_request(None),
            Self::Vrr {
                action: VrrCommand::Status,
            } => IpcRequest::GetVrrState,
            Self::Vrr {
                action: VrrCommand::Mode { mode },
            } => IpcRequest::SetVrrMode {
                mode: (*mode).into(),
            },
            Self::Hdr { action } => action.to_ipc_request(),
            Self::Reload => IpcRequest::ReloadConfig,
            Self::Dpms { action, target } => IpcRequest::SetDpms {
                action: (*action).into(),
                target: target.map(Into::into),
            },
            Self::Lock => IpcRequest::LockScreen,
            Self::Quit => IpcRequest::Quit,
            Self::Subscribe { .. } => IpcRequest::Subscribe,
        }
    }
}

/// Waybar `custom/gwm` JSON payload (`return-type: "json"`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct WaybarPayload {
    text: String,
    tooltip: String,
    class: String,
}

/// Live client-side mirror of compositor state for `gwmctl subscribe --waybar`.
#[derive(Clone, Debug)]
struct SubscriberState {
    outputs: Vec<OutputSnapshot>,
    windows: Vec<WindowSnapshot>,
    focused_window: Option<u64>,
}

impl SubscriberState {
    fn from_snapshot(snapshot: StateSnapshot) -> Self {
        Self {
            outputs: snapshot.outputs,
            windows: snapshot.windows,
            focused_window: snapshot.focused_window,
        }
    }

    fn apply_event(&mut self, event: &IpcEvent) {
        match event {
            IpcEvent::FocusChanged { window } => {
                self.focused_window = window.as_ref().map(|w| w.id);
                for existing in &mut self.windows {
                    existing.focused = self.focused_window == Some(existing.id);
                }
                if let Some(focused) = window {
                    self.upsert_window(focused.clone());
                }
            }
            IpcEvent::WindowOpened { window } | IpcEvent::WindowChanged { window } => {
                if window.focused {
                    self.focused_window = Some(window.id);
                    for existing in &mut self.windows {
                        existing.focused = existing.id == window.id;
                    }
                } else if self.focused_window == Some(window.id) {
                    self.focused_window = None;
                }
                self.upsert_window(window.clone());
            }
            IpcEvent::WindowClosed { window_id } => {
                self.windows.retain(|w| w.id != *window_id);
                if self.focused_window == Some(*window_id) {
                    self.focused_window = None;
                }
            }
            IpcEvent::OutputUsableBoundsChanged { output }
            | IpcEvent::OutputPresenceChanged { output }
            | IpcEvent::OutputTelemetryChanged { output } => {
                if let Some(existing) = self.outputs.iter_mut().find(|o| o.id == output.id) {
                    *existing = output.clone();
                } else {
                    self.outputs.push(output.clone());
                }
            }
            IpcEvent::OutputsSwapped
            | IpcEvent::ConfigReloaded
            | IpcEvent::ShaderStateChanged { .. }
            | IpcEvent::VrrStateChanged { .. }
            | IpcEvent::HdrStateChanged { .. }
            | IpcEvent::SwitcherStateChanged { .. }
            | IpcEvent::OverlayRequested { .. }
            | IpcEvent::OsdRequested { .. }
            | IpcEvent::DragSnapChanged { .. }
            | IpcEvent::WindowMenuRequested { .. }
            | IpcEvent::SystemBell { .. } => {}
        }
    }

    fn upsert_window(&mut self, window: WindowSnapshot) {
        if let Some(existing) = self.windows.iter_mut().find(|w| w.id == window.id) {
            *existing = window;
        } else {
            self.windows.push(window);
        }
    }

    fn focused(&self) -> Option<&WindowSnapshot> {
        let id = self.focused_window?;
        self.windows
            .iter()
            .find(|w| w.id == id)
            .or_else(|| self.windows.iter().find(|w| w.focused))
    }

    fn to_waybar_payload(&self) -> WaybarPayload {
        let mut tooltip_lines = Vec::new();
        let (text, class) = if let Some(win) = self.focused() {
            let raw_label = window_display_label(win);
            let short_label = truncate_chars(raw_label, 36);
            let badge = mode_short_badge(win.mode);
            let text = format!(
                "{} · {} [{}]",
                escape_pango(&win.output_connector),
                escape_pango(&short_label),
                badge
            );
            tooltip_lines.push(format!(
                "Focused: {} ({})",
                raw_label,
                win.app_id.as_deref().unwrap_or("unknown")
            ));
            tooltip_lines.push(format!(
                "Output: {}  Mode: {}",
                win.output_connector,
                format_window_mode(win.mode)
            ));
            (text, String::from(mode_css_class(win.mode)))
        } else {
            let text = if self.windows.is_empty() {
                String::from("gwm · idle")
            } else {
                format!("gwm · {} windows", self.windows.len())
            };
            tooltip_lines.push(String::from("No focused window"));
            (text, String::from("empty"))
        };

        if !self.outputs.is_empty() {
            for out in &self.outputs {
                let count = self
                    .windows
                    .iter()
                    .filter(|w| w.output_id == out.id)
                    .count();
                tooltip_lines.push(format!(
                    "{} ({}): {}x{} usable, {} win",
                    out.connector,
                    format_role(out.role),
                    out.usable_bounds.w,
                    out.usable_bounds.h,
                    count
                ));
            }
        }

        WaybarPayload {
            text,
            tooltip: tooltip_lines.join("\n"),
            class,
        }
    }
}

fn window_display_label(win: &WindowSnapshot) -> &str {
    win.title
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| win.app_id.as_deref().filter(|s| !s.trim().is_empty()))
        .unwrap_or("window")
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    let mut chars = input.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let shortened: String = prefix.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{shortened}…")
    } else {
        prefix
    }
}

fn escape_pango(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

const fn mode_short_badge(mode: WindowMode) -> &'static str {
    match mode {
        WindowMode::Floating(_) => "FLT",
        WindowMode::Maximized | WindowMode::Snapped(SnapPreset::Maximize) => "MAX",
        WindowMode::Fullscreen { .. } => "FULL",
        WindowMode::Snapped(SnapPreset::DevSplitLeft) => "65L",
        WindowMode::Snapped(SnapPreset::DevSplitRight) => "35R",
        WindowMode::Snapped(SnapPreset::HalfLeft) => "50L",
        WindowMode::Snapped(SnapPreset::HalfRight) => "50R",
        WindowMode::Snapped(SnapPreset::TopHalf) => "50T",
        WindowMode::Snapped(SnapPreset::BottomHalf) => "50B",
        WindowMode::Snapped(SnapPreset::TopLeft) => "TL",
        WindowMode::Snapped(SnapPreset::TopRight) => "TR",
        WindowMode::Snapped(SnapPreset::BottomLeft) => "BL",
        WindowMode::Snapped(SnapPreset::BottomRight) => "BR",
    }
}

const fn mode_css_class(mode: WindowMode) -> &'static str {
    match mode {
        WindowMode::Floating(_) => "floating",
        WindowMode::Maximized | WindowMode::Snapped(SnapPreset::Maximize) => "maximized",
        WindowMode::Fullscreen { .. } => "fullscreen",
        WindowMode::Snapped(_) => "snapped",
    }
}

const fn format_role(role: MonitorRole) -> &'static str {
    match role {
        MonitorRole::Primary => "primary",
        MonitorRole::Secondary => "secondary",
    }
}

const fn format_presence(presence: OutputPresence) -> &'static str {
    match presence {
        OutputPresence::Active => "active",
        OutputPresence::DpmsParked => "dpms_parked",
        OutputPresence::Disconnected => "disconnected",
    }
}

const fn format_snap_preset(preset: SnapPreset) -> &'static str {
    match preset {
        SnapPreset::Maximize => "maximize",
        SnapPreset::DevSplitLeft => "dev_split_left",
        SnapPreset::DevSplitRight => "dev_split_right",
        SnapPreset::HalfLeft => "half_left",
        SnapPreset::HalfRight => "half_right",
        SnapPreset::TopHalf => "top_half",
        SnapPreset::BottomHalf => "bottom_half",
        SnapPreset::TopLeft => "top_left",
        SnapPreset::TopRight => "top_right",
        SnapPreset::BottomLeft => "bottom_left",
        SnapPreset::BottomRight => "bottom_right",
    }
}

const fn format_snap_drop_zone(zone: SnapDropZone) -> &'static str {
    match zone {
        SnapDropZone::LeftHalf => "left_half",
        SnapDropZone::RightHalf => "right_half",
        SnapDropZone::TopHalf => "top_half",
        SnapDropZone::BottomHalf => "bottom_half",
        SnapDropZone::TopLeft => "top_left",
        SnapDropZone::TopRight => "top_right",
        SnapDropZone::BottomLeft => "bottom_left",
        SnapDropZone::BottomRight => "bottom_right",
        SnapDropZone::Maximize => "maximize",
    }
}

const fn format_window_mode(mode: WindowMode) -> &'static str {
    match mode {
        WindowMode::Floating(_) => "floating",
        WindowMode::Maximized => "maximized",
        WindowMode::Fullscreen { vrr_eligible: true } => "fullscreen(vrr)",
        WindowMode::Fullscreen {
            vrr_eligible: false,
        } => "fullscreen",
        WindowMode::Snapped(preset) => format_snap_preset(preset),
    }
}

const fn format_persisted_mode(mode: PersistedMode) -> &'static str {
    match mode {
        PersistedMode::Floating => "floating",
        PersistedMode::Maximized => "maximized",
        PersistedMode::Snapped(preset) => format_snap_preset(preset),
    }
}

const fn format_overlay_kind(overlay: OverlayKind) -> &'static str {
    match overlay {
        OverlayKind::CommandPalette => "command_palette",
        OverlayKind::Clipboard => "clipboard",
        OverlayKind::PowerMenu => "power_menu",
        OverlayKind::ControlCenter => "control_center",
        OverlayKind::NotificationCenter => "notification_center",
    }
}

const fn format_osd_kind(kind: OsdKind) -> &'static str {
    match kind {
        OsdKind::Volume => "volume",
        OsdKind::Mute => "mute",
        OsdKind::Media => "media",
    }
}

fn format_rect(rect: LogicalRect) -> String {
    format!("{}x{}+{}+{}", rect.w, rect.h, rect.x, rect.y)
}

fn format_outputs_human(outputs: &[OutputSnapshot]) -> String {
    if outputs.is_empty() {
        return String::from("(no outputs)");
    }
    outputs
        .iter()
        .map(|out| {
            let hz = f64::from(out.refresh_mhz) / 1000.0;
            let ds = if out.direct_scanout_active {
                " [DS]"
            } else {
                ""
            };
            let vrr = if out.vrr_active { " [VRR]" } else { "" };
            let hdr = if out.hdr_active { " [HDR10]" } else { "" };
            format!(
                "{:<10} {:<9} edid={:<8} {:<12} full={:<18} usable={:<18} {hz:.0}Hz{ds}{vrr}{hdr}",
                out.connector,
                format_role(out.role),
                out.edid_id,
                format_presence(out.presence),
                format_rect(out.logical_bounds),
                format_rect(out.usable_bounds),
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_windows_human(windows: &[WindowSnapshot]) -> String {
    if windows.is_empty() {
        return String::from("(no windows)");
    }
    windows
        .iter()
        .map(|win| {
            let focus = if win.focused { "*" } else { " " };
            let app_id = win.app_id.as_deref().unwrap_or("-");
            let title = win.title.as_deref().unwrap_or("");
            let dialog = if win.is_dialog { " [dialog]" } else { "" };
            let minimized = if win.minimized { " [minimized]" } else { "" };
            let urgent = if win.urgent { " [urgent]" } else { "" };
            format!(
                "{focus} {:<12} {:<8} {:<15} {:<18} {app_id} — {title}{dialog}{minimized}{urgent}",
                win.id,
                win.output_connector,
                format_window_mode(win.mode),
                format_rect(win.effective_rect),
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_memory_human(entries: &[MemorySnapshot]) -> String {
    if entries.is_empty() {
        return String::from("(no remembered windows)");
    }
    entries
        .iter()
        .map(|entry| {
            format!(
                "{:<28} edid={:<8} mode={:<15} rect=({:.2},{:.2} {:.2}x{:.2})",
                entry.app_id,
                entry.output_edid,
                format_persisted_mode(entry.mode),
                entry.floating.x_pct,
                entry.floating.y_pct,
                entry.floating.w_pct,
                entry.floating.h_pct,
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

const fn format_vrr_mode(mode: VrrMode) -> &'static str {
    match mode {
        VrrMode::Games => "games",
        VrrMode::Fullscreen => "fullscreen",
        VrrMode::Off => "off",
    }
}

fn format_vrr_state_human(vrr: &VrrState) -> String {
    let allow = if vrr.allow_app_ids.is_empty() {
        String::from("-")
    } else {
        vrr.allow_app_ids.join(",")
    };
    let deny = if vrr.deny_app_ids.is_empty() {
        String::from("-")
    } else {
        vrr.deny_app_ids.join(",")
    };
    format!(
        "mode={} dp1_vrr_active={} allow=[{allow}] deny=[{deny}]",
        format_vrr_mode(vrr.mode),
        vrr.dp1_vrr_active,
    )
}

const fn format_hdr_mode(mode: HdrMode) -> &'static str {
    match mode {
        HdrMode::Fullscreen => "fullscreen",
        HdrMode::Off => "off",
    }
}

fn format_hdr_state_human(hdr: &HdrState) -> String {
    let cll = hdr
        .active_max_cll
        .map_or_else(|| String::from("-"), |v| format!("{v}nits"));
    let fall = hdr
        .active_max_fall
        .map_or_else(|| String::from("-"), |v| format!("{v}nits"));
    format!(
        "mode={} dp1_hdr_capable={} dp1_hdr_active={} sdr_white={}nits peak={}nits fall={}nits active_cll={cll} active_fall={fall}",
        format_hdr_mode(hdr.mode),
        hdr.dp1_hdr_capable,
        hdr.dp1_hdr_active,
        hdr.sdr_white_nits,
        hdr.max_luminance_nits,
        hdr.max_fall_nits,
    )
}

fn format_shader_state_human(shaders: &ShaderState) -> String {
    format!(
        "srgb_clamp={} ips_sharpen={} (strength={:.2}) oled_idle_dim={} (timeout={}s factor={:.2} current={:.2})",
        shaders.srgb_clamp,
        shaders.ips_sharpen,
        shaders.ips_sharpen_strength,
        shaders.oled_idle_dim,
        shaders.oled_idle_timeout_secs,
        shaders.oled_dim_factor,
        shaders.dp1_dim_current,
    )
}

#[allow(clippy::too_many_lines)]
fn format_event_human(event: &IpcEvent) -> String {
    match event {
        IpcEvent::FocusChanged { window: Some(win) } => format!(
            "focus_changed id={} output={} mode={} label={}",
            win.id,
            win.output_connector,
            format_window_mode(win.mode),
            window_display_label(win)
        ),
        IpcEvent::FocusChanged { window: None } => String::from("focus_changed none"),
        IpcEvent::WindowOpened { window } => format!(
            "window_opened id={} output={} app_id={}",
            window.id,
            window.output_connector,
            window.app_id.as_deref().unwrap_or("-")
        ),
        IpcEvent::WindowClosed { window_id } => format!("window_closed id={window_id}"),
        IpcEvent::WindowChanged { window } => format!(
            "window_changed id={} output={} mode={} rect={}",
            window.id,
            window.output_connector,
            format_window_mode(window.mode),
            format_rect(window.effective_rect)
        ),
        IpcEvent::OutputsSwapped => String::from("outputs_swapped"),
        IpcEvent::OutputUsableBoundsChanged { output } => format!(
            "output_usable_bounds_changed output={} usable={}",
            output.connector,
            format_rect(output.usable_bounds)
        ),
        IpcEvent::OutputPresenceChanged { output } => format!(
            "output_presence_changed output={} presence={}",
            output.connector,
            format_presence(output.presence)
        ),
        IpcEvent::OutputTelemetryChanged { output } => format!(
            "output_telemetry_changed output={} ds={} vrr={}",
            output.connector, output.direct_scanout_active, output.vrr_active
        ),
        IpcEvent::ShaderStateChanged { shaders } => format!(
            "shader_state_changed srgb={} sharpen={} idle_dim={}",
            shaders.srgb_clamp, shaders.ips_sharpen, shaders.oled_idle_dim
        ),
        IpcEvent::VrrStateChanged { vrr } => format!(
            "vrr_state_changed mode={} dp1_vrr_active={}",
            format_vrr_mode(vrr.mode),
            vrr.dp1_vrr_active
        ),
        IpcEvent::HdrStateChanged { hdr } => format!(
            "hdr_state_changed mode={} dp1_hdr_capable={} dp1_hdr_active={} sdr_white={}nits",
            format_hdr_mode(hdr.mode),
            hdr.dp1_hdr_capable,
            hdr.dp1_hdr_active,
            hdr.sdr_white_nits,
        ),
        IpcEvent::ConfigReloaded => String::from("config_reloaded"),
        IpcEvent::SwitcherStateChanged {
            active,
            target_output,
            windows,
            selected_index,
        } => format!(
            "switcher_state_changed active={active} output={target_output} windows={} selected={selected_index}",
            windows.len()
        ),
        IpcEvent::OverlayRequested {
            overlay,
            mode,
            target_output,
        } => format!(
            "overlay_requested overlay={} mode={} output={target_output}",
            format_overlay_kind(*overlay),
            mode.as_deref().unwrap_or("-")
        ),
        IpcEvent::OsdRequested {
            kind,
            value,
            muted,
            label,
            target_output,
        } => format!(
            "osd_requested kind={} value={} muted={} label={} output={target_output}",
            format_osd_kind(*kind),
            value.map_or_else(|| String::from("-"), |v| v.to_string()),
            muted.map_or("-", |m| if m { "true" } else { "false" }),
            label.as_deref().unwrap_or("-")
        ),
        IpcEvent::DragSnapChanged {
            active,
            target_output,
            pill_visible,
            hovered_zone,
            ..
        } => format!(
            "drag_snap_changed active={active} output={target_output} pill={pill_visible} zone={}",
            hovered_zone.map_or("-", format_snap_drop_zone)
        ),
        IpcEvent::WindowMenuRequested {
            window_id,
            output,
            x,
            y,
        } => format!("window_menu_requested id={window_id} output={output} pos={x},{y}"),
        IpcEvent::SystemBell { window_id } => format!(
            "system_bell window_id={}",
            window_id.map_or_else(|| String::from("-"), |id| id.to_string())
        ),
    }
}

fn format_response_output(response: &IpcResponse, json: bool) -> Result<Option<String>> {
    if let IpcResponse::Error { message } = response {
        bail!("{message}");
    }

    if json {
        let encoded =
            serde_json::to_string(response).context("failed to serialize IPC response as JSON")?;
        return Ok(Some(encoded));
    }

    match response {
        IpcResponse::Ok => Ok(Some(String::from("ok"))),
        IpcResponse::Outputs { outputs } => Ok(Some(format_outputs_human(outputs))),
        IpcResponse::Windows { windows } => Ok(Some(format_windows_human(windows))),
        IpcResponse::Memory { entries } => Ok(Some(format_memory_human(entries))),
        IpcResponse::ShaderState { shaders } => Ok(Some(format_shader_state_human(shaders))),
        IpcResponse::VrrState { vrr } => Ok(Some(format_vrr_state_human(vrr))),
        IpcResponse::HdrState { hdr } => Ok(Some(format_hdr_state_human(hdr))),
        IpcResponse::Subscribed { .. } => Ok(None),
        IpcResponse::Error { message } => bail!("{message}"),
    }
}

fn run_subscribe(
    reader: &mut BufReader<UnixStream>,
    snapshot: StateSnapshot,
    waybar: bool,
    json: bool,
    out: &mut impl Write,
) -> Result<()> {
    let mut state = SubscriberState::from_snapshot(snapshot.clone());

    if waybar {
        let line = serde_json::to_string(&state.to_waybar_payload())
            .context("failed to serialize Waybar payload")?;
        writeln!(out, "{line}")?;
        out.flush()?;
    } else if json {
        let line = serde_json::to_string(&IpcResponse::Subscribed { snapshot })
            .context("failed to serialize initial snapshot")?;
        writeln!(out, "{line}")?;
        out.flush()?;
    } else {
        writeln!(
            out,
            "subscribed outputs={} windows={} focused={}",
            state.outputs.len(),
            state.windows.len(),
            state
                .focused_window
                .map_or_else(|| String::from("none"), |id| id.to_string())
        )?;
        out.flush()?;
    }

    let mut line_buf = String::new();
    loop {
        line_buf.clear();
        let bytes = reader
            .read_line(&mut line_buf)
            .context("failed reading event stream from gwm")?;
        if bytes == 0 {
            break;
        }
        let trimmed = line_buf.trim();
        if trimmed.is_empty() {
            continue;
        }
        let event: IpcEvent =
            decode_ndjson_line(trimmed).context("failed to decode IPC event frame")?;
        state.apply_event(&event);

        if waybar {
            let line = serde_json::to_string(&state.to_waybar_payload())
                .context("failed to serialize Waybar payload")?;
            writeln!(out, "{line}")?;
        } else if json {
            let line =
                serde_json::to_string(&event).context("failed to serialize IPC event as JSON")?;
            writeln!(out, "{line}")?;
        } else {
            writeln!(out, "{}", format_event_human(&event))?;
        }
        out.flush()?;
    }

    Ok(())
}

fn send_and_read_response(
    reader: &mut BufReader<UnixStream>,
    request: &IpcRequest,
) -> Result<IpcResponse> {
    let frame = encode_ndjson_line(request).context("failed to encode IPC request")?;
    {
        let mut writer = reader.get_ref();
        writer
            .write_all(frame.as_bytes())
            .context("failed writing request to gwm IPC socket")?;
        writer
            .flush()
            .context("failed flushing request to gwm IPC socket")?;
    }

    let mut line_buf = String::new();
    let bytes = reader
        .read_line(&mut line_buf)
        .context("failed reading response from gwm IPC socket")?;
    if bytes == 0 {
        bail!("gwm closed the IPC connection without sending a response");
    }

    decode_ndjson_line(&line_buf).context("failed to decode IPC response frame")
}

fn execute_command(reader: &mut BufReader<UnixStream>, command: &Command) -> Result<IpcResponse> {
    if let Command::Shader { action } = command
        && action.needs_current_state()
    {
        let current = match send_and_read_response(reader, &IpcRequest::GetShaderState)? {
            IpcResponse::ShaderState { shaders } => shaders,
            IpcResponse::Error { message } => bail!("{message}"),
            other => bail!("unexpected response to get_shader_state request: {other:?}"),
        };
        let request = action.to_ipc_request(Some(current));
        return send_and_read_response(reader, &request);
    }

    let request = command.to_ipc_request();
    send_and_read_response(reader, &request)
}

fn run(cli: &Cli) -> Result<()> {
    let discovery_env = SocketDiscoveryEnv::from_process(cli.socket.clone());
    let socket_path = discover_socket(&discovery_env)?;

    let stream = UnixStream::connect(&socket_path).with_context(|| {
        format!(
            "failed to connect to gwm IPC socket at {}",
            socket_path.display()
        )
    })?;
    let mut reader = BufReader::new(stream);
    let response = execute_command(&mut reader, &cli.command)?;

    if let Command::Subscribe { waybar } = cli.command {
        match response {
            IpcResponse::Subscribed { snapshot } => {
                let stdout = std::io::stdout();
                let mut handle = stdout.lock();
                return run_subscribe(&mut reader, snapshot, waybar, cli.json, &mut handle);
            }
            IpcResponse::Error { message } => bail!("{message}"),
            other => bail!("unexpected response to subscribe request: {other:?}"),
        }
    }

    if let Some(output) = format_response_output(&response, cli.json)? {
        println!("{output}");
    }
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    run(&cli)
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
mod tests {
    use super::*;
    use gwm_core::{GwmConfig, NormalizedRect};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!(
            "gwmctl_test_{prefix}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_output(id: u64, connector: &str, role: MonitorRole) -> OutputSnapshot {
        OutputSnapshot {
            id,
            role,
            connector: String::from(connector),
            edid_id: if role == MonitorRole::Primary {
                String::from("GSM5C7C")
            } else {
                String::from("9987")
            },
            logical_bounds: LogicalRect::new(0, 0, 2560, 1440),
            usable_bounds: LogicalRect::new(0, 32, 2560, 1408),
            refresh_mhz: 240_000,
            presence: OutputPresence::Active,
            direct_scanout_active: false,
            vrr_active: false,
            hdr_active: false,
        }
    }

    fn sample_window(
        id: u64,
        connector: &str,
        output_id: u64,
        mode: WindowMode,
        focused: bool,
    ) -> WindowSnapshot {
        let rect = LogicalRect::new(100, 100, 1280, 720);
        WindowSnapshot {
            id,
            app_id: Some(String::from("foot")),
            title: Some(String::from("Terminal <gwm> & dev")),
            output_id,
            output_connector: String::from(connector),
            mode,
            effective_rect: rect,
            floating_rect: rect,
            focused,
            is_dialog: false,
            minimized: false,
            urgent: false,
            icon_name: None,
        }
    }

    #[test]
    fn cli_parses_all_commands_and_global_flags() {
        let parsed = Cli::try_parse_from(["gwmctl", "--json", "outputs"]).unwrap();
        assert!(parsed.json);
        assert_eq!(parsed.command, Command::Outputs);
        assert_eq!(parsed.command.to_ipc_request(), IpcRequest::GetOutputs);

        let parsed = Cli::try_parse_from(["gwmctl", "--socket", "/tmp/a.sock", "windows"]).unwrap();
        assert_eq!(parsed.socket, Some(PathBuf::from("/tmp/a.sock")));
        assert_eq!(parsed.command.to_ipc_request(), IpcRequest::GetWindows);

        let parsed = Cli::try_parse_from(["gwmctl", "focus", "42"]).unwrap();
        assert_eq!(
            parsed.command.to_ipc_request(),
            IpcRequest::FocusWindow { window_id: 42 }
        );

        let parsed = Cli::try_parse_from(["gwmctl", "close"]).unwrap();
        assert_eq!(
            parsed.command.to_ipc_request(),
            IpcRequest::CloseWindow { window_id: None }
        );

        let parsed = Cli::try_parse_from(["gwmctl", "close", "99"]).unwrap();
        assert_eq!(
            parsed.command.to_ipc_request(),
            IpcRequest::CloseWindow {
                window_id: Some(99)
            }
        );

        let parsed = Cli::try_parse_from(["gwmctl", "swap-outputs"]).unwrap();
        assert_eq!(parsed.command.to_ipc_request(), IpcRequest::SwapOutputs);

        let parsed = Cli::try_parse_from(["gwmctl", "move-output", "secondary"]).unwrap();
        assert_eq!(
            parsed.command.to_ipc_request(),
            IpcRequest::MoveFocusedToOutput {
                target: MonitorTarget::Secondary
            }
        );

        let parsed = Cli::try_parse_from(["gwmctl", "snap", "dev-split-left"]).unwrap();
        assert_eq!(
            parsed.command.to_ipc_request(),
            IpcRequest::SnapFocused {
                preset: SnapPreset::DevSplitLeft
            }
        );

        let parsed = Cli::try_parse_from(["gwmctl", "snap", "half_right"]).unwrap();
        assert_eq!(
            parsed.command.to_ipc_request(),
            IpcRequest::SnapFocused {
                preset: SnapPreset::HalfRight
            }
        );

        let parsed = Cli::try_parse_from(["gwmctl", "maximize"]).unwrap();
        assert_eq!(parsed.command.to_ipc_request(), IpcRequest::ToggleMaximize);

        let parsed = Cli::try_parse_from(["gwmctl", "fullscreen"]).unwrap();
        assert_eq!(
            parsed.command.to_ipc_request(),
            IpcRequest::ToggleFullscreen
        );

        let parsed = Cli::try_parse_from(["gwmctl", "memory", "list"]).unwrap();
        assert_eq!(parsed.command.to_ipc_request(), IpcRequest::GetMemory);

        let parsed = Cli::try_parse_from(["gwmctl", "memory", "forget", "discord"]).unwrap();
        assert_eq!(
            parsed.command.to_ipc_request(),
            IpcRequest::ForgetMemory {
                app_id: String::from("discord")
            }
        );

        let parsed = Cli::try_parse_from(["gwmctl", "reload"]).unwrap();
        assert_eq!(parsed.command.to_ipc_request(), IpcRequest::ReloadConfig);

        let parsed = Cli::try_parse_from(["gwmctl", "dpms", "off"]).unwrap();
        assert_eq!(
            parsed.command.to_ipc_request(),
            IpcRequest::SetDpms {
                action: DpmsAction::Off,
                target: None,
            }
        );

        let parsed = Cli::try_parse_from(["gwmctl", "dpms", "on", "primary"]).unwrap();
        assert_eq!(
            parsed.command.to_ipc_request(),
            IpcRequest::SetDpms {
                action: DpmsAction::On,
                target: Some(MonitorTarget::Primary),
            }
        );

        let parsed = Cli::try_parse_from(["gwmctl", "dpms", "toggle", "secondary"]).unwrap();
        assert_eq!(
            parsed.command.to_ipc_request(),
            IpcRequest::SetDpms {
                action: DpmsAction::Toggle,
                target: Some(MonitorTarget::Secondary),
            }
        );

        assert!(Cli::try_parse_from(["gwmctl", "dpms", "off", "other"]).is_err());

        let parsed = Cli::try_parse_from(["gwmctl", "quit"]).unwrap();
        assert_eq!(parsed.command.to_ipc_request(), IpcRequest::Quit);

        let parsed = Cli::try_parse_from(["gwmctl", "subscribe", "--waybar"]).unwrap();
        assert_eq!(parsed.command, Command::Subscribe { waybar: true });
        assert_eq!(parsed.command.to_ipc_request(), IpcRequest::Subscribe);
    }

    #[test]
    fn cli_parses_manual_lock_and_formats_urgent_windows() {
        let parsed = Cli::try_parse_from(["gwmctl", "lock"]).unwrap();
        assert_eq!(parsed.command, Command::Lock);
        assert_eq!(parsed.command.to_ipc_request(), IpcRequest::LockScreen);

        let mut urgent_win = sample_window(77, "DP-1", 1, WindowMode::Maximized, false);
        assert!(!format_windows_human(std::slice::from_ref(&urgent_win)).contains("[urgent]"));
        urgent_win.urgent = true;
        let formatted = format_windows_human(&[urgent_win]);
        assert!(formatted.contains("[urgent]"));
    }

    #[test]
    fn socket_discovery_follows_exact_precedence() {
        let root = unique_temp_dir("precedence");
        let sock_dir = root.join("gwm");
        fs::create_dir_all(&sock_dir).unwrap();
        let wayland_sock = sock_dir.join("wayland-1.sock");
        fs::write(&wayland_sock, b"").unwrap();

        // 1. Explicit --socket wins over everything.
        let env1 = SocketDiscoveryEnv {
            cli_socket: Some(PathBuf::from("/explicit/cli.sock")),
            gwm_socket: Some(PathBuf::from("/env/gwm.sock")),
            xdg_runtime_dir: Some(root.clone()),
            wayland_display: Some(String::from("wayland-1")),
        };
        assert_eq!(
            discover_socket(&env1).unwrap(),
            PathBuf::from("/explicit/cli.sock")
        );

        // 2. GWM_SOCKET wins over XDG_RUNTIME_DIR / WAYLAND_DISPLAY.
        let env2 = SocketDiscoveryEnv {
            cli_socket: None,
            gwm_socket: Some(PathBuf::from("/env/gwm.sock")),
            xdg_runtime_dir: Some(root.clone()),
            wayland_display: Some(String::from("wayland-1")),
        };
        assert_eq!(
            discover_socket(&env2).unwrap(),
            PathBuf::from("/env/gwm.sock")
        );

        // 3. $XDG_RUNTIME_DIR/gwm/$WAYLAND_DISPLAY.sock wins over directory scan even if 2 sockets exist.
        let second_sock = sock_dir.join("wayland-2.sock");
        fs::write(&second_sock, b"").unwrap();
        let env3 = SocketDiscoveryEnv {
            cli_socket: None,
            gwm_socket: None,
            xdg_runtime_dir: Some(root.clone()),
            wayland_display: Some(String::from("wayland-1")),
        };
        assert_eq!(discover_socket(&env3).unwrap(), wayland_sock);

        // 4a. Multiple sockets without matching WAYLAND_DISPLAY returns an ambiguity error.
        let env_ambig = SocketDiscoveryEnv {
            cli_socket: None,
            gwm_socket: None,
            xdg_runtime_dir: Some(root.clone()),
            wayland_display: Some(String::from("wayland-9")),
        };
        let err = discover_socket(&env_ambig).unwrap_err();
        assert!(err.to_string().contains("found 2 gwm IPC sockets"));

        // 4b. Sole .sock in $XDG_RUNTIME_DIR/gwm/ is auto-selected.
        fs::remove_file(&second_sock).unwrap();
        let env4 = SocketDiscoveryEnv {
            cli_socket: None,
            gwm_socket: None,
            xdg_runtime_dir: Some(root.clone()),
            wayland_display: None,
        };
        assert_eq!(discover_socket(&env4).unwrap(), wayland_sock);

        // Missing socket returns clear error.
        fs::remove_file(&wayland_sock).unwrap();
        let err_empty = discover_socket(&env4).unwrap_err();
        assert!(err_empty.to_string().contains("no gwm IPC socket found"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn waybar_formatting_escapes_pango_and_tracks_live_events() {
        let dp = sample_output(1, "DP-1", MonitorRole::Primary);
        let win = sample_window(10, "DP-1", 1, WindowMode::Maximized, true);
        let snapshot = StateSnapshot {
            outputs: vec![dp],
            windows: vec![win.clone()],
            focused_window: Some(10),
            has_fullscreen_on_primary: false,
            shaders: ShaderState::default(),
            vrr_mode: VrrMode::Games,
            hdr_mode: HdrMode::Fullscreen,
        };

        let mut state = SubscriberState::from_snapshot(snapshot);
        let initial = state.to_waybar_payload();
        assert_eq!(initial.class, "maximized");
        assert!(initial.text.contains("DP-1"));
        assert!(initial.text.contains("Terminal &lt;gwm&gt; &amp; dev"));
        assert!(initial.text.ends_with("[MAX]"));

        // Snap event updates class and badge.
        let mut snapped = win;
        snapped.mode = WindowMode::Snapped(SnapPreset::DevSplitLeft);
        state.apply_event(&IpcEvent::WindowChanged { window: snapped });
        let after_snap = state.to_waybar_payload();
        assert_eq!(after_snap.class, "snapped");
        assert!(after_snap.text.ends_with("[65L]"));

        // Window closed leaves empty idle state.
        state.apply_event(&IpcEvent::WindowClosed { window_id: 10 });
        let after_close = state.to_waybar_payload();
        assert_eq!(after_close.class, "empty");
        assert_eq!(after_close.text, "gwm · idle");
    }

    #[test]
    fn human_and_json_response_formatting_cover_all_variants() {
        let out = sample_output(1, "DP-1", MonitorRole::Primary);
        let win = sample_window(
            10,
            "DP-1",
            1,
            WindowMode::Floating(LogicalRect::new(100, 100, 1280, 720)),
            true,
        );
        let mem = MemorySnapshot {
            app_id: String::from("discord"),
            output_edid: String::from("9987"),
            mode: PersistedMode::Maximized,
            floating: NormalizedRect::new(0.1, 0.1, 0.8, 0.8),
        };

        let human_out = format_response_output(
            &IpcResponse::Outputs {
                outputs: vec![out.clone()],
            },
            false,
        )
        .unwrap()
        .unwrap();
        assert!(human_out.contains("DP-1"));
        assert!(human_out.contains("GSM5C7C"));

        let json_win = format_response_output(&IpcResponse::Windows { windows: vec![win] }, true)
            .unwrap()
            .unwrap();
        let parsed: IpcResponse = serde_json::from_str(&json_win).unwrap();
        assert!(matches!(parsed, IpcResponse::Windows { .. }));

        let human_mem = format_response_output(&IpcResponse::Memory { entries: vec![mem] }, false)
            .unwrap()
            .unwrap();
        assert!(human_mem.contains("discord"));
        assert!(human_mem.contains("9987"));

        let err = format_response_output(
            &IpcResponse::Error {
                message: String::from("boom"),
            },
            false,
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "boom");
    }

    #[test]
    fn in_repo_reference_config_parses_against_gwm_config_schema() {
        let raw = include_str!("../../../configs/gwm/config.toml");
        let parsed = GwmConfig::from_toml_str(raw).unwrap();
        assert!(parsed.keybindings.len() >= 17);
        assert!(parsed.window_rules.len() >= 4);
        assert_ne!(parsed.commands.terminal, "");
    }

    #[test]
    fn subscribe_streams_initial_and_live_waybar_lines_over_unix_socket() {
        let (mut server, client) = UnixStream::pair().unwrap();
        let dp = sample_output(1, "DP-1", MonitorRole::Primary);
        let win = sample_window(10, "DP-1", 1, WindowMode::Maximized, true);
        let snapshot = StateSnapshot {
            outputs: vec![dp],
            windows: vec![win],
            focused_window: Some(10),
            has_fullscreen_on_primary: false,
            shaders: ShaderState::default(),
            vrr_mode: VrrMode::Games,
            hdr_mode: HdrMode::Fullscreen,
        };

        let close_line = encode_ndjson_line(&IpcEvent::WindowClosed { window_id: 10 }).unwrap();
        server.write_all(close_line.as_bytes()).unwrap();
        drop(server);

        let mut reader = BufReader::new(client);
        let mut output = Vec::new();
        run_subscribe(&mut reader, snapshot, true, false, &mut output).unwrap();

        let text = String::from_utf8(output).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);

        let first: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(first["class"], "maximized");
        assert!(first["text"].as_str().unwrap().ends_with("[MAX]"));

        let second: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(second["class"], "empty");
        assert_eq!(second["text"], "gwm · idle");
    }

    #[test]
    fn output_presence_changed_formats_human_and_updates_subscriber_state() {
        let mut dp = sample_output(1, "DP-1", MonitorRole::Primary);
        let snapshot = StateSnapshot {
            outputs: vec![dp.clone()],
            windows: Vec::new(),
            focused_window: None,
            has_fullscreen_on_primary: false,
            shaders: ShaderState::default(),
            vrr_mode: VrrMode::Games,
            hdr_mode: HdrMode::Fullscreen,
        };
        let mut state = SubscriberState::from_snapshot(snapshot);

        dp.presence = OutputPresence::DpmsParked;
        let parked_event = IpcEvent::OutputPresenceChanged { output: dp.clone() };
        assert_eq!(
            format_event_human(&parked_event),
            "output_presence_changed output=DP-1 presence=dpms_parked"
        );
        state.apply_event(&parked_event);
        assert_eq!(state.outputs.len(), 1);
        assert_eq!(state.outputs[0].presence, OutputPresence::DpmsParked);

        dp.presence = OutputPresence::Active;
        let wake_event = IpcEvent::OutputPresenceChanged { output: dp };
        assert_eq!(
            format_event_human(&wake_event),
            "output_presence_changed output=DP-1 presence=active"
        );
        state.apply_event(&wake_event);
        assert_eq!(state.outputs[0].presence, OutputPresence::Active);
    }

    #[test]
    fn cli_parses_phase_4a_commands_and_window_id_flags() {
        let parsed =
            Cli::try_parse_from(["gwmctl", "move-output", "--window", "42", "secondary"]).unwrap();
        assert_eq!(
            parsed.command.to_ipc_request(),
            IpcRequest::MoveWindowToOutput {
                window_id: 42,
                target: MonitorTarget::Secondary,
            }
        );

        let parsed =
            Cli::try_parse_from(["gwmctl", "snap", "dev-split-right", "--window", "42"]).unwrap();
        assert_eq!(
            parsed.command.to_ipc_request(),
            IpcRequest::SnapWindow {
                window_id: 42,
                preset: SnapPreset::DevSplitRight,
            }
        );

        let parsed = Cli::try_parse_from(["gwmctl", "maximize", "--window", "42"]).unwrap();
        assert_eq!(
            parsed.command.to_ipc_request(),
            IpcRequest::ToggleMaximizeWindow { window_id: 42 }
        );

        let parsed = Cli::try_parse_from(["gwmctl", "minimize", "--window", "42"]).unwrap();
        assert_eq!(
            parsed.command.to_ipc_request(),
            IpcRequest::MinimizeWindow { window_id: 42 }
        );

        let parsed = Cli::try_parse_from(["gwmctl", "switcher-select", "77"]).unwrap();
        assert_eq!(
            parsed.command.to_ipc_request(),
            IpcRequest::SwitcherSelect { window_id: 77 }
        );

        let parsed = Cli::try_parse_from(["gwmctl", "switcher-cancel"]).unwrap();
        assert_eq!(parsed.command.to_ipc_request(), IpcRequest::SwitcherCancel);

        let parsed = Cli::try_parse_from([
            "gwmctl",
            "toggle-overlay",
            "command-palette",
            "--mode",
            "actions",
        ])
        .unwrap();
        assert_eq!(
            parsed.command.to_ipc_request(),
            IpcRequest::ToggleOverlay {
                overlay: OverlayKind::CommandPalette,
                mode: Some(String::from("actions")),
            }
        );

        let parsed = Cli::try_parse_from(["gwmctl", "toggle-overlay", "power_menu"]).unwrap();
        assert_eq!(
            parsed.command.to_ipc_request(),
            IpcRequest::ToggleOverlay {
                overlay: OverlayKind::PowerMenu,
                mode: None,
            }
        );

        let parsed = Cli::try_parse_from([
            "gwmctl",
            "osd",
            "volume",
            "--value",
            "65",
            "--muted=false",
            "--label",
            "Headphones",
        ])
        .unwrap();
        assert_eq!(
            parsed.command.to_ipc_request(),
            IpcRequest::TriggerOsd {
                kind: OsdKind::Volume,
                value: Some(65),
                muted: Some(false),
                label: Some(String::from("Headphones")),
            }
        );

        let parsed = Cli::try_parse_from(["gwmctl", "osd", "mute", "--muted"]).unwrap();
        assert_eq!(
            parsed.command.to_ipc_request(),
            IpcRequest::TriggerOsd {
                kind: OsdKind::Mute,
                value: None,
                muted: Some(true),
                label: None,
            }
        );
    }

    #[test]
    fn phase_4a_events_format_cleanly_for_human_subscribe_output() {
        let win = sample_window(10, "DP-1", 1, WindowMode::Maximized, true);
        let switcher_ev = IpcEvent::SwitcherStateChanged {
            active: true,
            target_output: String::from("DP-1"),
            windows: vec![win],
            selected_index: 0,
        };
        assert_eq!(
            format_event_human(&switcher_ev),
            "switcher_state_changed active=true output=DP-1 windows=1 selected=0"
        );

        let overlay_ev = IpcEvent::OverlayRequested {
            overlay: OverlayKind::CommandPalette,
            mode: Some(String::from("actions")),
            target_output: String::from("DP-1"),
        };
        assert_eq!(
            format_event_human(&overlay_ev),
            "overlay_requested overlay=command_palette mode=actions output=DP-1"
        );

        let osd_ev = IpcEvent::OsdRequested {
            kind: OsdKind::Volume,
            value: Some(80),
            muted: Some(false),
            label: Some(String::from("Master")),
            target_output: String::from("HDMI-A-1"),
        };
        assert_eq!(
            format_event_human(&osd_ev),
            "osd_requested kind=volume value=80 muted=false label=Master output=HDMI-A-1"
        );

        let drag_ev = IpcEvent::DragSnapChanged {
            active: true,
            target_output: String::from("DP-1"),
            pill_visible: true,
            hovered_zone: Some(SnapDropZone::TopRight),
            preview_rect: Some(LogicalRect::new(1280, 0, 1280, 720)),
            pill_rect: LogicalRect::new(1125, 12, 310, 68),
        };
        assert_eq!(
            format_event_human(&drag_ev),
            "drag_snap_changed active=true output=DP-1 pill=true zone=top_right"
        );
    }

    #[test]
    fn cli_parses_all_half_quarter_and_alias_snap_presets() {
        let cases = [
            ("left-half", SnapPreset::HalfLeft),
            ("right-half", SnapPreset::HalfRight),
            ("top-half", SnapPreset::TopHalf),
            ("bottom-half", SnapPreset::BottomHalf),
            ("top-left", SnapPreset::TopLeft),
            ("top-right", SnapPreset::TopRight),
            ("bottom-left", SnapPreset::BottomLeft),
            ("bottom-right", SnapPreset::BottomRight),
            ("left-65", SnapPreset::DevSplitLeft),
            ("right-35", SnapPreset::DevSplitRight),
        ];

        for (arg, expected) in cases {
            let parsed = Cli::try_parse_from(["gwmctl", "snap", arg]).unwrap();
            assert_eq!(
                parsed.command.to_ipc_request(),
                IpcRequest::SnapFocused { preset: expected }
            );
        }
    }

    #[test]
    fn cli_parses_shader_commands_and_executes_toggle_roundtrip() {
        let status = Cli::try_parse_from(["gwmctl", "shader", "status"]).unwrap();
        assert_eq!(status.command.to_ipc_request(), IpcRequest::GetShaderState);

        let srgb_off = Cli::try_parse_from(["gwmctl", "shader", "srgb", "off"]).unwrap();
        assert_eq!(
            srgb_off.command.to_ipc_request(),
            IpcRequest::SetShaderState {
                patch: ShaderPatch {
                    srgb_clamp: Some(false),
                    ..ShaderPatch::default()
                },
            }
        );

        let sharpen_on = Cli::try_parse_from(["gwmctl", "shader", "sharpen", "on"]).unwrap();
        assert_eq!(
            sharpen_on.command.to_ipc_request(),
            IpcRequest::SetShaderState {
                patch: ShaderPatch {
                    ips_sharpen: Some(true),
                    ..ShaderPatch::default()
                },
            }
        );

        let idle_dim_on = Cli::try_parse_from(["gwmctl", "shader", "idle-dim", "on"]).unwrap();
        assert_eq!(
            idle_dim_on.command.to_ipc_request(),
            IpcRequest::SetShaderState {
                patch: ShaderPatch {
                    oled_idle_dim: Some(true),
                    ..ShaderPatch::default()
                },
            }
        );

        // End-to-end `shader sharpen toggle` queries current state then flips it cleanly.
        let (server, client) = UnixStream::pair().unwrap();
        let server_thread = std::thread::spawn(move || {
            let mut srv_reader = BufReader::new(server);
            let mut line = String::new();
            srv_reader.read_line(&mut line).unwrap();
            let first: IpcRequest = decode_ndjson_line(&line).unwrap();
            assert_eq!(first, IpcRequest::GetShaderState);

            let mut current = ShaderState::default();
            let resp1 = encode_ndjson_line(&IpcResponse::ShaderState { shaders: current }).unwrap();
            srv_reader.get_ref().write_all(resp1.as_bytes()).unwrap();

            line.clear();
            srv_reader.read_line(&mut line).unwrap();
            let second: IpcRequest = decode_ndjson_line(&line).unwrap();
            assert_eq!(
                second,
                IpcRequest::SetShaderState {
                    patch: ShaderPatch {
                        ips_sharpen: Some(true),
                        ..ShaderPatch::default()
                    },
                }
            );
            current.ips_sharpen = true;
            let resp2 = encode_ndjson_line(&IpcResponse::ShaderState { shaders: current }).unwrap();
            srv_reader.get_ref().write_all(resp2.as_bytes()).unwrap();
        });

        let toggle_cmd = Cli::try_parse_from(["gwmctl", "shader", "sharpen", "toggle"]).unwrap();
        let mut client_reader = BufReader::new(client);
        let resp = execute_command(&mut client_reader, &toggle_cmd.command).unwrap();
        server_thread.join().unwrap();

        match resp {
            IpcResponse::ShaderState { shaders } => {
                assert!(shaders.ips_sharpen);
                let text = format_shader_state_human(&shaders);
                assert!(text.contains("ips_sharpen=true"));
            }
            other => panic!("expected ShaderState response, got {other:?}"),
        }

        // Format Phase 4B telemetry & shader push events.
        let mut dp = sample_output(1, "DP-1", MonitorRole::Primary);
        dp.direct_scanout_active = true;
        dp.vrr_active = true;
        assert_eq!(
            format_event_human(&IpcEvent::OutputTelemetryChanged { output: dp.clone() }),
            "output_telemetry_changed output=DP-1 ds=true vrr=true"
        );
        assert!(format_outputs_human(&[dp]).contains("[DS] [VRR]"));
        assert_eq!(
            format_event_human(&IpcEvent::ShaderStateChanged {
                shaders: ShaderState::default(),
            }),
            "shader_state_changed srgb=true sharpen=false idle_dim=false"
        );
    }

    #[test]
    fn cli_parses_vrr_commands_and_formats_vrr_responses_and_events() {
        let status = Cli::try_parse_from(["gwmctl", "vrr", "status"]).unwrap();
        assert_eq!(status.command.to_ipc_request(), IpcRequest::GetVrrState);

        let mode_games = Cli::try_parse_from(["gwmctl", "vrr", "mode", "games"]).unwrap();
        assert_eq!(
            mode_games.command.to_ipc_request(),
            IpcRequest::SetVrrMode {
                mode: VrrMode::Games,
            }
        );

        let mode_off = Cli::try_parse_from(["gwmctl", "vrr", "mode", "off"]).unwrap();
        assert_eq!(
            mode_off.command.to_ipc_request(),
            IpcRequest::SetVrrMode { mode: VrrMode::Off }
        );

        let vrr = VrrState {
            mode: VrrMode::Games,
            allow_app_ids: vec![String::from("ferrite"), String::from("mpv")],
            deny_app_ids: Vec::new(),
            dp1_vrr_active: true,
        };
        let human = format_response_output(&IpcResponse::VrrState { vrr: vrr.clone() }, false)
            .unwrap()
            .unwrap();
        assert_eq!(
            human,
            "mode=games dp1_vrr_active=true allow=[ferrite,mpv] deny=[-]"
        );
        assert_eq!(
            format_event_human(&IpcEvent::VrrStateChanged { vrr }),
            "vrr_state_changed mode=games dp1_vrr_active=true"
        );
    }

    #[test]
    fn cli_parses_hdr_commands_and_formats_hdr_responses_and_events() {
        let status = Cli::try_parse_from(["gwmctl", "hdr", "status"]).unwrap();
        assert_eq!(status.command.to_ipc_request(), IpcRequest::GetHdrState);

        let mode_off = Cli::try_parse_from(["gwmctl", "hdr", "mode", "off"]).unwrap();
        assert_eq!(
            mode_off.command.to_ipc_request(),
            IpcRequest::SetHdrState {
                patch: HdrPatch {
                    mode: Some(HdrMode::Off),
                    sdr_white_nits: None,
                },
            }
        );

        let sdr_white = Cli::try_parse_from(["gwmctl", "hdr", "sdr-white", "240"]).unwrap();
        assert_eq!(
            sdr_white.command.to_ipc_request(),
            IpcRequest::SetHdrState {
                patch: HdrPatch {
                    mode: None,
                    sdr_white_nits: Some(240),
                },
            }
        );

        let hdr = HdrState {
            mode: HdrMode::Fullscreen,
            sdr_white_nits: 203,
            max_luminance_nits: 604,
            max_fall_nits: 277,
            dp1_hdr_capable: true,
            dp1_hdr_active: true,
            active_max_cll: Some(1000),
            active_max_fall: Some(400),
        };
        let human = format_response_output(&IpcResponse::HdrState { hdr }, false)
            .unwrap()
            .unwrap();
        assert_eq!(
            human,
            "mode=fullscreen dp1_hdr_capable=true dp1_hdr_active=true sdr_white=203nits peak=604nits fall=277nits active_cll=1000nits active_fall=400nits"
        );
        assert_eq!(
            format_event_human(&IpcEvent::HdrStateChanged { hdr }),
            "hdr_state_changed mode=fullscreen dp1_hdr_capable=true dp1_hdr_active=true sdr_white=203nits"
        );
        assert_eq!(
            format_event_human(&IpcEvent::WindowMenuRequested {
                window_id: 77,
                output: String::from("DP-1"),
                x: 512,
                y: 28,
            }),
            "window_menu_requested id=77 output=DP-1 pos=512,28"
        );
    }

    #[test]
    fn system_bell_event_formats_and_does_not_perturb_subscriber_state() {
        assert_eq!(
            format_event_human(&IpcEvent::SystemBell {
                window_id: Some(42),
            }),
            "system_bell window_id=42"
        );
        assert_eq!(
            format_event_human(&IpcEvent::SystemBell { window_id: None }),
            "system_bell window_id=-"
        );

        let mut state = SubscriberState::from_snapshot(StateSnapshot {
            outputs: Vec::new(),
            windows: vec![sample_window(1, "DP-1", 10, WindowMode::Maximized, true)],
            focused_window: Some(1),
            has_fullscreen_on_primary: false,
            shaders: ShaderState::default(),
            vrr_mode: VrrMode::Games,
            hdr_mode: HdrMode::Fullscreen,
        });
        state.apply_event(&IpcEvent::SystemBell { window_id: Some(1) });
        assert_eq!(state.windows.len(), 1);
        assert_eq!(state.focused_window, Some(1));
    }
}
