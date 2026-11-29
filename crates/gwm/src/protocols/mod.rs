//! Smithay `0.7` Wayland protocol handler implementations and delegate wiring.

pub(crate) mod companion;
pub(crate) mod decoration;
pub(crate) mod dmabuf;
pub(crate) mod drm_syncobj;
pub(crate) mod layer_shell;
pub(crate) mod pointer_constraints;
pub(crate) mod xwayland;

use std::os::fd::OwnedFd;

use smithay::backend::renderer::utils::on_commit_buffer_handler;
use smithay::desktop::{PopupKeyboardGrab, PopupKind, PopupPointerGrab, find_popup_root_surface};
use smithay::input::pointer::{CursorImageStatus, Focus};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::{Logical, Rectangle, Serial};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    BufferAssignment, CompositorClientState, CompositorHandler,
    CompositorState as WlCompositorState, SurfaceAttributes, TraversalAction, is_sync_subsurface,
    with_surface_tree_downward,
};
use smithay::wayland::output::OutputHandler;
use smithay::wayland::selection::data_device::{
    ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
};
use smithay::wayland::selection::{SelectionHandler, SelectionSource, SelectionTarget};
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::wayland::tablet_manager::TabletSeatHandler;
use smithay::{
    delegate_compositor, delegate_cursor_shape, delegate_data_device, delegate_dmabuf,
    delegate_drm_syncobj, delegate_idle_inhibit, delegate_layer_shell, delegate_output,
    delegate_pointer_constraints, delegate_primary_selection, delegate_relative_pointer,
    delegate_seat, delegate_shm, delegate_single_pixel_buffer, delegate_viewporter,
    delegate_xdg_activation, delegate_xdg_decoration, delegate_xdg_shell, delegate_xwayland_shell,
};
use tracing::{debug, warn};

use crate::state::{ClientState, CompositorState};
use crate::window_ops;

/// Classification of a single `wl_surface::commit` for zero-idle-GPU redraw scheduling.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct CommitVisualImpact {
    /// `true` when the commit attached/detached a buffer, reported surface/buffer damage,
    /// shifted buffer offset, or triggered a structural toplevel/layer/popup/X11 transition.
    pub(crate) visual_damage: bool,
    /// `true` when the commit registered at least one `wl_surface::frame` callback.
    pub(crate) has_frame_callbacks: bool,
}

/// Bitmask of signals observed across a committing surface tree.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct CommitSignals(u8);

impl CommitSignals {
    pub(crate) const BUFFER: Self = Self(1 << 0);
    pub(crate) const DAMAGE: Self = Self(1 << 1);
    pub(crate) const BUFFER_DELTA: Self = Self(1 << 2);
    pub(crate) const FRAME_CALLBACKS: Self = Self(1 << 3);
    pub(crate) const STRUCTURAL: Self = Self(1 << 4);

    pub(crate) const fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    pub(crate) const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

/// Pure classifier separating visual surface damage from bare `wl_surface::frame` registrations.
#[must_use]
pub(crate) const fn classify_surface_commit(signals: CommitSignals) -> CommitVisualImpact {
    let visual_mask = CommitSignals::BUFFER.0
        | CommitSignals::DAMAGE.0
        | CommitSignals::BUFFER_DELTA.0
        | CommitSignals::STRUCTURAL.0;
    CommitVisualImpact {
        visual_damage: (signals.0 & visual_mask) != 0,
        has_frame_callbacks: signals.contains(CommitSignals::FRAME_CALLBACKS),
    }
}

/// Inspects pending `SurfaceAttributes` across `surface` and its child subsurfaces BEFORE
/// `on_commit_buffer_handler` consumes `buffer` and `damage`.
fn inspect_commit_surface_tree(surface: &WlSurface) -> CommitVisualImpact {
    let mut signals = CommitSignals::default();

    with_surface_tree_downward(
        surface,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |_, states, &()| {
            let mut guard = states.cached_state.get::<SurfaceAttributes>();
            let attrs = guard.current();
            let is_new_buffer = matches!(attrs.buffer, Some(BufferAssignment::NewBuffer(_)));
            if attrs.buffer.is_some() {
                signals.insert(CommitSignals::BUFFER);
            }
            if !attrs.damage.is_empty() {
                signals.insert(CommitSignals::DAMAGE);
                // Smithay's `RendererSurfaceState::update_buffer` only drains `attrs.damage`
                // when `attrs.buffer` is `Some(BufferAssignment::NewBuffer(_))`. Clear stale
                // damage otherwise so subsequent bare `wl_surface::frame` commits never loop.
                if !is_new_buffer {
                    attrs.damage.clear();
                }
            }
            // Smithay never clears `buffer_delta`; consume it here as documented on `SurfaceAttributes`.
            if attrs.buffer_delta.take().is_some() {
                signals.insert(CommitSignals::BUFFER_DELTA);
            }
            if !attrs.frame_callbacks.is_empty() {
                signals.insert(CommitSignals::FRAME_CALLBACKS);
            }
        },
        |_, _, &()| true,
    );

    classify_surface_commit(signals)
}

impl CompositorHandler for CompositorState {
    fn compositor_state(&mut self) -> &mut WlCompositorState {
        &mut self.protocols.compositor
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        if let Some(data) = client.get_data::<ClientState>() {
            &data.compositor_state
        } else if let Some(state) = xwayland::client_compositor_state(client) {
            state
        } else {
            static FALLBACK: std::sync::OnceLock<CompositorClientState> =
                std::sync::OnceLock::new();
            FALLBACK.get_or_init(CompositorClientState::default)
        }
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        drm_syncobj::attach_surface_commit_hook(surface);
    }

