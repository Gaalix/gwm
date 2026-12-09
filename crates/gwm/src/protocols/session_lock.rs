//! Manual-only session lock (`ext-session-lock-v1`) and informational idle notifications
//! (`ext-idle-notify-v1`).
//!
//! **CRITICAL INVARIANT**:
//! Screen locking is **strictly manual-only**. Neither `ext-idle-notify-v1` nor any compositor
//! idle/DPMS timer or suspend path may ever automatically spawn a locker or lock the session.
//! Idle notifications exist purely so apps and optional OLED dimming can observe activity while
//! respecting `zwp_idle_inhibit_v1`.

use gwm_core::{
    KeyAction, LogicalPoint, LogicalRect, MonitorRole, OutputId, OutputPresence, Topology,
};
use slotmap::SecondaryMap;
use smithay::desktop::WindowSurfaceType;
use smithay::desktop::utils::under_from_surface_tree;
use smithay::input::pointer::MotionEvent;
use smithay::output::Output;
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Serial, Size};
use smithay::wayland::compositor;
use smithay::wayland::idle_notify::{IdleNotifierHandler, IdleNotifierState};
use smithay::wayland::session_lock::{
    LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker,
};
use tracing::{debug, info, warn};

use crate::protocols::{KeyboardFocusTarget, companion, pointer_constraints, security};
use crate::state::{CompositorState, to_smithay_point};

/// Lifecycle phase of an active `ext-session-lock-v1` lock session.
#[derive(Debug, Default)]
enum SessionLockPhase {
    /// Desktop is unlocked and renders normally.
    #[default]
    Unlocked,
    /// Lock requested by client; desktop rendering is already suppressed (`#000000` / lock
    /// surfaces only) while waiting to send `ext_session_lock_v1::locked` once lock surfaces
    /// are configured or all active outputs have presented a cleared frame.
    Locking(SessionLocker),
    /// Session is actively locked and `ext_session_lock_v1::locked` has been sent.
    Locked,
}

/// Runtime lockscreen tracking stored inside [`crate::state::ProtocolState`].
#[derive(Debug, Default)]
pub(crate) struct SessionLockRuntimeState {
    phase: SessionLockPhase,
    lock_surfaces: SecondaryMap<OutputId, LockSurface>,
    cleared_outputs: Vec<OutputId>,
}

impl SessionLockRuntimeState {
    /// Returns `true` whenever a session lock is engaging (`Locking`) or active (`Locked`).
    #[must_use]
    pub(crate) const fn is_locked(&self) -> bool {
        !matches!(self.phase, SessionLockPhase::Unlocked)
    }

    /// Returns the alive [`LockSurface`] assigned to `output_id`, if any.
    #[must_use]
    pub(crate) fn lock_surface_for(&self, output_id: OutputId) -> Option<&LockSurface> {
        self.lock_surfaces
            .get(output_id)
            .filter(|surface| surface.alive())
    }

    /// Resolves the [`OutputId`] owning `surface` (walking subsurfaces up to the root lock surface).
    #[must_use]
    pub(crate) fn output_for_surface(&self, surface: &WlSurface) -> Option<OutputId> {
        let mut root = surface.clone();
        while let Some(parent) = compositor::get_parent(&root) {
            root = parent;
        }
        self.lock_surfaces
            .iter()
            .find_map(|(output_id, lock_surface)| {
                (lock_surface.alive() && lock_surface.wl_surface() == &root).then_some(output_id)
            })
    }

    /// Returns `true` if `surface` (or its root surface) belongs to an active lock surface.
    #[must_use]
    pub(crate) fn is_lock_surface(&self, surface: &WlSurface) -> bool {
        self.output_for_surface(surface).is_some()
    }

    /// Resolves the preferred alive lock surface to receive keyboard focus:
    /// 1. Lock surface on the output currently containing `pointer_location`.
    /// 2. Lock surface on the primary output (`DP-1`).
    /// 3. Any alive lock surface.
    #[must_use]
    pub(crate) fn preferred_keyboard_surface(
        &self,
        topology: &Topology,
        pointer_location: LogicalPoint,
    ) -> Option<WlSurface> {
        if let Some((output_id, _)) = topology.output_at(pointer_location)
            && let Some(surface) = self.lock_surface_for(output_id)
        {
            return Some(surface.wl_surface().clone());
        }
        if let Some((primary_id, _)) = topology.output_by_role(MonitorRole::Primary)
            && let Some(surface) = self.lock_surface_for(primary_id)
        {
            return Some(surface.wl_surface().clone());
        }
        self.lock_surfaces
            .values()
            .find(|surface| surface.alive())
            .map(|surface| surface.wl_surface().clone())
    }

