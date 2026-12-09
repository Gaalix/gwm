//! Wayland IME protocol support: `zwp-text-input-v3` and `zwp-input-method-v2`.
//!
//! Synchronizes text-input focus with keyboard focus changes and tracks/positions active
//! `zwp_input_popup_surface_v2` candidate popups so `fcitx5` and `ibus` work cleanly in
//! native Wayland applications and layer-shell launchers.

use gwm_core::{LogicalPoint, LogicalRect};
use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
use smithay::desktop::{PopupManager, find_popup_root_surface, layer_map_for_output};
use smithay::input::Seat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{DisplayHandle, Resource};
use smithay::utils::{Logical, Point, Rectangle, Size};
use smithay::wayland::compositor::{get_parent, with_states};
use smithay::wayland::input_method::{InputMethodHandler, InputMethodManagerState, PopupSurface};
use smithay::wayland::text_input::{TextInputManagerState, TextInputSeat};
use tracing::debug;

use crate::protocols::{security, xwayland};
use crate::render::rect_intersects_output;
use crate::state::{CompositorState, OutputSet};

/// Global registrations and active IME popup surfaces for `zwp-text-input-v3` + `zwp-input-method-v2`.
pub(crate) struct ImeState {
    /// Keeps `zwp_text_input_manager_v3` registered for the compositor lifetime.
    pub(crate) _text_input: TextInputManagerState,
    /// Keeps `zwp_input_method_manager_v2` registered for the compositor lifetime.
    pub(crate) _input_method: InputMethodManagerState,
    /// Currently tracked `zwp_input_popup_surface_v2` candidate windows.
    pub(crate) popups: Vec<PopupSurface>,
}

impl ImeState {
    /// Registers both `zwp_text_input_manager_v3` and `zwp_input_method_manager_v2` globals.
    pub(crate) fn new(display_handle: &DisplayHandle) -> Self {
        let text_input = TextInputManagerState::new::<CompositorState>(display_handle);
        let input_method = InputMethodManagerState::new::<CompositorState, _>(
            display_handle,
            security::client_allows_privileged_global,
        );
        Self {
            _text_input: text_input,
            _input_method: input_method,
            popups: Vec::new(),
        }
    }

    /// Drops any destroyed IME popup surfaces.
    pub(crate) fn prune_dead_popups(&mut self) {
        self.popups.retain(PopupSurface::alive);
    }
}

/// Synchronizes `zwp-text-input-v3` focus with `SeatHandler::focus_changed`.
pub(crate) fn on_keyboard_focus_changed(
    state: &mut CompositorState,
    seat: &Seat<CompositorState>,
    focused: Option<&WlSurface>,
) {
    let text_input = seat.text_input();
    let previous = text_input.focus();
    if previous.as_ref() == focused {
        return;
    }

    if previous.is_some() {
        text_input.leave();
    }
    text_input.set_focus(focused.cloned());
    if focused.is_some() {
        text_input.enter();
    }

    state.protocols.ime.prune_dead_popups();
    if !state.protocols.ime.popups.is_empty() {
        state.mark_all_outputs_dirty();
    }
}

/// Resolved placement of an active IME popup surface in global logical coordinates.
#[derive(Clone, Debug)]
pub(crate) struct ImePopupPlacement {
    pub(crate) surface: WlSurface,
    pub(crate) origin: Point<i32, Logical>,
    pub(crate) size: Size<i32, Logical>,
}

/// Computes the global logical top-left origin for an IME candidate popup surface.
///
/// Anchors the popup directly below the client's `text_input_rect` inside `parent_rect`.
/// When `output_bounds` is provided and placing below would overflow `output_bounds.bottom()`,
/// flips the popup above `text_input_rect` if space permits, then clamps both axes into
/// `output_bounds`.
#[must_use]
pub(crate) fn compute_ime_popup_origin(
    parent_rect: Rectangle<i32, Logical>,
    text_input_rect: Rectangle<i32, Logical>,
    popup_size: Size<i32, Logical>,
    output_bounds: Option<LogicalRect>,
) -> Point<i32, Logical> {
    let cursor_x = parent_rect.loc.x.saturating_add(text_input_rect.loc.x);
    let cursor_y = parent_rect.loc.y.saturating_add(text_input_rect.loc.y);
    let cursor_h = text_input_rect.size.h.max(0);
    let below_y = cursor_y.saturating_add(cursor_h);

    let Some(bounds) = output_bounds else {
        return Point::new(cursor_x, below_y);
    };

    let pw = popup_size.w.max(0);
    let ph = popup_size.h.max(0);

    let raw_y = if below_y.saturating_add(ph) > bounds.bottom()
        && cursor_y.saturating_sub(ph) >= bounds.y
    {
        cursor_y.saturating_sub(ph)
    } else {
        below_y
    };

    let max_x = bounds.right().saturating_sub(pw).max(bounds.x);
    let max_y = bounds.bottom().saturating_sub(ph).max(bounds.y);

    Point::new(
        cursor_x.clamp(bounds.x, max_x),
        raw_y.clamp(bounds.y, max_y),
    )
}