    fn commit(&mut self, surface: &WlSurface) {
        let sync_subsurface = is_sync_subsurface(surface);
        let impact = if sync_subsurface {
            CommitVisualImpact {
                visual_damage: false,
                has_frame_callbacks: false,
            }
        } else {
            inspect_commit_surface_tree(surface)
        };

        on_commit_buffer_handler::<Self>(surface);

        // Deferred initial placement & ongoing commits for xdg_toplevel surfaces.
        let _ = self.handle_toplevel_commit(surface);

        // Popup commit tracking and initial configure.
        self.protocols.popups.commit(surface);
        let mut popup_configured = false;
        if let Some(PopupKind::Xdg(popup)) = self.protocols.popups.find_popup(surface)
            && !popup.is_initial_configure_sent()
        {
            popup_configured = true;
            if let Err(err) = popup.send_configure() {
                warn!(?err, "failed to send initial xdg popup configure");
            }
        }

        // Layer-shell smart routing, arrangement, usable_bounds sync, and focus handling.
        let _ = layer_shell::on_surface_commit(self, surface);

        // XWayland managed and override-redirect surface bbox synchronization.
        let _ = xwayland::on_surface_commit(self, surface);

        let visual_damage = impact.visual_damage || popup_configured;
        if visual_damage || impact.has_frame_callbacks {
            self.mark_surface_outputs(surface, visual_damage, impact.has_frame_callbacks);
        }
    }
}

impl BufferHandler for CompositorState {
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

impl ShmHandler for CompositorState {
    fn shm_state(&self) -> &ShmState {
        &self.protocols.shm
    }
}

impl XdgShellHandler for CompositorState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.protocols.xdg_shell
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        self.enqueue_pending_toplevel(surface);
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        let geometry = constrain_window_popup(self, &surface, positioner);
        surface.with_pending_state(|state| {
            state.geometry = geometry;
            state.positioner = positioner;
        });
        if let Err(err) = self.protocols.popups.track_popup(PopupKind::Xdg(surface)) {
            warn!(?err, "failed to track xdg popup");
        }
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        let geometry = constrain_window_popup(self, &surface, positioner);
        surface.with_pending_state(|state| {
            state.geometry = geometry;
            state.positioner = positioner;
        });
        surface.send_repositioned(token);
        self.mark_surface_outputs(surface.wl_surface(), true, false);
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        if self.remove_pending_toplevel(surface.wl_surface()) {
            debug!("removed pending xdg toplevel destroyed before initial commit");
            return;
        }
        if let Some(window_id) = self.window_id_for_surface(surface.wl_surface()) {
            debug!(?window_id, "xdg toplevel destroyed");
            self.unregister_window(window_id);
        }
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        self.sync_toplevel_metadata(&surface);
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        self.sync_toplevel_metadata(&surface);
    }

    fn move_request(&mut self, surface: ToplevelSurface, seat: WlSeat, serial: Serial) {
        let Some(seat) = Seat::<Self>::from_resource(&seat) else {
            return;
        };
        let Some(window_id) = self.window_id_for_surface(surface.wl_surface()) else {
            return;
        };
        window_ops::begin_interactive_move(self, &seat, window_id, serial);
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        seat: WlSeat,
        serial: Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        let Some(seat) = Seat::<Self>::from_resource(&seat) else {
            return;
        };
        let Some(window_id) = self.window_id_for_surface(surface.wl_surface()) else {
            return;
        };
        window_ops::begin_interactive_resize(self, &seat, window_id, serial, edges);
    }

    fn grab(&mut self, surface: PopupSurface, seat: WlSeat, serial: Serial) {
        let Some(seat) = Seat::<Self>::from_resource(&seat) else {
            return;
        };
        let popup = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&popup) else {
            warn!("ignoring popup grab: root surface is dead");
            return;
        };

        let grab = match self.protocols.popups.grab_popup(root, popup, &seat, serial) {
            Ok(grab) => grab,
            Err(err) => {
                debug!(?err, "denied xdg popup grab request");
                return;
            }
        };

        if let Some(keyboard) = seat.get_keyboard() {
            keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        }
        if let Some(pointer) = seat.get_pointer() {
            pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        }
        self.active_popup_grab = Some(grab);
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        self.set_maximized_for_surface(&surface, true);
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        self.set_maximized_for_surface(&surface, false);
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, output: Option<WlOutput>) {
        let target_output = output
            .as_ref()
            .and_then(Output::from_resource)
            .and_then(|out| Self::output_id_of(&out));

        self.set_fullscreen_for_surface(&surface, true, target_output);
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.set_fullscreen_for_surface(&surface, false, None);
    }
}

