//! Generational window state arena, window presentation modes, and cross-output transfers.

use serde::{Deserialize, Serialize};
use slotmap::SlotMap;

use crate::config::VrrConfig;
use crate::error::CoreError;
use crate::geometry::{LogicalRect, NormalizedRect, SnapPreset, snap_rect};
use crate::ids::{MonitorRole, OutputId, WindowId};
use crate::topology::{OutputRecord, Topology};

/// Presentation state of a managed window.
///
/// [`WindowMode::Maximized`] and [`WindowMode::Fullscreen`] are intentionally distinct so
/// maximizing desktop applications never triggers fullscreen-only OLED VRR or gaming
/// notification isolation.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowMode {
    /// Free-floating window positioned at the given global logical rectangle.
    Floating(LogicalRect),
    /// Snapped to a preset layout region on its assigned output's `usable_bounds`.
    Snapped(SnapPreset),
    /// 100% edge-to-edge maximized window within `usable_bounds` (zero border/gap, non-VRR).
    Maximized,
    /// Exclusive fullscreen window occupying `full_bounds` (eligible for direct scanout and VRR).
    Fullscreen {
        /// Whether this fullscreen surface should engage adaptive sync (VRR) on OLED.
        vrr_eligible: bool,
    },
}

/// Pure domain metadata for a single managed window.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WindowRecord {
    /// Wayland `xdg_toplevel` application identifier (used for `window_memory.json`).
    pub app_id: Option<String>,
    /// Current window title.
    pub title: Option<String>,
    /// Output the window is currently assigned to.
    pub output: OutputId,
    /// Active presentation mode.
    pub mode: WindowMode,
    /// Last known floating bounds, preserved across maximize/snap/fullscreen toggles.
    pub floating_rect: LogicalRect,
    /// Whether this window is a transient child or fixed-size dialog (excluded from persistence).
    pub is_dialog: bool,
    /// `true` when this window is currently minimized (hidden from rendering until restored).
    pub minimized: bool,
    /// `true` when this window has requested user attention (e.g. via `xdg-activation-v1`
    /// without focus-steal authorization or while an exclusive HUD is open).
    pub urgent: bool,
}

impl WindowRecord {
    /// Resolves the active logical rectangle for this window on an output.
    ///
    /// - `Floating(r)` -> `r`
    /// - `Snapped(preset)` -> `snap_rect(usable_bounds, preset, split_gap_px)`
    /// - `Maximized` -> `usable_bounds`
    /// - `Fullscreen { .. }` -> `full_bounds` (always ignores top-bar exclusive zones)
    #[must_use]
    pub fn effective_rect(
        &self,
        usable_bounds: LogicalRect,
        full_bounds: LogicalRect,
        split_gap_px: i32,
    ) -> LogicalRect {
        match self.mode {
            WindowMode::Floating(rect) => rect,
            WindowMode::Snapped(preset) => snap_rect(usable_bounds, preset, split_gap_px),
            WindowMode::Maximized => usable_bounds,
            WindowMode::Fullscreen { .. } => full_bounds,
        }
    }

    /// Convenience helper resolving [`Self::effective_rect`] directly from an [`OutputRecord`].
    #[must_use]
    pub fn effective_rect_on(&self, output: &OutputRecord, split_gap_px: i32) -> LogicalRect {
        self.effective_rect(
            output.usable_bounds,
            output.spec.logical_bounds,
            split_gap_px,
        )
    }
}

/// Generational arena storing all managed windows and their MRU focus stack.
#[derive(Clone, Debug, Default)]
pub struct WindowArena {
    windows: SlotMap<WindowId, WindowRecord>,
    /// Stacking / focus order from least-recently-focused (`0`) to currently focused (`last`).
    focus_order: Vec<WindowId>,
}

impl WindowArena {
    /// Creates an empty window arena.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts a window record and focuses it at the top of the focus stack.
    pub fn insert(&mut self, record: WindowRecord) -> WindowId {
        let id = self.windows.insert(record);
        self.focus_order.push(id);
        id
    }

