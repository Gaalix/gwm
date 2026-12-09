//! Interactive window pointer grabs delegating seam mapping & live auto-rescaling to `gwm-core`.

use std::time::{Duration, Instant};

use gwm_core::{
    IpcEvent, LogicalPoint, LogicalRect, OutputId, SNAP_PILL_TRIGGER_HEIGHT, SnapPreset, SsdLayout,
    SsdResizeEdge, WindowId, WindowMode, rescale_window_for_output_transition,
};
use smithay::backend::input::ButtonState;
use smithay::desktop::Window;
use smithay::input::Seat;
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, CursorIcon, CursorImageStatus, GestureHoldBeginEvent,
    GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
    GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData,
    MotionEvent, PointerGrab, PointerInnerHandle, RelativeMotionEvent,
};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::utils::{Logical, Point, Rectangle, Serial};
use smithay::wayland::shell::xdg::ToplevelSurface;
use smithay::xwayland::xwm::ResizeEdge as X11ResizeEdge;
use tracing::{debug, warn};

use crate::state::{
    CompositorState, SPLIT_GAP_PX, from_smithay_point, round_to_i32, to_smithay_point,
};

/// Minimum interactive resize dimensions in logical pixels.
const MIN_RESIZE_WIDTH: i32 = 160;
const MIN_RESIZE_HEIGHT: i32 = 120;
/// Minimum pointer movement (logical pixels) before a maximized/snapped titlebar press un-maximizes.
const DRAG_UNMAXIMIZE_THRESHOLD_PX: f64 = 4.0;
/// Lower bound for interactive resize configure pacing (`4 ms`, matching ~240 Hz).
const MIN_RESIZE_CONFIGURE_INTERVAL: Duration = Duration::from_millis(4);
/// Ceiling before dispatching a new resize configure even if a slow client hasn't acked the prior one.
const MAX_RESIZE_CONFIGURE_WAIT: Duration = Duration::from_millis(16);

/// Pure pacing predicate for interactive resize `xdg_toplevel::configure` / `X11` updates.
///
/// Dispatches immediately on the first change (`last_configure_at.is_none()`), then paces
/// subsequent configures to at most once per `min_interval` (typically the owning output's
/// refresh period, clamped to `[4 ms, 16 ms]`), waiting up to `MAX_RESIZE_CONFIGURE_WAIT`
/// while a Wayland client still has an unacknowledged configure in flight.
#[must_use]
pub(crate) fn should_dispatch_resize_configure(
    now: Instant,
    last_configure_at: Option<Instant>,
    min_interval: Duration,
    client_has_pending_configure: bool,
) -> bool {
    let Some(last) = last_configure_at else {
        return true;
    };
    let elapsed = now.saturating_duration_since(last);
    if elapsed < min_interval {
        return false;
    }
    !client_has_pending_configure || elapsed >= MAX_RESIZE_CONFIGURE_WAIT
}

/// Computes the refresh-paced minimum configure interval for an output refresh rate in millihertz.
#[must_use]
pub(crate) fn resize_configure_interval_for_refresh(refresh_mhz: u32) -> Duration {
    if refresh_mhz == 0 {
        return Duration::from_millis(8);
    }
    let period = Duration::from_nanos(1_000_000_000_000 / u64::from(refresh_mhz));
    period.clamp(MIN_RESIZE_CONFIGURE_INTERVAL, MAX_RESIZE_CONFIGURE_WAIT)
}

/// Linux evdev button codes used by `PointerGrab::button` (`BTN_LEFT`, `BTN_RIGHT`, `BTN_MIDDLE`).
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

/// Translates an X11 `_NET_WM_MOVERESIZE` button number (`1` = Left, `2` = Middle, `3` = Right)
/// into the matching Linux evdev button code (`BTN_LEFT`, `BTN_MIDDLE`, `BTN_RIGHT`).
///
/// Already-evdev codes (`>= 0x100`) are returned unchanged; `0` (unspecified) and unknown
/// X11 button indices return `None`.
#[must_use]
pub(crate) const fn x11_button_to_evdev(x11_button: u32) -> Option<u32> {
    match x11_button {
        1 => Some(BTN_LEFT),
        2 => Some(BTN_MIDDLE),
        3 => Some(BTN_RIGHT),
        b if b >= 0x100 => Some(b),
        _ => None,
    }
}

/// Protocol-agnostic interactive resize edge bitmask supporting both `xdg_toplevel` and `X11Wm`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub(crate) struct ResizeEdges(u8);

impl ResizeEdges {
    pub(crate) const NONE: Self = Self(0);
    pub(crate) const TOP: Self = Self(1 << 0);
    pub(crate) const BOTTOM: Self = Self(1 << 1);
    pub(crate) const LEFT: Self = Self(1 << 2);
    pub(crate) const RIGHT: Self = Self(1 << 3);

    #[must_use]
    pub(crate) const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[must_use]
    pub(crate) const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }

    /// Maps the active resize edge/corner combination to its directional [`CursorIcon`].
    #[must_use]
    pub(crate) const fn cursor_icon(self) -> CursorIcon {
        match (
            self.contains(Self::TOP),
            self.contains(Self::BOTTOM),
            self.contains(Self::LEFT),
            self.contains(Self::RIGHT),
        ) {
            (true, false, true, false) => CursorIcon::NwResize,
            (true, false, false, true) => CursorIcon::NeResize,
            (false, true, true, false) => CursorIcon::SwResize,
            (false, true, false, true) => CursorIcon::SeResize,
            (true, false, false, false) => CursorIcon::NResize,
            (false, true, false, false) => CursorIcon::SResize,
            (false, false, true, false) => CursorIcon::WResize,
            (false, false, false, true) => CursorIcon::EResize,
            _ => CursorIcon::Default,
        }
    }
}

impl From<xdg_toplevel::ResizeEdge> for ResizeEdges {
    fn from(edge: xdg_toplevel::ResizeEdge) -> Self {
        match edge {
            xdg_toplevel::ResizeEdge::Top => Self::TOP,
            xdg_toplevel::ResizeEdge::Bottom => Self::BOTTOM,
            xdg_toplevel::ResizeEdge::Left => Self::LEFT,
            xdg_toplevel::ResizeEdge::TopLeft => Self::TOP.union(Self::LEFT),
            xdg_toplevel::ResizeEdge::BottomLeft => Self::BOTTOM.union(Self::LEFT),
            xdg_toplevel::ResizeEdge::Right => Self::RIGHT,
            xdg_toplevel::ResizeEdge::TopRight => Self::TOP.union(Self::RIGHT),
            xdg_toplevel::ResizeEdge::BottomRight => Self::BOTTOM.union(Self::RIGHT),
            _ => Self::NONE,
        }
    }
}

impl From<X11ResizeEdge> for ResizeEdges {
    fn from(edge: X11ResizeEdge) -> Self {
        match edge {
            X11ResizeEdge::Top => Self::TOP,
            X11ResizeEdge::Bottom => Self::BOTTOM,
            X11ResizeEdge::Left => Self::LEFT,
            X11ResizeEdge::TopLeft => Self::TOP.union(Self::LEFT),
            X11ResizeEdge::BottomLeft => Self::BOTTOM.union(Self::LEFT),
            X11ResizeEdge::Right => Self::RIGHT,
            X11ResizeEdge::TopRight => Self::TOP.union(Self::RIGHT),
            X11ResizeEdge::BottomRight => Self::BOTTOM.union(Self::RIGHT),
        }
    }
}

impl From<SsdResizeEdge> for ResizeEdges {
    fn from(edge: SsdResizeEdge) -> Self {
        match edge {
            SsdResizeEdge::Top => Self::TOP,
            SsdResizeEdge::Bottom => Self::BOTTOM,
            SsdResizeEdge::Left => Self::LEFT,
            SsdResizeEdge::Right => Self::RIGHT,
            SsdResizeEdge::TopLeft => Self::TOP.union(Self::LEFT),
            SsdResizeEdge::TopRight => Self::TOP.union(Self::RIGHT),
            SsdResizeEdge::BottomLeft => Self::BOTTOM.union(Self::LEFT),
            SsdResizeEdge::BottomRight => Self::BOTTOM.union(Self::RIGHT),
        }
    }
}