    /// Removes dead lock surfaces while intentionally keeping `Locked` active so a crashed locker
    /// never leaks desktop windows (rendering stays solid `#000000` per `ext-session-lock-v1`).
    pub(crate) fn cleanup_dead(&mut self) -> bool {
        let before = self.lock_surfaces.len();
        self.lock_surfaces.retain(|_, surface| surface.alive());
        self.lock_surfaces.len() != before
    }

    /// Sends `ext_session_lock_v1::locked` when `phase` is `Locking` and every active output in
    /// `topology` either has a configured lock surface or has already rendered a cleared frame.
    pub(crate) fn confirm_lock_if_ready(&mut self, topology: &Topology) -> bool {
        if !matches!(self.phase, SessionLockPhase::Locking(_)) {
            return false;
        }
        let active_outputs: Vec<OutputId> = topology
            .iter()
            .filter_map(|(id, record)| (record.presence == OutputPresence::Active).then_some(id))
            .collect();
        let configured_outputs: Vec<OutputId> = self
            .lock_surfaces
            .iter()
            .filter_map(|(id, surface)| surface.alive().then_some(id))
            .collect();
        if !is_lock_ready_to_confirm(&active_outputs, &configured_outputs, &self.cleared_outputs) {
            return false;
        }

        let prev = std::mem::replace(&mut self.phase, SessionLockPhase::Locked);
        if let SessionLockPhase::Locking(locker) = prev {
            locker.lock();
            info!(
                configured_surfaces = configured_outputs.len(),
                cleared_outputs = self.cleared_outputs.len(),
                "confirmed ext-session-lock-v1 lock"
            );
            return true;
        }
        false
    }

    /// Records that `output_id` has presented/rendered a cleared `#000000` (or lock-surface)
    /// frame while locking, confirming `locker.lock()` once all active outputs are covered.
    pub(crate) fn note_output_cleared(&mut self, output_id: OutputId, topology: &Topology) -> bool {
        if !matches!(self.phase, SessionLockPhase::Locking(_)) {
            return false;
        }
        if !self.cleared_outputs.contains(&output_id) {
            self.cleared_outputs.push(output_id);
        }
        self.confirm_lock_if_ready(topology)
    }

    /// Records that all active outputs have presented a cleared combined-canvas frame (`winit`).
    pub(crate) fn note_all_active_outputs_cleared(&mut self, topology: &Topology) -> bool {
        if !matches!(self.phase, SessionLockPhase::Locking(_)) {
            return false;
        }
        for (output_id, record) in topology.iter() {
            if record.presence == OutputPresence::Active
                && !self.cleared_outputs.contains(&output_id)
            {
                self.cleared_outputs.push(output_id);
            }
        }
        self.confirm_lock_if_ready(topology)
    }

    /// Re-sends `ext_session_lock_surface_v1::configure` if output logical dimensions changed
    /// while locked.
    pub(crate) fn reconfigure_outputs(&self, topology: &Topology) {
        if !self.is_locked() {
            return;
        }
        for (output_id, lock_surface) in &self.lock_surfaces {
            if !lock_surface.alive() {
                continue;
            }
            let Some(bounds) = topology
                .get(output_id)
                .map(|record| record.spec.logical_bounds)
            else {
                continue;
            };
            let size = lock_surface_size_for_bounds(bounds);
            lock_surface.with_pending_state(|pending| {
                pending.size = Some(size);
            });
            lock_surface.send_configure();
        }
    }

    fn begin_lock(&mut self, locker: SessionLocker) {
        self.phase = SessionLockPhase::Locking(locker);
        self.lock_surfaces.clear();
        self.cleared_outputs.clear();
    }

    fn clear_unlock(&mut self) {
        self.phase = SessionLockPhase::Unlocked;
        self.lock_surfaces.clear();
        self.cleared_outputs.clear();
    }
}

/// Pure predicate deciding whether a pending `ext-session-lock-v1` lock can emit `locked`.
///
/// Returns `true` when there are no active outputs (e.g. all displays are DPMS-parked) or every
/// active output has either a configured lock surface or a rendered cleared `#000000` frame.
#[must_use]
pub(crate) fn is_lock_ready_to_confirm(
    active_outputs: &[OutputId],
    configured_outputs: &[OutputId],
    cleared_outputs: &[OutputId],
) -> bool {
    active_outputs
        .iter()
        .all(|id| configured_outputs.contains(id) || cleared_outputs.contains(id))
}

