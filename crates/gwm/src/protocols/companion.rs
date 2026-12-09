//! Daily-driver Wayland companion protocols (`Milestone 3B.3`):
//!
//! - `wp_viewporter` (`ViewporterState`) — sub-pixel source cropping and destination scaling.
//! - `wp_single_pixel_buffer_v1` (`SinglePixelBufferState`) — zero-SHM solid color buffers.
//! - `zwp_primary_selection_v1` (`PrimarySelectionState` + `PrimarySelectionHandler`) — middle-click
//!   paste, sharing `SelectionHandler` cleanly with `xwayland.rs` for X11↔Wayland bridging.
//! - `zwp_idle_inhibit_v1` (`IdleInhibitManagerState` + `IdleInhibitHandler`) — tracks active
//!   inhibiting surfaces so `backend/udev.rs`'s built-in idle DPMS timer and `ext-idle-notify-v1`
//!   pause during video playback or presentations.
//! - `xdg_activation_v1` (`XdgActivationState` + `XdgActivationHandler`) — focus-steal-validated
//!   window activation supporting pre-map `pending_toplevels`, exclusive HUD deferral, and
//!   window urgency / attention state.

use std::time::Duration;

use smithay::desktop::layer_map_for_output;
use smithay::input::Seat;
use smithay::reexports::wayland_server::Resource;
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

use crate::protocols::session_lock;
use crate::state::{CompositorState, PendingActivation};

/// Maximum age of an `xdg_activation_v1` token before it is treated as expired and ignored.
pub(crate) const ACTIVATION_TOKEN_MAX_AGE: Duration = Duration::from_secs(10);

/// Focus-steal authorization marker attached to [`XdgActivationTokenData::user_data`] at
/// `token_created` time.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct TokenAuthorization(bool);

/// Resolution outcome for an `xdg_activation_v1::activate` request.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum ActivationDisposition {
    /// Target surface is a pending `xdg_toplevel` and the request is authorized to focus on map.
    QueuePendingFocus,
    /// Target surface is a pending `xdg_toplevel` that should map marked urgent without stealing focus.
    QueuePendingUrgent,
    /// Target surface is an already-mapped window and the request is authorized to steal focus now.
    FocusNow,
    /// Target surface is an already-mapped window that should be marked urgent without stealing focus.
    MarkUrgent,
    /// Target surface is neither pending nor mapped.
    Ignore,
}

/// Pure focus-steal authorization predicate evaluated at `xdg_activation_v1::token_created`.
///
/// Requires a valid recent input serial on the seat, a requesting client matching the currently
/// focused surface's client (window or layer HUD), and — when the client supplies a requesting
/// surface — that the surface is alive and owned by the requesting client.
#[must_use]
pub(crate) const fn is_activation_token_authorized(
    has_valid_serial: bool,
    requesting_client_matches_focus: bool,
    surface_valid_for_client: bool,
) -> bool {
    has_valid_serial && requesting_client_matches_focus && surface_valid_for_client
}

/// Target surface classification for an `xdg_activation_v1::activate` request.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum ActivationTarget {
    /// Surface belongs to an unmapped pending `xdg_toplevel` awaiting initial commit.
    PendingToplevel,
    /// Surface belongs to an already-mapped managed window.
    MappedWindow,
    /// Surface is neither pending nor mapped.
    Unknown,
}

/// Compositor focus-steal policy context evaluated during `xdg_activation_v1::activate`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct ActivationContext {
    pub(crate) focus_authorized: bool,
    pub(crate) exclusive_layer_open: bool,
    pub(crate) session_locked: bool,
}

/// Pure policy resolver deciding whether an activation request should focus immediately, queue
/// focus/urgency for a pending toplevel, or mark an already-mapped window urgent.
#[must_use]
pub(crate) const fn resolve_activation_disposition(
    target: ActivationTarget,
    ctx: ActivationContext,
) -> ActivationDisposition {
    let can_steal_focus = ctx.focus_authorized && !ctx.exclusive_layer_open && !ctx.session_locked;
    match target {
        ActivationTarget::PendingToplevel => {
            if can_steal_focus {
                ActivationDisposition::QueuePendingFocus
            } else {
                ActivationDisposition::QueuePendingUrgent
            }
        }
        ActivationTarget::MappedWindow => {
            if can_steal_focus {
                ActivationDisposition::FocusNow
            } else {
                ActivationDisposition::MarkUrgent
            }
        }
        ActivationTarget::Unknown => ActivationDisposition::Ignore,
    }
}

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