/// Selects the nearest horizontal + vertical resize edges for a compositor-initiated
/// `Super + Right-Click` resize from the pointer's quadrant relative to `rect`'s center.
#[must_use]
pub(crate) fn pick_quadrant_resize_edges(rect: LogicalRect, point: LogicalPoint) -> ResizeEdges {
    let center_x = f64::from(rect.x) + f64::from(rect.w) * 0.5;
    let center_y = f64::from(rect.y) + f64::from(rect.h) * 0.5;
    let horizontal = if point.x < center_x {
        ResizeEdges::LEFT
    } else {
        ResizeEdges::RIGHT
    };
    let vertical = if point.y < center_y {
        ResizeEdges::TOP
    } else {
        ResizeEdges::BOTTOM
    };
    horizontal.union(vertical)
}

/// Optional size bounds (e.g. from X11 `WM_NORMAL_HINTS`) applied during interactive resize.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ResizeConstraints {
    pub(crate) min_width: Option<i32>,
    pub(crate) min_height: Option<i32>,
    pub(crate) max_width: Option<i32>,
    pub(crate) max_height: Option<i32>,
}

/// Vertical exit margin (px) below the top snap/pill trigger band required before a drag that
/// *started* inside the top band (e.g. pulling a maximized or `y = 0` floating window down by its
/// titlebar) re-enables top-edge `Maximize` snapping and the Snap Layouts pill.
const TOP_SNAP_EXIT_MARGIN_PX: f64 = 8.0;

/// Interactive pointer grab that moves a window across the dual-monitor topology and
/// rescales its geometry in real time when crossing the bezel seam.
pub(crate) struct MoveWindowGrab {
    start_data: GrabStartData<CompositorState>,
    window_id: WindowId,
    window: Window,
    initial_output: OutputId,
    current_output: OutputId,
    window_rect: LogicalRect,
    /// Pre-drag floating bounds preserved when the drag ends in a snap/maximize drop on the same
    /// output (so dragging a window to the top bezel to maximize never pins `floating_rect.y = 0`).
    saved_floating_rect: LogicalRect,
    grab_offset_x: f64,
    grab_offset_y: f64,
    /// Pointer origin where the move grab began (used to gate un-maximize & snap on a real drag).
    start_pointer: LogicalPoint,
    /// `true` once the pointer has moved at least [`DRAG_UNMAXIMIZE_THRESHOLD_PX`] from
    /// `start_pointer` (so plain clicks near screen edges never arm snap drop zones).
    drag_started: bool,
    /// `true` when the grabbed window started maximized/fullscreen/snapped and has not yet
    /// crossed [`DRAG_UNMAXIMIZE_THRESHOLD_PX`] (so plain titlebar clicks & double-clicks never
    /// prematurely un-maximize the window).
    pending_unmaximize: bool,
    /// `true` while top-edge `Maximize` snap and the top-center pill are suppressed because the
    /// drag began inside the top trigger band (dragging a maximized or top-aligned window down).
    suppress_top_snap: bool,
}

/// Interactive pointer grab that resizes either an `xdg_toplevel` or `X11Surface` window.
pub(crate) struct ResizeWindowGrab {
    start_data: GrabStartData<CompositorState>,
    window_id: WindowId,
    window: Window,
    edges: ResizeEdges,
    constraints: ResizeConstraints,
    initial_rect: LogicalRect,
    current_rect: LogicalRect,
    last_configured_rect: LogicalRect,
    last_configure_at: Option<Instant>,
    min_configure_interval: Duration,
    initial_pointer: LogicalPoint,
}

/// Starts an interactive move grab for `window_id` if the grab serial is valid.
pub(crate) fn begin_interactive_move(
    state: &mut CompositorState,
    seat: &Seat<CompositorState>,
    window_id: WindowId,
    serial: Serial,
) {
    let Some(pointer) = seat.get_pointer() else {
        return;
    };
    if !pointer.has_grab(serial) {
        return;
    }
    let Some(start_data) = pointer.grab_start_data() else {
        return;
    };
    start_move_grab_with_data(state, &pointer, window_id, start_data, serial);
}

/// Starts a compositor-initiated move grab (e.g. `Super + Left-Click` drag).
pub(crate) fn begin_compositor_move(
    state: &mut CompositorState,
    window_id: WindowId,
    button: u32,
    serial: Serial,
) {
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };
    let start_data = GrabStartData {
        focus: None,
        button,
        location: to_smithay_point(state.pointer_location),
    };
    start_move_grab_with_data(state, &pointer, window_id, start_data, serial);
}

fn start_move_grab_with_data(
    state: &mut CompositorState,
    pointer: &smithay::input::pointer::PointerHandle<CompositorState>,
    window_id: WindowId,
    start_data: GrabStartData<CompositorState>,
    serial: Serial,
) {
    let Some(window) = state.desktop.windows.get(window_id).cloned() else {
        return;
    };
    let Some((output_id, mut current_rect)) = resolve_window_rect(state, window_id) else {
        return;
    };

    let pointer_pos = state.pointer_location;
    let Some((prior_mode, saved_floating_rect)) = state
        .core
        .windows
        .get(window_id)
        .map(|r| (r.mode, r.floating_rect))
    else {
        return;
    };
    let was_animating = state.animations.is_animating(window_id);
    let pending_unmaximize = match prior_mode {
        WindowMode::Floating(_) => {
            if !was_animating && let Some(outer) = state.window_outer_rect(window_id) {
                current_rect = outer;
            }
            false
        }
        WindowMode::Maximized | WindowMode::Fullscreen { .. } | WindowMode::Snapped(_) => true,
    };
    let saved_floating_rect = if matches!(prior_mode, WindowMode::Floating(_)) {
        current_rect
    } else {
        saved_floating_rect
    };
    let started_in_top_band = state
        .core
        .topology
        .get(output_id)
        .is_some_and(|out| pointer_in_top_snap_band(pointer_pos, out.usable_bounds, 0.0));
    let suppress_top_snap = pending_unmaximize || started_in_top_band;

    let grab = MoveWindowGrab {
        start_data,
        window_id,
        window,
        initial_output: output_id,
        current_output: output_id,
        window_rect: current_rect,
        saved_floating_rect,
        grab_offset_x: pointer_pos.x - f64::from(current_rect.x),
        grab_offset_y: pointer_pos.y - f64::from(current_rect.y),
        start_pointer: pointer_pos,
        drag_started: false,
        pending_unmaximize,
        suppress_top_snap,
    };

    crate::protocols::pointer_constraints::deactivate_active_constraint(state);
    state.animations.cancel(window_id);
    pointer.set_grab(state, grab, serial, smithay::input::pointer::Focus::Clear);
    state.grab_owns_cursor_mapping = true;
    state.active_drag_window = Some(window_id);
    state
        .cursor
        .set_status(CursorImageStatus::Named(CursorIcon::Grabbing));
    state.mark_pointer_outputs_dirty(state.pointer_location);
}

/// Starts an interactive resize grab for `window_id` if the Wayland grab serial is valid.
pub(crate) fn begin_interactive_resize(
    state: &mut CompositorState,
    seat: &Seat<CompositorState>,
    window_id: WindowId,
    serial: Serial,
    edges: xdg_toplevel::ResizeEdge,
) {
    let Some(pointer) = seat.get_pointer() else {
        return;
    };
    if !pointer.has_grab(serial) {
        return;
    }
    let Some(start_data) = pointer.grab_start_data() else {
        return;
    };
    start_resize_grab_with_data(
        state,
        &pointer,
        window_id,
        start_data,
        serial,
        ResizeEdges::from(edges),
    );
}

/// Starts a compositor-initiated resize grab (e.g. SSD border/corner drag or `Super + Right-Click`).
pub(crate) fn begin_compositor_resize(
    state: &mut CompositorState,
    window_id: WindowId,
    button: u32,
    serial: Serial,
    edges: ResizeEdges,
) {
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };
    let start_data = GrabStartData {
        focus: None,
        button,
        location: to_smithay_point(state.pointer_location),
    };
    start_resize_grab_with_data(state, &pointer, window_id, start_data, serial, edges);
}

