//! `XWayland` lifecycle, `xwayland_shell_v1`, `X11Wm` window management, and bidirectional
//! X11 <-> Wayland clipboard & primary selection bridging.

use std::os::fd::OwnedFd;
use std::process::Stdio;

use gwm_core::{
    IpcEvent, LogicalRect, LogicalSize, PlacementRequest, PlacementSource, SsdLayout, WindowId,
    WindowMode, WindowRecord, resolve_initial_placement,
};
use smithay::desktop::Window;
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DisplayHandle, Resource};
use smithay::utils::{IsAlive, Logical, Rectangle, SERIAL_COUNTER, Size};
use smithay::wayland::compositor::CompositorClientState;
use smithay::wayland::selection::data_device::{
    clear_data_device_selection, current_data_device_selection_userdata,
    request_data_device_client_selection, set_data_device_selection,
};
use smithay::wayland::selection::primary_selection::{
    clear_primary_selection, current_primary_selection_userdata, request_primary_client_selection,
    set_primary_selection,
};
use smithay::wayland::selection::{SelectionSource, SelectionTarget};
use smithay::wayland::xwayland_shell::{XWaylandShellHandler, XWaylandShellState};
use smithay::xwayland::xwm::{
    Reorder, ResizeEdge, WmWindowProperty, WmWindowType, X11Window, XwmId,
};
use smithay::xwayland::{
    X11Surface, X11Wm, XWayland, XWaylandClientData, XWaylandEvent, XwmHandler,
};
use tracing::{debug, error, info, trace, warn};

use crate::error::CompositorError;
use crate::state::{CompositorState, SPLIT_GAP_PX};
use crate::window_ops;

/// Queued X11 -> Wayland selection transfer waiting for the backend's `calloop` [`LoopHandle`].
pub(crate) struct PendingX11SelectionSend {
    pub(crate) target: SelectionTarget,
    pub(crate) mime_type: String,
    pub(crate) fd: OwnedFd,
}

/// Runtime `XWayland` & `X11Wm` state stored inside [`crate::state::ProtocolState`].
#[derive(Default)]
pub(crate) struct XWaylandState {
    /// Active X11 window manager attached on `XWaylandEvent::Ready`.
    ///
    /// Kept resident after disconnect (while `connected` becomes `false` and `display_name`
    /// clears) so late buffered Wayland commits on a dying `XWayland` socket can never violate
    /// `XwmHandler::xwm_state`'s `&mut X11Wm` invariant.
    wm: Option<X11Wm>,
    /// Assigned X11 `DISPLAY` string (e.g. `":1"`) exported strictly to spawned child processes.
    display_name: Option<String>,
    /// `true` while the X11 WM connection is live.
    connected: bool,
    /// Deferred selection transfer requests from Wayland clients reading X11 selections.
    pending_selection_sends: Vec<PendingX11SelectionSend>,
}

impl XWaylandState {
    /// Returns the active X11 `DISPLAY` value (e.g. `":1"`), if `XWayland` is ready and connected.
    pub(crate) fn display_name(&self) -> Option<&str> {
        self.connected
            .then_some(self.display_name.as_deref())
            .flatten()
    }

    /// Returns `true` when `X11Wm` is attached and connected.
    pub(crate) const fn is_connected(&self) -> bool {
        self.connected && self.wm.is_some()
    }

    /// Raises `window` in X11 stacking order so X11 hit-testing matches `Space` Z-order.
    pub(crate) fn raise_window(&mut self, window: &Window) {
        if !self.connected {
            return;
        }
        let Some(x11) = window.x11_surface() else {
            return;
        };
        if let Some(wm) = self.wm.as_mut()
            && let Err(err) = wm.raise_window(x11)
        {
            debug!(?err, "failed to raise X11 window in X11Wm stacking order");
        }
    }

    /// Notifies X11 clients when a Wayland client updates or clears clipboard/primary selection.
    pub(crate) fn notify_wayland_selection(
        &mut self,
        target: SelectionTarget,
        mime_types: Option<Vec<String>>,
    ) {
        if !self.connected {
            return;
        }
        if let Some(wm) = self.wm.as_mut()
            && let Err(err) = wm.new_selection(target, mime_types)
        {
            debug!(
                ?err,
                ?target,
                "failed to forward Wayland selection to X11Wm"
            );
        }
    }

    /// Enqueues an X11 -> Wayland selection transfer to be executed on the backend's `calloop`.
    pub(crate) fn queue_selection_send(
        &mut self,
        target: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        if !self.connected {
            return;
        }
        self.pending_selection_sends.push(PendingX11SelectionSend {
            target,
            mime_type,
            fd,
        });
    }

    /// Returns `true` when deferred X11 selection transfers are queued.
    pub(crate) fn has_pending_selection_sends(&self) -> bool {
        !self.pending_selection_sends.is_empty()
    }
}

/// Spawns `Xwayland` eagerly and registers its readiness source on `loop_handle`.
///
/// On `XWaylandEvent::Ready`, attaches [`X11Wm`], records `DISPLAY` (`:<n>`) on
/// `CompositorState::protocols.xwayland`, and invokes `on_redraw`. On `XWaylandEvent::Error`,
/// logs cleanly and clears `DISPLAY` without panicking.
pub(crate) fn start_xwayland<D>(
    display_handle: &DisplayHandle,
    loop_handle: &LoopHandle<'static, D>,
    get_state: impl Fn(&mut D) -> &mut CompositorState + 'static,
    on_redraw: impl Fn(&mut D) + 'static,
) -> Result<(), CompositorError>
where
    D: XwmHandler + XWaylandShellHandler + 'static,
{
    let (xwayland, client) = XWayland::spawn(
        display_handle,
        None,
        std::iter::empty::<(&str, &str)>(),
        true,
        Stdio::null(),
        Stdio::null(),
        |_| {},
    )
    .map_err(|err| CompositorError::Wayland(format!("failed to spawn XWayland: {err}")))?;

    let tentative_display = format!(":{}", xwayland.display_number());
    info!(
        display = %tentative_display,
        "spawned XWayland server; waiting for XWaylandEvent::Ready"
    );

    let wm_loop_handle = loop_handle.clone();
    loop_handle
        .insert_source(xwayland, move |event, (), data| match event {
            XWaylandEvent::Ready {
                x11_socket,
                display_number,
            } => {
                let display_str = format!(":{display_number}");
                match X11Wm::start_wm(wm_loop_handle.clone(), x11_socket, client.clone()) {
                    Ok(wm) => {
                        let state = get_state(data);
                        state.protocols.xwayland.wm = Some(wm);
                        state.protocols.xwayland.display_name = Some(display_str.clone());
                        state.protocols.xwayland.connected = true;
                        info!(display = %display_str, "XWayland ready and X11Wm attached");
                        on_redraw(data);
                    }
                    Err(err) => {
                        error!(
                            ?err,
                            display = %display_str,
                            "failed to attach X11Wm to XWayland"
                        );
                    }
                }
            }
            XWaylandEvent::Error => {
                error!("XWayland server exited unexpectedly during startup");
                let state = get_state(data);
                state.protocols.xwayland.display_name = None;
                state.protocols.xwayland.connected = false;
                state.protocols.xwayland.pending_selection_sends.clear();
            }
        })
        .map_err(|err| {
            CompositorError::EventLoop(format!("failed to register XWayland event source: {err}"))
        })?;

    Ok(())
}