/// Prunes dead `zwp_idle_inhibit_v1` surfaces (call during periodic dead-surface cleanup) and
/// synchronizes `ext-idle-notify-v1`'s inhibition state.
pub(crate) fn cleanup_dead_idle_inhibitors(state: &mut CompositorState) {
    let pruned = state.protocols.idle_inhibitors.cleanup_dead();
    if pruned > 0 {
        debug!(pruned, "pruned dead idle inhibitor surfaces");
    }
    session_lock::sync_idle_notifier_inhibition(state);
}

/// Returns `true` when at least one alive, mapped surface currently holds a `zwp_idle_inhibit_v1`
/// inhibitor (including video subsurfaces parented to a mapped window or layer surface).
///
/// Consumed by `backend/udev.rs` and `ext-idle-notify-v1` to pause idle timers during playback.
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
        session_lock::sync_idle_notifier_inhibition(self);
        debug!(
            active_count = self.protocols.idle_inhibitors.surfaces().len(),
            "registered zwp_idle_inhibit_v1 inhibitor"
        );
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        let removed = self.protocols.idle_inhibitors.remove_one(&surface);
        session_lock::sync_idle_notifier_inhibition(self);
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

        let has_valid_serial = data.serial.as_ref().is_some_and(|(serial, wl_seat)| {
            Seat::<Self>::from_resource(wl_seat).is_some() && self.is_recent_input_serial(*serial)
        });

        let keyboard_client = self
            .seat
            .get_keyboard()
            .and_then(|keyboard| keyboard.current_focus())
            .and_then(|target| {
                self.display_handle
                    .get_client(target.wl_surface_ref().id())
                    .ok()
            })
            .map(|client| client.id());
        let pointer_client = self
            .seat
            .get_pointer()
            .and_then(|pointer| pointer.current_focus())
            .and_then(|surface| self.display_handle.get_client(surface.id()).ok())
            .map(|client| client.id());
        let requesting_client_matches_focus = data.client_id.as_ref().is_some_and(|cid| {
            keyboard_client.as_ref() == Some(cid) || pointer_client.as_ref() == Some(cid)
        });

        let surface_valid_for_client = match data.surface.as_ref() {
            None => true,
            Some(req_surface) => {
                req_surface.alive()
                    && self
                        .display_handle
                        .get_client(req_surface.id())
                        .ok()
                        .map(|client| client.id())
                        .is_some_and(|sid| data.client_id.as_ref() == Some(&sid))
            }
        };

        let authorized = is_activation_token_authorized(
            has_valid_serial,
            requesting_client_matches_focus,
            surface_valid_for_client,
        );
        data.user_data
            .insert_if_missing_threadsafe(|| TokenAuthorization(authorized));

        debug!(
            app_id = ?data.app_id,
            has_valid_serial,
            requesting_client_matches_focus,
            surface_valid_for_client,
            authorized,
            "created xdg_activation_v1 token"
        );
        // Keep tracking unauthorized tokens so they still raise window urgency/attention.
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

        let focus_authorized = token_data
            .user_data
            .get::<TokenAuthorization>()
            .map_or_else(|| token_data.client_id.is_none(), |auth| auth.0);

        let root = root_surface_of(&surface);
        let mapped_window = self.window_id_for_surface(&root);
        let target = if self.has_pending_toplevel(&root) {
            ActivationTarget::PendingToplevel
        } else if mapped_window.is_some() {
            ActivationTarget::MappedWindow
        } else {
            ActivationTarget::Unknown
        };
        let disposition = resolve_activation_disposition(
            target,
            ActivationContext {
                focus_authorized,
                exclusive_layer_open: self.has_exclusive_layer_focus(),
                session_locked: self.is_session_locked(),
            },
        );

        match disposition {
            ActivationDisposition::QueuePendingFocus => {
                self.queue_pending_toplevel_activation(&root, PendingActivation::Focus);
                debug!(
                    app_id = ?token_data.app_id,
                    "queued authorized xdg_activation_v1 focus for pending toplevel"
                );
            }
            ActivationDisposition::QueuePendingUrgent => {
                self.queue_pending_toplevel_activation(&root, PendingActivation::Urgent);
                debug!(
                    app_id = ?token_data.app_id,
                    focus_authorized,
                    "queued xdg_activation_v1 urgency for pending toplevel"
                );
            }
            ActivationDisposition::FocusNow => {
                if let Some(window_id) = mapped_window {
                    let serial = SERIAL_COUNTER.next_serial();
                    self.raise_and_focus_window(window_id, serial);
                    debug!(
                        ?window_id,
                        app_id = ?token_data.app_id,
                        "focused window via authorized xdg_activation_v1"
                    );
                }
            }
            ActivationDisposition::MarkUrgent => {
                if let Some(window_id) = mapped_window {
                    let needs_attention = self.core.windows.focused() != Some(window_id)
                        || self.has_exclusive_layer_focus()
                        || self.is_session_locked();
                    if needs_attention {
                        let _ = self.set_window_urgent(window_id, true);
                    }
                    debug!(
                        ?window_id,
                        app_id = ?token_data.app_id,
                        focus_authorized,
                        needs_attention,
                        "marked window urgent via xdg_activation_v1"
                    );
                }
            }
            ActivationDisposition::Ignore => {
                debug!(
                    app_id = ?token_data.app_id,
                    "ignoring xdg_activation_v1 request for unknown unmapped surface"
                );
            }
        }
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
    fn activation_token_authorization_requires_serial_focus_and_valid_surface() {
        assert!(is_activation_token_authorized(true, true, true));
        assert!(!is_activation_token_authorized(false, true, true));
        assert!(!is_activation_token_authorized(true, false, true));
        assert!(!is_activation_token_authorized(true, true, false));
        assert!(!is_activation_token_authorized(false, false, false));
    }

    #[test]
    fn activation_disposition_routes_pending_hud_lock_and_unauthorized_requests_cleanly() {
        let authorized_open = ActivationContext {
            focus_authorized: true,
            exclusive_layer_open: false,
            session_locked: false,
        };
        let unauthorized = ActivationContext {
            focus_authorized: false,
            exclusive_layer_open: false,
            session_locked: false,
        };
        let hud_open = ActivationContext {
            focus_authorized: true,
            exclusive_layer_open: true,
            session_locked: false,
        };
        let locked = ActivationContext {
            focus_authorized: true,
            exclusive_layer_open: false,
            session_locked: true,
        };

        // Pending toplevel + authorized + desktop unlocked/no HUD -> queue focus on map.
        assert_eq!(
            resolve_activation_disposition(ActivationTarget::PendingToplevel, authorized_open),
            ActivationDisposition::QueuePendingFocus
        );
        // Pending toplevel + unauthorized -> queue urgency on map (never silently drop).
        assert_eq!(
            resolve_activation_disposition(ActivationTarget::PendingToplevel, unauthorized),
            ActivationDisposition::QueuePendingUrgent
        );
        // Pending toplevel + authorized while exclusive layer HUD is open -> queue urgency.
        assert_eq!(
            resolve_activation_disposition(ActivationTarget::PendingToplevel, hud_open),
            ActivationDisposition::QueuePendingUrgent
        );
        // Pending toplevel + authorized while session locked -> queue urgency.
        assert_eq!(
            resolve_activation_disposition(ActivationTarget::PendingToplevel, locked),
            ActivationDisposition::QueuePendingUrgent
        );

        // Mapped window + authorized + desktop active -> focus immediately.
        assert_eq!(
            resolve_activation_disposition(ActivationTarget::MappedWindow, authorized_open),
            ActivationDisposition::FocusNow
        );
        // Mapped window + unauthorized -> mark urgent instead of stealing focus.
        assert_eq!(
            resolve_activation_disposition(ActivationTarget::MappedWindow, unauthorized),
            ActivationDisposition::MarkUrgent
        );
        // Mapped window + authorized while HUD open -> mark urgent instead of silently dropping.
        assert_eq!(
            resolve_activation_disposition(ActivationTarget::MappedWindow, hud_open),
            ActivationDisposition::MarkUrgent
        );
        // Mapped window + authorized while locked -> mark urgent without stealing lock focus.
        assert_eq!(
            resolve_activation_disposition(ActivationTarget::MappedWindow, locked),
            ActivationDisposition::MarkUrgent
        );

        // Unknown surface -> ignore.
        assert_eq!(
            resolve_activation_disposition(ActivationTarget::Unknown, authorized_open),
            ActivationDisposition::Ignore
        );
    }

    #[test]
    fn idle_inhibit_tracker_starts_empty_and_cleans_up_cleanly() {
        let mut tracker = IdleInhibitTracker::default();
        assert_eq!(tracker.surfaces(), &[] as &[WlSurface]);
        assert_eq!(tracker.cleanup_dead(), 0);
    }
}
