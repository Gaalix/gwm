//! Nested `winit` backend simulating the dual-monitor `gwm` topology with full
//! layer-shell planes, `xdg_popup` rendering, 1px borders, themed GLES cursor,
//! IPC calloop integration, and clean shutdown memory flushing.

use std::time::{Duration, Instant};

use gwm_core::{LogicalSize, Topology};
use smithay::backend::renderer::Color32F;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::winit::{self, WinitEvent, WinitGraphicsBackend};
use smithay::desktop::layer_map_for_output;
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{EventLoop, Interest, LoopHandle, Mode, PostAction};
use smithay::reexports::wayland_server::Display;
use smithay::reexports::winit::dpi::LogicalSize as WinitLogicalSize;
use smithay::reexports::winit::window::WindowAttributes;
use smithay::utils::{Physical, Scale, Size, Transform};
use smithay::wayland::commit_timing::Timestamp;
use smithay::wayland::socket::ListeningSocketSource;
use tracing::{error, info, warn};

use crate::config::RuntimeOptions;
use crate::error::CompositorError;
use crate::input;
use crate::ipc;
use crate::protocols::{
    frame_pacing, image_copy_capture, layer_shell, pointer_constraints, screencopy, xwayland,
};
use crate::render::{self, DEAD_SPACE_CLEAR, GwmRenderElement, RenderCache};
use crate::state::CompositorState;

/// Fallback throttle for `wl_surface::frame` callbacks on undamaged/empty frames so clients
/// polling frame callbacks without attaching damage cannot spin in a tight redraw loop.
const EMPTY_FRAME_CALLBACK_THROTTLE: Duration = Duration::from_millis(16);

/// Maximum wait before delivering throttled `wl_surface::frame` callbacks from `tick_winit_loop`
/// when the host Wayland compositor withholds `WinitEvent::Redraw` (e.g. occluded host window).
const OCCLUDED_FRAME_CALLBACK_FALLBACK: Duration = Duration::from_millis(32);

/// Calloop loop data pairing the nested winit graphics backend with [`CompositorState`].
struct WinitLoopData {
    state: CompositorState,
    display: Display<CompositorState>,
    backend: WinitGraphicsBackend<GlesRenderer>,
    loop_handle: LoopHandle<'static, Self>,
    damage_tracker: OutputDamageTracker,
    render_cache: RenderCache,
    /// Reusable frame render-element buffer to avoid per-frame top-level Vec reallocations.
    elements_buf: Vec<GwmRenderElement>,
    /// Reusable buffer holding pre-rendered per-output post-process shader quads.
    post_elements_buf: Vec<GwmRenderElement>,
    /// Last applied OLED idle dimming multiplier to trigger redraws while dimming ramps.
    last_oled_dim: f32,
    /// Monotonic timestamp of the last `wl_surface::frame` callback delivery pass.
    last_frame_callback_at: Instant,
    /// Monotonic timestamp of the last `WinitEvent::Redraw` (or occluded screencopy fallback).
    last_redraw_at: Instant,
    /// Tracks whether `backend`'s `EGLSurface` is currently bound as the active draw surface.
    ///
    /// Required on NVIDIA's strict EGL 1.5 implementation where `eglQuerySurface(EGL_BUFFER_AGE_EXT)`
    /// fails with `EGL_BAD_SURFACE` if the surface is not bound as current.
    surface_current: bool,
    last_window_size: Size<i32, Physical>,
    last_render_scale: Scale<f64>,
    /// Monotonic presented frame sequence counter for fallback `wp-presentation` feedback.
    presentation_seq: u64,
}

xwayland::delegate_xwm_backend!(WinitLoopData, state, |data: &mut Self| {
    data.backend.window().request_redraw();
});