/// Drains queued X11 -> Wayland selection transfers using the backend's `calloop` [`LoopHandle`].
///
/// Zero-allocation fast path when no transfers are queued. Call right after
/// `display.dispatch_clients(&mut data.state)` in both `backend/udev.rs` and `backend/winit.rs`.
pub(crate) fn drain_pending_selection_sends<D>(
    data: &mut D,
    loop_handle: &LoopHandle<'static, D>,
    get_state: impl Fn(&mut D) -> &mut CompositorState,
) where
    D: XwmHandler + 'static,
{
    let state = get_state(data);
    if !state.protocols.xwayland.has_pending_selection_sends() {
        return;
    }
    if !state.protocols.xwayland.is_connected() {
        state.protocols.xwayland.pending_selection_sends.clear();
        return;
    }

    let pending: Vec<PendingX11SelectionSend> =
        std::mem::take(&mut state.protocols.xwayland.pending_selection_sends);

    if let Some(wm) = state.protocols.xwayland.wm.as_mut() {
        for req in pending {
            if let Err(err) =
                wm.send_selection(req.target, req.mime_type, req.fd, loop_handle.clone())
            {
                debug!(
                    ?err,
                    target = ?req.target,
                    "failed to initiate X11 selection transfer to Wayland client"
                );
            }
        }
    }
}

/// Returns the `XWayland` client's [`CompositorClientState`] when `client` is the `XWayland` server.
///
/// Call from `CompositorHandler::client_compositor_state` ahead of any fallback so `XWayland`
/// surfaces use their real per-client scale and compositor state.
pub(crate) fn client_compositor_state(client: &Client) -> Option<&CompositorClientState> {
    client
        .get_data::<XWaylandClientData>()
        .map(|data| &data.compositor_state)
}

/// Returns the backing [`WlSurface`] of either a Wayland `xdg_toplevel` or an `X11Surface` window.
pub(crate) fn window_wl_surface(window: &Window) -> Option<WlSurface> {
    if let Some(toplevel) = window.toplevel() {
        return Some(toplevel.wl_surface().clone());
    }
    window.x11_surface().and_then(X11Surface::wl_surface)
}

/// Returns `true` when `window` (either Wayland toplevel or X11 surface) owns `surface`.
pub(crate) fn window_matches_wl_surface(window: &Window, surface: &WlSurface) -> bool {
    if let Some(toplevel) = window.toplevel() {
        return toplevel.wl_surface() == surface;
    }
    window
        .x11_surface()
        .and_then(X11Surface::wl_surface)
        .is_some_and(|wl| &wl == surface)
}

/// Configures a managed `X11Surface` to match `rect`, `mode`, and `activated` state.
///
/// Intended to be called from `CompositorState::apply_window_rect` when `window.x11_surface()`
/// is `Some(surface)`.
pub(crate) fn configure_x11_window(
    surface: &X11Surface,
    rect: LogicalRect,
    mode: WindowMode,
    activated: bool,
) {
    if surface.is_override_redirect() {
        return;
    }
    let target = logical_rect_to_x11(rect);
    if let Err(err) = surface.configure(target) {
        debug!(
            ?err,
            xid = surface.window_id(),
            ?target,
            "failed to configure X11 surface"
        );
    }
    if let Err(err) = surface.set_maximized(matches!(mode, WindowMode::Maximized)) {
        debug!(
            ?err,
            xid = surface.window_id(),
            "failed to update X11 maximized state"
        );
    }
    if let Err(err) = surface.set_fullscreen(matches!(mode, WindowMode::Fullscreen { .. })) {
        debug!(
            ?err,
            xid = surface.window_id(),
            "failed to update X11 fullscreen state"
        );
    }
    set_x11_activated(surface, activated);
}

/// Updates `_NET_WM_STATE_FOCUSED` on a managed `X11Surface`.
pub(crate) fn set_x11_activated(surface: &X11Surface, activated: bool) {
    if surface.is_override_redirect() {
        return;
    }
    if let Err(err) = surface.set_activated(activated) {
        debug!(
            ?err,
            xid = surface.window_id(),
            activated,
            "failed to update X11 active state"
        );
    }
}

/// Requests a graceful close (`WM_DELETE_WINDOW` / destroy) on an `X11Surface`.
pub(crate) fn close_x11_window(surface: &X11Surface) {
    if let Err(err) = surface.close() {
        debug!(
            ?err,
            xid = surface.window_id(),
            "failed to close X11 surface"
        );
    }
}

/// Handles `wl_surface::commit` for mapped managed and override-redirect X11 windows so
/// Smithay's cached `Window::bbox()` stays synchronized on every X11 frame.
pub(crate) fn on_surface_commit(state: &mut CompositorState, surface: &WlSurface) -> bool {
    for window in state.desktop.windows.values() {
        if window
            .x11_surface()
            .and_then(X11Surface::wl_surface)
            .is_some_and(|wl| &wl == surface)
        {
            window.on_commit();
            return true;
        }
    }
    for window in &state.desktop.override_redirect_windows {
        if window
            .x11_surface()
            .and_then(X11Surface::wl_surface)
            .is_some_and(|wl| &wl == surface)
        {
            window.on_commit();
            return true;
        }
    }
    false
}

