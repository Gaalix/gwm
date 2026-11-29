//! Shared 6-layer GLES render-element composition used by both native DRM (`backend/udev.rs`)
//! and nested `winit` (`backend/winit.rs`).
//!
//! Strict front-to-back Z-order:
//! 1. Cursor (client `WlSurface` or cached themed `XCursor` via `cursor.rs`)
//! 2. `Layer::Overlay` (+ popups)
//! 3. `Layer::Top` (+ popups)
//! 4. Mapped windows (+ popups + `1px #1E1E2E` borders, omitted on solo maximized/fullscreen `DP-1`)
//! 5. `Layer::Bottom` & `Layer::Background`
//! 6. Per-output background (`#000000` OLED / `#0D0D10` IPS, plus 1px seam divider in combined canvas)

use std::time::Duration;

use gwm_core::{
    LogicalPoint, LogicalRect, MonitorRole, OutputId, Topology, WindowArena, WindowId, WindowMode,
};
use slotmap::SecondaryMap;
use smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement;
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::element::{AsRenderElements, Id, Kind};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::utils::CommitCounter;
use smithay::desktop::layer_map_for_output;
use smithay::desktop::utils::{send_frames_surface_tree, with_surfaces_surface_tree};
use smithay::output::Output;
use smithay::utils::{Logical, Point, Rectangle, Scale, Size};
use smithay::wayland::compositor::{SurfaceAttributes, SurfaceData};
use smithay::wayland::shell::wlr_layer::Layer;

use crate::state::{CompositorState, SPLIT_GAP_PX};

/// True black OLED canvas (`#000000`) for `DP-1`.
pub(crate) const OLED_PRIMARY_BG: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
/// Elevated Mission Control surface (`#0D0D10`) for `HDMI-A-1`.
pub(crate) const IPS_SECONDARY_BG: [f32; 4] = [13.0 / 255.0, 13.0 / 255.0, 16.0 / 255.0, 1.0];
/// Subtle 1px divider & split/floating window border (`#1E1E2E`).
pub(crate) const BORDER_COLOR: [f32; 4] = [30.0 / 255.0, 30.0 / 255.0, 46.0 / 255.0, 1.0];
/// Dead-zone backdrop outside active monitor rectangles in combined-canvas mode.
pub(crate) const DEAD_SPACE_CLEAR: [f32; 4] = [0.03, 0.03, 0.04, 1.0];
/// Outer window border width in logical pixels.
pub(crate) const WINDOW_BORDER_PX: i32 = 1;
/// Generous logical pixel margin around an output edge so cursors straddling the shared
/// vertical bezel seam render smoothly on both monitors without bleeding onto distant outputs.
pub(crate) const CURSOR_SEAM_MARGIN_PX: i32 = 128;

smithay::render_elements! {
    /// Unified render element type emitted by [`build_output_elements`] and
    /// [`build_combined_canvas_elements`], directly consumable by both `DrmCompositor`
    /// and `OutputDamageTracker`.
    pub(crate) GwmRenderElement<=GlesRenderer>;
    Surface = WaylandSurfaceRenderElement<GlesRenderer>,
    Cursor = MemoryRenderBufferRenderElement<GlesRenderer>,
    Solid = SolidColorRenderElement,
}

/// Stable element [`Id`] cache persisted across frames so `OutputDamageTracker`
/// never incurs spurious full-frame damage from regenerated IDs.
pub(crate) struct RenderCache {
    primary_bg: Id,
    secondary_bg: Id,
    seam_divider: Id,
    /// Stable `[top, bottom, left, right]` border IDs per mapped window.
    window_borders: SecondaryMap<WindowId, [Id; 4]>,
}

impl Default for RenderCache {
    fn default() -> Self {
        Self::new()
    }
}

impl RenderCache {
    /// Creates a fresh render ID cache.
    pub(crate) fn new() -> Self {
        Self {
            primary_bg: Id::new(),
            secondary_bg: Id::new(),
            seam_divider: Id::new(),
            window_borders: SecondaryMap::new(),
        }
    }

