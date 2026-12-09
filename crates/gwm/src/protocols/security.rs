//! Security context (`wp-security-context-v1`) and keyboard shortcut inhibition
//! (`zwp-keyboard-shortcuts-inhibit-v1`) protocol handlers.
//!
//! - `wp_security_context_manager_v1` allows sandbox engines (Flatpak, xdg-dbus-proxy,
//!   bubblewrap) to create isolated Wayland listening sockets whose accepted clients are tagged
//!   with [`SecurityContext`] inside [`ClientState`]. Privileged compositor globals
//!   (`wp_security_context_manager_v1`, `ext_session_lock_manager_v1`,
//!   `zwlr_data_control_manager_v1`, `ext_data_control_manager_v1`, `zwlr_screencopy_manager_v1`)
//!   are hidden from sandboxed clients via [`client_allows_privileged_global`].
//! - `zwp_keyboard_shortcuts_inhibit_manager_v1` allows focused surfaces (VMs, remote desktop
//!   viewers, fullscreen games) to request raw keyboard delivery without compositor keybinding
//!   interception, while keeping `Ctrl+Alt+Fn` VT switching and active session locks untouched.

use smithay::input::Seat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DisplayHandle};
use smithay::wayland::compositor;
use smithay::wayland::keyboard_shortcuts_inhibit::{
    KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitor,
    KeyboardShortcutsInhibitorSeat,
};
use smithay::wayland::security_context::{
    SecurityContext, SecurityContextHandler, SecurityContextListenerSource, SecurityContextState,
};
use tracing::{debug, warn};

use crate::state::{ClientState, CompositorState};

/// Pure privilege decision for Wayland globals gated by `wp_security_context_v1`.
#[must_use]
pub(crate) const fn should_allow_privileged_global(is_sandboxed: bool) -> bool {
    !is_sandboxed
}

/// Returns `true` when `client` connected through a `wp_security_context_v1` sandbox listener.
#[must_use]
pub(crate) fn is_sandboxed_client(client: &Client) -> bool {
    client
        .get_data::<ClientState>()
        .is_some_and(ClientState::is_sandboxed)
}

/// Global visibility filter (`GlobalDispatch::can_view` / Smithay global filter) denying
/// privileged compositor protocols to sandboxed `wp_security_context_v1` clients.
#[must_use]
pub(crate) fn client_allows_privileged_global(client: &Client) -> bool {
    should_allow_privileged_global(is_sandboxed_client(client))
}

/// Registers the `wp_security_context_manager_v1` global, hidden from already-sandboxed clients
/// as required by the `wp-security-context-v1` specification.
pub(crate) fn init_security_context(display_handle: &DisplayHandle) -> SecurityContextState {
    SecurityContextState::new::<CompositorState, _>(display_handle, client_allows_privileged_global)
}

/// Registers the `zwp_keyboard_shortcuts_inhibit_manager_v1` global.
pub(crate) fn init_keyboard_shortcuts_inhibit(
    display_handle: &DisplayHandle,
) -> KeyboardShortcutsInhibitState {
    KeyboardShortcutsInhibitState::new::<CompositorState>(display_handle)
}

/// Returns `true` when `surface` (or an ancestor root surface when focused on a subsurface)
/// holds an active `zwp_keyboard_shortcuts_inhibitor_v1` on `seat`.
#[must_use]
pub(crate) fn is_surface_shortcuts_inhibited(
    seat: &Seat<CompositorState>,
    surface: &WlSurface,
) -> bool {
    let mut current = Some(surface.clone());
    while let Some(candidate) = current {
        if seat
            .keyboard_shortcuts_inhibitor_for_surface(&candidate)
            .is_some_and(|inhibitor| inhibitor.is_active())
        {
            return true;
        }
        current = compositor::get_parent(&candidate);
    }
    false
}

impl SecurityContextHandler for CompositorState {
    fn context_created(&mut self, source: SecurityContextListenerSource, context: SecurityContext) {
        let context_for_cb = context.clone();
        match self
            .protocol_loop_handle
            .insert_source(source, move |client_stream, (), state| {
                state.accept_sandboxed_client(client_stream, context_for_cb.clone());
            }) {
            Ok(_token) => {
                debug!(
                    sandbox_engine = ?context.sandbox_engine,
                    app_id = ?context.app_id,
                    instance_id = ?context.instance_id,
                    "registered wp_security_context_v1 sandbox listener"
                );
            }
            Err(err) => {
                warn!(
                    ?err,
                    sandbox_engine = ?context.sandbox_engine,
                    app_id = ?context.app_id,
                    "failed to register wp_security_context_v1 sandbox listener"
                );
            }
        }
    }
}

impl KeyboardShortcutsInhibitHandler for CompositorState {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.protocols.keyboard_shortcuts_inhibit
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        inhibitor.activate();
        debug!(
            active = inhibitor.is_active(),
            "activated zwp_keyboard_shortcuts_inhibit_v1 inhibitor"
        );
    }

    fn inhibitor_destroyed(&mut self, _inhibitor: KeyboardShortcutsInhibitor) {
        debug!("released zwp_keyboard_shortcuts_inhibit_v1 inhibitor");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privileged_global_filter_denies_sandboxed_clients_only() {
        assert!(should_allow_privileged_global(false));
        assert!(!should_allow_privileged_global(true));
    }

    #[test]
    fn client_state_tracks_sandbox_status_cleanly() {
        let normal = ClientState::default();
        assert!(!normal.is_sandboxed());
        assert!(should_allow_privileged_global(normal.is_sandboxed()));

        let mut display =
            smithay::reexports::wayland_server::Display::<CompositorState>::new().ok();
        if let Some(ref mut disp) = display {
            let (sock_a, _sock_b) = std::os::unix::net::UnixStream::pair()
                .unwrap_or_else(|err| unreachable!("unix socketpair failed: {err}"));
            let client = disp
                .handle()
                .insert_client(sock_a, std::sync::Arc::new(ClientState::default()));
            if let Ok(client) = client {
                assert!(!is_sandboxed_client(&client));
                assert!(client_allows_privileged_global(&client));

                let (sock_c, _sock_d) = std::os::unix::net::UnixStream::pair()
                    .unwrap_or_else(|err| unreachable!("unix socketpair failed: {err}"));
                let sandbox_ctx = SecurityContext {
                    sandbox_engine: Some(String::from("flatpak")),
                    app_id: Some(String::from("org.example.Sandboxed")),
                    instance_id: Some(String::from("inst-1")),
                    creator_client_id: client.id(),
                };
                let sandboxed_client = disp.handle().insert_client(
                    sock_c,
                    std::sync::Arc::new(ClientState::with_security_context(sandbox_ctx)),
                );
                if let Ok(sandboxed) = sandboxed_client {
                    assert!(is_sandboxed_client(&sandboxed));
                    assert!(!client_allows_privileged_global(&sandboxed));
                }
            }
        }
    }
}