/// Removes dead override-redirect X11 windows from `DesktopState::override_redirect_windows`
/// and unmaps them from `Space`.
pub(crate) fn cleanup_dead_override_redirect(state: &mut CompositorState) {
    let mut i = 0;
    while i < state.desktop.override_redirect_windows.len() {
        let alive = state.desktop.override_redirect_windows[i].alive();
        if alive {
            i += 1;
        } else {
            let dead = state.desktop.override_redirect_windows.swap_remove(i);
            state.desktop.space.unmap_elem(&dead);
            state.mark_all_outputs_dirty();
        }
    }
}

/// Forwards Wayland client clipboard/primary selection changes to `X11Wm`.
///
/// Call from `SelectionHandler::new_selection`.
pub(crate) fn on_wayland_selection_changed(
    state: &mut CompositorState,
    target: SelectionTarget,
    source: Option<SelectionSource>,
) {
    let mime_types = source.map(|src| src.mime_types());
    state
        .protocols
        .xwayland
        .notify_wayland_selection(target, mime_types);
}

/// Queues a Wayland client's read request against the current X11 selection.
///
/// Call from `SelectionHandler::send_selection`.
pub(crate) fn on_wayland_send_selection(
    state: &mut CompositorState,
    target: SelectionTarget,
    mime_type: String,
    fd: OwnedFd,
) {
    state
        .protocols
        .xwayland
        .queue_selection_send(target, mime_type, fd);
}

impl XWaylandShellHandler for CompositorState {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.protocols.xwayland_shell
    }

    fn surface_associated(&mut self, _xwm: XwmId, wl_surface: WlSurface, surface: X11Surface) {
        debug!(
            xid = surface.window_id(),
            override_redirect = surface.is_override_redirect(),
            "associated X11 surface with wl_surface"
        );

        if let Some(window_id) = find_window_id_by_x11_surface(self, &surface) {
            if let Some(window) = self.desktop.windows.get(window_id) {
                window.on_commit();
            }
            self.mark_window_outputs_dirty(window_id);
            // If this X11 window is already the focused managed window and previously lacked
            // a `WlSurface` during `map_window_request`, deliver keyboard focus now.
            if self.core.windows.focused() == Some(window_id)
                && !self.has_exclusive_layer_focus()
                && let Some(keyboard) = self.seat.get_keyboard()
            {
                let serial = SERIAL_COUNTER.next_serial();
                keyboard.set_focus(self, Some(wl_surface), serial);
            }
            return;
        }

        if let Some(or_window) = self
            .desktop
            .override_redirect_windows
            .iter()
            .find(|win| win.x11_surface().is_some_and(|s| s == &surface))
        {
            or_window.on_commit();
            self.mark_surface_outputs(&wl_surface, true, false);
        }
    }
}