/// Starts a compositor-initiated `Super + Right-Click` resize grab on any floating or snapped
/// window, choosing the nearest corner edges from the pointer quadrant relative to window center.
///
/// Returns `true` when a resize grab was initiated, or `false` for non-resizable modes
/// (`Maximized` / `Fullscreen`) or unknown windows.
pub(crate) fn begin_compositor_quadrant_resize(
    state: &mut CompositorState,
    window_id: WindowId,
    button: u32,
    serial: Serial,
) -> bool {
    let Some(mode) = state.core.windows.get(window_id).map(|r| r.mode) else {
        return false;
    };
    if !matches!(mode, WindowMode::Floating(_) | WindowMode::Snapped(_)) {
        return false;
    }
    let Some(outer_rect) = state
        .window_outer_rect(window_id)
        .or_else(|| resolve_window_rect(state, window_id).map(|(_, rect)| rect))
    else {
        return false;
    };
    let edges = pick_quadrant_resize_edges(outer_rect, state.pointer_location);
    begin_compositor_resize(state, window_id, button, serial, edges);
    true
}

/// Starts an interactive move grab for an X11 window (`XwmHandler::move_request`),
/// translating X11 `_NET_WM_MOVERESIZE` button numbers (`1`/`2`/`3`, or `0` for unspecified)
/// to Linux evdev button codes.
pub(crate) fn begin_x11_move(
    state: &mut CompositorState,
    window_id: WindowId,
    x11_button: u32,
    serial: Serial,
) {
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };
    let Some(start_data) = resolve_x11_grab_start_data(
        &pointer,
        x11_button,
        &state.pressed_pointer_buttons,
        to_smithay_point(state.pointer_location),
    ) else {
        debug!(
            ?window_id,
            x11_button, "ignoring X11 move request with no active button"
        );
        return;
    };
    if state.core.windows.focused() != Some(window_id)
        && !state.has_exclusive_layer_focus()
        && !state.is_session_locked()
    {
        state.raise_and_focus_window(window_id, serial);
    }
    start_move_grab_with_data(state, &pointer, window_id, start_data, serial);
}

/// Starts an interactive resize grab for an X11 window (`XwmHandler::resize_request`),
/// translating X11 `_NET_WM_MOVERESIZE` button numbers (`1`/`2`/`3`, or `0` for unspecified)
/// to Linux evdev button codes.
pub(crate) fn begin_x11_resize(
    state: &mut CompositorState,
    window_id: WindowId,
    x11_button: u32,
    serial: Serial,
    edges: X11ResizeEdge,
) {
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };
    let Some(start_data) = resolve_x11_grab_start_data(
        &pointer,
        x11_button,
        &state.pressed_pointer_buttons,
        to_smithay_point(state.pointer_location),
    ) else {
        debug!(
            ?window_id,
            x11_button, "ignoring X11 resize request with no active button"
        );
        return;
    };
    if state.core.windows.focused() != Some(window_id)
        && !state.has_exclusive_layer_focus()
        && !state.is_session_locked()
    {
        state.raise_and_focus_window(window_id, serial);
    }
    start_resize_grab_with_data(
        state,
        &pointer,
        window_id,
        start_data,
        serial,
        ResizeEdges::from(edges),
    );
}

/// Pure button resolution policy for X11 `_NET_WM_MOVERESIZE` requests.
///
/// - Honors EWMH `button == 0` (unspecified button) using either the pointer's active
///   `ClickGrab` button or a currently physically pressed pointer button (preferring `BTN_LEFT`).
/// - Rejects delayed requests arriving after all pointer buttons have already been released,
///   preventing stuck move/resize grabs on high-latency X11/CEF apps like Steam.
#[must_use]
pub(crate) fn resolve_x11_grab_button(
    x11_button: u32,
    grab_start_button: Option<u32>,
    pressed_buttons: &[u32],
) -> Option<u32> {
    let translated = x11_button_to_evdev(x11_button);
    if let Some(active_btn) = grab_start_button {
        return match translated {
            Some(req_btn) if pressed_buttons.is_empty() || pressed_buttons.contains(&req_btn) => {
                Some(req_btn)
            }
            None | Some(_) => Some(active_btn),
        };
    }

    match translated {
        Some(req_btn) if pressed_buttons.contains(&req_btn) => Some(req_btn),
        Some(_) => None,
        None if pressed_buttons.contains(&BTN_LEFT) => Some(BTN_LEFT),
        None => pressed_buttons.last().copied(),
    }
}

/// Resolves safe evdev [`GrabStartData`] for an X11 `_NET_WM_MOVERESIZE` request, preferring
/// the pointer's live `grab_start_data()` when available and translating X11 button indices so
/// release events (`0x110`/`0x111`/`0x112`) always cleanly end the grab.
fn resolve_x11_grab_start_data(
    pointer: &smithay::input::pointer::PointerHandle<CompositorState>,
    x11_button: u32,
    pressed_buttons: &[u32],
    fallback_location: Point<f64, Logical>,
) -> Option<GrabStartData<CompositorState>> {
    let existing = pointer.grab_start_data();
    let button = resolve_x11_grab_button(
        x11_button,
        existing.as_ref().map(|d| d.button),
        pressed_buttons,
    )?;

    Some(match existing {
        Some(data) => GrabStartData {
            focus: data.focus,
            button,
            location: data.location,
        },
        None => GrabStartData {
            focus: None,
            button,
            location: fallback_location,
        },
    })
}

fn start_resize_grab_with_data(
    state: &mut CompositorState,
    pointer: &smithay::input::pointer::PointerHandle<CompositorState>,
    window_id: WindowId,
    start_data: GrabStartData<CompositorState>,
    serial: Serial,
    edges: ResizeEdges,
) {
    let Some(window) = state.desktop.windows.get(window_id).cloned() else {
        return;
    };
    if state
        .core
        .windows
        .get(window_id)
        .is_some_and(|r| matches!(r.mode, WindowMode::Fullscreen { .. }))
    {
        return;
    }
    let Some((_, mut initial_rect)) = resolve_window_rect(state, window_id) else {
        return;
    };
    if state
        .core
        .windows
        .get(window_id)
        .is_some_and(|r| matches!(r.mode, WindowMode::Floating(_)))
        && let Some(outer) = state.window_outer_rect(window_id)
    {
        initial_rect = outer;
    }

    if let Some(toplevel) = window.toplevel() {
        set_resizing_flag(toplevel, true);
    }

    let titlebar_h = state
        .window_ssd_layout(window_id)
        .map_or(0, |layout| layout.titlebar_height());
    let constraints = window_resize_constraints(&window, titlebar_h);
    let min_configure_interval = state
        .core
        .windows
        .get(window_id)
        .and_then(|rec| state.core.topology.get(rec.output))
        .map_or(Duration::from_millis(8), |out| {
            resize_configure_interval_for_refresh(out.spec.refresh_mhz)
        });
    let grab = ResizeWindowGrab {
        start_data,
        window_id,
        window,
        edges,
        constraints,
        initial_rect,
        current_rect: initial_rect,
        last_configured_rect: initial_rect,
        last_configure_at: None,
        min_configure_interval,
        initial_pointer: state.pointer_location,
    };
    crate::protocols::pointer_constraints::deactivate_active_constraint(state);
    state.animations.cancel(window_id);
    pointer.set_grab(state, grab, serial, smithay::input::pointer::Focus::Clear);
    state.grab_owns_cursor_mapping = true;
    state.active_resize_window = Some(window_id);
    state
        .cursor
        .set_status(CursorImageStatus::Named(edges.cursor_icon()));
    state.mark_pointer_outputs_dirty(state.pointer_location);
}