/// Computes the uniform physical-per-logical scale shared by both `OutputDamageTracker`
/// rendering and `WinitMouseMovedEvent` coordinate conversion.
///
/// Uses the host `scale_factor` 1:1 when the winit window fits the entire topology canvas,
/// and uniformly fits the canvas inside smaller/constrained host windows so rendered surfaces
/// and host mouse cursor coordinates never diverge.
fn effective_render_scale(
    window_size: Size<i32, Physical>,
    scale_factor: f64,
    canvas_size: LogicalSize,
) -> Scale<f64> {
    let base = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    if window_size.w <= 0 || window_size.h <= 0 || canvas_size.w <= 0 || canvas_size.h <= 0 {
        return Scale::from(base);
    }
    let fit_x = f64::from(window_size.w) / f64::from(canvas_size.w);
    let fit_y = f64::from(window_size.h) / f64::from(canvas_size.h);
    Scale::from(base.min(fit_x).min(fit_y))
}

/// Runs the nested `winit` compositor until exit.
pub(crate) fn run(options: &RuntimeOptions) -> Result<(), CompositorError> {
    let topology = Topology::nested_dev();
    let total_size = topology.total_bounding_size();

    let window_attrs = WindowAttributes::default()
        .with_title("gwm — Dual-Monitor Nested Dev (DP-1 OLED + HDMI-A-1 IPS)")
        .with_inner_size(WinitLogicalSize::new(total_size.w, total_size.h))
        .with_resizable(false);

    let (backend, winit_event_loop) = winit::init_from_attributes::<GlesRenderer>(window_attrs)
        .map_err(|err| CompositorError::Winit(format!("{err:?}")))?;
    // Hide the host window cursor so only gwm's real GLES cursor is visible inside the canvas.
    backend.window().set_cursor_visible(false);

    let mut display = Display::<CompositorState>::new()
        .map_err(|err| CompositorError::Wayland(err.to_string()))?;
    let display_handle = display.handle();
    let wayland_fd = display
        .backend()
        .poll_fd()
        .try_clone_to_owned()
        .map_err(|err| CompositorError::Wayland(err.to_string()))?;

    let socket = ListeningSocketSource::new_auto()
        .map_err(|err| CompositorError::Wayland(err.to_string()))?;
    let socket_name = socket.socket_name().to_os_string();

    let mut state = CompositorState::new(display_handle, topology, socket_name, options)?;
    let ipc_socket_path = state.ipc_socket_path.clone();
    let protocol_loop_fd = state.clone_protocol_loop_fd()?;

    let mut event_loop: EventLoop<'static, WinitLoopData> =
        EventLoop::try_new().map_err(|err| CompositorError::EventLoop(err.to_string()))?;
    let loop_signal = event_loop.get_signal();
    let loop_handle = event_loop.handle();
    register_event_sources(
        &loop_handle,
        socket,
        wayland_fd,
        protocol_loop_fd,
        &ipc_socket_path,
        winit_event_loop,
    )?;
    maybe_start_xwayland(options, &mut state, &loop_handle);

    let mut backend = backend;
    let last_window_size = backend.window_size();
    let last_render_scale =
        effective_render_scale(last_window_size, backend.scale_factor(), total_size);
    let damage_tracker = new_damage_tracker(last_window_size, last_render_scale);
    let mut render_cache = RenderCache::new();
    render_cache.precompile_shaders(backend.renderer());
    let mut loop_data = WinitLoopData {
        state,
        display,
        backend,
        loop_handle,
        damage_tracker,
        render_cache,
        elements_buf: Vec::with_capacity(64),
        post_elements_buf: Vec::with_capacity(4),
        last_oled_dim: 1.0,
        last_frame_callback_at: Instant::now(),
        last_redraw_at: Instant::now(),
        surface_current: false,
        last_window_size,
        last_render_scale,
        presentation_seq: 0,
    };

    let display_name = loop_data.state.socket_name.to_string_lossy().into_owned();
    info!(
        wayland_display = %display_name,
        gwm_socket = %loop_data.state.ipc_socket_path.display(),
        canvas_w = total_size.w,
        canvas_h = total_size.h,
        "gwm nested winit compositor ready — launch apps with WAYLAND_DISPLAY={display_name}"
    );

    loop_data.state.run_autostart();
    let startup_loop_handle = event_loop.handle();
    loop_data
        .state
        .schedule_startup_apps(&startup_loop_handle, |data| &mut data.state);
    loop_data.backend.window().request_redraw();

    let run_result = event_loop
        .run(Some(Duration::from_millis(16)), &mut loop_data, |data| {
            tick_winit_loop(data, &loop_signal);
        })
        .map_err(|err| CompositorError::EventLoop(err.to_string()));

    // Always flush debounced window memory synchronously and unlink IPC socket on exit.
    loop_data.state.shutdown();
    run_result?;

    info!("gwm nested winit compositor shut down cleanly");
    Ok(())
}

