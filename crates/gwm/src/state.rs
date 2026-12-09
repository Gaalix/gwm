//! Split-borrow-friendly compositor state bridging `gwm-core` to Smithay `0.7`.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::process::Child;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gwm_core::{
    DpmsAction, GwmConfig, HdrPatch, HdrState, IpcEvent, IpcRequest, IpcResponse, KeyAction,
    LogicalPoint, LogicalRect, LogicalSize, MemorySnapshot, MonitorRole, MonitorSpec,
    MonitorTarget, OsdKind, OutputId, OutputPhysicalInfo, OutputPresence, OutputSnapshot,
    OverlayKind, PlacementRequest, PlacementSource, SSD_TITLEBAR_HEIGHT, ShaderState, SnapDropZone,
    SnapPreset, SsdButton, SsdHit, SsdLayout, StartupAppConfig, StartupAppMode, StateSnapshot,
    Topology, VrrState, WindowArena, WindowId, WindowMemoryStore, WindowMode, WindowRecord,
    WindowSnapshot, WindowSwitcherState, evaluate_drag_snap_on_output,
    resolve_initial_placement_with_tag,
};
use slotmap::SecondaryMap;
use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
use smithay::desktop::{LayerSurface, PopupGrab, PopupManager, Space, Window};
use smithay::input::keyboard::{ModifiersState, XkbConfig};
use smithay::input::pointer::CursorImageStatus;
use smithay::input::{Seat, SeatState};
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{EventLoop, LoopHandle};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::wayland_server::backend::{
    ClientData, ClientId, DisconnectReason, GlobalId,
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Clock, IsAlive, Logical, Monotonic, Point, SERIAL_COUNTER, Serial, Size};
use smithay::wayland::compositor::{
    CompositorClientState, CompositorState as WlCompositorState, with_states,
};
use smithay::wayland::cursor_shape::CursorShapeManagerState;
use smithay::wayland::dmabuf::DmabufState;
use smithay::wayland::drm_syncobj::DrmSyncobjState;
use smithay::wayland::idle_inhibit::IdleInhibitManagerState;
use smithay::wayland::idle_notify::IdleNotifierState;
use smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState;
use smithay::wayland::output::OutputManagerState;
use smithay::wayland::pointer_constraints::PointerConstraintsState;
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::wayland::security_context::{SecurityContext, SecurityContextState};
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::selection::ext_data_control::DataControlState as ExtDataControlState;
use smithay::wayland::selection::primary_selection::PrimarySelectionState;
use smithay::wayland::selection::wlr_data_control::DataControlState;
use smithay::wayland::session_lock::SessionLockManagerState;
use smithay::wayland::shell::wlr_layer::WlrLayerShellState;
use smithay::wayland::shell::xdg::decoration::XdgDecorationState;
use smithay::wayland::shell::xdg::dialog::XdgDialogState;
use smithay::wayland::shell::xdg::{
    SurfaceCachedState, ToplevelStateSet, ToplevelSurface, WmCapabilitySet, XdgShellState,
    XdgToplevelSurfaceData,
};
use smithay::wayland::shm::ShmState;
use smithay::wayland::single_pixel_buffer::SinglePixelBufferState;
use smithay::wayland::viewporter::ViewporterState;
use smithay::wayland::xdg_activation::XdgActivationState;
use smithay::wayland::xdg_foreign::XdgForeignState;
use smithay::wayland::xwayland_keyboard_grab::XWaylandKeyboardGrabState;
use smithay::wayland::xwayland_shell::XWaylandShellState;
use tracing::{debug, info, warn};

use crate::animations::WindowAnimationManager;
use crate::backend::BackendKind;
use crate::config::{self, RuntimeOptions};
use crate::cursor::CursorState;
use crate::error::CompositorError;
use crate::ipc::{self, IpcBroadcaster};
use crate::memory::{self, MemoryWriter};
use crate::protocols::KeyboardFocusTarget;
use crate::protocols::color_management::ColorManagementState;
use crate::protocols::companion::{self, IdleInhibitTracker};
use crate::protocols::data_control;
use crate::protocols::dialog::{self, DialogTracker};
use crate::protocols::dmabuf::{DmabufFeedbackRegistration, DmabufImportQueue};
use crate::protocols::drm_syncobj::PendingSyncBlockerQueue;
use crate::protocols::frame_pacing::{self, FramePacingState};
use crate::protocols::image_copy_capture::ImageCopyCaptureState;
use crate::protocols::ime::ImeState;
use crate::protocols::input_ext::{self, InputExtState};
use crate::protocols::pointer_constraints;
use crate::protocols::screencopy::ScreencopyState;
use crate::protocols::security;
use crate::protocols::session_lock::{self, SessionLockRuntimeState};
use crate::protocols::shell_polish::{self, ShellPolishState};
use crate::protocols::tearing_control::{self, TearingControlState};
use crate::protocols::xwayland::{self, XWaylandState};
use crate::protocols::xwayland_grab::{self, XWaylandKeyboardGrabTracker};
use crate::render::{
    CURSOR_SEAM_MARGIN_PX, WINDOW_BORDER_PX, pointer_near_output, rect_intersects_output,
};

/// Canonical 1px split boundary between adjacent snapped windows (0px when maximized).
pub(crate) const SPLIT_GAP_PX: i32 = 1;
/// Smooth fade duration (seconds) when OLED idle dimming engages after inactivity.
const OLED_DIM_RAMP_SECS: f32 = 2.0;
/// Maximum number of outputs tracked inline in [`OutputSet`] without heap allocation.
const MAX_TRACKED_OUTPUTS: usize = 8;

/// Live per-output presentation telemetry reported by `backend/udev.rs` (`Milestone 4B.1`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct OutputTelemetry {
    pub(crate) direct_scanout_active: bool,
    pub(crate) vrr_active: bool,
    pub(crate) hdr_active: bool,
}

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

/// Maximum number of recent user-input serials retained for `xdg_activation_v1` validation.
const RECENT_INPUT_SERIALS_CAPACITY: usize = 16;

/// Pre-map activation state queued via `xdg_activation_v1` before an `xdg_toplevel` commits.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum PendingActivation {
    /// No `xdg_activation_v1` request targeted this pending toplevel.
    #[default]
    None,
    /// Focus-steal-authorized activation: focus on initial map (or mark urgent if blocked).
    Focus,
    /// Unauthorized or HUD-deferred activation: map marked urgent without stealing focus.
    Urgent,
}

/// Newly created `xdg_toplevel` deferred until its first `wl_surface::commit` so `app_id`,
/// `title`, `parent`, and dialog size hints are known before sending the initial configure.
pub(crate) struct PendingToplevel {
    pub(crate) surface: ToplevelSurface,
    pub(crate) requested_maximized: bool,
    pub(crate) requested_fullscreen: PendingFullscreenRequest,
    pub(crate) has_ssd: bool,
    pub(crate) pending_activation: PendingActivation,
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
    pub(crate) switcher: WindowSwitcherState,
}

/// Smithay desktop projections synchronized from [`CoreState`].
pub(crate) struct DesktopState {
    pub(crate) space: Space<Window>,
    pub(crate) windows: SecondaryMap<WindowId, Window>,
    /// Per-window server-side decoration flag (`true` for `zxdg_decoration_manager_v1` clients
    /// and decorated `XWayland` windows; `false` for pure CSD GTK4/libadwaita apps).
    pub(crate) window_ssd: SecondaryMap<WindowId, bool>,
    /// Dialogs that were sent an unconstrained `size = None` initial configure and are awaiting
    /// their first committed surface geometry `(cw, ch)` to adopt `(cw, ch + titlebar_h)` centered
    /// over their optional parent window.
    pub(crate) pending_dialog_sizes: SecondaryMap<WindowId, Option<WindowId>>,
    pub(crate) outputs: SecondaryMap<OutputId, Output>,
    pub(crate) output_globals: SecondaryMap<OutputId, GlobalId>,
    pub(crate) pending_toplevels: Vec<PendingToplevel>,
    pub(crate) pending_layers: Vec<PendingLayerSurface>,
    /// Unmanaged X11 override-redirect windows (menus, tooltips, Steam overlays) kept out of
    /// `WindowArena` and `window_memory.json`.
    pub(crate) override_redirect_windows: Vec<Window>,
    /// Deferred `xdg_popup::grab` requests received before `zwlr_layer_surface_v1::get_popup`
    /// attaches the parent layer surface (Qt6 Wayland sends `grab` before `get_popup`).
    pub(crate) pending_popup_grabs: Vec<(
        smithay::wayland::shell::xdg::PopupSurface,
        smithay::reexports::wayland_server::protocol::wl_seat::WlSeat,
        Serial,
    )>,
}

/// Read-only per-window decoration metadata exposed for `render.rs` and `decorations.rs`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WindowDecorationInfo<'a> {
    pub(crate) has_ssd: bool,
    pub(crate) minimized: bool,
    pub(crate) is_focused: bool,
    pub(crate) mode: WindowMode,
    pub(crate) outer_rect: LogicalRect,
    pub(crate) title: &'a str,
    pub(crate) hovered_button: Option<SsdButton>,
}

/// Wayland protocol global states managed by Smithay delegates.
pub(crate) struct ProtocolState {
    pub(crate) compositor: WlCompositorState,
    pub(crate) xdg_shell: XdgShellState,
    pub(crate) layer_shell: WlrLayerShellState,
    /// Keeps the `zxdg_decoration_manager_v1` Wayland global registered for the compositor lifetime.
    pub(crate) _xdg_decoration: XdgDecorationState,
    /// Keeps the `xdg_wm_dialog_v1` Wayland global registered for the compositor lifetime.
    pub(crate) _xdg_dialog: XdgDialogState,
    /// Out-of-process dialog parenting (`zxdg_exporter_v2` / `zxdg_importer_v2`).
    pub(crate) xdg_foreign: XdgForeignState,
    /// Parent-child and modal dialog relationship tracker for stacking and focus redirection.
    pub(crate) dialogs: DialogTracker,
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
    pub(crate) data_control: DataControlState,
    pub(crate) ext_data_control: ExtDataControlState,
    pub(crate) screencopy: ScreencopyState,
    pub(crate) image_copy_capture: ImageCopyCaptureState,
    /// Keeps the `wp_tearing_control_manager_v1` Wayland global registered for the compositor lifetime.
    pub(crate) _tearing_control: TearingControlState,
    /// `wp_color_manager_v1` (v1) protocol global & output/feedback notifications for Auto-HDR10.
    pub(crate) color_management: ColorManagementState,
    /// `wp-presentation`, `wp-fifo-v1`, `wp-commit-timing-v1`, `wp-content-type-v1`, and
    /// `wp-alpha-modifier-v1` frame pacing & media metadata globals.
    pub(crate) frame_pacing: FramePacingState,
    /// Keeps the `zwp_idle_inhibit_manager_v1` Wayland global registered for the compositor lifetime.
    pub(crate) _idle_inhibit: IdleInhibitManagerState,
    pub(crate) idle_inhibitors: IdleInhibitTracker,
    /// Informational `ext_idle_notifier_v1` global (never triggers any automatic lockscreen).
    pub(crate) idle_notifier: IdleNotifierState<CompositorState>,
    /// Manual-only `ext_session_lock_manager_v1` protocol state.
    pub(crate) session_lock: SessionLockManagerState,
    /// Active lock phase and per-output `ext_session_lock_surface_v1` tracking.
    pub(crate) session_lock_runtime: SessionLockRuntimeState,
    /// `zwp_keyboard_shortcuts_inhibit_manager_v1` global state.
    pub(crate) keyboard_shortcuts_inhibit: KeyboardShortcutsInhibitState,
    /// Keeps the `wp_security_context_manager_v1` global registered for the compositor lifetime.
    pub(crate) _security_context: SecurityContextState,
    pub(crate) xdg_activation: XdgActivationState,
    pub(crate) xwayland_shell: XWaylandShellState,
    /// Keeps the `zwp_xwayland_keyboard_grab_manager_v1` Wayland global registered for `XWayland`.
    pub(crate) _xwayland_keyboard_grab: XWaylandKeyboardGrabState,
    pub(crate) xwayland_keyboard_grab_tracker: XWaylandKeyboardGrabTracker,
    pub(crate) xwayland: XWaylandState,
    /// Keeps the `zxdg_output_manager_v1` Wayland global registered for the compositor lifetime.
    pub(crate) _output_manager: OutputManagerState,
    /// `zwp-text-input-v3` + `zwp-input-method-v2` IME protocol state and active candidate popups.
    pub(crate) ime: ImeState,
    /// Desktop shell polish protocols (`xdg-toplevel-icon-v1`, `xdg-toplevel-tag-v1`,
    /// `xdg-system-bell-v1`, `ext-foreign-toplevel-list-v1`).
    pub(crate) shell_polish: ShellPolishState,
    /// Extended input & scaling protocols (`zwp-virtual-keyboard-v1`, `wp-fractional-scale-v1`,
    /// `zwp-pointer-gestures-v1`, `zwp-tablet-v2`).
    pub(crate) _input_ext: InputExtState,
    pub(crate) popups: PopupManager,
}