    /// Removes a window from the arena and focus stack.
    pub fn remove(&mut self, id: WindowId) -> Option<WindowRecord> {
        let removed = self.windows.remove(id)?;
        self.focus_order.retain(|&w| w != id);
        Some(removed)
    }

    /// Returns the number of managed windows.
    #[must_use]
    pub fn len(&self) -> usize {
        self.windows.len()
    }

    /// Returns `true` if no windows are currently managed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }

    /// Looks up a window by its generational [`WindowId`].
    #[must_use]
    pub fn get(&self, id: WindowId) -> Option<&WindowRecord> {
        self.windows.get(id)
    }

    /// Mutably looks up a window by its generational [`WindowId`].
    #[must_use]
    pub fn get_mut(&mut self, id: WindowId) -> Option<&mut WindowRecord> {
        self.windows.get_mut(id)
    }

    /// Returns the currently focused window, if any.
    #[must_use]
    pub fn focused(&self) -> Option<WindowId> {
        self.focus_order.last().copied()
    }

    /// Returns the most-recently-focused window that is not currently minimized, if any.
    #[must_use]
    pub fn focused_visible(&self) -> Option<WindowId> {
        self.focus_order
            .iter()
            .rev()
            .copied()
            .find(|&id| self.windows.get(id).is_some_and(|w| !w.minimized))
    }

    /// Moves `id` to the top of the focus stack.
    pub fn focus(&mut self, id: WindowId) -> Result<(), CoreError> {
        if !self.windows.contains_key(id) {
            return Err(CoreError::UnknownWindow);
        }
        self.focus_order.retain(|&w| w != id);
        self.focus_order.push(id);
        Ok(())
    }

    /// Updates `urgent` attention state for `id`.
    ///
    /// Returns `true` when `id` exists and its urgency flag actually changed.
    pub fn set_urgent(&mut self, id: WindowId, urgent: bool) -> bool {
        let Some(record) = self.windows.get_mut(id) else {
            return false;
        };
        if record.urgent == urgent {
            return false;
        }
        record.urgent = urgent;
        true
    }

    /// Cycles focus forward through the MRU stack (`Alt+Tab`).
    ///
    /// Rotates the currently focused window to the oldest slot so the previously focused
    /// window becomes active immediately, and repeated calls visit every managed window.
    pub fn focus_next(&mut self) -> Option<WindowId> {
        if self.focus_order.len() > 1 {
            self.focus_order.rotate_right(1);
        }
        self.focused()
    }

    /// Cycles focus backward through the MRU stack (`Alt+Shift+Tab`), exact inverse of
    /// [`Self::focus_next`].
    pub fn focus_prev(&mut self) -> Option<WindowId> {
        if self.focus_order.len() > 1 {
            self.focus_order.rotate_left(1);
        }
        self.focused()
    }

    /// Returns the focus order from oldest (`[0]`) to currently focused (`last`).
    #[must_use]
    pub fn focus_order(&self) -> &[WindowId] {
        &self.focus_order
    }

    /// Iterates over all managed windows.
    pub fn iter(&self) -> impl Iterator<Item = (WindowId, &WindowRecord)> {
        self.windows.iter()
    }

    /// Iterates over all managed windows assigned to `output_id`.
    pub fn windows_on_output(
        &self,
        output_id: OutputId,
    ) -> impl Iterator<Item = (WindowId, &WindowRecord)> {
        self.windows
            .iter()
            .filter(move |(_, record)| record.output == output_id)
    }

    /// Returns `true` if any visible (non-minimized) managed window assigned to `output_id`
    /// is currently in [`WindowMode::Fullscreen`].
    #[must_use]
    pub fn has_fullscreen_on_output(&self, output_id: OutputId) -> bool {
        self.windows_on_output(output_id).any(|(_, record)| {
            !record.minimized && matches!(record.mode, WindowMode::Fullscreen { .. })
        })
    }

