//! Split-borrow-friendly compositor state bridging `gwm-core` to Smithay `0.7`.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Child;
use std::sync::Arc;

use gwm_core::{
    DpmsAction, GwmConfig, IpcEvent, IpcRequest, IpcResponse, KeyAction, LogicalPoint, LogicalRect,
    LogicalSize, MemorySnapshot, MonitorRole, MonitorTarget, OutputId, OutputSnapshot,
    PlacementRequest, SnapPreset, StateSnapshot, Topology, WindowArena, WindowId,
    WindowMemoryStore, WindowMode, WindowRecord, WindowSnapshot, resolve_initial_placement,
};
use slotmap::SecondaryMap;
use smithay::desktop::{LayerSurface, PopupGrab, PopupManager, Space, Window};
use smithay::input::keyboard::{ModifiersState, XkbConfig};
use smithay::input::{Seat, SeatState};
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Clock, IsAlive, Logical, Monotonic, Point, SERIAL_COUNTER, Serial, Size};
use smithay::wayland::compositor::{
    CompositorClientState, CompositorState as WlCompositorState, with_states,
};
use smithay::wayland::cursor_shape::CursorShapeManagerState;
use smithay::wayland::dmabuf::DmabufState;
use smithay::wayland::drm_syncobj::DrmSyncobjState;
use smithay::wayland::idle_inhibit::IdleInhibitManagerState;
use smithay::wayland::output::OutputManagerState;
use smithay::wayland::pointer_constraints::PointerConstraintsState;
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::selection::primary_selection::PrimarySelectionState;
use smithay::wayland::shell::wlr_layer::WlrLayerShellState;
use smithay::wayland::shell::xdg::decoration::XdgDecorationState;
use smithay::wayland::shell::xdg::{
    SurfaceCachedState, ToplevelStateSet, ToplevelSurface, XdgShellState, XdgToplevelSurfaceData,
};
use smithay::wayland::shm::ShmState;
use smithay::wayland::single_pixel_buffer::SinglePixelBufferState;
use smithay::wayland::viewporter::ViewporterState;
use smithay::wayland::xdg_activation::XdgActivationState;
use smithay::wayland::xwayland_shell::XWaylandShellState;
use tracing::{debug, info, warn};

use crate::backend::BackendKind;
use crate::config::{self, RuntimeOptions};
use crate::cursor::CursorState;
use crate::error::CompositorError;
use crate::ipc::{self, IpcBroadcaster};
use crate::memory::{self, MemoryWriter};
use crate::protocols::companion::{self, IdleInhibitTracker};
use crate::protocols::dmabuf::{DmabufFeedbackRegistration, DmabufImportQueue};
use crate::protocols::drm_syncobj::PendingSyncBlockerQueue;
use crate::protocols::pointer_constraints;
use crate::protocols::xwayland::{self, XWaylandState};
use crate::render::{
    CURSOR_SEAM_MARGIN_PX, WINDOW_BORDER_PX, pointer_near_output, rect_intersects_output,
};

/// Canonical 1px split boundary between adjacent snapped windows (0px when maximized).
pub(crate) const SPLIT_GAP_PX: i32 = 1;
/// Maximum number of outputs tracked inline in [`OutputSet`] without heap allocation.
const MAX_TRACKED_OUTPUTS: usize = 8;

/// Zero-allocation fixed-capacity set of [`OutputId`]s for hot-path redraw scheduling.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct OutputSet {
    items: [Option<OutputId>; MAX_TRACKED_OUTPUTS],
    len: usize,
    all: bool,
}

impl OutputSet {
    /// Returns `true` when no outputs are marked.
    #[must_use]
    pub(crate) const fn is_empty(&self) -> bool {
        !self.all && self.len == 0
    }

    /// Marks every active output in this set.
    pub(crate) const fn mark_all(&mut self) {
        self.all = true;
    }

    /// Marks `output_id` in this set without heap allocation.
    pub(crate) fn mark(&mut self, output_id: OutputId) {
        if self.all {
            return;
        }
        let mut i = 0;
        while i < self.len {
            if self.items[i] == Some(output_id) {
                return;
            }
            i += 1;
        }
        if self.len < MAX_TRACKED_OUTPUTS {
            self.items[self.len] = Some(output_id);
            self.len += 1;
        } else {
            self.all = true;
        }
    }

    /// Returns `true` when `output_id` is included in this set.
    #[must_use]
    pub(crate) fn contains(&self, output_id: OutputId) -> bool {
        if self.all {
            return true;
        }
        let mut i = 0;
        while i < self.len {
            if self.items[i] == Some(output_id) {
                return true;
            }
            i += 1;
        }
        false
    }
}

/// Zero-allocation per-output redraw and frame-callback work queued during event dispatch.
///
/// Separates genuine visual damage (`dirty`) — which requires `DrmCompositor::render_frame` —
/// from pure `wl_surface::frame` callback registrations (`frame_callbacks`), which must be
/// served via refresh-paced timers without binding GPU framebuffers when no pixels changed.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct PendingRedraw {
    pub(crate) dirty: OutputSet,
    pub(crate) frame_callbacks: OutputSet,
}

/// Pre-commit fullscreen request recorded on a pending `xdg_toplevel`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum PendingFullscreenRequest {
    /// Client has not requested fullscreen before its initial commit.
    #[default]
    None,
    /// Client requested fullscreen on the resolved default output.
    AnyOutput,
    /// Client requested fullscreen on a specific output.
    Output(OutputId),
}

/// Newly created `xdg_toplevel` deferred until its first `wl_surface::commit` so `app_id`,
/// `title`, `parent`, and dialog size hints are known before sending the initial configure.
pub(crate) struct PendingToplevel {
    pub(crate) surface: ToplevelSurface,
    pub(crate) requested_maximized: bool,
    pub(crate) requested_fullscreen: PendingFullscreenRequest,
}

/// Newly created `zwlr_layer_surface_v1` awaiting its first commit to read `exclusive_zone`
/// and `keyboard_interactivity` before smart asymmetric output routing.
pub(crate) struct PendingLayerSurface {
    pub(crate) surface: LayerSurface,
    pub(crate) requested_output: Option<OutputId>,
}

/// Active keyboard focus held by a layer-shell surface (e.g. Fuzzel HUD on `DP-1`).
#[derive(Clone, Debug)]
pub(crate) struct LayerFocusState {
    pub(crate) surface: WlSurface,
    pub(crate) previous_window: Option<WindowId>,
    pub(crate) exclusive: bool,
}

/// Pure domain state owned by `gwm-core`, isolated for split-borrow ergonomics.
pub(crate) struct CoreState {
    pub(crate) topology: Topology,
    pub(crate) windows: WindowArena,
    pub(crate) memory: WindowMemoryStore,
}

/// Smithay desktop projections synchronized from [`CoreState`].
pub(crate) struct DesktopState {
    pub(crate) space: Space<Window>,
    pub(crate) windows: SecondaryMap<WindowId, Window>,
    pub(crate) outputs: SecondaryMap<OutputId, Output>,
    pub(crate) pending_toplevels: Vec<PendingToplevel>,
    pub(crate) pending_layers: Vec<PendingLayerSurface>,
    /// Unmanaged X11 override-redirect windows (menus, tooltips, Steam overlays) kept out of
    /// `WindowArena` and `window_memory.json`.
    pub(crate) override_redirect_windows: Vec<Window>,
}

/// Wayland protocol global states managed by Smithay delegates.
pub(crate) struct ProtocolState {
    pub(crate) compositor: WlCompositorState,
    pub(crate) xdg_shell: XdgShellState,
    pub(crate) layer_shell: WlrLayerShellState,
    /// Keeps the `zxdg_decoration_manager_v1` Wayland global registered for the compositor lifetime.
    pub(crate) _xdg_decoration: XdgDecorationState,
    pub(crate) shm: ShmState,
    pub(crate) dmabuf: DmabufState,
    pub(crate) dmabuf_feedback: Option<DmabufFeedbackRegistration>,
    pub(crate) dmabuf_imports: DmabufImportQueue,
    pub(crate) drm_syncobj: Option<DrmSyncobjState>,
    pub(crate) syncobj_blockers: PendingSyncBlockerQueue,
    pub(crate) seat: SeatState<CompositorState>,
    /// Keeps the `wp_cursor_shape_manager_v1` Wayland global registered for the compositor lifetime.
    pub(crate) _cursor_shape: CursorShapeManagerState,
    /// Keeps the `zwp_pointer_constraints_v1` Wayland global registered for the compositor lifetime.
    pub(crate) _pointer_constraints: PointerConstraintsState,
    /// Keeps the `zwp_relative_pointer_manager_v1` Wayland global registered for the compositor lifetime.
    pub(crate) _relative_pointer: RelativePointerManagerState,
    /// Keeps the `wp_viewporter` Wayland global registered for the compositor lifetime.
    pub(crate) _viewporter: ViewporterState,
    /// Keeps the `wp_single_pixel_buffer_manager_v1` Wayland global registered for the compositor lifetime.
    pub(crate) _single_pixel_buffer: SinglePixelBufferState,
    pub(crate) data_device: DataDeviceState,
    pub(crate) primary_selection: PrimarySelectionState,
    /// Keeps the `zwp_idle_inhibit_manager_v1` Wayland global registered for the compositor lifetime.
    pub(crate) _idle_inhibit: IdleInhibitManagerState,
    pub(crate) idle_inhibitors: IdleInhibitTracker,
    pub(crate) xdg_activation: XdgActivationState,
    pub(crate) xwayland_shell: XWaylandShellState,
    pub(crate) xwayland: XWaylandState,
    /// Keeps the `zxdg_output_manager_v1` Wayland global registered for the compositor lifetime.
    pub(crate) _output_manager: OutputManagerState,
    pub(crate) popups: PopupManager,
}