impl ProtocolState {
    /// Registers all core, gaming, companion, session, security, and `XWayland` protocol globals.
    fn new(
        display_handle: &DisplayHandle,
        protocol_loop_handle: LoopHandle<'static, CompositorState>,
    ) -> Self {
        let primary_selection = PrimarySelectionState::new::<CompositorState>(display_handle);
        let data_control = data_control::init_data_control(display_handle, &primary_selection);
        let ext_data_control =
            data_control::init_ext_data_control(display_handle, &primary_selection);
        let screencopy = ScreencopyState::new(display_handle);
        let image_copy_capture = ImageCopyCaptureState::new(display_handle);
        let tearing_control = TearingControlState::new(display_handle);
        let color_management = ColorManagementState::new(display_handle);
        let frame_pacing = FramePacingState::new(display_handle);
        let idle_notifier = session_lock::init_idle_notifier(display_handle, protocol_loop_handle);
        let session_lock = session_lock::init_session_lock(display_handle);
        let keyboard_shortcuts_inhibit = security::init_keyboard_shortcuts_inhibit(display_handle);
        let security_context = security::init_security_context(display_handle);
        let ime = ImeState::new(display_handle);
        let shell_polish = ShellPolishState::new(display_handle);
        let input_ext = InputExtState::new(display_handle);
        Self {
            compositor: WlCompositorState::new::<CompositorState>(display_handle),
            xdg_shell: XdgShellState::new_with_capabilities::<CompositorState>(
                display_handle,
                TOPLEVEL_WM_CAPABILITIES,
            ),
            layer_shell: WlrLayerShellState::new::<CompositorState>(display_handle),
            _xdg_decoration: XdgDecorationState::new::<CompositorState>(display_handle),
            _xdg_dialog: XdgDialogState::new::<CompositorState>(display_handle),
            xdg_foreign: XdgForeignState::new::<CompositorState>(display_handle),
            dialogs: DialogTracker::default(),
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
            primary_selection,
            data_control,
            ext_data_control,
            screencopy,
            image_copy_capture,
            _tearing_control: tearing_control,
            color_management,
            frame_pacing,
            _idle_inhibit: IdleInhibitManagerState::new::<CompositorState>(display_handle),
            idle_inhibitors: IdleInhibitTracker::default(),
            idle_notifier,
            session_lock,
            session_lock_runtime: SessionLockRuntimeState::default(),
            keyboard_shortcuts_inhibit,
            _security_context: security_context,
            xdg_activation: XdgActivationState::new::<CompositorState>(display_handle),
            xwayland_shell: XWaylandShellState::new::<CompositorState>(display_handle),
            _xwayland_keyboard_grab: XWaylandKeyboardGrabState::new::<CompositorState>(
                display_handle,
            ),
            xwayland_keyboard_grab_tracker: XWaylandKeyboardGrabTracker::default(),
            xwayland: XWaylandState::default(),
            _output_manager: OutputManagerState::new_with_xdg_output::<CompositorState>(
                display_handle,
            ),
            ime,
            shell_polish,
            _input_ext: input_ext,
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

/// Live edge-snapping and top-center Snap Layouts pill state during an interactive window drag.
///
/// Deduplicates IPC broadcasts so [`IpcEvent::DragSnapChanged`] is emitted only when
/// `(active, target_output, pill_visible, hovered_zone)` actually changes.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct DragSnapState {
    pub(crate) active: bool,
    pub(crate) target_output: Option<OutputId>,
    pub(crate) pill_visible: bool,
    pub(crate) hovered_zone: Option<SnapDropZone>,
    pub(crate) preview_rect: Option<LogicalRect>,
    pub(crate) pill_rect: LogicalRect,
}

impl Default for DragSnapState {
    fn default() -> Self {
        Self {
            active: false,
            target_output: None,
            pill_visible: false,
            hovered_zone: None,
            preview_rect: None,
            pill_rect: LogicalRect::new(0, 0, 0, 0),
        }
    }
}

/// Active client-supplied drag-and-drop preview surface (`wl_data_device::start_drag`).
#[derive(Clone, Debug)]
pub(crate) struct DndIcon {
    pub(crate) surface: WlSurface,
    /// Accumulated logical offset from `wl_surface::attach` / `wl_surface::offset` deltas.
    pub(crate) offset: Point<i32, Logical>,
}

/// Top-level compositor state with disjoint ownership domains for split borrows.
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct CompositorState {
    pub(crate) core: CoreState,
    pub(crate) desktop: DesktopState,
    pub(crate) protocols: ProtocolState,
    pub(crate) cursor: CursorState,
    /// Client-supplied drag-and-drop preview surface rendered beneath the cursor during a drag.
    pub(crate) dnd_icon: Option<DndIcon>,
    /// `true` while a client-initiated `wl_data_device` drag-and-drop grab is active.
    pub(crate) dnd_grab_active: bool,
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
    /// Windows currently 100% covered by opaque higher-Z window(s) on the same output.
    ///
    /// Occluded windows are skipped during rendering, do not receive 240 Hz `wl_surface::frame`
    /// callbacks, and carry `xdg_toplevel::State::Suspended` until uncovered (matching GNOME
    /// Mutter's occlusion tracking so stacked maximized apps don't burn CPU/GPU in the background).
    pub(crate) occluded_windows: SecondaryMap<WindowId, bool>,
    /// Lightweight per-window compositor animations (`Open`, `Minimize`, `Unminimize`, geometry glides).
    pub(crate) animations: WindowAnimationManager,
    pub(crate) display_handle: DisplayHandle,
    pub(crate) seat: Seat<Self>,
    pub(crate) pointer_location: LogicalPoint,
    /// Last raw host pointer location in nested backends for delta-based seam traversal.
    pub(crate) last_raw_pointer: Option<LogicalPoint>,
    /// True while an interactive move grab owns cursor seam mapping directly.
    pub(crate) grab_owns_cursor_mapping: bool,
    /// Window currently being interactively dragged across outputs via `MoveWindowGrab`.
    ///
    /// Non-dragged windows stay strictly scoped to their owning output so transient stale-buffer
    /// frames during maximize/unmaximize on `DP-1` never flash onto `HDMI-A-1`.
    pub(crate) active_drag_window: Option<WindowId>,
    /// Window currently being interactively resized via `ResizeWindowGrab`.
    pub(crate) active_resize_window: Option<WindowId>,
    /// Currently physically pressed pointer button evdev codes (tracked in `input.rs` so
    /// `_NET_WM_MOVERESIZE` can honor `button == 0` and reject late post-release requests).
    pub(crate) pressed_pointer_buttons: Vec<u32>,
    /// Deferred interactive resize geometry waiting for the next output `VBlank` so high-rate
    /// (1000 Hz) pointer motion never floods clients with `xdg_toplevel::configure` spam.
    pub(crate) pending_resize_configure: Option<(WindowId, LogicalRect)>,
    /// Live drag-snap and top-center Snap Layouts pill state during an interactive move grab.
    pub(crate) drag_snap: DragSnapState,
    /// Currently hovered SSD titlebar button `(window_id, button)`, if any.
    pub(crate) hovered_ssd_button: Option<(WindowId, SsdButton)>,
    /// Last left-click timestamp on an SSD titlebar `(window_id, time_msec)` for double-click maximize.
    pub(crate) last_titlebar_click: Option<(WindowId, u32)>,
    /// Live per-output GLES shader toggle/strength state (`Milestone 4B.2`).
    pub(crate) shader_state: ShaderState,
    /// Atomic persistence path for user-toggled shader state (`shader_state[.dev].json`).
    pub(crate) shader_state_path: PathBuf,
    /// Atomic persistence path for user-selected VRR mode (`vrr_state[.dev].json`).
    pub(crate) vrr_state_path: PathBuf,
    /// One-shot `app_id` matchers registered by `[[startup_apps]]` with `mode = "minimized"` so
    /// each launched app's first mapped toplevel starts cleanly minimized.
    pub(crate) pending_auto_minimize: Vec<String>,
    /// Monotonic timestamp of the most recent user keyboard/pointer input (drives OLED idle dim).
    pub(crate) last_input_at: Instant,
    /// Live Direct Scanout, VRR, and HDR10 telemetry per output (`Milestone 4B.1`).
    pub(crate) output_telemetry: SecondaryMap<OutputId, OutputTelemetry>,
    /// `true` once `DP-1`'s DRM connector exposes `Colorspace` (`BT2020_RGB`) + `HDR_OUTPUT_METADATA`.
    pub(crate) dp1_hdr_capable: bool,
    /// `true` while `DP-1` hardware is actively scanning out native HDR10 (`BT2020_RGB` + ST2084 PQ).
    pub(crate) dp1_hdr_active: bool,
    /// Active content `MaxCLL` (cd/m²) programmed in `HDR_OUTPUT_METADATA` while `dp1_hdr_active`.
    pub(crate) dp1_hdr_active_max_cll: Option<u16>,
    /// Active content `MaxFALL` (cd/m²) programmed in `HDR_OUTPUT_METADATA` while `dp1_hdr_active`.
    pub(crate) dp1_hdr_active_max_fall: Option<u16>,
    /// Monotonic counter bumped whenever HDR config (e.g. `sdr_white_nits`) changes live so
    /// `udev.rs` forces a clean full-frame repaint even on a paused fullscreen frame.
    pub(crate) hdr_render_generation: u64,
    /// Nested `calloop` driving `CompositorState`-bound protocol sources (`ext-idle-notify-v1`
    /// timers and `wp-security-context-v1` sandbox listeners), bridged into backend epoll via fd.
    protocol_loop: Option<EventLoop<'static, Self>>,
    /// Handle for inserting `CompositorState`-bound protocol sources (`wp-security-context-v1`).
    pub(crate) protocol_loop_handle: LoopHandle<'static, Self>,
    /// Bounded ring of recent user-input serials used to validate `xdg_activation_v1` tokens.
    recent_input_serials: VecDeque<Serial>,
    pub(crate) modifiers: ModifiersState,
    pub(crate) clock: Clock<Monotonic>,
    pub(crate) running: bool,
    pub(crate) socket_name: OsString,
}

/// Per-client Wayland state attached when accepting connections.
#[derive(Default)]
pub(crate) struct ClientState {
    pub(crate) compositor_state: CompositorClientState,
    /// Set when the client connected via a `wp_security_context_v1` sandbox listener.
    pub(crate) security_context: Option<SecurityContext>,
}

impl ClientState {
    /// Creates a [`ClientState`] tagged with a `wp_security_context_v1` [`SecurityContext`].
    #[must_use]
    pub(crate) fn with_security_context(context: SecurityContext) -> Self {
        Self {
            compositor_state: CompositorClientState::default(),
            security_context: Some(context),
        }
    }

    /// Returns `true` when this client connected through a `wp_security_context_v1` sandbox.
    #[must_use]
    pub(crate) const fn is_sandboxed(&self) -> bool {
        self.security_context.is_some()
    }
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
    #[allow(clippy::too_many_lines)]
    pub(crate) fn new(
        display_handle: DisplayHandle,
        topology: Topology,
        socket_name: OsString,
        options: &RuntimeOptions,
    ) -> Result<Self, CompositorError> {
        let (mut config, config_path) = config::load_config(options.config_path.as_deref())?;
        let state_path =
            memory::resolve_state_path(options.state_file.as_deref(), options.dev_mode);
        let shader_state_path = memory::resolve_shader_state_path(&state_path, options.dev_mode);
        let vrr_state_path = memory::resolve_vrr_state_path(&state_path, options.dev_mode);
        config.vrr.mode = memory::load_vrr_mode(&vrr_state_path, config.vrr.mode);
        let memory_store = memory::load_memory_store(&state_path);
        let memory_writer = MemoryWriter::new(state_path)?;

        let display_name = socket_name.to_string_lossy();
        let ipc_socket_path = ipc::socket_path_for_display(&display_name);

        let protocol_loop = EventLoop::<Self>::try_new()
            .map_err(|err| CompositorError::EventLoop(err.to_string()))?;
        let protocol_loop_handle = protocol_loop.handle();
        let mut protocols = ProtocolState::new(&display_handle, protocol_loop_handle.clone());
        let mut seat = protocols.seat.new_wl_seat(&display_handle, "seat-0");
        init_seat_keyboard(&mut seat, &config.input)?;
        seat.add_pointer();
        seat.add_touch();

        let initial_pointer = topology.output_by_role(MonitorRole::Primary).map_or_else(
            || LogicalPoint::new(0.0, 0.0),
            |(_, record)| record.spec.logical_bounds.center(),
        );

        let shader_state = memory::load_shader_state(
            &shader_state_path,
            ShaderState::from_config(&config.shaders),
        );

        let mut state = Self {
            core: CoreState {
                topology,
                windows: WindowArena::new(),
                memory: memory_store,
                switcher: WindowSwitcherState::new(),
            },
            desktop: DesktopState {
                space: Space::default(),
                windows: SecondaryMap::new(),
                window_ssd: SecondaryMap::new(),
                pending_dialog_sizes: SecondaryMap::new(),
                outputs: SecondaryMap::new(),
                output_globals: SecondaryMap::new(),
                pending_toplevels: Vec::new(),
                pending_layers: Vec::new(),
                override_redirect_windows: Vec::new(),
                pending_popup_grabs: Vec::new(),
            },
            protocols,
            cursor: CursorState::new_from_env(),
            dnd_icon: None,
            dnd_grab_active: false,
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
            occluded_windows: SecondaryMap::new(),
            animations: WindowAnimationManager::new_from_env(),
            display_handle,
            seat,
            pointer_location: initial_pointer,
            last_raw_pointer: None,
            grab_owns_cursor_mapping: false,
            active_drag_window: None,
            active_resize_window: None,
            pressed_pointer_buttons: Vec::new(),
            pending_resize_configure: None,
            drag_snap: DragSnapState::default(),
            hovered_ssd_button: None,
            last_titlebar_click: None,
            shader_state,
            shader_state_path,
            vrr_state_path,
            pending_auto_minimize: Vec::new(),
            last_input_at: Instant::now(),
            output_telemetry: SecondaryMap::new(),
            dp1_hdr_capable: false,
            dp1_hdr_active: false,
            dp1_hdr_active_max_cll: None,
            dp1_hdr_active_max_fall: None,
            hdr_render_generation: 0,
            protocol_loop: Some(protocol_loop),
            protocol_loop_handle,
            recent_input_serials: VecDeque::with_capacity(RECENT_INPUT_SERIALS_CAPACITY),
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

    /// Schedules configured `[[startup_apps]]` via one-shot `calloop::timer::Timer` sources when
    /// `--autostart` is enabled, spawning each entry after `delay_ms` through
    /// [`Self::spawn_shell_command`] (with full-CPU/`SCHED_OTHER` child reset).
    ///
    /// Delaying tray apps (e.g. `1password --silent` by `1200ms`) guarantees `Quickshell` owns
    /// `StatusNotifierWatcher` before the app registers its tray icon.
    pub(crate) fn schedule_startup_apps<D: 'static>(
        &mut self,
        loop_handle: &LoopHandle<'static, D>,
        get_state: impl Fn(&mut D) -> &mut Self + Copy + 'static,
    ) {
        if !self.autostart_enabled {
            return;
        }
        let apps: Vec<StartupAppConfig> = self.config.startup_apps.clone();
        for app in apps {
            if app.command.trim().is_empty() {
                warn!(name = %app.name, "skipping startup_apps entry with empty command");
                continue;
            }
            if app.delay_ms == 0 {
                self.launch_startup_app(&app);
                continue;
            }
            let delay = Duration::from_millis(app.delay_ms);
            let timer = Timer::from_duration(delay);
            let name = app.name.clone();
            let mode = app.mode;
            let delay_ms = app.delay_ms;
            if let Err(err) = loop_handle.insert_source(timer, move |_deadline, (), data| {
                get_state(data).launch_startup_app(&app);
                TimeoutAction::Drop
            }) {
                warn!(
                    name = %name,
                    ?mode,
                    delay_ms,
                    %err,
                    "failed to register startup_apps timer"
                );
            } else {
                info!(
                    name = %name,
                    ?mode,
                    delay_ms,
                    "scheduled startup app"
                );
            }
        }
    }

    /// Spawns a single [`StartupAppConfig`] entry, recording a one-shot auto-minimize matcher
    /// when `app.mode == StartupAppMode::Minimized`.
    pub(crate) fn launch_startup_app(&mut self, app: &StartupAppConfig) {
        if app.mode == StartupAppMode::Minimized {
            let matcher = app
                .app_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    let trimmed = app.name.trim();
                    (!trimmed.is_empty()).then_some(trimmed)
                });
            if let Some(app_id) = matcher {
                self.pending_auto_minimize.push(app_id.to_owned());
                debug!(
                    name = %app.name,
                    app_id,
                    "registered one-shot auto-minimize matcher for startup app"
                );
            }
        }
        info!(
            name = %app.name,
            mode = ?app.mode,
            command = %app.command,
            "launching startup app"
        );
        self.spawn_shell_command(&app.command);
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
        let records: Vec<(OutputId, MonitorSpec, OutputPhysicalInfo)> = self
            .core
            .topology
            .iter()
            .map(|(id, record)| (id, record.spec.clone(), record.physical.clone()))
            .collect();

        for (output_id, spec, physical_info) in records {
            let physical = physical_properties_for_output(&spec, &physical_info);
            let output = Output::new(spec.connector.clone(), physical.clone());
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
            let global = output.create_global::<Self>(&self.display_handle);

            self.desktop
                .space
                .map_output(&output, (spec.logical_bounds.x, spec.logical_bounds.y));
            self.desktop.outputs.insert(output_id, output);
            self.desktop.output_globals.insert(output_id, global);

            info!(
                connector = %spec.connector,
                edid = %spec.edid_id,
                make = %physical.make,
                model = %physical.model,
                width_mm = physical.size.w,
                height_mm = physical.size.h,
                role = ?spec.role,
                bounds = ?spec.logical_bounds,
                refresh_mhz = spec.refresh_mhz,
                "mapped output from topology"
            );
        }
        self.protocols.xwayland.mark_randr_primary_stale();
        xwayland::sync_randr_primary_output(self);
    }

    /// Updates the physical properties (millimeter dimensions, make, model) advertised via
    /// `wl_output` for `output_id` when real DRM/EDID metadata becomes available after initial
    /// topology sync (e.g. a monitor connected via hotplug after startup).
    ///
    /// Returns `true` when the `wl_output` global was replaced with updated physical properties,
    /// or `false` when `physical` was empty or already matched the current topology record.
    pub(crate) fn update_output_physical_info(
        &mut self,
        output_id: OutputId,
        physical_info: OutputPhysicalInfo,
    ) -> bool {
        if physical_info.is_empty() {
            return false;
        }
        let Some(existing) = self.core.topology.get(output_id) else {
            return false;
        };
        if existing.physical == physical_info {
            return false;
        }
        let spec = existing.spec.clone();
        let physical = physical_properties_for_output(&spec, &physical_info);
        if self
            .core
            .topology
            .set_physical_info(output_id, physical_info)
            .is_err()
        {
            return false;
        }

        let new_output = Output::new(spec.connector.clone(), physical.clone());

        let fallback_mode = Mode {
            size: (spec.logical_bounds.w, spec.logical_bounds.h).into(),
            refresh: i32::try_from(spec.refresh_mhz).unwrap_or(i32::MAX),
        };
        let (mode, preferred, transform, scale, location) =
            if let Some(old_output) = self.desktop.outputs.get(output_id) {
                (
                    old_output.current_mode().unwrap_or(fallback_mode),
                    old_output.preferred_mode(),
                    old_output.current_transform(),
                    old_output.current_scale(),
                    old_output.current_location(),
                )
            } else {
                (
                    fallback_mode,
                    None,
                    smithay::utils::Transform::Normal,
                    smithay::output::Scale::Integer(1),
                    (spec.logical_bounds.x, spec.logical_bounds.y).into(),
                )
            };

        new_output.change_current_state(Some(mode), Some(transform), Some(scale), Some(location));
        new_output.set_preferred(preferred.unwrap_or(mode));
        new_output.user_data().insert_if_missing(|| output_id);

        // Migrate any layer surfaces mapped onto the previous Smithay Output before unmapping it.
        let mut migrated_layers = Vec::new();
        if let Some(old_output) = self.desktop.outputs.get(output_id).cloned() {
            {
                let mut old_map = smithay::desktop::layer_map_for_output(&old_output);
                migrated_layers.extend(old_map.layers().cloned());
                for layer in &migrated_layers {
                    old_map.unmap_layer(layer);
                }
            }
            self.desktop.space.unmap_output(&old_output);
        }
        if let Some(old_global) = self.desktop.output_globals.remove(output_id) {
            self.display_handle.remove_global::<Self>(old_global);
        }

        let new_global = new_output.create_global::<Self>(&self.display_handle);
        self.desktop.space.map_output(&new_output, location);
        if !migrated_layers.is_empty() {
            let mut new_map = smithay::desktop::layer_map_for_output(&new_output);
            for layer in &migrated_layers {
                let _ = new_map.map_layer(layer);
            }
            new_map.arrange();
        }
        self.desktop.space.refresh();
        self.desktop.outputs.insert(output_id, new_output);
        self.desktop.output_globals.insert(output_id, new_global);
        self.protocols
            .session_lock_runtime
            .reconfigure_outputs(&self.core.topology);
        self.protocols.xwayland.mark_randr_primary_stale();
        xwayland::sync_randr_primary_output(self);
        xwayland::sync_xsettings(self);
        xwayland::sync_xresources(self);

        info!(
            connector = %spec.connector,
            make = %physical.make,
            model = %physical.model,
            width_mm = physical.size.w,
            height_mm = physical.size.h,
            "updated wl_output physical properties from DRM/EDID"
        );
        true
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

    /// Marks the output currently owning `point` visually dirty (used for cursor shape changes
    /// without waking the adjacent monitor across the seam).
    pub(crate) fn mark_pointer_outputs_dirty(&mut self, point: LogicalPoint) {
        if let Some((output_id, _)) = self.core.topology.output_at(point) {
            self.pending_redraw.dirty.mark(output_id);
        }
    }

    /// Returns the live client drag-and-drop preview icon, if a `DnD` icon surface is active.
    #[must_use]
    pub(crate) fn active_dnd_icon(&self) -> Option<&DndIcon> {
        self.dnd_icon.as_ref().filter(|icon| icon.surface.alive())
    }

    /// Returns the live client drag-and-drop preview [`WlSurface`], if any.
    #[must_use]
    pub(crate) fn active_dnd_icon_surface(&self) -> Option<&WlSurface> {
        self.active_dnd_icon().map(|icon| &icon.surface)
    }

    /// Returns `true` when either the pointer cursor or a `DnD` drag preview icon is visible.
    #[must_use]
    pub(crate) fn has_visible_pointer_overlay(&self) -> bool {
        !matches!(self.cursor.status(), CursorImageStatus::Hidden)
            || self.active_dnd_icon().is_some()
    }

    /// Clears a dead `DnD` icon surface and returns `true` if one was removed.
    pub(crate) fn refresh_dnd_icon(&mut self) -> bool {
        if self
            .dnd_icon
            .as_ref()
            .is_some_and(|icon| !icon.surface.alive())
        {
            debug!("client DnD icon surface died; clearing drag preview");
            self.dnd_icon = None;
            return true;
        }
        false
    }

    /// Sends `wl_surface::enter` and `wp_fractional_scale_v1::preferred_scale` for the active
    /// `DnD` icon surface tree on the output currently owning `self.pointer_location`.
    pub(crate) fn sync_dnd_icon_output_enter(&self) {
        let Some(icon_surface) = self.active_dnd_icon_surface() else {
            return;
        };
        let Some((output_id, _)) = self.core.topology.output_at(self.pointer_location) else {
            return;
        };
        if let Some(output) = self.desktop.outputs.get(output_id) {
            smithay::desktop::utils::with_surfaces_surface_tree(icon_surface, |surf, _| {
                output.enter(surf);
            });
            let scale = input_ext::output_fractional_scale(self, output_id);
            input_ext::set_surface_tree_preferred_scale(icon_surface, scale);
        }
    }

    /// Updates `wl_surface::leave`/`enter` and preferred scale for the active `DnD` icon surface
    /// tree when the pointer crosses from `from_id` to `to_id`.
    pub(crate) fn transition_dnd_icon_output(&self, from_id: OutputId, to_id: OutputId) {
        let Some(icon_surface) = self.active_dnd_icon_surface() else {
            return;
        };
        if let Some(from_output) = self.desktop.outputs.get(from_id) {
            smithay::desktop::utils::with_surfaces_surface_tree(icon_surface, |surf, _| {
                from_output.leave(surf);
            });
        }
        if let Some(to_output) = self.desktop.outputs.get(to_id) {
            smithay::desktop::utils::with_surfaces_surface_tree(icon_surface, |surf, _| {
                to_output.enter(surf);
            });
            let scale = input_ext::output_fractional_scale(self, to_id);
            input_ext::set_surface_tree_preferred_scale(icon_surface, scale);
        }
    }

    /// Sends `wl_surface::leave` across every mapped output for a finished `DnD` icon surface tree.
    pub(crate) fn leave_dnd_icon_outputs(&self, surface: &WlSurface) {
        if !surface.alive() {
            return;
        }
        for output in self.desktop.outputs.values() {
            smithay::desktop::utils::with_surfaces_surface_tree(surface, |surf, _| {
                output.leave(surf);
            });
        }
    }

    /// Accumulates a committed `wl_surface::attach`/`offset` `buffer_delta` onto the active `DnD`
    /// icon if `surface` is its root surface. Returns `true` when `surface` matched.
    pub(crate) fn accumulate_dnd_icon_offset(
        &mut self,
        surface: &WlSurface,
        delta: Point<i32, Logical>,
    ) -> bool {
        if let Some(icon) = self.dnd_icon.as_mut()
            && icon.surface == *surface
        {
            icon.offset.x = icon.offset.x.saturating_add(delta.x);
            icon.offset.y = icon.offset.y.saturating_add(delta.y);
            return true;
        }
        false
    }

    /// Returns the window currently being interactively dragged via `MoveWindowGrab`, if any.
    #[must_use]
    pub(crate) const fn active_drag_window(&self) -> Option<WindowId> {
        self.active_drag_window
    }

    /// Marks every output whose logical bounds intersect `rect` visually dirty (unpadded so
    /// edge-aligned windows/overlays never bleed across the monitor bezel).
    pub(crate) fn mark_rect_outputs_dirty(
        &mut self,
        rect: smithay::utils::Rectangle<i32, Logical>,
    ) {
        let outputs = outputs_intersecting_window_rect(&self.core.topology, None, rect, false);
        self.merge_output_set(outputs, true, false);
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
        let owner_output = self.core.windows.get(window_id).map(|record| record.output);
        let outer = self.window_outer_rect(window_id);
        let has_border = self.should_draw_window_border(window_id);
        dirty_outputs_for_window(
            &self.core.topology,
            owner_output,
            window_id,
            self.active_drag_window,
            outer,
            has_border,
        )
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

        // 0. Active `ext-session-lock-v1` lock surface.
        if let Some(output_id) = self
            .protocols
            .session_lock_runtime
            .output_for_surface(&root)
        {
            let mut set = OutputSet::default();
            set.mark(output_id);
            return set;
        }

        // 0b. Active IME `zwp_input_popup_surface_v2` candidate popup.
        if let Some(outputs) = crate::protocols::ime::outputs_for_ime_popup_surface(self, &root) {
            return outputs;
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

        // 4. Active client cursor surface or DnD drag-preview icon surface.
        if self.cursor.active_surface() == Some(&root)
            || self.active_dnd_icon_surface() == Some(&root)
        {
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

    /// Finds the [`WindowId`] owning `surface`, if it is a managed Wayland or X11 window
    /// (including currently minimized windows that are unmapped from `Space`).
    pub(crate) fn window_id_for_surface(&self, surface: &WlSurface) -> Option<WindowId> {
        self.desktop.windows.iter().find_map(|(id, window)| {
            xwayland::window_matches_wl_surface(window, surface).then_some(id)
        })
    }

    /// Returns `true` when `surface`'s committed `wp-tearing-control-v1` hint requests
    /// asynchronous (tearing) presentation (`Async`).
    #[must_use]
    pub(crate) fn surface_wants_tearing(&self, surface: &WlSurface) -> bool {
        let _ = self;
        tearing_control::surface_wants_tearing(surface)
    }

    /// Borrows the current per-output GLES [`ShaderState`].
    #[must_use]
    pub(crate) const fn shader_state(&self) -> &ShaderState {
        &self.shader_state
    }

    /// Builds a [`ShaderState`] snapshot with live `dp1_dim_current` evaluated at `Instant::now()`.
    #[must_use]
    pub(crate) fn effective_shader_state(&self) -> ShaderState {
        let mut snap = self.shader_state;
        snap.dp1_dim_current = self.oled_dim_multiplier(Instant::now());
        snap
    }

    /// Records fresh user keyboard/pointer activity to keep OLED idle dimming and
    /// `ext-idle-notify-v1` clients awake.
    pub(crate) fn record_user_input(&mut self) {
        let now = Instant::now();
        let was_dimmed = self.shader_state.oled_idle_dim && self.oled_dim_multiplier(now) < 0.999;
        self.last_input_at = now;
        self.protocols.idle_notifier.notify_activity(&self.seat);
        if was_dimmed {
            self.shader_state.dp1_dim_current = 1.0;
            if let Some((primary_id, _)) = self.core.topology.output_by_role(MonitorRole::Primary) {
                self.mark_output_dirty(primary_id);
            }
        }
    }

    /// Returns `true` while an `ext-session-lock-v1` session lock is engaging or active.
    #[must_use]
    pub(crate) const fn is_session_locked(&self) -> bool {
        self.protocols.session_lock_runtime.is_locked()
    }

    /// Clones the nested protocol `calloop` epoll fd so backends (`udev` / `winit`) can wake
    /// immediately on `ext-idle-notify-v1` timers and `wp-security-context-v1` connections.
    pub(crate) fn clone_protocol_loop_fd(&self) -> Result<OwnedFd, CompositorError> {
        let Some(ref protocol_loop) = self.protocol_loop else {
            return Err(CompositorError::EventLoop(String::from(
                "protocol event loop unavailable",
            )));
        };
        protocol_loop
            .as_fd()
            .try_clone_to_owned()
            .map_err(|err| CompositorError::EventLoop(err.to_string()))
    }

    /// Non-blockingly dispatches all ready events on the nested protocol `calloop`
    /// (`ext-idle-notify-v1` timers and `wp-security-context-v1` sandbox listeners).
    pub(crate) fn dispatch_protocol_loop(&mut self) {
        if let Some(mut protocol_loop) = self.protocol_loop.take() {
            if let Err(err) = protocol_loop.dispatch(Some(Duration::ZERO), self) {
                warn!(?err, "failed to dispatch nested protocol event loop");
            }
            self.protocol_loop = Some(protocol_loop);
        }
    }

    /// Records a freshly issued user-input [`Serial`] (keyboard press or pointer button press)
    /// for `xdg_activation_v1` focus-steal authorization checks.
    pub(crate) fn record_input_serial(&mut self, serial: Serial) {
        if self.recent_input_serials.len() >= RECENT_INPUT_SERIALS_CAPACITY {
            let _ = self.recent_input_serials.pop_front();
        }
        self.recent_input_serials.push_back(serial);
    }

    /// Returns `true` when `serial` matches a recently recorded user-input serial on this seat.
    #[must_use]
    pub(crate) fn is_recent_input_serial(&self, serial: Serial) -> bool {
        self.recent_input_serials.contains(&serial)
    }

    /// Spawns the configured manual screen-lock command (`commands.lock`, e.g. `hyprlock` /
    /// `swaylock`).
    ///
    /// **Strictly manual-only**: called only from [`KeyAction::LockScreen`] or
    /// [`IpcRequest::LockScreen`], never from idle timers or suspend hooks.
    pub(crate) fn trigger_manual_lock_screen(&mut self) {
        if self.is_session_locked() {
            debug!("ignoring manual lock trigger: session is already locked");
            return;
        }
        let lock_cmd = self.config.commands.lock.clone();
        if lock_cmd.trim().is_empty() {
            warn!("manual lock requested but commands.lock is empty");
            return;
        }
        info!(command = %lock_cmd, "triggering manual screen lock");
        self.spawn_shell_command(&lock_cmd);
    }

    /// Returns the live OLED brightness multiplier (`0.2..=1.0`) for `DP-1` at `now`.
    ///
    /// Returns `1.0` when `oled_idle_dim` is disabled or input occurred within
    /// `oled_idle_timeout_secs`, then smoothly eases down to `oled_dim_factor` over 2 seconds.
    #[must_use]
    pub(crate) fn oled_dim_multiplier(&self, now: Instant) -> f32 {
        let idle_secs = now
            .saturating_duration_since(self.last_input_at)
            .as_secs_f32();
        compute_oled_dim_multiplier(&self.shader_state, idle_secs)
    }

    /// Updates live Direct Scanout and VRR telemetry for `output_id`, broadcasting
    /// [`IpcEvent::OutputTelemetryChanged`] strictly on state transitions (zero per-frame spam).
    pub(crate) fn update_output_telemetry(
        &mut self,
        output_id: OutputId,
        direct_scanout: bool,
        vrr: bool,
    ) {
        let prev = self
            .output_telemetry
            .get(output_id)
            .copied()
            .unwrap_or_default();
        let next = OutputTelemetry {
            direct_scanout_active: direct_scanout,
            vrr_active: vrr,
            hdr_active: prev.hdr_active,
        };
        if prev == next {
            return;
        }
        self.output_telemetry.insert(output_id, next);
        if let Some(record) = self.core.topology.get(output_id) {
            let output = OutputSnapshot::from_record(output_id, record)
                .with_telemetry(next.direct_scanout_active, next.vrr_active)
                .with_hdr_active(next.hdr_active);
            self.emit_ipc_event(&IpcEvent::OutputTelemetryChanged { output });
        }
    }

    /// Records whether `DP-1` exposes DRM HDR10 connector properties (`Colorspace` +
    /// `HDR_OUTPUT_METADATA`), notifying `wp_color_management_v1` clients on transitions.
    pub(crate) fn set_dp1_hdr_capable(&mut self, capable: bool) {
        if self.dp1_hdr_capable == capable {
            return;
        }
        self.dp1_hdr_capable = capable;
        if let Some((primary_id, _)) = self.core.topology.output_by_role(MonitorRole::Primary) {
            self.protocols
                .color_management
                .notify_output_image_description_changed(primary_id);
        }
        self.protocols
            .color_management
            .notify_all_surface_feedback_changed();
        let hdr = self.effective_hdr_state();
        self.emit_ipc_event(&IpcEvent::HdrStateChanged { hdr });
    }

    /// Updates live `DP-1` hardware HDR10 active state and static metadata light levels,
    /// broadcasting IPC & `wp_color_management_v1` surface-feedback notifications on changes.
    pub(crate) fn set_dp1_hdr_active(
        &mut self,
        active: bool,
        max_cll: Option<u16>,
        max_fall: Option<u16>,
    ) {
        let active_changed = self.dp1_hdr_active != active;
        let meta_changed =
            self.dp1_hdr_active_max_cll != max_cll || self.dp1_hdr_active_max_fall != max_fall;
        if !active_changed && !meta_changed {
            return;
        }
        self.dp1_hdr_active = active;
        self.dp1_hdr_active_max_cll = if active { max_cll } else { None };
        self.dp1_hdr_active_max_fall = if active { max_fall } else { None };

        if active_changed
            && let Some((primary_id, _)) = self.core.topology.output_by_role(MonitorRole::Primary)
        {
            let mut tel = self
                .output_telemetry
                .get(primary_id)
                .copied()
                .unwrap_or_default();
            tel.hdr_active = active;
            self.output_telemetry.insert(primary_id, tel);
            if let Some(record) = self.core.topology.get(primary_id) {
                let output = OutputSnapshot::from_record(primary_id, record)
                    .with_telemetry(tel.direct_scanout_active, tel.vrr_active)
                    .with_hdr_active(tel.hdr_active);
                self.emit_ipc_event(&IpcEvent::OutputTelemetryChanged { output });
            }
        }

        let hdr = self.effective_hdr_state();
        self.emit_ipc_event(&IpcEvent::HdrStateChanged { hdr });
    }

    /// Returns `true` when `output_id` is `DP-1` and currently scanning out native HDR10 PQ.
    #[must_use]
    pub(crate) fn output_is_hdr10_active(&self, output_id: OutputId) -> bool {
        self.dp1_hdr_active
            && self
                .core
                .topology
                .get(output_id)
                .is_some_and(|record| record.spec.role == MonitorRole::Primary)
    }

    /// Returns `true` when `window_id` uses `gwm`'s Obsidian server-side decorations.
    pub(crate) fn window_has_ssd(&self, window_id: WindowId) -> bool {
        self.desktop
            .window_ssd
            .get(window_id)
            .copied()
            .unwrap_or(false)
    }

    /// Returns `true` when `window_id` is currently marked urgent (X11 `WM_HINTS` `XUrgencyHint`
    /// or `xdg-activation-v1` attention request).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_window_urgent(&self, window_id: WindowId) -> bool {
        self.core
            .windows
            .get(window_id)
            .is_some_and(|record| record.urgent)
    }

    /// Updates the `urgent` attention state in [`WindowRecord::urgent`] for `window_id`,
    /// suppressing urgency on the currently focused window (while no exclusive layer HUD or
    /// session lock covers it) and notifying IPC subscribers whenever the state transitions.
    ///
    /// Returns `true` when the recorded urgency state changed.
    pub(crate) fn set_window_urgent(
        &mut self,
        window_id: WindowId,
        requested_urgent: bool,
    ) -> bool {
        let actively_focused = !self.has_exclusive_layer_focus()
            && !self.is_session_locked()
            && self.core.windows.focused() == Some(window_id);
        let next = effective_window_urgency(requested_urgent, actively_focused);
        if !self.core.windows.set_urgent(window_id, next) {
            return false;
        }
        debug!(?window_id, urgent = next, "updated window urgency state");
        self.mark_window_outputs_dirty(window_id);
        if let Some(snap) = self.window_snapshot(window_id) {
            self.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
        }
        true
    }

    /// Returns `true` when `window_id` is currently minimized.
    pub(crate) fn is_window_minimized(&self, window_id: WindowId) -> bool {
        self.core
            .windows
            .get(window_id)
            .is_some_and(|record| record.minimized)
    }

    /// Updates `has_ssd` for an already-mapped window and re-syncs its client content rect.
    pub(crate) fn set_window_ssd(&mut self, window_id: WindowId, has_ssd: bool) {
        let prev = self.window_has_ssd(window_id);
        self.desktop.window_ssd.insert(window_id, has_ssd);
        if prev != has_ssd
            && self.core.windows.get(window_id).is_some()
            && !self.desktop.pending_dialog_sizes.contains_key(window_id)
        {
            self.sync_window_to_space(window_id);
        }
    }

    /// Marks a pending or already-mapped `xdg_toplevel` as using server-side decorations.
    pub(crate) fn mark_toplevel_ssd(&mut self, surface: &ToplevelSurface, has_ssd: bool) {
        if let Some(pending) = self
            .desktop
            .pending_toplevels
            .iter_mut()
            .find(|p| p.surface.wl_surface() == surface.wl_surface())
        {
            pending.has_ssd = has_ssd;
            return;
        }
        if let Some(window_id) = self.window_id_for_surface(surface.wl_surface()) {
            self.set_window_ssd(window_id, has_ssd);
        }
    }

    /// Updates the currently hovered SSD titlebar button, marking affected outputs dirty only
    /// when the hovered button actually changes.
    pub(crate) fn set_hovered_ssd_button(&mut self, next: Option<(WindowId, SsdButton)>) {
        if self.hovered_ssd_button == next {
            return;
        }
        let prev = self.hovered_ssd_button;
        self.hovered_ssd_button = next;
        if let Some((old_id, _)) = prev {
            self.mark_window_outputs_dirty(old_id);
        }
        if let Some((new_id, _)) = next {
            self.mark_window_outputs_dirty(new_id);
        }
    }

    /// Resolves the authoritative global outer bounding rectangle (including any 32px SSD
    /// titlebar) of `window_id`, aligning pixel-for-pixel with `Space` and `render.rs`.
    pub(crate) fn window_outer_rect(&self, window_id: WindowId) -> Option<LogicalRect> {
        let record = self.core.windows.get(window_id)?;
        let output_record = self.core.topology.get(record.output)?;
        let eff = record.effective_rect_on(output_record, SPLIT_GAP_PX);
        let has_ssd = self.window_has_ssd(window_id);
        let titlebar_h = SsdLayout::compute(eff, has_ssd, record.mode).titlebar_height();

        if let Some(window) = self.desktop.windows.get(window_id)
            && let Some(loc) = self.desktop.space.element_location(window)
        {
            let outer_x = loc.x;
            let outer_y = loc.y.saturating_sub(titlebar_h);
            if matches!(record.mode, WindowMode::Floating(_)) {
                let geo = window.geometry();
                if geo.size.w > 0 && geo.size.h > 0 {
                    return Some(LogicalRect::new(
                        outer_x,
                        outer_y,
                        geo.size.w,
                        geo.size.h.saturating_add(titlebar_h),
                    ));
                }
            }
            return Some(LogicalRect::new(outer_x, outer_y, eff.w, eff.h));
        }

        Some(eff)
    }

    /// Returns the authoritative configured target outer rectangle for `window_id` from
    /// [`CoreState`] (`effective_rect_on`), independent of any stale pre-configure client buffer
    /// still attached in `window.geometry()`.
    ///
    /// Use this for `to_rect` when starting geometry glides (especially `Maximized -> Floating`
    /// where `window.geometry()` still holds the old maximized buffer size until the client
    /// acknowledges the unmaximize configure).
    pub(crate) fn window_target_outer_rect(&self, window_id: WindowId) -> Option<LogicalRect> {
        let record = self.core.windows.get(window_id)?;
        let output_record = self.core.topology.get(record.output)?;
        Some(record.effective_rect_on(output_record, SPLIT_GAP_PX))
    }

    /// Computes the live [`SsdLayout`] for `window_id` in global logical coordinates.
    pub(crate) fn window_ssd_layout(&self, window_id: WindowId) -> Option<SsdLayout> {
        let record = self.core.windows.get(window_id)?;
        let outer = self.window_outer_rect(window_id)?;
        Some(SsdLayout::compute(
            outer,
            self.window_has_ssd(window_id),
            record.mode,
        ))
    }

    /// Returns read-only decoration metadata for `window_id` consumed by `render.rs` and `decorations.rs`.
    pub(crate) fn window_decoration_info(
        &self,
        window_id: WindowId,
    ) -> Option<WindowDecorationInfo<'_>> {
        let record = self.core.windows.get(window_id)?;
        let outer_rect = self.window_outer_rect(window_id)?;
        let title = record
            .title
            .as_deref()
            .filter(|t| !t.is_empty())
            .or(record.app_id.as_deref())
            .unwrap_or("");
        let hovered_button = self
            .hovered_ssd_button
            .and_then(|(id, btn)| (id == window_id).then_some(btn));
        Some(WindowDecorationInfo {
            has_ssd: self.window_has_ssd(window_id),
            minimized: record.minimized,
            is_focused: self.core.windows.focused() == Some(window_id),
            mode: record.mode,
            outer_rect,
            title,
            hovered_button,
        })
    }

    /// Hit-tests `point` front-to-back across visible mapped windows against their [`SsdLayout`]s.
    ///
    /// If an override-redirect X11 popup/menu/tooltip (which carries no `WindowId`) sits above an
    /// SSD window at `point`, returns `None` so pointer hover/clicks target the popup instead of
    /// the underlying SSD titlebar or resize border.
    pub(crate) fn ssd_hit_under(&self, point: LogicalPoint) -> Option<(WindowId, SsdHit)> {
        let smithay_pt = to_smithay_point(point);
        for window in self.desktop.space.elements().rev() {
            let Some(window_id) = Self::window_id_of(window) else {
                if let Some(loc) = self.desktop.space.element_location(window) {
                    let local = smithay_pt - loc.to_f64();
                    if window
                        .surface_under(local, smithay::desktop::WindowSurfaceType::ALL)
                        .is_some()
                    {
                        return None;
                    }
                }
                continue;
            };
            if self.is_window_minimized(window_id) {
                continue;
            }
            let Some(layout) = self.window_ssd_layout(window_id) else {
                continue;
            };
            let hit = layout.hit_test(point);
            if hit != SsdHit::None {
                return Some((window_id, hit));
            }
        }
        None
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
            .or_else(|| self.core.windows.focused_visible());

        self.layer_focus = Some(LayerFocusState {
            surface: surface.clone(),
            previous_window,
            exclusive,
        });

        pointer_constraints::deactivate_active_constraint(self);

        if !self.is_session_locked()
            && let Some(keyboard) = self.seat.get_keyboard()
        {
            keyboard.set_focus(self, Some(KeyboardFocusTarget::Wayland(surface)), serial);
        }
    }

    /// Releases layer keyboard focus if `surface` currently holds it and restores focus to the
    /// previously focused visible managed window.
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

        if self.is_session_locked() {
            return;
        }

        let restore_target = resolve_layer_restore_target(previous, &self.core.windows);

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
            has_ssd: false,
            pending_activation: PendingActivation::None,
        });
    }

