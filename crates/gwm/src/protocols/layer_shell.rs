//! `zwlr_layer_shell_v1` handler with smart asymmetric dual-monitor output routing,
//! exclusive-zone `usable_bounds` synchronization, and keyboard/pointer hit-testing.

use gwm_core::{LogicalPoint, LogicalRect, MonitorRole, OutputId};
use smithay::desktop::{
    LayerSurface as DesktopLayerSurface, PopupKind, PopupManager, WindowSurfaceType,
    layer_map_for_output,
};
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, Logical, Point, Rectangle, SERIAL_COUNTER};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::wlr_layer::{
    ExclusiveZone, KeyboardInteractivity, Layer, LayerSurface as WlrLayerSurface,
    LayerSurfaceCachedState, LayerSurfaceData, WlrLayerShellHandler, WlrLayerShellState,
};
use smithay::wayland::shell::xdg::PopupSurface;
use tracing::{debug, info, warn};

use crate::state::{CompositorState, PendingLayerSurface};

impl WlrLayerShellHandler for CompositorState {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.protocols.layer_shell
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        output: Option<WlOutput>,
        layer: Layer,
        namespace: String,
    ) {
        let requested_output = output
            .as_ref()
            .and_then(Output::from_resource)
            .and_then(|out| Self::output_id_of(&out));

        let desktop_layer = DesktopLayerSurface::new(surface, namespace);
        debug!(
            ?requested_output,
            ?layer,
            namespace = %desktop_layer.namespace(),
            "enqueued pending layer surface awaiting initial commit"
        );
        self.desktop.pending_layers.push(PendingLayerSurface {
            surface: desktop_layer,
            requested_output,
        });
    }

    fn new_popup(&mut self, parent: WlrLayerSurface, popup: PopupSurface) {
        constrain_layer_popup(self, &parent, &popup);
        self.desktop
            .pending_popup_grabs
            .retain(|(p, _, _)| p.alive());
        if let Some(idx) = self
            .desktop
            .pending_popup_grabs
            .iter()
            .position(|(p, _, _)| p.wl_surface() == popup.wl_surface())
        {
            let (pending_popup, seat, serial) = self.desktop.pending_popup_grabs.swap_remove(idx);
            let _ = crate::protocols::install_popup_grab(self, pending_popup, &seat, serial);
        }
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        let wl_surface = surface.wl_surface().clone();
        self.desktop
            .pending_layers
            .retain(|pending| pending.surface.wl_surface() != &wl_surface);

        if let Some((output_id, desktop_layer)) = find_mapped_layer(self, &wl_surface) {
            let usable = {
                if let Some(output) = self.desktop.outputs.get(output_id) {
                    let mut map = layer_map_for_output(output);
                    map.unmap_layer(&desktop_layer);
                    let zone = map.non_exclusive_zone();
                    output_local_zone_to_global(self, output_id, zone)
                } else {
                    None
                }
            };
            if let Some(usable_rect) = usable {
                self.sync_output_usable_bounds(output_id, usable_rect);
            }
            self.mark_output_dirty(output_id);
            debug!(
                ?output_id,
                namespace = %desktop_layer.namespace(),
                "unmapped destroyed layer surface"
            );
        }

        let serial = SERIAL_COUNTER.next_serial();
        self.clear_layer_keyboard_focus(&wl_surface, serial);
        restore_remaining_exclusive_layer_focus(self, serial);
    }
}

/// Processes a `wl_surface::commit` for either a pending or mapped layer-shell surface.
///
/// Returns `true` when `surface` belongs to a layer-shell surface.
pub(crate) fn on_surface_commit(state: &mut CompositorState, surface: &WlSurface) -> bool {
    if let Some(pos) = state
        .desktop
        .pending_layers
        .iter()
        .position(|pending| pending.surface.wl_surface() == surface)
    {
        let pending = state.desktop.pending_layers.swap_remove(pos);
        finalize_pending_layer(state, &pending);
        return true;
    }

    let Some((current_output_id, layer)) = find_mapped_layer(state, surface) else {
        return false;
    };

    let cached = layer.cached_state();
    let mut active_output_id = current_output_id;

    // Guard DP-1 zero-chrome canvas even if a surface requests an exclusive zone after map.
    if is_primary_output(state, current_output_id)
        && has_positive_exclusive_zone(&cached)
        && let Some((secondary_id, _)) = state.output_for_role(MonitorRole::Secondary)
    {
        warn!(
            namespace = %layer.namespace(),
            exclusive_zone = ?cached.exclusive_zone,
            "redirecting exclusive-zone layer surface from DP-1 to HDMI-A-1"
        );
        migrate_layer_output(state, &layer, current_output_id, secondary_id);
        state.mark_output_dirty(current_output_id);
        state.mark_output_dirty(secondary_id);
        active_output_id = secondary_id;
    }

    arrange_and_sync_output(state, active_output_id);

    if is_initial_configure_sent(surface) {
        layer.layer_surface().send_pending_configure();
    } else {
        layer.layer_surface().send_configure();
    }

    sync_layer_keyboard_focus(state, &layer, &cached);
    true
}