impl XwmHandler for CompositorState {
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        let Some(wm) = self.protocols.xwayland.wm.as_mut() else {
            // Smithay only invokes `XwmHandler::xwm_state` from `X11Wm`'s event source or
            // `xwayland_shell`'s `serial_commit_hook` after `X11Wm::start_wm` has populated `wm`.
            unreachable!("XwmHandler::xwm_state invoked before X11Wm::start_wm");
        };
        wm
    }

    fn new_window(&mut self, _xwm: XwmId, window: X11Surface) {
        trace!(
            xid = window.window_id(),
            class = %window.class(),
            instance = %window.instance(),
            "created unmapped X11 window"
        );
    }

    fn new_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        trace!(
            xid = window.window_id(),
            "created unmapped override-redirect X11 window"
        );
    }

    fn map_window_request(&mut self, _xwm: XwmId, surface: X11Surface) {
        if surface.is_override_redirect() {
            return;
        }
        if is_override_redirect_window(false, surface.window_type()) {
            if let Err(err) = surface.set_mapped(true) {
                debug!(
                    ?err,
                    xid = surface.window_id(),
                    "failed to map X11 popup window"
                );
            }
            let _ = surface.configure(None);
            map_override_redirect_x11_window(self, surface);
            return;
        }
        map_managed_x11_window(self, surface);
    }

    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, surface: X11Surface) {
        map_override_redirect_x11_window(self, surface);
    }

    fn unmapped_window(&mut self, _xwm: XwmId, surface: X11Surface) {
        unmap_x11_surface(self, &surface, true);
    }

    fn destroyed_window(&mut self, _xwm: XwmId, surface: X11Surface) {
        unmap_x11_surface(self, &surface, false);
    }

    fn configure_request(
        &mut self,
        _xwm: XwmId,
        surface: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        if surface.is_override_redirect() {
            if let Err(err) = surface.configure(None) {
                debug!(
                    ?err,
                    xid = surface.window_id(),
                    "failed to ack OR X11 configure"
                );
            }
            return;
        }

        if let Some(window_id) = find_window_id_by_x11_surface(self, &surface) {
            handle_managed_configure_request(self, window_id, &surface, x, y, w, h);
            return;
        }

        // Unmapped X11 window: merge requested coordinates with its current geometry.
        let geo = surface.geometry();
        let current = LogicalRect::new(geo.loc.x, geo.loc.y, geo.size.w.max(1), geo.size.h.max(1));
        let merged = merge_configure_request(current, x, y, w, h);
        if let Err(err) = surface.configure(logical_rect_to_x11(merged)) {
            debug!(
                ?err,
                xid = surface.window_id(),
                "failed to configure unmapped X11 window"
            );
        }
    }

    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        surface: X11Surface,
        geometry: Rectangle<i32, Logical>,
        _above: Option<X11Window>,
    ) {
        if let Some(or_window) = self
            .desktop
            .override_redirect_windows
            .iter()
            .find(|win| win.x11_surface().is_some_and(|s| s == &surface))
            .cloned()
        {
            if let Some(old_loc) = self.desktop.space.element_location(&or_window) {
                let bbox = or_window.bbox();
                self.mark_rect_outputs_dirty(Rectangle::new(
                    (old_loc.x + bbox.loc.x, old_loc.y + bbox.loc.y).into(),
                    bbox.size,
                ));
            }
            self.desktop
                .space
                .map_element(or_window, (geometry.loc.x, geometry.loc.y), false);
            self.mark_rect_outputs_dirty(geometry);
            return;
        }

        if let Some(window_id) = find_window_id_by_x11_surface(self, &surface)
            && let Some(window) = self.desktop.windows.get(window_id)
        {
            window.on_commit();
            self.mark_window_outputs_dirty(window_id);
        }
    }

    fn property_notify(&mut self, _xwm: XwmId, surface: X11Surface, property: WmWindowProperty) {
        if !matches!(
            property,
            WmWindowProperty::Title | WmWindowProperty::Class | WmWindowProperty::MotifHints
        ) {
            return;
        }
        let Some(window_id) = find_window_id_by_x11_surface(self, &surface) else {
            return;
        };
        if property == WmWindowProperty::MotifHints {
            let has_ssd =
                xwayland_window_wants_ssd(surface.is_override_redirect(), surface.is_decorated());
            self.set_window_ssd(window_id, has_ssd);
            return;
        }
        let app_id = extract_app_id(&surface.class(), &surface.instance());
        let title = extract_title(&surface.title());

        let mut changed = false;
        let mut app_id_changed = false;
        if let Some(record) = self.core.windows.get_mut(window_id) {
            if record.app_id != app_id {
                record.app_id = app_id;
                changed = true;
                app_id_changed = true;
            }
            if record.title != title {
                record.title = title;
                changed = true;
            }
        }
        if app_id_changed && self.refresh_window_vrr_eligibility(window_id) {
            changed = true;
        }
        if changed && let Some(snap) = self.window_snapshot(window_id) {
            self.mark_window_outputs_dirty(window_id);
            self.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
        }
    }

    fn maximize_request(&mut self, _xwm: XwmId, surface: X11Surface) {
        if let Some(window_id) = find_window_id_by_x11_surface(self, &surface) {
            self.set_maximized(window_id, true);
        } else if let Err(err) = surface.set_maximized(true) {
            debug!(
                ?err,
                xid = surface.window_id(),
                "failed pre-map X11 maximize"
            );
        }
    }

    fn unmaximize_request(&mut self, _xwm: XwmId, surface: X11Surface) {
        if let Some(window_id) = find_window_id_by_x11_surface(self, &surface) {
            self.set_maximized(window_id, false);
        } else if let Err(err) = surface.set_maximized(false) {
            debug!(
                ?err,
                xid = surface.window_id(),
                "failed pre-map X11 unmaximize"
            );
        }
    }

    fn fullscreen_request(&mut self, _xwm: XwmId, surface: X11Surface) {
        if let Some(window_id) = find_window_id_by_x11_surface(self, &surface) {
            self.set_fullscreen(window_id, true, None);
        } else if let Err(err) = surface.set_fullscreen(true) {
            debug!(
                ?err,
                xid = surface.window_id(),
                "failed pre-map X11 fullscreen"
            );
        }
    }

    fn unfullscreen_request(&mut self, _xwm: XwmId, surface: X11Surface) {
        if let Some(window_id) = find_window_id_by_x11_surface(self, &surface) {
            self.set_fullscreen(window_id, false, None);
        } else if let Err(err) = surface.set_fullscreen(false) {
            debug!(
                ?err,
                xid = surface.window_id(),
                "failed pre-map X11 unfullscreen"
            );
        }
    }

    fn minimize_request(&mut self, _xwm: XwmId, surface: X11Surface) {
        if let Some(window_id) = find_window_id_by_x11_surface(self, &surface) {
            let serial = SERIAL_COUNTER.next_serial();
            self.minimize_window(window_id, serial);
        }
    }

    fn unminimize_request(&mut self, _xwm: XwmId, surface: X11Surface) {
        if let Some(window_id) = find_window_id_by_x11_surface(self, &surface) {
            let serial = SERIAL_COUNTER.next_serial();
            self.raise_and_focus_window(window_id, serial);
        }
    }

    fn resize_request(
        &mut self,
        _xwm: XwmId,
        surface: X11Surface,
        button: u32,
        resize_edge: ResizeEdge,
    ) {
        let Some(window_id) = find_window_id_by_x11_surface(self, &surface) else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();
        window_ops::begin_x11_resize(self, window_id, button, serial, resize_edge);
    }

    fn move_request(&mut self, _xwm: XwmId, surface: X11Surface, button: u32) {
        let Some(window_id) = find_window_id_by_x11_surface(self, &surface) else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();
        window_ops::begin_x11_move(self, window_id, button, serial);
    }

    fn allow_selection_access(&mut self, _xwm: XwmId, _selection: SelectionTarget) -> bool {
        let keyboard_is_xwayland = self
            .seat
            .get_keyboard()
            .and_then(|kbd| kbd.current_focus())
            .is_some_and(|surface| is_xwayland_surface(&surface));

        let pointer_is_xwayland = self
            .seat
            .get_pointer()
            .and_then(|ptr| ptr.current_focus())
            .is_some_and(|surface| is_xwayland_surface(&surface));

        keyboard_is_xwayland || pointer_is_xwayland
    }

    fn send_selection(
        &mut self,
        _xwm: XwmId,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        match selection {
            SelectionTarget::Clipboard => {
                if let Err(err) = request_data_device_client_selection(&self.seat, mime_type, fd) {
                    debug!(
                        ?err,
                        ?selection,
                        "failed to fulfill X11 selection read from Wayland client"
                    );
                }
            }
            SelectionTarget::Primary => {
                if let Err(err) = request_primary_client_selection(&self.seat, mime_type, fd) {
                    debug!(
                        ?err,
                        ?selection,
                        "failed to fulfill X11 selection read from Wayland client"
                    );
                }
            }
        }
    }

    fn new_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        match selection {
            SelectionTarget::Clipboard => {
                set_data_device_selection(&self.display_handle, &self.seat, mime_types, ());
            }
            SelectionTarget::Primary => {
                set_primary_selection(&self.display_handle, &self.seat, mime_types, ());
            }
        }
    }

    fn cleared_selection(&mut self, _xwm: XwmId, selection: SelectionTarget) {
        match selection {
            SelectionTarget::Clipboard => {
                if current_data_device_selection_userdata(&self.seat).is_some() {
                    clear_data_device_selection(&self.display_handle, &self.seat);
                }
            }
            SelectionTarget::Primary => {
                if current_primary_selection_userdata(&self.seat).is_some() {
                    clear_primary_selection(&self.display_handle, &self.seat);
                }
            }
        }
    }

    fn disconnected(&mut self, _xwm: XwmId) {
        warn!("X11Wm lost connection to XWayland server");
        self.protocols.xwayland.connected = false;
        self.protocols.xwayland.display_name = None;
        self.protocols.xwayland.pending_selection_sends.clear();
    }
}