/// Constrains a window-parented popup to its output bounds when the parent window is mapped.
fn constrain_window_popup(
    state: &CompositorState,
    popup: &PopupSurface,
    positioner: PositionerState,
) -> Rectangle<i32, Logical> {
    let popup_kind = PopupKind::Xdg(popup.clone());
    let Ok(root) = find_popup_root_surface(&popup_kind) else {
        return positioner.get_geometry();
    };
    let Some(window_id) = state.window_id_for_surface(&root) else {
        return positioner.get_geometry();
    };
    let Some(window) = state.desktop.windows.get(window_id) else {
        return positioner.get_geometry();
    };
    let Some(window_loc) = state.desktop.space.element_location(window) else {
        return positioner.get_geometry();
    };
    let Some(output_id) = state.core.windows.get(window_id).map(|r| r.output) else {
        return positioner.get_geometry();
    };
    let Some(output_record) = state.core.topology.get(output_id) else {
        return positioner.get_geometry();
    };

    let b = output_record.spec.logical_bounds;
    let target = Rectangle::<i32, Logical>::new(
        (b.x - window_loc.x, b.y - window_loc.y).into(),
        (b.w, b.h).into(),
    );
    positioner.get_unconstrained_geometry(target)
}

impl SeatHandler for CompositorState {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.protocols.seat
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&Self::KeyboardFocus>) {
        let client = focused.and_then(|surface| self.display_handle.get_client(surface.id()).ok());
        smithay::wayland::selection::data_device::set_data_device_focus(
            &self.display_handle,
            seat,
            client.clone(),
        );
        smithay::wayland::selection::primary_selection::set_primary_focus(
            &self.display_handle,
            seat,
            client,
        );
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        if *self.cursor.status() != image {
            self.cursor.set_status(image);
            self.mark_pointer_outputs_dirty(self.pointer_location);
        }
    }
}

impl TabletSeatHandler for CompositorState {}

impl SelectionHandler for CompositorState {
    type SelectionUserData = ();

    fn new_selection(
        &mut self,
        ty: SelectionTarget,
        source: Option<SelectionSource>,
        _seat: Seat<Self>,
    ) {
        xwayland::on_wayland_selection_changed(self, ty, source);
    }

    fn send_selection(
        &mut self,
        ty: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        _user_data: &Self::SelectionUserData,
    ) {
        xwayland::on_wayland_send_selection(self, ty, mime_type, fd);
    }
}

impl DataDeviceHandler for CompositorState {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.protocols.data_device
    }
}

impl ClientDndGrabHandler for CompositorState {}
impl ServerDndGrabHandler for CompositorState {}

impl OutputHandler for CompositorState {}

delegate_compositor!(CompositorState);
delegate_shm!(CompositorState);
delegate_dmabuf!(CompositorState);
delegate_drm_syncobj!(CompositorState);
delegate_viewporter!(CompositorState);
delegate_single_pixel_buffer!(CompositorState);
delegate_xdg_shell!(CompositorState);
delegate_xdg_decoration!(CompositorState);
delegate_xdg_activation!(CompositorState);
delegate_xwayland_shell!(CompositorState);
delegate_layer_shell!(CompositorState);
delegate_seat!(CompositorState);
delegate_cursor_shape!(CompositorState);
delegate_pointer_constraints!(CompositorState);
delegate_relative_pointer!(CompositorState);
delegate_data_device!(CompositorState);
delegate_primary_selection!(CompositorState);
delegate_idle_inhibit!(CompositorState);
delegate_output!(CompositorState);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_classifier_separates_visual_damage_from_frame_callback_only_commits() {
        // Pure `wl_surface::frame` + `commit` with no buffer/damage must NOT trigger GPU render.
        let frame_only = classify_surface_commit(CommitSignals::FRAME_CALLBACKS);
        assert!(!frame_only.visual_damage);
        assert!(frame_only.has_frame_callbacks);

        // Empty no-op commit triggers neither GPU render nor frame callback timer.
        let noop = classify_surface_commit(CommitSignals::default());
        assert!(!noop.visual_damage);
        assert!(!noop.has_frame_callbacks);

        // Buffer attach, surface/buffer damage, buffer delta, or structural transition triggers render.
        assert!(classify_surface_commit(CommitSignals::BUFFER).visual_damage);
        assert!(classify_surface_commit(CommitSignals::DAMAGE).visual_damage);
        assert!(classify_surface_commit(CommitSignals::BUFFER_DELTA).visual_damage);
        assert!(classify_surface_commit(CommitSignals::STRUCTURAL).visual_damage);

        // Buffer damage + frame callback marks both visual damage and frame callbacks.
        let mut combined = CommitSignals::BUFFER;
        combined.insert(CommitSignals::DAMAGE);
        combined.insert(CommitSignals::FRAME_CALLBACKS);
        let full = classify_surface_commit(combined);
        assert!(full.visual_damage);
        assert!(full.has_frame_callbacks);
    }
}
