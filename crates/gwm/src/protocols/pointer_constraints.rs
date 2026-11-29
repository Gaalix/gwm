//! `pointer-constraints-unstable-v1` and `zwp_relative_pointer_manager_v1` gaming pointer
//! support (`Milestone 3B.1`).
//!
//! Provides:
//! - [`PointerConstraintsHandler`] for `CompositorState` (auto-activating constraints when the
//!   focused pointer surface is inside the requested region and applying `cursor_position_hint`).
//! - Zero-allocation hot-path helpers for `input.rs`:
//!   - [`evaluate_pointer_motion`] — keeps `Locked` pointers frozen (bypassing dual-monitor seam
//!     warping while still delivering raw `RelativeMotionEvent`s) and clamps `Confined` pointers
//!     strictly inside the surface's confinement region and owning output bounds.
//!   - [`maybe_activate_constraint`] — activates pending constraints when pointer motion enters
//!     the constrained surface/region.
//!   - [`deactivate_active_constraint`] — deactivates active constraints on focus shifts
//!     (`Alt+Tab`, `Super+Space` exclusive HUD, VT switch, `Super+F`/`Super+O`) and applies any
//!     client `cursor_position_hint` cleanly clamped into active `Topology` bounds.

use gwm_core::{LogicalPoint, LogicalRect, OutputPresence, Topology};
use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::desktop::layer_map_for_output;
use smithay::input::pointer::PointerHandle;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle};
use smithay::wayland::compositor::{self, RectangleKind, RegionAttributes, SubsurfaceCachedState};
use smithay::wayland::pointer_constraints::{
    PointerConstraint, PointerConstraintsHandler, with_pointer_constraint,
};
use smithay::wayland::seat::WaylandFocus;
use tracing::debug;

use crate::state::CompositorState;

/// Outcome of evaluating an active pointer constraint for a relative pointer motion delta.
#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) enum ConstrainedMotion {
    /// No active pointer constraint governs this motion; proceed with normal seam mapping.
    Unconstrained,
    /// Pointer is locked in place: keep `state.pointer_location` frozen, bypass seam warping,
    /// and deliver only `RelativeMotionEvent`s.
    Locked,
    /// Pointer is confined inside a surface region: move to this clamped global coordinate
    /// without crossing the monitor seam, and deliver both `MotionEvent` and `RelativeMotionEvent`.
    Confined(LogicalPoint),
}

/// Geometry context of a mapped surface in global logical space.
#[derive(Copy, Clone, Debug)]
struct SurfaceGeometry {
    origin: Point<f64, Logical>,
    bounds: Rectangle<i32, Logical>,
    output_bounds: Option<LogicalRect>,
}

/// Evaluates whether the currently focused pointer surface holds an active `Locked` or `Confined`
/// constraint for a relative pointer motion `delta` (and activates an eligible pending constraint).
pub(crate) fn evaluate_pointer_motion(
    state: &mut CompositorState,
    delta: Point<f64, Logical>,
) -> ConstrainedMotion {
    if state.grab_owns_cursor_mapping || state.has_exclusive_layer_focus() {
        return ConstrainedMotion::Unconstrained;
    }

    let Some(pointer) = state.seat.get_pointer() else {
        return ConstrainedMotion::Unconstrained;
    };
    let Some(focused) = pointer.current_focus() else {
        return ConstrainedMotion::Unconstrained;
    };
    let Some(geo) = surface_geometry_for(state, &focused) else {
        return ConstrainedMotion::Unconstrained;
    };

    let current_local = Point::<f64, Logical>::new(
        state.pointer_location.x - geo.origin.x,
        state.pointer_location.y - geo.origin.y,
    );
    let proposed_local =
        Point::<f64, Logical>::new(current_local.x + delta.x, current_local.y + delta.y);
    let output_local = geo
        .output_bounds
        .map(|bounds| output_rect_in_surface_local(bounds, geo.origin));

    with_pointer_constraint(&focused, &pointer, |constraint| {
        let Some(constraint) = constraint else {
            return ConstrainedMotion::Unconstrained;
        };

        if !constraint.is_active() {
            if !point_in_constraint_region(current_local, geo.bounds, constraint.region()) {
                return ConstrainedMotion::Unconstrained;
            }
            constraint.activate();
            debug!("activated pointer constraint on focused surface");
        }

        match &*constraint {
            PointerConstraint::Locked(_) => ConstrainedMotion::Locked,
            PointerConstraint::Confined(confined) => {
                let clamped_local = confine_surface_local_point(
                    current_local,
                    proposed_local,
                    geo.bounds,
                    output_local,
                    confined.region(),
                );
                let global = LogicalPoint::new(
                    geo.origin.x + clamped_local.x,
                    geo.origin.y + clamped_local.y,
                );
                ConstrainedMotion::Confined(global)
            }
        }
    })
}