/// Executes one periodic `calloop` maintenance and Wayland dispatch cycle for `winit`.
fn tick_winit_loop(
    data: &mut WinitLoopData,
    loop_signal: &smithay::reexports::calloop::LoopSignal,
) {
    data.state.cleanup_dead_windows();
    layer_shell::cleanup_dead_layers(&mut data.state);
    data.render_cache.prune(&data.state);

    let current_dim = data.state.oled_dim_multiplier(Instant::now());
    let dim_changed = (current_dim - data.last_oled_dim).abs() > 0.002;
    if dim_changed {
        data.last_oled_dim = current_dim;
    }
    if data.state.cursor.is_animated()
        || data.state.protocols.screencopy.has_actionable_pending()
        || data
            .state
            .protocols
            .image_copy_capture
            .has_actionable_pending()
        || dim_changed
    {
        data.backend.window().request_redraw();
    }

    if let Err(err) = data.display.dispatch_clients(&mut data.state) {
        error!(?err, "failed to dispatch wayland clients");
    }
    let _ = frame_pacing::process_due_commit_timers(&mut data.state);
    drain_xwayland_selection_sends(data);
    data.state.flush_pending_resize_configure(None);
    let _ = data.state.animations.tick(Instant::now());
    data.state.recompute_window_occlusion();
    let pending = data.state.take_pending_redraw();
    if !pending.dirty.is_empty() {
        data.state
            .protocols
            .screencopy
            .record_all_outputs_damaged(&data.state.core.topology);
        data.state
            .protocols
            .image_copy_capture
            .record_all_outputs_damaged(&data.state.core.topology);
    }
    let has_pending_frames = data
        .state
        .desktop
        .outputs
        .keys()
        .any(|output_id| render::has_pending_frame_callbacks(&data.state, output_id));
    let has_pending_screencopy = data.state.protocols.screencopy.has_actionable_pending()
        || data
            .state
            .protocols
            .image_copy_capture
            .has_actionable_pending();
    if !pending.dirty.is_empty()
        || !pending.frame_callbacks.is_empty()
        || has_pending_frames
        || has_pending_screencopy
        || !data.state.animations.is_empty()
    {
        data.backend.window().request_redraw();
    }
    if has_pending_frames
        && data.last_frame_callback_at.elapsed() >= OCCLUDED_FRAME_CALLBACK_FALLBACK
    {
        let now = data.state.clock.now();
        render::send_all_output_frame_callbacks(
            &data.state,
            now,
            Some(EMPTY_FRAME_CALLBACK_THROTTLE),
        );
        data.last_frame_callback_at = Instant::now();
    }
    if has_pending_screencopy && data.last_redraw_at.elapsed() >= OCCLUDED_FRAME_CALLBACK_FALLBACK {
        let fulfilled = screencopy::fulfill_all_pending_captures(
            data.backend.renderer(),
            &mut data.state,
            &mut data.render_cache,
            &mut data.elements_buf,
        ) + image_copy_capture::fulfill_all_pending_captures(
            data.backend.renderer(),
            &mut data.state,
            &mut data.render_cache,
            &mut data.elements_buf,
        );
        if fulfilled > 0 {
            data.surface_current = false;
            data.last_redraw_at = Instant::now();
        }
    }
    if let Err(err) = data.display.flush_clients() {
        error!(?err, "failed to flush wayland clients");
    }
    if !data.state.running {
        loop_signal.stop();
    }
}

/// Starts `XWayland` in nested `--winit` mode when explicitly enabled via `--xwayland`.
fn maybe_start_xwayland(
    options: &RuntimeOptions,
    state: &mut CompositorState,
    loop_handle: &LoopHandle<'static, WinitLoopData>,
) {
    if !options.xwayland {
        return;
    }
    match xwayland::start_xwayland(
        &state.display_handle,
        loop_handle,
        |data: &mut WinitLoopData| &mut data.state,
        |data: &mut WinitLoopData| {
            data.backend.window().request_redraw();
        },
    ) {
        Ok(display) => {
            state.protocols.xwayland.set_pending_display(display);
        }
        Err(err) => {
            warn!(%err, "failed to start XWayland in nested winit backend; continuing without X11 support");
        }
    }
}