    /// Prunes border IDs belonging to windows that are no longer mapped.
    pub(crate) fn prune(&mut self, state: &CompositorState) {
        self.window_borders
            .retain(|window_id, _| state.desktop.windows.contains_key(window_id));
    }

    fn border_ids_for(&mut self, window_id: WindowId) -> [Id; 4] {
        if let Some(ids) = self.window_borders.get(window_id) {
            return ids.clone();
        }
        let ids = [Id::new(), Id::new(), Id::new(), Id::new()];
        self.window_borders.insert(window_id, ids.clone());
        ids
    }

    fn background_for_role(&self, role: MonitorRole) -> (Id, [f32; 4]) {
        let id = match role {
            MonitorRole::Primary => self.primary_bg.clone(),
            MonitorRole::Secondary => self.secondary_bg.clone(),
        };
        (id, background_color_for_role(role))
    }
}

/// Returns the canonical background RGBA color for `role` (`#000000` OLED / `#0D0D10` IPS).
pub(crate) const fn background_color_for_role(role: MonitorRole) -> [f32; 4] {
    match role {
        MonitorRole::Primary => OLED_PRIMARY_BG,
        MonitorRole::Secondary => IPS_SECONDARY_BG,
    }
}

/// Translates a global logical integer point into output-local coordinates (`global - origin`).
pub(crate) const fn global_to_output_local(
    global: Point<i32, Logical>,
    output_origin: Point<i32, Logical>,
) -> Point<i32, Logical> {
    Point::new(global.x - output_origin.x, global.y - output_origin.y)
}

/// Translates a global logical floating-point position into output-local coordinates.
pub(crate) fn global_point_f64_to_output_local(
    global: LogicalPoint,
    output_origin: Point<i32, Logical>,
) -> Point<f64, Logical> {
    Point::new(
        global.x - f64::from(output_origin.x),
        global.y - f64::from(output_origin.y),
    )
}

/// Returns `true` when `rect` in global logical space overlaps `output_bounds`.
pub(crate) const fn rect_intersects_output(
    rect: Rectangle<i32, Logical>,
    output_bounds: LogicalRect,
) -> bool {
    if rect.size.w <= 0 || rect.size.h <= 0 || output_bounds.w <= 0 || output_bounds.h <= 0 {
        return false;
    }
    let rect_right = rect.loc.x.saturating_add(rect.size.w);
    let rect_bottom = rect.loc.y.saturating_add(rect.size.h);
    rect.loc.x < output_bounds.right()
        && rect_right > output_bounds.x
        && rect.loc.y < output_bounds.bottom()
        && rect_bottom > output_bounds.y
}

/// Returns `true` when `pointer` in global logical space is inside `output_bounds`
/// expanded by `margin_px` on each side.
pub(crate) fn pointer_near_output(
    pointer: LogicalPoint,
    output_bounds: LogicalRect,
    margin_px: i32,
) -> bool {
    let min_x = f64::from(output_bounds.x.saturating_sub(margin_px));
    let max_x = f64::from(output_bounds.right().saturating_add(margin_px));
    let min_y = f64::from(output_bounds.y.saturating_sub(margin_px));
    let max_y = f64::from(output_bounds.bottom().saturating_add(margin_px));
    pointer.x >= min_x && pointer.x < max_x && pointer.y >= min_y && pointer.y < max_y
}

/// Returns `true` when `window_id` is a solo 100%-maximized or fullscreen window on `DP-1`.
pub(crate) fn is_solo_maximized_or_fullscreen_on_primary(
    topology: &Topology,
    windows: &WindowArena,
    window_id: WindowId,
) -> bool {
    let Some(record) = windows.get(window_id) else {
        return false;
    };
    if !matches!(
        record.mode,
        WindowMode::Maximized | WindowMode::Fullscreen { .. }
    ) {
        return false;
    }
    let Some((primary_id, _)) = topology.output_by_role(MonitorRole::Primary) else {
        return false;
    };
    record.output == primary_id && windows.windows_on_output(primary_id).count() == 1
}