/// Converts output logical bounds into the non-zero `(w, h)` size sent via
/// `ext_session_lock_surface_v1::configure`.
#[must_use]
pub(crate) fn lock_surface_size_for_bounds(bounds: LogicalRect) -> Size<u32, Logical> {
    let w = u32::try_from(bounds.w.max(1)).unwrap_or(1);
    let h = u32::try_from(bounds.h.max(1)).unwrap_or(1);
    Size::from((w, h))
}

/// Pure policy predicate deciding which compositor [`KeyAction`]s remain permitted while the
/// session is locked (`Ctrl+Alt+Fn` VT switching is always handled ahead of [`KeyAction`]).
#[must_use]
pub(crate) const fn is_key_action_allowed_while_locked(action: &KeyAction) -> bool {
    matches!(action, KeyAction::DpmsToggle)
}

/// Registers the `ext_session_lock_manager_v1` global, hidden from sandboxed clients.
pub(crate) fn init_session_lock(display_handle: &DisplayHandle) -> SessionLockManagerState {
    SessionLockManagerState::new::<CompositorState, _>(
        display_handle,
        security::client_allows_privileged_global,
    )
}

/// Registers the `ext_idle_notifier_v1` global on the compositor's protocol event loop.
///
/// Purely informational for apps/dimming: never triggers any automatic lockscreen.
pub(crate) fn init_idle_notifier(
    display_handle: &DisplayHandle,
    loop_handle: LoopHandle<'static, CompositorState>,
) -> IdleNotifierState<CompositorState> {
    IdleNotifierState::new(display_handle, loop_handle)
}

/// Synchronizes `ext-idle-notify-v1`'s inhibition state from live `zwp_idle_inhibit_v1` inhibitors.
pub(crate) fn sync_idle_notifier_inhibition(state: &mut CompositorState) {
    let inhibited = companion::has_active_idle_inhibitor(state);
    state.protocols.idle_notifier.set_is_inhibited(inhibited);
}

/// Handles a `wl_surface::commit` for an active `ext-session-lock-v1` surface.
///
/// Returns `true` when `surface` belongs to a tracked lock surface.
pub(crate) fn on_surface_commit(state: &mut CompositorState, surface: &WlSurface) -> bool {
    let Some(output_id) = state
        .protocols
        .session_lock_runtime
        .output_for_surface(surface)
    else {
        return false;
    };
    state.mark_output_dirty(output_id);
    if state.protocols.session_lock_runtime.is_locked() {
        let serial = SERIAL_COUNTER.next_serial();
        ensure_lock_keyboard_focus(state, serial);
    }
    true
}

/// Prunes dead lock surfaces during periodic cleanup (never unlocking on locker crash).
pub(crate) fn cleanup_dead_lock_surfaces(state: &mut CompositorState) {
    if state.protocols.session_lock_runtime.cleanup_dead() {
        state.mark_all_outputs_dirty();
        warn!("pruned dead ext-session-lock-v1 surface while session remains locked");
    }
}

/// Hit-tests `point` strictly against the active [`LockSurface`] on the output containing `point`.
#[must_use]
pub(crate) fn lock_surface_under(
    state: &CompositorState,
    point: LogicalPoint,
) -> Option<(WlSurface, Point<f64, Logical>, OutputId)> {
    let (output_id, record) = state.core.topology.output_at(point)?;
    let lock_surface = state
        .protocols
        .session_lock_runtime
        .lock_surface_for(output_id)?;
    let bounds = record.spec.logical_bounds;
    let local =
        Point::<f64, Logical>::new(point.x - f64::from(bounds.x), point.y - f64::from(bounds.y));
    let (surface, offset) = under_from_surface_tree(
        lock_surface.wl_surface(),
        local,
        (0, 0),
        WindowSurfaceType::ALL,
    )?;
    let origin = Point::<f64, Logical>::new(
        f64::from(bounds.x.saturating_add(offset.x)),
        f64::from(bounds.y.saturating_add(offset.y)),
    );
    Some((surface, origin, output_id))
}