/// Drains queued X11 -> Wayland selection transfers right after `Display::dispatch_clients()`.
fn drain_xwayland_selection_sends(data: &mut WinitLoopData) {
    data.state
        .protocols
        .color_management
        .flush_pending_info_done();
    if data.state.protocols.xwayland.has_pending_selection_sends() {
        let loop_handle = data.loop_handle.clone();
        xwayland::drain_pending_selection_sends(
            data,
            &loop_handle,
            |loop_data: &mut WinitLoopData| &mut loop_data.state,
        );
    }
}

fn register_event_sources(
    loop_handle: &LoopHandle<'static, WinitLoopData>,
    socket: ListeningSocketSource,
    wayland_fd: std::os::fd::OwnedFd,
    protocol_loop_fd: std::os::fd::OwnedFd,
    ipc_socket_path: &std::path::Path,
    winit_event_loop: winit::WinitEventLoop,
) -> Result<(), CompositorError> {
    // 1. Accept incoming Wayland clients on WAYLAND_DISPLAY.
    loop_handle
        .insert_source(socket, |client_stream, (), data| {
            data.state.accept_client(client_stream);
            data.backend.window().request_redraw();
        })
        .map_err(|err| CompositorError::EventLoop(err.to_string()))?;

    // 2. Dispatch Wayland client messages whenever the display fd becomes readable.
    loop_handle
        .insert_source(
            Generic::new(wayland_fd, Interest::READ, Mode::Level),
            |_, _, data| {
                if let Err(err) = data.display.dispatch_clients(&mut data.state) {
                    error!(?err, "failed to dispatch wayland client requests");
                }
                drain_xwayland_selection_sends(data);
                data.backend.window().request_redraw();
                Ok(PostAction::Continue)
            },
        )
        .map_err(|err| CompositorError::EventLoop(err.to_string()))?;

    // 2b. Dispatch nested protocol `calloop` (`ext-idle-notify-v1` timers & `wp-security-context-v1`
    //     sandbox socket listeners) whenever its epoll fd becomes readable.
    loop_handle
        .insert_source(
            Generic::new(protocol_loop_fd, Interest::READ, Mode::Level),
            |_, _, data| {
                data.state.dispatch_protocol_loop();
                Ok(PostAction::Continue)
            },
        )
        .map_err(|err| CompositorError::EventLoop(err.to_string()))?;

    // 3. Bind non-blocking Unix domain socket IPC server (`GWM_SOCKET`) into calloop.
    ipc::register_ipc_sources(
        loop_handle,
        ipc_socket_path,
        |data: &mut WinitLoopData| &mut data.state,
        |data: &mut WinitLoopData| {
            data.backend.window().request_redraw();
        },
    )?;

    // 4. Process nested winit input, focus, resize, close, and redraw events.
    loop_handle
        .insert_source(winit_event_loop, |event, (), data| {
            handle_winit_event(data, event);
        })
        .map_err(|err| CompositorError::EventLoop(err.to_string()))?;

    Ok(())
}

fn new_damage_tracker(size: Size<i32, Physical>, scale: Scale<f64>) -> OutputDamageTracker {
    OutputDamageTracker::new(size, scale, Transform::Flipped180)
}

fn current_render_scale(data: &WinitLoopData) -> Scale<f64> {
    effective_render_scale(
        data.backend.window_size(),
        data.backend.scale_factor(),
        data.state.core.topology.total_bounding_size(),
    )
}

