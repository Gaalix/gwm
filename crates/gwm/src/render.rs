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

use std::time::{Duration, Instant};

use gwm_core::{
    LogicalPoint, LogicalRect, MonitorRole, OutputId, SsdLayout, Topology, WindowArena, WindowId,
    WindowMode,
};
use slotmap::SecondaryMap;
use smithay::backend::renderer::Color32F;
use smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement;
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::element::{AsRenderElements, Id, Kind};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::gles::element::PixelShaderElement;
use smithay::backend::renderer::utils::{CommitCounter, RendererSurfaceStateUserData};
use smithay::desktop::utils::{send_frames_surface_tree, with_surfaces_surface_tree};
use smithay::desktop::{PopupManager, WindowSurface, layer_map_for_output};
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Physical, Point, Rectangle, Scale, Size};
use smithay::wayland::compositor::{
    SurfaceAttributes, SurfaceData, TraversalAction, with_surface_tree_downward,
};
use smithay::wayland::shell::wlr_layer::Layer;
use tracing::warn;

use crate::decorations::{DecorationRenderCache, RoundedSurfaceElement};
use crate::protocols::color_management;
use crate::shaders::{
    ColorTransformSurfaceElement, OutputShaderPass, OutputShaderPipeline, PostProcessElement,
    resolve_output_shader_pass, resolve_surface_color_transform,
};
use crate::state::CompositorState;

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
    RoundedSurface = RoundedSurfaceElement,
    ColorTransform = ColorTransformSurfaceElement,
    Cursor = MemoryRenderBufferRenderElement<GlesRenderer>,
    RoundedBorder = PixelShaderElement,
    PostProcess = PostProcessElement,
    Solid = SolidColorRenderElement,
}

/// Stable element [`Id`], decoration, and per-output shader cache persisted across frames so
/// `OutputDamageTracker` never incurs spurious full-frame damage from regenerated IDs.
pub(crate) struct RenderCache {
    primary_bg: Id,
    secondary_bg: Id,
    seam_divider: Id,
    /// Stable `[top, bottom, left, right]` fallback border IDs per mapped window.
    window_borders: SecondaryMap<WindowId, [Id; 4]>,
    /// Cached Obsidian SSD titlebar buffers and lazily compiled rounded-corner GLES shaders.
    decorations: DecorationRenderCache,
    /// Compiled per-output GLES post-process shaders (`DP-1` OLED + `HDMI-A-1` CAS) and cached FBOs.
    pub(crate) shaders: OutputShaderPipeline,
}

impl Default for RenderCache {
    fn default() -> Self {
        Self::new()
    }
}

impl RenderCache {
    /// Creates a fresh render ID, decoration, and shader cache.
    pub(crate) fn new() -> Self {
        Self {
            primary_bg: Id::new(),
            secondary_bg: Id::new(),
            seam_divider: Id::new(),
            window_borders: SecondaryMap::new(),
            decorations: DecorationRenderCache::new(),
            shaders: OutputShaderPipeline::new(),
        }
    }

    /// Eagerly compiles all per-output GLES post-process shaders once at renderer startup.
    pub(crate) fn precompile_shaders(&mut self, renderer: &mut GlesRenderer) {
        self.shaders.precompile(renderer);
    }