/// Activates an inactive pointer constraint on `surface` if the pointer is currently focused on
/// `surface`, no exclusive layer HUD is active, and the current pointer position falls inside the
/// constraint's region.
pub(crate) fn maybe_activate_constraint(
    state: &CompositorState,
    surface: &WlSurface,
    surface_origin: Point<f64, Logical>,
) -> bool {
    if state.has_exclusive_layer_focus() || state.grab_owns_cursor_mapping {
        return false;
    }

    let Some(pointer) = state.seat.get_pointer() else {
        return false;
    };
    if pointer.current_focus().as_ref() != Some(surface) {
        return false;
    }

    let bounds = surface_local_bounds(state, surface);
    let local = Point::<f64, Logical>::new(
        state.pointer_location.x - surface_origin.x,
        state.pointer_location.y - surface_origin.y,
    );

    with_pointer_constraint(surface, &pointer, |constraint| {
        let Some(constraint) = constraint else {
            return false;
        };
        if constraint.is_active() {
            return false;
        }
        if !point_in_constraint_region(local, bounds, constraint.region()) {
            return false;
        }
        constraint.activate();
        debug!("activated pending pointer constraint after pointer entry");
        true
    })
}

/// Returns `true` when the currently focused pointer surface holds an active `Locked` constraint.
pub(crate) fn is_pointer_locked(state: &CompositorState) -> bool {
    let Some(pointer) = state.seat.get_pointer() else {
        return false;
    };
    let Some(focused) = pointer.current_focus() else {
        return false;
    };
    with_pointer_constraint(&focused, &pointer, |constraint| {
        constraint.is_some_and(|c| c.is_active() && matches!(&*c, PointerConstraint::Locked(_)))
    })
}

/// Returns the global logical origin of `surface` for forwarding `RelativeMotionEvent` focus
/// metadata while a pointer lock is active.
pub(crate) fn focused_surface_origin(
    state: &CompositorState,
    surface: &WlSurface,
) -> Point<f64, Logical> {
    surface_geometry_for(state, surface).map_or_else(|| Point::new(0.0, 0.0), |geo| geo.origin)
}

/// Deactivates any active pointer constraint unless the constrained surface belongs to `target`
/// (matching either the surface itself or its subsurface tree root).
///
/// Use this on window focus updates so switching focus (`Alt+Tab`, clicking another window,
/// `xdg_activation_v1`) always unlocks/unconfines the previous surface while clicking inside the
/// already-focused game window preserves its active pointer lock.
pub(crate) fn deactivate_constraint_if_not_surface(
    state: &mut CompositorState,
    target: Option<&WlSurface>,
) -> bool {
    let Some(pointer) = state.seat.get_pointer() else {
        return false;
    };
    let Some(focused) = pointer.current_focus() else {
        return false;
    };

    if let Some(target_surface) = target {
        let (focused_root, _) = root_surface_with_offset(&focused);
        if &focused == target_surface || &focused_root == target_surface {
            return false;
        }
    }

    deactivate_active_constraint(state)
}