    /// Returns `true` if any managed window on the primary output (`DP-1`) is currently in
    /// [`WindowMode::Fullscreen`].
    ///
    /// Used by the compositor and shell for gaming-guard OSD routing (`HDMI-A-1` instead of
    /// `DP-1`) while strictly excluding [`WindowMode::Maximized`].
    #[must_use]
    pub fn has_fullscreen_on_primary(&self, topology: &Topology) -> bool {
        topology
            .output_by_role(MonitorRole::Primary)
            .is_some_and(|(id, _)| self.has_fullscreen_on_output(id))
    }

    /// Moves `win_id` to `target_output`, proportionally rescaling its floating geometry
    /// between source and target `usable_bounds` via [`NormalizedRect`].
    pub fn move_to_output(
        &mut self,
        win_id: WindowId,
        target_output: OutputId,
        topology: &Topology,
    ) -> Result<(), CoreError> {
        let target_record = topology
            .get(target_output)
            .ok_or(CoreError::UnknownOutput)?;
        let target_bounds = target_record.usable_bounds;
        let target_role = target_record.spec.role;

        let record = self
            .windows
            .get_mut(win_id)
            .ok_or(CoreError::UnknownWindow)?;

        if record.output == target_output {
            return Ok(());
        }

        let source_bounds = topology
            .get(record.output)
            .ok_or(CoreError::UnknownOutput)?
            .usable_bounds;

        remap_window_record(
            record,
            source_bounds,
            target_bounds,
            target_output,
            target_role,
        );
        Ok(())
    }

    /// Atomically swaps all windows between outputs `a` and `b`, proportionally rescaling
    /// every window's geometry between the two monitors' `usable_bounds`.
    pub fn swap_outputs(
        &mut self,
        a: OutputId,
        b: OutputId,
        topology: &Topology,
    ) -> Result<(), CoreError> {
        let out_a = topology.get(a).ok_or(CoreError::UnknownOutput)?;
        let out_b = topology.get(b).ok_or(CoreError::UnknownOutput)?;
        let bounds_a = out_a.usable_bounds;
        let bounds_b = out_b.usable_bounds;
        let role_a = out_a.spec.role;
        let role_b = out_b.spec.role;

        if a == b {
            return Ok(());
        }

        for record in self.windows.values_mut() {
            if record.output == a {
                remap_window_record(record, bounds_a, bounds_b, b, role_b);
            } else if record.output == b {
                remap_window_record(record, bounds_b, bounds_a, a, role_a);
            }
        }
        Ok(())
    }

    /// Recomputes `vrr_eligible` for a single fullscreen window according to `vrr` and its owning
    /// output's [`MonitorRole`]. Returns `true` if `record.mode` changed.
    pub fn refresh_window_vrr_eligibility(
        &mut self,
        win_id: WindowId,
        topology: &Topology,
        vrr: &VrrConfig,
    ) -> bool {
        let Some(record) = self.windows.get_mut(win_id) else {
            return false;
        };
        let WindowMode::Fullscreen { vrr_eligible } = record.mode else {
            return false;
        };
        let next = topology.get(record.output).is_some_and(|out| {
            vrr.is_fullscreen_vrr_eligible(out.spec.role, record.app_id.as_deref())
        });
        if next != vrr_eligible {
            record.mode = WindowMode::Fullscreen { vrr_eligible: next };
            return true;
        }
        false
    }

    /// Recomputes `vrr_eligible` across every fullscreen window in the arena (e.g. after live
    /// config reload, output swap, or `gwmctl vrr mode` change), returning all modified window IDs.
    pub fn recompute_vrr_eligibility(
        &mut self,
        topology: &Topology,
        vrr: &VrrConfig,
    ) -> Vec<WindowId> {
        let mut changed = Vec::new();
        for (id, record) in &mut self.windows {
            let WindowMode::Fullscreen { vrr_eligible } = record.mode else {
                continue;
            };
            let next = topology.get(record.output).is_some_and(|out| {
                vrr.is_fullscreen_vrr_eligible(out.spec.role, record.app_id.as_deref())
            });
            if next != vrr_eligible {
                record.mode = WindowMode::Fullscreen { vrr_eligible: next };
                changed.push(id);
            }
        }
        changed
    }
}

