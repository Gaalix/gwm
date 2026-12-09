//! Smithay `0.7` Wayland protocol handler implementations and delegate wiring.

pub(crate) mod color_management;
pub(crate) mod companion;
pub(crate) mod data_control;
pub(crate) mod decoration;
pub(crate) mod dialog;
pub(crate) mod dmabuf;
pub(crate) mod drm_syncobj;
pub(crate) mod frame_pacing;
pub(crate) mod image_copy_capture;
pub(crate) mod ime;
pub(crate) mod input_ext;
pub(crate) mod layer_shell;
pub(crate) mod pointer_constraints;
pub(crate) mod screencopy;
pub(crate) mod security;
pub(crate) mod session_lock;
pub(crate) mod shell_polish;
pub(crate) mod tearing_control;
pub(crate) mod xwayland;
pub(crate) mod xwayland_grab;

use std::borrow::Cow;
use std::os::fd::OwnedFd;
use std::sync::Mutex;

use smithay::backend::input::KeyState;
use smithay::backend::renderer::utils::on_commit_buffer_handler;
use smithay::desktop::{
    PopupKeyboardGrab, PopupKind, PopupPointerGrab, find_popup_root_surface,
    get_popup_toplevel_coords,
};
use smithay::input::keyboard::{KeyboardTarget, KeysymHandle, ModifiersState};
use smithay::input::pointer::{CursorImageStatus, Focus};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_data_device_manager::DndAction;
use smithay::reexports::wayland_server::protocol::wl_data_source::WlDataSource;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::{IsAlive, Logical, Point, Rectangle, Serial};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    BufferAssignment, CompositorClientState, CompositorHandler,
    CompositorState as WlCompositorState, Damage, SurfaceAttributes, TraversalAction,
    add_pre_commit_hook, get_role, is_sync_subsurface, with_states, with_surface_tree_downward,
};
use smithay::wayland::output::OutputHandler;
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::selection::data_device::{
    ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
    default_action_chooser,
};
use smithay::wayland::selection::{SelectionHandler, SelectionSource, SelectionTarget};
use smithay::wayland::shell::wlr_layer::{LayerSurfaceCachedState, LayerSurfaceData};
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::wayland::tablet_manager::TabletSeatHandler;
use smithay::xwayland::X11Surface;
use smithay::{
    delegate_alpha_modifier, delegate_commit_timing, delegate_compositor, delegate_content_type,
    delegate_cursor_shape, delegate_data_control, delegate_data_device, delegate_dmabuf,
    delegate_drm_syncobj, delegate_ext_data_control, delegate_fifo, delegate_foreign_toplevel_list,
    delegate_fractional_scale, delegate_idle_inhibit, delegate_idle_notify,
    delegate_input_method_manager, delegate_keyboard_shortcuts_inhibit, delegate_layer_shell,
    delegate_output, delegate_pointer_constraints, delegate_pointer_gestures,
    delegate_presentation, delegate_primary_selection, delegate_relative_pointer, delegate_seat,
    delegate_security_context, delegate_session_lock, delegate_shm, delegate_single_pixel_buffer,
    delegate_tablet_manager, delegate_text_input_manager, delegate_viewporter,
    delegate_virtual_keyboard_manager, delegate_xdg_activation, delegate_xdg_decoration,
    delegate_xdg_dialog, delegate_xdg_foreign, delegate_xdg_shell, delegate_xdg_system_bell,
    delegate_xdg_toplevel_tag, delegate_xwayland_keyboard_grab, delegate_xwayland_shell,
};
use tracing::{debug, warn};

use crate::state::{ClientState, CompositorState, DndIcon};
use crate::window_ops;

/// Per-surface accumulated `wl_surface::attach`/`offset` delta captured if a client commits a
/// non-zero offset on a roleless surface right before passing it to `wl_data_device::start_drag`.
struct PendingDndIconOffset(Mutex<Point<i32, Logical>>);

fn record_pending_dnd_offset(surface: &WlSurface, delta: Point<i32, Logical>) {
    if delta == Point::from((0, 0)) || get_role(surface).is_some() {
        return;
    }
    with_states(surface, |states| {
        let cell = states
            .data_map
            .get_or_insert_threadsafe(|| PendingDndIconOffset(Mutex::new(Point::from((0, 0)))));
        if let Ok(mut guard) = cell.0.lock() {
            guard.x = guard.x.saturating_add(delta.x);
            guard.y = guard.y.saturating_add(delta.y);
        }
    });
}