/// Deactivates any active pointer constraint on the currently focused pointer surface (for focus
/// transitions such as `Alt+Tab`, `Super+Space` exclusive HUD, VT switch, or `Super+F`/`Super+O`).
///
/// If a `Locked` constraint recorded a valid `cursor_position_hint`, warps `state.pointer_location`
/// to that hinted position clamped strictly within active `Topology` bounds.
pub(crate) fn deactivate_active_constraint(state: &mut CompositorState) -> bool {
    let Some(pointer) = state.seat.get_pointer() else {
        return false;
    };
    let Some(focused) = pointer.current_focus() else {
        return false;
    };

    let (deactivated, hint) = with_pointer_constraint(&focused, &pointer, |constraint| {
        let Some(constraint) = constraint else {
            return (false, None);
        };
        if !constraint.is_active() {
            return (false, None);
        }
        let hint = match &*constraint {
            PointerConstraint::Locked(locked) => locked.cursor_position_hint(),
            PointerConstraint::Confined(_) => None,
        };
        constraint.deactivate();
        (true, hint)
    });

    if deactivated {
        debug!(?hint, "deactivated active pointer constraint");
        if let Some(hint) = hint {
            apply_cursor_position_hint(state, &focused, hint);
        }
    }

    deactivated
}

/// Pure helper checking whether `point` lies inside a half-open logical rectangle `[x, x+w) x [y, y+h)`.
pub(crate) fn rect_contains_point(
    rect: Rectangle<i32, Logical>,
    point: Point<f64, Logical>,
) -> bool {
    if rect.size.w <= 0 || rect.size.h <= 0 {
        return false;
    }
    let min_x = f64::from(rect.loc.x);
    let min_y = f64::from(rect.loc.y);
    let max_x = f64::from(rect.loc.x.saturating_add(rect.size.w));
    let max_y = f64::from(rect.loc.y.saturating_add(rect.size.h));
    point.x >= min_x && point.x < max_x && point.y >= min_y && point.y < max_y
}

/// Pure ordered `RegionAttributes` membership test in `f64` logical coordinates.
pub(crate) fn region_contains_point(region: &RegionAttributes, point: Point<f64, Logical>) -> bool {
    let mut inside = false;
    for &(kind, rect) in &region.rects {
        if rect_contains_point(rect, point) {
            inside = matches!(kind, RectangleKind::Add);
        }
    }
    inside
}

/// Clamps `point` strictly inside the half-open rectangle `[x, x+w) x [y, y+h)` so the resulting
/// coordinate always satisfies [`rect_contains_point`] and never leaks onto an adjacent monitor.
pub(crate) fn clamp_point_to_rect(
    rect: Rectangle<i32, Logical>,
    point: Point<f64, Logical>,
) -> Point<f64, Logical> {
    let min_x = f64::from(rect.loc.x);
    let min_y = f64::from(rect.loc.y);
    let max_x = f64::from(rect.loc.x.saturating_add(rect.size.w))
        .next_down()
        .max(min_x);
    let max_y = f64::from(rect.loc.y.saturating_add(rect.size.h))
        .next_down()
        .max(min_y);
    Point::new(point.x.clamp(min_x, max_x), point.y.clamp(min_y, max_y))
}