/// Routes keyboard focus to the lock surface on `output_id` if one is alive.
pub(crate) fn focus_lock_surface_for_output(
    state: &mut CompositorState,
    output_id: OutputId,
    serial: Serial,
) {
    let Some(surface) = state
        .protocols
        .session_lock_runtime
        .lock_surface_for(output_id)
        .map(|s| s.wl_surface().clone())
    else {
        return;
    };
    if let Some(keyboard) = state.seat.get_keyboard()
        && keyboard
            .current_focus()
            .as_ref()
            .map(KeyboardFocusTarget::wl_surface_ref)
            != Some(&surface)
    {
        keyboard.set_focus(state, Some(KeyboardFocusTarget::Wayland(surface)), serial);
    }
}

/// Ensures keyboard focus points strictly to an alive lock surface (or `None` if no lock surface
/// exists yet) whenever the session is locked.
pub(crate) fn ensure_lock_keyboard_focus(state: &mut CompositorState, serial: Serial) {
    if !state.protocols.session_lock_runtime.is_locked() {
        return;
    }
    let Some(keyboard) = state.seat.get_keyboard() else {
        return;
    };
    let current_is_lock = keyboard
        .current_focus()
        .as_ref()
        .is_some_and(|target| {
            state
                .protocols
                .session_lock_runtime
                .is_lock_surface(target.wl_surface_ref())
        });
    if current_is_lock {
        return;
    }
    let target = state
        .protocols
        .session_lock_runtime
        .preferred_keyboard_surface(&state.core.topology, state.pointer_location);
    keyboard.set_focus(state, target.map(KeyboardFocusTarget::Wayland), serial);
}

impl SessionLockHandler for CompositorState {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.protocols.session_lock
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        if self.protocols.session_lock_runtime.is_locked() {
            debug!("rejecting duplicate ext-session-lock-v1 request while already locked");
            drop(confirmation);
            return;
        }

        let serial = SERIAL_COUNTER.next_serial();
        let time = self.clock.now().as_millis();

        // Cancel desktop interactive states cleanly so nothing leaks behind the lock.
        if self.core.switcher.is_active() {
            self.switcher_cancel(serial);
        }
        pointer_constraints::deactivate_active_constraint(self);
        self.set_hovered_ssd_button(None);
        self.last_titlebar_click = None;
        self.active_resize_window = None;
        self.pressed_pointer_buttons.clear();
        if let Some(mut grab) = self.active_popup_grab.take() {
            let _ = grab.ungrab(smithay::desktop::PopupUngrabStrategy::All);
        }
        if let Some(pointer) = self.seat.get_pointer() {
            if pointer.is_grabbed() {
                pointer.unset_grab(self, serial, time);
            }
            pointer.motion(
                self,
                None,
                &MotionEvent {
                    location: to_smithay_point(self.pointer_location),
                    serial,
                    time,
                },
            );
            pointer.frame(self);
        }
        if let Some(keyboard) = self.seat.get_keyboard() {
            if keyboard.is_grabbed() {
                keyboard.unset_grab(self);
            }
            keyboard.set_focus(self, None, serial);
        }

        self.protocols.screencopy.fail_all_pending();
        self.protocols.image_copy_capture.fail_all_pending();
        self.protocols.session_lock_runtime.begin_lock(confirmation);
        self.mark_all_outputs_dirty();
        let _ = self
            .protocols
            .session_lock_runtime
            .confirm_lock_if_ready(&self.core.topology);
        info!("engaged ext-session-lock-v1 session lock");
    }

    fn unlock(&mut self) {
        if !self.protocols.session_lock_runtime.is_locked() {
            return;
        }

        self.protocols.session_lock_runtime.clear_unlock();
        let serial = SERIAL_COUNTER.next_serial();

        // Restore keyboard focus to an alive exclusive layer surface or the MRU visible window.
        let exclusive_layer = self
            .layer_focus
            .as_ref()
            .filter(|focus| focus.exclusive && smithay::utils::IsAlive::alive(&focus.surface))
            .map(|focus| focus.surface.clone());

        if let Some(layer_surface) = exclusive_layer {
            if let Some(keyboard) = self.seat.get_keyboard() {
                keyboard.set_focus(
                    self,
                    Some(KeyboardFocusTarget::Wayland(layer_surface)),
                    serial,
                );
            }
        } else if let Some(window_id) = self.core.windows.focused_visible() {
            self.apply_focus_to_window(window_id, serial);
        } else if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, None, serial);
        }

        crate::input::refresh_pointer_focus_after_unlock(self);
        self.mark_all_outputs_dirty();
        info!("released ext-session-lock-v1 session lock and restored desktop focus");
    }

    fn new_surface(&mut self, surface: LockSurface, wl_output: WlOutput) {
        let Some(output_id) =
            Output::from_resource(&wl_output).and_then(|output| Self::output_id_of(&output))
        else {
            warn!("ignoring ext-session-lock-v1 surface for unknown wl_output");
            return;
        };
        let Some(bounds) = self
            .core
            .topology
            .get(output_id)
            .map(|record| record.spec.logical_bounds)
        else {
            warn!(
                ?output_id,
                "ignoring ext-session-lock-v1 surface for unmapped output"
            );
            return;
        };

        let size = lock_surface_size_for_bounds(bounds);
        surface.with_pending_state(|pending| {
            pending.size = Some(size);
        });
        // Note: Smithay immediately invokes `lock_surface.send_configure()` right after
        // `SessionLockHandler::new_surface` returns.
        self.protocols
            .session_lock_runtime
            .lock_surfaces
            .insert(output_id, surface);

        let serial = SERIAL_COUNTER.next_serial();
        ensure_lock_keyboard_focus(self, serial);
        self.mark_output_dirty(output_id);
        let _ = self
            .protocols
            .session_lock_runtime
            .confirm_lock_if_ready(&self.core.topology);
        debug!(?output_id, ?size, "configured ext-session-lock-v1 surface");
    }
}

