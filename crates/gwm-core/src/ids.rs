//! Strongly typed arena keys and output state enums.

use serde::{Deserialize, Serialize};
use slotmap::{Key, KeyData, new_key_type};

new_key_type! {
    /// Generational key identifying an output in [`crate::Topology`].
    pub struct OutputId;

    /// Generational key identifying a managed window in [`crate::WindowArena`].
    pub struct WindowId;

    /// Generational key identifying a workspace.
    pub struct WorkspaceId;
}

impl OutputId {
    /// Encodes this generational handle into a stable `u64` token for IPC transport.
    #[must_use]
    pub fn to_raw(self) -> u64 {
        self.data().as_ffi()
    }

    /// Reconstructs a generational handle from an IPC `u64` token.
    ///
    /// Invalid or stale tokens safely fail lookup in [`crate::Topology`] without panicking.
    #[must_use]
    pub fn from_raw(raw: u64) -> Self {
        Self::from(KeyData::from_ffi(raw))
    }
}

impl WindowId {
    /// Encodes this generational handle into a stable `u64` token for IPC transport.
    #[must_use]
    pub fn to_raw(self) -> u64 {
        self.data().as_ffi()
    }

    /// Reconstructs a generational handle from an IPC `u64` token.
    ///
    /// Invalid or stale tokens safely fail lookup in [`crate::WindowArena`] without panicking.
    #[must_use]
    pub fn from_raw(raw: u64) -> Self {
        Self::from(KeyData::from_ffi(raw))
    }
}

/// Asymmetric UX role of each physical monitor in the dual-display setup.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MonitorRole {
    /// Zero-chrome primary focus canvas (LG 27" 1440p OLED on `DP-1`).
    Primary,
    /// Secondary mission-control display (AOC 27" 1080p IPS on `HDMI-A-1`).
    Secondary,
}

/// Runtime presence state of a configured output.
///
/// Transitioning an output to [`OutputPresence::DpmsParked`] or
/// [`OutputPresence::Disconnected`] preserves its logical bounds and anchored
/// windows (zero-scramble wake guarantee).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputPresence {
    /// Output is powered on and actively presenting frames.
    Active,
    /// Output entered DPMS sleep; logical bounds and windows remain parked.
    #[serde(alias = "dpms-parked")]
    DpmsParked,
    /// Output connector is disconnected; logical bounds and windows remain parked.
    Disconnected,
}

#[cfg(test)]
mod tests {
    use super::*;
    use slotmap::SlotMap;

    #[test]
    fn raw_handle_roundtrip_preserves_generational_identity() {
        let mut outputs: SlotMap<OutputId, ()> = SlotMap::with_key();
        let out_id = outputs.insert(());
        assert_eq!(OutputId::from_raw(out_id.to_raw()), out_id);

        let mut windows: SlotMap<WindowId, ()> = SlotMap::with_key();
        let win_id = windows.insert(());
        assert_eq!(WindowId::from_raw(win_id.to_raw()), win_id);
        assert_ne!(WindowId::from_raw(0), win_id);
    }
}
