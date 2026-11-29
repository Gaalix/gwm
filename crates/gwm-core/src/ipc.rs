//! Pure NDJSON IPC protocol DTOs shared between `gwm` and `gwmctl`.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::geometry::{LogicalRect, NormalizedRect, SnapPreset};
use crate::ids::{MonitorRole, OutputId, OutputPresence, WindowId};
use crate::memory::{PersistedMode, WindowMemoryEntry};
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
        }
    }
}

/// Serializable snapshot of a managed window in [`crate::WindowArena`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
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
        }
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

/// Point-in-time compositor state snapshot returned when a client subscribes to events.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct StateSnapshot {
    /// All configured outputs.
    pub outputs: Vec<OutputSnapshot>,
    /// All managed windows.
    pub windows: Vec<WindowSnapshot>,
    /// Currently focused window handle (`WindowId::to_raw`), if any.
    pub focused_window: Option<u64>,
}

/// Client-to-compositor `NDJSON` request payload.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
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
    /// Snap the focused window to `preset` (`gwmctl snap <preset>`).
    SnapFocused {
        /// Snap preset to apply.
        preset: SnapPreset,
    },
    /// Toggle maximized state on the focused window (`gwmctl maximize`).
    ToggleMaximize,
    /// Toggle fullscreen state on the focused window (`gwmctl fullscreen`).
    ToggleFullscreen,
    /// List all remembered window memory entries (`gwmctl memory list`).
    GetMemory,
    /// Remove an `app_id` entry from window memory (`gwmctl memory forget <app_id>`).
    ForgetMemory {
        /// Application identifier to forget.
        app_id: String,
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
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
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
    /// `config.toml` was reloaded live.
    ConfigReloaded,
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
            IpcRequest::SnapFocused {
                preset: SnapPreset::DevSplitLeft,
            },
            IpcRequest::ToggleMaximize,
            IpcRequest::ToggleFullscreen,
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
}