/// Confines `proposed_local` strictly inside the intersection of `surface_bounds`,
/// `output_local_bounds` (preventing cross-monitor seam escapes), and the optional client
/// `region`.
///
/// Hot-path zero-allocation for `region == None`, for any interior point, and for all
/// `Add`-only regions.
pub(crate) fn confine_surface_local_point(
    current_local: Point<f64, Logical>,
    proposed_local: Point<f64, Logical>,
    surface_bounds: Rectangle<i32, Logical>,
    output_local_bounds: Option<Rectangle<i32, Logical>>,
    region: Option<&RegionAttributes>,
) -> Point<f64, Logical> {
    if !proposed_local.x.is_finite() || !proposed_local.y.is_finite() {
        return current_local;
    }

    let clip = match output_local_bounds {
        Some(output_rect) => surface_bounds.intersection(output_rect).unwrap_or_default(),
        None => surface_bounds,
    };
    if clip.size.w <= 0 || clip.size.h <= 0 {
        return current_local;
    }

    let Some(region) = region.filter(|r| !r.rects.is_empty()) else {
        return clamp_point_to_rect(clip, proposed_local);
    };

    // Fast path: point is already inside the effective confinement region (zero allocations).
    if rect_contains_point(clip, proposed_local) && region_contains_point(region, proposed_local) {
        return proposed_local;
    }

    let has_subtracts = region
        .rects
        .iter()
        .any(|(kind, _)| matches!(kind, RectangleKind::Subtract));

    if !has_subtracts {
        // Common case (single or multi-Add region): find nearest clamped point with zero allocs.
        let mut best: Option<(f64, Point<f64, Logical>)> = None;
        for &(_, rect) in &region.rects {
            let Some(clipped) = rect.intersection(clip) else {
                continue;
            };
            if clipped.size.w <= 0 || clipped.size.h <= 0 {
                continue;
            }
            consider_clamped_candidate(clipped, proposed_local, &mut best);
        }
        return best.map_or(current_local, |(_, point)| point);
    }

    // General case with subtracted holes: materialize disjoint positive rects, clip, and clamp.
    let mut effective_rects: Vec<Rectangle<i32, Logical>> = Vec::new();
    for &(kind, rect) in &region.rects {
        if rect.size.w <= 0 || rect.size.h <= 0 {
            continue;
        }
        match kind {
            RectangleKind::Add => {
                let additions = rect.subtract_rects(
                    effective_rects
                        .iter()
                        .filter(|existing| existing.overlaps_or_touches(rect))
                        .copied(),
                );
                effective_rects.extend(additions);
            }
            RectangleKind::Subtract => {
                effective_rects = Rectangle::subtract_rects_many_in_place(effective_rects, [rect]);
            }
        }
    }

    let mut best: Option<(f64, Point<f64, Logical>)> = None;
    for rect in effective_rects {
        let Some(clipped) = rect.intersection(clip) else {
            continue;
        };
        if clipped.size.w <= 0 || clipped.size.h <= 0 {
            continue;
        }
        consider_clamped_candidate(clipped, proposed_local, &mut best);
    }

    best.map_or(current_local, |(_, point)| point)
}

/// Translates a client's `cursor_position_hint` (in surface-local coordinates) to a valid global
/// compositor [`LogicalPoint`] clamped inside `surface_bounds` (when known) and active `Topology`
/// bounds.
///
/// Returns `None` if `hint` contains non-finite coordinates or no active output exists.
pub(crate) fn compute_hint_global_position(
    topology: &Topology,
    surface_origin: Point<f64, Logical>,
    surface_bounds: Option<Rectangle<i32, Logical>>,
    hint: Point<f64, Logical>,
) -> Option<LogicalPoint> {
    if !hint.x.is_finite() || !hint.y.is_finite() {
        return None;
    }

    let local = match surface_bounds {
        Some(bounds) if bounds.size.w > 0 && bounds.size.h > 0 => clamp_point_to_rect(bounds, hint),
        _ => hint,
    };
    let candidate = LogicalPoint::new(surface_origin.x + local.x, surface_origin.y + local.y);
    if topology.output_at(candidate).is_some() {
        return Some(candidate);
    }

    // Clamp into the closest active output so a hint can never place the cursor into dead space.
    let mut best: Option<(f64, LogicalPoint)> = None;
    for (_, record) in topology.iter() {
        if record.presence != OutputPresence::Active {
            continue;
        }
        let b = record.spec.logical_bounds;
        let rect = Rectangle::<i32, Logical>::new((b.x, b.y).into(), (b.w, b.h).into());
        let clamped_pt = clamp_point_to_rect(rect, Point::new(candidate.x, candidate.y));
        let clamped = LogicalPoint::new(clamped_pt.x, clamped_pt.y);
        let dx = candidate.x - clamped.x;
        let dy = candidate.y - clamped.y;
        let dist_sq = dx * dx + dy * dy;
        if best.is_none_or(|(best_dist, _)| dist_sq < best_dist) {
            best = Some((dist_sq, clamped));
        }
    }

    best.map(|(_, point)| point)
}