/// Pure border-visibility predicate: returns `true` when `window_id` should render the
/// `1px #1E1E2E` outer frame (floating and snapped windows only; strictly omitted for
/// maximized/fullscreen windows, including solo 100%-maximized/fullscreen on `DP-1`).
pub(crate) fn should_draw_border(
    topology: &Topology,
    windows: &WindowArena,
    window_id: WindowId,
) -> bool {
    let Some(record) = windows.get(window_id) else {
        return false;
    };
    if is_solo_maximized_or_fullscreen_on_primary(topology, windows, window_id) {
        return false;
    }
    matches!(
        record.mode,
        WindowMode::Floating(_) | WindowMode::Snapped(_)
    )
}

/// Builds the 6-layer render-element list for a single physical output (`output_id`),
/// translating all global logical coordinates into output-local space (`-output_origin`).
///
/// Clears and reuses `elements` to avoid top-level per-frame heap allocations on the
/// 240 Hz hot path. Intended for per-CRTC `DrmCompositor` rendering in `backend/udev.rs`.
pub(crate) fn build_output_elements(
    renderer: &mut GlesRenderer,
    state: &mut CompositorState,
    cache: &mut RenderCache,
    output_id: OutputId,
    scale: Scale<f64>,
    elements: &mut Vec<GwmRenderElement>,
) {
    elements.clear();

    let Some(output_bounds) = state
        .core
        .topology
        .get(output_id)
        .map(|record| record.spec.logical_bounds)
    else {
        return;
    };
    let Some(output) = state.desktop.outputs.get(output_id).cloned() else {
        return;
    };

    let output_origin = Point::<i32, Logical>::new(output_bounds.x, output_bounds.y);
    let elapsed_ms = clock_elapsed_ms(state);

    // 1. Cursor (only when near or inside this output).
    if pointer_near_output(state.pointer_location, output_bounds, CURSOR_SEAM_MARGIN_PX) {
        let pointer_local = global_point_f64_to_output_local(state.pointer_location, output_origin);
        state
            .cursor
            .push_render_elements(renderer, pointer_local, scale, elapsed_ms, elements);
    }

    // 2. `Layer::Overlay` (+ popups) on this output (layer geometry is already output-local).
    push_single_output_layer_elements(
        renderer,
        &output,
        Point::new(0, 0),
        scale,
        Layer::Overlay,
        elements,
    );

    // 3. `Layer::Top` (+ popups) on this output.
    push_single_output_layer_elements(
        renderer,
        &output,
        Point::new(0, 0),
        scale,
        Layer::Top,
        elements,
    );

    // 4. Mapped windows (+ popups + 1px #1E1E2E borders) intersecting or owned by this output.
    push_window_elements(
        renderer,
        state,
        cache,
        Some((output_id, output_bounds)),
        output_origin,
        scale,
        elements,
    );

    // 5. `Layer::Bottom` & `Layer::Background` on this output.
    push_single_output_layer_elements(
        renderer,
        &output,
        Point::new(0, 0),
        scale,
        Layer::Bottom,
        elements,
    );
    push_single_output_layer_elements(
        renderer,
        &output,
        Point::new(0, 0),
        scale,
        Layer::Background,
        elements,
    );

    // 6. Per-output background (`#000000` OLED / `#0D0D10` IPS) is supplied directly as
    //    `DrmCompositor::render_frame`'s `clear_color` via `background_color_for_role(role)`,
    //    avoiding a redundant full-screen solid-color fill pass on every damaged frame.
}