/// Extracts optional min/max outer-frame resize bounds for `window` (honoring both Wayland
/// `xdg_toplevel` `min_size`/`max_size` and X11 `WM_NORMAL_HINTS`, offset by `titlebar_h` when
/// server-side decorated).
fn window_resize_constraints(window: &Window, titlebar_h: i32) -> ResizeConstraints {
    let (min, max) = crate::state::window_min_max_sizes(window);
    ResizeConstraints {
        min_width: (min.w > 0).then_some(min.w),
        min_height: (min.h > 0).then(|| min.h.saturating_add(titlebar_h)),
        max_width: (max.w > 0).then_some(max.w),
        max_height: (max.h > 0).then(|| max.h.saturating_add(titlebar_h)),
    }
}

/// Pushes an updated logical geometry to an `X11Surface` (skipping override-redirect windows)
/// so X11 clients know their exact root-window `(x, y, w, h)` for popups, menus, and tooltips.
pub(crate) fn sync_x11_window_geometry(window: &Window, rect: LogicalRect) {
    let Some(x11) = window.x11_surface() else {
        return;
    };
    if x11.is_override_redirect() {
        return;
    }
    let smithay_rect = Rectangle::<i32, Logical>::new(
        (rect.x, rect.y).into(),
        (rect.w.max(1), rect.h.max(1)).into(),
    );
    if let Err(err) = x11.configure(smithay_rect) {
        warn!(
            window_id = x11.window_id(),
            ?rect,
            %err,
            "failed to configure X11Surface geometry during interactive grab"
        );
    }
}

/// Pure interactive resize geometry calculation shared across Wayland `xdg_toplevel` and X11 windows.
#[must_use]
pub(crate) fn compute_resize_rect(
    initial_rect: LogicalRect,
    edges: ResizeEdges,
    dx: i32,
    dy: i32,
    constraints: ResizeConstraints,
) -> LogicalRect {
    let min_w = constraints
        .min_width
        .map_or(MIN_RESIZE_WIDTH, |w| w.max(MIN_RESIZE_WIDTH));
    let min_h = constraints
        .min_height
        .map_or(MIN_RESIZE_HEIGHT, |h| h.max(MIN_RESIZE_HEIGHT));
    let clamp_w = |w: i32| {
        let lo = w.max(min_w);
        constraints.max_width.map_or(lo, |hi| lo.min(hi.max(min_w)))
    };
    let clamp_h = |h: i32| {
        let lo = h.max(min_h);
        constraints
            .max_height
            .map_or(lo, |hi| lo.min(hi.max(min_h)))
    };

    let mut rect = initial_rect;
    if edges.contains(ResizeEdges::RIGHT) {
        rect.w = clamp_w(rect.w.saturating_add(dx));
    } else if edges.contains(ResizeEdges::LEFT) {
        let new_w = clamp_w(rect.w.saturating_sub(dx));
        rect.x = rect.right().saturating_sub(new_w);
        rect.w = new_w;
    }

    if edges.contains(ResizeEdges::BOTTOM) {
        rect.h = clamp_h(rect.h.saturating_add(dy));
    } else if edges.contains(ResizeEdges::TOP) {
        let new_h = clamp_h(rect.h.saturating_sub(dy));
        rect.y = rect.bottom().saturating_sub(new_h);
        rect.h = new_h;
    }

    rect
}

fn resolve_window_rect(
    state: &CompositorState,
    window_id: WindowId,
) -> Option<(OutputId, LogicalRect)> {
    let record = state.core.windows.get(window_id)?;
    let output_record = state.core.topology.get(record.output)?;
    let rect = record.effective_rect_on(output_record, SPLIT_GAP_PX);
    Some((record.output, rect))
}

fn set_resizing_flag(toplevel: &ToplevelSurface, resizing: bool) {
    toplevel.with_pending_state(|state| {
        if resizing {
            state.states.set(xdg_toplevel::State::Resizing);
        } else {
            state.states.unset(xdg_toplevel::State::Resizing);
        }
    });
    if toplevel.is_initial_configure_sent() {
        toplevel.send_configure();
    }
}

/// Result of a single interactive move step given an already-mapped pointer position.
#[derive(Copy, Clone, Debug, PartialEq)]
struct MoveStepOutcome {
    rect: LogicalRect,
    output: OutputId,
    grab_offset_x: f64,
    grab_offset_y: f64,
    rescaled: bool,
}

fn compute_move_step(
    topology: &gwm_core::Topology,
    current_output: OutputId,
    window_rect: LogicalRect,
    grab_offset_x: f64,
    grab_offset_y: f64,
    new_pointer: LogicalPoint,
) -> MoveStepOutcome {
    let translated = LogicalRect::new(
        round_to_i32(new_pointer.x - grab_offset_x),
        round_to_i32(new_pointer.y - grab_offset_y),
        window_rect.w,
        window_rect.h,
    );

    let target_output = topology
        .output_at(new_pointer)
        .map_or(current_output, |(id, _)| id);

    if target_output != current_output
        && let Some((from_bounds, to_bounds)) = topology
            .get(current_output)
            .zip(topology.get(target_output))
            .map(|(from_out, to_out)| (from_out.usable_bounds, to_out.usable_bounds))
    {
        let rescaled =
            rescale_window_for_output_transition(translated, new_pointer, from_bounds, to_bounds);
        return MoveStepOutcome {
            rect: rescaled,
            output: target_output,
            grab_offset_x: new_pointer.x - f64::from(rescaled.x),
            grab_offset_y: new_pointer.y - f64::from(rescaled.y),
            rescaled: true,
        };
    }

    MoveStepOutcome {
        rect: translated,
        output: current_output,
        grab_offset_x,
        grab_offset_y,
        rescaled: false,
    }
}

/// Restores a maximized/fullscreen window to its saved floating size on drag start,
/// keeping the pointer anchored proportionally across the titlebar and clamping within
/// `usable_bounds` so dragging out of maximized mode never drags a 100%-screen rect.
fn unmaximize_rect_for_drag(
    maximized_rect: LogicalRect,
    saved_floating: LogicalRect,
    usable_bounds: LogicalRect,
    pointer_pos: LogicalPoint,
) -> LogicalRect {
    let restored = saved_floating.clamp_position_within(usable_bounds);
    let max_w = f64::from(maximized_rect.w.max(1));
    let rel_x = ((pointer_pos.x - f64::from(maximized_rect.x)) / max_w).clamp(0.0, 1.0);
    let offset_y = (pointer_pos.y - f64::from(maximized_rect.y))
        .clamp(0.0, f64::from(restored.h.saturating_sub(1).max(0)));

    let anchored_x = round_to_i32(pointer_pos.x - rel_x * f64::from(restored.w));
    let anchored_y = round_to_i32(pointer_pos.y - offset_y);
    LogicalRect::new(anchored_x, anchored_y, restored.w, restored.h)
        .clamp_position_within(usable_bounds)
}

/// Returns `true` when `pointer` lies inside the top snap/pill trigger band of `usable_bounds`
/// (expanded downward by `extra_margin_px` for hysteresis before re-enabling top-edge snap).
#[must_use]
fn pointer_in_top_snap_band(
    pointer: LogicalPoint,
    usable_bounds: LogicalRect,
    extra_margin_px: f64,
) -> bool {
    pointer.y
        <= f64::from(usable_bounds.y.saturating_add(SNAP_PILL_TRIGGER_HEIGHT)) + extra_margin_px
}

/// Computes the preserved floating rectangle to store when a dragged window drops into a snap or
/// maximize zone, keeping the pre-drag floating bounds on same-output snaps (so dragging to the
/// top bezel never pins `floating_rect.y = 0`) and keeping cross-output snaps comfortably inside
/// the target monitor's usable bounds.
#[must_use]
fn preserved_floating_rect_for_snap_drop(
    initial_output: OutputId,
    target_output: OutputId,
    saved_floating_rect: LogicalRect,
    current_drag_rect: LogicalRect,
    usable_bounds: LogicalRect,
) -> LogicalRect {
    let base = if target_output == initial_output {
        saved_floating_rect
    } else {
        current_drag_rect
    };
    let clamped = clamp_floating_on_drop(base, usable_bounds).clamp_position_within(usable_bounds);
    if target_output != initial_output && clamped.y <= usable_bounds.y + SNAP_PILL_TRIGGER_HEIGHT {
        let centered_x = usable_bounds
            .x
            .saturating_add(usable_bounds.w.saturating_sub(clamped.w) / 2);
        let centered_y = usable_bounds
            .y
            .saturating_add(usable_bounds.h.saturating_sub(clamped.h) / 2);
        LogicalRect::new(centered_x, centered_y, clamped.w, clamped.h)
            .clamp_position_within(usable_bounds)
    } else {
        clamped
    }
}