fn consider_clamped_candidate(
    rect: Rectangle<i32, Logical>,
    proposed: Point<f64, Logical>,
    best: &mut Option<(f64, Point<f64, Logical>)>,
) {
    let clamped = clamp_point_to_rect(rect, proposed);
    let dx = proposed.x - clamped.x;
    let dy = proposed.y - clamped.y;
    let dist_sq = dx * dx + dy * dy;
    if best.is_none_or(|(best_dist, _)| dist_sq < best_dist) {
        *best = Some((dist_sq, clamped));
    }
}

fn point_in_constraint_region(
    local_point: Point<f64, Logical>,
    surface_bounds: Rectangle<i32, Logical>,
    region: Option<&RegionAttributes>,
) -> bool {
    if surface_bounds.size.w > 0
        && surface_bounds.size.h > 0
        && !rect_contains_point(surface_bounds, local_point)
    {
        return false;
    }

    match region {
        Some(attrs) if !attrs.rects.is_empty() => region_contains_point(attrs, local_point),
        _ => true,
    }
}

fn output_rect_in_surface_local(
    output_bounds: LogicalRect,
    surface_origin: Point<f64, Logical>,
) -> Rectangle<i32, Logical> {
    #[allow(clippy::cast_possible_truncation)]
    let origin_x = surface_origin.x.round() as i32;
    #[allow(clippy::cast_possible_truncation)]
    let origin_y = surface_origin.y.round() as i32;
    Rectangle::new(
        (output_bounds.x - origin_x, output_bounds.y - origin_y).into(),
        (output_bounds.w, output_bounds.h).into(),
    )
}

fn apply_cursor_position_hint(
    state: &mut CompositorState,
    surface: &WlSurface,
    hint: Point<f64, Logical>,
) {
    let Some(geo) = surface_geometry_for(state, surface) else {
        return;
    };
    let bounds = (geo.bounds.size.w > 0 && geo.bounds.size.h > 0).then_some(geo.bounds);
    if let Some(warped) =
        compute_hint_global_position(&state.core.topology, geo.origin, bounds, hint)
    {
        state.pointer_location = warped;
        debug!(
            ?hint,
            ?warped,
            "applied locked pointer cursor_position_hint"
        );
    }
}

fn root_surface_with_offset(surface: &WlSurface) -> (WlSurface, Point<i32, Logical>) {
    let mut current = surface.clone();
    let mut total_offset = Point::<i32, Logical>::from((0, 0));
    while let Some(parent) = compositor::get_parent(&current) {
        let step = compositor::with_states(&current, |states| {
            states
                .cached_state
                .get::<SubsurfaceCachedState>()
                .current()
                .location
        });
        total_offset += step;
        current = parent;
    }
    (current, total_offset)
}

fn surface_local_bounds(state: &CompositorState, surface: &WlSurface) -> Rectangle<i32, Logical> {
    if let Some(size) = with_renderer_surface_state(surface, |s| s.surface_size()).flatten() {
        return Rectangle::from_size(size);
    }
    surface_geometry_for(state, surface).map_or_else(Rectangle::default, |geo| geo.bounds)
}

