//! `zwp_xwayland_keyboard_grab_manager_v1` (`xwayland-keyboard-grab-unstable-v1`) support.
//!
//! Allows fullscreen X11 games, VMs, and remote-desktop clients running under `XWayland` to
//! capture global keyboard shortcuts (such as `Super`, `Alt+Tab`, and function keys) while
//! focused, without ever trapping the user out of hardware VT switching (`Ctrl+Alt+Fn`).

use smithay::backend::input::{KeyState, Keycode};
use smithay::input::Seat;
use smithay::input::keyboard::{
    GrabStartData, KeyboardGrab, KeyboardHandle, KeyboardInnerHandle, ModifiersState,
};
use smithay::reexports::wayland_protocols::xwayland::keyboard_grab::zv1::server::zwp_xwayland_keyboard_grab_v1::ZwpXwaylandKeyboardGrabV1;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, SERIAL_COUNTER, Serial};
use smithay::wayland::xwayland_keyboard_grab::{
    XWaylandKeyboardGrab, XWaylandKeyboardGrabHandler,
};
use tracing::debug;

use crate::protocols::{KeyboardFocusTarget, xwayland};
use crate::state::CompositorState;

/// Active `zwp_xwayland_keyboard_grab_v1` binding tracked alongside the seat's [`KeyboardGrab`].
#[derive(Clone, Debug)]
struct ActiveGrab {
    surface: WlSurface,
    grab: ZwpXwaylandKeyboardGrabV1,
}

impl ActiveGrab {
    fn is_live(&self) -> bool {
        self.grab.is_alive() && self.surface.alive()
    }
}

/// Tracks the currently installed `XWayland` keyboard grab so `input.rs` can bypass compositor
/// keybindings without re-entering or deadlocking [`KeyboardHandle`].
#[derive(Clone, Debug, Default)]
pub(crate) struct XWaylandKeyboardGrabTracker {
    active: Option<ActiveGrab>,
}

impl XWaylandKeyboardGrabTracker {
    /// Records `surface` and `grab` as the active `XWayland` keyboard grab.
    fn set(&mut self, surface: WlSurface, grab: ZwpXwaylandKeyboardGrabV1) {
        self.active = Some(ActiveGrab { surface, grab });
    }

    /// Clears the tracked grab if it matches `grab`.
    fn clear_if_matching(&mut self, grab: &ZwpXwaylandKeyboardGrabV1) {
        if self
            .active
            .as_ref()
            .is_some_and(|active| &active.grab == grab)
        {
            self.active = None;
        }
    }

    /// Prunes a dead grab (destroyed protocol resource or dead surface).
    ///
    /// Returns `true` if a stale entry was removed.
    fn prune_if_dead(&mut self) -> bool {
        if self.active.as_ref().is_some_and(|active| !active.is_live()) {
            self.active = None;
            return true;
        }
        false
    }

    /// Returns the live grabbing surface, if any.
    fn live_surface(&self) -> Option<&WlSurface> {
        self.active
            .as_ref()
            .filter(|active| active.is_live())
            .map(|active| &active.surface)
    }
}

/// Thin [`KeyboardGrab`] wrapper around Smithay's [`XWaylandKeyboardGrab`] that keeps
/// [`XWaylandKeyboardGrabTracker`] synchronized on grab release, replacement, or surface death.
struct TrackedXWaylandKeyboardGrab {
    inner: XWaylandKeyboardGrab<CompositorState>,
    surface: WlSurface,
}

impl KeyboardGrab<CompositorState> for TrackedXWaylandKeyboardGrab {
    fn input(
        &mut self,
        data: &mut CompositorState,
        handle: &mut KeyboardInnerHandle<'_, CompositorState>,
        keycode: Keycode,
        state: KeyState,
        modifiers: Option<ModifiersState>,
        serial: Serial,
        time: u32,
    ) {
        if !self.inner.grab().is_alive() || !self.surface.alive() {
            data.protocols
                .xwayland_keyboard_grab_tracker
                .clear_if_matching(self.inner.grab());
            handle.unset_grab(self, data, serial, false);
            handle.input(data, keycode, state, modifiers, serial, time);
            return;
        }

        handle.set_focus(data, self.inner.start_data().focus.clone(), serial);
        handle.input(data, keycode, state, modifiers, serial, time);
    }

    fn set_focus(
        &mut self,
        data: &mut CompositorState,
        handle: &mut KeyboardInnerHandle<'_, CompositorState>,
        focus: Option<KeyboardFocusTarget>,
        serial: Serial,
    ) {
        if !self.inner.grab().is_alive() || !self.surface.alive() {
            data.protocols
                .xwayland_keyboard_grab_tracker
                .clear_if_matching(self.inner.grab());
            handle.unset_grab(self, data, serial, false);
            handle.set_focus(data, focus, serial);
        }
    }

    fn start_data(&self) -> &GrabStartData<CompositorState> {
        self.inner.start_data()
    }