fn handle_winit_event(data: &mut WinitLoopData, event: WinitEvent) {
    match event {
        WinitEvent::Resized { size, scale_factor } => {
            let scale = effective_render_scale(
                size,
                scale_factor,
                data.state.core.topology.total_bounding_size(),
            );
            data.damage_tracker = new_damage_tracker(size, scale);
            data.last_window_size = size;
            data.last_render_scale = scale;
            data.surface_current = false;
            data.backend.window().request_redraw();
        }
        WinitEvent::Focus(focused) => {
            if !focused {
                data.state.last_raw_pointer = None;
                pointer_constraints::deactivate_active_constraint(&mut data.state);
            }
        }
        WinitEvent::Input(input_event) => {
            let scale = current_render_scale(data);
            input::process_input_event_with_scale(&mut data.state, input_event, Some(scale.x));
            data.backend.window().request_redraw();
        }
        WinitEvent::CloseRequested => {
            info!("host winit window close requested");
            data.state.running = false;
        }
        WinitEvent::Redraw => {
            render_frame(data);
        }
    }
}

fn render_frame(data: &mut WinitLoopData) {
    let window_size = data.backend.window_size();
    let scale = effective_render_scale(
        window_size,
        data.backend.scale_factor(),
        data.state.core.topology.total_bounding_size(),
    );
    if window_size != data.last_window_size || scale != data.last_render_scale {
        data.last_window_size = window_size;
        data.last_render_scale = scale;
        data.damage_tracker = new_damage_tracker(window_size, scale);
        data.surface_current = false;
    }

    // Query buffer age only while the EGLSurface is known to be bound as current.
    // On NVIDIA EGL 1.5, calling `eglQuerySurface(EGL_BUFFER_AGE_EXT)` before a
    // `GlesRenderer::render()` pass binds the surface emits `EGL_BAD_SURFACE`.
    let age = if data.surface_current {
        data.backend.buffer_age().unwrap_or(0)
    } else {
        0
    };

    // Pre-render any active per-output GLES post-process shaders (`DP-1` OLED sRGB/idle-dim and
    // `HDMI-A-1` CAS sharpening) before binding the host `EGLSurface`.
    render::prepare_combined_canvas_shader_elements(
        data.backend.renderer(),
        &mut data.state,
        &mut data.render_cache,
        scale,
        &mut data.elements_buf,
        &mut data.post_elements_buf,
    );
    if !data.post_elements_buf.is_empty() {
        data.surface_current = false;
    }

    let damage = {
        let Ok((renderer, mut framebuffer)) = data.backend.bind() else {
            warn!("failed to bind winit EGL framebuffer");
            data.surface_current = false;
            return;
        };
        render::build_combined_canvas_elements(
            renderer,
            &mut data.state,
            &mut data.render_cache,
            scale,
            &mut data.elements_buf,
        );
        if !data.post_elements_buf.is_empty() {
            // Prepend opaque per-output post-processed quads in front so shaded outputs display
            // their real GLES pass while non-shaded outputs and the 1px seam divider stay intact.
            data.post_elements_buf.append(&mut data.elements_buf);
            std::mem::swap(&mut data.elements_buf, &mut data.post_elements_buf);
            data.post_elements_buf.clear();
        }

        match data.damage_tracker.render_output(
            renderer,
            &mut framebuffer,
            age,
            &data.elements_buf,
            Color32F::from(DEAD_SPACE_CLEAR),
        ) {
            Ok(result) => result.damage.cloned(),
            Err(err) => {
                warn!(?err, "failed to render nested dual-monitor frame");
                data.surface_current = false;
                return;
            }
        }
    };

    let presented = submit_winit_frame(data, damage);
    if data.state.is_session_locked() {
        let _ = data
            .state
            .protocols
            .session_lock_runtime
            .note_all_active_outputs_cleared(&data.state.core.topology);
    }
    finish_winit_frame_callbacks_and_screencopy(data, presented);
}

fn submit_winit_frame(
    data: &mut WinitLoopData,
    damage: Option<Vec<smithay::utils::Rectangle<i32, Physical>>>,
) -> bool {
    let had_damage = damage.as_ref().is_some_and(|rects| !rects.is_empty());
    let mut presented = false;
    if let Some(damage_rects) = damage.filter(|rects| !rects.is_empty()) {
        match data.backend.submit(Some(&damage_rects)) {
            Ok(()) => {
                data.surface_current = true;
                presented = true;
            }
            Err(err) => {
                warn!(?err, "failed to submit winit swapbuffers");
                data.surface_current = false;
            }
        }
    } else if !data.state.desktop.windows.is_empty() || has_mapped_layers(&data.state) {
        // An occluded Wayland surface may have uploaded an SHM buffer (which calls
        // `egl.make_current()` surfaceless) while `render_output` skipped rendering.
        data.surface_current = false;
    }

    if had_damage {
        data.state
            .protocols
            .screencopy
            .record_all_outputs_damaged(&data.state.core.topology);
        data.state
            .protocols
            .image_copy_capture
            .record_all_outputs_damaged(&data.state.core.topology);
    }
    presented
}