/// Cleans up dead layer surfaces across all outputs and restores keyboard focus if needed.
pub(crate) fn cleanup_dead_layers(state: &mut CompositorState) {
    state
        .desktop
        .pending_layers
        .retain(|pending| pending.surface.alive());

    let output_ids: Vec<OutputId> = state.desktop.outputs.keys().collect();
    for output_id in output_ids {
        let mut removed = false;
        let usable = {
            if let Some(output) = state.desktop.outputs.get(output_id) {
                let mut map = layer_map_for_output(output);
                let before_len = map.len();
                map.cleanup();
                removed = map.len() != before_len;
                removed
                    .then(|| {
                        output_local_zone_to_global(state, output_id, map.non_exclusive_zone())
                    })
                    .flatten()
            } else {
                None
            }
        };
        if removed {
            state.mark_output_dirty(output_id);
        }
        if let Some(usable_rect) = usable {
            state.sync_output_usable_bounds(output_id, usable_rect);
        }
    }

    if let Some(dead_surface) = state
        .layer_focus
        .as_ref()
        .filter(|focus| !focus.surface.alive())
        .map(|focus| focus.surface.clone())
    {
        let serial = SERIAL_COUNTER.next_serial();
        state.clear_layer_keyboard_focus(&dead_surface, serial);
        restore_remaining_exclusive_layer_focus(state, serial);
    }
}

/// Finds the topmost layer-shell surface (including its popups) under global logical `point`
/// within the ordered `layers` slice (front-to-back).
pub(crate) fn surface_under_layers(
    state: &CompositorState,
    point: LogicalPoint,
    layers: &[Layer],
) -> Option<(WlSurface, Point<f64, Logical>, DesktopLayerSurface)> {
    // Check the output containing the pointer first, then any remaining output (e.g. popup overhang).
    let primary_hit = state.core.topology.output_at(point).map(|(id, _)| id);
    if let Some(output_id) = primary_hit
        && let Some(hit) = surface_under_layers_on_output(state, output_id, point, layers)
    {
        return Some(hit);
    }

    for (output_id, _) in state.core.topology.iter() {
        if Some(output_id) == primary_hit {
            continue;
        }
        if let Some(hit) = surface_under_layers_on_output(state, output_id, point, layers) {
            return Some(hit);
        }
    }

    None
}

/// Translates a global logical pointer coordinate into output-local space for `output_origin`.
#[must_use]
fn global_to_output_local_point(
    output_origin: Point<i32, Logical>,
    point: LogicalPoint,
) -> Point<f64, Logical> {
    Point::from((
        point.x - f64::from(output_origin.x),
        point.y - f64::from(output_origin.y),
    ))
}

/// Computes the global logical surface origin passed to `PointerHandle::motion` for a layer-shell
/// surface (or its `xdg_popup`) on an output located at `output_origin`.
#[must_use]
fn layer_surface_global_origin(
    output_origin: Point<i32, Logical>,
    layer_loc: Point<i32, Logical>,
    surface_offset: Point<i32, Logical>,
) -> Point<f64, Logical> {
    (output_origin + layer_loc + surface_offset).to_f64()
}