impl ProtocolState {
    /// Registers all core, gaming, companion, and `XWayland` Wayland protocol globals.
    fn new(display_handle: &DisplayHandle) -> Self {
        Self {
            compositor: WlCompositorState::new::<CompositorState>(display_handle),
            xdg_shell: XdgShellState::new::<CompositorState>(display_handle),
            layer_shell: WlrLayerShellState::new::<CompositorState>(display_handle),
            _xdg_decoration: XdgDecorationState::new::<CompositorState>(display_handle),
            shm: ShmState::new::<CompositorState>(display_handle, vec![]),
            dmabuf: DmabufState::new(),
            dmabuf_feedback: None,
            dmabuf_imports: DmabufImportQueue::default(),
            drm_syncobj: None,
            syncobj_blockers: PendingSyncBlockerQueue::default(),
            seat: SeatState::new(),
            _cursor_shape: CursorShapeManagerState::new::<CompositorState>(display_handle),
            _pointer_constraints: PointerConstraintsState::new::<CompositorState>(display_handle),
            _relative_pointer: RelativePointerManagerState::new::<CompositorState>(display_handle),
            _viewporter: ViewporterState::new::<CompositorState>(display_handle),
            _single_pixel_buffer: SinglePixelBufferState::new::<CompositorState>(display_handle),
            data_device: DataDeviceState::new::<CompositorState>(display_handle),
            primary_selection: PrimarySelectionState::new::<CompositorState>(display_handle),
            _idle_inhibit: IdleInhibitManagerState::new::<CompositorState>(display_handle),
            idle_inhibitors: IdleInhibitTracker::default(),
            xdg_activation: XdgActivationState::new::<CompositorState>(display_handle),
            xwayland_shell: XWaylandShellState::new::<CompositorState>(display_handle),
            xwayland: XWaylandState::default(),
            _output_manager: OutputManagerState::new_with_xdg_output::<CompositorState>(
                display_handle,
            ),
            popups: PopupManager::default(),
        }
    }
}

/// Queued DPMS action issued via IPC or keybinding for the native `udev` backend to execute.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct PendingDpmsRequest {
    pub(crate) action: DpmsAction,
    pub(crate) target: Option<MonitorTarget>,
}

/// Top-level compositor state with disjoint ownership domains for split borrows.
pub(crate) struct CompositorState {
    pub(crate) core: CoreState,
    pub(crate) desktop: DesktopState,
    pub(crate) protocols: ProtocolState,
    pub(crate) cursor: CursorState,
    pub(crate) config: GwmConfig,
    pub(crate) config_path: PathBuf,
    /// Monotonically incremented on every live `ReloadConfig` so backends re-apply device/timer config.
    pub(crate) config_generation: u64,
    pub(crate) ipc_socket_path: PathBuf,
    pub(crate) ipc: IpcBroadcaster,
    pub(crate) memory_writer: MemoryWriter,
    pub(crate) layer_focus: Option<LayerFocusState>,
    pub(crate) active_popup_grab: Option<PopupGrab<Self>>,
    pub(crate) spawned_children: Vec<Child>,
    pub(crate) autostart_enabled: bool,
    pub(crate) backend_kind: BackendKind,
    pub(crate) pending_vt_switch: Option<i32>,
    pub(crate) pending_dpms: Vec<PendingDpmsRequest>,
    /// Per-output visual damage and frame-callback work accumulated during event dispatch.
    pub(crate) pending_redraw: PendingRedraw,
    pub(crate) display_handle: DisplayHandle,
    pub(crate) seat: Seat<Self>,
    pub(crate) pointer_location: LogicalPoint,
    /// Last raw host pointer location in nested backends for delta-based seam traversal.
    pub(crate) last_raw_pointer: Option<LogicalPoint>,
    /// True while an interactive move grab owns cursor seam mapping directly.
    pub(crate) grab_owns_cursor_mapping: bool,
    pub(crate) modifiers: ModifiersState,
    pub(crate) clock: Clock<Monotonic>,
    pub(crate) running: bool,
    pub(crate) socket_name: OsString,
}

/// Per-client Wayland state attached when accepting connections.
#[derive(Default)]
pub(crate) struct ClientState {
    pub(crate) compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, client_id: ClientId) {
        debug!(?client_id, "wayland client connected");
    }

    fn disconnected(&self, client_id: ClientId, reason: DisconnectReason) {
        debug!(?client_id, ?reason, "wayland client disconnected");
    }
}

impl CompositorState {
    /// Initializes compositor state, Wayland globals, config, memory worker, and outputs.
    pub(crate) fn new(
        display_handle: DisplayHandle,
        topology: Topology,
        socket_name: OsString,
        options: &RuntimeOptions,
    ) -> Result<Self, CompositorError> {
        let (config, config_path) = config::load_config(options.config_path.as_deref())?;
        let state_path =
            memory::resolve_state_path(options.state_file.as_deref(), options.dev_mode);
        let memory_store = memory::load_memory_store(&state_path);
        let memory_writer = MemoryWriter::new(state_path)?;

        let display_name = socket_name.to_string_lossy();
        let ipc_socket_path = ipc::socket_path_for_display(&display_name);

        let mut protocols = ProtocolState::new(&display_handle);
        let mut seat = protocols.seat.new_wl_seat(&display_handle, "seat-0");
        init_seat_keyboard(&mut seat, &config.input)?;
        seat.add_pointer();

        let initial_pointer = topology.output_by_role(MonitorRole::Primary).map_or_else(
            || LogicalPoint::new(0.0, 0.0),
            |(_, record)| record.spec.logical_bounds.center(),
        );

        let mut state = Self {
            core: CoreState {
                topology,
                windows: WindowArena::new(),
                memory: memory_store,
            },
            desktop: DesktopState {
                space: Space::default(),
                windows: SecondaryMap::new(),
                outputs: SecondaryMap::new(),
                pending_toplevels: Vec::new(),
                pending_layers: Vec::new(),
                override_redirect_windows: Vec::new(),
            },
            protocols,
            cursor: CursorState::new_from_env(),
            config,
            config_path,
            config_generation: 0,
            ipc_socket_path,
            ipc: IpcBroadcaster::default(),
            memory_writer,
            layer_focus: None,
            active_popup_grab: None,
            spawned_children: Vec::new(),
            autostart_enabled: options.autostart,
            backend_kind: if options.dev_mode {
                BackendKind::Winit
            } else {
                BackendKind::Udev
            },
            pending_vt_switch: None,
            pending_dpms: Vec::new(),
            pending_redraw: PendingRedraw::default(),
            display_handle,
            seat,
            pointer_location: initial_pointer,
            last_raw_pointer: None,
            grab_owns_cursor_mapping: false,
            modifiers: ModifiersState::default(),
            clock: Clock::new(),
            running: true,
            socket_name,
        };

        state.sync_outputs_from_topology();
        Ok(state)
    }

    /// Flushes persisted window memory synchronously and removes the IPC socket file.
    pub(crate) fn shutdown(&mut self) {
        if let Err(err) = self.memory_writer.shutdown(Some(&self.core.memory)) {
            warn!(%err, "failed to flush window memory on shutdown");
        }
        ipc::remove_socket_file(&self.ipc_socket_path);
    }

    /// Launches configured `autostart` commands when `--autostart` is enabled.
    pub(crate) fn run_autostart(&mut self) {
        if !self.autostart_enabled {
            return;
        }
        let commands = self.config.autostart.clone();
        for cmd in &commands {
            self.spawn_shell_command(cmd);
        }
    }

    /// Spawns a detached shell command with `WAYLAND_DISPLAY`, `GWM_SOCKET`, and optional
    /// `XWayland` `DISPLAY` scoped strictly to the child process.
    pub(crate) fn spawn_shell_command(&mut self, command: &str) {
        let display_name = self.socket_name.to_string_lossy().into_owned();
        let xwayland_display = self.protocols.xwayland.display_name();
        match config::spawn_command(
            command,
            &display_name,
            &self.ipc_socket_path,
            xwayland_display,
        ) {
            Ok(child) => self.spawned_children.push(child),
            Err(err) => warn!(%err, command = %command, "failed to spawn command"),
        }
    }