/// Builds the 6-layer render-element list for the combined multi-output logical canvas
/// used by the nested `winit` backend, including the 1px seam divider and per-output
/// backgrounds across every output in [`Topology`].
///
/// Clears and reuses `elements` to avoid top-level per-frame heap allocations.
pub(crate) fn build_combined_canvas_elements(
    renderer: &mut GlesRenderer,
    state: &mut CompositorState,
    cache: &mut RenderCache,
    scale: Scale<f64>,
    elements: &mut Vec<GwmRenderElement>,
) {
    elements.clear();

    let elapsed_ms = clock_elapsed_ms(state);
    let pointer_canvas = global_point_f64_to_output_local(state.pointer_location, Point::new(0, 0));

    // 1. Cursor in global canvas coordinates.
    state
        .cursor
        .push_render_elements(renderer, pointer_canvas, scale, elapsed_ms, elements);

    // 2. `Layer::Overlay` (+ popups) across all outputs.
    push_all_outputs_layer_elements(renderer, state, scale, Layer::Overlay, elements);

    // 3. `Layer::Top` (+ popups) across all outputs.
    push_all_outputs_layer_elements(renderer, state, scale, Layer::Top, elements);

    // 4. Mapped windows (+ popups + 1px #1E1E2E borders) in global canvas space.
    push_window_elements(
        renderer,
        state,
        cache,
        None,
        Point::new(0, 0),
        scale,
        elements,
    );

    // 5. `Layer::Bottom` & `Layer::Background` across all outputs.
    push_all_outputs_layer_elements(renderer, state, scale, Layer::Bottom, elements);
    push_all_outputs_layer_elements(renderer, state, scale, Layer::Background, elements);

    // 6a. Subtle 1px seam divider spanning the shared vertical bezel derived from topology bounds.
    if let (Some((_, primary)), Some((_, secondary))) = (
        state.core.topology.output_by_role(MonitorRole::Primary),
        state.core.topology.output_by_role(MonitorRole::Secondary),
    ) {
        let p = primary.spec.logical_bounds;
        let s = secondary.spec.logical_bounds;
        let seam_x = p.right();
        let seam_y = p.y.max(s.y);
        let seam_h = (p.bottom().min(s.bottom()) - seam_y).max(0);
        if seam_h > 0 {
            let seam_rect =
                Rectangle::<i32, Logical>::new((seam_x, seam_y).into(), (1, seam_h).into())
                    .to_physical_precise_round(scale);
            elements.push(GwmRenderElement::Solid(SolidColorRenderElement::new(
                cache.seam_divider.clone(),
                seam_rect,
                CommitCounter::default(),
                BORDER_COLOR,
                Kind::Unspecified,
            )));
        }
    }

    // 6b. Per-output backgrounds (`#000000` OLED / `#0D0D10` IPS).
    for (_, record) in state.core.topology.iter() {
        let b = record.spec.logical_bounds;
        let rect = Rectangle::<i32, Logical>::new((b.x, b.y).into(), (b.w, b.h).into())
            .to_physical_precise_round(scale);
        let (id, color) = cache.background_for_role(record.spec.role);
        elements.push(GwmRenderElement::Solid(SolidColorRenderElement::new(
            id,
            rect,
            CommitCounter::default(),
            color,
            Kind::Unspecified,
        )));
    }
}

/// Sends `wl_surface::frame` callbacks for windows, layer surfaces, and (if present on
/// `output_id`) any active client cursor surface belonging to a single output.
///
/// Used by decoupled per-CRTC vblank loops in `backend/udev.rs` so `DP-1` (240 Hz) and
/// `HDMI-A-1` (100 Hz) pace their own clients independently. Pass `Some(Duration::ZERO)` on
/// genuine `VBlank` / presented frames, or a coarser throttle duration on fallback/empty frames
/// to prevent unthrottled client callback spin loops.
pub(crate) fn send_output_frame_callbacks(
    state: &CompositorState,
    output_id: OutputId,
    time: impl Into<Duration> + Copy,
    throttle: Option<Duration>,
) {
    let Some(output) = state.desktop.outputs.get(output_id) else {
        return;
    };
    let Some(output_bounds) = state
        .core
        .topology
        .get(output_id)
        .map(|record| record.spec.logical_bounds)
    else {
        return;
    };

    for window in state.desktop.space.elements() {
        let on_output = window_belongs_to_or_intersects(state, window, output_id, output_bounds);
        if on_output {
            window.send_frame(output, time, throttle, |_, _| Some(output.clone()));
        }
    }

    let layer_map = layer_map_for_output(output);
    for layer in layer_map.layers() {
        layer.send_frame(output, time, throttle, |_, _| Some(output.clone()));
    }

    if let Some(cursor_surface) = state.cursor.active_surface()
        && pointer_near_output(state.pointer_location, output_bounds, CURSOR_SEAM_MARGIN_PX)
    {
        send_frames_surface_tree(cursor_surface, output, time, throttle, |_, _| {
            Some(output.clone())
        });
    }
}

