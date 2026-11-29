//! Interactive window pointer grabs delegating seam mapping & live auto-rescaling to `gwm-core`.

use gwm_core::{
    IpcEvent, LogicalPoint, LogicalRect, OutputId, SnapPreset, SsdLayout, WindowId, WindowMode,
    rescale_window_for_output_transition,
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

/// Optional size bounds (e.g. from X11 `WM_NORMAL_HINTS`) applied during interactive resize.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ResizeConstraints {
    pub(crate) min_width: Option<i32>,
    pub(crate) min_height: Option<i32>,
    pub(crate) max_width: Option<i32>,
    pub(crate) max_height: Option<i32>,
}

/// Interactive pointer grab that moves a window across the dual-monitor topology and
/// rescales its geometry in real time when crossing the bezel seam.
pub(crate) struct MoveWindowGrab {
    start_data: GrabStartData<CompositorState>,
    window_id: WindowId,
    window: Window,
    current_output: OutputId,
    window_rect: LogicalRect,
    grab_offset_x: f64,
    grab_offset_y: f64,
    /// Pointer origin where the move grab began (used to gate un-maximize on a real drag).
    start_pointer: LogicalPoint,
    /// `true` when the grabbed window started maximized/fullscreen/snapped and has not yet
    /// crossed [`DRAG_UNMAXIMIZE_THRESHOLD_PX`] (so plain titlebar clicks & double-clicks never
    /// prematurely un-maximize the window).
    pending_unmaximize: bool,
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
    let prior_mode = state.core.windows.get(window_id).map(|r| r.mode);
    let pending_unmaximize = match prior_mode {
        Some(WindowMode::Floating(_)) => {
            if let Some(outer) = state.window_outer_rect(window_id) {
                current_rect = outer;
            }
            false
        }
        Some(WindowMode::Maximized | WindowMode::Fullscreen { .. } | WindowMode::Snapped(_)) => {
            true
        }
        None => return,
    };

    let grab = MoveWindowGrab {
        start_data,
        window_id,
        window,
        current_output: output_id,
        window_rect: current_rect,
        grab_offset_x: pointer_pos.x - f64::from(current_rect.x),
        grab_offset_y: pointer_pos.y - f64::from(current_rect.y),
        start_pointer: pointer_pos,
        pending_unmaximize,
    };

    crate::protocols::pointer_constraints::deactivate_active_constraint(state);
    pointer.set_grab(state, grab, serial, smithay::input::pointer::Focus::Clear);
    state.grab_owns_cursor_mapping = true;
    state.active_drag_window = Some(window_id);
    state
        .cursor
        .set_status(CursorImageStatus::Named(CursorIcon::Grabbing));
    state.mark_pointer_outputs_dirty(state.pointer_location);
    if !pending_unmaximize {
        state.update_drag_snap(output_id, pointer_pos);
    }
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

/// Starts an interactive move grab for an X11 window (`XwmHandler::move_request`),
/// translating X11 `_NET_WM_MOVERESIZE` button numbers (`1`/`2`/`3`) to Linux evdev button codes.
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
        to_smithay_point(state.pointer_location),
    ) else {
        debug!(
            ?window_id,
            x11_button, "ignoring X11 move request with no active button"
        );
        return;
    };
    start_move_grab_with_data(state, &pointer, window_id, start_data, serial);
}