    /// Returns `true` when `wl_surface` matches an unmapped pending `xdg_toplevel`.
    #[must_use]
    pub(crate) fn has_pending_toplevel(&self, wl_surface: &WlSurface) -> bool {
        self.desktop
            .pending_toplevels
            .iter()
            .any(|pending| pending.surface.wl_surface() == wl_surface)
    }

    /// Queues an `xdg_activation_v1` request on a pending `xdg_toplevel` awaiting initial commit.
    ///
    /// Upgrades [`PendingActivation::Urgent`] to [`PendingActivation::Focus`] when an authorized
    /// request arrives, without downgrading an already-authorized [`PendingActivation::Focus`].
    pub(crate) fn queue_pending_toplevel_activation(
        &mut self,
        wl_surface: &WlSurface,
        activation: PendingActivation,
    ) {
        if let Some(pending) = self
            .desktop
            .pending_toplevels
            .iter_mut()
            .find(|p| p.surface.wl_surface() == wl_surface)
        {
            pending.pending_activation = match (pending.pending_activation, activation) {
                (PendingActivation::Focus, _) | (_, PendingActivation::Focus) => {
                    PendingActivation::Focus
                }
                (_, other) => other,
            };
        }
    }

    /// Removes a pending toplevel if the client destroyed it before its first commit.
    pub(crate) fn remove_pending_toplevel(&mut self, wl_surface: &WlSurface) -> bool {
        self.protocols
            .shell_polish
            .remove_pending_surface(wl_surface);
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
            self.maybe_adopt_dialog_natural_size(window_id, &window);
            return true;
        }