/// Sends `wl_surface::frame` callbacks across every mapped output (used by combined-canvas `winit`).
pub(crate) fn send_all_output_frame_callbacks(
    state: &CompositorState,
    time: impl Into<Duration> + Copy,
    throttle: Option<Duration>,
) {
    for output_id in state.desktop.outputs.keys() {
        send_output_frame_callbacks(state, output_id, time, throttle);
    }
}

/// Zero-allocation check returning `true` if any mapped window (managed or override-redirect),
/// popup, layer surface, or active client cursor surface on `output_id` currently holds at least
/// one queued `wl_surface::frame` callback.
pub(crate) fn has_pending_frame_callbacks(state: &CompositorState, output_id: OutputId) -> bool {
    let Some(output) = state.desktop.outputs.get(output_id) else {
        return false;
    };
    let Some(output_bounds) = state
        .core
        .topology
        .get(output_id)
        .map(|record| record.spec.logical_bounds)
    else {
        return false;
    };

    for window in state.desktop.space.elements() {
        if window_belongs_to_or_intersects(state, window, output_id, output_bounds) {
            let mut has_pending = false;
            window.with_surfaces(|_surface, states| {
                if !has_pending && surface_data_has_frame_callbacks(states) {
                    has_pending = true;
                }
            });
            if has_pending {
                return true;
            }
        }
    }

    let layer_map = layer_map_for_output(output);
    for layer in layer_map.layers() {
        let mut has_pending = false;
        layer.with_surfaces(|_surface, states| {
            if !has_pending && surface_data_has_frame_callbacks(states) {
                has_pending = true;
            }
        });
        if has_pending {
            return true;
        }
    }

    if let Some(cursor_surface) = state.cursor.active_surface()
        && pointer_near_output(state.pointer_location, output_bounds, CURSOR_SEAM_MARGIN_PX)
    {
        let mut has_pending = false;
        with_surfaces_surface_tree(cursor_surface, |_surface, states| {
            if !has_pending && surface_data_has_frame_callbacks(states) {
                has_pending = true;
            }
        });
        return has_pending;
    }

    false
}

fn surface_data_has_frame_callbacks(states: &SurfaceData) -> bool {
    !states
        .cached_state
        .get::<SurfaceAttributes>()
        .current()
        .frame_callbacks
        .is_empty()
}

fn clock_elapsed_ms(state: &CompositorState) -> u32 {
    let elapsed: Duration = state.clock.now().into();
    u32::try_from(elapsed.as_millis() & u128::from(u32::MAX)).unwrap_or(0)
}

fn push_all_outputs_layer_elements(
    renderer: &mut GlesRenderer,
    state: &CompositorState,
    scale: Scale<f64>,
    layer_kind: Layer,
    elements: &mut Vec<GwmRenderElement>,
) {
    for (output_id, output) in &state.desktop.outputs {
        let Some(output_record) = state.core.topology.get(output_id) else {
            continue;
        };
        let origin = Point::<i32, Logical>::new(
            output_record.spec.logical_bounds.x,
            output_record.spec.logical_bounds.y,
        );
        push_single_output_layer_elements(renderer, output, origin, scale, layer_kind, elements);
    }
}