fn surface_under_layers_on_output(
    state: &CompositorState,
    output_id: OutputId,
    point: LogicalPoint,
    layers: &[Layer],
) -> Option<(WlSurface, Point<f64, Logical>, DesktopLayerSurface)> {
    let record = state.core.topology.get(output_id)?;
    let output = state.desktop.outputs.get(output_id)?;
    let origin =
        Point::<i32, Logical>::from((record.spec.logical_bounds.x, record.spec.logical_bounds.y));
    let local_in_output = global_to_output_local_point(origin, point);

    let map = layer_map_for_output(output);
    let popup_mask = WindowSurfaceType::POPUP | WindowSurfaceType::SUBSURFACE;
    let toplevel_mask = WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE;

    for &layer_kind in layers {
        // Pass 1: hit-test all `xdg_popup` trees on this layer plane BEFORE sibling layer
        // toplevels so popups parented to an earlier layer (e.g. `gwm-bar`) remain clickable
        // above sibling surfaces mapped later on the same plane (e.g. `gwm-dismiss-scrim`).
        for layer_surface in map.layers_on(layer_kind).rev() {
            let Some(layer_geo) = map.layer_geometry(layer_surface) else {
                continue;
            };
            let mut bbox = layer_surface.bbox_with_popups();
            bbox.loc += layer_geo.loc;
            if !bbox.to_f64().contains(local_in_output) {
                continue;
            }
            let local_in_layer = local_in_output - layer_geo.loc.to_f64();
            if let Some((wl_surface, surface_offset)) =
                layer_surface.surface_under(local_in_layer, popup_mask)
            {
                let global_origin =
                    layer_surface_global_origin(origin, layer_geo.loc, surface_offset);
                return Some((wl_surface, global_origin, layer_surface.clone()));
            }
        }

        // Pass 2: hit-test the layer surfaces themselves behind all popups on this plane.
        for layer_surface in map.layers_on(layer_kind).rev() {
            let Some(layer_geo) = map.layer_geometry(layer_surface) else {
                continue;
            };
            let mut bbox = layer_surface.bbox();
            bbox.loc += layer_geo.loc;
            if !bbox.to_f64().contains(local_in_output) {
                continue;
            }
            let local_in_layer = local_in_output - layer_geo.loc.to_f64();
            if let Some((wl_surface, surface_offset)) =
                layer_surface.surface_under(local_in_layer, toplevel_mask)
            {
                let global_origin =
                    layer_surface_global_origin(origin, layer_geo.loc, surface_offset);
                return Some((wl_surface, global_origin, layer_surface.clone()));
            }
        }
    }

    None
}

/// Returns `true` when `wl_surface` is a mapped layer surface with `KeyboardInteractivity::None`
/// (e.g. a top bar that should not retain keyboard focus after a popup grab is dismissed).
#[must_use]
pub(crate) fn is_non_focusable_layer_surface(
    state: &CompositorState,
    wl_surface: &WlSurface,
) -> bool {
    find_mapped_layer(state, wl_surface).is_some_and(|(_, layer)| {
        layer.cached_state().keyboard_interactivity == KeyboardInteractivity::None
    })
}

/// Returns `true` when any mapped layer-shell surface currently has at least one live `xdg_popup`.
#[must_use]
pub(crate) fn has_open_layer_popups(state: &CompositorState) -> bool {
    for output in state.desktop.outputs.values() {
        let map = layer_map_for_output(output);
        for layer in map.layers() {
            if PopupManager::popups_for_surface(layer.wl_surface())
                .next()
                .is_some()
            {
                return true;
            }
        }
    }
    false
}

/// Dismisses all live `xdg_popup` trees parented to mapped layer-shell surfaces except the tree
/// rooted at `clicked_popup_root` (if any), sending `xdg_popup::popup_done` and marking affected
/// outputs dirty.
pub(crate) fn dismiss_layer_popups_outside(
    state: &mut CompositorState,
    clicked_popup_root: Option<&WlSurface>,
) -> usize {
    let mut to_dismiss: Vec<(OutputId, WlSurface, Vec<PopupKind>)> = Vec::new();
    for (output_id, output) in &state.desktop.outputs {
        let map = layer_map_for_output(output);
        for layer in map.layers() {
            let root = layer.wl_surface().clone();
            if clicked_popup_root == Some(&root) {
                continue;
            }
            let top_popups: Vec<PopupKind> = PopupManager::popups_for_surface(&root)
                .filter_map(|(popup, _)| {
                    matches!(
                        &popup,
                        PopupKind::Xdg(xdg) if xdg.get_parent_surface().as_ref() == Some(&root)
                    )
                    .then_some(popup)
                })
                .collect();
            if !top_popups.is_empty() {
                to_dismiss.push((output_id, root, top_popups));
            }
        }
    }

    let mut dismissed = 0;
    for (output_id, root, popups) in to_dismiss {
        for popup in popups {
            if PopupManager::dismiss_popup(&root, &popup).is_ok() {
                dismissed += 1;
            }
        }
        state.mark_output_dirty(output_id);
    }
    if dismissed > 0 {
        debug!(
            dismissed,
            "dismissed open layer-shell xdg_popup(s) on outside click"
        );
    }
    dismissed
}