fn take_pending_dnd_offset(surface: &WlSurface) -> Point<i32, Logical> {
    with_states(surface, |states| {
        states
            .data_map
            .get::<PendingDndIconOffset>()
            .and_then(|cell| cell.0.lock().ok())
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default()
    })
}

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

/// Returns `true` when at least one damage rectangle has strictly positive area (`w > 0 && h > 0`).
#[must_use]
pub(crate) fn has_non_empty_damage(damage: &[Damage]) -> bool {
    damage.iter().any(|entry| match entry {
        Damage::Buffer(rect) => rect.size.w > 0 && rect.size.h > 0,
        Damage::Surface(rect) => rect.size.w > 0 && rect.size.h > 0,
    })
}

/// Inspects pending `SurfaceAttributes` across `surface` and its child subsurfaces BEFORE
/// `on_commit_buffer_handler` consumes `buffer` and `damage`.
///
/// Also returns the root surface's consumed `buffer_delta` so `DnD` drag-icon offsets are preserved.
fn inspect_commit_surface_tree(
    surface: &WlSurface,
) -> (CommitVisualImpact, Option<Point<i32, Logical>>) {
    let mut signals = CommitSignals::default();
    let mut root_buffer_delta = None;

    with_surface_tree_downward(
        surface,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |current, states, &()| {
            let mut guard = states.cached_state.get::<SurfaceAttributes>();
            let attrs = guard.current();
            let is_new_buffer = matches!(attrs.buffer, Some(BufferAssignment::NewBuffer(_)));
            if attrs.buffer.is_some() {
                signals.insert(CommitSignals::BUFFER);
            }
            if !attrs.damage.is_empty() {
                if has_non_empty_damage(&attrs.damage) {
                    signals.insert(CommitSignals::DAMAGE);
                }
                // Smithay's `RendererSurfaceState::update_buffer` only drains `attrs.damage`
                // when `attrs.buffer` is `Some(BufferAssignment::NewBuffer(_))`. Clear stale
                // damage (including zero-area rects) otherwise so subsequent bare
                // `wl_surface::frame` commits never accumulate or loop.
                if !is_new_buffer {
                    attrs.damage.clear();
                }
            }
            // Smithay never clears `buffer_delta`; consume it here as documented on `SurfaceAttributes`.
            if let Some(delta) = attrs.buffer_delta.take() {
                signals.insert(CommitSignals::BUFFER_DELTA);
                if current == surface {
                    root_buffer_delta = Some(delta);
                }
            }
            if !attrs.frame_callbacks.is_empty() {
                signals.insert(CommitSignals::FRAME_CALLBACKS);
            }
        },
        |_, _, &()| true,
    );

    (classify_surface_commit(signals), root_buffer_delta)
}

/// Sanitizes a destroyed `zwlr_layer_surface_v1`'s reset pending state so Smithay `0.7`'s
/// retained `pre_commit_hook` does not post a spurious `InvalidSize` protocol error when
/// Qt6/Quickshell commits a `nil` buffer immediately after `zwlr_layer_surface_v1::destroy`.
fn sanitize_destroyed_layer_pending_state(pending: &mut LayerSurfaceCachedState) {
    if pending.size.w == 0 && !pending.anchor.anchored_horizontally() {
        pending.size.w = 1;
    }
    if pending.size.h == 0 && !pending.anchor.anchored_vertically() {
        pending.size.h = 1;
    }
}