/// Starts an interactive resize grab for an X11 window (`XwmHandler::resize_request`),
/// translating X11 `_NET_WM_MOVERESIZE` button numbers (`1`/`2`/`3`) to Linux evdev button codes.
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
        to_smithay_point(state.pointer_location),
    ) else {
        debug!(
            ?window_id,
            x11_button, "ignoring X11 resize request with no active button"
        );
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

/// Resolves safe evdev [`GrabStartData`] for an X11 `_NET_WM_MOVERESIZE` request, preferring
/// the pointer's live `grab_start_data()` when available and translating X11 button indices so
/// release events (`0x110`/`0x111`/`0x112`) always cleanly end the grab.
fn resolve_x11_grab_start_data(
    pointer: &smithay::input::pointer::PointerHandle<CompositorState>,
    x11_button: u32,
    fallback_location: Point<f64, Logical>,
) -> Option<GrabStartData<CompositorState>> {
    let translated = x11_button_to_evdev(x11_button);
    if let Some(existing) = pointer.grab_start_data() {
        return match translated {
            None => Some(existing),
            Some(evdev_button) if evdev_button == existing.button => Some(existing),
            Some(evdev_button) => Some(GrabStartData {
                focus: existing.focus,
                button: evdev_button,
                location: existing.location,
            }),
        };
    }

    translated.map(|evdev_button| GrabStartData {
        focus: None,
        button: evdev_button,
        location: fallback_location,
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
    let Some((_, initial_rect)) = resolve_window_rect(state, window_id) else {
        return;
    };

    if let Some(toplevel) = window.toplevel() {
        set_resizing_flag(toplevel, true);
    }

    let titlebar_h = state
        .window_ssd_layout(window_id)
        .map_or(0, |layout| layout.titlebar_height());
    let constraints = window_resize_constraints(&window, titlebar_h);
    let grab = ResizeWindowGrab {
        start_data,
        window_id,
        window,
        edges,
        constraints,
        initial_rect,
        current_rect: initial_rect,
        initial_pointer: state.pointer_location,
    };
    crate::protocols::pointer_constraints::deactivate_active_constraint(state);
    pointer.set_grab(state, grab, serial, smithay::input::pointer::Focus::Clear);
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

/// Ensures a dropped floating window fits within the output's usable dimensions and its top
/// edge does not remain tucked behind a top exclusive-zone panel (such as Waybar on `HDMI-A-1`).
fn clamp_floating_on_drop(rect: LogicalRect, usable_bounds: LogicalRect) -> LogicalRect {
    let w = rect.w.clamp(1, usable_bounds.w.max(1));
    let h = rect.h.clamp(1, usable_bounds.h.max(1));
    let y = rect.y.max(usable_bounds.y);
    LogicalRect::new(rect.x, y, w, h)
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

        if self.pending_unmaximize {
            let dist =
                (new_pointer.x - self.start_pointer.x).hypot(new_pointer.y - self.start_pointer.y);
            if dist < DRAG_UNMAXIMIZE_THRESHOLD_PX {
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
        } else {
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

        data.update_drag_snap(step.output, new_pointer);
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
            let clamped_floating = data
                .core
                .topology
                .get(self.current_output)
                .map_or(self.window_rect, |out| {
                    clamp_floating_on_drop(self.window_rect, out.usable_bounds)
                });
            let preset = zone.to_snap_preset();
            if let Some(record) = data.core.windows.get_mut(self.window_id) {
                record.output = self.current_output;
                record.floating_rect = clamped_floating;
                record.mode = match preset {
                    SnapPreset::Maximize => WindowMode::Maximized,
                    other => WindowMode::Snapped(other),
                };
            }
            data.sync_window_to_space(self.window_id);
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
        handle.motion(data, None, event);

        let current = from_smithay_point(event.location);
        let dx = round_to_i32(current.x - self.initial_pointer.x);
        let dy = round_to_i32(current.y - self.initial_pointer.y);

        let rect = compute_resize_rect(self.initial_rect, self.edges, dx, dy, self.constraints);
        self.current_rect = rect;

        if let Some(record) = data.core.windows.get_mut(self.window_id) {
            record.mode = WindowMode::Floating(rect);
            record.floating_rect = rect;
        }
        data.apply_window_rect(self.window_id, rect, WindowMode::Floating(rect));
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
        data.cursor.set_status(CursorImageStatus::default_named());
        data.mark_pointer_outputs_dirty(data.pointer_location);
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
}
