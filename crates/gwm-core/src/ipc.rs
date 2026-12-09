//! Pure NDJSON IPC protocol DTOs shared between `gwm` and `gwmctl`.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::color::{HdrMode, HdrPatch, HdrState};
use crate::config::{ShaderConfig, VrrConfig, VrrMode};
use crate::error::CoreError;
use crate::geometry::{LogicalRect, NormalizedRect, SnapPreset};
use crate::ids::{MonitorRole, OutputId, OutputPresence, WindowId};
use crate::memory::{PersistedMode, WindowMemoryEntry};
use crate::snap::SnapDropZone;
use crate::topology::{OutputRecord, Topology};
use crate::window::{WindowMode, WindowRecord};

/// Target monitor selector for IPC window-movement and DPMS commands.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MonitorTarget {
    /// Primary display (`DP-1`).
    Primary,
    /// Secondary display (`HDMI-A-1`).
    Secondary,
    /// The other display relative to the window's current output.
    Other,
}

/// Display power-management action for [`IpcRequest::SetDpms`].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DpmsAction {
    /// Park target output(s) into DPMS sleep without altering window geometry.
    Off,
    /// Wake target output(s) from DPMS sleep and restore active scanout.
    On,
    /// Toggle DPMS state on target output(s).
    Toggle,
}

/// Interactive desktop overlay surface managed by the shell (e.g. Quickshell).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayKind {
    /// Unified command palette / launcher / window switcher HUD (`Super+Space`).
    #[serde(alias = "command-palette")]
    CommandPalette,
    /// Clipboard history picker (`Super+V`).
    Clipboard,
    /// Power / session action menu (`Super+Shift+E`).
    #[serde(alias = "power-menu")]
    PowerMenu,
    /// Quick control center drawer (audio, network, display controls).
    #[serde(alias = "control-center")]
    ControlCenter,
    /// Notification history & dashboard drawer.
    #[serde(alias = "notification-center")]
    NotificationCenter,
}

/// Ephemeral on-screen display (OSD) pill category.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OsdKind {
    /// Audio volume level change.
    Volume,
    /// Audio mute state toggle.
    Mute,
    /// Media playback state / track notification.
    Media,
}

/// Serializable snapshot of a configured output in [`Topology`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct OutputSnapshot {
    /// Generational handle encoded via [`OutputId::to_raw`].
    pub id: u64,
    /// Asymmetric UX role (`primary` or `secondary`).
    pub role: MonitorRole,
    /// DRM connector name (e.g. `"DP-1"`, `"HDMI-A-1"`).
    pub connector: String,
    /// Stable `EDID` identifier (e.g. `"GSM5C7C"`, `"9987"`).
    pub edid_id: String,
    /// Full logical bounds of the output.
    pub logical_bounds: LogicalRect,
    /// Active usable work-area bounds after subtracting layer-shell exclusive zones.
    pub usable_bounds: LogicalRect,
    /// Target refresh rate in millihertz.
    pub refresh_mhz: u32,
    /// Current power / connection presence state.
    pub presence: OutputPresence,
    /// `true` when this output is currently presenting via zero-copy DRM primary-plane direct scanout.
    #[serde(default)]
    pub direct_scanout_active: bool,
    /// `true` when DRM Variable Refresh Rate (`VRR_ENABLED`) is currently active on this output.
    #[serde(default)]
    pub vrr_active: bool,
    /// `true` when native hardware HDR10 (`Colorspace=BT2020_RGB` + `HDR_OUTPUT_METADATA`) is
    /// currently active on this output.
    #[serde(default)]
    pub hdr_active: bool,
}

impl OutputSnapshot {
    /// Builds an [`OutputSnapshot`] from a live [`OutputRecord`].
    #[must_use]
    pub fn from_record(id: OutputId, record: &OutputRecord) -> Self {
        Self {
            id: id.to_raw(),
            role: record.spec.role,
            connector: record.spec.connector.clone(),
            edid_id: record.spec.edid_id.clone(),
            logical_bounds: record.spec.logical_bounds,
            usable_bounds: record.usable_bounds,
            refresh_mhz: record.spec.refresh_mhz,
            presence: record.presence,
            direct_scanout_active: false,
            vrr_active: false,
            hdr_active: false,
        }
    }

    /// Attaches live DRM scanout & VRR telemetry flags to this [`OutputSnapshot`].
    #[must_use]
    pub const fn with_telemetry(mut self, direct_scanout_active: bool, vrr_active: bool) -> Self {
        self.direct_scanout_active = direct_scanout_active;
        self.vrr_active = vrr_active;
        self
    }

    /// Attaches live DRM HDR10 telemetry flag to this [`OutputSnapshot`].
    #[must_use]
    pub const fn with_hdr_active(mut self, hdr_active: bool) -> Self {
        self.hdr_active = hdr_active;
        self
    }
}

/// Serializable snapshot of a managed window in [`crate::WindowArena`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct WindowSnapshot {
    /// Generational handle encoded via [`WindowId::to_raw`].
    pub id: u64,
    /// Wayland `xdg_toplevel` `app_id`, if set.
    pub app_id: Option<String>,
    /// Current window title, if set.
    pub title: Option<String>,
    /// Generational handle of the owning output encoded via [`OutputId::to_raw`].
    pub output_id: u64,
    /// Connector name of the owning output (e.g. `"DP-1"`, `"HDMI-A-1"`).
    pub output_connector: String,
    /// Active presentation mode.
    pub mode: WindowMode,
    /// Current effective logical rectangle on the owning output.
    pub effective_rect: LogicalRect,
    /// Preserved floating rectangle.
    pub floating_rect: LogicalRect,
    /// `true` if this window currently holds focus.
    pub focused: bool,
    /// `true` if this window is a transient or fixed-size dialog.
    pub is_dialog: bool,
    /// `true` if this window is currently minimized (hidden until restored/focused).
    #[serde(default)]
    pub minimized: bool,
    /// `true` if this window is requesting user attention / urgency.
    #[serde(default)]
    pub urgent: bool,
    /// Optional `xdg-toplevel-icon-v1` icon name supplied by the client (useful for AppImages/PWAs).
    #[serde(default)]
    pub icon_name: Option<String>,
}