fn finish_winit_frame_callbacks_and_screencopy(data: &mut WinitLoopData, presented: bool) {
    let mut fulfilled = 0;
    if data.state.protocols.screencopy.has_actionable_pending() {
        fulfilled += screencopy::fulfill_all_pending_captures(
            data.backend.renderer(),
            &mut data.state,
            &mut data.render_cache,
            &mut data.elements_buf,
        );
    }
    if data
        .state
        .protocols
        .image_copy_capture
        .has_actionable_pending()
    {
        fulfilled += image_copy_capture::fulfill_all_pending_captures(
            data.backend.renderer(),
            &mut data.state,
            &mut data.render_cache,
            &mut data.elements_buf,
        );
    }
    if fulfilled > 0 {
        // Offscreen GLES readback binds a surfaceless EGL context; clear `surface_current`
        // so the next `render_frame` never queries `EGL_BUFFER_AGE_EXT` while unbound.
        data.surface_current = false;
    }

    let now = data.state.clock.now();
    let now_dur = Duration::from(now);
    let output_ids: Vec<gwm_core::OutputId> = data.state.desktop.outputs.keys().collect();
    if presented {
        data.presentation_seq = data.presentation_seq.saturating_add(1);
        let seq = data.presentation_seq;
        let flags = frame_pacing::presentation_flags(frame_pacing::PresentationOutcome {
            vsync: false,
            hw_clock: false,
            hw_completion: false,
            zero_copy: false,
        });
        for output_id in &output_ids {
            let mut feedbacks =
                frame_pacing::take_output_presentation_feedbacks(&data.state, *output_id);
            if let Some(output) = data.state.desktop.outputs.get(*output_id) {
                let refresh_mhz = data
                    .state
                    .core
                    .topology
                    .get(*output_id)
                    .map_or(60_000, |rec| rec.spec.refresh_mhz);
                let refresh = frame_pacing::presentation_refresh(refresh_mhz, false);
                feedbacks.presented(output, now_dur, refresh, seq, flags);
            }
        }
    }
    let deadline = Timestamp::from(now);
    for output_id in output_ids {
        let _ = frame_pacing::signal_output_frame_barriers(&mut data.state, output_id, deadline);
    }

    let frame_throttle = if presented {
        Some(Duration::ZERO)
    } else {
        Some(EMPTY_FRAME_CALLBACK_THROTTLE)
    };
    render::send_all_output_frame_callbacks(&data.state, now, frame_throttle);
    let completed_at = Instant::now();
    data.last_frame_callback_at = completed_at;
    data.last_redraw_at = completed_at;
}

fn has_mapped_layers(state: &CompositorState) -> bool {
    state
        .desktop
        .outputs
        .values()
        .any(|output| layer_map_for_output(output).len() > 0)
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::float_cmp))]
mod tests {
    use super::*;

    #[test]
    fn effective_render_scale_matches_native_and_constrained_host_windows() {
        let canvas = Topology::nested_dev().total_bounding_size();

        // Full 1:1 2240x720 window at scale 1.0 stays 1.0.
        assert_eq!(
            effective_render_scale(Size::new(2240, 720), 1.0, canvas),
            Scale::from(1.0)
        );

        // Full HiDPI 2.0x window stays 2.0.
        assert_eq!(
            effective_render_scale(Size::new(4480, 1440), 2.0, canvas),
            Scale::from(2.0)
        );

        // Host WM clamping width to 1920px uniformly fits the 2240px canvas so pointer & render match.
        let constrained = effective_render_scale(Size::new(1920, 720), 1.0, canvas);
        assert!((constrained.x - (1920.0 / 2240.0)).abs() < 1e-9);
        assert_eq!(constrained.x, constrained.y);
    }
}