/// Implements [`XWaylandShellHandler`] and [`XwmHandler`] for a backend loop-data struct
/// (such as `WinitLoopData` or `UdevLoopData`) by forwarding every method to its
/// `CompositorState` field and triggering `on_dirty` on visual X11 state transitions.
macro_rules! delegate_xwm_backend {
    ($loop_ty:ty, $state_field:ident, $on_dirty:expr) => {
        #[allow(unused_qualifications)]
        impl smithay::wayland::xwayland_shell::XWaylandShellHandler for $loop_ty {
            fn xwayland_shell_state(
                &mut self,
            ) -> &mut smithay::wayland::xwayland_shell::XWaylandShellState {
                <crate::state::CompositorState as smithay::wayland::xwayland_shell::XWaylandShellHandler>::xwayland_shell_state(
                    &mut self.$state_field,
                )
            }

            fn surface_associated(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                wl_surface: smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
                surface: smithay::xwayland::X11Surface,
            ) {
                <crate::state::CompositorState as smithay::wayland::xwayland_shell::XWaylandShellHandler>::surface_associated(
                    &mut self.$state_field,
                    xwm,
                    wl_surface,
                    surface,
                );
                ($on_dirty)(self);
            }
        }

        #[allow(unused_qualifications)]
        impl smithay::xwayland::XwmHandler for $loop_ty {
            fn xwm_state(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
            ) -> &mut smithay::xwayland::X11Wm {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::xwm_state(
                    &mut self.$state_field,
                    xwm,
                )
            }

            fn new_window(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::new_window(
                    &mut self.$state_field,
                    xwm,
                    window,
                );
            }

            fn new_override_redirect_window(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::new_override_redirect_window(
                    &mut self.$state_field,
                    xwm,
                    window,
                );
            }

            fn map_window_request(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::map_window_request(
                    &mut self.$state_field,
                    xwm,
                    window,
                );
                ($on_dirty)(self);
            }

            fn map_window_notify(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::map_window_notify(
                    &mut self.$state_field,
                    xwm,
                    window,
                );
                ($on_dirty)(self);
            }

            fn mapped_override_redirect_window(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::mapped_override_redirect_window(
                    &mut self.$state_field,
                    xwm,
                    window,
                );
                ($on_dirty)(self);
            }

            fn unmapped_window(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::unmapped_window(
                    &mut self.$state_field,
                    xwm,
                    window,
                );
                ($on_dirty)(self);
            }

            fn destroyed_window(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::destroyed_window(
                    &mut self.$state_field,
                    xwm,
                    window,
                );
                ($on_dirty)(self);
            }

            fn configure_request(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
                x: Option<i32>,
                y: Option<i32>,
                w: Option<u32>,
                h: Option<u32>,
                reorder: Option<smithay::xwayland::xwm::Reorder>,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::configure_request(
                    &mut self.$state_field,
                    xwm,
                    window,
                    x,
                    y,
                    w,
                    h,
                    reorder,
                );
                ($on_dirty)(self);
            }

            fn configure_notify(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
                geometry: smithay::utils::Rectangle<i32, smithay::utils::Logical>,
                above: Option<smithay::xwayland::xwm::X11Window>,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::configure_notify(
                    &mut self.$state_field,
                    xwm,
                    window,
                    geometry,
                    above,
                );
                ($on_dirty)(self);
            }

            fn property_notify(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
                property: smithay::xwayland::xwm::WmWindowProperty,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::property_notify(
                    &mut self.$state_field,
                    xwm,
                    window,
                    property,
                );
            }

            fn maximize_request(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::maximize_request(
                    &mut self.$state_field,
                    xwm,
                    window,
                );
                ($on_dirty)(self);
            }

            fn unmaximize_request(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::unmaximize_request(
                    &mut self.$state_field,
                    xwm,
                    window,
                );
                ($on_dirty)(self);
            }

            fn fullscreen_request(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::fullscreen_request(
                    &mut self.$state_field,
                    xwm,
                    window,
                );
                ($on_dirty)(self);
            }

            fn unfullscreen_request(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::unfullscreen_request(
                    &mut self.$state_field,
                    xwm,
                    window,
                );
                ($on_dirty)(self);
            }

            fn minimize_request(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::minimize_request(
                    &mut self.$state_field,
                    xwm,
                    window,
                );
                ($on_dirty)(self);
            }

            fn unminimize_request(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::unminimize_request(
                    &mut self.$state_field,
                    xwm,
                    window,
                );
                ($on_dirty)(self);
            }

            fn resize_request(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
                button: u32,
                resize_edge: smithay::xwayland::xwm::ResizeEdge,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::resize_request(
                    &mut self.$state_field,
                    xwm,
                    window,
                    button,
                    resize_edge,
                );
            }

            fn move_request(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                window: smithay::xwayland::X11Surface,
                button: u32,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::move_request(
                    &mut self.$state_field,
                    xwm,
                    window,
                    button,
                );
            }

            fn allow_selection_access(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                selection: smithay::wayland::selection::SelectionTarget,
            ) -> bool {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::allow_selection_access(
                    &mut self.$state_field,
                    xwm,
                    selection,
                )
            }

            fn send_selection(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                selection: smithay::wayland::selection::SelectionTarget,
                mime_type: String,
                fd: std::os::fd::OwnedFd,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::send_selection(
                    &mut self.$state_field,
                    xwm,
                    selection,
                    mime_type,
                    fd,
                );
            }

            fn new_selection(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                selection: smithay::wayland::selection::SelectionTarget,
                mime_types: Vec<String>,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::new_selection(
                    &mut self.$state_field,
                    xwm,
                    selection,
                    mime_types,
                );
            }

            fn cleared_selection(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                selection: smithay::wayland::selection::SelectionTarget,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::cleared_selection(
                    &mut self.$state_field,
                    xwm,
                    selection,
                );
            }

            fn randr_primary_output_change(
                &mut self,
                xwm: smithay::xwayland::xwm::XwmId,
                output_name: Option<String>,
            ) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::randr_primary_output_change(
                    &mut self.$state_field,
                    xwm,
                    output_name,
                );
            }

            fn disconnected(&mut self, xwm: smithay::xwayland::xwm::XwmId) {
                <crate::state::CompositorState as smithay::xwayland::XwmHandler>::disconnected(
                    &mut self.$state_field,
                    xwm,
                );
            }
        }
    };
}