fn surface_geometry_for(state: &CompositorState, surface: &WlSurface) -> Option<SurfaceGeometry> {
    let (root, sub_offset) = root_surface_with_offset(surface);
    let explicit_size = with_renderer_surface_state(surface, |s| s.surface_size()).flatten();

    for window in state.desktop.space.elements() {
        if window.wl_surface().as_deref() != Some(&root) {
            continue;
        }
        let window_loc = state.desktop.space.element_location(window)?;
        let win_geo = window.geometry();
        let origin = (window_loc - win_geo.loc + sub_offset).to_f64();
        let size = explicit_size.unwrap_or(win_geo.size);
        let output_bounds = CompositorState::window_id_of(window)
            .and_then(|id| state.core.windows.get(id))
            .and_then(|record| state.core.topology.get(record.output))
            .map(|out| out.spec.logical_bounds)
            .or_else(|| {
                state
                    .core
                    .topology
                    .output_at(state.pointer_location)
                    .map(|(_, out)| out.spec.logical_bounds)
            });

        return Some(SurfaceGeometry {
            origin,
            bounds: Rectangle::from_size(size),
            output_bounds,
        });
    }

    for (output_id, output) in &state.desktop.outputs {
        let Some(output_record) = state.core.topology.get(output_id) else {
            continue;
        };
        let map = layer_map_for_output(output);
        for layer in map.layers() {
            if layer.wl_surface() != &root {
                continue;
            }
            let Some(layer_geo) = map.layer_geometry(layer) else {
                continue;
            };
            let out_bounds = output_record.spec.logical_bounds;
            let origin = Point::<i32, Logical>::from((
                out_bounds.x + layer_geo.loc.x + sub_offset.x,
                out_bounds.y + layer_geo.loc.y + sub_offset.y,
            ))
            .to_f64();
            let size = explicit_size.unwrap_or(layer_geo.size);
            return Some(SurfaceGeometry {
                origin,
                bounds: Rectangle::from_size(size),
                output_bounds: Some(out_bounds),
            });
        }
    }

    None
}

impl PointerConstraintsHandler for CompositorState {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        if self.has_exclusive_layer_focus() || self.grab_owns_cursor_mapping {
            return;
        }
        if pointer.current_focus().as_ref() != Some(surface) {
            return;
        }
        let Some(geo) = surface_geometry_for(self, surface) else {
            return;
        };
        let local = Point::<f64, Logical>::new(
            self.pointer_location.x - geo.origin.x,
            self.pointer_location.y - geo.origin.y,
        );
        with_pointer_constraint(surface, pointer, |constraint| {
            if let Some(constraint) = constraint
                && !constraint.is_active()
                && point_in_constraint_region(local, geo.bounds, constraint.region())
            {
                constraint.activate();
                debug!("activated newly created pointer constraint");
            }
        });
    }

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        location: Point<f64, Logical>,
    ) {
        if pointer.current_focus().as_ref() != Some(surface) {
            return;
        }
        let is_active_lock = with_pointer_constraint(surface, pointer, |constraint| {
            constraint.is_some_and(|c| c.is_active() && matches!(&*c, PointerConstraint::Locked(_)))
        });
        if is_active_lock {
            apply_cursor_position_hint(self, surface, location);
        }
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::float_cmp, clippy::unwrap_used))]
mod tests {
    use gwm_core::MonitorRole;

    use super::*;

    #[test]
    fn confined_pointer_clamps_inside_surface_and_never_crosses_monitor_seam() {
        let topology = Topology::hardware_default();
        let primary = topology
            .output_by_role(MonitorRole::Primary)
            .unwrap()
            .1
            .spec
            .logical_bounds;
        let surface_bounds =
            Rectangle::<i32, Logical>::new((0, 0).into(), (primary.w, primary.h).into());
        let output_local = surface_bounds;
        let mid_y = f64::from(primary.h) / 2.0;
        let seam_x = f64::from(primary.w);
        let current = Point::new(seam_x - 60.0, mid_y);

        // Moving 200px right past the DP-1/HDMI-A-1 bezel seam must stay strictly inside DP-1.
        let clamped = confine_surface_local_point(
            current,
            Point::new(seam_x + 140.0, mid_y),
            surface_bounds,
            Some(output_local),
            None,
        );
        assert!(clamped.x < seam_x);
        assert!(clamped.x >= seam_x - 1.0);
        assert_eq!(clamped.y, mid_y);
        assert!(rect_contains_point(output_local, clamped));

        // Negative coordinates clamp strictly onto origin (0, 0).
        let clamped_neg = confine_surface_local_point(
            current,
            Point::new(-50.0, -20.0),
            surface_bounds,
            Some(output_local),
            None,
        );
        assert_eq!(clamped_neg, Point::new(0.0, 0.0));
    }