/// Ensures a dropped floating window fits within the output's usable dimensions and its top
/// edge does not remain tucked behind a top exclusive-zone panel (such as Waybar on `HDMI-A-1`).
fn clamp_floating_on_drop(rect: LogicalRect, usable_bounds: LogicalRect) -> LogicalRect {
    let w = rect.w.clamp(1, usable_bounds.w.max(1));
    let h = rect.h.clamp(1, usable_bounds.h.max(1));
    let y = rect.y.max(usable_bounds.y);
    LogicalRect::new(rect.x, y, w, h)
}

impl MoveWindowGrab {
    fn update_drag_snap_state(
        &mut self,
        data: &mut CompositorState,
        output: OutputId,
        new_pointer: LogicalPoint,
    ) {
        if !self.drag_started {
            return;
        }
        if self.suppress_top_snap {
            let exited_top_band = output != self.initial_output
                || data.core.topology.get(output).is_some_and(|out| {
                    !pointer_in_top_snap_band(
                        new_pointer,
                        out.usable_bounds,
                        TOP_SNAP_EXIT_MARGIN_PX,
                    )
                });
            if exited_top_band {
                self.suppress_top_snap = false;
            }
        }
        data.update_drag_snap_with_options(output, new_pointer, self.suppress_top_snap);
    }
}

impl PointerGrab<CompositorState> for MoveWindowGrab {
    fn motion(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        _focus: Option<(
            <CompositorState as smithay::input::SeatHandler>::PointerFocus,
            Point<f64, Logical>,
        )>,
        event: &MotionEvent,
    ) {
        // `input.rs` performs the single authoritative pointer mapping (direct 1:1 host
        // coordinates in nested `--winit`, or `Topology::map_cursor_move` for relative `--udev`).
        let new_pointer = from_smithay_point(event.location);
        data.pointer_location = new_pointer;
        handle.motion(data, None, event);

        let dist =
            (new_pointer.x - self.start_pointer.x).hypot(new_pointer.y - self.start_pointer.y);
        if !self.drag_started && dist >= DRAG_UNMAXIMIZE_THRESHOLD_PX {
            self.drag_started = true;
        }

        if self.pending_unmaximize {
            if !self.drag_started {
                return;
            }
            self.pending_unmaximize = false;
            let bounds = data
                .core
                .topology
                .get(self.current_output)
                .map_or(self.window_rect, |out| out.usable_bounds);
            if let Some(record) = data.core.windows.get_mut(self.window_id) {
                let restored = unmaximize_rect_for_drag(
                    self.window_rect,
                    record.floating_rect,
                    bounds,
                    self.start_pointer,
                );
                self.window_rect = restored;
                self.grab_offset_x = self.start_pointer.x - f64::from(restored.x);
                self.grab_offset_y = self.start_pointer.y - f64::from(restored.y);
                record.mode = WindowMode::Floating(restored);
                record.floating_rect = restored;
                data.apply_window_rect(self.window_id, restored, WindowMode::Floating(restored));
            }
        }

        let prev_rect = self.window_rect;
        let prev_output = self.current_output;
        let step = compute_move_step(
            &data.core.topology,
            self.current_output,
            self.window_rect,
            self.grab_offset_x,
            self.grab_offset_y,
            new_pointer,
        );

        self.window_rect = step.rect;
        self.current_output = step.output;
        self.grab_offset_x = step.grab_offset_x;
        self.grab_offset_y = step.grab_offset_y;

        if let Some(record) = data.core.windows.get_mut(self.window_id) {
            record.output = step.output;
            record.mode = WindowMode::Floating(step.rect);
            record.floating_rect = step.rect;
        }

        if step.rescaled {
            data.apply_window_rect(self.window_id, step.rect, WindowMode::Floating(step.rect));
            debug!(
                window_id = ?self.window_id,
                ?prev_output,
                target_output = ?step.output,
                rescaled = ?step.rect,
                "live auto-rescaled dragged window across monitor seam"
            );
        } else if step.rect != prev_rect || step.output != prev_output {
            let content_rect = SsdLayout::compute(
                step.rect,
                data.window_has_ssd(self.window_id),
                WindowMode::Floating(step.rect),
            )
            .content_rect;
            data.mark_output_dirty(prev_output);
            data.mark_output_dirty(step.output);
            data.mark_rect_outputs_dirty(Rectangle::new(
                (prev_rect.x, prev_rect.y).into(),
                (prev_rect.w.max(1), prev_rect.h.max(1)).into(),
            ));
            data.desktop.space.map_element(
                self.window.clone(),
                (content_rect.x, content_rect.y),
                false,
            );
            data.mark_rect_outputs_dirty(Rectangle::new(
                (step.rect.x, step.rect.y).into(),
                (step.rect.w.max(1), step.rect.h.max(1)).into(),
            ));
            sync_x11_window_geometry(&self.window, content_rect);
        }

        self.update_drag_snap_state(data, step.output, new_pointer);
    }

    fn relative_motion(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        focus: Option<(
            <CompositorState as smithay::input::SeatHandler>::PointerFocus,
            Point<f64, Logical>,
        )>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, focus, event);
    }

    fn button(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);
        if event.state == ButtonState::Released && event.button == self.start_data.button {
            // Pass `restore_focus = false` so `input.rs` refreshes focus at the post-drag
            // pointer position instead of restoring stale pre-drag coordinates.
            handle.unset_grab(self, data, event.serial, event.time, false);
        }
    }

    fn axis(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        details: AxisFrame,
    ) {
        handle.axis(data, details);
    }

    fn frame(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
    ) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        event: &GestureSwipeBeginEvent,
    ) {
        handle.gesture_swipe_begin(data, event);
    }

    fn gesture_swipe_update(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        event: &GestureSwipeUpdateEvent,
    ) {
        handle.gesture_swipe_update(data, event);
    }

    fn gesture_swipe_end(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        event: &GestureSwipeEndEvent,
    ) {
        handle.gesture_swipe_end(data, event);
    }

    fn gesture_pinch_begin(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        event: &GesturePinchBeginEvent,
    ) {
        handle.gesture_pinch_begin(data, event);
    }

    fn gesture_pinch_update(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        event: &GesturePinchUpdateEvent,
    ) {
        handle.gesture_pinch_update(data, event);
    }

    fn gesture_pinch_end(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        event: &GesturePinchEndEvent,
    ) {
        handle.gesture_pinch_end(data, event);
    }

    fn gesture_hold_begin(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        event: &GestureHoldBeginEvent,
    ) {
        handle.gesture_hold_begin(data, event);
    }

    fn gesture_hold_end(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        event: &GestureHoldEndEvent,
    ) {
        handle.gesture_hold_end(data, event);
    }

    fn start_data(&self) -> &GrabStartData<CompositorState> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut CompositorState) {
        data.grab_owns_cursor_mapping = false;
        data.active_drag_window = None;
        data.cursor.set_status(CursorImageStatus::default_named());
        data.mark_pointer_outputs_dirty(data.pointer_location);

        if self.pending_unmaximize {
            let _ = data.finish_drag_snap();
            return;
        }

        if let Some((target_output, zone)) = data.finish_drag_snap() {
            if target_output != self.current_output {
                data.mark_output_dirty(self.current_output);
                data.mark_output_dirty(target_output);
                self.current_output = target_output;
            }
            let clamped_floating = data.core.topology.get(self.current_output).map_or(
                self.saved_floating_rect,
                |out| {
                    preserved_floating_rect_for_snap_drop(
                        self.initial_output,
                        target_output,
                        self.saved_floating_rect,
                        self.window_rect,
                        out.usable_bounds,
                    )
                },
            );
            let preset = zone.to_snap_preset();
            if let Some(record) = data.core.windows.get_mut(self.window_id) {
                record.output = self.current_output;
                record.floating_rect = clamped_floating;
                record.mode = match preset {
                    SnapPreset::Maximize => WindowMode::Maximized,
                    other => WindowMode::Snapped(other),
                };
            }
            let from_rect = self.window_rect;
            data.sync_window_to_space(self.window_id);
            if let Some(to_rect) = data.window_target_outer_rect(self.window_id) {
                data.animations.start_geometry(
                    self.window_id,
                    self.current_output,
                    from_rect,
                    to_rect,
                    Instant::now(),
                );
            }
            data.record_window_memory(self.window_id);
            if let Some(snap) = data.window_snapshot(self.window_id) {
                data.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
            }
            return;
        }

        if let Some(usable_bounds) = data
            .core
            .topology
            .get(self.current_output)
            .map(|out| out.usable_bounds)
        {
            let clamped = clamp_floating_on_drop(self.window_rect, usable_bounds);
            if clamped != self.window_rect {
                let size_changed =
                    clamped.w != self.window_rect.w || clamped.h != self.window_rect.h;
                self.window_rect = clamped;
                if let Some(record) = data.core.windows.get_mut(self.window_id) {
                    record.mode = WindowMode::Floating(clamped);
                    record.floating_rect = clamped;
                }
                if size_changed {
                    data.apply_window_rect(self.window_id, clamped, WindowMode::Floating(clamped));
                } else {
                    let content_rect = SsdLayout::compute(
                        clamped,
                        data.window_has_ssd(self.window_id),
                        WindowMode::Floating(clamped),
                    )
                    .content_rect;
                    data.desktop.space.map_element(
                        self.window.clone(),
                        (content_rect.x, content_rect.y),
                        false,
                    );
                    sync_x11_window_geometry(&self.window, content_rect);
                }
            }
        }

        data.record_window_memory(self.window_id);
        if let Some(snap) = data.window_snapshot(self.window_id) {
            data.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
        }
    }
}

