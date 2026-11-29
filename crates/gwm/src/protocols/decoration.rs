//! `zxdg_decoration_manager_v1` handler enforcing borderless `ServerSide` decoration mode.

use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
use smithay::wayland::shell::xdg::ToplevelSurface;
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;
use tracing::debug;

use crate::state::CompositorState;

impl XdgDecorationHandler for CompositorState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        apply_server_side_decoration(&toplevel);
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: Mode) {
        debug!(
            ?mode,
            "client requested xdg decoration mode; preferring ServerSide"
        );
        apply_server_side_decoration(&toplevel);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        apply_server_side_decoration(&toplevel);
    }
}

/// Configures `ServerSide` decoration mode without sending a premature configure before the
/// toplevel's deferred initial placement on first `wl_surface::commit`.
fn apply_server_side_decoration(toplevel: &ToplevelSurface) {
    toplevel.with_pending_state(|state| {
        state.decoration_mode = Some(Mode::ServerSide);
    });
    if toplevel.is_initial_configure_sent() {
        toplevel.send_pending_configure();
    }
}