/// Registers an early `pre_commit_hook` on every new `wl_surface` (before `get_layer_surface`
/// appends Smithay's `wlr_layer` validation hook) to guard destroyed layer surfaces against
/// Smithay `0.7`'s stale-hook `InvalidSize` bug while preserving strict validation on live layers.
fn attach_destroyed_layer_surface_guard(surface: &WlSurface) {
    add_pre_commit_hook::<CompositorState, _>(surface, |state, _dh, wl_surface| {
        let has_layer_data = with_states(wl_surface, |states| {
            states.data_map.get::<LayerSurfaceData>().is_some()
        });
        if !has_layer_data {
            return;
        }
        let is_live_layer = state
            .protocols
            .layer_shell
            .layer_surfaces()
            .any(|layer| layer.wl_surface() == wl_surface);
        if !is_live_layer {
            with_states(wl_surface, |states| {
                let mut guard = states.cached_state.get::<LayerSurfaceCachedState>();
                sanitize_destroyed_layer_pending_state(guard.pending());
            });
        }
    });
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
        frame_pacing::attach_surface_commit_hook(surface);
        attach_destroyed_layer_surface_guard(surface);
    }

    fn commit(&mut self, surface: &WlSurface) {
        let sync_subsurface = is_sync_subsurface(surface);
        let (impact, root_buffer_delta) = if sync_subsurface {
            (
                CommitVisualImpact {
                    visual_damage: false,
                    has_frame_callbacks: false,
                },
                None,
            )
        } else {
            inspect_commit_surface_tree(surface)
        };

        if let Some(delta) = root_buffer_delta
            && !self.accumulate_dnd_icon_offset(surface, delta)
        {
            record_pending_dnd_offset(surface, delta);
        }

        crate::render::sanitize_surface_tree_before_buffer_commit(surface);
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

        // Session-lock surface commits (`ext-session-lock-v1`).
        let _ = session_lock::on_surface_commit(self, surface);

        // XWayland managed and override-redirect surface bbox synchronization.
        let _ = xwayland::on_surface_commit(self, surface);

        // `xdg-toplevel-icon-v1` double-buffered icon commit sync -> WindowChanged IPC.
        if shell_polish::sync_committed_icon(self, surface)
            && let Some(window_id) = self.window_id_for_surface(surface)
            && let Some(snap) = self.window_snapshot(window_id)
        {
            self.emit_ipc_event(&gwm_core::IpcEvent::WindowChanged { window: snap });
        }

        // Keep `wp-fractional-scale-v1` preferred scale synced for newly committed surfaces.
        input_ext::sync_surface_fractional_scale(self, surface);

        // `wp_color_management_v1` image-description transitions require an immediate redraw &
        // fullscreen HDR10 sync even when the client commits metadata without fresh pixel damage.
        let color_changed = !sync_subsurface && color_management::take_tree_color_changed(surface);
        // `wp-alpha-modifier-v1`, `wp-content-type-v1`, and `wp-fifo-v1` commits must wake the
        // owning output even when no new buffer or damage rectangle accompanied the commit.
        let alpha_changed = !sync_subsurface && frame_pacing::take_tree_alpha_changed(surface);
        let content_type_changed =
            !sync_subsurface && frame_pacing::take_tree_content_type_changed(surface);
        if content_type_changed && let Some(window_id) = self.window_id_for_surface(surface) {
            self.refresh_window_vrr_eligibility(window_id);
        }
        let has_fifo_barrier =
            !sync_subsurface && frame_pacing::surface_tree_has_fifo_barrier(surface);

        let visual_damage = impact.visual_damage
            || popup_configured
            || color_changed
            || alpha_changed
            || content_type_changed
            || has_fifo_barrier;
        let committed_window_id = self.window_id_for_surface(surface);
        if visual_damage && let Some(window_id) = committed_window_id {
            self.protocols
                .image_copy_capture
                .record_window_damaged(window_id);
        }
        // Skip waking outputs for commits from windows 100% occluded behind opaque higher-Z
        // windows (e.g. background maximized Electron/Chromium tabs) so they cannot cause
        // wasted compositor wakeups or redraws.
        let occluded_commit = committed_window_id.is_some_and(|wid| self.is_window_occluded(wid));
        if !occluded_commit && (visual_damage || impact.has_frame_callbacks) {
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
        let geometry = constrain_popup(self, &surface, positioner);
        surface.with_pending_state(|state| {
            state.geometry = geometry;
            state.positioner = positioner;
        });
        input_ext::sync_surface_fractional_scale(self, surface.wl_surface());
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
        let geometry = constrain_popup(self, &surface, positioner);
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
        if !install_popup_grab(self, surface.clone(), &seat, serial) {
            // Qt6 Wayland sends `xdg_popup::grab` before `zwlr_layer_surface_v1::get_popup`
            // attaches the parent layer surface; retain alive popups briefly so `new_popup` can
            // complete the grab as soon as parentage is attached.
            self.desktop
                .pending_popup_grabs
                .retain(|(p, _, _)| p.alive() && p.wl_surface() != surface.wl_surface());
            if surface.alive() {
                self.desktop
                    .pending_popup_grabs
                    .push((surface, seat, serial));
            }
        }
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

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        if let Some(window_id) = self.window_id_for_surface(surface.wl_surface()) {
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            self.minimize_window(window_id, serial);
        }
    }

    fn show_window_menu(
        &mut self,
        surface: ToplevelSurface,
        seat: WlSeat,
        _serial: Serial,
        location: Point<i32, Logical>,
    ) {
        if Seat::<Self>::from_resource(&seat).is_none() {
            return;
        }
        let Some(window_id) = self.window_id_for_surface(surface.wl_surface()) else {
            return;
        };
        let global_point = self
            .desktop
            .windows
            .get(window_id)
            .and_then(|win| self.desktop.space.element_location(win))
            .map_or(self.pointer_location, |loc| {
                gwm_core::LogicalPoint::new(
                    f64::from(loc.x.saturating_add(location.x)),
                    f64::from(loc.y.saturating_add(location.y)),
                )
            });
        self.request_window_menu(window_id, global_point);
    }

    fn parent_changed(&mut self, surface: ToplevelSurface) {
        dialog::on_parent_changed(self, &surface);
    }
}

