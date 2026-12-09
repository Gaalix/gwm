//! Extended Wayland input, scaling, and remote-control protocols:
//! - `zwp-virtual-keyboard-v1` (`VirtualKeyboardManagerState`)
//! - `wp-fractional-scale-v1` (`FractionalScaleManagerState`, `FractionalScaleHandler`)
//! - `zwp-pointer-gestures-v1` (`PointerGesturesState`)
//! - `zwp-tablet-v2` (`TabletManagerState`, tablet device lifecycle helpers)

use gwm_core::{MonitorRole, OutputId, WindowId};
use smithay::backend::input::{Device as InputDevice, DeviceCapability};
use smithay::desktop::utils::with_surfaces_surface_tree;
use smithay::desktop::{find_popup_root_surface, layer_map_for_output};
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::get_parent;
use smithay::wayland::fractional_scale::{
    FractionalScaleHandler, FractionalScaleManagerState, with_fractional_scale,
};
use smithay::wayland::pointer_gestures::PointerGesturesState;
use smithay::wayland::tablet_manager::{TabletDescriptor, TabletManagerState, TabletSeatTrait};
use smithay::wayland::virtual_keyboard::VirtualKeyboardManagerState;
use tracing::debug;

use crate::protocols::security;
use crate::state::CompositorState;

/// Protocol global registrations for virtual keyboard, fractional scale, pointer gestures,
/// and graphics tablets.
pub(crate) struct InputExtState {
    /// Keeps `zwp_virtual_keyboard_manager_v1` registered for the compositor lifetime.
    pub(crate) _virtual_keyboard: VirtualKeyboardManagerState,
    /// Keeps `wp_fractional_scale_manager_v1` registered for the compositor lifetime.
    pub(crate) _fractional_scale: FractionalScaleManagerState,
    /// Keeps `zwp_pointer_gestures_v1` registered for the compositor lifetime.
    pub(crate) _pointer_gestures: PointerGesturesState,
    /// Keeps `zwp_tablet_manager_v2` registered for the compositor lifetime.
    pub(crate) _tablet_manager: TabletManagerState,
}

impl InputExtState {
    /// Registers all extended input and scaling Wayland globals.
    pub(crate) fn new(display_handle: &DisplayHandle) -> Self {
        Self {
            _virtual_keyboard: VirtualKeyboardManagerState::new::<CompositorState, _>(
                display_handle,
                security::client_allows_privileged_global,
            ),
            _fractional_scale: FractionalScaleManagerState::new::<CompositorState>(display_handle),
            _pointer_gestures: PointerGesturesState::new::<CompositorState>(display_handle),
            _tablet_manager: TabletManagerState::new::<CompositorState>(display_handle),
        }
    }
}

/// Sanitizes an output scale factor for `wp-fractional-scale-v1`, falling back to `1.0` for
/// non-finite or non-positive values.
#[must_use]
pub(crate) fn sanitize_fractional_scale(scale: f64) -> f64 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

/// Returns the current fractional scale of `output_id` (defaulting to `1.0` if unknown).
#[must_use]
pub(crate) fn output_fractional_scale(state: &CompositorState, output_id: OutputId) -> f64 {
    let raw = state
        .desktop
        .outputs
        .get(output_id)
        .map_or(1.0, |output| output.current_scale().fractional_scale());
    sanitize_fractional_scale(raw)
}

/// Sends `wp_fractional_scale_v1::preferred_scale` across `surface` and its child subsurfaces.
///
/// Smithay's `FractionalScaleState::set_preferred_scale` deduplicates unchanged values so calling
/// this on configure/enter/commit incurs zero redundant Wayland protocol traffic.
pub(crate) fn set_surface_tree_preferred_scale(surface: &WlSurface, scale: f64) {
    let scale = sanitize_fractional_scale(scale);
    with_surfaces_surface_tree(surface, |_surf, states| {
        with_fractional_scale(states, |fractional_scale| {
            fractional_scale.set_preferred_scale(scale);
        });
    });
}