impl IdleNotifierHandler for CompositorState {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.protocols.idle_notifier
    }
}

#[cfg(test)]
mod tests {
    use gwm_core::{OverlayKind, SnapPreset};

    use super::*;

    #[test]
    fn lock_confirmation_readiness_requires_every_active_output_covered() {
        let topology = Topology::hardware_default();
        let outputs: Vec<OutputId> = topology.iter().map(|(id, _)| id).collect();
        let dp1 = outputs[0];
        let hdmi = outputs[1];

        // Zero active outputs (e.g. all DPMS-parked) confirms immediately.
        assert!(is_lock_ready_to_confirm(&[], &[], &[]));

        // Neither configured nor cleared yet -> not ready.
        assert!(!is_lock_ready_to_confirm(&[dp1, hdmi], &[], &[]));

        // Only one of two active outputs configured -> not ready yet.
        assert!(!is_lock_ready_to_confirm(&[dp1, hdmi], &[dp1], &[]));

        // Both active outputs configured -> ready.
        assert!(is_lock_ready_to_confirm(&[dp1, hdmi], &[dp1, hdmi], &[]));

        // One configured + one cleared black frame -> ready.
        assert!(is_lock_ready_to_confirm(&[dp1, hdmi], &[dp1], &[hdmi]));

        // Both cleared black frames (locker waits for `locked` before `get_lock_surface`) -> ready.
        assert!(is_lock_ready_to_confirm(&[dp1, hdmi], &[], &[dp1, hdmi]));
    }

    #[test]
    fn lock_surface_size_clamps_non_positive_bounds_to_minimum_one() {
        assert_eq!(
            lock_surface_size_for_bounds(LogicalRect::new(0, 0, 2560, 1440)),
            Size::from((2560_u32, 1440_u32))
        );
        assert_eq!(
            lock_surface_size_for_bounds(LogicalRect::new(2560, 180, 1920, 1080)),
            Size::from((1920_u32, 1080_u32))
        );
        assert_eq!(
            lock_surface_size_for_bounds(LogicalRect::new(0, 0, 0, -5)),
            Size::from((1_u32, 1_u32))
        );
    }

    #[test]
    fn locked_session_suppresses_normal_keybindings_except_dpms() {
        assert!(is_key_action_allowed_while_locked(&KeyAction::DpmsToggle));

        let blocked = [
            KeyAction::SpawnTerminal,
            KeyAction::SpawnLauncher,
            KeyAction::Spawn(String::from("foot")),
            KeyAction::CloseFocused,
            KeyAction::Quit,
            KeyAction::ReloadConfig,
            KeyAction::SwapOutputs,
            KeyAction::ToggleFullscreen,
            KeyAction::ToggleMaximize,
            KeyAction::Snap(SnapPreset::HalfLeft),
            KeyAction::ScreenshotRegion,
            KeyAction::ScreenshotOutput,
            KeyAction::LockScreen,
            KeyAction::ToggleOverlay {
                overlay: OverlayKind::CommandPalette,
                mode: None,
            },
        ];
        for action in &blocked {
            assert!(
                !is_key_action_allowed_while_locked(action),
                "{action:?} must be suppressed while session is locked"
            );
        }
    }
}