/// Installs a Wayland `xdg_popup` grab once the popup's root surface (`xdg_toplevel` or
/// `zwlr_layer_surface_v1`) is attached. Returns `false` if the popup currently has no parent
/// root yet so layer-shell popups can defer until `WlrLayerShellHandler::new_popup`.
pub(crate) fn install_popup_grab(
    state: &mut CompositorState,
    surface: PopupSurface,
    seat: &WlSeat,
    serial: Serial,
) -> bool {
    let Some(seat) = Seat::<CompositorState>::from_resource(seat) else {
        return true;
    };
    let popup = PopupKind::Xdg(surface);
    let Ok(root) = find_popup_root_surface(&popup) else {
        return false;
    };

    let grab = match state
        .protocols
        .popups
        .grab_popup(KeyboardFocusTarget::Wayland(root), popup, &seat, serial)
    {
        Ok(grab) => grab,
        Err(err) => {
            debug!(?err, "denied xdg popup grab request");
            return true;
        }
    };

    if let Some(keyboard) = seat.get_keyboard() {
        keyboard.set_grab(state, PopupKeyboardGrab::new(&grab), serial);
    }
    if let Some(pointer) = seat.get_pointer() {
        pointer.set_grab(state, PopupPointerGrab::new(&grab), serial, Focus::Keep);
    }
    state.active_popup_grab = Some(grab);
    true
}

/// Computes the output constraint rectangle in the popup's immediate parent coordinate space
/// and resolves `positioner` within it.
///
/// `bounds` is the owning output's bounds in the same coordinate space as `root_loc` (global
/// logical coordinates for managed windows, output-local logical coordinates for layer surfaces),
/// and `parent_offset` is the accumulated offset of any ancestor `xdg_popup` surfaces relative to
/// the root surface (`get_popup_toplevel_coords`).
#[must_use]
pub(crate) fn constrain_positioner_to_bounds(
    positioner: PositionerState,
    bounds: Rectangle<i32, Logical>,
    root_loc: Point<i32, Logical>,
    parent_offset: Point<i32, Logical>,
) -> Rectangle<i32, Logical> {
    let parent_origin = root_loc + parent_offset;
    let target = Rectangle::<i32, Logical>::new(
        (
            bounds.loc.x - parent_origin.x,
            bounds.loc.y - parent_origin.y,
        )
            .into(),
        bounds.size,
    );
    positioner.get_unconstrained_geometry(target)
}

/// Constrains an `xdg_popup` to its owning output bounds whether its root is a managed window
/// or a mapped layer-shell surface.
fn constrain_popup(
    state: &CompositorState,
    popup: &PopupSurface,
    positioner: PositionerState,
) -> Rectangle<i32, Logical> {
    let popup_kind = PopupKind::Xdg(popup.clone());
    let Ok(root) = find_popup_root_surface(&popup_kind) else {
        return positioner.get_geometry();
    };
    let parent_offset = get_popup_toplevel_coords(&popup_kind);
    if let Some(geometry) =
        layer_shell::constrain_layer_popup_for_root(state, &root, parent_offset, positioner)
    {
        return geometry;
    }
    constrain_window_popup(state, &root, parent_offset, positioner)
}