/// Resolves the global logical rectangle of an IME popup's parent `wl_surface`
/// (managed window, X11 override-redirect surface, layer-shell surface, or tracked popup).
#[must_use]
pub(crate) fn parent_surface_geometry(
    state: &CompositorState,
    parent: &WlSurface,
) -> Rectangle<i32, Logical> {
    let mut root = parent.clone();
    while let Some(next_parent) = get_parent(&root) {
        root = next_parent;
    }

    if let Some(popup) = state.protocols.popups.find_popup(&root)
        && let Ok(popup_root) = find_popup_root_surface(&popup)
    {
        let base = parent_surface_geometry(state, &popup_root);
        let popup_geo = popup.geometry();
        let rel = PopupManager::popups_for_surface(&popup_root)
            .find(|(p, _)| p.wl_surface() == &root)
            .map_or(popup_geo.loc, |(_, offset)| offset);
        return Rectangle::new(
            Point::new(
                base.loc.x.saturating_add(rel.x),
                base.loc.y.saturating_add(rel.y),
            ),
            popup_geo.size,
        );
    }

    if let Some(window_id) = state.window_id_for_surface(&root)
        && let Some(window) = state.desktop.windows.get(window_id)
        && let Some(loc) = state.desktop.space.element_location(window)
    {
        let geo = window.geometry();
        return Rectangle::new(loc, geo.size);
    }

    if let Some(or_window) = state
        .desktop
        .override_redirect_windows
        .iter()
        .find(|win| xwayland::window_matches_wl_surface(win, &root))
        && let Some(loc) = state.desktop.space.element_location(or_window)
    {
        return Rectangle::new(loc, or_window.bbox().size);
    }

    for (output_id, output) in &state.desktop.outputs {
        let map = layer_map_for_output(output);
        if let Some(layer) = map.layers().find(|layer| layer.wl_surface() == &root)
            && let Some(layer_geo) = map.layer_geometry(layer)
            && let Some(out_record) = state.core.topology.get(output_id)
        {
            let b = out_record.spec.logical_bounds;
            return Rectangle::new(
                Point::new(
                    b.x.saturating_add(layer_geo.loc.x),
                    b.y.saturating_add(layer_geo.loc.y),
                ),
                layer_geo.size,
            );
        }
    }

    Rectangle::default()
}

/// Reads a surface's current committed logical size from Smithay's renderer surface state.
#[must_use]
fn committed_surface_size(surface: &WlSurface) -> Size<i32, Logical> {
    with_states(surface, |states| {
        states
            .data_map
            .get::<RendererSurfaceStateUserData>()
            .and_then(|data| data.lock().ok())
            .and_then(|guard| guard.surface_size())
            .unwrap_or_default()
    })
}

/// Returns the global logical placements of all alive, currently-focused IME candidate popups.
#[must_use]
pub(crate) fn active_ime_popup_placements(state: &CompositorState) -> Vec<ImePopupPlacement> {
    let focused_surface = state.seat.text_input().focus();
    let mut placements = Vec::new();

    for popup in &state.protocols.ime.popups {
        if !popup.alive() {
            continue;
        }
        let Some(parent) = popup.get_parent() else {
            continue;
        };
        if !parent.surface.is_alive() {
            continue;
        }
        if focused_surface
            .as_ref()
            .is_some_and(|focused| focused != &parent.surface)
        {
            continue;
        }

        // Recompute live parent geometry so moving/resizing a window updates the IME popup too.
        let live_parent_rect = parent_surface_geometry(state, &parent.surface);
        let parent_rect = if live_parent_rect.size.w > 0 && live_parent_rect.size.h > 0 {
            live_parent_rect
        } else {
            parent.location
        };
        let text_rect = popup.text_input_rectangle();
        let popup_size = committed_surface_size(popup.wl_surface());
        let anchor_point = LogicalPoint::new(
            f64::from(parent_rect.loc.x.saturating_add(text_rect.loc.x)),
            f64::from(parent_rect.loc.y.saturating_add(text_rect.loc.y)),
        );
        let output_bounds = state
            .core
            .topology
            .output_at(anchor_point)
            .map(|(_, record)| record.spec.logical_bounds);

        let origin = compute_ime_popup_origin(parent_rect, text_rect, popup_size, output_bounds);
        popup.set_location(Point::new(
            origin.x.saturating_sub(parent_rect.loc.x),
            origin.y.saturating_sub(parent_rect.loc.y),
        ));
        placements.push(ImePopupPlacement {
            surface: popup.wl_surface().clone(),
            origin,
            size: popup_size,
        });
    }

    placements
}