pub(crate) use delegate_xwm_backend;

fn remap_existing_x11_window(
    state: &mut CompositorState,
    existing_id: WindowId,
    surface: &X11Surface,
) {
    if let Err(err) = surface.set_mapped(true) {
        warn!(?err, ?existing_id, "failed to re-map existing X11 window");
    }
    state.sync_window_to_space(existing_id);
    if !state.has_exclusive_layer_focus() {
        let serial = SERIAL_COUNTER.next_serial();
        state.raise_and_focus_window(existing_id, serial);
    }
}

fn resolve_x11_initial_mode(
    placement_mode: WindowMode,
    placement_source: PlacementSource,
    is_dialog: bool,
    surface: &X11Surface,
    vrr_eligible: bool,
) -> WindowMode {
    if is_dialog {
        return placement_mode;
    }
    if surface.is_fullscreen() {
        WindowMode::Fullscreen { vrr_eligible }
    } else if crate::state::should_honor_precommit_maximize(
        placement_source,
        is_dialog,
        surface.is_maximized(),
    ) {
        WindowMode::Maximized
    } else {
        placement_mode
    }
}

fn map_managed_x11_window(state: &mut CompositorState, surface: X11Surface) {
    if let Some(existing_id) = find_window_id_by_x11_surface(state, &surface) {
        remap_existing_x11_window(state, existing_id, &surface);
        return;
    }

    let Some(active_output) = state.active_output_id() else {
        warn!("ignoring new X11 window: topology has no outputs");
        return;
    };

    let app_id = extract_app_id(&surface.class(), &surface.instance());
    let title = extract_title(&surface.title());
    let is_dialog = is_x11_dialog(
        surface.window_type(),
        surface.is_transient_for(),
        surface.min_size(),
        surface.max_size(),
    );
    let preferred_size = preferred_dialog_size(
        surface.min_size(),
        surface.max_size(),
        surface.geometry(),
        is_dialog,
    );
    let parent_window = surface
        .is_transient_for()
        .and_then(|parent_xid| find_window_id_by_x11_id(state, parent_xid));

    let request = PlacementRequest {
        app_id: app_id.as_deref(),
        title: title.as_deref(),
        is_dialog,
        preferred_size,
        parent_window,
        active_output,
    };

    let Ok(placement) = resolve_initial_placement(
        &request,
        &state.core.topology,
        &state.core.windows,
        &state.core.memory,
        &state.config.window_rules,
        SPLIT_GAP_PX,
    ) else {
        warn!(
            xid = surface.window_id(),
            "failed to resolve initial placement for X11 window"
        );
        return;
    };

    let output_id = placement.output;
    let Some(output_record) = state.core.topology.get(output_id) else {
        return;
    };
    let vrr_eligible = state.is_fullscreen_vrr_eligible(output_id, app_id.as_deref());
    let mode = resolve_x11_initial_mode(
        placement.mode,
        placement.source,
        is_dialog,
        &surface,
        vrr_eligible,
    );

    let record = WindowRecord {
        app_id,
        title,
        output: output_id,
        mode,
        floating_rect: placement.floating_rect,
        is_dialog,
        minimized: false,
    };
    let has_ssd = xwayland_window_wants_ssd(surface.is_override_redirect(), surface.is_decorated());
    let initial_rect = record.effective_rect_on(output_record, SPLIT_GAP_PX);
    let ssd_layout = SsdLayout::compute(initial_rect, has_ssd, mode);
    let window_id = state.core.windows.insert(record);
    state.desktop.window_ssd.insert(window_id, has_ssd);

    if let Err(err) = surface.set_mapped(true) {
        warn!(
            ?err,
            xid = surface.window_id(),
            "failed to mark X11 window mapped"
        );
    }

    let should_focus = !state.has_exclusive_layer_focus();
    configure_x11_window(&surface, ssd_layout.content_rect, mode, should_focus);

    let window = Window::new_x11_window(surface);
    window.user_data().insert_if_missing(|| window_id);
    state.desktop.windows.insert(window_id, window.clone());
    state.desktop.space.map_element(
        window.clone(),
        (ssd_layout.content_rect.x, ssd_layout.content_rect.y),
        true,
    );
    state.protocols.xwayland.raise_window(&window);

    if should_focus {
        let serial = SERIAL_COUNTER.next_serial();
        state.raise_and_focus_window(window_id, serial);
    }
    state.mark_output_dirty(output_id);
    if let Some(snap) = state.window_snapshot(window_id) {
        state.emit_ipc_event(&IpcEvent::WindowOpened { window: snap });
    }
    debug!(?window_id, ?output_id, ?initial_rect, ?mode, source = ?placement.source, is_dialog, "mapped managed X11 window");
}

fn map_override_redirect_x11_window(state: &mut CompositorState, surface: X11Surface) {
    let geo = surface.geometry();
    if let Some(existing) = state
        .desktop
        .override_redirect_windows
        .iter()
        .find(|win| win.x11_surface().is_some_and(|s| s == &surface))
        .cloned()
    {
        state
            .desktop
            .space
            .map_element(existing.clone(), (geo.loc.x, geo.loc.y), false);
        state.desktop.space.raise_element(&existing, false);
        state.mark_rect_outputs_dirty(geo);
        return;
    }

    let window = Window::new_x11_window(surface);
    // Intentionally attach NO `WindowId` user_data so override-redirect menus/tooltips/overlays
    // never receive borders, never pollute `WindowArena`/`window_memory.json`, and never steal focus.
    state
        .desktop
        .space
        .map_element(window.clone(), (geo.loc.x, geo.loc.y), false);
    state.desktop.space.raise_element(&window, false);
    state.desktop.override_redirect_windows.push(window);
    state.mark_rect_outputs_dirty(geo);

    trace!(?geo, "mapped override-redirect X11 window");
}