/// Constrains a window-parented popup (including nested submenus) to its output bounds when the
/// root window is mapped.
fn constrain_window_popup(
    state: &CompositorState,
    root: &WlSurface,
    parent_offset: Point<i32, Logical>,
    positioner: PositionerState,
) -> Rectangle<i32, Logical> {
    let Some(window_id) = state.window_id_for_surface(root) else {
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
    let bounds = Rectangle::<i32, Logical>::new((b.x, b.y).into(), (b.w, b.h).into());
    constrain_positioner_to_bounds(positioner, bounds, window_loc, parent_offset)
}

/// Seat keyboard focus target distinguishing native Wayland surfaces from `XWayland` windows.
///
/// Routing `XWayland` windows through [`X11Surface`]'s [`KeyboardTarget`] implementation ensures
/// Smithay executes `XSetInputFocus` and delivers ICCCM `WM_TAKE_FOCUS` on every focus transition
/// (in addition to `wl_keyboard::enter` / `leave`), rather than leaving X11 input focus stuck on
/// the root window.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum KeyboardFocusTarget {
    /// Native Wayland surface (`xdg_toplevel`, `xdg_popup`, layer-shell, or session lock).
    Wayland(WlSurface),
    /// `XWayland` surface paired with its currently associated [`WlSurface`].
    X11 {
        surface: Box<X11Surface>,
        wl_surface: WlSurface,
    },
}

impl KeyboardFocusTarget {
    /// Wraps an `X11Surface` together with its associated Wayland surface.
    #[must_use]
    pub(crate) fn x11(surface: X11Surface, wl_surface: WlSurface) -> Self {
        Self::X11 {
            surface: Box::new(surface),
            wl_surface,
        }
    }

    /// Returns the underlying [`WlSurface`] for either a native Wayland or `XWayland` focus target.
    #[must_use]
    pub(crate) const fn wl_surface_ref(&self) -> &WlSurface {
        match self {
            Self::Wayland(surface) => surface,
            Self::X11 { wl_surface, .. } => wl_surface,
        }
    }

    /// Returns the underlying [`X11Surface`] when this focus target represents an `XWayland` window.
    #[must_use]
    pub(crate) fn x11_surface(&self) -> Option<&X11Surface> {
        match self {
            Self::Wayland(_) => None,
            Self::X11 { surface, .. } => Some(surface),
        }
    }
}

impl From<WlSurface> for KeyboardFocusTarget {
    fn from(surface: WlSurface) -> Self {
        Self::Wayland(surface)
    }
}

impl From<PopupKind> for KeyboardFocusTarget {
    fn from(popup: PopupKind) -> Self {
        Self::Wayland(popup.wl_surface().clone())
    }
}

impl From<KeyboardFocusTarget> for WlSurface {
    fn from(target: KeyboardFocusTarget) -> Self {
        match target {
            KeyboardFocusTarget::Wayland(surface) => surface,
            KeyboardFocusTarget::X11 { wl_surface, .. } => wl_surface,
        }
    }
}

impl IsAlive for KeyboardFocusTarget {
    fn alive(&self) -> bool {
        match self {
            Self::Wayland(surface) => surface.alive(),
            Self::X11 {
                surface,
                wl_surface,
            } => surface.alive() && wl_surface.alive(),
        }
    }
}

impl WaylandFocus for KeyboardFocusTarget {
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        Some(Cow::Borrowed(self.wl_surface_ref()))
    }
}

impl KeyboardTarget<CompositorState> for KeyboardFocusTarget {
    fn enter(
        &self,
        seat: &Seat<CompositorState>,
        data: &mut CompositorState,
        keys: Vec<KeysymHandle<'_>>,
        serial: Serial,
    ) {
        match self {
            Self::Wayland(surface) => KeyboardTarget::enter(surface, seat, data, keys, serial),
            Self::X11 { surface, .. } => {
                KeyboardTarget::enter(surface.as_ref(), seat, data, keys, serial);
            }
        }
    }

    fn leave(&self, seat: &Seat<CompositorState>, data: &mut CompositorState, serial: Serial) {
        match self {
            Self::Wayland(surface) => KeyboardTarget::leave(surface, seat, data, serial),
            Self::X11 {
                surface,
                wl_surface,
            } => {
                KeyboardTarget::leave(surface.as_ref(), seat, data, serial);
                // If X11Surface already detached its wl_surface (e.g. during UnmapNotify),
                // Smithay's `X11Surface::leave` skipped `wl_keyboard::leave` on the backing
                // wl_surface — deliver it explicitly so Xwayland never keeps stale keyboard focus.
                if surface.wl_surface().is_none() && wl_surface.alive() {
                    KeyboardTarget::leave(wl_surface, seat, data, serial);
                }
            }
        }
    }