impl WindowSnapshot {
    /// Builds a [`WindowSnapshot`] from a live [`WindowRecord`] and [`Topology`].
    #[must_use]
    pub fn from_record(
        id: WindowId,
        record: &WindowRecord,
        topology: &Topology,
        focused: bool,
        split_gap_px: i32,
    ) -> Self {
        let (output_connector, effective_rect) = topology.get(record.output).map_or_else(
            || (String::from("unknown"), record.floating_rect),
            |out| {
                (
                    out.spec.connector.clone(),
                    record.effective_rect_on(out, split_gap_px),
                )
            },
        );
        Self {
            id: id.to_raw(),
            app_id: record.app_id.clone(),
            title: record.title.clone(),
            output_id: record.output.to_raw(),
            output_connector,
            mode: record.mode,
            effective_rect,
            floating_rect: record.floating_rect,
            focused,
            is_dialog: record.is_dialog,
            minimized: record.minimized,
            urgent: record.urgent,
            icon_name: None,
        }
    }

    /// Attaches a client-provided `xdg-toplevel-icon-v1` icon name to this [`WindowSnapshot`].
    #[must_use]
    pub fn with_icon_name(mut self, icon_name: Option<String>) -> Self {
        self.icon_name = icon_name;
        self
    }
}

/// Serializable snapshot of a single persisted entry in [`crate::WindowMemoryStore`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MemorySnapshot {
    /// Wayland `app_id` key.
    pub app_id: String,
    /// Target output `EDID` identifier.
    pub output_edid: String,
    /// Persisted presentation mode.
    pub mode: PersistedMode,
    /// Normalized floating bounds relative to output `usable_bounds`.
    pub floating: NormalizedRect,
}

impl MemorySnapshot {
    /// Builds a [`MemorySnapshot`] from a stored `(app_id, WindowMemoryEntry)`.
    #[must_use]
    pub fn from_entry(app_id: impl Into<String>, entry: &WindowMemoryEntry) -> Self {
        Self {
            app_id: app_id.into(),
            output_edid: entry.output_edid.clone(),
            mode: entry.mode,
            floating: entry.floating,
        }
    }
}

/// Live runtime state of per-output GLES shaders and OLED idle dimming.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShaderState {
    /// Whether `DP-1` sRGB gamut clamp is enabled (automatically bypassed on fullscreen direct scanout).
    pub srgb_clamp: bool,
    /// Whether `DP-1` OLED idle dimming is enabled.
    pub oled_idle_dim: bool,
    /// Inactivity timeout in seconds before OLED idle dimming activates.
    pub oled_idle_timeout_secs: u32,
    /// Target brightness multiplier when OLED idle dimming is active (`0.2..=1.0`).
    pub oled_dim_factor: f32,
    /// Whether `HDMI-A-1` subtle CAS sharpening is enabled.
    pub ips_sharpen: bool,
    /// Strength of the `HDMI-A-1` CAS sharpening filter (`0.0..=1.0`).
    pub ips_sharpen_strength: f32,
    /// Current real-time `DP-1` brightness multiplier (`1.0` active, approaches `oled_dim_factor` when idle-dimmed).
    pub dp1_dim_current: f32,
}

impl Default for ShaderState {
    fn default() -> Self {
        Self::from_config(&ShaderConfig::default())
    }
}

impl ShaderState {
    /// Constructs a live [`ShaderState`] initialized from a [`ShaderConfig`].
    #[must_use]
    pub fn from_config(cfg: &ShaderConfig) -> Self {
        Self {
            srgb_clamp: cfg.srgb_clamp,
            oled_idle_dim: cfg.oled_idle_dim,
            oled_idle_timeout_secs: cfg.oled_idle_timeout_secs,
            oled_dim_factor: cfg.clamped_oled_dim_factor(),
            ips_sharpen: cfg.ips_sharpen,
            ips_sharpen_strength: cfg.clamped_ips_sharpen_strength(),
            dp1_dim_current: 1.0,
        }
    }

    /// Applies any `Some(...)` fields from `patch`, clamping float parameters into valid ranges.
    ///
    /// Returns `true` if any field changed.
    pub fn apply_patch(&mut self, patch: &ShaderPatch) -> bool {
        let mut changed = false;
        if let Some(v) = patch.srgb_clamp
            && self.srgb_clamp != v
        {
            self.srgb_clamp = v;
            changed = true;
        }
        if let Some(v) = patch.oled_idle_dim
            && self.oled_idle_dim != v
        {
            self.oled_idle_dim = v;
            if !v {
                self.dp1_dim_current = 1.0;
            }
            changed = true;
        }
        if let Some(v) = patch.oled_idle_timeout_secs
            && self.oled_idle_timeout_secs != v
        {
            self.oled_idle_timeout_secs = v;
            changed = true;
        }
        if let Some(v) = patch.oled_dim_factor
            && v.is_finite()
        {
            let clamped = v.clamp(0.2, 1.0);
            if (self.oled_dim_factor - clamped).abs() > f32::EPSILON {
                self.oled_dim_factor = clamped;
                changed = true;
            }
        }
        if let Some(v) = patch.ips_sharpen
            && self.ips_sharpen != v
        {
            self.ips_sharpen = v;
            changed = true;
        }
        if let Some(v) = patch.ips_sharpen_strength
            && v.is_finite()
        {
            let clamped = v.clamp(0.0, 1.0);
            if (self.ips_sharpen_strength - clamped).abs() > f32::EPSILON {
                self.ips_sharpen_strength = clamped;
                changed = true;
            }
        }
        changed
    }
}

/// Partial update payload for [`IpcRequest::SetShaderState`].
///
/// Any `None` field leaves the corresponding live shader setting unchanged.
#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShaderPatch {
    /// Optional new `srgb_clamp` setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub srgb_clamp: Option<bool>,
    /// Optional new `oled_idle_dim` setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oled_idle_dim: Option<bool>,
    /// Optional new `oled_idle_timeout_secs` setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oled_idle_timeout_secs: Option<u32>,
    /// Optional new `oled_dim_factor` setting (`0.2..=1.0`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oled_dim_factor: Option<f32>,
    /// Optional new `ips_sharpen` setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ips_sharpen: Option<bool>,
    /// Optional new `ips_sharpen_strength` setting (`0.0..=1.0`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ips_sharpen_strength: Option<f32>,
}

/// Live runtime state of `DP-1` WOLED Variable Refresh Rate policy & allowlist.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VrrState {
    /// Active VRR policy (`"games"` default, `"fullscreen"`, or `"off"`).
    pub mode: VrrMode,
    /// Case-insensitive exact/prefix `app_id` allowlist entries active under [`VrrMode::Games`].
    pub allow_app_ids: Vec<String>,
    /// Case-insensitive exact/prefix `app_id` denylist entries active under [`VrrMode::Games`].
    pub deny_app_ids: Vec<String>,
    /// `true` when DRM `VRR_ENABLED` is currently active on `DP-1`.
    pub dp1_vrr_active: bool,
}