        false
    }

    /// Adopts a dialog's natural committed surface size (adding `SSD_TITLEBAR_HEIGHT` when
    /// server-side decorated) centered over its parent without sending a shrinking configure.
    ///
    /// Also grows an already-mapped floating dialog's outer frame in place if Qt/GTK expands its
    /// committed geometry or `min_size` (for example after switching tabs or loading async rows).
    fn maybe_adopt_dialog_natural_size(&mut self, window_id: WindowId, window: &Window) {
        let geom = window.geometry();
        if geom.size.w <= 0 || geom.size.h <= 0 {
            return;
        }
        let committed_content = LogicalSize::new(geom.size.w, geom.size.h);
        let (min_size, _) = window_min_max_sizes(window);
        let has_ssd = self.window_has_ssd(window_id);

        if let Some(parent_window) = self.desktop.pending_dialog_sizes.remove(window_id) {
            let Some((output_id, usable_bounds)) =
                self.core.windows.get(window_id).and_then(|record| {
                    self.core
                        .topology
                        .get(record.output)
                        .map(|out| (record.output, out.usable_bounds))
                })
            else {
                return;
            };
            let parent_rect = parent_window.and_then(|pid| self.window_outer_rect(pid));
            let (adopted_rect, overflowed_usable) = adopt_dialog_natural_rect(
                committed_content,
                min_size,
                has_ssd,
                parent_rect,
                usable_bounds,
            );
            let mode = WindowMode::Floating(adopted_rect);
            if let Some(record) = self.core.windows.get_mut(window_id) {
                record.floating_rect = adopted_rect;
                record.mode = mode;
            }
            if overflowed_usable {
                self.apply_window_rect(window_id, adopted_rect, mode);
            } else {
                let layout = SsdLayout::compute(adopted_rect, has_ssd, mode);
                if !self.is_window_minimized(window_id) {
                    self.desktop.space.map_element(
                        window.clone(),
                        (layout.content_rect.x, layout.content_rect.y),
                        false,
                    );
                }
                self.mark_output_dirty(output_id);
            }
            if let Some(snap) = self.window_snapshot(window_id) {
                self.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
            }
            debug!(
                ?window_id,
                ?committed_content,
                ?min_size,
                ?adopted_rect,
                has_ssd,
                overflowed_usable,
                "adopted natural committed dialog size"
            );
            return;
        }

        // Keep already-mapped floating dialogs from clipping if the toolkit dynamically expands
        // its natural size or minimum layout size while not under an active user grab.
        self.maybe_grow_mapped_dialog(window_id, window, committed_content, min_size, has_ssd);
    }

    fn maybe_grow_mapped_dialog(
        &mut self,
        window_id: WindowId,
        window: &Window,
        committed_content: LogicalSize,
        min_size: LogicalSize,
        has_ssd: bool,
    ) {
        if self.active_drag_window == Some(window_id) {
            return;
        }
        let is_resizing = window.toplevel().is_some_and(|t| {
            t.current_state()
                .states
                .contains(xdg_toplevel::State::Resizing)
        });
        if is_resizing {
            return;
        }
        let Some((output_id, current_rect, usable_bounds)) =
            self.core.windows.get(window_id).and_then(|record| {
                if !record.is_dialog {
                    return None;
                }
                let WindowMode::Floating(rect) = record.mode else {
                    return None;
                };
                self.core
                    .topology
                    .get(record.output)
                    .map(|out| (record.output, rect, out.usable_bounds))
            })
        else {
            return;
        };
        let current_layout =
            SsdLayout::compute(current_rect, has_ssd, WindowMode::Floating(current_rect));
        let needed_content = clamp_content_size_to_min(committed_content, min_size);
        if needed_content.w <= current_layout.content_rect.w
            && needed_content.h <= current_layout.content_rect.h
        {
            return;
        }

        let titlebar_h = current_layout.titlebar_height();
        let next_w = needed_content
            .w
            .max(current_rect.w)
            .min(usable_bounds.w)
            .max(1);
        let next_h = needed_content
            .h
            .saturating_add(titlebar_h)
            .max(current_rect.h)
            .min(usable_bounds.h)
            .max(1);
        let grown = LogicalRect::new(current_rect.x, current_rect.y, next_w, next_h)
            .clamp_position_within(usable_bounds);
        let mode = WindowMode::Floating(grown);
        if let Some(record) = self.core.windows.get_mut(window_id) {
            record.floating_rect = grown;
            record.mode = mode;
        }
        let next_layout = SsdLayout::compute(grown, has_ssd, mode);
        if !self.is_window_minimized(window_id) {
            self.desktop.space.map_element(
                window.clone(),
                (next_layout.content_rect.x, next_layout.content_rect.y),
                false,
            );
        }
        self.mark_output_dirty(output_id);
        if let Some(snap) = self.window_snapshot(window_id) {
            self.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
        }
    }

    #[allow(clippy::too_many_lines)]
    fn finalize_pending_toplevel(&mut self, pending: PendingToplevel) {
        let Some(active_output) = self.active_output_id() else {
            warn!("ignoring new toplevel: topology has no outputs");
            return;
        };

        let wl_surface = pending.surface.wl_surface().clone();
        let attrs = read_toplevel_attrs(&wl_surface);
        let is_modal = attrs.modal;

        let (is_dialog, fixed_dialog_size) = classify_toplevel_dialog(
            attrs.parent.is_some() || is_modal,
            LogicalSize::new(attrs.min_size.w, attrs.min_size.h),
            LogicalSize::new(attrs.max_size.w, attrs.max_size.h),
        );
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

        let pending_tag = self
            .protocols
            .shell_polish
            .pending_tag(&wl_surface)
            .map(str::to_owned);

        let Ok(placement) = resolve_initial_placement_with_tag(
            &request,
            pending_tag.as_deref(),
            &self.core.topology,
            &self.core.windows,
            &self.core.memory,
            &self.config.window_rules,
            SPLIT_GAP_PX,
        ) else {
            warn!("failed to resolve initial placement for toplevel");
            return;
        };

        let content_type = frame_pacing::surface_tree_content_type(pending.surface.wl_surface());
        let (output_id, mode) = self.apply_precommit_mode_overrides(
            placement.output,
            placement.mode,
            placement.source,
            is_dialog,
            attrs.app_id.as_deref(),
            content_type,
            pending.requested_maximized,
            pending.requested_fullscreen,
        );

        let min_size = LogicalSize::new(attrs.min_size.w.max(0), attrs.min_size.h.max(0));
        let Some((mut record, initial_rect, ssd_layout, content_bounds)) = self
            .build_initial_toplevel_geometry(
                attrs,
                output_id,
                mode,
                placement.floating_rect,
                is_dialog,
                pending.has_ssd,
                min_size,
            )
        else {
            return;
        };
        let start_minimized = !is_dialog
            && take_pending_auto_minimize(
                &mut self.pending_auto_minimize,
                record.app_id.as_deref(),
            );
        if start_minimized {
            record.minimized = true;
        }
        let focus_blocked = self.has_exclusive_layer_focus() || self.is_session_locked();
        let (should_focus, mark_urgent) = resolve_initial_focus_and_urgency(
            pending.pending_activation,
            start_minimized,
            focus_blocked,
        );
        if mark_urgent {
            record.urgent = true;
        }
        let previous_focused = (!should_focus)
            .then(|| self.core.windows.focused())
            .flatten();
        let effective_mode = record.mode;
        let window_id = self.core.windows.insert(record);
        if let Some(prev_id) = previous_focused {
            let _ = self.core.windows.focus(prev_id);
        }
        self.desktop.window_ssd.insert(window_id, pending.has_ssd);
        self.protocols
            .dialogs
            .register(window_id, parent_window, is_modal);
        if is_dialog {
            self.desktop
                .pending_dialog_sizes
                .insert(window_id, parent_window);
        }

        let window = Window::new_wayland_window(pending.surface);
        window.user_data().insert_if_missing(|| window_id);
        self.desktop.windows.insert(window_id, window.clone());
        shell_polish::on_wayland_window_mapped(self, window_id, &wl_surface);
        self.finish_new_toplevel_mapping(
            window_id,
            &window,
            output_id,
            ssd_layout.content_rect,
            content_bounds,
            min_size,
            effective_mode,
            is_dialog,
            start_minimized,
            should_focus,
        );
        session_lock::sync_idle_notifier_inhibition(self);
        debug!(?window_id, ?output_id, ?initial_rect, mode = ?effective_mode, source = ?placement.source, is_dialog, start_minimized, should_focus, mark_urgent, "finalized deferred initial xdg toplevel placement");
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_new_toplevel_mapping(
        &mut self,
        window_id: WindowId,
        window: &Window,
        output_id: OutputId,
        content_rect: LogicalRect,
        content_bounds: LogicalRect,
        min_size: LogicalSize,
        effective_mode: WindowMode,
        is_dialog: bool,
        start_minimized: bool,
        should_focus: bool,
    ) {
        if !start_minimized {
            if !matches!(effective_mode, WindowMode::Fullscreen { .. }) {
                self.animations
                    .start_open(window_id, output_id, Instant::now());
            }
            self.desktop
                .space
                .map_element(window.clone(), (content_rect.x, content_rect.y), true);
        }

        input_ext::sync_window_fractional_scale(self, window_id);

        let initial_configure_size =
            initial_toplevel_configure_size(is_dialog, content_rect, min_size);
        let initial_suspended = self.is_window_suspended(window_id);
        send_initial_toplevel_configure(
            window,
            initial_configure_size,
            content_bounds,
            effective_mode,
            should_focus,
            initial_suspended,
        );

        if should_focus {
            let serial = SERIAL_COUNTER.next_serial();
            self.apply_focus_to_window(window_id, serial);
        }
        if !start_minimized {
            self.mark_output_dirty(output_id);
            if matches!(effective_mode, WindowMode::Fullscreen { .. }) {
                self.notify_window_color_feedback_changed(window_id);
            }
        }
        if let Some(snap) = self.window_snapshot(window_id) {
            self.emit_ipc_event(&IpcEvent::WindowOpened { window: snap });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_initial_toplevel_geometry(
        &self,
        attrs: ToplevelAttrs,
        output_id: OutputId,
        mode: WindowMode,
        floating_rect: LogicalRect,
        is_dialog: bool,
        has_ssd: bool,
        min_size: LogicalSize,
    ) -> Option<(WindowRecord, LogicalRect, SsdLayout, LogicalRect)> {
        let output_record = self.core.topology.get(output_id)?;
        let configure_bounds = if matches!(mode, WindowMode::Fullscreen { .. }) {
            output_record.spec.logical_bounds
        } else {
            output_record.usable_bounds
        };
        let adjusted_floating = enforce_min_outer_rect(
            floating_rect,
            min_size,
            has_ssd,
            WindowMode::Floating(floating_rect),
        )
        .clamp_position_within(output_record.usable_bounds);
        let effective_mode = match mode {
            WindowMode::Floating(_) => WindowMode::Floating(adjusted_floating),
            other => other,
        };
        let record = WindowRecord {
            app_id: attrs.app_id,
            title: attrs.title,
            output: output_id,
            mode: effective_mode,
            floating_rect: adjusted_floating,
            is_dialog,
            minimized: false,
            urgent: false,
        };
        let initial_rect = enforce_min_outer_rect(
            record.effective_rect_on(output_record, SPLIT_GAP_PX),
            min_size,
            has_ssd,
            effective_mode,
        );
        let ssd_layout = SsdLayout::compute(initial_rect, has_ssd, effective_mode);
        let content_bounds =
            subtract_titlebar_height(configure_bounds, ssd_layout.titlebar_height());
        Some((record, initial_rect, ssd_layout, content_bounds))
    }

    /// Returns `true` when a fullscreen window with `app_id` and `wp-content-type-v1` hint on
    /// `output_id` satisfies the active `[vrr]` policy (`mode = "games"` allowlist +
    /// `ContentType::Game`, `"fullscreen"`, or `"off"`).
    #[must_use]
    pub(crate) fn is_fullscreen_vrr_eligible_with_content_type(
        &self,
        output_id: OutputId,
        app_id: Option<&str>,
        content_type: smithay::reexports::wayland_protocols::wp::content_type::v1::server::wp_content_type_v1::Type,
    ) -> bool {
        self.core.topology.get(output_id).is_some_and(|out| {
            frame_pacing::is_fullscreen_vrr_eligible_with_content_type(
                &self.config.vrr,
                out.spec.role,
                app_id,
                content_type,
            )
        })
    }

    /// Returns `true` when a fullscreen window with `app_id` on `output_id` satisfies the active
    /// `[vrr]` policy (`mode = "games"` allowlist by default, `"fullscreen"`, or `"off"`).
    #[must_use]
    pub(crate) fn is_fullscreen_vrr_eligible(
        &self,
        output_id: OutputId,
        app_id: Option<&str>,
    ) -> bool {
        self.is_fullscreen_vrr_eligible_with_content_type(
            output_id,
            app_id,
            smithay::reexports::wayland_protocols::wp::content_type::v1::server::wp_content_type_v1::Type::None,
        )
    }

    /// Recomputes `vrr_eligible` for a single fullscreen window (incorporating both `[vrr]`
    /// `app_id` rules and committed `wp-content-type-v1` metadata) and marks the primary output
    /// dirty if its eligibility changed.
    pub(crate) fn refresh_window_vrr_eligibility(&mut self, window_id: WindowId) -> bool {
        let Some((output_id, app_id, current_mode)) = self
            .core
            .windows
            .get(window_id)
            .map(|r| (r.output, r.app_id.clone(), r.mode))
        else {
            return false;
        };
        let WindowMode::Fullscreen {
            vrr_eligible: prev_eligible,
        } = current_mode
        else {
            return false;
        };
        let content_type = self
            .desktop
            .windows
            .get(window_id)
            .map_or(
                smithay::reexports::wayland_protocols::wp::content_type::v1::server::wp_content_type_v1::Type::None,
                frame_pacing::window_content_type,
            );
        let next_eligible = self.is_fullscreen_vrr_eligible_with_content_type(
            output_id,
            app_id.as_deref(),
            content_type,
        );
        if next_eligible == prev_eligible {
            return false;
        }
        if let Some(record) = self.core.windows.get_mut(window_id) {
            record.mode = WindowMode::Fullscreen {
                vrr_eligible: next_eligible,
            };
        }
        if let Some((primary_id, _)) = self.core.topology.output_by_role(MonitorRole::Primary) {
            self.mark_output_dirty(primary_id);
        }
        true
    }

    /// Recomputes `vrr_eligible` across every fullscreen window and marks the primary output dirty
    /// if any window's eligibility changed.
    pub(crate) fn refresh_all_vrr_eligibility(&mut self) -> Vec<WindowId> {
        let window_ids: Vec<WindowId> = self.core.windows.iter().map(|(id, _)| id).collect();
        let mut changed = Vec::new();
        for window_id in window_ids {
            if self.refresh_window_vrr_eligibility(window_id) {
                changed.push(window_id);
            }
        }
        changed
    }

    /// Builds a live [`VrrState`] snapshot combining `[vrr]` policy and `DP-1` hardware VRR status.
    #[must_use]
    pub(crate) fn effective_vrr_state(&self) -> VrrState {
        let dp1_vrr_active = self
            .core
            .topology
            .output_by_role(MonitorRole::Primary)
            .and_then(|(id, _)| self.output_telemetry.get(id))
            .is_some_and(|t| t.vrr_active);
        VrrState::from_config(&self.config.vrr, dp1_vrr_active)
    }

    /// Builds a live [`HdrState`] snapshot combining `[hdr]` policy and `DP-1` hardware HDR10 status.
    #[must_use]
    pub(crate) fn effective_hdr_state(&self) -> HdrState {
        HdrState::from_config(
            &self.config.hdr,
            self.dp1_hdr_capable,
            self.dp1_hdr_active,
            self.dp1_hdr_active_max_cll,
            self.dp1_hdr_active_max_fall,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_precommit_mode_overrides(
        &self,
        mut output_id: OutputId,
        mut mode: WindowMode,
        placement_source: PlacementSource,
        is_dialog: bool,
        app_id: Option<&str>,
        content_type: smithay::reexports::wayland_protocols::wp::content_type::v1::server::wp_content_type_v1::Type,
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
                let vrr_eligible = self.is_fullscreen_vrr_eligible_with_content_type(
                    output_id,
                    app_id,
                    content_type,
                );
                mode = WindowMode::Fullscreen { vrr_eligible };
            }
            PendingFullscreenRequest::AnyOutput => {
                let vrr_eligible = self.is_fullscreen_vrr_eligible_with_content_type(
                    output_id,
                    app_id,
                    content_type,
                );
                mode = WindowMode::Fullscreen { vrr_eligible };
            }
            PendingFullscreenRequest::None => {
                if should_honor_precommit_maximize(placement_source, is_dialog, requested_maximized)
                {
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
        let mut demote_fixed_dialog: Option<(OutputId, LogicalSize)> = None;
        let mut app_id_changed = false;
        if let Some(record) = self.core.windows.get_mut(window_id) {
            if record.app_id != attrs.app_id {
                record.app_id = attrs.app_id;
                changed = true;
                app_id_changed = true;
            }
            if record.title != attrs.title {
                record.title = attrs.title;
                changed = true;
            }
            let (is_fixed_dialog, fixed_size) = classify_toplevel_dialog(
                attrs.parent.is_some(),
                LogicalSize::new(attrs.min_size.w, attrs.min_size.h),
                LogicalSize::new(attrs.max_size.w, attrs.max_size.h),
            );
            if is_fixed_dialog && !record.is_dialog {
                record.is_dialog = true;
                changed = true;
                if let Some(size) = fixed_size
                    && matches!(record.mode, WindowMode::Maximized)
                {
                    demote_fixed_dialog = Some((record.output, size));
                }
            }
        }
        if app_id_changed && self.refresh_window_vrr_eligibility(window_id) {
            changed = true;
        }
        if let Some((output_id, fixed_size)) = demote_fixed_dialog
            && let Some(usable) = self
                .core
                .topology
                .get(output_id)
                .map(|output| output.usable_bounds)
            && (fixed_size.w < usable.w || fixed_size.h < usable.h)
        {
            let titlebar_h = if self.window_has_ssd(window_id) {
                SSD_TITLEBAR_HEIGHT
            } else {
                0
            };
            let w = fixed_size.w.min(usable.w).max(1);
            let h = fixed_size.h.saturating_add(titlebar_h).min(usable.h).max(1);
            let centered = LogicalRect::new(
                usable.x + (usable.w - w) / 2,
                usable.y + (usable.h - h) / 2,
                w,
                h,
            );
            if let Some(record) = self.core.windows.get_mut(window_id) {
                record.floating_rect = centered;
                record.mode = WindowMode::Floating(centered);
            }
            self.sync_window_to_space(window_id);
        }
        if changed && let Some(snap) = self.window_snapshot(window_id) {
            shell_polish::sync_foreign_toplevel(self, window_id);
            if self.window_has_ssd(window_id) {
                self.mark_window_outputs_dirty(window_id);
            }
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
            let telemetry = self
                .output_telemetry
                .get(output_id)
                .copied()
                .unwrap_or_default();
            let output_snap = OutputSnapshot::from_record(output_id, record)
                .with_telemetry(telemetry.direct_scanout_active, telemetry.vrr_active);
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
        let tag = self
            .protocols
            .shell_polish
            .window_tag(window_id)
            .map(str::to_owned);
        if self
            .core
            .memory
            .record_window_with_tag(record, tag.as_deref(), &self.core.topology)
        {
            self.memory_writer.schedule_save(&self.core.memory);
        }
    }

    /// Removes a window from both [`WindowArena`] and [`Space`], persisting its memory first.
    pub(crate) fn unregister_window(&mut self, window_id: WindowId) {
        self.mark_window_outputs_dirty(window_id);
        self.protocols
            .image_copy_capture
            .stop_sessions_for_window(window_id);
        self.record_window_memory(window_id);
        shell_polish::on_window_unmapped(self, window_id);

        let switcher_was_active = self.core.switcher.is_active();
        let prev_switcher_target = switcher_was_active.then(|| self.switcher_target_connector());
        let switcher_changed = self.core.switcher.remove_window(window_id);

        let _ = self.core.windows.remove(window_id);
        self.occluded_windows.remove(window_id);
        self.animations.cancel(window_id);
        self.desktop.window_ssd.remove(window_id);
        self.desktop.pending_dialog_sizes.remove(window_id);
        self.protocols.dialogs.remove_window(window_id);
        if self
            .hovered_ssd_button
            .is_some_and(|(id, _)| id == window_id)
        {
            self.hovered_ssd_button = None;
        }
        if self.active_drag_window == Some(window_id) {
            self.active_drag_window = None;
        }
        if self.active_resize_window == Some(window_id) {
            self.active_resize_window = None;
        }
        if self
            .pending_resize_configure
            .is_some_and(|(id, _)| id == window_id)
        {
            self.pending_resize_configure = None;
        }
        if self
            .last_titlebar_click
            .is_some_and(|(id, _)| id == window_id)
        {
            self.last_titlebar_click = None;
        }
        if let Some(window) = self.desktop.windows.remove(window_id) {
            self.desktop.space.unmap_elem(&window);
            xwayland::sync_stacking_order(self);
        }

        if let Some(layer_focus) = self.layer_focus.as_mut()
            && layer_focus.previous_window == Some(window_id)
        {
            layer_focus.previous_window = self.core.windows.focused_visible();
        }

        self.emit_ipc_event(&IpcEvent::WindowClosed {
            window_id: window_id.to_raw(),
        });

        if switcher_changed {
            if self.core.switcher.is_active() {
                self.broadcast_switcher_state();
            } else if let Some(target_output) = prev_switcher_target {
                self.emit_ipc_event(&IpcEvent::SwitcherStateChanged {
                    active: false,
                    target_output,
                    windows: Vec::new(),
                    selected_index: 0,
                });
            }
        }

        session_lock::sync_idle_notifier_inhibition(self);

        if self.has_exclusive_layer_focus() || self.is_session_locked() {
            return;
        }

        if let Some(next_focused) = self.core.windows.focused_visible() {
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

    /// Returns the active, visible modal descendant blocking `window_id`, if any.
    #[must_use]
    pub(crate) fn active_modal_for(&self, window_id: WindowId) -> Option<WindowId> {
        self.protocols.dialogs.active_modal_for(window_id, |id| {
            self.desktop.windows.contains_key(id) && !self.is_window_minimized(id)
        })
    }

    /// Emits [`IpcEvent::WindowMenuRequested`] at the output-local position corresponding to
    /// `global_point` (triggered by `xdg_toplevel::show_window_menu` or SSD titlebar right-click).
    pub(crate) fn request_window_menu(&mut self, window_id: WindowId, global_point: LogicalPoint) {
        let Some(owner_output) = self.core.windows.get(window_id).map(|r| r.output) else {
            return;
        };
        let Some((output, x, y)) =
            compute_window_menu_target(&self.core.topology, owner_output, global_point)
        else {
            return;
        };
        self.emit_ipc_event(&IpcEvent::WindowMenuRequested {
            window_id: window_id.to_raw(),
            output,
            x,
            y,
        });
        debug!(?window_id, x, y, "emitted window_menu_requested event");
    }

    /// Raises `window_id` to the top of [`Space`], restores it if minimized, updates MRU focus,
    /// and moves keyboard focus (redirecting to any active modal child dialog).
    pub(crate) fn raise_and_focus_window(&mut self, window_id: WindowId, serial: Serial) {
        let effective_id = self
            .protocols
            .dialogs
            .resolve_focus_target(window_id, |id| {
                self.desktop.windows.contains_key(id) && !self.is_window_minimized(id)
            });
        if effective_id != window_id {
            // Raise the parent first so the parent + modal dialog group rises together with
            // the modal dialog strictly stacked above its parent.
            if !self.is_window_minimized(window_id)
                && let Some(parent_window) = self.desktop.windows.get(window_id).cloned()
            {
                self.desktop.space.raise_element(&parent_window, false);
                self.mark_window_outputs_dirty(window_id);
            }
        }

        let was_minimized = self.is_window_minimized(effective_id);
        if self.core.windows.focus(effective_id).is_err() {
            return;
        }
        if was_minimized {
            let (output_id, is_fullscreen) =
                self.core
                    .windows
                    .get(effective_id)
                    .map_or((None, false), |r| {
                        (
                            Some(r.output),
                            matches!(r.mode, WindowMode::Fullscreen { .. }),
                        )
                    });
            if let Some(record) = self.core.windows.get_mut(effective_id) {
                record.minimized = false;
            }
            if let Some(x11) = self
                .desktop
                .windows
                .get(effective_id)
                .and_then(Window::x11_surface)
            {
                xwayland::set_x11_hidden(x11, false);
            }
            if !is_fullscreen && let Some(out_id) = output_id {
                self.animations
                    .start_unminimize(effective_id, out_id, Instant::now());
            }
            self.sync_window_to_space(effective_id);
            if is_fullscreen {
                self.notify_window_color_feedback_changed(effective_id);
            }
            if let Some(snap) = self.window_snapshot(effective_id) {
                self.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
            }
        }
        // Clicking or explicitly focusing a window clears non-exclusive (OnDemand) layer focus,
        // and updates an active exclusive layer's restore target so closing `dismissScrim` or
        // `CommandPalette` never snaps focus back to the previously focused window.
        if let Some(focus) = self.layer_focus.as_mut() {
            if focus.exclusive {
                focus.previous_window = Some(effective_id);
            } else {
                self.layer_focus = None;
            }
        }
        self.apply_focus_to_window(effective_id, serial);
    }

    pub(crate) fn apply_focus_to_window(&mut self, window_id: WindowId, serial: Serial) {
        let Some(window) = self.desktop.windows.get(window_id).cloned() else {
            return;
        };
        self.desktop.space.raise_element(&window, true);
        // Keep parented / modal child dialogs stacked strictly above their parent window.
        dialog::restack_children_above(self, window_id);
        // Keep active X11 override-redirect popups/menus/overlays above managed windows.
        for or_window in &self.desktop.override_redirect_windows {
            if or_window.alive() {
                self.desktop.space.raise_element(or_window, false);
            }
        }
        xwayland::sync_stacking_order(self);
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

        if !self.has_exclusive_layer_focus() && !self.is_session_locked() {
            let focus_target = xwayland::window_keyboard_focus(&window);
            let focus_surface = focus_target
                .as_ref()
                .map(KeyboardFocusTarget::wl_surface_ref);
            pointer_constraints::deactivate_constraint_if_not_surface(self, focus_surface);
            if let Some(keyboard) = self.seat.get_keyboard() {
                keyboard.set_focus(self, focus_target, serial);
            }
        }

        if !self.is_session_locked()
            && self.core.windows.set_urgent(window_id, false)
            && let Some(updated_snap) = self.window_snapshot(window_id)
        {
            self.emit_ipc_event(&IpcEvent::WindowChanged {
                window: updated_snap,
            });
        }

        let snap = self.window_snapshot(window_id);
        self.emit_ipc_event(&IpcEvent::FocusChanged { window: snap });
    }

    /// Minimizes `window_id`: marks `minimized = true`, unmaps it from `Space` while keeping it
    /// alive in `WindowArena` / `RunningWindowsStrip` / `Alt+Tab`, focuses the next visible MRU
    /// window, and broadcasts [`IpcEvent::WindowChanged`].
    ///
    /// Returns `true` when `window_id` exists in `WindowArena`.
    pub(crate) fn minimize_window(&mut self, window_id: WindowId, serial: Serial) -> bool {
        let Some(already_minimized) = self.core.windows.get(window_id).map(|r| r.minimized) else {
            return false;
        };
        if already_minimized {
            return true;
        }

        let pre_minimize_rect = self.window_outer_rect(window_id);
        let (owner_output, was_fullscreen) =
            self.core.windows.get(window_id).map_or((None, false), |r| {
                (
                    Some(r.output),
                    matches!(r.mode, WindowMode::Fullscreen { .. }),
                )
            });
        self.mark_window_outputs_dirty(window_id);
        if let Some(record) = self.core.windows.get_mut(window_id) {
            record.minimized = true;
        }
        if !was_fullscreen
            && let (Some(out_id), Some(origin_rect)) = (owner_output, pre_minimize_rect)
        {
            self.animations
                .start_minimize(window_id, out_id, origin_rect, Instant::now());
        } else {
            self.animations.cancel(window_id);
        }
        self.sync_window_suspended_state(window_id);
        if was_fullscreen {
            self.notify_window_color_feedback_changed(window_id);
        }
        if self
            .hovered_ssd_button
            .is_some_and(|(id, _)| id == window_id)
        {
            self.hovered_ssd_button = None;
        }
        if self.active_drag_window == Some(window_id) {
            self.active_drag_window = None;
        }
        if self.active_resize_window == Some(window_id) {
            self.active_resize_window = None;
        }
        if self
            .pending_resize_configure
            .is_some_and(|(id, _)| id == window_id)
        {
            self.pending_resize_configure = None;
        }
        if self
            .last_titlebar_click
            .is_some_and(|(id, _)| id == window_id)
        {
            self.last_titlebar_click = None;
        }
        if let Some(window) = self.desktop.windows.get(window_id) {
            if let Some(x11) = window.x11_surface() {
                xwayland::set_x11_hidden(x11, true);
            }
            self.desktop.space.unmap_elem(window);
            xwayland::sync_stacking_order(self);
        }

        if let Some(snap) = self.window_snapshot(window_id) {
            self.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
        }

        if self.core.windows.focused() == Some(window_id) {
            if let Some(next_visible) = self.core.windows.focused_visible() {
                self.raise_and_focus_window(next_visible, serial);
            } else {
                pointer_constraints::deactivate_active_constraint(self);
                if !self.has_exclusive_layer_focus()
                    && let Some(keyboard) = self.seat.get_keyboard()
                {
                    keyboard.set_focus(self, None, serial);
                }
                self.emit_ipc_event(&IpcEvent::FocusChanged { window: None });
            }
        }
        debug!(?window_id, "minimized window");
        true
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

    /// Returns the connector name of the active output (under pointer, else primary).
    pub(crate) fn active_output_connector(&self) -> String {
        self.active_output_id()
            .and_then(|id| self.core.topology.get(id))
            .map_or_else(
                || String::from("DP-1"),
                |record| record.spec.connector.clone(),
            )
    }

    /// Returns the connector name for the current switcher target output (falling back to active).
    pub(crate) fn switcher_target_connector(&self) -> String {
        self.core
            .switcher
            .target_output()
            .and_then(|id| self.core.topology.get(id))
            .map_or_else(
                || self.active_output_connector(),
                |record| record.spec.connector.clone(),
            )
    }

    /// Broadcasts the current [`WindowSwitcherState`] snapshot to all subscribed IPC clients.
    pub(crate) fn broadcast_switcher_state(&mut self) {
        let active = self.core.switcher.is_active();
        let target_output = self.switcher_target_connector();
        let focused_id = self.core.windows.focused();
        let windows: Vec<WindowSnapshot> = if active {
            self.core
                .switcher
                .entries()
                .iter()
                .filter_map(|&id| {
                    let record = self.core.windows.get(id)?;
                    Some(
                        WindowSnapshot::from_record(
                            id,
                            record,
                            &self.core.topology,
                            focused_id == Some(id),
                            SPLIT_GAP_PX,
                        )
                        .with_icon_name(
                            self.protocols.shell_polish.icon_name(id).map(str::to_owned),
                        ),
                    )
                })
                .collect()
        } else {
            Vec::new()
        };
        let selected_index = if windows.is_empty() {
            0
        } else {
            self.core
                .switcher
                .selected_index()
                .min(windows.len().saturating_sub(1))
        };

        self.emit_ipc_event(&IpcEvent::SwitcherStateChanged {
            active,
            target_output,
            windows,
            selected_index,
        });
    }

    /// Opens the hold-`Alt` window switcher if inactive, or steps forward/backward if already open.
    pub(crate) fn switcher_step(&mut self, reverse: bool) {
        if self.core.switcher.is_active() {
            if reverse {
                let _ = self.core.switcher.step_backward();
            } else {
                let _ = self.core.switcher.step_forward();
            }
            self.broadcast_switcher_state();
            return;
        }

        let Some(target_output) = self.active_output_id() else {
            return;
        };
        let origin = self.core.windows.focused();
        if self
            .core
            .switcher
            .open_from_focus_order(
                self.core.windows.focus_order(),
                origin,
                target_output,
                reverse,
            )
            .is_some()
        {
            pointer_constraints::deactivate_active_constraint(self);
            self.broadcast_switcher_state();
        }
    }

    /// Commits the highlighted window in the active switcher, broadcasts `active: false`,
    /// and raises & focuses the chosen window.
    pub(crate) fn switcher_commit(&mut self, serial: Serial) {
        if !self.core.switcher.is_active() {
            return;
        }
        let target_output = self.switcher_target_connector();
        let chosen = self.core.switcher.commit();
        self.emit_ipc_event(&IpcEvent::SwitcherStateChanged {
            active: false,
            target_output,
            windows: Vec::new(),
            selected_index: 0,
        });
        if let Some(window_id) = chosen
            && self.core.windows.get(window_id).is_some()
        {
            self.raise_and_focus_window(window_id, serial);
        }
    }

    /// Cancels the active switcher, broadcasts `active: false`, and restores focus to the origin window.
    pub(crate) fn switcher_cancel(&mut self, serial: Serial) {
        if !self.core.switcher.is_active() {
            return;
        }
        let target_output = self.switcher_target_connector();
        let origin = self.core.switcher.cancel();
        self.emit_ipc_event(&IpcEvent::SwitcherStateChanged {
            active: false,
            target_output,
            windows: Vec::new(),
            selected_index: 0,
        });
        if let Some(window_id) = origin
            && self.core.windows.get(window_id).is_some()
        {
            self.raise_and_focus_window(window_id, serial);
        }
    }

    /// Selects and commits a specific window in the switcher (e.g. pointer click in Quickshell).
    pub(crate) fn switcher_select_and_commit(
        &mut self,
        window_id: WindowId,
        serial: Serial,
    ) -> Result<(), CompositorError> {
        if self.core.switcher.is_active() {
            if self.core.switcher.select_window(window_id).is_some() {
                self.switcher_commit(serial);
                return Ok(());
            }
            return Err(CompositorError::Ipc(format!(
                "window id {} is not in active switcher",
                window_id.to_raw()
            )));
        }

        if self.core.windows.get(window_id).is_some() {
            self.raise_and_focus_window(window_id, serial);
            Ok(())
        } else {
            Err(CompositorError::Ipc(format!(
                "unknown window id {}",
                window_id.to_raw()
            )))
        }
    }

    /// Closes the currently highlighted window in the active switcher (`q` / `Delete`) and
    /// immediately updates the switcher state broadcast.
    pub(crate) fn switcher_close_selected(&mut self) {
        let Some(selected) = self.core.switcher.selected_window() else {
            return;
        };
        let target_output = self.switcher_target_connector();
        let _ = self.close_window(selected);
        if self.core.switcher.remove_window(selected) {
            if self.core.switcher.is_active() {
                self.broadcast_switcher_state();
            } else {
                self.emit_ipc_event(&IpcEvent::SwitcherStateChanged {
                    active: false,
                    target_output,
                    windows: Vec::new(),
                    selected_index: 0,
                });
            }
        }
    }

    /// Resolves the target output connector for an interactive shell overlay.
    pub(crate) fn resolve_overlay_target_output(&self, overlay: OverlayKind) -> String {
        let preferred_role = match overlay {
            OverlayKind::ControlCenter | OverlayKind::NotificationCenter => MonitorRole::Secondary,
            OverlayKind::CommandPalette | OverlayKind::Clipboard | OverlayKind::PowerMenu => {
                MonitorRole::Primary
            }
        };
        self.core
            .topology
            .output_by_role(preferred_role)
            .or_else(|| self.core.topology.output_by_role(MonitorRole::Primary))
            .or_else(|| self.core.topology.output_by_role(MonitorRole::Secondary))
            .or_else(|| self.core.topology.iter().next())
            .map_or_else(
                || String::from("DP-1"),
                |(_, record)| record.spec.connector.clone(),
            )
    }

    /// Broadcasts an [`IpcEvent::OverlayRequested`] event for the desktop shell to toggle.
    pub(crate) fn toggle_overlay(&mut self, overlay: OverlayKind, mode: Option<String>) {
        let target_output = self.resolve_overlay_target_output(overlay);
        self.emit_ipc_event(&IpcEvent::OverlayRequested {
            overlay,
            mode,
            target_output,
        });
    }

    /// Broadcasts a gaming-guarded [`IpcEvent::OsdRequested`] event (routed to the secondary
    /// output whenever a fullscreen window is active on the primary output).
    pub(crate) fn trigger_osd(
        &mut self,
        kind: OsdKind,
        value: Option<u8>,
        muted: Option<bool>,
        label: Option<String>,
    ) {
        let target_output = resolve_osd_target_output(&self.core.topology, &self.core.windows);
        self.emit_ipc_event(&IpcEvent::OsdRequested {
            kind,
            value,
            muted,
            label,
            target_output,
        });
    }

    /// Convenience wrapper for tests evaluating drag-snap without top-edge suppression.
    #[cfg(test)]
    pub(crate) fn update_drag_snap(&mut self, output_id: OutputId, cursor_global: LogicalPoint) {
        self.update_drag_snap_with_options(output_id, cursor_global, false);
    }

    /// Evaluates live edge-snapping and the top-center Snap Layouts pill for `cursor_global`
    /// on `output_id`, optionally suppressing top-edge `Maximize` and the top-center pill while
    /// a drag that *started* inside the top band has not yet exited it (preventing accidental
    /// re-maximize or pill flash when dragging a maximized or top-aligned window down).
    pub(crate) fn update_drag_snap_with_options(
        &mut self,
        output_id: OutputId,
        cursor_global: LogicalPoint,
        suppress_top_snap: bool,
    ) {
        let Some(output_record) = self.core.topology.get(output_id) else {
            return;
        };
        let pill_was_visible = !suppress_top_snap
            && self.drag_snap.active
            && self.drag_snap.target_output == Some(output_id)
            && self.drag_snap.pill_visible;
        let mut eval = evaluate_drag_snap_on_output(cursor_global, output_record, pill_was_visible);
        if suppress_top_snap {
            eval.pill_visible = false;
            if matches!(eval.hovered_zone, Some(SnapDropZone::Maximize)) {
                eval.hovered_zone = None;
                eval.preview_rect = None;
            }
        }

        let changed = !self.drag_snap.active
            || self.drag_snap.target_output != Some(output_id)
            || self.drag_snap.pill_visible != eval.pill_visible
            || self.drag_snap.hovered_zone != eval.hovered_zone;

        self.drag_snap = DragSnapState {
            active: true,
            target_output: Some(output_id),
            pill_visible: eval.pill_visible,
            hovered_zone: eval.hovered_zone,
            preview_rect: eval.preview_rect,
            pill_rect: eval.pill_rect,
        };

        if changed {
            let target_output = output_record.spec.connector.clone();
            self.emit_ipc_event(&IpcEvent::DragSnapChanged {
                active: true,
                target_output,
                pill_visible: eval.pill_visible,
                hovered_zone: eval.hovered_zone,
                preview_rect: eval.preview_rect,
                pill_rect: eval.pill_rect,
            });
        }
    }

    /// Ends the active drag-snap session, broadcasts [`IpcEvent::DragSnapChanged`] with
    /// `active: false`, and returns the committed `(output_id, drop_zone)` if one was hovered.
    pub(crate) fn finish_drag_snap(&mut self) -> Option<(OutputId, SnapDropZone)> {
        if !self.drag_snap.active {
            return None;
        }
        let prev = self.drag_snap;
        self.drag_snap = DragSnapState::default();

        let target_output = prev
            .target_output
            .and_then(|id| self.core.topology.get(id))
            .map_or_else(
                || self.active_output_connector(),
                |record| record.spec.connector.clone(),
            );

        self.emit_ipc_event(&IpcEvent::DragSnapChanged {
            active: false,
            target_output,
            pill_visible: false,
            hovered_zone: None,
            preview_rect: None,
            pill_rect: prev.pill_rect,
        });

        prev.target_output.zip(prev.hovered_zone)
    }

    /// Resolves the path to `configs/scripts/gwm-screenshot.sh` relative to `self.config_path`
    /// when possible, falling back to the repo-relative script path.
    fn screenshot_script_path(&self) -> String {
        if let Some(configs_dir) = self.config_path.parent().and_then(std::path::Path::parent) {
            let candidate = configs_dir.join("scripts").join("gwm-screenshot.sh");
            if candidate.exists() {
                return candidate.to_string_lossy().into_owned();
            }
        }
        String::from("configs/scripts/gwm-screenshot.sh")
    }

    /// Flushes any deferred interactive resize configure whose window lives on `output_id`
    /// (or unconditionally when `output_id` is `None`), keeping interactive resize configures
    /// synchronized with output refresh rather than spamming at 1000 Hz pointer rate.
    pub(crate) fn flush_pending_resize_configure(&mut self, output_id: Option<OutputId>) {
        let Some((window_id, rect)) = self.pending_resize_configure else {
            return;
        };
        if let Some(target_output) = output_id {
            let on_target = self
                .core
                .windows
                .get(window_id)
                .is_some_and(|rec| rec.output == target_output);
            if !on_target {
                return;
            }
        }
        self.pending_resize_configure = None;
        if self.core.windows.get(window_id).is_some() {
            self.apply_window_rect(window_id, rect, WindowMode::Floating(rect));
        }
    }

    /// Synchronizes a window's Smithay [`Space`] position and `xdg_toplevel` / `X11Surface`
    /// configure state to match outer `rect` and `mode` (accounting for any 32px SSD titlebar).
    pub(crate) fn apply_window_rect(
        &mut self,
        window_id: WindowId,
        rect: LogicalRect,
        mode: WindowMode,
    ) {
        let Some(window) = self.desktop.windows.get(window_id).cloned() else {
            return;
        };

        let has_ssd = self.window_has_ssd(window_id);
        let (min_size, _) = window_min_max_sizes(&window);
        let clamped_outer = enforce_min_outer_rect(rect, min_size, has_ssd, mode);
        let effective_mode = match mode {
            WindowMode::Floating(_) => WindowMode::Floating(clamped_outer),
            other => other,
        };
        if clamped_outer != rect
            && matches!(mode, WindowMode::Floating(_))
            && let Some(record) = self.core.windows.get_mut(window_id)
        {
            record.floating_rect = clamped_outer;
            record.mode = effective_mode;
        }

        let layout = SsdLayout::compute(clamped_outer, has_ssd, effective_mode);
        let content_rect = layout.content_rect;
        let configured_content =
            clamp_content_size_to_min(LogicalSize::new(content_rect.w, content_rect.h), min_size);

        self.mark_window_outputs_dirty(window_id);
        if !self.is_window_minimized(window_id) {
            self.desktop
                .space
                .map_element(window.clone(), (content_rect.x, content_rect.y), false);
        }
        self.mark_rect_outputs_dirty(smithay::utils::Rectangle::new(
            (clamped_outer.x, clamped_outer.y).into(),
            (clamped_outer.w.max(1), clamped_outer.h.max(1)).into(),
        ));
        self.mark_window_outputs_dirty(window_id);

        let configure_bounds = self
            .core
            .windows
            .get(window_id)
            .and_then(|record| self.core.topology.get(record.output))
            .map(|out| {
                let base = if matches!(effective_mode, WindowMode::Fullscreen { .. }) {
                    out.spec.logical_bounds
                } else {
                    out.usable_bounds
                };
                LogicalRect::new(
                    base.x,
                    base.y,
                    base.w,
                    base.h.saturating_sub(layout.titlebar_height()).max(1),
                )
            });

        input_ext::sync_window_fractional_scale(self, window_id);

        let is_focused = self.core.windows.focused() == Some(window_id);
        let is_suspended = self.is_window_suspended(window_id);
        if let Some(toplevel) = window.toplevel() {
            toplevel.with_pending_state(|state| {
                state.size =
                    Some((configured_content.w.max(1), configured_content.h.max(1)).into());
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
                    matches!(effective_mode, WindowMode::Maximized),
                );
                set_xdg_state(
                    &mut state.states,
                    xdg_toplevel::State::Fullscreen,
                    matches!(effective_mode, WindowMode::Fullscreen { .. }),
                );
                apply_tiled_states(&mut state.states, effective_mode);
                set_xdg_state(
                    &mut state.states,
                    xdg_toplevel::State::Suspended,
                    is_suspended,
                );
            });
            if toplevel.is_initial_configure_sent() {
                toplevel.send_configure();
            }
        } else if let Some(x11) = window.x11_surface() {
            let x11_rect = LogicalRect::new(
                content_rect.x,
                content_rect.y,
                configured_content.w,
                configured_content.h,
            );
            xwayland::configure_x11_window(x11, x11_rect, effective_mode, is_focused);
        }
    }

    /// Returns `true` when `window_id` is currently 100% covered by opaque higher-Z window(s)
    /// on the same output (automatically computed by [`Self::recompute_window_occlusion`]).
    #[must_use]
    pub(crate) fn is_window_occluded(&self, window_id: WindowId) -> bool {
        self.occluded_windows
            .get(window_id)
            .copied()
            .unwrap_or(false)
    }

    /// Returns `true` when `window_id` should carry `xdg_toplevel::State::Suspended` (minimized,
    /// owned by a DPMS-parked output, or 100% occluded behind opaque higher-Z windows).
    #[must_use]
    pub(crate) fn is_window_suspended(&self, window_id: WindowId) -> bool {
        let Some(record) = self.core.windows.get(window_id) else {
            return false;
        };
        let presence = self
            .core
            .topology
            .get(record.output)
            .map_or(OutputPresence::Active, |out| out.presence);
        should_suspend_toplevel(record.minimized, presence) || self.is_window_occluded(window_id)
    }

    /// Walks mapped windows front-to-back per output to determine which windows are 100% covered
    /// by opaque higher-Z windows, syncing `xdg_toplevel::State::Suspended` on transitions and
    /// dirtying outputs when a previously occluded window becomes visible again.
    ///
    /// Never occludes windows that are actively dragged, animating, holding mapped popups, or
    /// being captured by `ext-image-copy-capture-v1`, and never treats non-opaque surfaces (e.g.
    /// translucent terminals) as occluders.
    pub(crate) fn recompute_window_occlusion(&mut self) {
        let mut occluders: SecondaryMap<OutputId, Vec<smithay::utils::Rectangle<i32, Logical>>> =
            SecondaryMap::new();
        let mut computed: Vec<(WindowId, OutputId, bool)> =
            Vec::with_capacity(self.desktop.windows.len());

        // `space.elements()` is bottom-to-top, so `.rev()` yields front-to-back order.
        for window in self.desktop.space.elements().rev() {
            let Some(window_id) = Self::window_id_of(window) else {
                continue;
            };
            let Some(record) = self.core.windows.get(window_id) else {
                continue;
            };
            let owner_output = record.output;
            if record.minimized {
                computed.push((window_id, owner_output, false));
                continue;
            }
            let Some(outer_rect) = self.window_outer_rect(window_id) else {
                computed.push((window_id, owner_output, false));
                continue;
            };

            let has_popups = window.toplevel().is_some_and(|tl| {
                PopupManager::popups_for_surface(tl.wl_surface())
                    .next()
                    .is_some()
            });
            let protected = self.active_drag_window == Some(window_id)
                || self.animations.is_animating(window_id)
                || self
                    .protocols
                    .image_copy_capture
                    .has_active_session_for_window(window_id)
                || has_popups;

            let outer_smithay = smithay::utils::Rectangle::<i32, Logical>::new(
                (outer_rect.x, outer_rect.y).into(),
                (outer_rect.w.max(1), outer_rect.h.max(1)).into(),
            );
            let is_occluded = !protected
                && occluders
                    .get(owner_output)
                    .is_some_and(|rects| rect_fully_covered_by_occluders(outer_smithay, rects));
            computed.push((window_id, owner_output, is_occluded));

            if !is_occluded
                && self.active_drag_window != Some(window_id)
                && !self.animations.is_animating(window_id)
                && let Some(opaque_rect) =
                    self.window_opaque_occluder_rect(window, window_id, outer_rect, record.mode)
            {
                if !occluders.contains_key(owner_output) {
                    occluders.insert(owner_output, Vec::with_capacity(4));
                }
                if let Some(list) = occluders.get_mut(owner_output) {
                    list.push(opaque_rect);
                }
            }
        }

        for (window_id, owner_output, now_occluded) in computed {
            let was_occluded = self
                .occluded_windows
                .get(window_id)
                .copied()
                .unwrap_or(false);
            if was_occluded != now_occluded {
                self.occluded_windows.insert(window_id, now_occluded);
                self.sync_window_suspended_state(window_id);
                if was_occluded && !now_occluded {
                    // Window just became visible again: ensure its output repaints & wakes it.
                    self.mark_output_dirty(owner_output);
                }
            }
        }
    }

    /// Returns the conservative guaranteed-opaque global logical rectangle of `window` if its
    /// committed surface is fully opaque across its content bounds (excluding rounded corners).
    fn window_opaque_occluder_rect(
        &self,
        window: &Window,
        window_id: WindowId,
        outer_rect: LogicalRect,
        mode: WindowMode,
    ) -> Option<smithay::utils::Rectangle<i32, Logical>> {
        let root = xwayland::window_wl_surface(window)?;
        if !frame_pacing::surface_tree_is_opaque_alpha(&root) {
            return None;
        }
        let has_ssd = self.window_has_ssd(window_id);
        let layout = SsdLayout::compute(outer_rect, has_ssd, mode);
        let content_rect = layout.content_rect;
        if content_rect.w <= 0 || content_rect.h <= 0 {
            return None;
        }
        let win_geo = window.geometry();
        let content_local = smithay::utils::Rectangle::<i32, Logical>::new(
            win_geo.loc,
            (content_rect.w, content_rect.h).into(),
        );
        let surface_is_opaque = with_states(&root, |states| {
            let Some(data) = states.data_map.get::<RendererSurfaceStateUserData>() else {
                return false;
            };
            let Ok(guard) = data.lock() else {
                return false;
            };
            let Some(opaque_rects) = guard.opaque_regions() else {
                return false;
            };
            rect_fully_covered_by_occluders(content_local, opaque_rects)
        });
        if !surface_is_opaque {
            return None;
        }

        // For maximized/fullscreen windows (`corner_radius == 0`), the full `outer_rect`
        // (including any opaque Obsidian SSD titlebar) is guaranteed opaque. For rounded
        // floating/snapped windows, shrink vertically by `corner_radius` so transparent
        // anti-aliased corner pixels never falsely occlude underlying windows.
        let r = layout.corner_radius.max(0);
        let h = outer_rect.h.saturating_sub(r.saturating_mul(2));
        if h <= 0 || outer_rect.w <= 0 {
            return None;
        }
        Some(smithay::utils::Rectangle::new(
            (outer_rect.x, outer_rect.y + r).into(),
            (outer_rect.w, h).into(),
        ))
    }

    /// Synchronizes `xdg_toplevel::State::Suspended` on `window_id` and sends a pending configure
    /// when the state actually changed.
    pub(crate) fn sync_window_suspended_state(&self, window_id: WindowId) {
        let is_suspended = self.is_window_suspended(window_id);
        let Some(window) = self.desktop.windows.get(window_id) else {
            return;
        };
        let Some(toplevel) = window.toplevel() else {
            return;
        };
        let changed = toplevel.with_pending_state(|state| {
            if is_suspended {
                state.states.set(xdg_toplevel::State::Suspended)
            } else {
                state.states.unset(xdg_toplevel::State::Suspended)
            }
        });
        if changed && toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }

    /// Synchronizes `xdg_toplevel::State::Suspended` for all windows owned by `output_id`
    /// (called when an output transitions into or out of [`OutputPresence::DpmsParked`]).
    pub(crate) fn sync_output_windows_suspended_state(&self, output_id: OutputId) {
        let window_ids: Vec<WindowId> = self
            .core
            .windows
            .iter()
            .filter_map(|(id, record)| (record.output == output_id).then_some(id))
            .collect();
        for window_id in window_ids {
            self.sync_window_suspended_state(window_id);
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
        let prev_rect = self.window_outer_rect(window_id);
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
        if let (Some(from_rect), Some(to_rect)) =
            (prev_rect, self.window_target_outer_rect(window_id))
        {
            self.animations.start_geometry(
                window_id,
                output_id,
                from_rect,
                to_rect,
                Instant::now(),
            );
        }
        if matches!(current_mode, WindowMode::Fullscreen { .. }) {
            self.notify_window_color_feedback_changed(window_id);
        }
        self.record_window_memory(window_id);
        if let Some(snap) = self.window_snapshot(window_id) {
            self.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
        }
    }

    /// Explicitly sets maximized state in response to `xdg_toplevel` requests.
    pub(crate) fn set_maximized(&mut self, window_id: WindowId, maximized: bool) {
        let Some((output_id, was_maximized, was_fullscreen)) =
            self.core.windows.get(window_id).map(|r| {
                (
                    r.output,
                    matches!(r.mode, WindowMode::Maximized),
                    matches!(r.mode, WindowMode::Fullscreen { .. }),
                )
            })
        else {
            return;
        };
        let prev_rect = self.window_outer_rect(window_id);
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
        if (maximized != was_maximized || was_fullscreen)
            && let (Some(from_rect), Some(to_rect)) =
                (prev_rect, self.window_target_outer_rect(window_id))
        {
            self.animations.start_geometry(
                window_id,
                output_id,
                from_rect,
                to_rect,
                Instant::now(),
            );
        }
        if was_fullscreen {
            self.notify_window_color_feedback_changed(window_id);
        }
        self.record_window_memory(window_id);
        if let Some(snap) = self.window_snapshot(window_id) {
            self.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
        }
    }

    /// Notifies `wp_color_management_surface_feedback_v1` objects in `window_id`'s surface tree
    /// that their preferred image description may have changed (e.g. entering/exiting fullscreen
    /// on `DP-1` or moving a fullscreen window between outputs).
    pub(crate) fn notify_window_color_feedback_changed(&mut self, window_id: WindowId) {
        if let Some(win) = self.desktop.windows.get(window_id)
            && let Some(root) = xwayland::window_wl_surface(win)
        {
            self.protocols
                .color_management
                .notify_surface_tree_feedback_changed(&root);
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

        let Some((output_id, app_id)) = self
            .core
            .windows
            .get(window_id)
            .map(|r| (r.output, r.app_id.clone()))
        else {
            return;
        };
        let content_type = self
            .desktop
            .windows
            .get(window_id)
            .map_or(
                smithay::reexports::wayland_protocols::wp::content_type::v1::server::wp_content_type_v1::Type::None,
                frame_pacing::window_content_type,
            );
        let vrr_eligible = self.is_fullscreen_vrr_eligible_with_content_type(
            output_id,
            app_id.as_deref(),
            content_type,
        );
        let usable = self
            .core
            .topology
            .get(output_id)
            .map(|out| out.usable_bounds);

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
        if fullscreen {
            self.animations.cancel(window_id);
        }
        self.sync_window_to_space(window_id);
        self.notify_window_color_feedback_changed(window_id);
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

    /// Applies a [`SnapPreset`] to `window_id`.
    pub(crate) fn snap_window(
        &mut self,
        window_id: WindowId,
        preset: SnapPreset,
    ) -> Result<(), CompositorError> {
        let prev_rect = self.window_outer_rect(window_id);
        let Some(record) = self.core.windows.get_mut(window_id) else {
            return Err(CompositorError::Ipc(format!(
                "unknown window id {}",
                window_id.to_raw()
            )));
        };
        let output_id = record.output;
        let was_fullscreen = matches!(record.mode, WindowMode::Fullscreen { .. });
        record.mode = match preset {
            SnapPreset::Maximize => WindowMode::Maximized,
            other => WindowMode::Snapped(other),
        };
        self.sync_window_to_space(window_id);
        if let (Some(from_rect), Some(to_rect)) =
            (prev_rect, self.window_target_outer_rect(window_id))
        {
            self.animations.start_geometry(
                window_id,
                output_id,
                from_rect,
                to_rect,
                Instant::now(),
            );
        }
        if was_fullscreen {
            self.notify_window_color_feedback_changed(window_id);
        }
        self.record_window_memory(window_id);
        if let Some(snap) = self.window_snapshot(window_id) {
            self.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
        }
        Ok(())
    }

    /// Applies a [`SnapPreset`] to the currently focused window.
    pub(crate) fn snap_focused_window(&mut self, preset: SnapPreset) {
        if let Some(window_id) = self.core.windows.focused() {
            let _ = self.snap_window(window_id, preset);
        }
    }

    /// Moves `window_id` to the specified [`MonitorTarget`] with proportional rescaling.
    pub(crate) fn move_window_to_output(
        &mut self,
        window_id: WindowId,
        target: MonitorTarget,
    ) -> Result<(), CompositorError> {
        let Some(current_output) = self.core.windows.get(window_id).map(|r| r.output) else {
            return Err(CompositorError::Ipc(format!(
                "unknown window id {}",
                window_id.to_raw()
            )));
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

        let prev_rect = self.window_outer_rect(window_id);
        self.core
            .windows
            .move_to_output(window_id, target_output, &self.core.topology)?;
        let _ = self.refresh_window_vrr_eligibility(window_id);
        pointer_constraints::deactivate_active_constraint(self);
        self.mark_output_dirty(current_output);
        self.mark_output_dirty(target_output);
        self.sync_window_to_space(window_id);
        let is_fullscreen = self
            .core
            .windows
            .get(window_id)
            .is_some_and(|r| matches!(r.mode, WindowMode::Fullscreen { .. }));
        if !is_fullscreen && target_output != current_output {
            self.animations
                .start_open(window_id, target_output, Instant::now());
        } else if !is_fullscreen
            && let (Some(from_rect), Some(to_rect)) =
                (prev_rect, self.window_target_outer_rect(window_id))
        {
            self.animations.start_geometry(
                window_id,
                target_output,
                from_rect,
                to_rect,
                Instant::now(),
            );
        }
        if is_fullscreen {
            self.notify_window_color_feedback_changed(window_id);
        }
        self.record_window_memory(window_id);
        if let Some(snap) = self.window_snapshot(window_id) {
            self.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
        }
        Ok(())
    }

    /// Moves the focused window to the specified [`MonitorTarget`] with proportional rescaling.
    pub(crate) fn move_focused_to_output(
        &mut self,
        target: MonitorTarget,
    ) -> Result<(), CompositorError> {
        let Some(window_id) = self.core.windows.focused() else {
            return Err(CompositorError::Ipc(String::from("no focused window")));
        };
        self.move_window_to_output(window_id, target)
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
        let _ = self.refresh_all_vrr_eligibility();
        pointer_constraints::deactivate_active_constraint(self);

        let window_ids: Vec<WindowId> = self.core.windows.iter().map(|(id, _)| id).collect();
        let now = Instant::now();
        for &window_id in &window_ids {
            self.sync_window_to_space(window_id);
            if let Some(record) = self.core.windows.get(window_id) {
                if matches!(record.mode, WindowMode::Fullscreen { .. }) {
                    self.notify_window_color_feedback_changed(window_id);
                } else if !record.minimized && !self.is_window_occluded(window_id) {
                    self.animations.start_open(window_id, record.output, now);
                }
            }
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
        let mut reloaded = config::reload_config(&self.config_path)?;
        reloaded.vrr.mode = memory::load_vrr_mode(&self.vrr_state_path, reloaded.vrr.mode);
        let next_shaders = memory::load_shader_state(
            &self.shader_state_path,
            ShaderState::from_config(&reloaded.shaders),
        );
        let shaders_changed = self.shader_state != next_shaders;
        let vrr_changed = self.config.vrr != reloaded.vrr;
        let hdr_changed = self.config.hdr != reloaded.hdr;
        self.config = reloaded;
        self.shader_state = next_shaders;
        self.config_generation = self.config_generation.wrapping_add(1);
        let vrr_changed_windows = self.refresh_all_vrr_eligibility();
        self.apply_keyboard_config();
        xwayland::sync_wm_desktop_state(self);
        self.mark_all_outputs_dirty();
        self.emit_ipc_event(&IpcEvent::ConfigReloaded);
        for window_id in vrr_changed_windows {
            if let Some(snap) = self.window_snapshot(window_id) {
                self.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
            }
        }
        if shaders_changed {
            let snap = self.effective_shader_state();
            self.emit_ipc_event(&IpcEvent::ShaderStateChanged { shaders: snap });
        }
        if vrr_changed {
            let vrr = self.effective_vrr_state();
            self.emit_ipc_event(&IpcEvent::VrrStateChanged { vrr });
        }
        if hdr_changed {
            self.hdr_render_generation = self.hdr_render_generation.wrapping_add(1);
            if let Some((primary_id, _)) = self.core.topology.output_by_role(MonitorRole::Primary) {
                self.protocols
                    .color_management
                    .notify_output_image_description_changed(primary_id);
            }
            self.protocols
                .color_management
                .notify_all_surface_feedback_changed();
            let hdr = self.effective_hdr_state();
            self.emit_ipc_event(&IpcEvent::HdrStateChanged { hdr });
        }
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
            KeyAction::SwitcherNext => self.switcher_step(false),
            KeyAction::SwitcherPrev => self.switcher_step(true),
            KeyAction::ToggleOverlay { overlay, mode } => {
                self.toggle_overlay(*overlay, mode.clone());
            }
            KeyAction::AudioRaise => {
                self.spawn_shell_command("wpctl set-volume -l 1.5 @DEFAULT_AUDIO_SINK@ 5%+");
                self.trigger_osd(OsdKind::Volume, None, None, None);
            }
            KeyAction::AudioLower => {
                self.spawn_shell_command("wpctl set-volume @DEFAULT_AUDIO_SINK@ 5%-");
                self.trigger_osd(OsdKind::Volume, None, None, None);
            }
            KeyAction::AudioMute => {
                self.spawn_shell_command("wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle");
                self.trigger_osd(OsdKind::Mute, None, None, None);
            }
            KeyAction::MediaPlayPause => {
                self.spawn_shell_command("playerctl play-pause");
                self.trigger_osd(
                    OsdKind::Media,
                    None,
                    None,
                    Some(String::from("Play / Pause")),
                );
            }
            KeyAction::MediaNext => {
                self.spawn_shell_command("playerctl next");
                self.trigger_osd(OsdKind::Media, None, None, Some(String::from("Next Track")));
            }
            KeyAction::MediaPrev => {
                self.spawn_shell_command("playerctl previous");
                self.trigger_osd(
                    OsdKind::Media,
                    None,
                    None,
                    Some(String::from("Previous Track")),
                );
            }
            KeyAction::ScreenshotRegion => {
                let script = self.screenshot_script_path();
                self.spawn_shell_command(&format!("'{script}' region"));
            }
            KeyAction::ScreenshotOutput => {
                let script = self.screenshot_script_path();
                let connector = self.active_output_connector();
                self.spawn_shell_command(&format!("'{script}' output '{connector}'"));
            }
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
            KeyAction::LockScreen => {
                self.trigger_manual_lock_screen();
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
        let icon_name = self
            .protocols
            .shell_polish
            .icon_name(window_id)
            .map(str::to_owned);
        Some(
            WindowSnapshot::from_record(
                window_id,
                record,
                &self.core.topology,
                focused,
                SPLIT_GAP_PX,
            )
            .with_icon_name(icon_name),
        )
    }

    /// Builds snapshots of all configured outputs.
    pub(crate) fn output_snapshots(&self) -> Vec<OutputSnapshot> {
        self.core
            .topology
            .iter()
            .map(|(id, record)| {
                let telemetry = self.output_telemetry.get(id).copied().unwrap_or_default();
                OutputSnapshot::from_record(id, record)
                    .with_telemetry(telemetry.direct_scanout_active, telemetry.vrr_active)
                    .with_hdr_active(telemetry.hdr_active)
            })
            .collect()
    }

    /// Builds snapshots of all managed windows.
    pub(crate) fn window_snapshots(&self) -> Vec<WindowSnapshot> {
        let focused_id = self.core.windows.focused();
        self.core
            .windows
            .iter()
            .map(|(id, record)| {
                let icon_name = self.protocols.shell_polish.icon_name(id).map(str::to_owned);
                WindowSnapshot::from_record(
                    id,
                    record,
                    &self.core.topology,
                    focused_id == Some(id),
                    SPLIT_GAP_PX,
                )
                .with_icon_name(icon_name)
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
            has_fullscreen_on_primary: self
                .core
                .windows
                .has_fullscreen_on_primary(&self.core.topology),
            shaders: self.effective_shader_state(),
            vrr_mode: self.config.vrr.mode,
            hdr_mode: self.config.hdr.mode,
        }
    }

    /// Broadcasts an [`IpcEvent`] to all subscribed IPC clients without blocking.
    pub(crate) fn emit_ipc_event(&mut self, event: &IpcEvent) {
        if let IpcEvent::WindowOpened { window } | IpcEvent::WindowChanged { window } = event {
            shell_polish::sync_foreign_toplevel(self, WindowId::from_raw(window.id));
        }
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
            IpcRequest::ToggleOverlay { overlay, mode } => {
                self.toggle_overlay(overlay, mode);
                (IpcResponse::Ok, false)
            }
            IpcRequest::TriggerOsd {
                kind,
                value,
                muted,
                label,
            } => {
                self.trigger_osd(kind, value, muted, label);
                (IpcResponse::Ok, false)
            }
            IpcRequest::GetShaderState => (
                IpcResponse::ShaderState {
                    shaders: self.effective_shader_state(),
                },
                false,
            ),
            IpcRequest::SetShaderState { patch } => {
                let changed = self.shader_state.apply_patch(&patch);
                let shaders = self.effective_shader_state();
                if (changed || !self.shader_state_path.exists())
                    && let Err(err) = memory::write_shader_state_atomic(
                        &self.shader_state_path,
                        &self.shader_state,
                    )
                {
                    warn!(
                        path = %self.shader_state_path.display(),
                        %err,
                        "failed to persist shader state"
                    );
                }
                if changed {
                    self.mark_all_outputs_dirty();
                    self.emit_ipc_event(&IpcEvent::ShaderStateChanged { shaders });
                }
                (IpcResponse::ShaderState { shaders }, changed)
            }
            IpcRequest::GetVrrState => (
                IpcResponse::VrrState {
                    vrr: self.effective_vrr_state(),
                },
                false,
            ),
            IpcRequest::SetVrrMode { mode } => self.handle_ipc_set_vrr_mode(mode),
            IpcRequest::GetHdrState => (
                IpcResponse::HdrState {
                    hdr: self.effective_hdr_state(),
                },
                false,
            ),
            IpcRequest::SetHdrState { patch } => self.handle_ipc_set_hdr_state(patch),
            IpcRequest::SetDpms { action, target } => {
                self.request_dpms(action, target);
                (IpcResponse::Ok, self.backend_kind == BackendKind::Udev)
            }
            IpcRequest::LockScreen => {
                self.trigger_manual_lock_screen();
                (IpcResponse::Ok, false)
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

    fn handle_ipc_set_vrr_mode(&mut self, mode: gwm_core::VrrMode) -> (IpcResponse, bool) {
        let changed = self.config.vrr.mode != mode;
        if changed {
            self.config.vrr.mode = mode;
        }
        if (changed || !self.vrr_state_path.exists())
            && let Err(err) = memory::write_vrr_mode_atomic(&self.vrr_state_path, mode)
        {
            warn!(
                path = %self.vrr_state_path.display(),
                %err,
                "failed to persist VRR mode"
            );
        }
        if changed {
            let changed_windows = self.refresh_all_vrr_eligibility();
            for window_id in changed_windows {
                if let Some(snap) = self.window_snapshot(window_id) {
                    self.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
                }
            }
            if let Some((primary_id, _)) = self.core.topology.output_by_role(MonitorRole::Primary) {
                self.mark_output_dirty(primary_id);
            }
            let vrr = self.effective_vrr_state();
            self.emit_ipc_event(&IpcEvent::VrrStateChanged { vrr: vrr.clone() });
            (IpcResponse::VrrState { vrr }, true)
        } else {
            (
                IpcResponse::VrrState {
                    vrr: self.effective_vrr_state(),
                },
                false,
            )
        }
    }

    fn handle_ipc_set_hdr_state(&mut self, patch: HdrPatch) -> (IpcResponse, bool) {
        let mut changed = false;
        let mut output_desc_changed = false;
        if let Some(mode) = patch.mode
            && self.config.hdr.mode != mode
        {
            self.config.hdr.mode = mode;
            changed = true;
            output_desc_changed = true;
        }
        if let Some(nits) = patch.sdr_white_nits {
            let clamped = nits.clamp(
                gwm_core::MIN_HDR_SDR_WHITE_NITS,
                gwm_core::MAX_HDR_SDR_WHITE_NITS,
            );
            if self.config.hdr.sdr_white_nits != clamped {
                self.config.hdr.sdr_white_nits = clamped;
                changed = true;
                output_desc_changed = true;
            }
        }
        if changed {
            self.hdr_render_generation = self.hdr_render_generation.wrapping_add(1);
            if let Some((primary_id, _)) = self.core.topology.output_by_role(MonitorRole::Primary) {
                self.mark_output_dirty(primary_id);
                if output_desc_changed {
                    self.protocols
                        .color_management
                        .notify_output_image_description_changed(primary_id);
                }
            }
            if output_desc_changed {
                self.protocols
                    .color_management
                    .notify_all_surface_feedback_changed();
            }
            let hdr = self.effective_hdr_state();
            self.emit_ipc_event(&IpcEvent::HdrStateChanged { hdr });
            (IpcResponse::HdrState { hdr }, true)
        } else {
            (
                IpcResponse::HdrState {
                    hdr: self.effective_hdr_state(),
                },
                false,
            )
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
            IpcRequest::MinimizeWindow { window_id } => {
                let id = WindowId::from_raw(window_id);
                let serial = SERIAL_COUNTER.next_serial();
                if self.minimize_window(id, serial) {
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
            IpcRequest::ToggleMaximizeWindow { window_id } => {
                let id = WindowId::from_raw(window_id);
                if self.core.windows.get(id).is_some() {
                    self.toggle_maximize(id);
                    (IpcResponse::Ok, true)
                } else {
                    (ipc_error(format!("unknown window id {window_id}")), false)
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
            IpcRequest::SwitcherSelect { window_id } => {
                let id = WindowId::from_raw(window_id);
                let serial = SERIAL_COUNTER.next_serial();
                ipc_unit_result(self.switcher_select_and_commit(id, serial))
            }
            IpcRequest::SwitcherCancel => {
                let was_active = self.core.switcher.is_active();
                let serial = SERIAL_COUNTER.next_serial();
                self.switcher_cancel(serial);
                (IpcResponse::Ok, was_active)
            }
            IpcRequest::MoveFocusedToOutput { target } => {
                ipc_unit_result(self.move_focused_to_output(target))
            }
            IpcRequest::MoveWindowToOutput { window_id, target } => {
                ipc_unit_result(self.move_window_to_output(WindowId::from_raw(window_id), target))
            }
            IpcRequest::SnapWindow { window_id, preset } => {
                ipc_unit_result(self.snap_window(WindowId::from_raw(window_id), preset))
            }
            _ => (ipc_error("unsupported IPC window request"), false),
        }
    }

    /// Refreshes [`Space`], cleans up dead windows, flushes IPC subscribers, and reaps exited children.
    pub(crate) fn cleanup_dead_windows(&mut self) {
        self.desktop.space.refresh();
        self.protocols.popups.cleanup();
        companion::cleanup_dead_idle_inhibitors(self);
        session_lock::cleanup_dead_lock_surfaces(self);
        xwayland::cleanup_dead_override_redirect(self);
        xwayland_grab::cleanup_dead_grab(self);
        let had_cursor_surface = self.cursor.active_surface().is_some();
        self.cursor.refresh();
        let dnd_icon_died = self.refresh_dnd_icon();
        if (had_cursor_surface && self.cursor.active_surface().is_none()) || dnd_icon_died {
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

    /// Inserts a Wayland client accepted through a `wp_security_context_v1` sandbox listener,
    /// tagging its [`ClientState`] with `context` so privileged globals are hidden from it.
    pub(crate) fn accept_sandboxed_client(
        &mut self,
        stream: std::os::unix::net::UnixStream,
        context: SecurityContext,
    ) {
        debug!(
            sandbox_engine = ?context.sandbox_engine,
            app_id = ?context.app_id,
            instance_id = ?context.instance_id,
            "accepting sandboxed wp_security_context_v1 wayland client"
        );
        if let Err(err) = self.display_handle.insert_client(
            stream,
            Arc::new(ClientState::with_security_context(context)),
        ) {
            warn!(?err, "failed to insert sandboxed wayland client");
        }
    }
}

/// Resolves `(should_focus, mark_urgent)` when a pending `xdg_toplevel` completes its initial map.
#[must_use]
const fn resolve_initial_focus_and_urgency(
    pending_activation: PendingActivation,
    start_minimized: bool,
    focus_blocked: bool,
) -> (bool, bool) {
    match pending_activation {
        PendingActivation::None => (!start_minimized && !focus_blocked, false),
        PendingActivation::Focus => {
            if !start_minimized && !focus_blocked {
                (true, false)
            } else {
                (false, true)
            }
        }
        PendingActivation::Urgent => (false, true),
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
    modal: bool,
    min_size: Size<i32, Logical>,
    max_size: Size<i32, Logical>,
}

fn read_toplevel_attrs(surface: &WlSurface) -> ToplevelAttrs {
    with_states(surface, |states| {
        let (app_id, title, parent, modal) = states
            .data_map
            .get::<XdgToplevelSurfaceData>()
            .and_then(|data| {
                let guard = data.lock().ok()?;
                Some((
                    guard.app_id.clone(),
                    guard.title.clone(),
                    guard.parent.clone(),
                    guard.modal,
                ))
            })
            .unwrap_or((None, None, None, false));

        let cached = *states.cached_state.get::<SurfaceCachedState>().current();
        ToplevelAttrs {
            app_id,
            title,
            parent,
            modal,
            min_size: cached.min_size,
            max_size: cached.max_size,
        }
    })
}

/// Full `xdg_toplevel` v5+ `wm_capabilities` advertised to every Wayland client so modern
/// GTK4/libadwaita, Electron, and Chromium CSD titlebars always enable Minimize, Maximize,
/// Fullscreen, and `WindowMenu` controls.
pub(crate) const TOPLEVEL_WM_CAPABILITIES: [xdg_toplevel::WmCapabilities; 4] = [
    xdg_toplevel::WmCapabilities::WindowMenu,
    xdg_toplevel::WmCapabilities::Maximize,
    xdg_toplevel::WmCapabilities::Fullscreen,
    xdg_toplevel::WmCapabilities::Minimize,
];

fn apply_toplevel_wm_capabilities(capabilities: &mut WmCapabilitySet) {
    capabilities.replace(TOPLEVEL_WM_CAPABILITIES);
}

/// Reads the committed `(min_size, max_size)` hints of a Wayland `xdg_toplevel` or `X11Surface`.
///
/// Unconstrained axes are returned as `0`.
pub(crate) fn window_min_max_sizes(window: &Window) -> (LogicalSize, LogicalSize) {
    if let Some(toplevel) = window.toplevel() {
        let cached = with_states(toplevel.wl_surface(), |states| {
            *states.cached_state.get::<SurfaceCachedState>().current()
        });
        return (
            LogicalSize::new(cached.min_size.w.max(0), cached.min_size.h.max(0)),
            LogicalSize::new(cached.max_size.w.max(0), cached.max_size.h.max(0)),
        );
    }
    if let Some(x11) = window.x11_surface() {
        let min = x11.min_size().map_or(LogicalSize::new(0, 0), |s| {
            LogicalSize::new(s.w.max(0), s.h.max(0))
        });
        let max = x11.max_size().map_or(LogicalSize::new(0, 0), |s| {
            LogicalSize::new(s.w.max(0), s.h.max(0))
        });
        return (min, max);
    }
    (LogicalSize::new(0, 0), LogicalSize::new(0, 0))
}

/// Clamps a client content size so configured dimensions never shrink below `min_size`.
#[must_use]
pub(crate) fn clamp_content_size_to_min(
    content: LogicalSize,
    min_size: LogicalSize,
) -> LogicalSize {
    let w = if min_size.w > 0 {
        content.w.max(min_size.w)
    } else {
        content.w
    }
    .max(1);
    let h = if min_size.h > 0 {
        content.h.max(min_size.h)
    } else {
        content.h
    }
    .max(1);
    LogicalSize::new(w, h)
}

/// Enforces `min_size` on a window's outer bounding rectangle (accounting for `SSD_TITLEBAR_HEIGHT`
/// when server-side decorated) so floating and snapped frames never squish a client below its
/// minimum layout size.
#[must_use]
pub(crate) fn enforce_min_outer_rect(
    rect: LogicalRect,
    min_size: LogicalSize,
    has_ssd: bool,
    mode: WindowMode,
) -> LogicalRect {
    if !matches!(mode, WindowMode::Floating(_) | WindowMode::Snapped(_)) {
        return rect;
    }
    let titlebar_h = SsdLayout::compute(rect, has_ssd, mode).titlebar_height();
    let w = if min_size.w > 0 {
        rect.w.max(min_size.w)
    } else {
        rect.w
    }
    .max(1);
    let min_outer_h = if min_size.h > 0 {
        min_size.h.saturating_add(titlebar_h)
    } else {
        0
    };
    let h = rect.h.max(min_outer_h).max(1);
    LogicalRect::new(rect.x, rect.y, w, h)
}

/// Resolves the managed window that should receive focus when a layer-shell surface releases
/// keyboard focus.
///
/// Never restores a closed or minimized window (preventing a context-menu "Minimize" action from
/// being undone the moment `dismissScrim` unmaps), falling back to `windows.focused_visible()`.
#[must_use]
pub(crate) fn resolve_layer_restore_target(
    previous: Option<WindowId>,
    windows: &WindowArena,
) -> Option<WindowId> {
    previous
        .filter(|&id| windows.get(id).is_some_and(|record| !record.minimized))
        .or_else(|| windows.focused_visible())
}

/// Consumes the first matching one-shot auto-minimize `app_id` entry (case-insensitive) for a
/// newly mapping startup application.
#[must_use]
pub(crate) fn take_pending_auto_minimize(pending: &mut Vec<String>, app_id: Option<&str>) -> bool {
    let Some(candidate) = app_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    if let Some(idx) = pending
        .iter()
        .position(|entry| entry.eq_ignore_ascii_case(candidate))
    {
        pending.remove(idx);
        true
    } else {
        false
    }
}

/// Computes the `xdg_toplevel::configure` size argument for a newly mapped toplevel.
///
/// Dialogs (`is_dialog == true`) receive `None` (`0x0`), instructing Qt/GTK to compute their exact
/// natural layout dimensions instead of crushing controls into a hardcoded placeholder box.
/// Regular windows receive their resolved `content_rect` clamped to `>= min_size`.
#[must_use]
pub(crate) fn initial_toplevel_configure_size(
    is_dialog: bool,
    content_rect: LogicalRect,
    min_size: LogicalSize,
) -> Option<LogicalSize> {
    if is_dialog {
        None
    } else {
        Some(clamp_content_size_to_min(
            LogicalSize::new(content_rect.w, content_rect.h),
            min_size,
        ))
    }
}

/// Computes the outer frame rectangle for a dialog adopting its first natural committed surface
/// size `(committed_content.w, committed_content.h)`, adding `SSD_TITLEBAR_HEIGHT` when server-side
/// decorated, centered over `parent_rect` (or `usable_bounds`), and clamped inside `usable_bounds`.
///
/// The returned `bool` is `true` only if the dialog exceeded `usable_bounds` and therefore needs
/// a follow-up clamped configure.
#[must_use]
pub(crate) fn adopt_dialog_natural_rect(
    committed_content: LogicalSize,
    min_size: LogicalSize,
    has_ssd: bool,
    parent_rect: Option<LogicalRect>,
    usable_bounds: LogicalRect,
) -> (LogicalRect, bool) {
    let natural_content = clamp_content_size_to_min(committed_content, min_size);
    let titlebar_h = if has_ssd { SSD_TITLEBAR_HEIGHT } else { 0 };
    let outer_w = natural_content.w.min(usable_bounds.w).max(1);
    let outer_h = natural_content
        .h
        .saturating_add(titlebar_h)
        .min(usable_bounds.h)
        .max(1);
    let overflowed_usable =
        outer_w < committed_content.w || outer_h.saturating_sub(titlebar_h) < committed_content.h;
    let container = parent_rect.unwrap_or(usable_bounds);
    let outer_rect = LogicalRect::centered_in(LogicalSize::new(outer_w, outer_h), container)
        .clamp_position_within(usable_bounds);
    (outer_rect, overflowed_usable)
}

fn send_initial_toplevel_configure(
    window: &Window,
    initial_size: Option<LogicalSize>,
    configure_bounds: LogicalRect,
    mode: WindowMode,
    activated: bool,
    suspended: bool,
) {
    if let Some(toplevel) = window.toplevel() {
        toplevel.with_pending_state(|state| {
            apply_toplevel_wm_capabilities(&mut state.capabilities);
            state.size = initial_size.map(|size| (size.w.max(1), size.h.max(1)).into());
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
            apply_tiled_states(&mut state.states, mode);
            set_xdg_state(&mut state.states, xdg_toplevel::State::Suspended, suspended);
        });
        // Single initial configure at the resolved target geometry (zero resize flash).
        toplevel.send_configure();
    }
}

/// Edge bitmask mapping [`WindowMode::Snapped`] presets to `xdg_toplevel::State::Tiled*` states.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct TiledEdges(u8);

impl TiledEdges {
    pub(crate) const NONE: Self = Self(0);
    pub(crate) const LEFT: Self = Self(1 << 0);
    pub(crate) const RIGHT: Self = Self(1 << 1);
    pub(crate) const TOP: Self = Self(1 << 2);
    pub(crate) const BOTTOM: Self = Self(1 << 3);

    #[must_use]
    pub(crate) const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[must_use]
    pub(crate) const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }
}

/// Computes the `xdg_toplevel::State::Tiled*` edges matching `mode`, so snapped GTK4/CSD
/// windows drop floating shadow margins along their snapped edges and restore them when floating.
#[must_use]
pub(crate) const fn tiled_edges_for_mode(mode: WindowMode) -> TiledEdges {
    match mode {
        WindowMode::Snapped(SnapPreset::Maximize) => TiledEdges::LEFT
            .union(TiledEdges::RIGHT)
            .union(TiledEdges::TOP)
            .union(TiledEdges::BOTTOM),
        WindowMode::Snapped(SnapPreset::HalfLeft | SnapPreset::DevSplitLeft) => TiledEdges::LEFT
            .union(TiledEdges::TOP)
            .union(TiledEdges::BOTTOM),
        WindowMode::Snapped(SnapPreset::HalfRight | SnapPreset::DevSplitRight) => TiledEdges::RIGHT
            .union(TiledEdges::TOP)
            .union(TiledEdges::BOTTOM),
        WindowMode::Snapped(SnapPreset::TopHalf) => TiledEdges::LEFT
            .union(TiledEdges::RIGHT)
            .union(TiledEdges::TOP),
        WindowMode::Snapped(SnapPreset::BottomHalf) => TiledEdges::LEFT
            .union(TiledEdges::RIGHT)
            .union(TiledEdges::BOTTOM),
        WindowMode::Snapped(SnapPreset::TopLeft) => TiledEdges::LEFT.union(TiledEdges::TOP),
        WindowMode::Snapped(SnapPreset::TopRight) => TiledEdges::RIGHT.union(TiledEdges::TOP),
        WindowMode::Snapped(SnapPreset::BottomLeft) => TiledEdges::LEFT.union(TiledEdges::BOTTOM),
        WindowMode::Snapped(SnapPreset::BottomRight) => TiledEdges::RIGHT.union(TiledEdges::BOTTOM),
        WindowMode::Floating(_) | WindowMode::Maximized | WindowMode::Fullscreen { .. } => {
            TiledEdges::NONE
        }
    }
}

/// Synchronizes all four `xdg_toplevel::State::Tiled*` flags on `states` from `mode`.
fn apply_tiled_states(states: &mut ToplevelStateSet, mode: WindowMode) {
    let edges = tiled_edges_for_mode(mode);
    set_xdg_state(
        states,
        xdg_toplevel::State::TiledLeft,
        edges.contains(TiledEdges::LEFT),
    );
    set_xdg_state(
        states,
        xdg_toplevel::State::TiledRight,
        edges.contains(TiledEdges::RIGHT),
    );
    set_xdg_state(
        states,
        xdg_toplevel::State::TiledTop,
        edges.contains(TiledEdges::TOP),
    );
    set_xdg_state(
        states,
        xdg_toplevel::State::TiledBottom,
        edges.contains(TiledEdges::BOTTOM),
    );
}

/// Pure predicate for `xdg_toplevel::State::Suspended`: set when minimized or DPMS-parked.
#[must_use]
pub(crate) const fn should_suspend_toplevel(
    minimized: bool,
    output_presence: OutputPresence,
) -> bool {
    minimized || matches!(output_presence, OutputPresence::DpmsParked)
}

/// Returns `true` when `target` is 100% covered by the union of `occluders` (using exact
/// rectangle subtraction with a single-rect fast path for the common stacked-maximized case).
#[must_use]
pub(crate) fn rect_fully_covered_by_occluders(
    target: smithay::utils::Rectangle<i32, Logical>,
    occluders: &[smithay::utils::Rectangle<i32, Logical>],
) -> bool {
    if target.size.w <= 0 || target.size.h <= 0 || occluders.is_empty() {
        return false;
    }
    // O(1) fast path: one higher-Z maximized/fullscreen window covers `target` completely.
    if occluders.iter().any(|occ| occ.contains_rect(target)) {
        return true;
    }
    smithay::utils::Rectangle::subtract_rects_many([target], occluders.iter().copied()).is_empty()
}

/// Resolves the output connector and clamped output-local `(x, y)` coordinates for a
/// [`IpcEvent::WindowMenuRequested`] event from a global logical pointer/anchor coordinate.
#[must_use]
pub(crate) fn compute_window_menu_target(
    topology: &Topology,
    owner_output: OutputId,
    global_point: LogicalPoint,
) -> Option<(String, i32, i32)> {
    let record = topology
        .output_at(global_point)
        .map(|(_, rec)| rec)
        .or_else(|| topology.get(owner_output))?;
    let bounds = record.spec.logical_bounds;
    let local_x = round_to_i32(global_point.x)
        .saturating_sub(bounds.x)
        .clamp(0, bounds.w.saturating_sub(1).max(0));
    let local_y = round_to_i32(global_point.y)
        .saturating_sub(bounds.y)
        .clamp(0, bounds.h.saturating_sub(1).max(0));
    Some((record.spec.connector.clone(), local_x, local_y))
}

fn subtract_titlebar_height(bounds: LogicalRect, titlebar_h: i32) -> LogicalRect {
    LogicalRect::new(
        bounds.x,
        bounds.y,
        bounds.w,
        bounds.h.saturating_sub(titlebar_h).max(1),
    )
}

fn ipc_unit_result(res: Result<(), CompositorError>) -> (IpcResponse, bool) {
    match res {
        Ok(()) => (IpcResponse::Ok, true),
        Err(err) => (ipc_error(err.to_string()), false),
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

/// Resolves whether a window should be marked urgent given its requested urgency hint and focus.
///
/// Urgency hints on the currently focused window are suppressed because the user is already
/// looking at it.
#[must_use]
pub(crate) const fn effective_window_urgency(requested_urgent: bool, is_focused: bool) -> bool {
    requested_urgent && !is_focused
}

/// Pure OLED idle-dimming curve (`1.0` when disabled or within `oled_idle_timeout_secs`,
/// smoothly easing down to `oled_dim_factor` over [`OLED_DIM_RAMP_SECS`]).
#[must_use]
pub(crate) fn compute_oled_dim_multiplier(shaders: &ShaderState, idle_secs: f32) -> f32 {
    if !shaders.oled_idle_dim || !idle_secs.is_finite() {
        return 1.0;
    }
    #[allow(clippy::cast_precision_loss)]
    let timeout = shaders.oled_idle_timeout_secs as f32;
    if idle_secs <= timeout {
        return 1.0;
    }
    let target = shaders.oled_dim_factor.clamp(0.2, 1.0);
    let t = ((idle_secs - timeout) / OLED_DIM_RAMP_SECS).clamp(0.0, 1.0);
    let eased = t * t * (3.0 - 2.0 * t);
    1.0 - (1.0 - target) * eased
}

/// Resolves the target output connector for passive OSD pills (Volume / Mute / Media).
///
/// Routes to the secondary output (`"HDMI-A-1"`, or secondary connector in nested dev) whenever
/// any managed window on the primary output is in [`WindowMode::Fullscreen`]; otherwise routes
/// to the primary output connector.
#[must_use]
pub(crate) fn resolve_osd_target_output(topology: &Topology, windows: &WindowArena) -> String {
    let target_role = if windows.has_fullscreen_on_primary(topology) {
        MonitorRole::Secondary
    } else {
        MonitorRole::Primary
    };
    topology
        .output_by_role(target_role)
        .or_else(|| topology.output_by_role(MonitorRole::Primary))
        .or_else(|| topology.output_by_role(MonitorRole::Secondary))
        .or_else(|| topology.iter().next())
        .map_or_else(
            || String::from("DP-1"),
            |(_, record)| record.spec.connector.clone(),
        )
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

/// Builds Smithay [`PhysicalProperties`] for `wl_output` from [`MonitorSpec`] and discovered
/// DRM/EDID [`OutputPhysicalInfo`], falling back cleanly to `(0, 0)` / `"gwm"` / `spec.edid_id`
/// in nested `winit` and headless test sessions.
#[must_use]
pub(crate) fn physical_properties_for_output(
    spec: &MonitorSpec,
    physical: &OutputPhysicalInfo,
) -> PhysicalProperties {
    let subpixel = match spec.role {
        MonitorRole::Primary | MonitorRole::Secondary => Subpixel::None,
    };
    let width_mm = i32::try_from(physical.width_mm).unwrap_or(0);
    let height_mm = i32::try_from(physical.height_mm).unwrap_or(0);
    let make = physical
        .make
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("gwm")
        .to_owned();
    let model = physical
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&spec.edid_id)
        .to_owned();
    PhysicalProperties {
        size: (width_mm, height_mm).into(),
        subpixel,
        make,
        model,
    }
}

/// Computes which output(s) should be marked dirty for `window_id`.
///
/// Non-dragged windows stay strictly scoped to their owning `owner_output` so transient stale
/// client buffers during maximize/unmaximize on `DP-1` never wake or flash on `HDMI-A-1`.
/// Only a window actively being dragged across monitors (`active_drag_window == Some(window_id)`)
/// expands dirtying to every output intersected by its geometry.
#[must_use]
pub(crate) fn dirty_outputs_for_window(
    topology: &Topology,
    owner_output: Option<OutputId>,
    window_id: WindowId,
    active_drag_window: Option<WindowId>,
    outer: Option<LogicalRect>,
    has_border: bool,
) -> OutputSet {
    if active_drag_window == Some(window_id)
        && let Some(outer) = outer
    {
        let unpadded = smithay::utils::Rectangle::new(
            Point::new(outer.x, outer.y),
            Size::new(outer.w.max(1), outer.h.max(1)),
        );
        return outputs_intersecting_window_rect(topology, owner_output, unpadded, has_border);
    }

    let mut set = OutputSet::default();
    if let Some(owner) = owner_output {
        set.mark(owner);
    }
    set
}

/// Resolves the set of outputs that a window rectangle affects without bleeding `1px` borders
/// across the monitor bezel when the window lies strictly inside its owning output.
#[must_use]
pub(crate) fn outputs_intersecting_window_rect(
    topology: &Topology,
    owner_output: Option<OutputId>,
    rect: smithay::utils::Rectangle<i32, Logical>,
    has_border: bool,
) -> OutputSet {
    let mut set = OutputSet::default();
    if let Some(owner) = owner_output {
        set.mark(owner);
        if rect.size.w > 0
            && rect.size.h > 0
            && let Some(owner_record) = topology.get(owner)
        {
            let b = owner_record.spec.logical_bounds;
            let rect_right = rect.loc.x.saturating_add(rect.size.w);
            let rect_bottom = rect.loc.y.saturating_add(rect.size.h);
            if rect.loc.x >= b.x
                && rect_right <= b.right()
                && rect.loc.y >= b.y
                && rect_bottom <= b.bottom()
            {
                return set;
            }
        }
    }

    let query = if has_border {
        smithay::utils::Rectangle::new(
            Point::new(
                rect.loc.x.saturating_sub(WINDOW_BORDER_PX),
                rect.loc.y.saturating_sub(WINDOW_BORDER_PX),
            ),
            Size::new(
                rect.size.w.saturating_add(2 * WINDOW_BORDER_PX),
                rect.size.h.saturating_add(2 * WINDOW_BORDER_PX),
            ),
        )
    } else {
        rect
    };

    for (output_id, record) in topology.iter() {
        if rect_intersects_output(query, record.spec.logical_bounds) {
            set.mark(output_id);
        }
    }
    set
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

/// Returns `true` when a client's pre-commit maximize hint (`xdg_toplevel::set_maximized` or
/// X11 initial `_NET_WM_STATE_MAXIMIZED`) should override initial placement mode.
///
/// Honored strictly for unseen apps (`PlacementSource::DefaultFloating`), never overriding
/// dialogs, explicit `[[window_rules]]`, or remembered `window_memory.json` placements (e.g.
/// Electron apps like Slack/Discord replaying stale internal maximized flags on launch).
#[must_use]
pub(crate) const fn should_honor_precommit_maximize(
    source: PlacementSource,
    is_dialog: bool,
    requested_maximized: bool,
) -> bool {
    requested_maximized && !is_dialog && matches!(source, PlacementSource::DefaultFloating)
}

/// Classifies whether an `xdg_toplevel` should be treated as a floating dialog based on parent
/// linkage or fixed-size (`min_size == max_size` with positive dimensions) geometry hints.
///
/// Treating fixed-size toplevels as dialogs even when the client omits `xdg_toplevel::set_parent`
/// prevents modal helper dialogs (e.g. Electron/GTK prompts) from inheriting a parent app's
/// `Maximized` entry from `window_memory.json`.
#[must_use]
pub(crate) const fn classify_toplevel_dialog(
    has_parent: bool,
    min_size: LogicalSize,
    max_size: LogicalSize,
) -> (bool, Option<LogicalSize>) {
    let fixed_size =
        if min_size.w > 0 && min_size.h > 0 && min_size.w == max_size.w && min_size.h == max_size.h
        {
            Some(LogicalSize::new(min_size.w, min_size.h))
        } else {
            None
        };
    (has_parent || fixed_size.is_some(), fixed_size)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn outputs_intersecting_window_rect_prevents_bezel_bleed_and_catches_straddling() {
        let topology = Topology::hardware_default();
        let (primary_id, primary) = topology.output_by_role(MonitorRole::Primary).unwrap();
        let (secondary_id, secondary) = topology.output_by_role(MonitorRole::Secondary).unwrap();
        let p = primary.spec.logical_bounds;
        let s = secondary.spec.logical_bounds;

        // Maximized / fullscreen window on DP-1 (right == 2560) must NOT wake HDMI-A-1.
        let dp_max = smithay::utils::Rectangle::new((p.x, p.y).into(), (p.w, p.h).into());
        let dp_max_set =
            outputs_intersecting_window_rect(&topology, Some(primary_id), dp_max, false);
        assert!(dp_max_set.contains(primary_id));
        assert!(!dp_max_set.contains(secondary_id));

        // Right-snapped window on DP-1 touching the bezel (right == 2560, with 1px border) must NOT wake HDMI-A-1.
        let dp_right_snap =
            smithay::utils::Rectangle::new((p.x + p.w / 2, p.y).into(), (p.w / 2, p.h).into());
        let dp_snap_set =
            outputs_intersecting_window_rect(&topology, Some(primary_id), dp_right_snap, true);
        assert!(dp_snap_set.contains(primary_id));
        assert!(!dp_snap_set.contains(secondary_id));

        // Maximized and left-snapped windows on HDMI-A-1 touching x == 2560 must NOT wake DP-1.
        let hdmi_max = smithay::utils::Rectangle::new((s.x, s.y).into(), (s.w, s.h).into());
        let hdmi_max_set =
            outputs_intersecting_window_rect(&topology, Some(secondary_id), hdmi_max, false);
        assert!(!hdmi_max_set.contains(primary_id));
        assert!(hdmi_max_set.contains(secondary_id));

        let hdmi_left_snap =
            smithay::utils::Rectangle::new((s.x, s.y).into(), (s.w / 2, s.h).into());
        let hdmi_snap_set =
            outputs_intersecting_window_rect(&topology, Some(secondary_id), hdmi_left_snap, true);
        assert!(!hdmi_snap_set.contains(primary_id));
        assert!(hdmi_snap_set.contains(secondary_id));

        // A floating window genuinely straddling the seam MUST mark BOTH outputs dirty.
        let straddling =
            smithay::utils::Rectangle::new((p.right() - 200, s.y + 100).into(), (600, 400).into());
        let both_set =
            outputs_intersecting_window_rect(&topology, Some(primary_id), straddling, true);
        assert!(both_set.contains(primary_id));
        assert!(both_set.contains(secondary_id));
    }

    #[test]
    fn gaming_guard_osd_routes_to_secondary_only_when_primary_has_fullscreen() {
        let topology = Topology::hardware_default();
        let (primary_id, primary) = topology.output_by_role(MonitorRole::Primary).unwrap();
        let (secondary_id, secondary) = topology.output_by_role(MonitorRole::Secondary).unwrap();
        let mut windows = WindowArena::new();

        // Empty desktop -> primary output ("DP-1").
        assert_eq!(
            resolve_osd_target_output(&topology, &windows),
            primary.spec.connector
        );

        // Maximized window on primary must NOT trigger gaming guard (distinct from Fullscreen).
        let rect = LogicalRect::new(0, 0, 1280, 720);
        let primary_win = windows.insert(WindowRecord {
            app_id: Some(String::from("code")),
            title: Some(String::from("Editor")),
            output: primary_id,
            mode: WindowMode::Maximized,
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        assert_eq!(
            resolve_osd_target_output(&topology, &windows),
            primary.spec.connector
        );

        // Fullscreen window strictly on secondary must NOT redirect primary OSDs.
        let _secondary_fs = windows.insert(WindowRecord {
            app_id: Some(String::from("mpv")),
            title: Some(String::from("Video")),
            output: secondary_id,
            mode: WindowMode::Fullscreen {
                vrr_eligible: false,
            },
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        assert_eq!(
            resolve_osd_target_output(&topology, &windows),
            primary.spec.connector
        );

        // Fullscreen window on primary MUST route OSDs to secondary ("HDMI-A-1").
        windows.get_mut(primary_win).unwrap().mode = WindowMode::Fullscreen { vrr_eligible: true };
        assert_eq!(
            resolve_osd_target_output(&topology, &windows),
            secondary.spec.connector
        );

        // Leaving fullscreen restores routing back to primary.
        windows.get_mut(primary_win).unwrap().mode = WindowMode::Floating(rect);
        assert_eq!(
            resolve_osd_target_output(&topology, &windows),
            primary.spec.connector
        );

        // Nested dev topology routes identically using its primary/secondary connectors.
        let nested = Topology::nested_dev();
        let (nested_primary, nested_primary_rec) =
            nested.output_by_role(MonitorRole::Primary).unwrap();
        let (_, nested_secondary_rec) = nested.output_by_role(MonitorRole::Secondary).unwrap();
        let mut nested_windows = WindowArena::new();
        assert_eq!(
            resolve_osd_target_output(&nested, &nested_windows),
            nested_primary_rec.spec.connector
        );
        nested_windows.insert(WindowRecord {
            app_id: Some(String::from("game")),
            title: None,
            output: nested_primary,
            mode: WindowMode::Fullscreen { vrr_eligible: true },
            floating_rect: LogicalRect::new(0, 0, 800, 600),
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        assert_eq!(
            resolve_osd_target_output(&nested, &nested_windows),
            nested_secondary_rec.spec.connector
        );
    }

    #[test]
    fn oled_dim_multiplier_ramps_smoothly_after_timeout_and_respects_disable() {
        let mut shaders = ShaderState {
            oled_idle_dim: false,
            oled_idle_timeout_secs: 120,
            oled_dim_factor: 0.6,
            ..ShaderState::default()
        };
        assert!((compute_oled_dim_multiplier(&shaders, 999.0) - 1.0).abs() < 1e-6);

        shaders.oled_idle_dim = true;
        assert!((compute_oled_dim_multiplier(&shaders, 0.0) - 1.0).abs() < 1e-6);
        assert!((compute_oled_dim_multiplier(&shaders, 120.0) - 1.0).abs() < 1e-6);

        // Midpoint of 2s ramp -> smoothstep(0.5) == 0.5 -> halfway between 1.0 and 0.6 = 0.8.
        let mid = compute_oled_dim_multiplier(&shaders, 121.0);
        assert!((mid - 0.8).abs() < 1e-5);

        // Past ramp -> clamped cleanly at target dim factor 0.6.
        let full = compute_oled_dim_multiplier(&shaders, 125.0);
        assert!((full - 0.6).abs() < 1e-6);
    }

    #[test]
    fn fixed_size_toplevel_without_parent_is_classified_as_dialog() {
        let fixed = LogicalSize::new(420, 220);
        assert_eq!(
            classify_toplevel_dialog(false, fixed, fixed),
            (true, Some(fixed))
        );
        assert_eq!(
            classify_toplevel_dialog(true, LogicalSize::new(300, 200), LogicalSize::new(0, 0)),
            (true, None)
        );
        assert_eq!(
            classify_toplevel_dialog(
                false,
                LogicalSize::new(300, 200),
                LogicalSize::new(1920, 1080)
            ),
            (false, None)
        );
        assert_eq!(
            classify_toplevel_dialog(false, LogicalSize::new(0, 0), LogicalSize::new(0, 0)),
            (false, None)
        );
    }

    #[test]
    fn precommit_maximize_never_overrides_remembered_memory_or_window_rules() {
        assert!(!should_honor_precommit_maximize(
            PlacementSource::Memory,
            false,
            true
        ));
        assert!(!should_honor_precommit_maximize(
            PlacementSource::WindowRule,
            false,
            true
        ));
        assert!(!should_honor_precommit_maximize(
            PlacementSource::Dialog,
            true,
            true
        ));
        assert!(!should_honor_precommit_maximize(
            PlacementSource::DefaultFloating,
            false,
            false
        ));
        assert!(should_honor_precommit_maximize(
            PlacementSource::DefaultFloating,
            false,
            true
        ));
    }

    #[test]
    fn non_dragged_window_dirties_only_owning_output_while_dragged_straddles() {
        let topology = Topology::hardware_default();
        let (primary_id, _) = topology.output_by_role(MonitorRole::Primary).unwrap();
        let (secondary_id, _) = topology.output_by_role(MonitorRole::Secondary).unwrap();
        let win_id = WindowId::from_raw(42);
        // Transient overhanging rect when unmaximizing a 2560x1440 DP-1 window to x = 1500.
        let overhanging = LogicalRect::new(1500, 300, 2560, 1440);

        let idle_dirty = dirty_outputs_for_window(
            &topology,
            Some(primary_id),
            win_id,
            None,
            Some(overhanging),
            true,
        );
        assert!(idle_dirty.contains(primary_id));
        assert!(!idle_dirty.contains(secondary_id));

        let drag_dirty = dirty_outputs_for_window(
            &topology,
            Some(primary_id),
            win_id,
            Some(win_id),
            Some(overhanging),
            true,
        );
        assert!(drag_dirty.contains(primary_id));
        assert!(drag_dirty.contains(secondary_id));
    }

    #[test]
    fn toplevel_wm_capabilities_advertises_all_window_controls() {
        let mut caps = WmCapabilitySet::default();
        assert!(!caps.contains(xdg_toplevel::WmCapabilities::Maximize));
        assert!(!caps.contains(xdg_toplevel::WmCapabilities::Minimize));

        apply_toplevel_wm_capabilities(&mut caps);

        assert!(caps.contains(xdg_toplevel::WmCapabilities::WindowMenu));
        assert!(caps.contains(xdg_toplevel::WmCapabilities::Maximize));
        assert!(caps.contains(xdg_toplevel::WmCapabilities::Fullscreen));
        assert!(caps.contains(xdg_toplevel::WmCapabilities::Minimize));
    }

    #[test]
    fn dialog_initial_configure_is_unconstrained_and_adopts_natural_size_with_ssd_titlebar() {
        let usable = LogicalRect::new(0, 0, 2560, 1440);
        let parent = LogicalRect::new(400, 100, 1400, 900);
        let placeholder_content = LogicalRect::new(800, 350, 560, 328);

        // Dialogs receive `size = None` (Wayland 0x0) so Qt/GTK computes natural row heights.
        assert_eq!(
            initial_toplevel_configure_size(true, placeholder_content, LogicalSize::new(420, 520)),
            None
        );

        // When Dolphin's Properties dialog commits its natural 520x580 content geometry with SSD,
        // outer rect adopts (520, 580 + 32 = 612) centered over Dolphin without shrinking back.
        let (adopted, overflowed) = adopt_dialog_natural_rect(
            LogicalSize::new(520, 580),
            LogicalSize::new(460, 540),
            true,
            Some(parent),
            usable,
        );
        assert!(!overflowed);
        assert_eq!(adopted.w, 520);
        assert_eq!(adopted.h, 580 + SSD_TITLEBAR_HEIGHT);
        assert_eq!(adopted.x, parent.x + (parent.w - 520) / 2);
        assert_eq!(
            adopted.y,
            parent.y + (parent.h - (580 + SSD_TITLEBAR_HEIGHT)) / 2
        );

        // CSD dialogs adopt exact (cw, ch) with zero extra titlebar height, clamped inside usable.
        let tiny_usable = LogicalRect::new(2560, 36, 1920, 1044);
        let (clamped, did_overflow) = adopt_dialog_natural_rect(
            LogicalSize::new(2200, 1200),
            LogicalSize::new(0, 0),
            false,
            None,
            tiny_usable,
        );
        assert!(did_overflow);
        assert_eq!(clamped, tiny_usable);
    }

    #[test]
    fn min_size_clamps_configured_content_and_outer_ssd_frame() {
        let cramped_outer = LogicalRect::new(100, 100, 400, 300);
        let min_size = LogicalSize::new(520, 560);

        let enforced_ssd = enforce_min_outer_rect(
            cramped_outer,
            min_size,
            true,
            WindowMode::Floating(cramped_outer),
        );
        assert_eq!(enforced_ssd.w, 520);
        assert_eq!(enforced_ssd.h, 560 + SSD_TITLEBAR_HEIGHT);
        let ssd_layout = SsdLayout::compute(enforced_ssd, true, WindowMode::Floating(enforced_ssd));
        assert!(ssd_layout.content_rect.w >= min_size.w);
        assert!(ssd_layout.content_rect.h >= min_size.h);

        // Regular window initial configure clamps content_size >= min_size.
        assert_eq!(
            initial_toplevel_configure_size(false, LogicalRect::new(0, 0, 380, 260), min_size),
            Some(LogicalSize::new(520, 560))
        );

        // Maximized outer frame stays monitor-sized while content size still honors min_size.
        let maximized_rect = LogicalRect::new(0, 0, 2560, 1440);
        assert_eq!(
            enforce_min_outer_rect(maximized_rect, min_size, true, WindowMode::Maximized),
            maximized_rect
        );
        assert_eq!(
            clamp_content_size_to_min(LogicalSize::new(300, 400), min_size),
            LogicalSize::new(520, 560)
        );
    }

    #[test]
    fn pending_auto_minimize_matches_case_insensitively_once() {
        let mut pending = vec![String::from("1Password"), String::from("discord")];

        assert!(!take_pending_auto_minimize(&mut pending, None));
        assert!(!take_pending_auto_minimize(&mut pending, Some("")));
        assert!(!take_pending_auto_minimize(&mut pending, Some("slack")));

        // First window of 1Password consumes its one-shot entry case-insensitively.
        assert!(take_pending_auto_minimize(&mut pending, Some("1password")));
        // Second window is NOT auto-minimized.
        assert!(!take_pending_auto_minimize(&mut pending, Some("1password")));
        // Other entries remain untouched until matched.
        assert_eq!(pending, vec![String::from("discord")]);
        assert!(take_pending_auto_minimize(&mut pending, Some("Discord")));
        assert_eq!(pending, Vec::<String>::new());
    }

    #[test]
    fn layer_restore_target_skips_minimized_and_removed_windows_and_honors_updated_focus() {
        let topology = Topology::hardware_default();
        let (primary_id, _) = topology.output_by_role(MonitorRole::Primary).unwrap();
        let mut windows = WindowArena::new();
        let rect = LogicalRect::new(100, 100, 800, 600);
        let win_a = windows.insert(WindowRecord {
            app_id: Some(String::from("google-chrome")),
            title: Some(String::from("Chrome A")),
            output: primary_id,
            mode: WindowMode::Floating(rect),
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        let win_b = windows.insert(WindowRecord {
            app_id: Some(String::from("google-chrome")),
            title: Some(String::from("Chrome B")),
            output: primary_id,
            mode: WindowMode::Floating(rect),
            floating_rect: rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });

        // After selecting `win_b` while an exclusive layer (`dismissScrim`) is open,
        // `previous_window` is updated to `Some(win_b)` and restores cleanly to `win_b`.
        assert_eq!(
            resolve_layer_restore_target(Some(win_b), &windows),
            Some(win_b)
        );

        // Minimizing `win_b` while the exclusive layer is open must NOT restore (un-minimize)
        // `win_b` when the scrim closes; it falls back to the next visible window `win_a`.
        windows.get_mut(win_b).unwrap().minimized = true;
        assert_eq!(
            resolve_layer_restore_target(Some(win_b), &windows),
            Some(win_a)
        );

        // Minimizing the last remaining visible window returns `None` (never un-minimizes).
        windows.get_mut(win_a).unwrap().minimized = true;
        assert_eq!(resolve_layer_restore_target(Some(win_a), &windows), None);

        // Removed `previous_window` also returns `None` cleanly.
        let _ = windows.remove(win_a);
        assert_eq!(resolve_layer_restore_target(Some(win_a), &windows), None);
    }

    #[test]
    fn output_physical_properties_use_edid_metadata_with_safe_fallback_and_hotplug_update() {
        let dir = std::env::temp_dir().join(format!(
            "gwm-state-physical-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let options = RuntimeOptions {
            config_path: Some(dir.join("config.toml")),
            state_file: Some(dir.join("window_memory.dev.json")),
            autostart: false,
            dev_mode: true,
            xwayland: false,
        };

        // 1. Pre-populated primary + fallback secondary at startup sync.
        let mut topology = Topology::hardware_default();
        let (primary_id, _) = topology.output_by_role(MonitorRole::Primary).unwrap();
        let (secondary_id, _) = topology.output_by_role(MonitorRole::Secondary).unwrap();
        let lg_physical = OutputPhysicalInfo {
            width_mm: 597,
            height_mm: 336,
            make: Some(String::from("LG Electronics")),
            model: Some(String::from("27GS95QE")),
        };
        topology
            .set_physical_info(primary_id, lg_physical.clone())
            .unwrap();

        let display =
            smithay::reexports::wayland_server::Display::<CompositorState>::new().unwrap();
        let mut state = CompositorState::new(
            display.handle(),
            topology,
            OsString::from("wayland-phys-test"),
            &options,
        )
        .unwrap();

        let primary_out = state.desktop.outputs.get(primary_id).unwrap().clone();
        let primary_props = primary_out.physical_properties();
        assert_eq!(primary_props.size, (597, 336).into());
        assert_eq!(primary_props.make, "LG Electronics");
        assert_eq!(primary_props.model, "27GS95QE");
        assert_eq!(primary_props.subpixel, Subpixel::None);
        assert_eq!(
            primary_out.description(),
            "LG Electronics - 27GS95QE - DP-1"
        );

        // Secondary had no EDID at startup -> falls back safely to (0, 0) / "gwm" / spec.edid_id.
        let secondary_out = state.desktop.outputs.get(secondary_id).unwrap().clone();
        let secondary_props = secondary_out.physical_properties();
        assert_eq!(secondary_props.size, (0, 0).into());
        assert_eq!(secondary_props.make, "gwm");
        assert_eq!(secondary_props.model, "9987");

        // 2. Identical or empty updates are no-ops and preserve Output identity.
        assert!(!state.update_output_physical_info(primary_id, lg_physical));
        assert!(!state.update_output_physical_info(primary_id, OutputPhysicalInfo::default()));
        assert_eq!(state.desktop.outputs.get(primary_id).unwrap(), &primary_out);

        // 3. Hotplug discovery updates secondary wl_output while preserving OutputId and location.
        let aoc_physical = OutputPhysicalInfo {
            width_mm: 598,
            height_mm: 336,
            make: Some(String::from("AOC")),
            model: Some(String::from("27B3HA2")),
        };
        assert!(state.update_output_physical_info(secondary_id, aoc_physical));
        let updated_secondary = state.desktop.outputs.get(secondary_id).unwrap();
        let updated_props = updated_secondary.physical_properties();
        assert_eq!(updated_props.size, (598, 336).into());
        assert_eq!(updated_props.make, "AOC");
        assert_eq!(updated_props.model, "27B3HA2");
        assert_eq!(updated_secondary.description(), "AOC - 27B3HA2 - HDMI-A-1");
        assert_eq!(
            CompositorState::output_id_of(updated_secondary),
            Some(secondary_id)
        );
        assert_eq!(
            updated_secondary.current_location(),
            secondary_out.current_location()
        );
        assert!(
            state
                .desktop
                .space
                .outputs()
                .any(|o| o == updated_secondary)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn window_urgency_tracks_unfocused_hints_and_clears_on_focus_or_unregister() {
        let dir = std::env::temp_dir().join(format!(
            "gwm-urgency-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let options = RuntimeOptions {
            config_path: Some(dir.join("config.toml")),
            state_file: Some(dir.join("window_memory.dev.json")),
            autostart: false,
            dev_mode: true,
            xwayland: false,
        };

        let topology = Topology::hardware_default();
        let (primary_id, _) = topology.output_by_role(MonitorRole::Primary).unwrap();
        let display =
            smithay::reexports::wayland_server::Display::<CompositorState>::new().unwrap();
        let mut state = CompositorState::new(
            display.handle(),
            topology,
            OsString::from("wayland-urgency-test"),
            &options,
        )
        .unwrap();

        let first = state.core.windows.insert(WindowRecord {
            app_id: Some(String::from("Steam")),
            title: Some(String::from("Steam")),
            output: primary_id,
            mode: WindowMode::Floating(LogicalRect::new(100, 100, 800, 600)),
            floating_rect: LogicalRect::new(100, 100, 800, 600),
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        let second = state.core.windows.insert(WindowRecord {
            app_id: Some(String::from("discord")),
            title: Some(String::from("Discord")),
            output: primary_id,
            mode: WindowMode::Floating(LogicalRect::new(200, 120, 900, 700)),
            floating_rect: LogicalRect::new(200, 120, 900, 700),
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        assert_eq!(state.core.windows.focused(), Some(second));

        // Urgency on the already-focused window is suppressed.
        assert!(!state.set_window_urgent(second, true));
        assert!(!state.is_window_urgent(second));

        // Urgency on an unfocused window records and reports a change.
        assert!(state.set_window_urgent(first, true));
        assert!(state.is_window_urgent(first));
        // Duplicate set is a no-op.
        assert!(!state.set_window_urgent(first, true));

        // Explicit withdrawal clears urgency.
        assert!(state.set_window_urgent(first, false));
        assert!(!state.is_window_urgent(first));

        // Re-marking urgent and unregistering cleans up the SecondaryMap cleanly.
        assert!(state.set_window_urgent(first, true));
        assert!(state.is_window_urgent(first));
        state.unregister_window(first);
        assert!(!state.is_window_urgent(first));

        // Unknown WindowId is a safe no-op.
        assert!(!state.set_window_urgent(first, true));

        // Pure urgency policy sanity check.
        assert!(effective_window_urgency(true, false));
        assert!(!effective_window_urgency(true, true));
        assert!(!effective_window_urgency(false, false));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn toplevel_tiled_states_match_snapped_edges_and_clear_when_floating() {
        let mut states = ToplevelStateSet::default();

        // Left half / 65% left sets Left + Top + Bottom, leaves Right unset.
        for preset in [SnapPreset::HalfLeft, SnapPreset::DevSplitLeft] {
            apply_tiled_states(&mut states, WindowMode::Snapped(preset));
            assert!(states.contains(xdg_toplevel::State::TiledLeft));
            assert!(!states.contains(xdg_toplevel::State::TiledRight));
            assert!(states.contains(xdg_toplevel::State::TiledTop));
            assert!(states.contains(xdg_toplevel::State::TiledBottom));
        }

        // Right half / 35% right sets Right + Top + Bottom, clears Left.
        for preset in [SnapPreset::HalfRight, SnapPreset::DevSplitRight] {
            apply_tiled_states(&mut states, WindowMode::Snapped(preset));
            assert!(!states.contains(xdg_toplevel::State::TiledLeft));
            assert!(states.contains(xdg_toplevel::State::TiledRight));
            assert!(states.contains(xdg_toplevel::State::TiledTop));
            assert!(states.contains(xdg_toplevel::State::TiledBottom));
        }

        // TopHalf / BottomHalf / Quadrants / Maximize.
        apply_tiled_states(&mut states, WindowMode::Snapped(SnapPreset::TopHalf));
        assert!(states.contains(xdg_toplevel::State::TiledLeft));
        assert!(states.contains(xdg_toplevel::State::TiledRight));
        assert!(states.contains(xdg_toplevel::State::TiledTop));
        assert!(!states.contains(xdg_toplevel::State::TiledBottom));

        apply_tiled_states(&mut states, WindowMode::Snapped(SnapPreset::BottomRight));
        assert!(!states.contains(xdg_toplevel::State::TiledLeft));
        assert!(states.contains(xdg_toplevel::State::TiledRight));
        assert!(!states.contains(xdg_toplevel::State::TiledTop));
        assert!(states.contains(xdg_toplevel::State::TiledBottom));

        apply_tiled_states(&mut states, WindowMode::Snapped(SnapPreset::Maximize));
        assert!(states.contains(xdg_toplevel::State::TiledLeft));
        assert!(states.contains(xdg_toplevel::State::TiledRight));
        assert!(states.contains(xdg_toplevel::State::TiledTop));
        assert!(states.contains(xdg_toplevel::State::TiledBottom));

        // Floating clears all four Tiled* states cleanly.
        apply_tiled_states(
            &mut states,
            WindowMode::Floating(LogicalRect::new(100, 100, 800, 600)),
        );
        assert!(!states.contains(xdg_toplevel::State::TiledLeft));
        assert!(!states.contains(xdg_toplevel::State::TiledRight));
        assert!(!states.contains(xdg_toplevel::State::TiledTop));
        assert!(!states.contains(xdg_toplevel::State::TiledBottom));
    }

    #[test]
    fn toplevel_suspended_state_tracks_minimized_and_dpms_parked() {
        assert!(!should_suspend_toplevel(false, OutputPresence::Active));
        assert!(should_suspend_toplevel(true, OutputPresence::Active));
        assert!(should_suspend_toplevel(false, OutputPresence::DpmsParked));
        assert!(should_suspend_toplevel(true, OutputPresence::DpmsParked));
        assert!(!should_suspend_toplevel(
            false,
            OutputPresence::Disconnected
        ));
    }

    #[test]
    fn compute_window_menu_target_converts_global_coords_to_clamped_output_local() {
        let topo = Topology::hardware_default();
        let (dp_id, _) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let (hdmi_id, hdmi) = topo.output_by_role(MonitorRole::Secondary).unwrap();

        // Point on DP-1 (0,0,2560,1440).
        assert_eq!(
            compute_window_menu_target(&topo, dp_id, LogicalPoint::new(420.0, 18.0)),
            Some((String::from("DP-1"), 420, 18))
        );

        // Point on HDMI-A-1 subtracts secondary origin (2560, 180).
        let gx = f64::from(hdmi.spec.logical_bounds.x + 300);
        let gy = f64::from(hdmi.spec.logical_bounds.y + 44);
        assert_eq!(
            compute_window_menu_target(&topo, dp_id, LogicalPoint::new(gx, gy)),
            Some((String::from("HDMI-A-1"), 300, 44))
        );

        // Out-of-bounds global point falls back to owner output and clamps within its bounds.
        assert_eq!(
            compute_window_menu_target(&topo, hdmi_id, LogicalPoint::new(-50.0, -50.0)),
            Some((String::from("HDMI-A-1"), 0, 0))
        );
    }

    #[test]
    fn recent_input_serial_ring_and_protocol_loop_operate_cleanly_without_auto_lock() {
        let dir = std::env::temp_dir().join(format!(
            "gwm-session-security-state-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let options = RuntimeOptions {
            config_path: Some(dir.join("missing-config.toml")),
            state_file: Some(dir.join("window_memory.json")),
            autostart: false,
            dev_mode: true,
            xwayland: false,
        };
        let display =
            smithay::reexports::wayland_server::Display::<CompositorState>::new().unwrap();
        let mut state = CompositorState::new(
            display.handle(),
            Topology::hardware_default(),
            OsString::from("wayland-session-security-test"),
            &options,
        )
        .unwrap();

        // Starts unlocked and never locks automatically on input or idle loop dispatch.
        assert!(!state.is_session_locked());
        assert!(state.clone_protocol_loop_fd().is_ok());
        state.record_user_input();
        state.dispatch_protocol_loop();
        assert!(!state.is_session_locked());

        // Recent input serial ring retains the latest RECENT_INPUT_SERIALS_CAPACITY serials.
        let cap = u32::try_from(RECENT_INPUT_SERIALS_CAPACITY).unwrap();
        let first = Serial::from(100_u32);
        state.record_input_serial(first);
        assert!(state.is_recent_input_serial(first));
        for offset in 1..=cap {
            state.record_input_serial(Serial::from(100 + offset));
        }
        assert!(!state.is_recent_input_serial(first));
        assert!(state.is_recent_input_serial(Serial::from(100 + cap)));

        // Pending activation matrix resolves initial focus & urgency deterministically.
        assert_eq!(
            resolve_initial_focus_and_urgency(PendingActivation::None, false, false),
            (true, false)
        );
        assert_eq!(
            resolve_initial_focus_and_urgency(PendingActivation::Focus, false, false),
            (true, false)
        );
        assert_eq!(
            resolve_initial_focus_and_urgency(PendingActivation::Focus, false, true),
            (false, true)
        );
        assert_eq!(
            resolve_initial_focus_and_urgency(PendingActivation::Urgent, false, false),
            (false, true)
        );

        // Reconfigure outputs helper is a safe no-op while unlocked.
        state
            .protocols
            .session_lock_runtime
            .reconfigure_outputs(&state.core.topology);

        state.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn occlusion_rect_coverage_handles_single_maximized_and_split_occluders() {
        use smithay::utils::Rectangle;

        let target = Rectangle::<i32, Logical>::new((0, 0).into(), (2560, 1440).into());
        assert!(!rect_fully_covered_by_occluders(target, &[]));

        // Single maximized opaque window completely covers lower maximized window.
        assert!(rect_fully_covered_by_occluders(target, &[target]));

        // Two side-by-side opaque half-screen windows together cover the full output.
        let left = Rectangle::new((0, 0).into(), (1280, 1440).into());
        let right = Rectangle::new((1280, 0).into(), (1280, 1440).into());
        assert!(!rect_fully_covered_by_occluders(target, &[left]));
        assert!(rect_fully_covered_by_occluders(target, &[left, right]));

        // A 1px gap leaves the underlying window visible (never falsely occluded).
        let right_with_gap = Rectangle::new((1281, 0).into(), (1279, 1440).into());
        assert!(!rect_fully_covered_by_occluders(
            target,
            &[left, right_with_gap]
        ));
    }
}