    fn key(
        &self,
        seat: &Seat<CompositorState>,
        data: &mut CompositorState,
        key: KeysymHandle<'_>,
        state: KeyState,
        serial: Serial,
        time: u32,
    ) {
        match self {
            Self::Wayland(surface) => {
                KeyboardTarget::key(surface, seat, data, key, state, serial, time);
            }
            Self::X11 { surface, .. } => {
                KeyboardTarget::key(surface.as_ref(), seat, data, key, state, serial, time);
            }
        }
    }

    fn modifiers(
        &self,
        seat: &Seat<CompositorState>,
        data: &mut CompositorState,
        modifiers: ModifiersState,
        serial: Serial,
    ) {
        match self {
            Self::Wayland(surface) => {
                KeyboardTarget::modifiers(surface, seat, data, modifiers, serial);
            }
            Self::X11 { surface, .. } => {
                KeyboardTarget::modifiers(surface.as_ref(), seat, data, modifiers, serial);
            }
        }
    }
}

impl SeatHandler for CompositorState {
    type KeyboardFocus = KeyboardFocusTarget;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.protocols.seat
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&Self::KeyboardFocus>) {
        let focused_surface = focused.map(KeyboardFocusTarget::wl_surface_ref);
        let client =
            focused_surface.and_then(|surface| self.display_handle.get_client(surface.id()).ok());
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
        ime::on_keyboard_focus_changed(self, seat, focused_surface);
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        if *self.cursor.status() != image {
            self.cursor.set_status(image);
            self.mark_pointer_outputs_dirty(self.pointer_location);
        }
    }
}

impl TabletSeatHandler for CompositorState {
    fn tablet_tool_image(
        &mut self,
        _tool: &smithay::backend::input::TabletToolDescriptor,
        image: CursorImageStatus,
    ) {
        if *self.cursor.status() != image {
            self.cursor.set_status(image);
            self.mark_pointer_outputs_dirty(self.pointer_location);
        }
    }
}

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

/// Resolves the active Wayland `DnD` action from held keyboard modifiers (`Ctrl` = Copy,
/// `Shift` = Move, `Alt` / `Ctrl+Shift` = Ask), falling back to Smithay's default chooser.
#[must_use]
pub(crate) fn choose_dnd_action(
    modifiers: &ModifiersState,
    available: DndAction,
    preferred: DndAction,
) -> DndAction {
    if modifiers.ctrl && !modifiers.shift && available.contains(DndAction::Copy) {
        DndAction::Copy
    } else if modifiers.shift && !modifiers.ctrl && available.contains(DndAction::Move) {
        DndAction::Move
    } else if (modifiers.alt || (modifiers.ctrl && modifiers.shift))
        && available.contains(DndAction::Ask)
    {
        DndAction::Ask
    } else {
        default_action_chooser(available, preferred)
    }
}

impl DataDeviceHandler for CompositorState {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.protocols.data_device
    }

    fn action_choice(&mut self, available: DndAction, preferred: DndAction) -> DndAction {
        choose_dnd_action(&self.modifiers, available, preferred)
    }
}

impl ClientDndGrabHandler for CompositorState {
    fn started(
        &mut self,
        _source: Option<WlDataSource>,
        icon: Option<WlSurface>,
        _seat: Seat<Self>,
    ) {
        if let Some(prev) = self.dnd_icon.take() {
            self.leave_dnd_icon_outputs(&prev.surface);
        }
        self.dnd_grab_active = true;
        self.dnd_icon = icon.map(|surface| DndIcon {
            offset: take_pending_dnd_offset(&surface),
            surface,
        });
        self.sync_dnd_icon_output_enter();
        self.mark_pointer_outputs_dirty(self.pointer_location);
        debug!(
            has_icon = self.dnd_icon.is_some(),
            "client drag-and-drop grab started"
        );
    }