    #[test]
    fn confined_pointer_respects_custom_add_and_subtract_regions() {
        let surface_bounds = Rectangle::<i32, Logical>::new((0, 0).into(), (1000, 1000).into());
        let add_only = RegionAttributes {
            rects: vec![(
                RectangleKind::Add,
                Rectangle::new((100, 100).into(), (400, 300).into()),
            )],
        };

        // Inside region -> untouched.
        let inside = confine_surface_local_point(
            Point::new(200.0, 200.0),
            Point::new(250.0, 250.0),
            surface_bounds,
            None,
            Some(&add_only),
        );
        assert_eq!(inside, Point::new(250.0, 250.0));

        // Outside Add region -> clamped strictly into [100, 500) x [100, 400).
        let outside = confine_surface_local_point(
            Point::new(200.0, 200.0),
            Point::new(800.0, 50.0),
            surface_bounds,
            None,
            Some(&add_only),
        );
        assert!(outside.x < 500.0 && outside.x >= 499.0);
        assert_eq!(outside.y, 100.0);
        assert!(region_contains_point(&add_only, outside));

        // Region with a subtracted central hole [200, 300) x [200, 300) inside [0, 500) x [0, 500).
        let with_hole = RegionAttributes {
            rects: vec![
                (
                    RectangleKind::Add,
                    Rectangle::new((0, 0).into(), (500, 500).into()),
                ),
                (
                    RectangleKind::Subtract,
                    Rectangle::new((200, 200).into(), (100, 100).into()),
                ),
            ],
        };
        assert!(!region_contains_point(&with_hole, Point::new(250.0, 250.0)));
        let pushed_out = confine_surface_local_point(
            Point::new(190.0, 250.0),
            Point::new(210.0, 250.0),
            surface_bounds,
            None,
            Some(&with_hole),
        );
        assert!(region_contains_point(&with_hole, pushed_out));
        assert!(pushed_out.x < 200.0);
    }

    #[test]
    fn confined_pointer_clips_overhanging_window_to_owning_output() {
        let topology = Topology::hardware_default();
        let primary = topology
            .output_by_role(MonitorRole::Primary)
            .unwrap()
            .1
            .spec
            .logical_bounds;
        // Window starts 360px left of the primary right seam and overhangs it by 240px.
        let origin_x = primary.right() - 360;
        let surface_bounds = Rectangle::<i32, Logical>::new((0, 0).into(), (600, 400).into());
        let output_local =
            output_rect_in_surface_local(primary, Point::new(f64::from(origin_x), 100.0));
        let clamped = confine_surface_local_point(
            Point::new(300.0, 200.0),
            Point::new(500.0, 200.0),
            surface_bounds,
            Some(output_local),
            None,
        );
        // Must clamp at local x < 360 (global x < primary.right()), never entering HDMI-A-1.
        assert!(clamped.x < 360.0);
        assert!(clamped.x >= 359.0);
        assert_eq!(clamped.y, 200.0);
    }

    #[test]
    fn cursor_position_hint_translates_and_clamps_to_surface_and_topology() {
        let topology = Topology::nested_dev();
        let origin = Point::new(100.0, 50.0);
        let surface_bounds = Rectangle::<i32, Logical>::new((0, 0).into(), (800, 600).into());

        // Normal in-bounds hint -> exact global translation.
        let valid = compute_hint_global_position(
            &topology,
            origin,
            Some(surface_bounds),
            Point::new(400.0, 300.0),
        );
        assert_eq!(valid, Some(LogicalPoint::new(500.0, 350.0)));

        // Out-of-bounds hint clamps inside surface and active topology.
        let clamped = compute_hint_global_position(
            &topology,
            origin,
            Some(surface_bounds),
            Point::new(9999.0, -50.0),
        );
        let pos = clamped.unwrap();
        assert!(pos.x < 900.0 && pos.x >= 899.0);
        assert_eq!(pos.y, 50.0);
        assert!(topology.output_at(pos).is_some());

        // Non-finite hint is safely rejected.
        assert_eq!(
            compute_hint_global_position(
                &topology,
                origin,
                Some(surface_bounds),
                Point::new(f64::NAN, 100.0),
            ),
            None
        );
    }
}