    /// Projects every output in [`Topology`] into Smithay [`Output`] globals and [`Space`].
    fn sync_outputs_from_topology(&mut self) {
        let specs: Vec<(OutputId, gwm_core::MonitorSpec)> = self
            .core
            .topology
            .iter()
            .map(|(id, record)| (id, record.spec.clone()))
            .collect();

        for (output_id, spec) in specs {
            let subpixel = match spec.role {
                MonitorRole::Primary | MonitorRole::Secondary => Subpixel::None,
            };
            let physical = PhysicalProperties {
                size: (0, 0).into(),
                subpixel,
                make: String::from("gwm"),
                model: spec.edid_id.clone(),
            };
            let output = Output::new(spec.connector.clone(), physical);
            let mode = Mode {
                size: (spec.logical_bounds.w, spec.logical_bounds.h).into(),
                refresh: i32::try_from(spec.refresh_mhz).unwrap_or(i32::MAX),
            };
            output.change_current_state(
                Some(mode),
                Some(smithay::utils::Transform::Normal),
                Some(smithay::output::Scale::Integer(1)),
                Some((spec.logical_bounds.x, spec.logical_bounds.y).into()),
            );
            output.set_preferred(mode);
            output.user_data().insert_if_missing(|| output_id);
            let _global = output.create_global::<Self>(&self.display_handle);

            self.desktop
                .space
                .map_output(&output, (spec.logical_bounds.x, spec.logical_bounds.y));
            self.desktop.outputs.insert(output_id, output);

            info!(
                connector = %spec.connector,
                edid = %spec.edid_id,
                role = ?spec.role,
                bounds = ?spec.logical_bounds,
                refresh_mhz = spec.refresh_mhz,
                "mapped output from topology"
            );
        }
    }

    /// Drains accumulated per-output redraw and frame-callback work (zero allocation).
    pub(crate) fn take_pending_redraw(&mut self) -> PendingRedraw {
        std::mem::take(&mut self.pending_redraw)
    }

    /// Marks `output_id` visually dirty so the backend schedules a render on that output only.
    pub(crate) fn mark_output_dirty(&mut self, output_id: OutputId) {
        self.pending_redraw.dirty.mark(output_id);
    }

    /// Marks all active outputs visually dirty.
    pub(crate) fn mark_all_outputs_dirty(&mut self) {
        self.pending_redraw.dirty.mark_all();
    }

    /// Marks every output near `point` visually dirty (used for cursor motion and cursor shape changes).
    pub(crate) fn mark_pointer_outputs_dirty(&mut self, point: LogicalPoint) {
        for (output_id, record) in self.core.topology.iter() {
            if pointer_near_output(point, record.spec.logical_bounds, CURSOR_SEAM_MARGIN_PX) {
                self.pending_redraw.dirty.mark(output_id);
            }
        }
    }

    /// Marks every output whose logical bounds intersect `rect` visually dirty.
    pub(crate) fn mark_rect_outputs_dirty(
        &mut self,
        rect: smithay::utils::Rectangle<i32, Logical>,
    ) {
        let padded = smithay::utils::Rectangle::new(
            Point::new(
                rect.loc.x.saturating_sub(WINDOW_BORDER_PX),
                rect.loc.y.saturating_sub(WINDOW_BORDER_PX),
            ),
            Size::new(
                rect.size.w.saturating_add(2 * WINDOW_BORDER_PX),
                rect.size.h.saturating_add(2 * WINDOW_BORDER_PX),
            ),
        );
        for (output_id, record) in self.core.topology.iter() {
            if rect_intersects_output(padded, record.spec.logical_bounds) {
                self.pending_redraw.dirty.mark(output_id);
            }
        }
    }

    /// Marks `window_id`'s owning output and any output intersected by its current `Space` bbox dirty.
    pub(crate) fn mark_window_outputs_dirty(&mut self, window_id: WindowId) {
        let outputs = self.outputs_for_window(window_id);
        self.merge_output_set(outputs, true, false);
    }

    /// Routes a `wl_surface::commit`'s visual damage and/or `wl_surface::frame` callbacks to
    /// strictly the affected output(s) without waking unrelated monitors.
    pub(crate) fn mark_surface_outputs(
        &mut self,
        surface: &WlSurface,
        visual_damage: bool,
        has_frame_callbacks: bool,
    ) {
        if !visual_damage && !has_frame_callbacks {
            return;
        }
        let targets = self.resolve_outputs_for_surface(surface);
        if targets.is_empty() {
            // Unmapped or offscreen surface (never rendered or sent frame callbacks on any CRTC):
            // avoid waking unrelated outputs.
            return;
        }
        self.merge_output_set(targets, visual_damage, has_frame_callbacks);
    }

    fn merge_output_set(&mut self, set: OutputSet, visual_damage: bool, has_frame_callbacks: bool) {
        if set.all {
            if visual_damage {
                self.pending_redraw.dirty.mark_all();
            }
            if has_frame_callbacks {
                self.pending_redraw.frame_callbacks.mark_all();
            }
            return;
        }
        let mut i = 0;
        while i < set.len {
            if let Some(output_id) = set.items[i] {
                if visual_damage {
                    self.pending_redraw.dirty.mark(output_id);
                }
                if has_frame_callbacks {
                    self.pending_redraw.frame_callbacks.mark(output_id);
                }
            }
            i += 1;
        }
    }

    fn outputs_for_window(&self, window_id: WindowId) -> OutputSet {
        let mut set = OutputSet::default();
        if let Some(record) = self.core.windows.get(window_id) {
            set.mark(record.output);
        }
        if let Some(window) = self.desktop.windows.get(window_id)
            && let Some(loc) = self.desktop.space.element_location(window)
        {
            let bbox = window.bbox();
            let global = smithay::utils::Rectangle::new(
                Point::new(
                    loc.x + bbox.loc.x - WINDOW_BORDER_PX,
                    loc.y + bbox.loc.y - WINDOW_BORDER_PX,
                ),
                Size::new(
                    bbox.size.w + 2 * WINDOW_BORDER_PX,
                    bbox.size.h + 2 * WINDOW_BORDER_PX,
                ),
            );
            for (output_id, record) in self.core.topology.iter() {
                if rect_intersects_output(global, record.spec.logical_bounds) {
                    set.mark(output_id);
                }
            }
        }
        set
    }

    fn resolve_outputs_for_surface(&self, surface: &WlSurface) -> OutputSet {
        // Walk subsurface parentage up to the role-owning root surface.
        let mut root = surface.clone();
        while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
            root = parent;
        }

        // If `root` is a tracked popup, resolve via its parent toplevel/layer root surface.
        if let Some(popup) = self.protocols.popups.find_popup(&root)
            && let Ok(popup_root) = smithay::desktop::find_popup_root_surface(&popup)
        {
            root = popup_root;
        }

        // 1. Managed Wayland or X11 window.
        if let Some(window_id) = self.window_id_for_surface(&root) {
            return self.outputs_for_window(window_id);
        }

        // 2. Override-redirect X11 window.
        if let Some(or_window) = self
            .desktop
            .override_redirect_windows
            .iter()
            .find(|win| xwayland::window_matches_wl_surface(win, &root))
            && let Some(loc) = self.desktop.space.element_location(or_window)
        {
            let mut set = OutputSet::default();
            let bbox = or_window.bbox();
            let global = smithay::utils::Rectangle::new(
                Point::new(loc.x + bbox.loc.x, loc.y + bbox.loc.y),
                bbox.size,
            );
            for (output_id, record) in self.core.topology.iter() {
                if rect_intersects_output(global, record.spec.logical_bounds) {
                    set.mark(output_id);
                }
            }
            return set;
        }

        // 3. Mapped layer-shell surface.
        for (output_id, output) in &self.desktop.outputs {
            let map = smithay::desktop::layer_map_for_output(output);
            if map.layers().any(|layer| layer.wl_surface() == &root) {
                let mut set = OutputSet::default();
                set.mark(output_id);
                return set;
            }
        }

        // 4. Active client cursor surface.
        if self.cursor.active_surface() == Some(&root) {
            let mut set = OutputSet::default();
            for (output_id, record) in self.core.topology.iter() {
                if pointer_near_output(
                    self.pointer_location,
                    record.spec.logical_bounds,
                    CURSOR_SEAM_MARGIN_PX,
                ) {
                    set.mark(output_id);
                }
            }
            return set;
        }