impl VrrState {
    /// Constructs a [`VrrState`] snapshot from live [`VrrConfig`] and `DP-1` VRR telemetry.
    #[must_use]
    pub fn from_config(cfg: &VrrConfig, dp1_vrr_active: bool) -> Self {
        Self {
            mode: cfg.mode,
            allow_app_ids: cfg.allow_app_ids.clone(),
            deny_app_ids: cfg.deny_app_ids.clone(),
            dp1_vrr_active,
        }
    }
}

/// Point-in-time compositor state snapshot returned when a client subscribes to events.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StateSnapshot {
    /// All configured outputs.
    pub outputs: Vec<OutputSnapshot>,
    /// All managed windows.
    pub windows: Vec<WindowSnapshot>,
    /// Currently focused window handle (`WindowId::to_raw`), if any.
    pub focused_window: Option<u64>,
    /// `true` when any managed window on the primary output (`DP-1`) is in
    /// [`WindowMode::Fullscreen`].
    ///
    /// Used by the shell for gaming-guard OSD routing (`HDMI-A-1` instead of `DP-1`).
    #[serde(default)]
    pub has_fullscreen_on_primary: bool,
    /// Current per-output GLES shader & OLED idle dimming state.
    #[serde(default)]
    pub shaders: ShaderState,
    /// Active `DP-1` VRR policy mode (`"games"`, `"fullscreen"`, or `"off"`).
    #[serde(default)]
    pub vrr_mode: VrrMode,
    /// Active `DP-1` Auto-HDR10 policy mode (`"fullscreen"` or `"off"`).
    #[serde(default)]
    pub hdr_mode: HdrMode,
}

/// Client-to-compositor `NDJSON` request payload.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum IpcRequest {
    /// Query all configured outputs (`gwmctl outputs`).
    GetOutputs,
    /// Query all managed windows (`gwmctl windows`).
    GetWindows,
    /// Focus a specific managed window (`gwmctl focus <id>`).
    FocusWindow {
        /// Target window ID encoded via [`WindowId::to_raw`].
        window_id: u64,
    },
    /// Request a window to close (`gwmctl close [id]`; `None` closes focused window).
    CloseWindow {
        /// Optional window ID; closes the focused window when omitted.
        #[serde(default)]
        window_id: Option<u64>,
    },
    /// Swap all windows between primary and secondary outputs (`gwmctl swap-outputs`).
    SwapOutputs,
    /// Move the focused window to `target` output (`gwmctl move-output <primary|secondary|other>`).
    MoveFocusedToOutput {
        /// Destination monitor target.
        target: MonitorTarget,
    },
    /// Move a specific window by ID to `target` output (`gwmctl move-output --window <id> <target>`).
    MoveWindowToOutput {
        /// Target window ID encoded via [`WindowId::to_raw`].
        window_id: u64,
        /// Destination monitor target.
        target: MonitorTarget,
    },
    /// Snap the focused window to `preset` (`gwmctl snap <preset>`).
    SnapFocused {
        /// Snap preset to apply.
        preset: SnapPreset,
    },
    /// Snap a specific window by ID to `preset` (`gwmctl snap --window <id> <preset>`).
    SnapWindow {
        /// Target window ID encoded via [`WindowId::to_raw`].
        window_id: u64,
        /// Snap preset to apply.
        preset: SnapPreset,
    },
    /// Toggle maximized state on the focused window (`gwmctl maximize`).
    ToggleMaximize,
    /// Toggle maximized state on a specific window by ID (`gwmctl maximize --window <id>`).
    ToggleMaximizeWindow {
        /// Target window ID encoded via [`WindowId::to_raw`].
        window_id: u64,
    },
    /// Minimize a specific window by ID (`gwmctl minimize --window <id>`).
    MinimizeWindow {
        /// Target window ID encoded via [`WindowId::to_raw`].
        window_id: u64,
    },
    /// Toggle fullscreen state on the focused window (`gwmctl fullscreen`).
    ToggleFullscreen,
    /// Select and commit a window in the active Alt+Tab switcher (`gwmctl switcher-select <id>`).
    SwitcherSelect {
        /// Target window ID encoded via [`WindowId::to_raw`].
        window_id: u64,
    },
    /// Cancel the active Alt+Tab switcher and restore focus to origin (`gwmctl switcher-cancel`).
    SwitcherCancel,
    /// Request the shell to toggle an interactive overlay (`gwmctl toggle-overlay <overlay>`).
    ToggleOverlay {
        /// Overlay surface to toggle.
        overlay: OverlayKind,
        /// Optional initial mode/tab (e.g. `"actions"`, `"clipboard"`).
        #[serde(default)]
        mode: Option<String>,
    },
    /// Trigger an ephemeral volume, mute, or media OSD pill (`gwmctl osd <kind>`).
    TriggerOsd {
        /// OSD category.
        kind: OsdKind,
        /// Optional percentage level (`0..=100`).
        #[serde(default)]
        value: Option<u8>,
        /// Optional muted state indicator.
        #[serde(default)]
        muted: Option<bool>,
        /// Optional label (e.g. audio sink or media title).
        #[serde(default)]
        label: Option<String>,
    },
    /// List all remembered window memory entries (`gwmctl memory list`).
    GetMemory,
    /// Remove an `app_id` entry from window memory (`gwmctl memory forget <app_id>`).
    ForgetMemory {
        /// Application identifier to forget.
        app_id: String,
    },
    /// Query current per-output GLES shader state (`gwmctl shader status`).
    GetShaderState,
    /// Partially update live per-output GLES shader state (`gwmctl shader <name> <on|off|toggle>`).
    SetShaderState {
        /// Partial update fields flattened directly onto the JSON request object.
        #[serde(flatten)]
        patch: ShaderPatch,
    },
    /// Query current `DP-1` VRR policy and allowlist state (`gwmctl vrr status`).
    GetVrrState,
    /// Update live `DP-1` VRR policy mode (`gwmctl vrr mode <games|fullscreen|off>`).
    SetVrrMode {
        /// New VRR activation policy.
        mode: VrrMode,
    },
    /// Query current `DP-1` Fullscreen Auto-HDR10 policy & hardware state (`gwmctl hdr status`).
    GetHdrState,
    /// Partially update live `DP-1` Fullscreen Auto-HDR10 settings (`gwmctl hdr mode|sdr-white`).
    SetHdrState {
        /// Partial update fields flattened directly onto the JSON request object.
        #[serde(flatten)]
        patch: HdrPatch,
    },
    /// Live-reload `config.toml` (`gwmctl reload`).
    ReloadConfig,
    /// Control display power state (`gwmctl dpms <off|on|toggle> [primary|secondary]`).
    SetDpms {
        /// DPMS action to perform (`off`, `on`, or `toggle`).
        action: DpmsAction,
        /// Optional monitor target (`None` applies to all outputs).
        #[serde(default)]
        target: Option<MonitorTarget>,
    },
    /// Manually lock the session by spawning `commands.lock` (`gwmctl lock`).
    ///
    /// Strictly manual-only: never triggered automatically by any idle timeout or suspend.
    LockScreen,
    /// Request clean compositor exit (`gwmctl quit`).
    Quit,
    /// Upgrade the connection to a live push-event stream (`gwmctl subscribe [--waybar]`).
    Subscribe,
}

