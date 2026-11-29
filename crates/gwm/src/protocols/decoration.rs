//! `zxdg_decoration_manager_v1` handler negotiating `ServerSide` decorations for `gwm`'s
//! unified Obsidian SSD titlebars and rounded window frames.

use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
use smithay::wayland::shell::xdg::ToplevelSurface;
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;
use tracing::debug;

use crate::state::CompositorState;

/// Negotiates the effective `zxdg_toplevel_decoration_v1` mode for any client that binds
/// the decoration protocol.
///
/// Defaults to [`Mode::ServerSide`] (`new_decoration`, `unset_mode`, or `ServerSide` request) so
/// native apps (`Dolphin`, Qt6, Slack native frame) get `gwm`'s unified `32px` Obsidian SSD
/// titlebars, while honoring an explicit [`Mode::ClientSide`] request from custom-titlebar apps
/// (`VS Code`, `Grok Bot`, Electron/Chromium custom frames) so they never render double titlebars.
#[must_use]
pub(crate) const fn negotiate_decoration_mode(requested: Option<Mode>) -> Mode {
    match requested {
        Some(Mode::ClientSide) => Mode::ClientSide,
        None | Some(_) => Mode::ServerSide,
    }
}

/// Returns `true` when `mode` instructs `gwm` to draw its Obsidian server-side titlebar.
#[must_use]
pub(crate) const fn decoration_mode_uses_ssd(mode: Mode) -> bool {
    matches!(mode, Mode::ServerSide)
}

impl XdgDecorationHandler for CompositorState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        let negotiated = negotiate_decoration_mode(None);
        self.mark_toplevel_ssd(&toplevel, decoration_mode_uses_ssd(negotiated));
        apply_decoration_mode(&toplevel, negotiated);
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: Mode) {
        let negotiated = negotiate_decoration_mode(Some(mode));
        let uses_ssd = decoration_mode_uses_ssd(negotiated);
        debug!(
            requested = ?mode,
            ?negotiated,
            uses_ssd,
            "client requested xdg decoration mode"
        );
        self.mark_toplevel_ssd(&toplevel, uses_ssd);
        apply_decoration_mode(&toplevel, negotiated);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        let negotiated = negotiate_decoration_mode(None);
        self.mark_toplevel_ssd(&toplevel, decoration_mode_uses_ssd(negotiated));
        apply_decoration_mode(&toplevel, negotiated);
    }
}

/// Configures the negotiated decoration mode without sending a premature configure before the
/// toplevel's deferred initial placement on first `wl_surface::commit`.
fn apply_decoration_mode(toplevel: &ToplevelSurface, mode: Mode) {
    toplevel.with_pending_state(|state| {
        state.decoration_mode = Some(mode);
    });
    if toplevel.is_initial_configure_sent() {
        toplevel.send_pending_configure();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoration_negotiation_defaults_to_ssd_and_honors_explicit_csd() {
        let default_mode = negotiate_decoration_mode(None);
        assert_eq!(default_mode, Mode::ServerSide);
        assert!(decoration_mode_uses_ssd(default_mode));

        let ssd_mode = negotiate_decoration_mode(Some(Mode::ServerSide));
        assert_eq!(ssd_mode, Mode::ServerSide);
        assert!(decoration_mode_uses_ssd(ssd_mode));

        let csd_mode = negotiate_decoration_mode(Some(Mode::ClientSide));
        assert_eq!(csd_mode, Mode::ClientSide);
        assert!(!decoration_mode_uses_ssd(csd_mode));
    }
}
