//! Daily-driver Wayland companion protocols (`Milestone 3B.3`):
//!
//! - `wp_viewporter` (`ViewporterState`) — sub-pixel source cropping and destination scaling.
//! - `wp_single_pixel_buffer_v1` (`SinglePixelBufferState`) — zero-SHM solid color buffers.
//! - `zwp_primary_selection_v1` (`PrimarySelectionState` + `PrimarySelectionHandler`) — middle-click
//!   paste, sharing `SelectionHandler` cleanly with `xwayland.rs` for X11↔Wayland bridging.
//! - `zwp_idle_inhibit_v1` (`IdleInhibitManagerState` + `IdleInhibitHandler`) — tracks active
//!   inhibiting surfaces so `backend/udev.rs`'s built-in idle DPMS timer pauses during video
//!   playback or presentations.
//! - `xdg_activation_v1` (`XdgActivationState` + `XdgActivationHandler`) — token-validated window
//!   focus activation that respects exclusive layer HUDs and discards stale tokens.

use std::time::Duration;

use smithay::desktop::layer_map_for_output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, SERIAL_COUNTER};
use smithay::wayland::compositor;
use smithay::wayland::idle_inhibit::IdleInhibitHandler;
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::selection::primary_selection::{
    PrimarySelectionHandler, PrimarySelectionState,
};
use smithay::wayland::xdg_activation::{
    XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
};
use tracing::debug;

use crate::state::CompositorState;

/// Maximum age of an `xdg_activation_v1` token before it is treated as expired and ignored.
pub(crate) const ACTIVATION_TOKEN_MAX_AGE: Duration = Duration::from_secs(10);

/// Tracks surfaces holding one or more `zwp_idle_inhibitor_v1` objects.
///
/// Storing surfaces in a `Vec` preserves multiplicity when a client creates multiple inhibitors on
/// the same surface (destroying one keeps the remaining inhibitors active) while staying compact
/// and allocation-free to query on the idle-timer hot path.
#[derive(Debug, Default)]
pub(crate) struct IdleInhibitTracker {
    inhibitors: Vec<WlSurface>,
}

impl IdleInhibitTracker {
    /// Records a newly created idle inhibitor for `surface`.
    pub(crate) fn add(&mut self, surface: WlSurface) {
        self.inhibitors.push(surface);
    }

    /// Removes a single inhibitor entry matching `surface`.
    ///
    /// Returns `true` if a matching entry was removed.
    pub(crate) fn remove_one(&mut self, surface: &WlSurface) -> bool {
        if let Some(pos) = self.inhibitors.iter().position(|s| s == surface) {
            self.inhibitors.swap_remove(pos);
            true
        } else {
            false
        }
    }

    /// Removes inhibitors whose underlying Wayland surface is no longer alive (e.g. abrupt client
    /// disconnect without `zwp_idle_inhibitor_v1::destroy`).
    ///
    /// Returns the number of dead entries pruned.
    pub(crate) fn cleanup_dead(&mut self) -> usize {
        let before = self.inhibitors.len();
        self.inhibitors.retain(IsAlive::alive);
        before.saturating_sub(self.inhibitors.len())
    }

    /// Borrows all tracked inhibiting surfaces for read-only inspection.
    pub(crate) fn surfaces(&self) -> &[WlSurface] {
        &self.inhibitors
    }
}

/// Prunes dead `zwp_idle_inhibit_v1` surfaces (call during periodic dead-surface cleanup).
pub(crate) fn cleanup_dead_idle_inhibitors(state: &mut CompositorState) {
    let pruned = state.protocols.idle_inhibitors.cleanup_dead();
    if pruned > 0 {
        debug!(pruned, "pruned dead idle inhibitor surfaces");
    }
}

/// Returns `true` when at least one alive, mapped surface currently holds a `zwp_idle_inhibit_v1`
/// inhibitor (including video subsurfaces parented to a mapped window or layer surface).
///
/// Consumed by `backend/udev.rs` to pause the built-in idle DPMS timer during media playback.
pub(crate) fn has_active_idle_inhibitor(state: &CompositorState) -> bool {
    state
        .protocols
        .idle_inhibitors
        .surfaces()
        .iter()
        .any(|surface| is_inhibitor_surface_active(state, surface))
}