/// Compositor-to-client `NDJSON` response payload.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum IpcResponse {
    /// Command executed successfully with no additional payload.
    Ok,
    /// Response to [`IpcRequest::GetOutputs`].
    Outputs {
        /// Snapshot of all configured outputs.
        outputs: Vec<OutputSnapshot>,
    },
    /// Response to [`IpcRequest::GetWindows`].
    Windows {
        /// Snapshot of all managed windows.
        windows: Vec<WindowSnapshot>,
    },
    /// Response to [`IpcRequest::GetMemory`].
    Memory {
        /// Snapshot of all persisted memory entries.
        entries: Vec<MemorySnapshot>,
    },
    /// Response to [`IpcRequest::GetShaderState`] and [`IpcRequest::SetShaderState`].
    ShaderState {
        /// Current live per-output GLES shader state.
        shaders: ShaderState,
    },
    /// Response to [`IpcRequest::GetVrrState`] and [`IpcRequest::SetVrrMode`].
    VrrState {
        /// Current live `DP-1` VRR policy, allowlist, and hardware active status.
        vrr: VrrState,
    },
    /// Response to [`IpcRequest::GetHdrState`] and [`IpcRequest::SetHdrState`].
    HdrState {
        /// Current live `DP-1` Fullscreen Auto-HDR10 policy and hardware status.
        hdr: HdrState,
    },
    /// Initial acknowledgement for [`IpcRequest::Subscribe`], carrying current state.
    ///
    /// Subsequent lines on the same stream are encoded [`IpcEvent`] objects.
    Subscribed {
        /// Initial compositor state snapshot for immediate rendering (e.g. `Waybar`).
        snapshot: StateSnapshot,
    },
    /// Command failed with a human-readable error description.
    Error {
        /// Failure message.
        message: String,
    },
}

/// Compositor push events streamed as `NDJSON` lines after [`IpcRequest::Subscribe`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum IpcEvent {
    /// Keyboard / window focus changed (`None` when no managed window is focused).
    FocusChanged {
        /// Newly focused window snapshot, or `None`.
        window: Option<WindowSnapshot>,
    },
    /// A new managed window was mapped.
    WindowOpened {
        /// Snapshot of the newly opened window.
        window: WindowSnapshot,
    },
    /// A managed window was closed / unmapped.
    WindowClosed {
        /// Closed window ID (`WindowId::to_raw`).
        window_id: u64,
    },
    /// An existing window's mode, output, geometry, or title changed.
    WindowChanged {
        /// Updated window snapshot.
        window: WindowSnapshot,
    },
    /// All windows were swapped between primary and secondary outputs.
    OutputsSwapped,
    /// An output's `usable_bounds` changed (e.g. layer-shell bar mapped or unmapped).
    OutputUsableBoundsChanged {
        /// Updated output snapshot.
        output: OutputSnapshot,
    },
    /// An output's power or link presence changed (e.g. DPMS sleep/wake or hotplug).
    OutputPresenceChanged {
        /// Updated output snapshot with its new [`OutputPresence`].
        output: OutputSnapshot,
    },
    /// An output's live DRM scanout or VRR telemetry changed (`direct_scanout_active` / `vrr_active`).
    OutputTelemetryChanged {
        /// Updated output snapshot carrying the new scanout & VRR telemetry flags.
        output: OutputSnapshot,
    },
    /// Per-output GLES shader or OLED idle-dim state changed.
    ShaderStateChanged {
        /// Updated live shader state.
        shaders: ShaderState,
    },
    /// `DP-1` VRR policy or allowlist state changed.
    VrrStateChanged {
        /// Updated live VRR state.
        vrr: VrrState,
    },
    /// `DP-1` Fullscreen Auto-HDR10 policy or hardware active state changed.
    HdrStateChanged {
        /// Updated live HDR10 state.
        hdr: HdrState,
    },
    /// `config.toml` was reloaded live.
    ConfigReloaded,
    /// Hold-`Alt` window switcher state changed (opened, stepped, window removed, or closed).
    SwitcherStateChanged {
        /// `true` while the switcher overlay should be visible.
        active: bool,
        /// Target output connector name (e.g. `"DP-1"`, `"HDMI-A-1"`).
        target_output: String,
        /// Frozen MRU window snapshots to render (`[0]` = most recent).
        #[serde(default)]
        windows: Vec<WindowSnapshot>,
        /// Currently highlighted index into `windows`.
        #[serde(default)]
        selected_index: usize,
    },
    /// Compositor requested the desktop shell to toggle an interactive overlay.
    OverlayRequested {
        /// Target overlay surface.
        overlay: OverlayKind,
        /// Optional initial mode/tab (e.g. `"actions"`, `"clipboard"`).
        #[serde(default)]
        mode: Option<String>,
        /// Target output connector name (e.g. `"DP-1"`).
        target_output: String,
    },
    /// Compositor requested an ephemeral volume, mute, or media OSD pill.
    OsdRequested {
        /// OSD category.
        kind: OsdKind,
        /// Optional percentage value (`0..=100`).
        #[serde(default)]
        value: Option<u8>,
        /// Optional muted state indicator.
        #[serde(default)]
        muted: Option<bool>,
        /// Optional label (e.g. audio sink or media title).
        #[serde(default)]
        label: Option<String>,
        /// Gaming-guarded output connector name (`"HDMI-A-1"` when primary is fullscreen, else `"DP-1"`).
        target_output: String,
    },
    /// Live window drag-snap state changed (edge hover, top-center Snap Layouts pill, or drag end).
    DragSnapChanged {
        /// `true` while an interactive window drag is active.
        active: bool,
        /// Target output connector name currently under the dragged pointer (e.g. `"DP-1"`).
        target_output: String,
        /// `true` when the top-center Snap Layouts pill should be visible.
        #[serde(default)]
        pill_visible: bool,
        /// Currently hovered drop zone from either the pill or a screen edge, if any.
        #[serde(default)]
        hovered_zone: Option<SnapDropZone>,
        /// Output-local preview rectangle (`{x, y, w, h}`) for `hovered_zone`, if any.
        #[serde(default)]
        preview_rect: Option<LogicalRect>,
        /// Output-local bounding rectangle (`{x, y, w, h}`) of the top-center Snap Layouts pill.
        pill_rect: LogicalRect,
    },
    /// Compositor or client (`xdg_toplevel::show_window_menu` / SSD titlebar right-click)
    /// requested a window context menu at output-local logical coordinates `(x, y)`.
    WindowMenuRequested {
        /// Target window ID (`WindowId::to_raw`).
        window_id: u64,
        /// Target output connector name (e.g. `"DP-1"`, `"HDMI-A-1"`).
        output: String,
        /// Output-local logical X coordinate where the context menu should open.
        x: i32,
        /// Output-local logical Y coordinate where the context menu should open.
        y: i32,
    },
    /// A Wayland client rang the system bell via `xdg-system-bell-v1`.
    SystemBell {
        /// Owning managed window handle (`WindowId::to_raw`), if the bell targeted a mapped window.
        #[serde(default)]
        window_id: Option<u64>,
    },
}