fn push_single_output_layer_elements(
    renderer: &mut GlesRenderer,
    output: &Output,
    offset: Point<i32, Logical>,
    scale: Scale<f64>,
    layer_kind: Layer,
    elements: &mut Vec<GwmRenderElement>,
) {
    let map = layer_map_for_output(output);
    for layer_surface in map.layers_on(layer_kind).rev() {
        let Some(geo) = map.layer_geometry(layer_surface) else {
            continue;
        };
        let render_loc = (offset + geo.loc).to_physical_precise_round(scale);
        let layer_elements: Vec<GwmRenderElement> =
            layer_surface.render_elements(renderer, render_loc, scale, 1.0);
        elements.extend(layer_elements);
    }
}

fn push_window_elements(
    renderer: &mut GlesRenderer,
    state: &CompositorState,
    cache: &mut RenderCache,
    output_filter: Option<(OutputId, LogicalRect)>,
    output_origin: Point<i32, Logical>,
    scale: Scale<f64>,
    elements: &mut Vec<GwmRenderElement>,
) {
    // `space.elements()` is bottom-to-top, so `.rev()` yields front-to-back order.
    for window in state.desktop.space.elements().rev() {
        let Some(loc) = state.desktop.space.element_location(window) else {
            continue;
        };
        if let Some((output_id, output_bounds)) = output_filter
            && !window_belongs_to_or_intersects(state, window, output_id, output_bounds)
        {
            continue;
        }

        let local_loc = global_to_output_local(loc, output_origin);
        let win_geo = window.geometry();
        let render_loc = (local_loc - win_geo.loc).to_physical_precise_round(scale);
        let win_elements: Vec<GwmRenderElement> =
            window.render_elements(renderer, render_loc, scale, 1.0);
        elements.extend(win_elements);

        if let Some(window_id) = CompositorState::window_id_of(window)
            && state.should_draw_window_border(window_id)
        {
            let frame_size = if win_geo.size.w > 0 && win_geo.size.h > 0 {
                win_geo.size
            } else if let Some(record) = state.core.windows.get(window_id)
                && let Some(output_record) = state.core.topology.get(record.output)
            {
                let eff = record.effective_rect_on(output_record, SPLIT_GAP_PX);
                Size::new(eff.w, eff.h)
            } else {
                continue;
            };
            push_window_border_elements(
                cache.border_ids_for(window_id),
                local_loc,
                frame_size,
                scale,
                elements,
            );
        }
    }
}

fn window_belongs_to_or_intersects(
    state: &CompositorState,
    window: &smithay::desktop::Window,
    output_id: OutputId,
    output_bounds: LogicalRect,
) -> bool {
    if let Some(window_id) = CompositorState::window_id_of(window)
        && state
            .core
            .windows
            .get(window_id)
            .is_some_and(|record| record.output == output_id)
    {
        return true;
    }
    let Some(loc) = state.desktop.space.element_location(window) else {
        return false;
    };
    let bbox = window.bbox();
    let global_bbox = Rectangle::new(
        Point::new(
            loc.x + bbox.loc.x - WINDOW_BORDER_PX,
            loc.y + bbox.loc.y - WINDOW_BORDER_PX,
        ),
        Size::new(
            bbox.size.w + 2 * WINDOW_BORDER_PX,
            bbox.size.h + 2 * WINDOW_BORDER_PX,
        ),
    );
    rect_intersects_output(global_bbox, output_bounds)
}