/// Pure freshness predicate for `xdg_activation_v1` tokens.
pub(crate) const fn is_activation_token_fresh(age: Duration) -> bool {
    age.as_secs() < ACTIVATION_TOKEN_MAX_AGE.as_secs()
        || (age.as_secs() == ACTIVATION_TOKEN_MAX_AGE.as_secs() && age.subsec_nanos() == 0)
}

/// Walks subsurface parentage to find the root [`WlSurface`] for `surface`.
fn root_surface_of(surface: &WlSurface) -> WlSurface {
    let mut current = surface.clone();
    while let Some(parent) = compositor::get_parent(&current) {
        current = parent;
    }
    current
}

/// Checks whether `surface` is alive and its root surface is currently mapped in `Space` or any
/// output's layer map.
fn is_inhibitor_surface_active(state: &CompositorState, surface: &WlSurface) -> bool {
    if !surface.alive() {
        return false;
    }

    let root = root_surface_of(surface);
    let mapped_in_window = state
        .desktop
        .space
        .elements()
        .any(|window| window.wl_surface().as_deref() == Some(&root));
    if mapped_in_window {
        return true;
    }

    state.desktop.outputs.values().any(|output| {
        let map = layer_map_for_output(output);
        map.layers().any(|layer| layer.wl_surface() == &root)
    })
}

impl PrimarySelectionHandler for CompositorState {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.protocols.primary_selection
    }
}

impl IdleInhibitHandler for CompositorState {
    fn inhibit(&mut self, surface: WlSurface) {
        self.protocols.idle_inhibitors.add(surface);
        debug!(
            active_count = self.protocols.idle_inhibitors.surfaces().len(),
            "registered zwp_idle_inhibit_v1 inhibitor"
        );
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        let removed = self.protocols.idle_inhibitors.remove_one(&surface);
        debug!(
            removed,
            remaining = self.protocols.idle_inhibitors.surfaces().len(),
            "released zwp_idle_inhibit_v1 inhibitor"
        );
    }
}

impl XdgActivationHandler for CompositorState {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.protocols.xdg_activation
    }

    fn token_created(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        self.protocols
            .xdg_activation
            .retain_tokens(|_, existing| is_activation_token_fresh(existing.timestamp.elapsed()));
        debug!(app_id = ?data.app_id, "created xdg_activation_v1 token");
        true
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        self.protocols.xdg_activation.remove_token(&token);
        self.protocols
            .xdg_activation
            .retain_tokens(|_, existing| is_activation_token_fresh(existing.timestamp.elapsed()));

        let age = token_data.timestamp.elapsed();
        if !is_activation_token_fresh(age) {
            debug!(
                age_ms = age.as_millis(),
                app_id = ?token_data.app_id,
                "ignoring expired xdg_activation_v1 token"
            );
            return;
        }

        if !surface.alive() {
            debug!("ignoring xdg_activation_v1 request for dead surface");
            return;
        }

        if self.has_exclusive_layer_focus() {
            debug!(
                app_id = ?token_data.app_id,
                "deferring xdg_activation_v1 focus request while exclusive layer HUD is active"
            );
            return;
        }

        let root = root_surface_of(&surface);
        let Some(window_id) = self.window_id_for_surface(&root) else {
            debug!(
                app_id = ?token_data.app_id,
                "ignoring xdg_activation_v1 request for unmapped surface"
            );
            return;
        };

        let serial = SERIAL_COUNTER.next_serial();
        self.raise_and_focus_window(window_id, serial);
        debug!(
            ?window_id,
            app_id = ?token_data.app_id,
            "focused window via xdg_activation_v1"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_token_freshness_enforces_ten_second_window() {
        assert!(is_activation_token_fresh(Duration::ZERO));
        assert!(is_activation_token_fresh(Duration::from_secs(5)));
        assert!(is_activation_token_fresh(ACTIVATION_TOKEN_MAX_AGE));
        assert!(!is_activation_token_fresh(
            ACTIVATION_TOKEN_MAX_AGE + Duration::from_nanos(1)
        ));
        assert!(!is_activation_token_fresh(Duration::from_secs(30)));
    }

    #[test]
    fn idle_inhibit_tracker_starts_empty_and_cleans_up_cleanly() {
        let mut tracker = IdleInhibitTracker::default();
        assert_eq!(tracker.surfaces(), &[] as &[WlSurface]);
        assert_eq!(tracker.cleanup_dead(), 0);
    }
}