impl PointerGrab<CompositorState> for ResizeWindowGrab {
    fn motion(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        _focus: Option<(
            <CompositorState as smithay::input::SeatHandler>::PointerFocus,
            Point<f64, Logical>,
        )>,
        event: &MotionEvent,
    ) {
        let current = from_smithay_point(event.location);
        data.pointer_location = current;
        handle.motion(data, None, event);

        let dx = round_to_i32(current.x - self.initial_pointer.x);
        let dy = round_to_i32(current.y - self.initial_pointer.y);

        let rect = compute_resize_rect(self.initial_rect, self.edges, dx, dy, self.constraints);
        if rect == self.current_rect {
            return;
        }
        self.current_rect = rect;

        if let Some(record) = data.core.windows.get_mut(self.window_id) {
            record.mode = WindowMode::Floating(rect);
            record.floating_rect = rect;
        }

        let now = Instant::now();
        let expected_content = SsdLayout::compute(
            self.last_configured_rect,
            data.window_has_ssd(self.window_id),
            WindowMode::Floating(self.last_configured_rect),
        )
        .content_rect;
        let expected_size = (expected_content.w.max(1), expected_content.h.max(1)).into();
        let client_has_pending_configure = if let Some(tl) = self.window.toplevel() {
            tl.current_state().size != Some(expected_size)
        } else if self.window.x11_surface().is_some() {
            // Apply the same adaptive back-pressure to slow X11/CEF clients (e.g. Steam) so
            // 240 Hz pointer motion does not flood XWayland with 250 swapchain reallocations/sec.
            self.window.bbox().size != expected_size
        } else {
            false
        };
        if should_dispatch_resize_configure(
            now,
            self.last_configure_at,
            self.min_configure_interval,
            client_has_pending_configure,
        ) {
            data.pending_resize_configure = None;
            self.last_configured_rect = rect;
            self.last_configure_at = Some(now);
            data.apply_window_rect(self.window_id, rect, WindowMode::Floating(rect));
        } else {
            data.pending_resize_configure = Some((self.window_id, rect));
            data.mark_window_outputs_dirty(self.window_id);
        }
    }