/// Emits 4 outer `1px #1E1E2E` border strips around a snapped or floating window so window
/// content is never occluded and adjacent split panes share the `1px` `SPLIT_GAP_PX` boundary.
fn push_window_border_elements(
    ids: [Id; 4],
    loc: Point<i32, Logical>,
    size: Size<i32, Logical>,
    scale: Scale<f64>,
    elements: &mut Vec<GwmRenderElement>,
) {
    if size.w <= 0 || size.h <= 0 {
        return;
    }

    let b = WINDOW_BORDER_PX;
    let strips = [
        // Top
        Rectangle::<i32, Logical>::new((loc.x - b, loc.y - b).into(), (size.w + 2 * b, b).into()),
        // Bottom
        Rectangle::<i32, Logical>::new(
            (loc.x - b, loc.y + size.h).into(),
            (size.w + 2 * b, b).into(),
        ),
        // Left
        Rectangle::<i32, Logical>::new((loc.x - b, loc.y).into(), (b, size.h).into()),
        // Right
        Rectangle::<i32, Logical>::new((loc.x + size.w, loc.y).into(), (b, size.h).into()),
    ];

    for (id, rect) in ids.into_iter().zip(strips) {
        elements.push(GwmRenderElement::Solid(SolidColorRenderElement::new(
            id,
            rect.to_physical_precise_round(scale),
            CommitCounter::default(),
            BORDER_COLOR,
            Kind::Unspecified,
        )));
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::float_cmp))]
mod tests {
    use gwm_core::{SnapPreset, WindowRecord};

    use super::*;

    #[test]
    fn per_output_coordinate_offset_translates_primary_and_secondary() {
        let topology = Topology::hardware_default();
        let (_, primary) = topology.output_by_role(MonitorRole::Primary).unwrap();
        let (_, secondary) = topology.output_by_role(MonitorRole::Secondary).unwrap();

        let p_bounds = primary.spec.logical_bounds;
        let s_bounds = secondary.spec.logical_bounds;
        let p_origin = Point::new(p_bounds.x, p_bounds.y);
        let s_origin = Point::new(s_bounds.x, s_bounds.y);

        // Origin of secondary output maps to (0, 0) in secondary output-local coordinates.
        assert_eq!(
            global_to_output_local(Point::new(s_bounds.x, s_bounds.y), s_origin),
            Point::new(0, 0)
        );
        // A point 120px inside secondary maps to (120, 40).
        assert_eq!(
            global_to_output_local(Point::new(s_bounds.x + 120, s_bounds.y + 40), s_origin),
            Point::new(120, 40)
        );
        // Primary center stays unchanged relative to primary origin.
        let p_center = p_bounds.center();
        assert_eq!(
            global_point_f64_to_output_local(p_center, p_origin),
            Point::new(
                p_center.x - f64::from(p_bounds.x),
                p_center.y - f64::from(p_bounds.y)
            )
        );
        // Floating-point cursor on secondary translates cleanly to output-local coordinates.
        let s_point =
            LogicalPoint::new(f64::from(s_bounds.x) + 12.5, f64::from(s_bounds.y) + 34.25);
        assert_eq!(
            global_point_f64_to_output_local(s_point, s_origin),
            Point::new(12.5, 34.25)
        );
    }

    #[test]
    fn rect_and_pointer_output_intersection_handles_seam_and_disjoint_outputs() {
        let topology = Topology::hardware_default();
        let (_, primary) = topology.output_by_role(MonitorRole::Primary).unwrap();
        let (_, secondary) = topology.output_by_role(MonitorRole::Secondary).unwrap();
        let p_bounds = primary.spec.logical_bounds;
        let s_bounds = secondary.spec.logical_bounds;

        // Window wholly inside secondary does not intersect primary.
        let secondary_win =
            Rectangle::new((s_bounds.x + 50, s_bounds.y + 50).into(), (400, 300).into());
        assert!(!rect_intersects_output(secondary_win, p_bounds));
        assert!(rect_intersects_output(secondary_win, s_bounds));

        // Window straddling the shared vertical seam intersects both outputs.
        let seam_win = Rectangle::new(
            (p_bounds.right() - 100, p_bounds.y + 100).into(),
            (200, 200).into(),
        );
        assert!(rect_intersects_output(seam_win, p_bounds));
        assert!(rect_intersects_output(seam_win, s_bounds));

        // Pointer near the seam is visible on both outputs within CURSOR_SEAM_MARGIN_PX;
        // pointer far inside primary is excluded from secondary.
        let near_seam =
            LogicalPoint::new(f64::from(p_bounds.right() - 4), f64::from(s_bounds.y + 100));
        assert!(pointer_near_output(
            near_seam,
            p_bounds,
            CURSOR_SEAM_MARGIN_PX
        ));
        assert!(pointer_near_output(
            near_seam,
            s_bounds,
            CURSOR_SEAM_MARGIN_PX
        ));

        let far_primary =
            LogicalPoint::new(f64::from(p_bounds.x + 100), f64::from(p_bounds.y + 100));
        assert!(pointer_near_output(
            far_primary,
            p_bounds,
            CURSOR_SEAM_MARGIN_PX
        ));
        assert!(!pointer_near_output(
            far_primary,
            s_bounds,
            CURSOR_SEAM_MARGIN_PX
        ));
    }