fn finalize_pending_layer(state: &mut CompositorState, pending: &PendingLayerSurface) {
    let cached = pending.surface.cached_state();
    let Some(target_output_id) = resolve_layer_output(
        state,
        pending.requested_output,
        &cached,
        pending.surface.namespace(),
    ) else {
        warn!(
            namespace = %pending.surface.namespace(),
            "cannot map layer surface: topology has no outputs"
        );
        return;
    };

    let map_result = {
        let Some(output) = state.desktop.outputs.get(target_output_id) else {
            return;
        };
        let mut map = layer_map_for_output(output);
        let res = map.map_layer(&pending.surface);
        let zone = map.non_exclusive_zone();
        (res, zone)
    };

    match map_result {
        (Ok(()), zone) => {
            crate::protocols::input_ext::sync_layer_fractional_scale(
                state,
                target_output_id,
                pending.surface.wl_surface(),
            );
            pending.surface.layer_surface().send_configure();
            if let Some(usable_rect) = output_local_zone_to_global(state, target_output_id, zone) {
                state.sync_output_usable_bounds(target_output_id, usable_rect);
            }
            state.mark_output_dirty(target_output_id);
            sync_layer_keyboard_focus(state, &pending.surface, &cached);
            let connector = state
                .core
                .topology
                .get(target_output_id)
                .map_or("unknown", |r| r.spec.connector.as_str());
            info!(
                namespace = %pending.surface.namespace(),
                output = connector,
                layer = ?cached.layer,
                exclusive_zone = ?cached.exclusive_zone,
                keyboard = ?cached.keyboard_interactivity,
                "mapped layer-shell surface"
            );
        }
        (Err(err), _) => {
            warn!(
                ?err,
                namespace = %pending.surface.namespace(),
                "failed to map layer surface onto output"
            );
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LayerOutputDecision {
    UseOutput(OutputId),
    RedirectPrimaryExclusiveToSecondary(OutputId),
}

/// Pure smart asymmetric output routing decision for a layer-shell surface.
fn decide_layer_output(
    requested: Option<OutputId>,
    primary_id: Option<OutputId>,
    secondary_id: Option<OutputId>,
    fallback_id: Option<OutputId>,
    layer: Layer,
    exclusive_zone: ExclusiveZone,
    keyboard_interactivity: KeyboardInteractivity,
) -> Option<LayerOutputDecision> {
    if let Some(explicit_id) = requested {
        if Some(explicit_id) == primary_id
            && matches!(exclusive_zone, ExclusiveZone::Exclusive(z) if z > 0)
            && let Some(sec_id) = secondary_id
        {
            return Some(LayerOutputDecision::RedirectPrimaryExclusiveToSecondary(
                sec_id,
            ));
        }
        return Some(LayerOutputDecision::UseOutput(explicit_id));
    }

    if layer == Layer::Overlay && keyboard_interactivity == KeyboardInteractivity::Exclusive {
        return primary_id
            .or(secondary_id)
            .or(fallback_id)
            .map(LayerOutputDecision::UseOutput);
    }

    secondary_id
        .or(primary_id)
        .or(fallback_id)
        .map(LayerOutputDecision::UseOutput)
}

/// Resolves smart asymmetric output routing for a newly committed layer-shell surface:
/// 1. Explicit `DP-1` with `exclusive_zone > 0` -> redirect to `HDMI-A-1` with warning.
/// 2. Explicit `Overlay`/`Background` on `DP-1` (and any valid explicit output) -> honor requested output.
/// 3. `output == None` + `Layer::Overlay` + `KeyboardInteractivity::Exclusive` -> route to `DP-1`.
/// 4. `output == None` (all other surfaces: bars, notifications) -> route to `HDMI-A-1`.
fn resolve_layer_output(
    state: &CompositorState,
    requested: Option<OutputId>,
    cached: &LayerSurfaceCachedState,
    namespace: &str,
) -> Option<OutputId> {
    let primary_id = state
        .core
        .topology
        .output_by_role(MonitorRole::Primary)
        .map(|(id, _)| id);
    let secondary_id = state
        .core
        .topology
        .output_by_role(MonitorRole::Secondary)
        .map(|(id, _)| id);
    let valid_requested = requested.filter(|&id| state.core.topology.get(id).is_some());

    match decide_layer_output(
        valid_requested,
        primary_id,
        secondary_id,
        state.active_output_id(),
        cached.layer,
        cached.exclusive_zone,
        cached.keyboard_interactivity,
    )? {
        LayerOutputDecision::UseOutput(id) => Some(id),
        LayerOutputDecision::RedirectPrimaryExclusiveToSecondary(sec_id) => {
            warn!(
                namespace,
                exclusive_zone = ?cached.exclusive_zone,
                "redirecting exclusive-zone layer surface targeting DP-1 to HDMI-A-1"
            );
            Some(sec_id)
        }
    }
}

fn migrate_layer_output(
    state: &mut CompositorState,
    layer: &DesktopLayerSurface,
    from_output_id: OutputId,
    to_output_id: OutputId,
) {
    if from_output_id == to_output_id {
        return;
    }

    let from_usable = {
        if let Some(from_output) = state.desktop.outputs.get(from_output_id) {
            let mut from_map = layer_map_for_output(from_output);
            from_map.unmap_layer(layer);
            output_local_zone_to_global(state, from_output_id, from_map.non_exclusive_zone())
        } else {
            None
        }
    };
    if let Some(usable) = from_usable {
        state.sync_output_usable_bounds(from_output_id, usable);
    }

    let to_usable = {
        if let Some(to_output) = state.desktop.outputs.get(to_output_id) {
            let mut to_map = layer_map_for_output(to_output);
            if let Err(err) = to_map.map_layer(layer) {
                warn!(?err, namespace = %layer.namespace(), "failed to remap layer surface");
            }
            output_local_zone_to_global(state, to_output_id, to_map.non_exclusive_zone())
        } else {
            None
        }
    };
    if let Some(usable) = to_usable {
        state.sync_output_usable_bounds(to_output_id, usable);
    }
    crate::protocols::input_ext::sync_layer_fractional_scale(
        state,
        to_output_id,
        layer.wl_surface(),
    );
}

fn arrange_and_sync_output(state: &mut CompositorState, output_id: OutputId) {
    let usable = {
        let Some(output) = state.desktop.outputs.get(output_id) else {
            return;
        };
        let mut map = layer_map_for_output(output);
        map.arrange();
        output_local_zone_to_global(state, output_id, map.non_exclusive_zone())
    };

    if let Some(usable_rect) = usable {
        state.sync_output_usable_bounds(output_id, usable_rect);
    }
}

fn sync_layer_keyboard_focus(
    state: &mut CompositorState,
    layer: &DesktopLayerSurface,
    cached: &LayerSurfaceCachedState,
) {
    let wl_surface = layer.wl_surface();
    let wants_exclusive = matches!(cached.layer, Layer::Overlay | Layer::Top)
        && cached.keyboard_interactivity == KeyboardInteractivity::Exclusive;

    if wants_exclusive {
        let already_focused = state
            .layer_focus
            .as_ref()
            .is_some_and(|focus| &focus.surface == wl_surface && focus.exclusive);
        if !already_focused {
            let serial = SERIAL_COUNTER.next_serial();
            state.set_layer_keyboard_focus(wl_surface.clone(), true, serial);
        }
        return;
    }

    let should_release = state.layer_focus.as_ref().is_some_and(|focus| {
        &focus.surface == wl_surface
            && (focus.exclusive || cached.keyboard_interactivity == KeyboardInteractivity::None)
    });
    if should_release {
        let serial = SERIAL_COUNTER.next_serial();
        state.clear_layer_keyboard_focus(wl_surface, serial);
        restore_remaining_exclusive_layer_focus(state, serial);
    }
}

fn restore_remaining_exclusive_layer_focus(
    state: &mut CompositorState,
    serial: smithay::utils::Serial,
) {
    if state.has_exclusive_layer_focus() {
        return;
    }

    let mut candidate: Option<WlSurface> = None;
    for target_layer in [Layer::Overlay, Layer::Top] {
        for output in state.desktop.outputs.values() {
            let map = layer_map_for_output(output);
            if let Some(layer) = map.layers_on(target_layer).rev().find(|layer| {
                layer.alive()
                    && layer.cached_state().keyboard_interactivity
                        == KeyboardInteractivity::Exclusive
            }) {
                candidate = Some(layer.wl_surface().clone());
                break;
            }
        }
        if candidate.is_some() {
            break;
        }
    }

    if let Some(surface) = candidate {
        state.set_layer_keyboard_focus(surface, true, serial);
    }
}

/// Constrains a layer-parented `xdg_popup` (including nested submenus) to its owning output
/// bounds when `root` is a mapped layer-shell surface. Returns `None` if `root` is not a mapped
/// layer surface.
pub(crate) fn constrain_layer_popup_for_root(
    state: &CompositorState,
    root: &WlSurface,
    parent_offset: Point<i32, Logical>,
    positioner: smithay::wayland::shell::xdg::PositionerState,
) -> Option<Rectangle<i32, Logical>> {
    let (output_id, desktop_layer) = find_mapped_layer(state, root)?;
    let output_record = state.core.topology.get(output_id)?;
    let output = state.desktop.outputs.get(output_id)?;
    let layer_geo = {
        let map = layer_map_for_output(output);
        map.layer_geometry(&desktop_layer)
    }?;
    let bounds = Rectangle::<i32, Logical>::new(
        (0, 0).into(),
        (
            output_record.spec.logical_bounds.w,
            output_record.spec.logical_bounds.h,
        )
            .into(),
    );
    Some(crate::protocols::constrain_positioner_to_bounds(
        positioner,
        bounds,
        layer_geo.loc,
        parent_offset,
    ))
}

fn constrain_layer_popup(state: &CompositorState, parent: &WlrLayerSurface, popup: &PopupSurface) {
    let positioner = popup.with_pending_state(|pending| pending.positioner);
    let Some(geometry) =
        constrain_layer_popup_for_root(state, parent.wl_surface(), Point::default(), positioner)
    else {
        return;
    };
    popup.with_pending_state(|pending| {
        pending.geometry = geometry;
    });
}

fn find_mapped_layer(
    state: &CompositorState,
    surface: &WlSurface,
) -> Option<(OutputId, DesktopLayerSurface)> {
    for (output_id, output) in &state.desktop.outputs {
        let map = layer_map_for_output(output);
        if let Some(layer) = map.layer_for_surface(surface, WindowSurfaceType::TOPLEVEL) {
            return Some((output_id, layer.clone()));
        }
    }
    None
}

fn output_local_zone_to_global(
    state: &CompositorState,
    output_id: OutputId,
    zone: Rectangle<i32, Logical>,
) -> Option<LogicalRect> {
    let bounds = state.core.topology.get(output_id)?.spec.logical_bounds;
    Some(LogicalRect::new(
        bounds.x + zone.loc.x,
        bounds.y + zone.loc.y,
        zone.size.w.max(1),
        zone.size.h.max(1),
    ))
}

fn is_primary_output(state: &CompositorState, output_id: OutputId) -> bool {
    state
        .core
        .topology
        .get(output_id)
        .is_some_and(|record| record.spec.role == MonitorRole::Primary)
}

const fn has_positive_exclusive_zone(cached: &LayerSurfaceCachedState) -> bool {
    matches!(cached.exclusive_zone, ExclusiveZone::Exclusive(zone) if zone > 0)
}

fn is_initial_configure_sent(surface: &WlSurface) -> bool {
    with_states(surface, |states| {
        states
            .data_map
            .get::<LayerSurfaceData>()
            .and_then(|data| data.lock().ok().map(|guard| guard.initial_configure_sent))
            .unwrap_or(false)
    })
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used))]
mod tests {
    use gwm_core::Topology;

    use super::*;

    #[test]
    fn smart_asymmetric_routing_rules() {
        let topology = Topology::nested_dev();
        let primary = topology.output_by_role(MonitorRole::Primary).unwrap().0;
        let secondary = topology.output_by_role(MonitorRole::Secondary).unwrap().0;

        // 1. Explicit Overlay/Background on DP-1 -> honor DP-1.
        assert_eq!(
            decide_layer_output(
                Some(primary),
                Some(primary),
                Some(secondary),
                Some(primary),
                Layer::Overlay,
                ExclusiveZone::Neutral,
                KeyboardInteractivity::Exclusive,
            ),
            Some(LayerOutputDecision::UseOutput(primary))
        );
        assert_eq!(
            decide_layer_output(
                Some(primary),
                Some(primary),
                Some(secondary),
                Some(primary),
                Layer::Background,
                ExclusiveZone::DontCare,
                KeyboardInteractivity::None,
            ),
            Some(LayerOutputDecision::UseOutput(primary))
        );

        // 2. output == None + Overlay + Exclusive keyboard -> route to DP-1 (Fuzzel HUD).
        assert_eq!(
            decide_layer_output(
                None,
                Some(primary),
                Some(secondary),
                Some(primary),
                Layer::Overlay,
                ExclusiveZone::Neutral,
                KeyboardInteractivity::Exclusive,
            ),
            Some(LayerOutputDecision::UseOutput(primary))
        );

        // 3. output == None (all other surfaces: Waybar, Mako, etc.) -> route to HDMI-A-1.
        assert_eq!(
            decide_layer_output(
                None,
                Some(primary),
                Some(secondary),
                Some(primary),
                Layer::Top,
                ExclusiveZone::Exclusive(32),
                KeyboardInteractivity::None,
            ),
            Some(LayerOutputDecision::UseOutput(secondary))
        );
        assert_eq!(
            decide_layer_output(
                None,
                Some(primary),
                Some(secondary),
                Some(primary),
                Layer::Overlay,
                ExclusiveZone::Neutral,
                KeyboardInteractivity::None,
            ),
            Some(LayerOutputDecision::UseOutput(secondary))
        );

        // 4. Explicit DP-1 with exclusive_zone > 0 -> redirect to HDMI-A-1.
        assert_eq!(
            decide_layer_output(
                Some(primary),
                Some(primary),
                Some(secondary),
                Some(primary),
                Layer::Top,
                ExclusiveZone::Exclusive(30),
                KeyboardInteractivity::None,
            ),
            Some(LayerOutputDecision::RedirectPrimaryExclusiveToSecondary(
                secondary
            ))
        );
    }

    #[test]
    fn hdmi_vertical_offset_layer_popup_hit_matches_rendered_position() {
        // Hardware HDMI-A-1 sits at global origin (2560, 180) beside DP-1 (2560x1440).
        let hdmi_origin = Point::<i32, Logical>::from((2560, 180));
        let bar_layer_loc = Point::<i32, Logical>::from((0, 0));
        let popup_offset = Point::<i32, Logical>::from((120, 42));
        let popup_geo_loc = Point::<i32, Logical>::from((0, 0));
        let surface_offset = popup_offset - popup_geo_loc;

        // Rendered output-local top-left of popup on HDMI-A-1 is `bar_layer_loc + surface_offset`.
        let rendered_output_local = bar_layer_loc + surface_offset;
        // Click 15px right, 28px down inside the rendered popup on HDMI-A-1.
        let click_inside_popup = Point::<f64, Logical>::from((15.0, 28.0));
        let global_cursor = LogicalPoint::new(
            f64::from(hdmi_origin.x + rendered_output_local.x) + click_inside_popup.x,
            f64::from(hdmi_origin.y + rendered_output_local.y) + click_inside_popup.y,
        );

        let local_in_output = global_to_output_local_point(hdmi_origin, global_cursor);
        let local_in_layer = local_in_output - bar_layer_loc.to_f64();
        let hit_local = local_in_layer - surface_offset.to_f64();
        assert!((hit_local.x - click_inside_popup.x).abs() < 1e-9);
        assert!((hit_local.y - click_inside_popup.y).abs() < 1e-9);

        // `PointerHandle::motion` sends `global_cursor - global_origin` as surface-local coords.
        let global_origin = layer_surface_global_origin(hdmi_origin, bar_layer_loc, surface_offset);
        let delivered_x = global_cursor.x - global_origin.x;
        let delivered_y = global_cursor.y - global_origin.y;
        assert!((delivered_x - click_inside_popup.x).abs() < 1e-9);
        assert!((delivered_y - click_inside_popup.y).abs() < 1e-9);
    }
}