fn unmap_x11_surface(state: &mut CompositorState, surface: &X11Surface, mark_unmapped: bool) {
    if let Some(pos) = state
        .desktop
        .override_redirect_windows
        .iter()
        .position(|win| win.x11_surface().is_some_and(|s| s == surface))
    {
        let removed = state.desktop.override_redirect_windows.swap_remove(pos);
        if let Some(loc) = state.desktop.space.element_location(&removed) {
            let bbox = removed.bbox();
            state.mark_rect_outputs_dirty(Rectangle::new(
                (loc.x + bbox.loc.x, loc.y + bbox.loc.y).into(),
                bbox.size,
            ));
        }
        state.mark_rect_outputs_dirty(surface.geometry());
        state.desktop.space.unmap_elem(&removed);
        return;
    }

    if let Some(window_id) = find_window_id_by_x11_surface(state, surface) {
        if mark_unmapped && !surface.is_override_redirect() {
            let _ = surface.set_mapped(false);
        }
        state.unregister_window(window_id);
    }
}

fn handle_managed_configure_request(
    state: &mut CompositorState,
    window_id: WindowId,
    surface: &X11Surface,
    x: Option<i32>,
    y: Option<i32>,
    w: Option<u32>,
    h: Option<u32>,
) {
    let Some((output_id, mode, effective_rect)) =
        state.core.windows.get(window_id).and_then(|record| {
            let out = state.core.topology.get(record.output)?;
            Some((
                record.output,
                record.mode,
                record.effective_rect_on(out, SPLIT_GAP_PX),
            ))
        })
    else {
        return;
    };

    let has_ssd = state.window_has_ssd(window_id);
    match mode {
        WindowMode::Floating(current) => {
            let current_layout = SsdLayout::compute(current, has_ssd, mode);
            let titlebar_h = current_layout.titlebar_height();
            let merged_content = merge_configure_request(current_layout.content_rect, x, y, w, h);
            let merged_outer = LogicalRect::new(
                merged_content.x,
                merged_content.y.saturating_sub(titlebar_h),
                merged_content.w,
                merged_content.h.saturating_add(titlebar_h),
            );
            let clamped = state
                .core
                .topology
                .get(output_id)
                .map_or(merged_outer, |out| {
                    merged_outer.clamp_position_within(out.usable_bounds)
                });
            if let Some(record) = state.core.windows.get_mut(window_id) {
                record.floating_rect = clamped;
                record.mode = WindowMode::Floating(clamped);
            }
            state.apply_window_rect(window_id, clamped, WindowMode::Floating(clamped));
        }
        WindowMode::Maximized | WindowMode::Fullscreen { .. } | WindowMode::Snapped(_) => {
            // Re-assert compositor-owned bounds so X11 apps cannot escape maximized/snapped layout.
            let content_rect = SsdLayout::compute(effective_rect, has_ssd, mode).content_rect;
            if let Err(err) = surface.configure(logical_rect_to_x11(content_rect)) {
                debug!(
                    ?err,
                    xid = surface.window_id(),
                    "failed to re-assert X11 managed geometry on configure_request"
                );
            }
        }
    }
}

fn find_window_id_by_x11_surface(
    state: &CompositorState,
    surface: &X11Surface,
) -> Option<WindowId> {
    state.desktop.windows.iter().find_map(|(id, win)| {
        win.x11_surface()
            .is_some_and(|s| s == surface)
            .then_some(id)
    })
}

fn find_window_id_by_x11_id(state: &CompositorState, xid: X11Window) -> Option<WindowId> {
    state.desktop.windows.iter().find_map(|(id, win)| {
        win.x11_surface()
            .is_some_and(|s| s.window_id() == xid || s.mapped_window_id() == Some(xid))
            .then_some(id)
    })
}

fn is_xwayland_surface(surface: &WlSurface) -> bool {
    surface
        .client()
        .is_some_and(|client| client.get_data::<XWaylandClientData>().is_some())
}

/// Extracts canonical `app_id` from X11 `WM_CLASS` (`class` preferred over `instance`).
pub(crate) fn extract_app_id(class: &str, instance: &str) -> Option<String> {
    let trimmed_class = class.trim();
    if !trimmed_class.is_empty() {
        return Some(trimmed_class.to_owned());
    }
    let trimmed_instance = instance.trim();
    if !trimmed_instance.is_empty() {
        return Some(trimmed_instance.to_owned());
    }
    None
}