    #[test]
    fn solo_maximized_and_fullscreen_on_primary_omit_border_while_floating_and_snapped_draw_it() {
        let topology = Topology::hardware_default();
        let (primary_id, primary_rec) = topology.output_by_role(MonitorRole::Primary).unwrap();
        let (secondary_id, secondary_rec) =
            topology.output_by_role(MonitorRole::Secondary).unwrap();

        let p_rect = primary_rec.usable_bounds;
        let s_rect = secondary_rec.usable_bounds;

        // 1. Solo maximized window on DP-1 -> NO border.
        let mut windows = WindowArena::new();
        let solo_max = windows.insert(WindowRecord {
            app_id: Some(String::from("code")),
            title: None,
            output: primary_id,
            mode: WindowMode::Maximized,
            floating_rect: p_rect,
            is_dialog: false,
        });
        assert!(is_solo_maximized_or_fullscreen_on_primary(
            &topology, &windows, solo_max
        ));
        assert!(!should_draw_border(&topology, &windows, solo_max));

        // 2. Solo fullscreen window on DP-1 -> NO border.
        windows.get_mut(solo_max).unwrap().mode = WindowMode::Fullscreen { vrr_eligible: true };
        assert!(is_solo_maximized_or_fullscreen_on_primary(
            &topology, &windows, solo_max
        ));
        assert!(!should_draw_border(&topology, &windows, solo_max));

        // 3. Snapped split window on DP-1 -> draws 1px border.
        windows.get_mut(solo_max).unwrap().mode = WindowMode::Snapped(SnapPreset::HalfLeft);
        assert!(!is_solo_maximized_or_fullscreen_on_primary(
            &topology, &windows, solo_max
        ));
        assert!(should_draw_border(&topology, &windows, solo_max));

        // 4. Floating window on DP-1 -> draws 1px border.
        windows.get_mut(solo_max).unwrap().mode =
            WindowMode::Floating(LogicalRect::new(p_rect.x + 40, p_rect.y + 40, 600, 400));
        assert!(should_draw_border(&topology, &windows, solo_max));

        // 5. Secondary monitor: floating/snapped draw border; maximized omits border.
        let sec_win = windows.insert(WindowRecord {
            app_id: Some(String::from("discord")),
            title: None,
            output: secondary_id,
            mode: WindowMode::Snapped(SnapPreset::HalfRight),
            floating_rect: s_rect,
            is_dialog: false,
        });
        assert!(should_draw_border(&topology, &windows, sec_win));
        windows.get_mut(sec_win).unwrap().mode = WindowMode::Maximized;
        assert!(!is_solo_maximized_or_fullscreen_on_primary(
            &topology, &windows, sec_win
        ));
        assert!(!should_draw_border(&topology, &windows, sec_win));
    }

    #[test]
    fn background_colors_match_oled_and_ips_roles() {
        assert_eq!(
            background_color_for_role(MonitorRole::Primary),
            OLED_PRIMARY_BG
        );
        assert_eq!(
            background_color_for_role(MonitorRole::Secondary),
            IPS_SECONDARY_BG
        );
    }
}