    fn dropped(&mut self, target: Option<WlSurface>, validated: bool, _seat: Seat<Self>) {
        self.dnd_grab_active = false;
        let removed_icon = self.dnd_icon.take();
        let had_icon = removed_icon.is_some();
        if let Some(icon) = removed_icon {
            self.leave_dnd_icon_outputs(&icon.surface);
        }
        let target_is_xwayland = target.as_ref().is_some_and(xwayland::is_xwayland_surface);
        self.cursor.set_status(CursorImageStatus::default_named());
        self.mark_pointer_outputs_dirty(self.pointer_location);
        if target_is_xwayland {
            debug!(
                had_icon,
                validated,
                "Wayland drag-and-drop ended over XWayland surface (Smithay 0.7 X11Wm exposes no XDND ClientMessage bridge)"
            );
        } else {
            debug!(had_icon, validated, "client drag-and-drop grab ended");
        }
    }
}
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
delegate_xdg_dialog!(CompositorState);
delegate_xdg_foreign!(CompositorState);
delegate_xdg_activation!(CompositorState);
delegate_xwayland_shell!(CompositorState);
delegate_xwayland_keyboard_grab!(CompositorState);
delegate_layer_shell!(CompositorState);
delegate_seat!(CompositorState);
delegate_cursor_shape!(CompositorState);
delegate_pointer_constraints!(CompositorState);
delegate_relative_pointer!(CompositorState);
delegate_data_device!(CompositorState);
delegate_data_control!(CompositorState);
delegate_ext_data_control!(CompositorState);
delegate_primary_selection!(CompositorState);
delegate_idle_inhibit!(CompositorState);
delegate_idle_notify!(CompositorState);
delegate_session_lock!(CompositorState);
delegate_keyboard_shortcuts_inhibit!(CompositorState);
delegate_security_context!(CompositorState);
delegate_output!(CompositorState);
delegate_text_input_manager!(CompositorState);
delegate_input_method_manager!(CompositorState);
delegate_xdg_toplevel_tag!(CompositorState);
delegate_xdg_system_bell!(CompositorState);
delegate_foreign_toplevel_list!(CompositorState);
delegate_virtual_keyboard_manager!(CompositorState);
delegate_fractional_scale!(CompositorState);
delegate_pointer_gestures!(CompositorState);
delegate_tablet_manager!(CompositorState);
delegate_presentation!(CompositorState);
delegate_fifo!(CompositorState);
delegate_commit_timing!(CompositorState);
delegate_content_type!(CompositorState);
delegate_alpha_modifier!(CompositorState);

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

        // Zero-area damage rectangles must NOT count as visual damage.
        assert!(!has_non_empty_damage(&[]));
        assert!(!has_non_empty_damage(&[
            Damage::Surface(Rectangle::new((0, 0).into(), (0, 100).into())),
            Damage::Buffer(Rectangle::new((10, 10).into(), (200, 0).into())),
            Damage::Surface(Rectangle::new((0, 0).into(), (0, 0).into())),
        ]));
        assert!(has_non_empty_damage(&[
            Damage::Surface(Rectangle::new((0, 0).into(), (0, 0).into())),
            Damage::Buffer(Rectangle::new((4, 4).into(), (1, 1).into())),
        ]));
    }

    #[test]
    fn destroyed_layer_surface_guard_sanitizes_zero_unanchored_dimensions_only() {
        use smithay::wayland::shell::wlr_layer::Anchor;

        let mut unanchored = LayerSurfaceCachedState::default();
        sanitize_destroyed_layer_pending_state(&mut unanchored);
        assert_eq!(unanchored.size.w, 1);
        assert_eq!(unanchored.size.h, 1);

        let mut anchored_h = LayerSurfaceCachedState {
            anchor: Anchor::LEFT | Anchor::RIGHT,
            ..LayerSurfaceCachedState::default()
        };
        sanitize_destroyed_layer_pending_state(&mut anchored_h);
        assert_eq!(anchored_h.size.w, 0);
        assert_eq!(anchored_h.size.h, 1);

        let mut anchored_v = LayerSurfaceCachedState {
            anchor: Anchor::TOP | Anchor::BOTTOM,
            ..LayerSurfaceCachedState::default()
        };
        sanitize_destroyed_layer_pending_state(&mut anchored_v);
        assert_eq!(anchored_v.size.w, 1);
        assert_eq!(anchored_v.size.h, 0);
    }

    #[test]
    fn choose_dnd_action_honors_ctrl_shift_alt_modifiers_with_fallback() {
        let all = DndAction::Copy | DndAction::Move | DndAction::Ask;

        let none = ModifiersState::default();
        assert_eq!(
            choose_dnd_action(&none, all, DndAction::Move),
            DndAction::Move
        );
        assert_eq!(
            choose_dnd_action(&none, all, DndAction::Copy),
            DndAction::Copy
        );

        let ctrl = ModifiersState {
            ctrl: true,
            ..ModifiersState::default()
        };
        assert_eq!(
            choose_dnd_action(&ctrl, all, DndAction::Move),
            DndAction::Copy
        );
        // Falls back cleanly when Copy is not offered.
        assert_eq!(
            choose_dnd_action(&ctrl, DndAction::Move, DndAction::Move),
            DndAction::Move
        );

        let shift = ModifiersState {
            shift: true,
            ..ModifiersState::default()
        };
        assert_eq!(
            choose_dnd_action(&shift, all, DndAction::Copy),
            DndAction::Move
        );

        let alt = ModifiersState {
            alt: true,
            ..ModifiersState::default()
        };
        assert_eq!(
            choose_dnd_action(&alt, all, DndAction::Move),
            DndAction::Ask
        );

        let ctrl_shift = ModifiersState {
            ctrl: true,
            shift: true,
            ..ModifiersState::default()
        };
        assert_eq!(
            choose_dnd_action(&ctrl_shift, all, DndAction::Move),
            DndAction::Ask
        );
    }

    #[test]
    fn nested_popup_flips_left_when_parent_menu_is_near_right_edge_of_maximized_window() {
        use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_positioner::{
            Anchor, ConstraintAdjustment, Gravity,
        };

        let submenu_positioner = PositionerState {
            rect_size: (260, 300).into(),
            anchor_rect: Rectangle::new((0, 120).into(), (310, 32).into()),
            anchor_edges: Anchor::TopRight,
            gravity: Gravity::BottomRight,
            constraint_adjustment: ConstraintAdjustment::FlipX
                | ConstraintAdjustment::SlideX
                | ConstraintAdjustment::FlipY
                | ConstraintAdjustment::SlideY,
            ..PositionerState::default()
        };

        // Maximized Chrome on a 1920x1080 output: 3-dots dropdown sits at (1600, 80) relative to
        // the window, leaving only 10px to the right of the 310px dropdown.
        let primary_bounds = Rectangle::new((0, 0).into(), (1920, 1080).into());
        let flipped = constrain_positioner_to_bounds(
            submenu_positioner,
            primary_bounds,
            (0, 0).into(),
            (1600, 80).into(),
        );
        assert_eq!(
            flipped,
            Rectangle::new((-260, 120).into(), (260, 300).into())
        );

        // Same maximized layout on an offset secondary output (HDMI-A-1 at (2560, 180)) with a
        // submenu near the bottom-right corner: flips left and slides up inside the output.
        let secondary_bounds = Rectangle::new((2560, 180).into(), (1920, 1080).into());
        let bottom_right_positioner = PositionerState {
            anchor_rect: Rectangle::new((0, 820).into(), (310, 32).into()),
            ..submenu_positioner
        };
        let secondary_constrained = constrain_positioner_to_bounds(
            bottom_right_positioner,
            secondary_bounds,
            (2560, 180).into(),
            (1600, 80).into(),
        );
        assert_eq!(secondary_constrained.loc.x, -260);
        // Global bottom edge: 180 + 80 + loc.y + 300 <= 180 + 1080.
        assert!(
            180 + 80 + secondary_constrained.loc.y + secondary_constrained.size.h <= 180 + 1080
        );

        // Unmaximized window with room to the right keeps the submenu on the right side.
        let unmaximized = constrain_positioner_to_bounds(
            submenu_positioner,
            primary_bounds,
            (100, 80).into(),
            (900, 60).into(),
        );
        assert_eq!(
            unmaximized,
            Rectangle::new((310, 120).into(), (260, 300).into())
        );

        // Nested submenu under a layer-shell popup (output-local coordinates) also flips left.
        let layer_nested = constrain_positioner_to_bounds(
            submenu_positioner,
            Rectangle::new((0, 0).into(), (1920, 1080).into()),
            (0, 0).into(),
            (1600, 32).into(),
        );
        assert_eq!(
            layer_nested,
            Rectangle::new((-260, 120).into(), (260, 300).into())
        );
    }
}