        OutputSet::default()
    }

    /// Returns the output matching `role` along with its Smithay [`Output`] projection.
    pub(crate) fn output_for_role(&self, role: MonitorRole) -> Option<(OutputId, Output)> {
        let (id, _) = self.core.topology.output_by_role(role)?;
        let output = self.desktop.outputs.get(id)?.clone();
        Some((id, output))
    }

    /// Returns the output under the current pointer, falling back to the primary output.
    pub(crate) fn active_output_id(&self) -> Option<OutputId> {
        self.core
            .topology
            .output_at(self.pointer_location)
            .map(|(id, _)| id)
            .or_else(|| {
                self.core
                    .topology
                    .output_by_role(MonitorRole::Primary)
                    .map(|(id, _)| id)
            })
            .or_else(|| self.core.topology.iter().next().map(|(id, _)| id))
    }

    /// Reads the generational [`WindowId`] attached to a Smithay [`Window`].
    pub(crate) fn window_id_of(window: &Window) -> Option<WindowId> {
        window.user_data().get::<WindowId>().copied()
    }

    /// Reads the generational [`OutputId`] attached to a Smithay [`Output`].
    pub(crate) fn output_id_of(output: &Output) -> Option<OutputId> {
        output.user_data().get::<OutputId>().copied()
    }

    /// Finds the [`WindowId`] owning `surface`, if it is a managed Wayland or X11 window.
    pub(crate) fn window_id_for_surface(&self, surface: &WlSurface) -> Option<WindowId> {
        self.desktop
            .space
            .elements()
            .find(|window| xwayland::window_matches_wl_surface(window, surface))
            .and_then(Self::window_id_of)
    }

    /// Finds the top-most window and its [`WindowId`] at `point`.
    pub(crate) fn window_under(&self, point: LogicalPoint) -> Option<(WindowId, Window)> {
        let (window, _) = self.desktop.space.element_under(to_smithay_point(point))?;
        let window_id = Self::window_id_of(window)?;
        Some((window_id, window.clone()))
    }

    /// Returns the Wayland surface and its global logical origin under `point`.
    pub(crate) fn surface_under_pointer(
        &self,
        point: LogicalPoint,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        let pos = to_smithay_point(point);
        let (window, window_loc) = self.desktop.space.element_under(pos)?;
        let local = pos - window_loc.to_f64();
        let (surface, surface_offset) =
            window.surface_under(local, smithay::desktop::WindowSurfaceType::ALL)?;
        Some((surface, (window_loc + surface_offset).to_f64()))
    }

    /// Returns `true` when an exclusive-keyboard layer surface currently holds focus.
    pub(crate) fn has_exclusive_layer_focus(&self) -> bool {
        self.layer_focus.as_ref().is_some_and(|f| f.exclusive)
    }

    /// Grants keyboard focus to a layer-shell surface, saving the previously focused window
    /// for automatic restoration when the layer unmaps or closes.
    pub(crate) fn set_layer_keyboard_focus(
        &mut self,
        surface: WlSurface,
        exclusive: bool,
        serial: Serial,
    ) {
        let previous_window = self
            .layer_focus
            .as_ref()
            .and_then(|existing| existing.previous_window)
            .or_else(|| self.core.windows.focused());

        self.layer_focus = Some(LayerFocusState {
            surface: surface.clone(),
            previous_window,
            exclusive,
        });

        pointer_constraints::deactivate_active_constraint(self);

        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, Some(surface), serial);
        }
    }

    /// Releases layer keyboard focus if `surface` currently holds it and restores focus to the
    /// previously focused managed window.
    pub(crate) fn clear_layer_keyboard_focus(&mut self, surface: &WlSurface, serial: Serial) {
        let matches_current = self
            .layer_focus
            .as_ref()
            .is_some_and(|focus| &focus.surface == surface);
        if !matches_current {
            return;
        }

        let previous = self
            .layer_focus
            .take()
            .and_then(|focus| focus.previous_window);

        let restore_target = previous
            .filter(|&id| self.core.windows.get(id).is_some())
            .or_else(|| self.core.windows.focused());

        if let Some(window_id) = restore_target {
            self.raise_and_focus_window(window_id, serial);
        } else if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, None, serial);
        }
    }

    /// Enqueues a newly created `xdg_toplevel` until its first `wl_surface::commit` so
    /// `app_id`, `title`, `parent`, and dialog size hints can drive zero-flash initial placement.
    pub(crate) fn enqueue_pending_toplevel(&mut self, surface: ToplevelSurface) {
        debug!("enqueued pending xdg toplevel awaiting initial commit");
        self.desktop.pending_toplevels.push(PendingToplevel {
            surface,
            requested_maximized: false,
            requested_fullscreen: PendingFullscreenRequest::None,
        });
    }

    /// Removes a pending toplevel if the client destroyed it before its first commit.
    pub(crate) fn remove_pending_toplevel(&mut self, wl_surface: &WlSurface) -> bool {
        let before = self.desktop.pending_toplevels.len();
        self.desktop
            .pending_toplevels
            .retain(|pending| pending.surface.wl_surface() != wl_surface);
        self.desktop.pending_toplevels.len() != before
    }

    /// Handles a `wl_surface::commit` for either a pending or already-mapped `xdg_toplevel`.
    ///
    /// Returns `true` if `surface` belonged to a pending or mapped toplevel.
    pub(crate) fn handle_toplevel_commit(&mut self, surface: &WlSurface) -> bool {
        if let Some(pos) = self
            .desktop
            .pending_toplevels
            .iter()
            .position(|pending| pending.surface.wl_surface() == surface)
        {
            let pending = self.desktop.pending_toplevels.swap_remove(pos);
            self.finalize_pending_toplevel(pending);
            return true;
        }

        if let Some(window_id) = self.window_id_for_surface(surface)
            && let Some(window) = self.desktop.windows.get(window_id).cloned()
        {
            window.on_commit();
            if let Some(toplevel) = window.toplevel() {
                self.sync_toplevel_metadata(toplevel);
                if !toplevel.is_initial_configure_sent() {
                    toplevel.send_configure();
                }
            }
            return true;
        }

        false
    }

    fn finalize_pending_toplevel(&mut self, pending: PendingToplevel) {
        let Some(active_output) = self.active_output_id() else {
            warn!("ignoring new toplevel: topology has no outputs");
            return;
        };

        let wl_surface = pending.surface.wl_surface().clone();
        let attrs = read_toplevel_attrs(&wl_surface);

        let fixed_dialog_size = (attrs.min_size.w > 0
            && attrs.min_size.h > 0
            && attrs.min_size.w == attrs.max_size.w
            && attrs.min_size.h == attrs.max_size.h)
            .then_some(LogicalSize::new(attrs.min_size.w, attrs.min_size.h));
        let is_dialog = attrs.parent.is_some() || fixed_dialog_size.is_some();
        let parent_window = attrs
            .parent
            .as_ref()
            .and_then(|parent| self.window_id_for_surface(parent));

        let request = PlacementRequest {
            app_id: attrs.app_id.as_deref(),
            title: attrs.title.as_deref(),
            is_dialog,
            preferred_size: fixed_dialog_size,
            parent_window,
            active_output,
        };

        let Ok(placement) = resolve_initial_placement(
            &request,
            &self.core.topology,
            &self.core.windows,
            &self.core.memory,
            &self.config.window_rules,
            SPLIT_GAP_PX,
        ) else {
            warn!("failed to resolve initial placement for toplevel");
            return;
        };

        let (output_id, mode) = self.apply_precommit_mode_overrides(
            placement.output,
            placement.mode,
            is_dialog,
            pending.requested_maximized,
            pending.requested_fullscreen,
        );

        let Some(output_record) = self.core.topology.get(output_id) else {
            return;
        };
        let record = WindowRecord {
            app_id: attrs.app_id,
            title: attrs.title,
            output: output_id,
            mode,
            floating_rect: placement.floating_rect,
            is_dialog,
        };
        let configure_bounds = if matches!(mode, WindowMode::Fullscreen { .. }) {
            output_record.spec.logical_bounds
        } else {
            output_record.usable_bounds
        };
        let initial_rect = record.effective_rect_on(output_record, SPLIT_GAP_PX);
        let window_id = self.core.windows.insert(record);

        let window = Window::new_wayland_window(pending.surface);
        window.user_data().insert_if_missing(|| window_id);
        self.desktop.windows.insert(window_id, window.clone());
        self.desktop
            .space
            .map_element(window.clone(), (initial_rect.x, initial_rect.y), true);

        let should_focus = !self.has_exclusive_layer_focus();
        send_initial_toplevel_configure(
            &window,
            initial_rect,
            configure_bounds,
            mode,
            should_focus,
        );

        if should_focus {
            let serial = SERIAL_COUNTER.next_serial();
            self.apply_focus_to_window(window_id, serial);
        }
        self.mark_output_dirty(output_id);

        if let Some(snap) = self.window_snapshot(window_id) {
            self.emit_ipc_event(&IpcEvent::WindowOpened { window: snap });
        }

        debug!(
            ?window_id,
            ?output_id,
            ?initial_rect,
            ?mode,
            source = ?placement.source,
            is_dialog,
            "finalized deferred initial xdg toplevel placement"
        );
    }

    fn apply_precommit_mode_overrides(
        &self,
        mut output_id: OutputId,
        mut mode: WindowMode,
        is_dialog: bool,
        requested_maximized: bool,
        requested_fullscreen: PendingFullscreenRequest,
    ) -> (OutputId, WindowMode) {
        if is_dialog {
            return (output_id, mode);
        }
        match requested_fullscreen {
            PendingFullscreenRequest::Output(target_out) => {
                if self.core.topology.get(target_out).is_some() {
                    output_id = target_out;
                }
                let vrr_eligible = self
                    .core
                    .topology
                    .get(output_id)
                    .is_some_and(|o| o.spec.role == MonitorRole::Primary);
                mode = WindowMode::Fullscreen { vrr_eligible };
            }
            PendingFullscreenRequest::AnyOutput => {
                let vrr_eligible = self
                    .core
                    .topology
                    .get(output_id)
                    .is_some_and(|o| o.spec.role == MonitorRole::Primary);
                mode = WindowMode::Fullscreen { vrr_eligible };
            }
            PendingFullscreenRequest::None => {
                if requested_maximized {
                    mode = WindowMode::Maximized;
                }
            }
        }
        (output_id, mode)
    }

    /// Synchronizes dynamic `title` / `app_id` updates from `XdgToplevelSurfaceData`.
    pub(crate) fn sync_toplevel_metadata(&mut self, surface: &ToplevelSurface) {
        let Some(window_id) = self.window_id_for_surface(surface.wl_surface()) else {
            return;
        };
        let attrs = read_toplevel_attrs(surface.wl_surface());
        let mut changed = false;
        if let Some(record) = self.core.windows.get_mut(window_id) {
            if record.app_id != attrs.app_id {
                record.app_id = attrs.app_id;
                changed = true;
            }
            if record.title != attrs.title {
                record.title = attrs.title;
                changed = true;
            }
        }
        if changed && let Some(snap) = self.window_snapshot(window_id) {
            self.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
        }
    }

    /// Handles `xdg_toplevel::set_maximized` / `unset_maximized` for both pending and mapped toplevels.
    pub(crate) fn set_maximized_for_surface(&mut self, surface: &ToplevelSurface, maximized: bool) {
        if let Some(pending) = self
            .desktop
            .pending_toplevels
            .iter_mut()
            .find(|p| p.surface.wl_surface() == surface.wl_surface())
        {
            pending.requested_maximized = maximized;
            return;
        }
        if let Some(window_id) = self.window_id_for_surface(surface.wl_surface()) {
            self.set_maximized(window_id, maximized);
        } else if surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }

    /// Handles `xdg_toplevel::set_fullscreen` / `unset_fullscreen` for both pending and mapped toplevels.
    pub(crate) fn set_fullscreen_for_surface(
        &mut self,
        surface: &ToplevelSurface,
        fullscreen: bool,
        requested_output: Option<OutputId>,
    ) {
        if let Some(pending) = self
            .desktop
            .pending_toplevels
            .iter_mut()
            .find(|p| p.surface.wl_surface() == surface.wl_surface())
        {
            pending.requested_fullscreen = if fullscreen {
                requested_output.map_or(
                    PendingFullscreenRequest::AnyOutput,
                    PendingFullscreenRequest::Output,
                )
            } else {
                PendingFullscreenRequest::None
            };
            return;
        }
        if let Some(window_id) = self.window_id_for_surface(surface.wl_surface()) {
            self.set_fullscreen(window_id, fullscreen, requested_output);
        } else if surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }

    /// Updates an output's usable work area (`usable_bounds`) from layer-shell exclusive zones,
    /// re-syncs affected windows on that output, and broadcasts `OutputUsableBoundsChanged`.
    pub(crate) fn sync_output_usable_bounds(
        &mut self,
        output_id: OutputId,
        usable_rect: LogicalRect,
    ) {
        let previous = self.core.topology.get(output_id).map(|r| r.usable_bounds);
        let Ok(clamped) = self.core.topology.set_usable_bounds(output_id, usable_rect) else {
            warn!(
                ?output_id,
                ?usable_rect,
                "ignoring invalid usable bounds update"
            );
            return;
        };

        if previous == Some(clamped) {
            return;
        }

        let affected: Vec<WindowId> = self
            .core
            .windows
            .windows_on_output(output_id)
            .map(|(id, _)| id)
            .collect();
        for window_id in affected {
            self.sync_window_to_space(window_id);
        }
        self.mark_output_dirty(output_id);

        if let Some(record) = self.core.topology.get(output_id) {
            let output_snap = OutputSnapshot::from_record(output_id, record);
            self.emit_ipc_event(&IpcEvent::OutputUsableBoundsChanged {
                output: output_snap,
            });
        }
        debug!(?output_id, usable_bounds = ?clamped, "updated output usable_bounds");
    }

    /// Records `window_id`'s current output, mode, and normalized floating geometry into
    /// [`WindowMemoryStore`] and schedules a debounced disk write if it changed.
    pub(crate) fn record_window_memory(&mut self, window_id: WindowId) {
        let Some(record) = self.core.windows.get(window_id) else {
            return;
        };
        if self.core.memory.record_window(record, &self.core.topology) {
            self.memory_writer.schedule_save(&self.core.memory);
        }
    }

    /// Removes a window from both [`WindowArena`] and [`Space`], persisting its memory first.
    pub(crate) fn unregister_window(&mut self, window_id: WindowId) {
        self.mark_window_outputs_dirty(window_id);
        self.record_window_memory(window_id);

        let _ = self.core.windows.remove(window_id);
        if let Some(window) = self.desktop.windows.remove(window_id) {
            self.desktop.space.unmap_elem(&window);
        }

        if let Some(layer_focus) = self.layer_focus.as_mut()
            && layer_focus.previous_window == Some(window_id)
        {
            layer_focus.previous_window = self.core.windows.focused();
        }

        self.emit_ipc_event(&IpcEvent::WindowClosed {
            window_id: window_id.to_raw(),
        });

        if self.has_exclusive_layer_focus() {
            return;
        }

        if let Some(next_focused) = self.core.windows.focused() {
            let serial = SERIAL_COUNTER.next_serial();
            self.apply_focus_to_window(next_focused, serial);
        } else {
            pointer_constraints::deactivate_active_constraint(self);
            if let Some(keyboard) = self.seat.get_keyboard() {
                let serial = SERIAL_COUNTER.next_serial();
                keyboard.set_focus(self, None, serial);
            }
            self.emit_ipc_event(&IpcEvent::FocusChanged { window: None });
        }
    }

    /// Raises `window_id` to the top of [`Space`], updates MRU focus, and moves keyboard focus
    /// (unless an exclusive-keyboard layer surface is active).
    pub(crate) fn raise_and_focus_window(&mut self, window_id: WindowId, serial: Serial) {
        if self.core.windows.focus(window_id).is_err() {
            return;
        }
        // Clicking or explicitly focusing a window clears non-exclusive (OnDemand) layer focus.
        if self
            .layer_focus
            .as_ref()
            .is_some_and(|focus| !focus.exclusive)
        {
            self.layer_focus = None;
        }
        self.apply_focus_to_window(window_id, serial);
    }

    fn apply_focus_to_window(&mut self, window_id: WindowId, serial: Serial) {
        let Some(window) = self.desktop.windows.get(window_id).cloned() else {
            return;
        };
        self.desktop.space.raise_element(&window, true);
        self.protocols.xwayland.raise_window(&window);
        // Keep active X11 override-redirect popups/menus/overlays above managed windows.
        for or_window in &self.desktop.override_redirect_windows {
            if or_window.alive() {
                self.desktop.space.raise_element(or_window, false);
            }
        }
        self.mark_window_outputs_dirty(window_id);

        let all_ids: Vec<WindowId> = self.core.windows.iter().map(|(id, _)| id).collect();
        for id in all_ids {
            if let Some(win) = self.desktop.windows.get(id) {
                let is_active = id == window_id;
                if let Some(toplevel) = win.toplevel() {
                    let changed = toplevel.with_pending_state(|state| {
                        if is_active {
                            state.states.set(xdg_toplevel::State::Activated)
                        } else {
                            state.states.unset(xdg_toplevel::State::Activated)
                        }
                    });
                    if changed && toplevel.is_initial_configure_sent() {
                        toplevel.send_pending_configure();
                    }
                } else if let Some(x11) = win.x11_surface() {
                    xwayland::set_x11_activated(x11, is_active);
                }
            }
        }

        if !self.has_exclusive_layer_focus() {
            let focus_surface = xwayland::window_wl_surface(&window);
            pointer_constraints::deactivate_constraint_if_not_surface(self, focus_surface.as_ref());
            if let Some(keyboard) = self.seat.get_keyboard() {
                keyboard.set_focus(self, focus_surface, serial);
            }
        }

        let snap = self.window_snapshot(window_id);
        self.emit_ipc_event(&IpcEvent::FocusChanged { window: snap });
    }

    /// Cycles focus forward through the MRU window stack (`Alt+Tab`).
    pub(crate) fn focus_next(&mut self, serial: Serial) {
        if let Some(next_id) = self.core.windows.focus_next() {
            self.apply_focus_to_window(next_id, serial);
        }
    }

    /// Cycles focus backward through the MRU window stack (`Alt+Shift+Tab`).
    pub(crate) fn focus_prev(&mut self, serial: Serial) {
        if let Some(prev_id) = self.core.windows.focus_prev() {
            self.apply_focus_to_window(prev_id, serial);
        }
    }

    /// Synchronizes a window's Smithay [`Space`] position and `xdg_toplevel` configure state
    /// to match `rect` and `mode`.
    pub(crate) fn apply_window_rect(
        &mut self,
        window_id: WindowId,
        rect: LogicalRect,
        mode: WindowMode,
    ) {
        let Some(window) = self.desktop.windows.get(window_id).cloned() else {
            return;
        };

        self.mark_window_outputs_dirty(window_id);
        self.desktop
            .space
            .map_element(window.clone(), (rect.x, rect.y), false);
        self.mark_rect_outputs_dirty(smithay::utils::Rectangle::new(
            (rect.x, rect.y).into(),
            (rect.w.max(1), rect.h.max(1)).into(),
        ));
        self.mark_window_outputs_dirty(window_id);

        let configure_bounds = self
            .core
            .windows
            .get(window_id)
            .and_then(|record| self.core.topology.get(record.output))
            .map(|out| {
                if matches!(mode, WindowMode::Fullscreen { .. }) {
                    out.spec.logical_bounds
                } else {
                    out.usable_bounds
                }
            });

        let is_focused = self.core.windows.focused() == Some(window_id);
        if let Some(toplevel) = window.toplevel() {
            toplevel.with_pending_state(|state| {
                state.size = Some((rect.w.max(1), rect.h.max(1)).into());
                if let Some(bounds) = configure_bounds {
                    state.bounds = Some((bounds.w.max(1), bounds.h.max(1)).into());
                }

                set_xdg_state(
                    &mut state.states,
                    xdg_toplevel::State::Activated,
                    is_focused,
                );
                set_xdg_state(
                    &mut state.states,
                    xdg_toplevel::State::Maximized,
                    matches!(mode, WindowMode::Maximized),
                );
                set_xdg_state(
                    &mut state.states,
                    xdg_toplevel::State::Fullscreen,
                    matches!(mode, WindowMode::Fullscreen { .. }),
                );
            });
            if toplevel.is_initial_configure_sent() {
                toplevel.send_configure();
            }
        } else if let Some(x11) = window.x11_surface() {
            xwayland::configure_x11_window(x11, rect, mode, is_focused);
        }
    }

    /// Recomputes a window's effective geometry from [`CoreState`] (`usable_bounds` / `full_bounds`)
    /// and pushes it to Smithay.
    pub(crate) fn sync_window_to_space(&mut self, window_id: WindowId) {
        let Some(record) = self.core.windows.get(window_id) else {
            return;
        };
        let Some(output_record) = self.core.topology.get(record.output) else {
            return;
        };
        let rect = record.effective_rect_on(output_record, SPLIT_GAP_PX);
        let mode = record.mode;
        self.apply_window_rect(window_id, rect, mode);
    }

    /// Toggles `window_id` between [`WindowMode::Maximized`] and its saved floating rectangle.
    pub(crate) fn toggle_maximize(&mut self, window_id: WindowId) {
        let Some((output_id, current_mode)) =
            self.core.windows.get(window_id).map(|r| (r.output, r.mode))
        else {
            return;
        };
        let usable = self
            .core
            .topology
            .get(output_id)
            .map(|out| out.usable_bounds);

        if let Some(record) = self.core.windows.get_mut(window_id) {
            record.mode = match current_mode {
                WindowMode::Maximized => {
                    let restored = usable.map_or(record.floating_rect, |b| {
                        record.floating_rect.clamp_position_within(b)
                    });
                    record.floating_rect = restored;
                    WindowMode::Floating(restored)
                }
                WindowMode::Floating(_)
                | WindowMode::Snapped(_)
                | WindowMode::Fullscreen { .. } => WindowMode::Maximized,
            };
        }
        self.sync_window_to_space(window_id);
        self.record_window_memory(window_id);
        if let Some(snap) = self.window_snapshot(window_id) {
            self.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
        }
    }

    /// Explicitly sets maximized state in response to `xdg_toplevel` requests.
    pub(crate) fn set_maximized(&mut self, window_id: WindowId, maximized: bool) {
        let Some(output_id) = self.core.windows.get(window_id).map(|r| r.output) else {
            return;
        };
        let usable = self
            .core
            .topology
            .get(output_id)
            .map(|out| out.usable_bounds);

        if let Some(record) = self.core.windows.get_mut(window_id) {
            record.mode = if maximized {
                WindowMode::Maximized
            } else {
                let restored = usable.map_or(record.floating_rect, |b| {
                    record.floating_rect.clamp_position_within(b)
                });
                record.floating_rect = restored;
                WindowMode::Floating(restored)
            };
        }
        self.sync_window_to_space(window_id);
        self.record_window_memory(window_id);
        if let Some(snap) = self.window_snapshot(window_id) {
            self.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
        }
    }

    /// Explicitly sets fullscreen state (distinct from maximized to preserve OLED VRR semantics).
    pub(crate) fn set_fullscreen(
        &mut self,
        window_id: WindowId,
        fullscreen: bool,
        requested_output: Option<OutputId>,
    ) {
        if let Some(target_output) = requested_output
            && self.core.topology.get(target_output).is_some()
            && let Err(err) =
                self.core
                    .windows
                    .move_to_output(window_id, target_output, &self.core.topology)
        {
            warn!(
                ?err,
                ?window_id,
                "failed moving window to requested fullscreen output"
            );
        }

        let Some(output_id) = self.core.windows.get(window_id).map(|r| r.output) else {
            return;
        };
        let output_info = self
            .core
            .topology
            .get(output_id)
            .map(|out| (out.spec.role == MonitorRole::Primary, out.usable_bounds));
        let vrr_eligible = output_info.is_some_and(|(is_primary, _)| is_primary);
        let usable = output_info.map(|(_, bounds)| bounds);

        if let Some(record) = self.core.windows.get_mut(window_id) {
            record.mode = if fullscreen {
                WindowMode::Fullscreen { vrr_eligible }
            } else {
                let restored = usable.map_or(record.floating_rect, |b| {
                    record.floating_rect.clamp_position_within(b)
                });
                record.floating_rect = restored;
                WindowMode::Floating(restored)
            };
        }
        self.sync_window_to_space(window_id);
        if !fullscreen {
            self.record_window_memory(window_id);
        }
        if let Some(snap) = self.window_snapshot(window_id) {
            self.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
        }
    }

    /// Toggles fullscreen mode on the currently focused window.
    pub(crate) fn toggle_fullscreen_focused(&mut self) {
        pointer_constraints::deactivate_active_constraint(self);
        let Some(window_id) = self.core.windows.focused() else {
            return;
        };
        let is_fullscreen = self
            .core
            .windows
            .get(window_id)
            .is_some_and(|r| matches!(r.mode, WindowMode::Fullscreen { .. }));
        self.set_fullscreen(window_id, !is_fullscreen, None);
    }

    /// Applies a [`SnapPreset`] to the currently focused window.
    pub(crate) fn snap_focused_window(&mut self, preset: SnapPreset) {
        let Some(window_id) = self.core.windows.focused() else {
            return;
        };
        if let Some(record) = self.core.windows.get_mut(window_id) {
            record.mode = match preset {
                SnapPreset::Maximize => WindowMode::Maximized,
                other => WindowMode::Snapped(other),
            };
        }
        self.sync_window_to_space(window_id);
        self.record_window_memory(window_id);
        if let Some(snap) = self.window_snapshot(window_id) {
            self.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
        }
    }

    /// Moves the focused window to the specified [`MonitorTarget`] with proportional rescaling.
    pub(crate) fn move_focused_to_output(
        &mut self,
        target: MonitorTarget,
    ) -> Result<(), CompositorError> {
        let Some(window_id) = self.core.windows.focused() else {
            return Err(CompositorError::Ipc(String::from("no focused window")));
        };
        let Some(current_output) = self.core.windows.get(window_id).map(|r| r.output) else {
            return Err(CompositorError::Ipc(String::from("unknown focused window")));
        };

        let target_output = match target {
            MonitorTarget::Primary => self
                .core
                .topology
                .output_by_role(MonitorRole::Primary)
                .map(|(id, _)| id),
            MonitorTarget::Secondary => self
                .core
                .topology
                .output_by_role(MonitorRole::Secondary)
                .map(|(id, _)| id),
            MonitorTarget::Other => self
                .core
                .topology
                .other_output(current_output)
                .map(|(id, _)| id),
        }
        .ok_or_else(|| CompositorError::Ipc(String::from("target output not found")))?;

        self.core
            .windows
            .move_to_output(window_id, target_output, &self.core.topology)?;
        pointer_constraints::deactivate_active_constraint(self);
        self.mark_output_dirty(current_output);
        self.mark_output_dirty(target_output);
        self.sync_window_to_space(window_id);
        self.record_window_memory(window_id);
        if let Some(snap) = self.window_snapshot(window_id) {
            self.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
        }
        Ok(())
    }

    /// Moves the focused window to the other monitor (`Super+O`).
    pub(crate) fn move_focused_to_other_output(&mut self) {
        if let Err(err) = self.move_focused_to_output(MonitorTarget::Other) {
            debug!(%err, "move_focused_to_other_output skipped");
        }
    }

    /// Swaps all windows between the primary and secondary outputs with proportional rescaling.
    pub(crate) fn swap_primary_secondary_outputs(&mut self) {
        let Some((primary_id, _)) = self.core.topology.output_by_role(MonitorRole::Primary) else {
            return;
        };
        let Some((secondary_id, _)) = self.core.topology.output_by_role(MonitorRole::Secondary)
        else {
            return;
        };

        if let Err(err) =
            self.core
                .windows
                .swap_outputs(primary_id, secondary_id, &self.core.topology)
        {
            warn!(?err, "failed to swap primary and secondary outputs");
            return;
        }
        pointer_constraints::deactivate_active_constraint(self);

        let window_ids: Vec<WindowId> = self.core.windows.iter().map(|(id, _)| id).collect();
        for &window_id in &window_ids {
            self.sync_window_to_space(window_id);
            self.record_window_memory(window_id);
        }
        self.mark_all_outputs_dirty();
        self.emit_ipc_event(&IpcEvent::OutputsSwapped);
        for window_id in window_ids {
            if let Some(snap) = self.window_snapshot(window_id) {
                self.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
            }
        }
        info!("swapped windows between primary and secondary outputs");
    }

    /// Requests a specific window (or the focused window) to close via `xdg_toplevel::close`
    /// or X11 `WM_DELETE_WINDOW`.
    pub(crate) fn close_window(&self, window_id: WindowId) -> bool {
        if let Some(window) = self.desktop.windows.get(window_id) {
            if let Some(toplevel) = window.toplevel() {
                toplevel.send_close();
                return true;
            }
            if let Some(x11) = window.x11_surface() {
                xwayland::close_x11_window(x11);
                return true;
            }
        }
        false
    }

    /// Requests the currently focused window to close via `xdg_toplevel::close`.
    pub(crate) fn close_focused_window(&self) {
        if let Some(window_id) = self.core.windows.focused() {
            let _ = self.close_window(window_id);
        }
    }

    /// Applies `[input]` XKB keymap (`xkb_layout`, `xkb_variant`, `xkb_options`) and key repeat
    /// timing (`repeat_delay`, `repeat_rate`) onto the seat's keyboard handle.
    pub(crate) fn apply_keyboard_config(&mut self) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let input_cfg = self.config.input.clone();
        let xkb = XkbConfig {
            rules: "",
            model: "",
            layout: &input_cfg.xkb_layout,
            variant: &input_cfg.xkb_variant,
            options: input_cfg.xkb_options.clone(),
        };
        if let Err(err) = keyboard.set_xkb_config(self, xkb) {
            warn!(%err, "failed to apply XKB keyboard configuration");
        }
        keyboard.change_repeat_info(input_cfg.repeat_rate.max(1), input_cfg.repeat_delay.max(0));
    }

    /// Queues a DPMS action for the native `udev` backend (clean no-op in nested `--winit`).
    pub(crate) fn request_dpms(&mut self, action: DpmsAction, target: Option<MonitorTarget>) {
        if self.backend_kind == BackendKind::Udev {
            self.pending_dpms
                .push(PendingDpmsRequest { action, target });
        } else {
            debug!(
                ?action,
                ?target,
                "ignoring DPMS request in nested winit backend"
            );
        }
    }

    /// Drains any queued DPMS requests for execution by `backend/udev.rs`.
    pub(crate) fn drain_pending_dpms(&mut self) -> Vec<PendingDpmsRequest> {
        std::mem::take(&mut self.pending_dpms)
    }

    /// Takes any pending VT switch number intercepted by `input.rs`.
    pub(crate) fn take_pending_vt_switch(&mut self) -> Option<i32> {
        self.pending_vt_switch.take()
    }

    /// Reloads `config.toml` live; leaves existing configuration untouched on parse/IO error.
    pub(crate) fn reload_config(&mut self) -> Result<(), CompositorError> {
        let reloaded = config::reload_config(&self.config_path)?;
        self.config = reloaded;
        self.config_generation = self.config_generation.wrapping_add(1);
        self.apply_keyboard_config();
        self.mark_all_outputs_dirty();
        self.emit_ipc_event(&IpcEvent::ConfigReloaded);
        info!(path = %self.config_path.display(), "reloaded gwm configuration live");
        Ok(())
    }

    /// Executes any configured [`KeyAction`] from `input.rs` using the exact same code paths as IPC.
    pub(crate) fn execute_key_action(&mut self, action: &KeyAction, serial: Serial) {
        if let Some(cmd) = self.config.resolve_spawn_command(action).map(str::to_owned) {
            self.spawn_shell_command(&cmd);
            return;
        }

        match action {
            KeyAction::SpawnLauncher
            | KeyAction::SpawnPalette
            | KeyAction::SpawnTerminal
            | KeyAction::Spawn(_) => {}
            KeyAction::FocusNext => self.focus_next(serial),
            KeyAction::FocusPrev => self.focus_prev(serial),
            KeyAction::SwapOutputs => self.swap_primary_secondary_outputs(),
            KeyAction::MoveToOtherOutput => self.move_focused_to_other_output(),
            KeyAction::ToggleMaximize => {
                if let Some(window_id) = self.core.windows.focused() {
                    self.toggle_maximize(window_id);
                }
            }
            KeyAction::ToggleFullscreen => self.toggle_fullscreen_focused(),
            KeyAction::Snap(preset) => self.snap_focused_window(*preset),
            KeyAction::CloseFocused => self.close_focused_window(),
            KeyAction::Quit => {
                info!("quit keybinding triggered");
                self.running = false;
            }
            KeyAction::ReloadConfig => {
                if let Err(err) = self.reload_config() {
                    warn!(%err, "live config reload failed; keeping previous configuration");
                }
            }
            KeyAction::DpmsToggle => {
                self.request_dpms(DpmsAction::Toggle, None);
            }
        }
    }

    /// Returns `true` when `window_id` is a solo 100%-maximized or fullscreen window on `DP-1`.
    pub(crate) fn is_solo_maximized_or_fullscreen_on_primary(&self, window_id: WindowId) -> bool {
        crate::render::is_solo_maximized_or_fullscreen_on_primary(
            &self.core.topology,
            &self.core.windows,
            window_id,
        )
    }

    /// Returns `true` when `window_id` should render the `1px #1E1E2E` border frame
    /// (floating and snapped windows only; strictly omitted for maximized/fullscreen windows).
    pub(crate) fn should_draw_window_border(&self, window_id: WindowId) -> bool {
        if self.is_solo_maximized_or_fullscreen_on_primary(window_id) {
            return false;
        }
        crate::render::should_draw_border(&self.core.topology, &self.core.windows, window_id)
    }

    /// Builds a serializable snapshot of `window_id`, if present.
    pub(crate) fn window_snapshot(&self, window_id: WindowId) -> Option<WindowSnapshot> {
        let record = self.core.windows.get(window_id)?;
        let focused = self.core.windows.focused() == Some(window_id);
        Some(WindowSnapshot::from_record(
            window_id,
            record,
            &self.core.topology,
            focused,
            SPLIT_GAP_PX,
        ))
    }

    /// Builds snapshots of all configured outputs.
    pub(crate) fn output_snapshots(&self) -> Vec<OutputSnapshot> {
        self.core
            .topology
            .iter()
            .map(|(id, record)| OutputSnapshot::from_record(id, record))
            .collect()
    }

    /// Builds snapshots of all managed windows.
    pub(crate) fn window_snapshots(&self) -> Vec<WindowSnapshot> {
        let focused_id = self.core.windows.focused();
        self.core
            .windows
            .iter()
            .map(|(id, record)| {
                WindowSnapshot::from_record(
                    id,
                    record,
                    &self.core.topology,
                    focused_id == Some(id),
                    SPLIT_GAP_PX,
                )
            })
            .collect()
    }

    /// Builds snapshots of all remembered window memory entries.
    pub(crate) fn memory_snapshots(&self) -> Vec<MemorySnapshot> {
        self.core
            .memory
            .iter()
            .map(|(app_id, entry)| MemorySnapshot::from_entry(app_id.clone(), entry))
            .collect()
    }

    /// Builds a point-in-time [`StateSnapshot`] for newly subscribed IPC clients.
    pub(crate) fn state_snapshot(&self) -> StateSnapshot {
        StateSnapshot {
            outputs: self.output_snapshots(),
            windows: self.window_snapshots(),
            focused_window: self.core.windows.focused().map(WindowId::to_raw),
        }
    }

    /// Broadcasts an [`IpcEvent`] to all subscribed IPC clients without blocking.
    pub(crate) fn emit_ipc_event(&mut self, event: &IpcEvent) {
        self.ipc.broadcast(event);
    }

    /// Executes a typed [`IpcRequest`] against live compositor state.
    ///
    /// Returns `(response, mutated)` where `mutated == true` hints the backend to schedule a redraw.
    pub(crate) fn handle_ipc_request(&mut self, request: IpcRequest) -> (IpcResponse, bool) {
        match request {
            IpcRequest::GetOutputs => (
                IpcResponse::Outputs {
                    outputs: self.output_snapshots(),
                },
                false,
            ),
            IpcRequest::GetWindows => (
                IpcResponse::Windows {
                    windows: self.window_snapshots(),
                },
                false,
            ),
            IpcRequest::GetMemory => (
                IpcResponse::Memory {
                    entries: self.memory_snapshots(),
                },
                false,
            ),
            IpcRequest::ForgetMemory { app_id } => self.handle_ipc_forget_memory(&app_id),
            IpcRequest::SetDpms { action, target } => {
                self.request_dpms(action, target);
                (IpcResponse::Ok, self.backend_kind == BackendKind::Udev)
            }
            IpcRequest::ReloadConfig => match self.reload_config() {
                Ok(()) => (IpcResponse::Ok, true),
                Err(err) => (ipc_error(err.to_string()), false),
            },
            IpcRequest::Quit => {
                info!("quit requested via IPC");
                self.running = false;
                (IpcResponse::Ok, true)
            }
            IpcRequest::Subscribe => (
                IpcResponse::Subscribed {
                    snapshot: self.state_snapshot(),
                },
                false,
            ),
            window_req => self.handle_ipc_window_request(&window_req),
        }
    }

    fn handle_ipc_forget_memory(&mut self, app_id: &str) -> (IpcResponse, bool) {
        if self.core.memory.forget(app_id).is_some() {
            self.memory_writer.schedule_save(&self.core.memory);
            (IpcResponse::Ok, false)
        } else {
            (
                ipc_error(format!("no memory entry for app_id '{app_id}'")),
                false,
            )
        }
    }

    fn handle_ipc_window_request(&mut self, request: &IpcRequest) -> (IpcResponse, bool) {
        match *request {
            IpcRequest::FocusWindow { window_id } => {
                let id = WindowId::from_raw(window_id);
                if self.core.windows.get(id).is_some() {
                    let serial = SERIAL_COUNTER.next_serial();
                    self.raise_and_focus_window(id, serial);
                    (IpcResponse::Ok, true)
                } else {
                    (ipc_error(format!("unknown window id {window_id}")), false)
                }
            }
            IpcRequest::CloseWindow { window_id } => {
                if let Some(raw) = window_id {
                    let id = WindowId::from_raw(raw);
                    if self.close_window(id) {
                        (IpcResponse::Ok, true)
                    } else {
                        (ipc_error(format!("unknown window id {raw}")), false)
                    }
                } else {
                    self.close_focused_window();
                    (IpcResponse::Ok, true)
                }
            }
            IpcRequest::SwapOutputs => {
                self.swap_primary_secondary_outputs();
                (IpcResponse::Ok, true)
            }
            IpcRequest::MoveFocusedToOutput { target } => match self.move_focused_to_output(target)
            {
                Ok(()) => (IpcResponse::Ok, true),
                Err(err) => (ipc_error(err.to_string()), false),
            },
            IpcRequest::SnapFocused { preset } => {
                if self.core.windows.focused().is_some() {
                    self.snap_focused_window(preset);
                    (IpcResponse::Ok, true)
                } else {
                    (ipc_error("no focused window"), false)
                }
            }
            IpcRequest::ToggleMaximize => {
                if let Some(id) = self.core.windows.focused() {
                    self.toggle_maximize(id);
                    (IpcResponse::Ok, true)
                } else {
                    (ipc_error("no focused window"), false)
                }
            }
            IpcRequest::ToggleFullscreen => {
                if self.core.windows.focused().is_some() {
                    self.toggle_fullscreen_focused();
                    (IpcResponse::Ok, true)
                } else {
                    (ipc_error("no focused window"), false)
                }
            }
            _ => (ipc_error("unsupported IPC window request"), false),
        }
    }

    /// Refreshes [`Space`], cleans up dead windows, flushes IPC subscribers, and reaps exited children.
    pub(crate) fn cleanup_dead_windows(&mut self) {
        self.desktop.space.refresh();
        self.protocols.popups.cleanup();
        companion::cleanup_dead_idle_inhibitors(self);
        xwayland::cleanup_dead_override_redirect(self);
        let had_cursor_surface = self.cursor.active_surface().is_some();
        self.cursor.refresh();
        if had_cursor_surface && self.cursor.active_surface().is_none() {
            self.mark_pointer_outputs_dirty(self.pointer_location);
        }
        self.ipc.flush_subscribers();

        self.desktop
            .pending_toplevels
            .retain(|pending| pending.surface.alive());

        let dead_ids: Vec<WindowId> = self
            .desktop
            .windows
            .iter()
            .filter_map(|(id, window)| (!window.alive()).then_some(id))
            .collect();

        for id in dead_ids {
            self.unregister_window(id);
        }

        // Reap any exited detached child processes without blocking.
        self.spawned_children
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    }

    /// Inserts a newly accepted Wayland client stream into the display.
    pub(crate) fn accept_client(&mut self, stream: std::os::unix::net::UnixStream) {
        if let Err(err) = self
            .display_handle
            .insert_client(stream, Arc::new(ClientState::default()))
        {
            warn!(?err, "failed to insert wayland client");
        }
    }
}