fn remap_window_record(
    record: &mut WindowRecord,
    from_bounds: LogicalRect,
    to_bounds: LogicalRect,
    target_output: OutputId,
    target_role: MonitorRole,
) {
    let mapped_floating = NormalizedRect::from_logical_rect(record.floating_rect, from_bounds)
        .to_logical_rect(to_bounds);
    record.floating_rect = if to_bounds.size().is_valid() {
        mapped_floating.clamp_position_within(to_bounds)
    } else {
        mapped_floating
    };

    match record.mode {
        WindowMode::Floating(rect) => {
            let mapped =
                NormalizedRect::from_logical_rect(rect, from_bounds).to_logical_rect(to_bounds);
            let clamped = if to_bounds.size().is_valid() {
                mapped.clamp_position_within(to_bounds)
            } else {
                mapped
            };
            record.mode = WindowMode::Floating(clamped);
        }
        WindowMode::Fullscreen { .. } => {
            record.mode = WindowMode::Fullscreen {
                vrr_eligible: target_role == MonitorRole::Primary,
            };
        }
        WindowMode::Snapped(_) | WindowMode::Maximized => {}
    }

    record.output = target_output;
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
mod tests {
    use super::*;
    use crate::ids::OutputPresence;

    #[test]
    fn insert_focus_and_remove_updates_focus_stack() {
        let topo = Topology::hardware_default();
        let (dp_id, _) = topo.output_by_role(MonitorRole::Primary).unwrap();

        let mut arena = WindowArena::new();
        assert_eq!(arena.focused(), None);

        let r1 = LogicalRect::new(100, 100, 800, 600);
        let w1 = arena.insert(WindowRecord {
            app_id: Some(String::from("foot")),
            title: Some(String::from("Terminal 1")),
            output: dp_id,
            mode: WindowMode::Floating(r1),
            floating_rect: r1,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        assert_eq!(arena.focused(), Some(w1));

        let r2 = LogicalRect::new(200, 200, 900, 700);
        let w2 = arena.insert(WindowRecord {
            app_id: Some(String::from("code")),
            title: Some(String::from("VS Code")),
            output: dp_id,
            mode: WindowMode::Maximized,
            floating_rect: r2,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        assert_eq!(arena.focused(), Some(w2));

        // Refocusing w1 promotes it to the top of the focus stack.
        arena.focus(w1).unwrap();
        assert_eq!(arena.focused(), Some(w1));
        assert_eq!(arena.focus_order(), &[w2, w1]);

        // Removing w1 falls back to w2.
        let removed = arena.remove(w1).unwrap();
        assert_eq!(removed.app_id.as_deref(), Some("foot"));
        assert_eq!(arena.focused(), Some(w2));
        assert_eq!(arena.len(), 1);

        // Focusing removed generational key fails cleanly.
        assert_eq!(arena.focus(w1), Err(CoreError::UnknownWindow));
    }

    #[test]
    fn mru_focus_cycling_next_and_prev_are_inverses() {
        let topo = Topology::hardware_default();
        let (dp_id, _) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let mut arena = WindowArena::new();

        assert_eq!(arena.focus_next(), None);
        assert_eq!(arena.focus_prev(), None);

        let rect = LogicalRect::new(0, 0, 800, 600);
        let w1 = arena.insert(WindowRecord {
            app_id: Some(String::from("a")),
            title: None,
            output: dp_id,
            mode: WindowMode::Floating(rect),
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        assert_eq!(arena.focus_next(), Some(w1));
        assert_eq!(arena.focus_prev(), Some(w1));

        let w2 = arena.insert(WindowRecord {
            app_id: Some(String::from("b")),
            title: None,
            output: dp_id,
            mode: WindowMode::Floating(rect),
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        let w3 = arena.insert(WindowRecord {
            app_id: Some(String::from("c")),
            title: None,
            output: dp_id,
            mode: WindowMode::Floating(rect),
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        // Order: [w1, w2, w3] with w3 focused.
        assert_eq!(arena.focused(), Some(w3));

        // Alt+Tab goes immediately to previous MRU window (w2), then w1, then wraps to w3.
        assert_eq!(arena.focus_next(), Some(w2));
        assert_eq!(arena.focus_next(), Some(w1));
        assert_eq!(arena.focus_next(), Some(w3));
        assert_eq!(arena.focus_order(), &[w1, w2, w3]);

        // Alt+Shift+Tab is the exact inverse.
        assert_eq!(arena.focus_prev(), Some(w1));
        assert_eq!(arena.focus_next(), Some(w3));
        assert_eq!(arena.focus_order(), &[w1, w2, w3]);
    }

    #[test]
    fn effective_rect_respects_usable_vs_full_bounds() {
        let full = LogicalRect::new(2560, 180, 1920, 1080);
        let usable = LogicalRect::new(2560, 212, 1920, 1048); // 32px top Waybar
        let floating = LogicalRect::new(2600, 240, 800, 600);

        let topo = Topology::hardware_default();
        let (hdmi_id, _) = topo.output_by_role(MonitorRole::Secondary).unwrap();

        let mut rec = WindowRecord {
            app_id: Some(String::from("app")),
            title: None,
            output: hdmi_id,
            mode: WindowMode::Floating(floating),
            floating_rect: floating,
            is_dialog: false,
            minimized: false,
            urgent: false,
        };
        assert_eq!(rec.effective_rect(usable, full, 1), floating);

        rec.mode = WindowMode::Maximized;
        assert_eq!(rec.effective_rect(usable, full, 1), usable);

        rec.mode = WindowMode::Snapped(SnapPreset::HalfLeft);
        assert_eq!(
            rec.effective_rect(usable, full, 1),
            snap_rect(usable, SnapPreset::HalfLeft, 1)
        );
        assert_eq!(rec.effective_rect(usable, full, 1).y, 212);
        assert_eq!(rec.effective_rect(usable, full, 1).h, 1048);

        // Fullscreen ignores top bar exclusive zone and occupies full_bounds.
        rec.mode = WindowMode::Fullscreen {
            vrr_eligible: false,
        };
        assert_eq!(rec.effective_rect(usable, full, 1), full);
    }

    #[test]
    fn move_to_output_and_swap_outputs_rescale_between_usable_bounds() {
        let mut topo = Topology::hardware_default();
        let (dp_id, _) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let (hdmi_id, _) = topo.output_by_role(MonitorRole::Secondary).unwrap();

        // Reserve a 40px top bar on HDMI-A-1 -> usable height = 1040 starting at y = 220.
        let hdmi_usable = topo
            .set_usable_bounds(hdmi_id, LogicalRect::new(2560, 220, 1920, 1040))
            .unwrap();
        assert_eq!(hdmi_usable, LogicalRect::new(2560, 220, 1920, 1040));

        let mut arena = WindowArena::new();
        // Floating window at 10% inset, 50% size on DP-1 (2560x1440).
        let dp_rect = LogicalRect::new(256, 144, 1280, 720);
        let win_a = arena.insert(WindowRecord {
            app_id: Some(String::from("alacritty")),
            title: Some(String::from("Main")),
            output: dp_id,
            mode: WindowMode::Floating(dp_rect),
            floating_rect: dp_rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });

        // Maximized window on HDMI-A-1 with 10% inset floating bounds inside HDMI usable_bounds.
        let hdmi_float = LogicalRect::new(2560 + 192, 220 + 104, 960, 520);
        let win_b = arena.insert(WindowRecord {
            app_id: Some(String::from("discord")),
            title: Some(String::from("Discord")),
            output: hdmi_id,
            mode: WindowMode::Maximized,
            floating_rect: hdmi_float,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });

        arena.swap_outputs(dp_id, hdmi_id, &topo).unwrap();

        let rec_a = arena.get(win_a).unwrap();
        assert_eq!(rec_a.output, hdmi_id);
        // 10% inset & 50% size inside HDMI usable_bounds (2560, 220, 1920, 1040).
        assert_eq!(
            rec_a.mode,
            WindowMode::Floating(LogicalRect::new(2752, 324, 960, 520))
        );
        assert_eq!(rec_a.floating_rect, LogicalRect::new(2752, 324, 960, 520));

        let rec_b = arena.get(win_b).unwrap();
        assert_eq!(rec_b.output, dp_id);
        assert_eq!(rec_b.mode, WindowMode::Maximized);
        assert_eq!(rec_b.floating_rect, LogicalRect::new(256, 144, 1280, 720));

        // Roundtrip win_a back to DP-1 via move_to_output.
        arena.move_to_output(win_a, dp_id, &topo).unwrap();
        let rec_a_back = arena.get(win_a).unwrap();
        assert_eq!(rec_a_back.output, dp_id);
        assert_eq!(rec_a_back.mode, WindowMode::Floating(dp_rect));

        // Fullscreen moving across monitors updates vrr_eligible according to Primary OLED role.
        let fs_win = arena.insert(WindowRecord {
            app_id: Some(String::from("game")),
            title: None,
            output: hdmi_id,
            mode: WindowMode::Fullscreen {
                vrr_eligible: false,
            },
            floating_rect: hdmi_float,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        arena.move_to_output(fs_win, dp_id, &topo).unwrap();
        assert_eq!(
            arena.get(fs_win).unwrap().mode,
            WindowMode::Fullscreen { vrr_eligible: true }
        );
    }

    #[test]
    fn nested_dev_swap_outputs_preserves_centered_y_offset() {
        let topo = Topology::nested_dev();
        let (dp_id, _) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let (hdmi_id, _) = topo.output_by_role(MonitorRole::Secondary).unwrap();

        let mut arena = WindowArena::new();
        // 10% inset, 50% size on DP-1 (1280x720 at (0,0)).
        let dp_rect = LogicalRect::new(128, 72, 640, 360);
        let win = arena.insert(WindowRecord {
            app_id: Some(String::from("foot")),
            title: None,
            output: dp_id,
            mode: WindowMode::Floating(dp_rect),
            floating_rect: dp_rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });

        // Swap to HDMI-A-1 (960x540 at (1280, 90)): x = 1280 + 96 = 1376, y = 90 + 54 = 144.
        arena.swap_outputs(dp_id, hdmi_id, &topo).unwrap();
        let expected_hdmi = LogicalRect::new(1376, 144, 480, 270);
        let swapped = arena.get(win).unwrap();
        assert_eq!(swapped.output, hdmi_id);
        assert_eq!(swapped.mode, WindowMode::Floating(expected_hdmi));
        assert_eq!(swapped.floating_rect, expected_hdmi);

        // Swap back -> exact roundtrip.
        arena.swap_outputs(dp_id, hdmi_id, &topo).unwrap();
        let back = arena.get(win).unwrap();
        assert_eq!(back.output, dp_id);
        assert_eq!(back.mode, WindowMode::Floating(dp_rect));
        assert_eq!(back.floating_rect, dp_rect);
    }

    #[test]
    fn windows_remain_anchored_across_dpms_sleep_and_wake() {
        let mut topo = Topology::hardware_default();
        let (hdmi_id, _) = topo.output_by_role(MonitorRole::Secondary).unwrap();

        let mut arena = WindowArena::new();
        let rect = LogicalRect::new(2600, 40, 1200, 900);
        let win = arena.insert(WindowRecord {
            app_id: Some(String::from("spotify")),
            title: Some(String::from("Spotify")),
            output: hdmi_id,
            mode: WindowMode::Floating(rect),
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });

        topo.set_presence(hdmi_id, OutputPresence::DpmsParked)
            .unwrap();
        topo.set_presence(hdmi_id, OutputPresence::Active).unwrap();

        let rec = arena.get(win).unwrap();
        assert_eq!(rec.output, hdmi_id);
        assert_eq!(rec.mode, WindowMode::Floating(rect));
        assert_eq!(rec.floating_rect, rect);
    }

    #[test]
    fn move_to_output_and_swap_clamp_oversized_floating_rects_within_target_usable_bounds() {
        let mut topo = Topology::nested_dev();
        let (dp_id, dp) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let dp_usable = dp.usable_bounds; // 1280x720 at (0,0)
        let (hdmi_id, _) = topo.output_by_role(MonitorRole::Secondary).unwrap();
        // HDMI-A-1 has a 32px top Waybar -> usable_bounds = (1280, 122, 960, 508).
        topo.set_usable_bounds(hdmi_id, LogicalRect::new(1280, 122, 960, 508))
            .unwrap();

        let mut arena = WindowArena::new();
        // Simulate a window whose floating_rect predates Waybar (full 960x540 at y=90).
        let oversized_hdmi = LogicalRect::new(1280, 90, 960, 540);
        let win = arena.insert(WindowRecord {
            app_id: Some(String::from("ptyxis")),
            title: None,
            output: hdmi_id,
            mode: WindowMode::Floating(oversized_hdmi),
            floating_rect: oversized_hdmi,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });

        arena.move_to_output(win, dp_id, &topo).unwrap();
        let rec = arena.get(win).unwrap();
        assert_eq!(rec.output, dp_id);
        assert_eq!(rec.floating_rect, dp_usable);
        assert_eq!(rec.mode, WindowMode::Floating(dp_usable));
    }

    #[test]
    fn has_fullscreen_on_primary_distinguishes_fullscreen_from_maximized_and_secondary() {
        let topo = Topology::hardware_default();
        let (dp_id, _) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let (hdmi_id, _) = topo.output_by_role(MonitorRole::Secondary).unwrap();

        let mut arena = WindowArena::new();
        assert!(!arena.has_fullscreen_on_primary(&topo));

        let rect = LogicalRect::new(0, 0, 1280, 720);
        // Maximized on primary must NEVER count as fullscreen.
        arena.insert(WindowRecord {
            app_id: Some(String::from("code")),
            title: None,
            output: dp_id,
            mode: WindowMode::Maximized,
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        assert!(!arena.has_fullscreen_on_primary(&topo));

        // Fullscreen on secondary must NOT set primary fullscreen flag.
        arena.insert(WindowRecord {
            app_id: Some(String::from("mpv")),
            title: None,
            output: hdmi_id,
            mode: WindowMode::Fullscreen {
                vrr_eligible: false,
            },
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        assert!(arena.has_fullscreen_on_output(hdmi_id));
        assert!(!arena.has_fullscreen_on_primary(&topo));

        // Fullscreen on primary flips the gaming-guard flag to true.
        let game = arena.insert(WindowRecord {
            app_id: Some(String::from("game")),
            title: None,
            output: dp_id,
            mode: WindowMode::Fullscreen { vrr_eligible: true },
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        assert!(arena.has_fullscreen_on_primary(&topo));

        arena.remove(game);
        assert!(!arena.has_fullscreen_on_primary(&topo));
    }

    #[test]
    fn minimized_windows_are_skipped_by_focused_visible_and_fullscreen_guard() {
        let topo = Topology::hardware_default();
        let (dp_id, _) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let rect = LogicalRect::new(0, 0, 1280, 720);

        let mut arena = WindowArena::new();
        let w1 = arena.insert(WindowRecord {
            app_id: Some(String::from("foot")),
            title: None,
            output: dp_id,
            mode: WindowMode::Floating(rect),
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        let w2 = arena.insert(WindowRecord {
            app_id: Some(String::from("game")),
            title: None,
            output: dp_id,
            mode: WindowMode::Fullscreen { vrr_eligible: true },
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });

        assert_eq!(arena.focused_visible(), Some(w2));
        assert!(arena.has_fullscreen_on_primary(&topo));

        arena.get_mut(w2).unwrap().minimized = true;
        assert_eq!(arena.focused_visible(), Some(w1));
        assert!(!arena.has_fullscreen_on_primary(&topo));

        arena.get_mut(w1).unwrap().minimized = true;
        assert_eq!(arena.focused_visible(), None);
    }

    #[test]
    fn recompute_vrr_eligibility_tracks_games_allowlist_and_mode_switches() {
        let topo = Topology::hardware_default();
        let (dp_id, _) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let (hdmi_id, _) = topo.output_by_role(MonitorRole::Secondary).unwrap();
        let rect = LogicalRect::new(0, 0, 1280, 720);

        let mut arena = WindowArena::new();
        let chrome = arena.insert(WindowRecord {
            app_id: Some(String::from("google-chrome")),
            title: Some(String::from("YouTube")),
            output: dp_id,
            mode: WindowMode::Fullscreen { vrr_eligible: true },
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        let game = arena.insert(WindowRecord {
            app_id: Some(String::from("steam_app_730")),
            title: Some(String::from("CS2")),
            output: dp_id,
            mode: WindowMode::Fullscreen {
                vrr_eligible: false,
            },
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        let hdmi_game = arena.insert(WindowRecord {
            app_id: Some(String::from("ferrite")),
            title: None,
            output: hdmi_id,
            mode: WindowMode::Fullscreen { vrr_eligible: true },
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });

        let games_cfg = VrrConfig::default();
        let changed = arena.recompute_vrr_eligibility(&topo, &games_cfg);
        assert_eq!(changed.len(), 3);
        assert_eq!(
            arena.get(chrome).unwrap().mode,
            WindowMode::Fullscreen {
                vrr_eligible: false
            }
        );
        assert_eq!(
            arena.get(game).unwrap().mode,
            WindowMode::Fullscreen { vrr_eligible: true }
        );
        assert_eq!(
            arena.get(hdmi_game).unwrap().mode,
            WindowMode::Fullscreen {
                vrr_eligible: false
            }
        );

        // Moving Ferrite from HDMI-A-1 to DP-1 and refreshing promotes it to VRR-eligible.
        arena.move_to_output(hdmi_game, dp_id, &topo).unwrap();
        arena.get_mut(hdmi_game).unwrap().mode = WindowMode::Fullscreen {
            vrr_eligible: false,
        };
        assert!(arena.refresh_window_vrr_eligibility(hdmi_game, &topo, &games_cfg));
        assert_eq!(
            arena.get(hdmi_game).unwrap().mode,
            WindowMode::Fullscreen { vrr_eligible: true }
        );

        // Switching to VrrMode::Off clears VRR eligibility on all fullscreen windows.
        let off_cfg = VrrConfig {
            mode: crate::config::VrrMode::Off,
            ..VrrConfig::default()
        };
        let off_changed = arena.recompute_vrr_eligibility(&topo, &off_cfg);
        assert_eq!(off_changed.len(), 2);
        assert_eq!(
            arena.get(game).unwrap().mode,
            WindowMode::Fullscreen {
                vrr_eligible: false
            }
        );
        assert_eq!(
            arena.get(hdmi_game).unwrap().mode,
            WindowMode::Fullscreen {
                vrr_eligible: false
            }
        );
    }

    #[test]
    fn window_arena_set_urgent_tracks_and_deduplicates_attention_state() {
        let topo = Topology::hardware_default();
        let (dp_id, _) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let rect = LogicalRect::new(0, 0, 1280, 720);

        let mut arena = WindowArena::new();
        let win = arena.insert(WindowRecord {
            app_id: Some(String::from("discord")),
            title: Some(String::from("Discord")),
            output: dp_id,
            mode: WindowMode::Floating(rect),
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });

        assert!(!arena.get(win).unwrap().urgent);
        assert!(arena.set_urgent(win, true));
        assert!(arena.get(win).unwrap().urgent);
        // Setting the same urgency value is a no-op and returns false.
        assert!(!arena.set_urgent(win, true));
        assert!(arena.set_urgent(win, false));
        assert!(!arena.get(win).unwrap().urgent);
        assert!(!arena.set_urgent(win, false));
        // Unknown window returns false cleanly.
        assert!(!arena.set_urgent(WindowId::from_raw(999_999), true));
    }
}