    fn relative_motion(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        focus: Option<(
            <CompositorState as smithay::input::SeatHandler>::PointerFocus,
            Point<f64, Logical>,
        )>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, focus, event);
    }

    fn button(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);
        if event.state == ButtonState::Released && event.button == self.start_data.button {
            // Pass `restore_focus = false` so `input.rs` refreshes focus at the post-drag
            // pointer position instead of restoring stale pre-drag coordinates.
            handle.unset_grab(self, data, event.serial, event.time, false);
        }
    }

    fn axis(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        details: AxisFrame,
    ) {
        handle.axis(data, details);
    }

    fn frame(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
    ) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        event: &GestureSwipeBeginEvent,
    ) {
        handle.gesture_swipe_begin(data, event);
    }

    fn gesture_swipe_update(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        event: &GestureSwipeUpdateEvent,
    ) {
        handle.gesture_swipe_update(data, event);
    }

    fn gesture_swipe_end(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        event: &GestureSwipeEndEvent,
    ) {
        handle.gesture_swipe_end(data, event);
    }

    fn gesture_pinch_begin(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        event: &GesturePinchBeginEvent,
    ) {
        handle.gesture_pinch_begin(data, event);
    }

    fn gesture_pinch_update(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        event: &GesturePinchUpdateEvent,
    ) {
        handle.gesture_pinch_update(data, event);
    }

    fn gesture_pinch_end(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        event: &GesturePinchEndEvent,
    ) {
        handle.gesture_pinch_end(data, event);
    }

    fn gesture_hold_begin(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        event: &GestureHoldBeginEvent,
    ) {
        handle.gesture_hold_begin(data, event);
    }

    fn gesture_hold_end(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        event: &GestureHoldEndEvent,
    ) {
        handle.gesture_hold_end(data, event);
    }

    fn start_data(&self) -> &GrabStartData<CompositorState> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut CompositorState) {
        data.grab_owns_cursor_mapping = false;
        if data.active_resize_window == Some(self.window_id) {
            data.active_resize_window = None;
        }
        data.cursor.set_status(CursorImageStatus::default_named());
        data.mark_pointer_outputs_dirty(data.pointer_location);
        if data
            .pending_resize_configure
            .is_some_and(|(wid, _)| wid == self.window_id)
        {
            data.pending_resize_configure = None;
        }
        if self.current_rect != self.last_configured_rect {
            self.last_configured_rect = self.current_rect;
            data.apply_window_rect(
                self.window_id,
                self.current_rect,
                WindowMode::Floating(self.current_rect),
            );
        }
        if let Some(toplevel) = self.window.toplevel() {
            set_resizing_flag(toplevel, false);
        } else {
            let content_rect = SsdLayout::compute(
                self.current_rect,
                data.window_has_ssd(self.window_id),
                WindowMode::Floating(self.current_rect),
            )
            .content_rect;
            sync_x11_window_geometry(&self.window, content_rect);
        }
        data.record_window_memory(self.window_id);
        if let Some(snap) = data.window_snapshot(self.window_id) {
            data.emit_ipc_event(&IpcEvent::WindowChanged { window: snap });
        }
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
mod tests {
    use gwm_core::{MonitorRole, Topology};

    use super::*;

    #[test]
    fn resize_configure_pacing_throttles_high_rate_motion_and_respects_pending_ack() {
        let interval_240 = resize_configure_interval_for_refresh(239_970);
        let interval_100 = resize_configure_interval_for_refresh(100_000);
        assert!(interval_240 >= Duration::from_millis(4));
        assert!(interval_240 <= Duration::from_millis(5));
        assert_eq!(interval_100, Duration::from_millis(10));

        let t0 = Instant::now();
        // First resize motion dispatches immediately.
        assert!(should_dispatch_resize_configure(
            t0,
            None,
            interval_240,
            false
        ));
        // Motion 1ms later (1000 Hz pointer) is throttled.
        assert!(!should_dispatch_resize_configure(
            t0 + Duration::from_millis(1),
            Some(t0),
            interval_240,
            false
        ));
        // After refresh interval with acked configure -> dispatches immediately.
        assert!(should_dispatch_resize_configure(
            t0 + Duration::from_millis(5),
            Some(t0),
            interval_240,
            false
        ));
        // After refresh interval with unacked configure -> waits until 16ms ceiling.
        assert!(!should_dispatch_resize_configure(
            t0 + Duration::from_millis(5),
            Some(t0),
            interval_240,
            true
        ));
        assert!(should_dispatch_resize_configure(
            t0 + Duration::from_millis(16),
            Some(t0),
            interval_240,
            true
        ));
    }

    #[test]
    fn move_step_rescales_across_seam_without_warping_pointer_or_anchor() {
        let mut topo = Topology::nested_dev();
        let (dp_id, _) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let (hdmi_id, _) = topo.output_by_role(MonitorRole::Secondary).unwrap();
        // Simulate 32px Waybar on HDMI-A-1 (960x540 at (1280, 90) -> usable y=122, h=508).
        topo.set_usable_bounds(hdmi_id, LogicalRect::new(1280, 122, 960, 508))
            .unwrap();

        let initial_rect = LogicalRect::new(900, 140, 800, 500);
        // Grabbed near horizontal center (x=1300 -> rel_x=0.5) and 20px down titlebar.
        let grab_offset_x = 400.0;
        let grab_offset_y = 20.0;

        // Cross into HDMI-A-1 at pointer (1284, 160) with zero Y-warp on pointer.
        let pointer_on_hdmi = LogicalPoint::new(1284.0, 160.0);
        let step = compute_move_step(
            &topo,
            dp_id,
            initial_rect,
            grab_offset_x,
            grab_offset_y,
            pointer_on_hdmi,
        );

        assert!(step.rescaled);
        assert_eq!(step.output, hdmi_id);
        assert!(step.rect.w < initial_rect.w);
        assert!(step.rect.h < initial_rect.h);

        // Relative grab anchor under the pointer stays preserved after rescaling.
        let rel_x = step.grab_offset_x / f64::from(step.rect.w);
        let rel_y = step.grab_offset_y / f64::from(step.rect.h);
        assert!((rel_x - 0.5).abs() < 0.02);
        assert!((rel_y - (20.0 / 500.0)).abs() < 0.02);

        // Subsequent drag inside HDMI-A-1 moves 1:1 with pointer without re-rescaling.
        let next_pointer = LogicalPoint::new(1500.0, 220.0);
        let next_step = compute_move_step(
            &topo,
            step.output,
            step.rect,
            step.grab_offset_x,
            step.grab_offset_y,
            next_pointer,
        );
        assert!(!next_step.rescaled);
        assert_eq!(next_step.output, hdmi_id);
        assert_eq!(
            next_step.rect.x,
            round_to_i32(next_pointer.x - step.grab_offset_x)
        );
        assert_eq!(
            next_step.rect.y,
            round_to_i32(next_pointer.y - step.grab_offset_y)
        );
    }

    #[test]
    fn drag_unmaximize_from_hdmi_to_dp1_restores_floating_and_fits_dp1() {
        let mut topo = Topology::nested_dev();
        let (dp_id, dp) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let dp_usable = dp.usable_bounds;
        let (hdmi_id, _) = topo.output_by_role(MonitorRole::Secondary).unwrap();
        let hdmi_usable = topo
            .set_usable_bounds(hdmi_id, LogicalRect::new(1280, 122, 960, 508))
            .unwrap();

        let saved_floating = LogicalRect::new(1360, 160, 672, 386);
        let pointer_on_hdmi = LogicalPoint::new(1760.0, 136.0);
        let restored =
            unmaximize_rect_for_drag(hdmi_usable, saved_floating, hdmi_usable, pointer_on_hdmi);
        assert_eq!(restored.w, saved_floating.w);
        assert_eq!(restored.h, saved_floating.h);
        assert!(restored.x >= hdmi_usable.x && restored.right() <= hdmi_usable.right());
        assert!(restored.y >= hdmi_usable.y && restored.bottom() <= hdmi_usable.bottom());

        // Drag the restored window across the seam onto DP-1.
        let grab_offset_x = pointer_on_hdmi.x - f64::from(restored.x);
        let grab_offset_y = pointer_on_hdmi.y - f64::from(restored.y);
        let step = compute_move_step(
            &topo,
            hdmi_id,
            restored,
            grab_offset_x,
            grab_offset_y,
            LogicalPoint::new(1200.0, 136.0),
        );
        assert!(step.rescaled);
        assert_eq!(step.output, dp_id);
        assert!(step.rect.w <= dp_usable.w);
        assert!(step.rect.h <= dp_usable.h);
    }

    #[test]
    fn dragging_full_hdmi_window_to_dp1_never_exceeds_dp1_bounds() {
        let mut topo = Topology::nested_dev();
        let (dp_id, dp) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let dp_usable = dp.usable_bounds;
        let (hdmi_id, _) = topo.output_by_role(MonitorRole::Secondary).unwrap();
        let hdmi_usable = topo
            .set_usable_bounds(hdmi_id, LogicalRect::new(1280, 122, 960, 508))
            .unwrap();

        // Even a full 960x508 floating window dragged from HDMI-A-1 -> DP-1 must stay <= 1280x720.
        let step = compute_move_step(
            &topo,
            hdmi_id,
            hdmi_usable,
            480.0,
            20.0,
            LogicalPoint::new(1200.0, 160.0),
        );
        assert!(step.rescaled);
        assert_eq!(step.output, dp_id);
        assert!(
            step.rect.w <= dp_usable.w,
            "rescaled width {} exceeded DP-1 width {}",
            step.rect.w,
            dp_usable.w
        );
        assert!(
            step.rect.h <= dp_usable.h,
            "rescaled height {} exceeded DP-1 height {}",
            step.rect.h,
            dp_usable.h
        );
    }

    #[test]
    fn clamp_floating_on_drop_caps_oversized_dimensions_and_top_bar() {
        let hdmi_usable = LogicalRect::new(1280, 122, 960, 508);
        let tucked = LogicalRect::new(1350, 96, 1100, 600);
        let clamped = clamp_floating_on_drop(tucked, hdmi_usable);
        assert_eq!(clamped, LogicalRect::new(1350, 122, 960, 508));

        let below_bar = LogicalRect::new(1350, 180, 560, 350);
        assert_eq!(clamp_floating_on_drop(below_bar, hdmi_usable), below_bar);
    }

    #[test]
    fn resize_edges_map_both_xdg_and_x11_and_respect_constraints() {
        assert_eq!(
            ResizeEdges::from(xdg_toplevel::ResizeEdge::TopLeft),
            ResizeEdges::from(X11ResizeEdge::TopLeft)
        );
        assert_eq!(
            ResizeEdges::from(xdg_toplevel::ResizeEdge::BottomRight),
            ResizeEdges::from(X11ResizeEdge::BottomRight)
        );
        assert_eq!(
            ResizeEdges::from(xdg_toplevel::ResizeEdge::None),
            ResizeEdges::NONE
        );

        let initial = LogicalRect::new(200, 150, 600, 400);

        // Bottom-right grow with max bounds from X11 WM_NORMAL_HINTS.
        let constraints = ResizeConstraints {
            min_width: Some(320),
            min_height: Some(240),
            max_width: Some(800),
            max_height: Some(500),
        };
        let grown = compute_resize_rect(
            initial,
            ResizeEdges::from(X11ResizeEdge::BottomRight),
            400,
            250,
            constraints,
        );
        assert_eq!(grown, LogicalRect::new(200, 150, 800, 500));

        // Top-left shrink anchors bottom-right corner and honors min_width/min_height.
        let shrunk = compute_resize_rect(
            initial,
            ResizeEdges::from(X11ResizeEdge::TopLeft),
            500,
            400,
            constraints,
        );
        assert_eq!(shrunk.right(), initial.right());
        assert_eq!(shrunk.bottom(), initial.bottom());
        assert_eq!(shrunk.w, 320);
        assert_eq!(shrunk.h, 240);

        // Default constraints enforce MIN_RESIZE_WIDTH/MIN_RESIZE_HEIGHT.
        let min_clamped = compute_resize_rect(
            initial,
            ResizeEdges::from(xdg_toplevel::ResizeEdge::BottomRight),
            -1000,
            -1000,
            ResizeConstraints::default(),
        );
        assert_eq!(
            min_clamped,
            LogicalRect::new(200, 150, MIN_RESIZE_WIDTH, MIN_RESIZE_HEIGHT)
        );
    }

    #[test]
    fn x11_button_to_evdev_translates_x11_and_passes_evdev_codes() {
        assert_eq!(x11_button_to_evdev(1), Some(BTN_LEFT));
        assert_eq!(x11_button_to_evdev(2), Some(BTN_MIDDLE));
        assert_eq!(x11_button_to_evdev(3), Some(BTN_RIGHT));
        assert_eq!(x11_button_to_evdev(BTN_LEFT), Some(BTN_LEFT));
        assert_eq!(x11_button_to_evdev(BTN_RIGHT), Some(BTN_RIGHT));
        assert_eq!(x11_button_to_evdev(0), None);
        assert_eq!(x11_button_to_evdev(4), None);
    }

    #[test]
    fn resolve_x11_grab_button_handles_ewmh_zero_and_rejects_post_release_requests() {
        // EWMH button=0 with active ClickGrab uses the ClickGrab button.
        assert_eq!(
            resolve_x11_grab_button(0, Some(BTN_LEFT), &[BTN_LEFT]),
            Some(BTN_LEFT)
        );
        // EWMH button=0 without ClickGrab falls back to live pressed buttons (BTN_LEFT preferred).
        assert_eq!(
            resolve_x11_grab_button(0, None, &[BTN_RIGHT, BTN_LEFT]),
            Some(BTN_LEFT)
        );
        assert_eq!(
            resolve_x11_grab_button(0, None, &[BTN_RIGHT]),
            Some(BTN_RIGHT)
        );
        // EWMH button=0 with no button pressed is rejected.
        assert_eq!(resolve_x11_grab_button(0, None, &[]), None);
        // Explicit X11 button=1 while BTN_LEFT is physically held succeeds even without ClickGrab.
        assert_eq!(
            resolve_x11_grab_button(1, None, &[BTN_LEFT]),
            Some(BTN_LEFT)
        );
        // Late X11 button=1 arriving AFTER button release (no ClickGrab, no pressed button) is rejected
        // so laggy X11/CEF windows can never leave a stuck move/resize grab.
        assert_eq!(resolve_x11_grab_button(1, None, &[]), None);
        // Active ClickGrab with mismatched requested button still binds to the actually held button.
        assert_eq!(
            resolve_x11_grab_button(3, Some(BTN_LEFT), &[BTN_LEFT]),
            Some(BTN_LEFT)
        );
    }

    #[test]
    fn ssd_resize_edges_map_to_resize_edges_and_cursor_icons() {
        let cases = [
            (SsdResizeEdge::Top, ResizeEdges::TOP, CursorIcon::NResize),
            (
                SsdResizeEdge::Bottom,
                ResizeEdges::BOTTOM,
                CursorIcon::SResize,
            ),
            (SsdResizeEdge::Left, ResizeEdges::LEFT, CursorIcon::WResize),
            (
                SsdResizeEdge::Right,
                ResizeEdges::RIGHT,
                CursorIcon::EResize,
            ),
            (
                SsdResizeEdge::TopLeft,
                ResizeEdges::TOP.union(ResizeEdges::LEFT),
                CursorIcon::NwResize,
            ),
            (
                SsdResizeEdge::TopRight,
                ResizeEdges::TOP.union(ResizeEdges::RIGHT),
                CursorIcon::NeResize,
            ),
            (
                SsdResizeEdge::BottomLeft,
                ResizeEdges::BOTTOM.union(ResizeEdges::LEFT),
                CursorIcon::SwResize,
            ),
            (
                SsdResizeEdge::BottomRight,
                ResizeEdges::BOTTOM.union(ResizeEdges::RIGHT),
                CursorIcon::SeResize,
            ),
        ];
        for (ssd_edge, expected_edges, expected_icon) in cases {
            let mapped = ResizeEdges::from(ssd_edge);
            assert_eq!(mapped, expected_edges);
            assert_eq!(mapped.cursor_icon(), expected_icon);
        }
    }

    #[test]
    fn pick_quadrant_resize_edges_selects_nearest_corner_from_window_center() {
        let rect = LogicalRect::new(100, 200, 800, 600); // center = (500, 500)
        assert_eq!(
            pick_quadrant_resize_edges(rect, LogicalPoint::new(250.0, 300.0)),
            ResizeEdges::TOP.union(ResizeEdges::LEFT)
        );
        assert_eq!(
            pick_quadrant_resize_edges(rect, LogicalPoint::new(750.0, 300.0)),
            ResizeEdges::TOP.union(ResizeEdges::RIGHT)
        );
        assert_eq!(
            pick_quadrant_resize_edges(rect, LogicalPoint::new(250.0, 650.0)),
            ResizeEdges::BOTTOM.union(ResizeEdges::LEFT)
        );
        assert_eq!(
            pick_quadrant_resize_edges(rect, LogicalPoint::new(750.0, 650.0)),
            ResizeEdges::BOTTOM.union(ResizeEdges::RIGHT)
        );
        // Exact center defaults cleanly to bottom-right.
        assert_eq!(
            pick_quadrant_resize_edges(rect, LogicalPoint::new(500.0, 500.0)),
            ResizeEdges::BOTTOM.union(ResizeEdges::RIGHT)
        );
    }

    #[test]
    fn top_snap_band_hysteresis_and_preserved_floating_rect_prevent_y_zero_pinning() {
        let topo = Topology::hardware_default();
        let (dp_id, dp) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let (hdmi_id, hdmi) = topo.output_by_role(MonitorRole::Secondary).unwrap();

        // Grabbing a maximized or top-aligned window at y = 12 on DP-1 starts inside the top band,
        // stays suppressed through the 8px exit margin, and re-enables once below y = 36.
        assert!(pointer_in_top_snap_band(
            LogicalPoint::new(1200.0, 12.0),
            dp.usable_bounds,
            0.0
        ));
        assert!(pointer_in_top_snap_band(
            LogicalPoint::new(1200.0, 32.0),
            dp.usable_bounds,
            TOP_SNAP_EXIT_MARGIN_PX
        ));
        assert!(!pointer_in_top_snap_band(
            LogicalPoint::new(1200.0, 40.0),
            dp.usable_bounds,
            TOP_SNAP_EXIT_MARGIN_PX
        ));

        // Same-output drag to top edge preserves the pre-drag floating position (y = 166),
        // never pinning `floating_rect.y = 0` into DP-1's top snap band.
        let saved = LogicalRect::new(585, 166, 1565, 923);
        let dragged_to_top = LogicalRect::new(400, -10, 1565, 923);
        let preserved = preserved_floating_rect_for_snap_drop(
            dp_id,
            dp_id,
            saved,
            dragged_to_top,
            dp.usable_bounds,
        );
        assert_eq!(preserved, saved);

        // Cross-output drop near the target's top edge centers comfortably inside target bounds.
        let cross_drag = LogicalRect::new(dp.usable_bounds.x + 200, 0, 1200, 800);
        let cross_preserved = preserved_floating_rect_for_snap_drop(
            hdmi_id,
            dp_id,
            LogicalRect::new(
                hdmi.usable_bounds.x + 50,
                hdmi.usable_bounds.y + 50,
                900,
                600,
            ),
            cross_drag,
            dp.usable_bounds,
        );
        assert!(cross_preserved.y > dp.usable_bounds.y + SNAP_PILL_TRIGGER_HEIGHT);
        assert_eq!(cross_preserved.w, 1200);
        assert_eq!(cross_preserved.h, 800);
    }
}