/// Resolves the outputs intersected by an IME popup surface (or its parent) for dirty-output routing.
#[must_use]
pub(crate) fn outputs_for_ime_popup_surface(
    state: &CompositorState,
    root_surface: &WlSurface,
) -> Option<OutputSet> {
    let popup = state
        .protocols
        .ime
        .popups
        .iter()
        .find(|p| p.alive() && p.wl_surface() == root_surface)?;

    let mut set = OutputSet::default();
    if let Some(parent) = popup.get_parent() {
        let parent_rect = parent_surface_geometry(state, &parent.surface);
        let text_rect = popup.text_input_rectangle();
        let popup_size = committed_surface_size(popup.wl_surface());
        let anchor = LogicalPoint::new(
            f64::from(parent_rect.loc.x.saturating_add(text_rect.loc.x)),
            f64::from(parent_rect.loc.y.saturating_add(text_rect.loc.y)),
        );
        let output_bounds = state
            .core
            .topology
            .output_at(anchor)
            .map(|(_, record)| record.spec.logical_bounds);
        let origin = compute_ime_popup_origin(parent_rect, text_rect, popup_size, output_bounds);
        let popup_rect =
            Rectangle::new(origin, Size::new(popup_size.w.max(1), popup_size.h.max(1)));
        for (output_id, record) in state.core.topology.iter() {
            if rect_intersects_output(popup_rect, record.spec.logical_bounds) {
                set.mark(output_id);
            }
        }
    }
    if set.is_empty() {
        set.mark_all();
    }
    Some(set)
}

fn mark_ime_outputs_dirty(state: &mut CompositorState, outputs: Option<OutputSet>) {
    if let Some(targets) = outputs {
        for (output_id, _) in state.core.topology.iter() {
            if targets.contains(output_id) {
                state.pending_redraw.dirty.mark(output_id);
            }
        }
    } else {
        state.mark_all_outputs_dirty();
    }
}

impl InputMethodHandler for CompositorState {
    fn new_popup(&mut self, surface: PopupSurface) {
        self.protocols
            .ime
            .popups
            .retain(|existing| existing.alive() && existing != &surface);
        self.protocols.ime.popups.push(surface.clone());
        let targets = outputs_for_ime_popup_surface(self, surface.wl_surface());
        mark_ime_outputs_dirty(self, targets);
        debug!("registered zwp_input_popup_surface_v2 IME popup");
    }

    fn dismiss_popup(&mut self, surface: PopupSurface) {
        let targets = outputs_for_ime_popup_surface(self, surface.wl_surface());
        let before = self.protocols.ime.popups.len();
        self.protocols
            .ime
            .popups
            .retain(|existing| existing.alive() && existing != &surface);
        if self.protocols.ime.popups.len() != before {
            mark_ime_outputs_dirty(self, targets);
            debug!("dismissed zwp_input_popup_surface_v2 IME popup");
        }
    }

    fn popup_repositioned(&mut self, surface: PopupSurface) {
        self.protocols.ime.prune_dead_popups();
        let targets = outputs_for_ime_popup_surface(self, surface.wl_surface());
        mark_ime_outputs_dirty(self, targets);
    }

    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        parent_surface_geometry(self, parent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ime_popup_origin_anchors_below_cursor_and_flips_above_near_bottom_edge() {
        let output = LogicalRect::new(0, 0, 2560, 1440);
        let parent = Rectangle::new((100, 100).into(), (800, 600).into());
        let popup_size = Size::new(240, 120);

        // Normal placement: directly below the text cursor rectangle.
        let cursor = Rectangle::new((50, 80).into(), (2, 20).into());
        assert_eq!(
            compute_ime_popup_origin(parent, cursor, popup_size, Some(output)),
            Point::new(150, 200)
        );

        // Near bottom of output: flips above the cursor rectangle instead of clipping.
        let low_parent = Rectangle::new((100, 900).into(), (800, 500).into());
        let low_cursor = Rectangle::new((50, 460).into(), (2, 20).into());
        // cursor_y = 1360, below_y = 1380 -> 1380 + 120 = 1500 > 1440 -> flips to 1360 - 120 = 1240.
        assert_eq!(
            compute_ime_popup_origin(low_parent, low_cursor, popup_size, Some(output)),
            Point::new(150, 1240)
        );

        // Near right edge of output: clamps X cleanly inside output bounds.
        let right_parent = Rectangle::new((2300, 100).into(), (260, 400).into());
        let right_cursor = Rectangle::new((200, 40).into(), (2, 20).into());
        // cursor_x = 2500 -> clamped to 2560 - 240 = 2320.
        assert_eq!(
            compute_ime_popup_origin(right_parent, right_cursor, popup_size, Some(output)),
            Point::new(2320, 160)
        );

        // Secondary output with non-zero origin (2560, 180, 1920, 1080).
        let secondary = LogicalRect::new(2560, 180, 1920, 1080);
        let sec_parent = Rectangle::new((2600, 200).into(), (600, 400).into());
        let sec_cursor = Rectangle::new((10, 20).into(), (2, 18).into());
        assert_eq!(
            compute_ime_popup_origin(sec_parent, sec_cursor, popup_size, Some(secondary)),
            Point::new(2610, 238)
        );
    }

    #[test]
    fn ime_state_registers_globals_without_panicking() {
        let mut display =
            smithay::reexports::wayland_server::Display::<CompositorState>::new().ok();
        let Some(display) = display.as_mut() else {
            return;
        };
        let mut ime = ImeState::new(&display.handle());
        ime.prune_dead_popups();
        assert_eq!(ime.popups.len(), 0);
    }
}