fn init_seat_keyboard(
    seat: &mut Seat<CompositorState>,
    input_cfg: &gwm_core::InputConfig,
) -> Result<(), CompositorError> {
    let repeat_delay = input_cfg.repeat_delay.max(0);
    let repeat_rate = input_cfg.repeat_rate.max(1);
    let initial_xkb = XkbConfig {
        rules: "",
        model: "",
        layout: &input_cfg.xkb_layout,
        variant: &input_cfg.xkb_variant,
        options: input_cfg.xkb_options.clone(),
    };
    if let Err(err) = seat.add_keyboard(initial_xkb, repeat_delay, repeat_rate) {
        warn!(
            %err,
            layout = %input_cfg.xkb_layout,
            variant = %input_cfg.xkb_variant,
            "configured XKB keymap failed to load; falling back to system default"
        );
        seat.add_keyboard(XkbConfig::default(), repeat_delay, repeat_rate)
            .map_err(|fallback_err| {
                CompositorError::Input(format!("failed to add keyboard: {fallback_err}"))
            })?;
    }
    Ok(())
}

struct ToplevelAttrs {
    app_id: Option<String>,
    title: Option<String>,
    parent: Option<WlSurface>,
    min_size: Size<i32, Logical>,
    max_size: Size<i32, Logical>,
}