/// Resolves the owning [`OutputId`] for `surface` (walking subsurfaces and popups to root),
/// falling back to the active/primary output if not yet mapped onto a specific output.
#[must_use]
fn resolve_output_for_surface(state: &CompositorState, surface: &WlSurface) -> Option<OutputId> {
    let mut root = surface.clone();
    while let Some(parent) = get_parent(&root) {
        root = parent;
    }
    if let Some(popup) = state.protocols.popups.find_popup(&root)
        && let Ok(popup_root) = find_popup_root_surface(&popup)
    {
        root = popup_root;
    }

    if let Some(window_id) = state.window_id_for_surface(&root)
        && let Some(record) = state.core.windows.get(window_id)
    {
        return Some(record.output);
    }

    for (output_id, output) in &state.desktop.outputs {
        let map = layer_map_for_output(output);
        if map.layers().any(|layer| layer.wl_surface() == &root) {
            return Some(output_id);
        }
    }

    if (state.active_dnd_icon_surface() == Some(&root)
        || state.cursor.active_surface() == Some(&root))
        && let Some((output_id, _)) = state.core.topology.output_at(state.pointer_location)
    {
        return Some(output_id);
    }

    state
        .active_output_id()
        .or_else(|| {
            state
                .core
                .topology
                .output_by_role(MonitorRole::Primary)
                .map(|(id, _)| id)
        })
        .or_else(|| state.desktop.outputs.keys().next())
}

/// Synchronizes `wp-fractional-scale-v1` preferred scale for `surface` (and its subsurfaces)
/// with the scale of its owning output.
pub(crate) fn sync_surface_fractional_scale(state: &CompositorState, surface: &WlSurface) {
    let scale = resolve_output_for_surface(state, surface)
        .map_or(1.0, |output_id| output_fractional_scale(state, output_id));
    set_surface_tree_preferred_scale(surface, scale);
}

/// Synchronizes `wp-fractional-scale-v1` preferred scale for all surfaces of `window_id`
/// with its owning output's scale.
pub(crate) fn sync_window_fractional_scale(state: &CompositorState, window_id: WindowId) {
    let Some(output_id) = state.core.windows.get(window_id).map(|r| r.output) else {
        return;
    };
    let Some(window) = state.desktop.windows.get(window_id) else {
        return;
    };
    let scale = output_fractional_scale(state, output_id);
    window.with_surfaces(|_surf, states| {
        with_fractional_scale(states, |fractional_scale| {
            fractional_scale.set_preferred_scale(scale);
        });
    });
}

/// Synchronizes `wp-fractional-scale-v1` preferred scale for a layer surface mapped on `output_id`.
pub(crate) fn sync_layer_fractional_scale(
    state: &CompositorState,
    output_id: OutputId,
    surface: &WlSurface,
) {
    let scale = output_fractional_scale(state, output_id);
    set_surface_tree_preferred_scale(surface, scale);
}

/// Registers a graphics tablet device on the seat's `zwp-tablet-seat-v2` when connected.
pub(crate) fn on_tablet_device_added<D: InputDevice>(state: &CompositorState, device: &D) {
    if !device.has_capability(DeviceCapability::TabletTool) {
        return;
    }
    let desc = TabletDescriptor::from(device);
    state
        .seat
        .tablet_seat()
        .add_tablet::<CompositorState>(&state.display_handle, &desc);
    debug!(tablet = %desc.name, "registered graphics tablet device on seat");
}

/// Removes a graphics tablet device from the seat's `zwp-tablet-seat-v2` when disconnected.
pub(crate) fn on_tablet_device_removed<D: InputDevice>(state: &CompositorState, device: &D) {
    if !device.has_capability(DeviceCapability::TabletTool) {
        return;
    }
    let desc = TabletDescriptor::from(device);
    state.seat.tablet_seat().remove_tablet(&desc);
    debug!(tablet = %desc.name, "removed graphics tablet device from seat");
}

impl FractionalScaleHandler for CompositorState {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        sync_surface_fractional_scale(self, &surface);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_fractional_scale_handles_normal_and_invalid_values() {
        assert!((sanitize_fractional_scale(1.0) - 1.0).abs() < f64::EPSILON);
        assert!((sanitize_fractional_scale(1.25) - 1.25).abs() < f64::EPSILON);
        assert!((sanitize_fractional_scale(1.5) - 1.5).abs() < f64::EPSILON);
        assert!((sanitize_fractional_scale(2.0) - 2.0).abs() < f64::EPSILON);
        assert!((sanitize_fractional_scale(0.0) - 1.0).abs() < f64::EPSILON);
        assert!((sanitize_fractional_scale(-1.5) - 1.0).abs() < f64::EPSILON);
        assert!((sanitize_fractional_scale(f64::NAN) - 1.0).abs() < f64::EPSILON);
        assert!((sanitize_fractional_scale(f64::INFINITY) - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn input_ext_state_registers_all_extended_protocol_globals() {
        let mut display =
            smithay::reexports::wayland_server::Display::<CompositorState>::new().ok();
        let Some(display) = display.as_mut() else {
            return;
        };
        let _ext = InputExtState::new(&display.handle());
    }
}