    /// Prunes border IDs, cached decoration buffers, and stale offscreen shader targets.
    pub(crate) fn prune(&mut self, state: &CompositorState) {
        self.window_borders
            .retain(|window_id, _| state.desktop.windows.contains_key(window_id));
        self.decorations
            .prune(|window_id| state.desktop.windows.contains_key(window_id));
        self.shaders
            .prune(|output_id| state.core.topology.get(output_id).is_some());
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

/// Resolves which [`OutputShaderPass`] applies to `output_id` at `now`.
#[must_use]
pub(crate) fn output_shader_pass(
    state: &CompositorState,
    output_id: OutputId,
    now: Instant,
    direct_scanout_bypass: bool,
) -> OutputShaderPass {
    if state.output_is_hdr10_active(output_id) {
        return OutputShaderPass::None;
    }
    let Some(role) = state
        .core
        .topology
        .get(output_id)
        .map(|record| record.spec.role)
    else {
        return OutputShaderPass::None;
    };
    let shaders = state.shader_state();
    let dim_multiplier = state.oled_dim_multiplier(now);
    resolve_output_shader_pass(role, shaders, dim_multiplier, direct_scanout_bypass)
}

/// Returns `true` when `pointer` belongs strictly to `output_id` in `topology`.
///
/// Because `DP-1` (`2560x1440`) and `HDMI-A-1` (`1920x1080` at `y = 180`) use proportional seam
/// warping (`Topology::map_cursor_move`), the cursor must render ONLY on its single owning output
/// so an un-warped ghost cursor never bleeds onto the adjacent monitor before crossing the seam.
#[must_use]
pub(crate) fn cursor_belongs_to_output(
    topology: &Topology,
    pointer: LogicalPoint,
    output_id: OutputId,
) -> bool {
    topology
        .output_at(pointer)
        .is_some_and(|(id, _)| id == output_id)
}

/// Appends cursor render elements for `output_id` in output-local physical coordinates when
/// `state.pointer_location` belongs strictly to `output_id`.
///
/// Keeping cursor elements separate from the offscreen post-process FBO allows `DrmCompositor`
/// to scan out the cursor on the dedicated hardware cursor plane even while `srgb_clamp` or
/// `ips_sharpen` is active on desktop.
pub(crate) fn push_output_cursor_elements(
    renderer: &mut GlesRenderer,
    state: &mut CompositorState,
    output_id: OutputId,
    scale: Scale<f64>,
    elements: &mut Vec<GwmRenderElement>,
) {
    let Some(output_bounds) = state
        .core
        .topology
        .get(output_id)
        .map(|record| record.spec.logical_bounds)
    else {
        return;
    };
    if !cursor_belongs_to_output(&state.core.topology, state.pointer_location, output_id) {
        return;
    }
    let output_origin = Point::<i32, Logical>::new(output_bounds.x, output_bounds.y);
    let elapsed_ms = clock_elapsed_ms(state);
    let pointer_local = global_point_f64_to_output_local(state.pointer_location, output_origin);
    state
        .cursor
        .push_render_elements(renderer, pointer_local, scale, elapsed_ms, elements);
}

/// Builds layers 2–5 (`Overlay`, `Top`, windows + popups + SSD + borders, `Bottom`, `Background`)
/// for a single physical output (`output_id`) in output-local space WITHOUT the cursor element.
///
/// Consumed by the offscreen post-process shader pipeline so cursor motion never invalidates the
/// cached offscreen FBO and the cursor stays eligible for hardware cursor-plane scanout on top.
pub(crate) fn build_raw_output_scene_elements(
    renderer: &mut GlesRenderer,
    state: &mut CompositorState,
    cache: &mut RenderCache,
    output_id: OutputId,
    scale: Scale<f64>,
    elements: &mut Vec<GwmRenderElement>,
) {
    elements.clear();
    push_raw_output_scene_elements(renderer, state, cache, output_id, scale, elements);
}

fn push_raw_output_scene_elements(
    renderer: &mut GlesRenderer,
    state: &CompositorState,
    cache: &mut RenderCache,
    output_id: OutputId,
    scale: Scale<f64>,
    elements: &mut Vec<GwmRenderElement>,
) {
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
    let color_ctx = OutputColorRenderCtx {
        output_is_hdr10: state.output_is_hdr10_active(output_id),
        sdr_white_nits: state.config.hdr.clamped_sdr_white_nits(),
    };

    // 2. `Layer::Overlay` (+ popups) on this output (layer geometry is already output-local).
    push_single_output_layer_elements(
        renderer,
        cache,
        &output,
        Point::new(0, 0),
        scale,
        Layer::Overlay,
        color_ctx,
        elements,
    );

    // 3. `Layer::Top` (+ popups) on this output.
    push_single_output_layer_elements(
        renderer,
        cache,
        &output,
        Point::new(0, 0),
        scale,
        Layer::Top,
        color_ctx,
        elements,
    );

    // 4. Mapped windows (+ popups + SSD titlebars + rounded borders) intersecting/owned by output.
    push_window_elements(
        renderer,
        state,
        cache,
        Some((output_id, output_bounds)),
        output_origin,
        scale,
        color_ctx,
        elements,
    );

    // 5. `Layer::Bottom` & `Layer::Background` on this output.
    push_single_output_layer_elements(
        renderer,
        cache,
        &output,
        Point::new(0, 0),
        scale,
        Layer::Bottom,
        color_ctx,
        elements,
    );
    push_single_output_layer_elements(
        renderer,
        cache,
        &output,
        Point::new(0, 0),
        scale,
        Layer::Background,
        color_ctx,
        elements,
    );
}

/// Builds the raw 6-layer render-element list for a single physical output (`output_id`),
/// translating all global logical coordinates into output-local space (`-output_origin`) without
/// running any offscreen post-process pass.
///
/// Clears and reuses `elements` to avoid top-level per-frame heap allocations on the
/// 240 Hz hot path.
pub(crate) fn build_raw_output_elements(
    renderer: &mut GlesRenderer,
    state: &mut CompositorState,
    cache: &mut RenderCache,
    output_id: OutputId,
    scale: Scale<f64>,
    elements: &mut Vec<GwmRenderElement>,
) {
    elements.clear();

    // 1. Cursor (strictly on its owning output — never bleed an un-warped cursor across the seam).
    push_output_cursor_elements(renderer, state, output_id, scale, elements);
    // 2–5. Layers + windows + SSD + borders.
    push_raw_output_scene_elements(renderer, state, cache, output_id, scale, elements);
}

/// Builds the render-element list for `output_id`, applying any active per-output GLES
/// post-process shader (`DP-1` OLED sRGB/idle-dim or `HDMI-A-1` CAS sharpening) while keeping
/// the cursor element on top of the post-processed quad so screenshots never perturb the cached
/// offscreen shader FBO when `overlay_cursor` toggles.
///
/// Consumed directly by `protocols/screencopy.rs` so screenshots reflect active output shaders.
pub(crate) fn build_output_elements(
    renderer: &mut GlesRenderer,
    state: &mut CompositorState,
    cache: &mut RenderCache,
    output_id: OutputId,
    scale: Scale<f64>,
    elements: &mut Vec<GwmRenderElement>,
) {
    let pass = output_shader_pass(state, output_id, Instant::now(), false);
    if matches!(pass, OutputShaderPass::None) {
        cache.shaders.invalidate_output(output_id);
        build_raw_output_elements(renderer, state, cache, output_id, scale, elements);
        return;
    }

    build_raw_output_scene_elements(renderer, state, cache, output_id, scale, elements);

    let Some((bounds, role)) = state
        .core
        .topology
        .get(output_id)
        .map(|record| (record.spec.logical_bounds, record.spec.role))
    else {
        return;
    };
    let dest_local = Rectangle::<i32, Logical>::new((0, 0).into(), (bounds.w, bounds.h).into());
    let clear_color = Color32F::from(background_color_for_role(role));
    if let Some(post_elem) = cache.shaders.render_output_pass(
        renderer,
        output_id,
        dest_local,
        scale,
        clear_color,
        elements,
        pass,
    ) {
        elements.clear();
        push_output_cursor_elements(renderer, state, output_id, scale, elements);
        elements.push(GwmRenderElement::PostProcess(post_elem));
    } else {
        build_raw_output_elements(renderer, state, cache, output_id, scale, elements);
    }
}

/// Pre-renders any active per-output GLES post-process shaders for the nested `winit` combined
/// canvas into `out_post_elements` (must be called OUTSIDE `backend.bind()` so offscreen FBO
/// binding never clobbers the host `EGLSurface` buffer age).
pub(crate) fn prepare_combined_canvas_shader_elements(
    renderer: &mut GlesRenderer,
    state: &mut CompositorState,
    cache: &mut RenderCache,
    scale: Scale<f64>,
    scratch_elements: &mut Vec<GwmRenderElement>,
    out_post_elements: &mut Vec<GwmRenderElement>,
) {
    out_post_elements.clear();
    let now = Instant::now();
    let outputs: Vec<(OutputId, LogicalRect, MonitorRole)> = state
        .core
        .topology
        .iter()
        .map(|(id, record)| (id, record.spec.logical_bounds, record.spec.role))
        .collect();

    for (output_id, bounds, role) in outputs {
        let pass = output_shader_pass(state, output_id, now, false);
        if matches!(pass, OutputShaderPass::None) {
            cache.shaders.invalidate_output(output_id);
            continue;
        }
        build_raw_output_elements(renderer, state, cache, output_id, scale, scratch_elements);
        let dest_canvas = Rectangle::<i32, Logical>::new(
            (bounds.x, bounds.y).into(),
            (bounds.w, bounds.h).into(),
        );
        let clear_color = Color32F::from(background_color_for_role(role));
        if let Some(post_elem) = cache.shaders.render_output_pass(
            renderer,
            output_id,
            dest_canvas,
            scale,
            clear_color,
            scratch_elements,
            pass,
        ) {
            out_post_elements.push(GwmRenderElement::PostProcess(post_elem));
        }
    }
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

    let color_ctx = OutputColorRenderCtx {
        output_is_hdr10: false,
        sdr_white_nits: state.config.hdr.clamped_sdr_white_nits(),
    };

    // 2. `Layer::Overlay` (+ popups) across all outputs.
    push_all_outputs_layer_elements(
        renderer,
        state,
        cache,
        scale,
        Layer::Overlay,
        color_ctx,
        elements,
    );

    // 3. `Layer::Top` (+ popups) across all outputs.
    push_all_outputs_layer_elements(
        renderer,
        state,
        cache,
        scale,
        Layer::Top,
        color_ctx,
        elements,
    );

    // 4. Mapped windows (+ popups + 1px #1E1E2E borders) in global canvas space.
    push_window_elements(
        renderer,
        state,
        cache,
        None,
        Point::new(0, 0),
        scale,
        color_ctx,
        elements,
    );

    // 5. `Layer::Bottom` & `Layer::Background` across all outputs.
    push_all_outputs_layer_elements(
        renderer,
        state,
        cache,
        scale,
        Layer::Bottom,
        color_ctx,
        elements,
    );
    push_all_outputs_layer_elements(
        renderer,
        state,
        cache,
        scale,
        Layer::Background,
        color_ctx,
        elements,
    );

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
        if CompositorState::window_id_of(window)
            .is_some_and(|window_id| state.is_window_minimized(window_id))
        {
            continue;
        }
        let on_output = window_visible_on_output(state, window, output_id, output_bounds);
        if on_output {
            window.send_frame(output, time, throttle, |_, _| Some(output.clone()));
        }
    }

    let layer_map = layer_map_for_output(output);
    for layer in layer_map.layers() {
        layer.send_frame(output, time, throttle, |_, _| Some(output.clone()));
    }

    if let Some(cursor_surface) = state.cursor.active_surface()
        && cursor_belongs_to_output(&state.core.topology, state.pointer_location, output_id)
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
        if CompositorState::window_id_of(window)
            .is_some_and(|window_id| state.is_window_minimized(window_id))
        {
            continue;
        }
        if window_visible_on_output(state, window, output_id, output_bounds) {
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
        && cursor_belongs_to_output(&state.core.topology, state.pointer_location, output_id)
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

/// Target output color-space context threaded into per-surface render-element emission.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct OutputColorRenderCtx {
    output_is_hdr10: bool,
    sdr_white_nits: u16,
}

/// Emits every mapped `WlSurface` (and child `wl_subsurface`) in `root`'s tree in front-to-back
/// order, applying per-surface GLES color conversion whenever a surface's committed
/// `wp_color_management_v1` description differs from `color_ctx.output_is_hdr10` (with zero
/// wrapping on normal SDR surfaces on SDR desktop or native `BT.2020 ST2084 PQ` on HDR10).
#[allow(clippy::too_many_arguments)]
fn push_surface_tree_with_color(
    renderer: &mut GlesRenderer,
    cache: &mut RenderCache,
    root: &WlSurface,
    location: Point<i32, Physical>,
    scale: Scale<f64>,
    color_ctx: OutputColorRenderCtx,
    rounded_clip: Option<(Rectangle<i32, Physical>, f32, f32)>,
    elements: &mut Vec<GwmRenderElement>,
) {
    let origin = location.to_f64();
    let mut raw_pairs: Vec<(
        WaylandSurfaceRenderElement<GlesRenderer>,
        Option<gwm_core::SurfaceImageDescription>,
    )> = Vec::new();

    with_surface_tree_downward(
        root,
        origin,
        |_, states, loc| {
            let mut next_loc = *loc;
            let Some(data) = states.data_map.get::<RendererSurfaceStateUserData>() else {
                return TraversalAction::SkipChildren;
            };
            let Ok(guard) = data.lock() else {
                return TraversalAction::SkipChildren;
            };
            if let Some(view) = guard.view() {
                next_loc += view.offset.to_f64().to_physical(scale);
                TraversalAction::DoChildren(next_loc)
            } else {
                TraversalAction::SkipChildren
            }
        },
        |surface, states, loc| {
            let mut draw_loc = *loc;
            let Some(data) = states.data_map.get::<RendererSurfaceStateUserData>() else {
                return;
            };
            let has_view = data.lock().is_ok_and(|guard| {
                if let Some(view) = guard.view() {
                    draw_loc += view.offset.to_f64().to_physical(scale);
                    true
                } else {
                    false
                }
            });
            if !has_view {
                return;
            }
            match WaylandSurfaceRenderElement::from_surface(
                renderer,
                surface,
                states,
                draw_loc,
                1.0,
                Kind::Unspecified,
            ) {
                Ok(Some(elem)) => {
                    let desc = color_management::surface_image_description_from_states(states);
                    raw_pairs.push((elem, desc));
                }
                Ok(None) => {}
                Err(err) => {
                    warn!(?err, "failed to import surface render element");
                }
            }
        },
        |_, _, _| true,
    );

    for (elem, desc) in raw_pairs {
        push_single_surface_with_color(
            renderer,
            cache,
            elem,
            desc,
            color_ctx,
            rounded_clip,
            elements,
        );
    }
}

fn push_single_surface_with_color(
    renderer: &mut GlesRenderer,
    cache: &mut RenderCache,
    elem: WaylandSurfaceRenderElement<GlesRenderer>,
    desc: Option<gwm_core::SurfaceImageDescription>,
    color_ctx: OutputColorRenderCtx,
    rounded_clip: Option<(Rectangle<i32, Physical>, f32, f32)>,
    elements: &mut Vec<GwmRenderElement>,
) {
    if let Some(spec) =
        resolve_surface_color_transform(desc, color_ctx.output_is_hdr10, color_ctx.sdr_white_nits)
        && let Some(program) = cache.shaders.color_transform_program(renderer)
    {
        elements.push(GwmRenderElement::ColorTransform(
            ColorTransformSurfaceElement::new(elem, program, spec, rounded_clip),
        ));
        return;
    }

    if let Some((clip_phys, top_radius, bottom_radius)) = rounded_clip
        && (top_radius > 0.0 || bottom_radius > 0.0)
        && let Some(program) = cache.decorations.rounded_clip_program(renderer)
    {
        elements.push(GwmRenderElement::RoundedSurface(
            RoundedSurfaceElement::new(elem, program, clip_phys, top_radius, bottom_radius),
        ));
        return;
    }

    elements.push(GwmRenderElement::Surface(elem));
}

#[allow(clippy::too_many_arguments)]
fn push_all_outputs_layer_elements(
    renderer: &mut GlesRenderer,
    state: &CompositorState,
    cache: &mut RenderCache,
    scale: Scale<f64>,
    layer_kind: Layer,
    color_ctx: OutputColorRenderCtx,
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
        push_single_output_layer_elements(
            renderer, cache, output, origin, scale, layer_kind, color_ctx, elements,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn push_single_output_layer_elements(
    renderer: &mut GlesRenderer,
    cache: &mut RenderCache,
    output: &Output,
    offset: Point<i32, Logical>,
    scale: Scale<f64>,
    layer_kind: Layer,
    color_ctx: OutputColorRenderCtx,
    elements: &mut Vec<GwmRenderElement>,
) {
    let map = layer_map_for_output(output);
    // Pass 1: emit all `xdg_popup` trees belonging to layers on this plane first (frontmost)
    // so popups parented to an earlier layer (e.g. `gwm-bar`) always render above sibling
    // surfaces mapped later on the same plane (e.g. `gwm-dismiss-scrim`).
    for layer_surface in map.layers_on(layer_kind).rev() {
        let Some(geo) = map.layer_geometry(layer_surface) else {
            continue;
        };
        let layer_loc = (offset + geo.loc).to_physical_precise_round(scale);
        for (popup, popup_offset) in PopupManager::popups_for_surface(layer_surface.wl_surface()) {
            let popup_rel = (popup_offset - popup.geometry().loc).to_physical_precise_round(scale);
            push_surface_tree_with_color(
                renderer,
                cache,
                popup.wl_surface(),
                layer_loc + popup_rel,
                scale,
                color_ctx,
                None,
                elements,
            );
        }
    }
    // Pass 2: emit the layer surfaces themselves behind all popups on this plane.
    for layer_surface in map.layers_on(layer_kind).rev() {
        let Some(geo) = map.layer_geometry(layer_surface) else {
            continue;
        };
        let render_loc = (offset + geo.loc).to_physical_precise_round(scale);
        push_surface_tree_with_color(
            renderer,
            cache,
            layer_surface.wl_surface(),
            render_loc,
            scale,
            color_ctx,
            None,
            elements,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn push_window_elements(
    renderer: &mut GlesRenderer,
    state: &CompositorState,
    cache: &mut RenderCache,
    output_filter: Option<(OutputId, LogicalRect)>,
    output_origin: Point<i32, Logical>,
    scale: Scale<f64>,
    color_ctx: OutputColorRenderCtx,
    elements: &mut Vec<GwmRenderElement>,
) {
    // `space.elements()` is bottom-to-top, so `.rev()` yields front-to-back order.
    for window in state.desktop.space.elements().rev() {
        let Some(loc) = state.desktop.space.element_location(window) else {
            continue;
        };

        let Some(window_id) = CompositorState::window_id_of(window) else {
            // Unmanaged X11 override-redirect popup/tooltip: render directly without clipping.
            if let Some((_, output_bounds)) = output_filter
                && !window_bbox_intersects_output(state, window, output_bounds)
            {
                continue;
            }
            let local_loc = global_to_output_local(loc, output_origin);
            let win_geo = window.geometry();
            let render_loc = (local_loc - win_geo.loc).to_physical_precise_round(scale);
            let raw_elems: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
                window.render_elements(renderer, render_loc, scale, 1.0);
            for elem in raw_elems {
                push_single_surface_with_color(
                    renderer, cache, elem, None, color_ctx, None, elements,
                );
            }
            continue;
        };

        let Some(info) = state.window_decoration_info(window_id) else {
            continue;
        };
        if info.minimized {
            continue;
        }

        if let Some((output_id, output_bounds)) = output_filter
            && !managed_window_visible_on_output(
                state,
                window,
                window_id,
                info.outer_rect,
                output_id,
                output_bounds,
            )
        {
            continue;
        }

        let layout = SsdLayout::compute(info.outer_rect, info.has_ssd, info.mode);
        let local_loc = global_to_output_local(loc, output_origin);
        let win_geo = window.geometry();
        let render_loc = (local_loc - win_geo.loc).to_physical_precise_round(scale);
        let outer_local = Rectangle::new(
            global_to_output_local(
                Point::new(layout.outer_rect.x, layout.outer_rect.y),
                output_origin,
            ),
            Size::new(layout.outer_rect.w, layout.outer_rect.h),
        );

        // 1. Window popups (strictly frontmost and UNCLIPPED so menus/tooltips extend freely).
        push_window_popup_elements(
            renderer, cache, window, render_loc, scale, color_ctx, elements,
        );

        // 2. Perimeter-only anti-aliased `1px` rounded hairline border on floating/snapped windows
        //    (zero overdraw across the window interior).
        if state.should_draw_window_border(window_id) {
            push_managed_window_border(
                renderer,
                cache,
                BorderDrawSpec {
                    window_id,
                    outer_local,
                    corner_radius: layout.corner_radius,
                    focused: info.is_focused,
                },
                scale,
                elements,
            );
        }

        // 3. Cached Obsidian SSD titlebar (when `has_ssd && mode != Fullscreen`).
        if let Some(tb_rect) = layout.titlebar_rect {
            let tb_local = global_to_output_local(Point::new(tb_rect.x, tb_rect.y), output_origin);
            if let Some(tb_elem) = cache.decorations.titlebar_element(
                renderer,
                window_id,
                tb_local,
                tb_rect.w,
                info.title,
                info.is_focused,
                matches!(info.mode, WindowMode::Maximized),
                layout.corner_radius,
                info.hovered_button,
                scale,
            ) {
                elements.push(GwmRenderElement::Cursor(tb_elem));
            }
        }

        // 4. Window surface tree (clipped to smooth rounded corners when `corner_radius > 0`
        //    and color-transformed per surface/subsurface for HDR10 or windowed HDR->SDR).
        push_window_surface_elements(
            renderer,
            cache,
            window,
            render_loc,
            output_origin,
            layout,
            scale,
            color_ctx,
            elements,
        );
    }
}

#[derive(Copy, Clone)]
struct BorderDrawSpec {
    window_id: WindowId,
    outer_local: Rectangle<i32, Logical>,
    corner_radius: i32,
    focused: bool,
}

fn push_managed_window_border(
    renderer: &mut GlesRenderer,
    cache: &mut RenderCache,
    spec: BorderDrawSpec,
    scale: Scale<f64>,
    elements: &mut Vec<GwmRenderElement>,
) {
    if let Some(pieces) = cache.decorations.rounded_border_pieces(
        renderer,
        spec.window_id,
        spec.outer_local,
        spec.corner_radius,
        spec.focused,
        scale,
    ) {
        elements.push(GwmRenderElement::RoundedBorder(pieces.top_cap));
        if let Some(bottom_cap) = pieces.bottom_cap {
            elements.push(GwmRenderElement::RoundedBorder(bottom_cap));
        }
        for side in pieces.sides.into_iter().flatten() {
            elements.push(GwmRenderElement::Solid(side));
        }
    } else {
        push_window_border_elements(
            cache.border_ids_for(spec.window_id),
            spec.outer_local.loc,
            spec.outer_local.size,
            scale,
            elements,
        );
    }
}

/// Emits unclipped `xdg_popup` render elements belonging to a Wayland `window`.
fn push_window_popup_elements(
    renderer: &mut GlesRenderer,
    cache: &mut RenderCache,
    window: &smithay::desktop::Window,
    render_loc: Point<i32, Physical>,
    scale: Scale<f64>,
    color_ctx: OutputColorRenderCtx,
    elements: &mut Vec<GwmRenderElement>,
) {
    let WindowSurface::Wayland(toplevel) = window.underlying_surface() else {
        return;
    };
    let root = toplevel.wl_surface();
    let geo_loc = window.geometry().loc;
    for (popup, popup_offset) in PopupManager::popups_for_surface(root) {
        let offset =
            (geo_loc + popup_offset - popup.geometry().loc).to_physical_precise_round(scale);
        push_surface_tree_with_color(
            renderer,
            cache,
            popup.wl_surface(),
            render_loc + offset,
            scale,
            color_ctx,
            None,
            elements,
        );
    }
}

/// Emits a managed window's surface tree, wrapping each surface element in
/// [`ColorTransformSurfaceElement`] when HDR/SDR color conversion is needed and/or
/// [`RoundedSurfaceElement`] whenever `layout.corner_radius > 0`.
#[allow(clippy::too_many_arguments, clippy::cast_possible_truncation)]
fn push_window_surface_elements(
    renderer: &mut GlesRenderer,
    cache: &mut RenderCache,
    window: &smithay::desktop::Window,
    render_loc: Point<i32, Physical>,
    output_origin: Point<i32, Logical>,
    layout: SsdLayout,
    scale: Scale<f64>,
    color_ctx: OutputColorRenderCtx,
    elements: &mut Vec<GwmRenderElement>,
) {
    let rounded_clip = if layout.corner_radius > 0 {
        let content_local = Rectangle::new(
            global_to_output_local(
                Point::new(layout.content_rect.x, layout.content_rect.y),
                output_origin,
            ),
            Size::new(layout.content_rect.w, layout.content_rect.h),
        );
        let clip_phys = content_local.to_physical_precise_round(scale);
        let radius_phys = (f64::from(layout.corner_radius) * scale.x) as f32;
        let top_radius = if layout.titlebar_rect.is_some() {
            0.0
        } else {
            radius_phys
        };
        Some((clip_phys, top_radius, radius_phys))
    } else {
        None
    };

    match window.underlying_surface() {
        WindowSurface::Wayland(toplevel) => {
            push_surface_tree_with_color(
                renderer,
                cache,
                toplevel.wl_surface(),
                render_loc,
                scale,
                color_ctx,
                rounded_clip,
                elements,
            );
        }
        WindowSurface::X11(x11) => {
            let desc = x11
                .wl_surface()
                .and_then(|s| color_management::surface_image_description(&s));
            let raw_elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
                AsRenderElements::render_elements(x11, renderer, render_loc, scale, 1.0);
            for elem in raw_elements {
                push_single_surface_with_color(
                    renderer,
                    cache,
                    elem,
                    desc,
                    color_ctx,
                    rounded_clip,
                    elements,
                );
            }
        }
    }
}

/// Returns `true` when a managed window (`window_id`, owned by `owner_output`) should be
/// rendered (and receive frame callbacks) on `target_output`.
///
/// Non-dragged windows belong strictly to their owning `owner_output` so transient stale
/// buffers during maximize/unmaximize/resize on `DP-1` (e.g. a `2560x1440` buffer whose
/// `Space` origin already moved to floating `x = 1500`) never flash onto `HDMI-A-1`.
/// Only the single window currently undergoing an interactive move grab
/// (`active_drag_window == Some(window_id)`) is allowed to straddle across outputs.
#[must_use]
pub(crate) fn should_render_window_on_output(
    window_id: WindowId,
    owner_output: OutputId,
    active_drag_window: Option<WindowId>,
    target_output: OutputId,
    window_rect_intersects_target: bool,
) -> bool {
    if owner_output == target_output {
        return true;
    }
    active_drag_window == Some(window_id) && window_rect_intersects_target
}

fn managed_window_visible_on_output(
    state: &CompositorState,
    window: &smithay::desktop::Window,
    window_id: WindowId,
    outer_rect: LogicalRect,
    output_id: OutputId,
    output_bounds: LogicalRect,
) -> bool {
    let Some(owner_output) = state
        .core
        .windows
        .get(window_id)
        .map(|record| record.output)
    else {
        return false;
    };
    let active_drag = state.active_drag_window();
    let intersects_target = active_drag == Some(window_id) && {
        let outer_global = Rectangle::new(
            Point::new(
                outer_rect.x - WINDOW_BORDER_PX,
                outer_rect.y - WINDOW_BORDER_PX,
            ),
            Size::new(
                outer_rect.w + 2 * WINDOW_BORDER_PX,
                outer_rect.h + 2 * WINDOW_BORDER_PX,
            ),
        );
        rect_intersects_output(outer_global, output_bounds)
            || window_bbox_intersects_output(state, window, output_bounds)
    };
    should_render_window_on_output(
        window_id,
        owner_output,
        active_drag,
        output_id,
        intersects_target,
    )
}

fn window_visible_on_output(
    state: &CompositorState,
    window: &smithay::desktop::Window,
    output_id: OutputId,
    output_bounds: LogicalRect,
) -> bool {
    if let Some(window_id) = CompositorState::window_id_of(window) {
        let Some(owner_output) = state
            .core
            .windows
            .get(window_id)
            .map(|record| record.output)
        else {
            return false;
        };
        let active_drag = state.active_drag_window();
        let intersects_target = active_drag == Some(window_id)
            && window_bbox_intersects_output(state, window, output_bounds);
        return should_render_window_on_output(
            window_id,
            owner_output,
            active_drag,
            output_id,
            intersects_target,
        );
    }
    window_bbox_intersects_output(state, window, output_bounds)
}

fn window_bbox_intersects_output(
    state: &CompositorState,
    window: &smithay::desktop::Window,
    output_bounds: LogicalRect,
) -> bool {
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
            minimized: false,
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
            minimized: false,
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

    #[test]
    fn cursor_belongs_to_single_owning_output_without_seam_ghosting() {
        let topology = Topology::hardware_default();
        let (primary_id, _) = topology.output_by_role(MonitorRole::Primary).unwrap();
        let (secondary_id, _) = topology.output_by_role(MonitorRole::Secondary).unwrap();

        // 1px left of seam on DP-1 belongs ONLY to DP-1 (never bleeds an un-warped cursor onto HDMI-A-1).
        let dp1_near_seam = LogicalPoint::new(2559.0, 200.0);
        assert!(cursor_belongs_to_output(
            &topology,
            dp1_near_seam,
            primary_id
        ));
        assert!(!cursor_belongs_to_output(
            &topology,
            dp1_near_seam,
            secondary_id
        ));

        // 1px right of seam on HDMI-A-1 belongs ONLY to HDMI-A-1.
        let hdmi_near_seam = LogicalPoint::new(2560.5, 330.0);
        assert!(!cursor_belongs_to_output(
            &topology,
            hdmi_near_seam,
            primary_id
        ));
        assert!(cursor_belongs_to_output(
            &topology,
            hdmi_near_seam,
            secondary_id
        ));
    }

    #[test]
    fn should_render_window_on_output_blocks_overhanging_non_dragged_window_and_allows_active_drag()
    {
        let topology = Topology::hardware_default();
        let (primary_id, primary) = topology.output_by_role(MonitorRole::Primary).unwrap();
        let (secondary_id, secondary) = topology.output_by_role(MonitorRole::Secondary).unwrap();
        let p_bounds = primary.spec.logical_bounds;
        let s_bounds = secondary.spec.logical_bounds;

        let mut windows = WindowArena::new();
        let dp_win = windows.insert(WindowRecord {
            app_id: Some(String::from("com.mitchellh.ghostty")),
            title: None,
            output: primary_id,
            mode: WindowMode::Floating(LogicalRect::new(1500, 300, 1000, 800)),
            floating_rect: LogicalRect::new(1500, 300, 1000, 800),
            is_dialog: false,
            minimized: false,
        });
        let other_win = windows.insert(WindowRecord {
            app_id: Some(String::from("firefox")),
            title: None,
            output: primary_id,
            mode: WindowMode::Floating(LogicalRect::new(100, 100, 800, 600)),
            floating_rect: LogicalRect::new(100, 100, 800, 600),
            is_dialog: false,
            minimized: false,
        });

        // Simulate unmaximizing a 2560x1440 DP-1 window to x = 1500 while its stale committed
        // buffer is still 2560x1440 (`1500..4060`, spilling 1500px right into HDMI-A-1!).
        let stale_overhanging_bbox =
            Rectangle::new(Point::new(1500, 300), Size::new(p_bounds.w, p_bounds.h));
        assert!(rect_intersects_output(stale_overhanging_bbox, s_bounds));

        // 1. Non-dragged DP-1 window MUST render on DP-1 and MUST NEVER render on HDMI-A-1,
        //    even when its stale buffer bbox intersects HDMI-A-1!
        assert!(should_render_window_on_output(
            dp_win, primary_id, None, primary_id, true
        ));
        assert!(!should_render_window_on_output(
            dp_win,
            primary_id,
            None,
            secondary_id,
            rect_intersects_output(stale_overhanging_bbox, s_bounds)
        ));

        // 2. Dragging a *different* window still does not allow `dp_win` onto HDMI-A-1.
        assert!(!should_render_window_on_output(
            dp_win,
            primary_id,
            Some(other_win),
            secondary_id,
            true
        ));

        // 3. Actively dragging `dp_win` across the seam renders on BOTH DP-1 and HDMI-A-1
        //    while straddling, and excludes HDMI-A-1 when not intersecting it.
        assert!(should_render_window_on_output(
            dp_win,
            primary_id,
            Some(dp_win),
            primary_id,
            true
        ));
        assert!(should_render_window_on_output(
            dp_win,
            primary_id,
            Some(dp_win),
            secondary_id,
            true
        ));
        assert!(!should_render_window_on_output(
            dp_win,
            primary_id,
            Some(dp_win),
            secondary_id,
            false
        ));
    }
}