fn read_toplevel_attrs(surface: &WlSurface) -> ToplevelAttrs {
    with_states(surface, |states| {
        let (app_id, title, parent) = states
            .data_map
            .get::<XdgToplevelSurfaceData>()
            .and_then(|data| {
                let guard = data.lock().ok()?;
                Some((
                    guard.app_id.clone(),
                    guard.title.clone(),
                    guard.parent.clone(),
                ))
            })
            .unwrap_or((None, None, None));

        let cached = *states.cached_state.get::<SurfaceCachedState>().current();
        ToplevelAttrs {
            app_id,
            title,
            parent,
            min_size: cached.min_size,
            max_size: cached.max_size,
        }
    })
}

fn send_initial_toplevel_configure(
    window: &Window,
    initial_rect: LogicalRect,
    configure_bounds: LogicalRect,
    mode: WindowMode,
    activated: bool,
) {
    if let Some(toplevel) = window.toplevel() {
        toplevel.with_pending_state(|state| {
            state.size = Some((initial_rect.w.max(1), initial_rect.h.max(1)).into());
            state.bounds = Some((configure_bounds.w.max(1), configure_bounds.h.max(1)).into());
            set_xdg_state(&mut state.states, xdg_toplevel::State::Activated, activated);
            set_xdg_state(
                &mut state.states,
                xdg_toplevel::State::Maximized,
                matches!(mode, WindowMode::Maximized),
            );
            set_xdg_state(
                &mut state.states,
                xdg_toplevel::State::Fullscreen,
                matches!(mode, WindowMode::Fullscreen { .. }),
            );
        });
        // Single initial configure at the resolved target geometry (zero resize flash).
        toplevel.send_configure();
    }
}

fn ipc_error(message: impl Into<String>) -> IpcResponse {
    IpcResponse::Error {
        message: message.into(),
    }
}

fn set_xdg_state(states: &mut ToplevelStateSet, flag: xdg_toplevel::State, enabled: bool) {
    if enabled {
        states.set(flag);
    } else {
        states.unset(flag);
    }
}

/// Converts a `gwm_core::LogicalPoint` into a Smithay `Point<f64, Logical>`.
pub(crate) const fn to_smithay_point(point: LogicalPoint) -> Point<f64, Logical> {
    Point::new(point.x, point.y)
}

/// Converts a Smithay `Point<f64, Logical>` into a `gwm_core::LogicalPoint`.
pub(crate) const fn from_smithay_point(point: Point<f64, Logical>) -> LogicalPoint {
    LogicalPoint::new(point.x, point.y)
}

/// Converts a `gwm_core::LogicalSize` into a Smithay `Size<i32, Logical>`.
pub(crate) fn to_smithay_size(size: LogicalSize) -> Size<i32, Logical> {
    Size::new(size.w, size.h)
}

/// Rounds a finite `f64` to the nearest `i32` without panicking.
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn round_to_i32(value: f64) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    value
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}