/// Extracts canonical window `title` from X11 `_NET_WM_NAME` / `WM_NAME`.
pub(crate) fn extract_title(title: &str) -> Option<String> {
    let trimmed = title.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Returns `true` when an X11 window should be classified as a floating transient/dialog.
pub(crate) fn is_x11_dialog(
    window_type: Option<WmWindowType>,
    transient_for: Option<X11Window>,
    min_size: Option<Size<i32, Logical>>,
    max_size: Option<Size<i32, Logical>>,
) -> bool {
    if transient_for.is_some() {
        return true;
    }
    if matches!(
        window_type,
        Some(WmWindowType::Dialog | WmWindowType::Utility | WmWindowType::Splash)
    ) {
        return true;
    }
    matches!((min_size, max_size), (Some(min), Some(max)) if min.w > 0 && min.h > 0 && min == max)
}

/// Resolves an X11 dialog's preferred logical size from `WM_NORMAL_HINTS` or initial geometry.
pub(crate) fn preferred_dialog_size(
    min_size: Option<Size<i32, Logical>>,
    max_size: Option<Size<i32, Logical>>,
    current_geometry: Rectangle<i32, Logical>,
    is_dialog: bool,
) -> Option<LogicalSize> {
    if let (Some(min), Some(max)) = (min_size, max_size)
        && min.w > 0
        && min.h > 0
        && min == max
    {
        return Some(LogicalSize::new(min.w, min.h));
    }
    if is_dialog && current_geometry.size.w > 0 && current_geometry.size.h > 0 {
        return Some(LogicalSize::new(
            current_geometry.size.w,
            current_geometry.size.h,
        ));
    }
    None
}

/// Converts a `gwm_core::LogicalRect` into a Smithay logical [`Rectangle`] with positive size.
pub(crate) fn logical_rect_to_x11(rect: LogicalRect) -> Rectangle<i32, Logical> {
    Rectangle::new(
        (rect.x, rect.y).into(),
        (rect.w.max(1), rect.h.max(1)).into(),
    )
}

/// Merges optional X11 `ConfigureRequest` fields onto `current` without overflow or zero sizes.
pub(crate) fn merge_configure_request(
    current: LogicalRect,
    x: Option<i32>,
    y: Option<i32>,
    w: Option<u32>,
    h: Option<u32>,
) -> LogicalRect {
    let next_x = x.unwrap_or(current.x);
    let next_y = y.unwrap_or(current.y);
    let next_w = w
        .map_or(current.w, |v| i32::try_from(v).unwrap_or(i32::MAX))
        .max(1);
    let next_h = h
        .map_or(current.h, |v| i32::try_from(v).unwrap_or(i32::MAX))
        .max(1);
    LogicalRect::new(next_x, next_y, next_w, next_h)
}

/// Classifies whether an X11 surface must bypass window management as an override-redirect popup.
pub(crate) const fn is_override_redirect_window(
    override_redirect: bool,
    window_type: Option<WmWindowType>,
) -> bool {
    override_redirect
        || matches!(
            window_type,
            Some(
                WmWindowType::DropdownMenu
                    | WmWindowType::PopupMenu
                    | WmWindowType::Tooltip
                    | WmWindowType::Menu
                    | WmWindowType::Notification
            )
        )
}

/// Returns `true` when an `XWayland` window should receive `gwm`'s Obsidian SSD titlebar.
///
/// In Smithay 0.7, `X11Surface::is_decorated()` returns `true` when `_MOTIF_WM_HINTS` sets
/// `MWM_HINTS_DECORATIONS` with `decorations == 0` (meaning the client draws its own CSD/frameless
/// chrome and requests NO compositor decorations), and `false` for normal undecorated X11 windows.
#[must_use]
const fn xwayland_window_wants_ssd(is_override_redirect: bool, client_is_decorated: bool) -> bool {
    !is_override_redirect && !client_is_decorated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_app_id_prefers_wm_class_then_instance() {
        assert_eq!(
            extract_app_id("Steam", "steamwebhelper").as_deref(),
            Some("Steam")
        );
        assert_eq!(
            extract_app_id("   ", "glxgears").as_deref(),
            Some("glxgears")
        );
        assert_eq!(extract_app_id("", "   "), None);
    }

    #[test]
    fn extract_title_trims_and_rejects_blank() {
        assert_eq!(extract_title("  glxgears  ").as_deref(), Some("glxgears"));
        assert_eq!(extract_title(""), None);
        assert_eq!(extract_title("   \t\n "), None);
    }

    #[test]
    fn dialog_classification_and_preferred_size() {
        let fixed = Some(Size::new(420, 260));
        assert!(is_x11_dialog(
            Some(WmWindowType::Normal),
            Some(42),
            None,
            None
        ));
        assert!(is_x11_dialog(Some(WmWindowType::Dialog), None, None, None));
        assert!(is_x11_dialog(
            Some(WmWindowType::Normal),
            None,
            fixed,
            fixed
        ));
        assert!(!is_x11_dialog(
            Some(WmWindowType::Normal),
            None,
            Some(Size::new(200, 150)),
            Some(Size::new(800, 600))
        ));

        assert_eq!(
            preferred_dialog_size(fixed, fixed, Rectangle::zero(), false),
            Some(LogicalSize::new(420, 260))
        );
        assert_eq!(
            preferred_dialog_size(
                None,
                None,
                Rectangle::new((10, 20).into(), (360, 220).into()),
                true
            ),
            Some(LogicalSize::new(360, 220))
        );
        assert_eq!(
            preferred_dialog_size(
                None,
                None,
                Rectangle::new((10, 20).into(), (800, 600).into()),
                false
            ),
            None
        );
    }

    #[test]
    fn configure_request_merge_and_rect_conversion_clamp_safely() {
        let base = LogicalRect::new(100, 200, 800, 600);
        let merged = merge_configure_request(base, Some(150), None, Some(0), Some(u32::MAX));
        assert_eq!(merged, LogicalRect::new(150, 200, 1, i32::MAX));

        let x11_rect = logical_rect_to_x11(LogicalRect::new(-10, 20, 0, -5));
        assert_eq!(x11_rect, Rectangle::new((-10, 20).into(), (1, 1).into()));
    }

    #[test]
    fn override_redirect_filtering_distinguishes_popups_from_managed_windows() {
        assert!(is_override_redirect_window(
            true,
            Some(WmWindowType::Normal)
        ));
        assert!(is_override_redirect_window(
            false,
            Some(WmWindowType::DropdownMenu)
        ));
        assert!(is_override_redirect_window(
            false,
            Some(WmWindowType::Tooltip)
        ));
        assert!(!is_override_redirect_window(
            false,
            Some(WmWindowType::Normal)
        ));
        assert!(!is_override_redirect_window(
            false,
            Some(WmWindowType::Dialog)
        ));
        assert!(!is_override_redirect_window(false, None));
    }

    #[test]
    fn xwayland_motif_hints_polarity_disables_ssd_for_frameless_csd_clients() {
        // Normal X11 window without MWM_HINTS decorations=0 -> Smithay is_decorated()==false -> SSD.
        assert!(xwayland_window_wants_ssd(false, false));
        // Frameless / custom-titlebar X11 app (MWM_HINTS decorations=0 -> is_decorated()==true) -> no SSD.
        assert!(!xwayland_window_wants_ssd(false, true));
        // Override-redirect popups/tooltips never get SSD regardless of Motif hints.
        assert!(!xwayland_window_wants_ssd(true, false));
        assert!(!xwayland_window_wants_ssd(true, true));
    }
}