/// Encodes any IPC DTO as a compact single-line `NDJSON` frame terminated by `'\n'`.
pub fn encode_ndjson_line<T: Serialize>(value: &T) -> Result<String, CoreError> {
    let mut line =
        serde_json::to_string(value).map_err(|err| CoreError::JsonCodec(err.to_string()))?;
    line.push('\n');
    Ok(line)
}

/// Decodes a single `NDJSON` line into an IPC DTO.
pub fn decode_ndjson_line<T: DeserializeOwned>(line: &str) -> Result<T, CoreError> {
    serde_json::from_str(line.trim()).map_err(|err| CoreError::JsonCodec(err.to_string()))
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
mod tests {
    use super::*;
    use crate::window::WindowArena;

    #[test]
    fn all_ipc_requests_roundtrip_ndjson() {
        let requests = [
            IpcRequest::GetOutputs,
            IpcRequest::GetWindows,
            IpcRequest::FocusWindow { window_id: 42 },
            IpcRequest::CloseWindow { window_id: None },
            IpcRequest::CloseWindow {
                window_id: Some(42),
            },
            IpcRequest::SwapOutputs,
            IpcRequest::MoveFocusedToOutput {
                target: MonitorTarget::Other,
            },
            IpcRequest::MoveFocusedToOutput {
                target: MonitorTarget::Primary,
            },
            IpcRequest::MoveFocusedToOutput {
                target: MonitorTarget::Secondary,
            },
            IpcRequest::MoveWindowToOutput {
                window_id: 42,
                target: MonitorTarget::Secondary,
            },
            IpcRequest::SnapFocused {
                preset: SnapPreset::DevSplitLeft,
            },
            IpcRequest::SnapWindow {
                window_id: 42,
                preset: SnapPreset::DevSplitRight,
            },
            IpcRequest::ToggleMaximize,
            IpcRequest::ToggleMaximizeWindow { window_id: 42 },
            IpcRequest::MinimizeWindow { window_id: 42 },
            IpcRequest::ToggleFullscreen,
            IpcRequest::SwitcherSelect { window_id: 42 },
            IpcRequest::SwitcherCancel,
            IpcRequest::GetMemory,
            IpcRequest::ForgetMemory {
                app_id: String::from("discord"),
            },
            IpcRequest::ReloadConfig,
            IpcRequest::SetDpms {
                action: DpmsAction::Off,
                target: None,
            },
            IpcRequest::SetDpms {
                action: DpmsAction::On,
                target: Some(MonitorTarget::Primary),
            },
            IpcRequest::SetDpms {
                action: DpmsAction::Toggle,
                target: Some(MonitorTarget::Secondary),
            },
            IpcRequest::Quit,
            IpcRequest::Subscribe,
        ];

        for req in &requests {
            let line = encode_ndjson_line(req).unwrap();
            assert!(line.ends_with('\n'));
            assert_eq!(line.matches('\n').count(), 1);
            let decoded: IpcRequest = decode_ndjson_line(&line).unwrap();
            assert_eq!(&decoded, req);
        }

        // Omitted optional `target` deserializes as `None`.
        let minimal_dpms: IpcRequest =
            decode_ndjson_line(r#"{"op":"set_dpms","action":"off"}"#).unwrap();
        assert_eq!(
            minimal_dpms,
            IpcRequest::SetDpms {
                action: DpmsAction::Off,
                target: None,
            }
        );
    }

    #[test]
    fn phase_4a_overlay_and_osd_requests_roundtrip_ndjson() {
        let requests = [
            IpcRequest::ToggleOverlay {
                overlay: OverlayKind::CommandPalette,
                mode: None,
            },
            IpcRequest::ToggleOverlay {
                overlay: OverlayKind::CommandPalette,
                mode: Some(String::from("actions")),
            },
            IpcRequest::ToggleOverlay {
                overlay: OverlayKind::Clipboard,
                mode: None,
            },
            IpcRequest::ToggleOverlay {
                overlay: OverlayKind::PowerMenu,
                mode: None,
            },
            IpcRequest::ToggleOverlay {
                overlay: OverlayKind::ControlCenter,
                mode: None,
            },
            IpcRequest::ToggleOverlay {
                overlay: OverlayKind::NotificationCenter,
                mode: None,
            },
            IpcRequest::TriggerOsd {
                kind: OsdKind::Volume,
                value: Some(72),
                muted: Some(false),
                label: Some(String::from("Speakers")),
            },
            IpcRequest::TriggerOsd {
                kind: OsdKind::Mute,
                value: None,
                muted: Some(true),
                label: None,
            },
            IpcRequest::TriggerOsd {
                kind: OsdKind::Media,
                value: None,
                muted: None,
                label: Some(String::from("Playing — Artist")),
            },
        ];

        for req in &requests {
            let line = encode_ndjson_line(req).unwrap();
            let decoded: IpcRequest = decode_ndjson_line(&line).unwrap();
            assert_eq!(&decoded, req);
        }

        let minimal_overlay: IpcRequest =
            decode_ndjson_line(r#"{"op":"toggle_overlay","overlay":"clipboard"}"#).unwrap();
        assert_eq!(
            minimal_overlay,
            IpcRequest::ToggleOverlay {
                overlay: OverlayKind::Clipboard,
                mode: None,
            }
        );

        let minimal_osd: IpcRequest =
            decode_ndjson_line(r#"{"op":"trigger_osd","kind":"mute"}"#).unwrap();
        assert_eq!(
            minimal_osd,
            IpcRequest::TriggerOsd {
                kind: OsdKind::Mute,
                value: None,
                muted: None,
                label: None,
            }
        );
    }

    #[test]
    fn ipc_responses_and_events_roundtrip_with_live_snapshots() {
        let mut topo = Topology::hardware_default();
        let (dp_id, _) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let (hdmi_id, _) = topo.output_by_role(MonitorRole::Secondary).unwrap();
        topo.set_usable_bounds(hdmi_id, LogicalRect::new(2560, 212, 1920, 1048))
            .unwrap();

        let mut arena = WindowArena::new();
        let rect = LogicalRect::new(256, 144, 1280, 720);
        let win_id = arena.insert(WindowRecord {
            app_id: Some(String::from("foot")),
            title: Some(String::from("Terminal")),
            output: dp_id,
            mode: WindowMode::Floating(rect),
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });

        let out_snap = OutputSnapshot::from_record(hdmi_id, topo.get(hdmi_id).unwrap());
        assert_eq!(
            out_snap.usable_bounds,
            LogicalRect::new(2560, 212, 1920, 1048)
        );
        assert_eq!(
            out_snap.logical_bounds,
            LogicalRect::new(2560, 180, 1920, 1080)
        );

        let win_snap =
            WindowSnapshot::from_record(win_id, arena.get(win_id).unwrap(), &topo, true, 1);
        assert_eq!(win_snap.id, win_id.to_raw());
        assert_eq!(win_snap.output_connector, "DP-1");
        assert!(win_snap.focused);

        let mem_snap = MemorySnapshot::from_entry(
            "foot",
            &WindowMemoryEntry {
                output_edid: String::from("GSM5C7C"),
                mode: PersistedMode::Floating,
                floating: NormalizedRect::new(0.1, 0.1, 0.5, 0.5),
            },
        );

        let responses = [
            IpcResponse::Ok,
            IpcResponse::Outputs {
                outputs: vec![out_snap.clone()],
            },
            IpcResponse::Windows {
                windows: vec![win_snap.clone()],
            },
            IpcResponse::Memory {
                entries: vec![mem_snap],
            },
            IpcResponse::Subscribed {
                snapshot: StateSnapshot {
                    outputs: vec![out_snap.clone()],
                    windows: vec![win_snap.clone()],
                    focused_window: Some(win_id.to_raw()),
                    has_fullscreen_on_primary: true,
                    shaders: ShaderState::default(),
                    vrr_mode: VrrMode::Games,
                    hdr_mode: HdrMode::Fullscreen,
                },
            },
            IpcResponse::Error {
                message: String::from("unknown window"),
            },
        ];

        for resp in &responses {
            let line = encode_ndjson_line(resp).unwrap();
            let decoded: IpcResponse = decode_ndjson_line(&line).unwrap();
            assert_eq!(&decoded, resp);
        }

        // Legacy StateSnapshot without `has_fullscreen_on_primary` defaults to `false`.
        let legacy_snapshot: StateSnapshot =
            decode_ndjson_line(r#"{"outputs":[],"windows":[],"focused_window":null}"#).unwrap();
        assert!(!legacy_snapshot.has_fullscreen_on_primary);

        // MinimizeWindow wire tag matches `{"op":"minimize_window","window_id":42}`.
        let min_req: IpcRequest =
            decode_ndjson_line(r#"{"op":"minimize_window","window_id":42}"#).unwrap();
        assert_eq!(min_req, IpcRequest::MinimizeWindow { window_id: 42 });

        let mut parked_out = out_snap.clone();
        parked_out.presence = OutputPresence::DpmsParked;

        let events = [
            IpcEvent::FocusChanged {
                window: Some(win_snap.clone()),
            },
            IpcEvent::FocusChanged { window: None },
            IpcEvent::WindowOpened {
                window: win_snap.clone(),
            },
            IpcEvent::WindowClosed {
                window_id: win_id.to_raw(),
            },
            IpcEvent::WindowChanged { window: win_snap },
            IpcEvent::OutputsSwapped,
            IpcEvent::OutputUsableBoundsChanged { output: out_snap },
            IpcEvent::OutputPresenceChanged { output: parked_out },
            IpcEvent::ConfigReloaded,
        ];

        for event in &events {
            let line = encode_ndjson_line(event).unwrap();
            let decoded: IpcEvent = decode_ndjson_line(&line).unwrap();
            assert_eq!(&decoded, event);
        }
    }

    #[test]
    fn phase_4a_events_and_wire_tags_roundtrip_ndjson() {
        let topo = Topology::hardware_default();
        let (dp_id, _) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let mut arena = WindowArena::new();
        let rect = LogicalRect::new(0, 0, 1280, 720);
        let win_id = arena.insert(WindowRecord {
            app_id: Some(String::from("foot")),
            title: Some(String::from("Terminal")),
            output: dp_id,
            mode: WindowMode::Maximized,
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        let win_snap =
            WindowSnapshot::from_record(win_id, arena.get(win_id).unwrap(), &topo, true, 1);

        let events = [
            IpcEvent::SwitcherStateChanged {
                active: true,
                target_output: String::from("DP-1"),
                windows: vec![win_snap],
                selected_index: 0,
            },
            IpcEvent::SwitcherStateChanged {
                active: false,
                target_output: String::from("DP-1"),
                windows: Vec::new(),
                selected_index: 0,
            },
            IpcEvent::OverlayRequested {
                overlay: OverlayKind::CommandPalette,
                mode: Some(String::from("actions")),
                target_output: String::from("DP-1"),
            },
            IpcEvent::OverlayRequested {
                overlay: OverlayKind::PowerMenu,
                mode: None,
                target_output: String::from("DP-1"),
            },
            IpcEvent::OsdRequested {
                kind: OsdKind::Volume,
                value: Some(80),
                muted: Some(false),
                label: Some(String::from("Master")),
                target_output: String::from("HDMI-A-1"),
            },
            IpcEvent::OsdRequested {
                kind: OsdKind::Media,
                value: None,
                muted: None,
                label: Some(String::from("Paused")),
                target_output: String::from("DP-1"),
            },
        ];

        for event in &events {
            let line = encode_ndjson_line(event).unwrap();
            let decoded: IpcEvent = decode_ndjson_line(&line).unwrap();
            assert_eq!(&decoded, event);
        }

        let overlay_json: serde_json::Value = serde_json::from_str(
            &encode_ndjson_line(&IpcEvent::OverlayRequested {
                overlay: OverlayKind::NotificationCenter,
                mode: None,
                target_output: String::from("HDMI-A-1"),
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(overlay_json["event"], "overlay_requested");
        assert_eq!(overlay_json["overlay"], "notification_center");
        assert_eq!(overlay_json["target_output"], "HDMI-A-1");

        let osd_json: serde_json::Value = serde_json::from_str(
            &encode_ndjson_line(&IpcEvent::OsdRequested {
                kind: OsdKind::Mute,
                value: Some(0),
                muted: Some(true),
                label: None,
                target_output: String::from("HDMI-A-1"),
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(osd_json["event"], "osd_requested");
        assert_eq!(osd_json["kind"], "mute");
        assert_eq!(osd_json["muted"], true);
        assert_eq!(osd_json["target_output"], "HDMI-A-1");
    }

    #[test]
    fn drag_snap_changed_event_roundtrip_and_wire_tags() {
        let drag_snap = IpcEvent::DragSnapChanged {
            active: true,
            target_output: String::from("DP-1"),
            pill_visible: true,
            hovered_zone: Some(SnapDropZone::TopRight),
            preview_rect: Some(LogicalRect::new(1280, 0, 1280, 720)),
            pill_rect: LogicalRect::new(1125, 12, 310, 68),
        };
        let drag_line = encode_ndjson_line(&drag_snap).unwrap();
        let drag_decoded: IpcEvent = decode_ndjson_line(&drag_line).unwrap();
        assert_eq!(drag_decoded, drag_snap);
        let drag_json: serde_json::Value = serde_json::from_str(&drag_line).unwrap();
        assert_eq!(drag_json["event"], "drag_snap_changed");
        assert_eq!(drag_json["active"], true);
        assert_eq!(drag_json["target_output"], "DP-1");
        assert_eq!(drag_json["pill_visible"], true);
        assert_eq!(drag_json["hovered_zone"], "top_right");
        assert_eq!(drag_json["preview_rect"]["w"], 1280);
        assert_eq!(drag_json["pill_rect"]["w"], 310);

        let drag_end = IpcEvent::DragSnapChanged {
            active: false,
            target_output: String::from("DP-1"),
            pill_visible: false,
            hovered_zone: None,
            preview_rect: None,
            pill_rect: LogicalRect::new(1125, 12, 310, 68),
        };
        let drag_end_decoded: IpcEvent =
            decode_ndjson_line(&encode_ndjson_line(&drag_end).unwrap()).unwrap();
        assert_eq!(drag_end_decoded, drag_end);
    }

    #[test]
    fn phase_4b_shader_and_telemetry_ipc_roundtrip_and_patch() {
        // 1. GetShaderState & flattened SetShaderState roundtrip.
        let get_req = IpcRequest::GetShaderState;
        let get_line = encode_ndjson_line(&get_req).unwrap();
        assert_eq!(get_line.trim(), r#"{"op":"get_shader_state"}"#);
        assert_eq!(
            decode_ndjson_line::<IpcRequest>(&get_line).unwrap(),
            get_req
        );

        let set_req = IpcRequest::SetShaderState {
            patch: ShaderPatch {
                ips_sharpen: Some(true),
                ips_sharpen_strength: Some(0.5),
                ..ShaderPatch::default()
            },
        };
        let set_line = encode_ndjson_line(&set_req).unwrap();
        let set_json: serde_json::Value = serde_json::from_str(&set_line).unwrap();
        assert_eq!(set_json["op"], "set_shader_state");
        assert_eq!(set_json["ips_sharpen"], true);
        assert!(set_json.get("srgb_clamp").is_none());
        assert_eq!(
            decode_ndjson_line::<IpcRequest>(&set_line).unwrap(),
            set_req
        );

        // Empty patch deserializes cleanly.
        let empty_patch: IpcRequest = decode_ndjson_line(r#"{"op":"set_shader_state"}"#).unwrap();
        assert_eq!(
            empty_patch,
            IpcRequest::SetShaderState {
                patch: ShaderPatch::default(),
            }
        );

        // 2. ShaderState::apply_patch updates only specified fields and clamps bounds.
        let mut shaders = ShaderState::default();
        assert!(shaders.srgb_clamp);
        assert!(!shaders.ips_sharpen);
        assert!(shaders.apply_patch(&ShaderPatch {
            ips_sharpen: Some(true),
            oled_dim_factor: Some(0.05),
            ips_sharpen_strength: Some(1.8),
            ..ShaderPatch::default()
        }));
        assert!(shaders.srgb_clamp);
        assert!(shaders.ips_sharpen);
        assert!((shaders.oled_dim_factor - 0.2).abs() < f32::EPSILON);
        assert!((shaders.ips_sharpen_strength - 1.0).abs() < f32::EPSILON);
        assert!(!shaders.apply_patch(&ShaderPatch::default()));

        // 3. IpcResponse::ShaderState and IpcEvent::{ShaderStateChanged, OutputTelemetryChanged}.
        let resp = IpcResponse::ShaderState { shaders };
        let resp_line = encode_ndjson_line(&resp).unwrap();
        assert_eq!(decode_ndjson_line::<IpcResponse>(&resp_line).unwrap(), resp);

        let shader_ev = IpcEvent::ShaderStateChanged { shaders };
        let shader_ev_line = encode_ndjson_line(&shader_ev).unwrap();
        let shader_ev_json: serde_json::Value = serde_json::from_str(&shader_ev_line).unwrap();
        assert_eq!(shader_ev_json["event"], "shader_state_changed");
        assert_eq!(shader_ev_json["shaders"]["ips_sharpen"], true);
        assert_eq!(
            decode_ndjson_line::<IpcEvent>(&shader_ev_line).unwrap(),
            shader_ev
        );

        let topo = Topology::hardware_default();
        let (dp_id, dp_rec) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let out_snap = OutputSnapshot::from_record(dp_id, dp_rec).with_telemetry(true, true);
        assert!(out_snap.direct_scanout_active);
        assert!(out_snap.vrr_active);
        let telem_ev = IpcEvent::OutputTelemetryChanged { output: out_snap };
        let telem_line = encode_ndjson_line(&telem_ev).unwrap();
        let telem_json: serde_json::Value = serde_json::from_str(&telem_line).unwrap();
        assert_eq!(telem_json["event"], "output_telemetry_changed");
        assert_eq!(telem_json["output"]["direct_scanout_active"], true);
        assert_eq!(telem_json["output"]["vrr_active"], true);
        assert_eq!(
            decode_ndjson_line::<IpcEvent>(&telem_line).unwrap(),
            telem_ev
        );
    }

    #[test]
    fn vrr_ipc_requests_responses_and_events_roundtrip_ndjson() {
        let get_req = IpcRequest::GetVrrState;
        let get_line = encode_ndjson_line(&get_req).unwrap();
        assert_eq!(get_line.trim(), r#"{"op":"get_vrr_state"}"#);
        assert_eq!(
            decode_ndjson_line::<IpcRequest>(&get_line).unwrap(),
            get_req
        );

        let set_req = IpcRequest::SetVrrMode {
            mode: VrrMode::Fullscreen,
        };
        let set_line = encode_ndjson_line(&set_req).unwrap();
        assert_eq!(
            set_line.trim(),
            r#"{"op":"set_vrr_mode","mode":"fullscreen"}"#
        );
        assert_eq!(
            decode_ndjson_line::<IpcRequest>(&set_line).unwrap(),
            set_req
        );

        let vrr = VrrState::from_config(&VrrConfig::default(), true);
        let resp = IpcResponse::VrrState { vrr: vrr.clone() };
        let resp_line = encode_ndjson_line(&resp).unwrap();
        assert_eq!(decode_ndjson_line::<IpcResponse>(&resp_line).unwrap(), resp);

        let ev = IpcEvent::VrrStateChanged { vrr };
        let ev_line = encode_ndjson_line(&ev).unwrap();
        let ev_json: serde_json::Value = serde_json::from_str(&ev_line).unwrap();
        assert_eq!(ev_json["event"], "vrr_state_changed");
        assert_eq!(ev_json["vrr"]["mode"], "games");
        assert_eq!(ev_json["vrr"]["dp1_vrr_active"], true);
        assert_eq!(decode_ndjson_line::<IpcEvent>(&ev_line).unwrap(), ev);
    }

    #[test]
    fn window_menu_requested_event_roundtrips_ndjson() {
        let ev = IpcEvent::WindowMenuRequested {
            window_id: 99,
            output: String::from("DP-1"),
            x: 640,
            y: 48,
        };
        let line = encode_ndjson_line(&ev).unwrap();
        let json: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(json["event"], "window_menu_requested");
        assert_eq!(json["window_id"], 99);
        assert_eq!(json["output"], "DP-1");
        assert_eq!(json["x"], 640);
        assert_eq!(json["y"], 48);
        assert_eq!(decode_ndjson_line::<IpcEvent>(&line).unwrap(), ev);
    }

    #[test]
    fn window_snapshot_icon_name_and_system_bell_ipc_roundtrip() {
        let topo = Topology::hardware_default();
        let (dp_id, _) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let rect = LogicalRect::new(100, 100, 1280, 720);
        let mut arena = WindowArena::new();
        let win_id = arena.insert(WindowRecord {
            app_id: Some(String::from("appimage-pwa")),
            title: Some(String::from("Linear")),
            output: dp_id,
            mode: WindowMode::Floating(rect),
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        let record = arena.get(win_id).unwrap();

        let snap = WindowSnapshot::from_record(win_id, record, &topo, true, 1)
            .with_icon_name(Some(String::from("linear-app")));
        assert_eq!(snap.icon_name.as_deref(), Some("linear-app"));

        let line = encode_ndjson_line(&snap).unwrap();
        let decoded: WindowSnapshot = decode_ndjson_line(&line).unwrap();
        assert_eq!(decoded, snap);

        // Backwards compatibility: omitting `icon_name` deserializes as `None`.
        let mut raw_val: serde_json::Value = serde_json::from_str(&line).unwrap();
        raw_val.as_object_mut().unwrap().remove("icon_name");
        let legacy: WindowSnapshot = serde_json::from_value(raw_val).unwrap();
        assert_eq!(legacy.icon_name, None);

        // `IpcEvent::SystemBell` with and without `window_id` roundtrips cleanly.
        let bell_win = IpcEvent::SystemBell {
            window_id: Some(win_id.to_raw()),
        };
        let bell_line = encode_ndjson_line(&bell_win).unwrap();
        assert_eq!(
            decode_ndjson_line::<IpcEvent>(&bell_line).unwrap(),
            bell_win
        );

        let bell_global = IpcEvent::SystemBell { window_id: None };
        let bell_global_line = encode_ndjson_line(&bell_global).unwrap();
        assert_eq!(
            decode_ndjson_line::<IpcEvent>(&bell_global_line).unwrap(),
            bell_global
        );
        assert_eq!(
            decode_ndjson_line::<IpcEvent>(r#"{"event":"system_bell"}"#).unwrap(),
            bell_global
        );
    }

    #[test]
    fn lock_screen_request_and_window_urgent_snapshot_roundtrip_ndjson() {
        let lock_line = encode_ndjson_line(&IpcRequest::LockScreen).unwrap();
        assert_eq!(lock_line.trim(), r#"{"op":"lock_screen"}"#);
        assert_eq!(
            decode_ndjson_line::<IpcRequest>(&lock_line).unwrap(),
            IpcRequest::LockScreen
        );

        let topo = Topology::hardware_default();
        let (dp_id, _) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let mut arena = WindowArena::new();
        let rect = LogicalRect::new(40, 40, 900, 600);
        let id = arena.insert(WindowRecord {
            app_id: Some(String::from("slack")),
            title: Some(String::from("Slack")),
            output: dp_id,
            mode: WindowMode::Floating(rect),
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: true,
        });
        let snap = WindowSnapshot::from_record(id, arena.get(id).unwrap(), &topo, false, 1);
        assert!(snap.urgent);

        let encoded = encode_ndjson_line(&IpcEvent::WindowChanged {
            window: snap.clone(),
        })
        .unwrap();
        let decoded: IpcEvent = decode_ndjson_line(&encoded).unwrap();
        assert_eq!(decoded, IpcEvent::WindowChanged { window: snap });

        // Older snapshots without an `urgent` field deserialize cleanly with `urgent == false`.
        let legacy_json = format!(
            r#"{{"id":{},"app_id":"foot","title":null,"output_id":{},"output_connector":"DP-1","mode":"maximized","effective_rect":{{"x":0,"y":0,"w":2560,"h":1440}},"floating_rect":{{"x":40,"y":40,"w":900,"h":600}},"focused":false,"is_dialog":false}}"#,
            id.to_raw(),
            dp_id.to_raw()
        );
        let legacy: WindowSnapshot = decode_ndjson_line(&legacy_json).unwrap();
        assert!(!legacy.urgent);
    }
}