    fn unset(&mut self, data: &mut CompositorState) {
        data.protocols
            .xwayland_keyboard_grab_tracker
            .clear_if_matching(self.inner.grab());
        self.inner.unset(data);
        debug!("released XWayland keyboard grab");
    }
}

impl XWaylandKeyboardGrabHandler for CompositorState {
    fn grab(&mut self, surface: WlSurface, seat: Seat<Self>, grab: XWaylandKeyboardGrab<Self>) {
        if self.has_exclusive_layer_focus() {
            debug!("ignoring XWayland keyboard grab while exclusive layer HUD is active");
            return;
        }
        let Some(keyboard) = seat.get_keyboard() else {
            return;
        };
        let grab_resource = grab.grab().clone();
        self.protocols
            .xwayland_keyboard_grab_tracker
            .set(surface.clone(), grab_resource);
        let tracked = TrackedXWaylandKeyboardGrab {
            inner: grab,
            surface,
        };
        keyboard.set_grab(self, tracked, SERIAL_COUNTER.next_serial());
        debug!("activated XWayland keyboard grab");
    }

    fn keyboard_focus_for_xsurface(&self, surface: &WlSurface) -> Option<Self::KeyboardFocus> {
        if !(surface.alive() && xwayland::is_xwayland_surface(surface)) {
            return None;
        }
        Some(
            xwayland::find_x11_surface_by_wl_surface(self, surface).map_or_else(
                || KeyboardFocusTarget::Wayland(surface.clone()),
                |x11| KeyboardFocusTarget::x11(x11, surface.clone()),
            ),
        )
    }
}

/// Pure policy predicate deciding whether compositor keybindings should be bypassed for a key press.
///
/// VT switching (`Ctrl+Alt+Fn`) is NEVER bypassed so a grabbing X11 client can never trap the user.
/// All other compositor shortcuts (including `Super`, `Alt+Tab`, launcher/palette, and window ops)
/// are bypassed only when the focused X11 surface holds a live keyboard grab, the keyboard is
/// currently grabbed, and no exclusive layer HUD owns focus.
#[must_use]
pub(crate) const fn should_bypass_compositor_keybindings(
    focused_surface_holds_live_grab: bool,
    keyboard_is_grabbed: bool,
    exclusive_layer_focus: bool,
) -> bool {
    focused_surface_holds_live_grab && keyboard_is_grabbed && !exclusive_layer_focus
}

/// Evaluates whether the focused X11 surface currently holds an active `XWayland` keyboard grab
/// and prunes any dead grab before [`KeyboardHandle::input`] locks internal seat state.
///
/// Must be called BEFORE `keyboard.input(...)` to avoid re-entering [`KeyboardHandle`]'s mutex.
pub(crate) fn is_active_keyboard_grab(
    state: &mut CompositorState,
    keyboard: &KeyboardHandle<CompositorState>,
) -> bool {
    if state
        .protocols
        .xwayland_keyboard_grab_tracker
        .prune_if_dead()
        && keyboard.is_grabbed()
    {
        keyboard.unset_grab(state);
    }

    let keyboard_is_grabbed = keyboard.is_grabbed();
    let focused_surface = keyboard.current_focus();
    let focused_surface_holds_live_grab = state
        .protocols
        .xwayland_keyboard_grab_tracker
        .live_surface()
        .is_some_and(|grab_surface| {
            focused_surface
                .as_ref()
                .map(KeyboardFocusTarget::wl_surface_ref)
                == Some(grab_surface)
        });

    should_bypass_compositor_keybindings(
        focused_surface_holds_live_grab,
        keyboard_is_grabbed,
        state.has_exclusive_layer_focus(),
    )
}

/// Prunes a dead `XWayland` keyboard grab during periodic dead-window cleanup so keyboard focus
/// can never stay wedged on a destroyed X11 surface.
pub(crate) fn cleanup_dead_grab(state: &mut CompositorState) {
    if state
        .protocols
        .xwayland_keyboard_grab_tracker
        .prune_if_dead()
        && let Some(keyboard) = state.seat.get_keyboard()
        && keyboard.is_grabbed()
    {
        keyboard.unset_grab(state);
        debug!("pruned dead XWayland keyboard grab");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bypass_policy_requires_live_focused_grab_without_exclusive_layer() {
        // Active grab on focused X11 surface -> bypass compositor keybindings.
        assert!(should_bypass_compositor_keybindings(true, true, false));

        // No grab or grab surface does not match current focus -> do not bypass.
        assert!(!should_bypass_compositor_keybindings(false, false, false));
        assert!(!should_bypass_compositor_keybindings(false, true, false));

        // Keyboard grab already unset -> do not bypass.
        assert!(!should_bypass_compositor_keybindings(true, false, false));

        // Exclusive layer HUD owns focus -> do not bypass.
        assert!(!should_bypass_compositor_keybindings(true, true, true));
    }

    #[test]
    fn default_tracker_has_no_live_grab() {
        let mut tracker = XWaylandKeyboardGrabTracker::default();
        assert!(tracker.live_surface().is_none());
        assert!(!tracker.prune_if_dead());
    }
}
