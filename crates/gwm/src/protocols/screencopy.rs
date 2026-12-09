//! `zwlr_screencopy_manager_v1` + `zwlr_screencopy_frame_v1` (version 3) implementation.
//!
//! Supports `capture_output`, `capture_output_region`, `copy`, and `copy_with_damage` into both:
//! - zero-copy client `zwp_linux_dmabuf_v1` buffers (via direct `GlesRenderer` `Bind<Dmabuf>`
//!   rendering or GPU texture blit — zero CPU readback), and
//! - fallback client `wl_shm` buffers via `ExportMem::copy_framebuffer` readback,
//!
//! enabling `grim` + `slurp` screenshots, `xdg-desktop-portal-wlr`, `wf-recorder`, and OBS screen
//! sharing cleanly in both `backend/udev.rs` and `backend/winit.rs`.

use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gwm_core::{LogicalSize, OutputId, OutputPresence};
use slotmap::SecondaryMap;
use smithay::backend::allocator::{Buffer as AllocatorBuffer, Fourcc};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTarget, GlesTexture};
use smithay::backend::renderer::utils::draw_render_elements;
use smithay::backend::renderer::{Bind, Color32F, ExportMem, Frame, Offscreen, Renderer};
use smithay::input::pointer::CursorImageStatus;
use smithay::output::Output;
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_shm;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::utils::{Buffer as BufferCoord, Physical, Rectangle, Scale, Size, Transform};
use smithay::wayland::dmabuf::get_dmabuf;
use smithay::wayland::shm::{self, BufferAccessError, BufferData};
use tracing::{debug, trace, warn};

use crate::render::{self, GwmRenderElement, RenderCache};
use crate::state::CompositorState;

/// Maximum protocol version advertised for `zwlr_screencopy_manager_v1`.
const SCREENCOPY_VERSION: u32 = 3;

/// Canonical `wl_shm` pixel format advertised to screencopy clients.
///
/// `Xrgb8888` is mandatory across all Wayland `wl_shm` clients (`grim`, `xdg-desktop-portal-wlr`,
/// `wf-recorder`, OBS) and matches opaque output captures without stray alpha transparency.
pub(crate) const ADVERTISED_SHM_FORMAT: wl_shm::Format = wl_shm::Format::Xrgb8888;

/// Canonical DRM fourcc advertised in `zwlr_screencopy_frame_v1::linux_dmabuf`.
pub(crate) const ADVERTISED_DMABUF_FORMAT: Fourcc = Fourcc::Xrgb8888;

/// All 32-bit DRM fourcc pixel formats accepted for zero-copy GPU DMA-BUF capture targets.
pub(crate) const SUPPORTED_DMABUF_CAPTURE_FORMATS: [Fourcc; 4] = [
    Fourcc::Xrgb8888,
    Fourcc::Argb8888,
    Fourcc::Xbgr8888,
    Fourcc::Abgr8888,
];

/// Returns `true` when `format` is supported as a GLES DMA-BUF capture target.
#[must_use]
pub(crate) const fn is_supported_dmabuf_capture_format(format: Fourcc) -> bool {
    matches!(
        format,
        Fourcc::Xrgb8888 | Fourcc::Argb8888 | Fourcc::Xbgr8888 | Fourcc::Abgr8888
    )
}

/// Pure validation errors for a client-supplied DMA-BUF capture buffer.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum DmabufBufferValidationError {
    /// Client DMA-BUF pixel format is not a supported capture render target format.
    UnsupportedFormat,
    /// Client DMA-BUF dimensions do not match the expected capture region.
    DimensionMismatch,
}

/// Validates that a client DMA-BUF buffer's `(size, format)` matches `region`.
pub(crate) const fn validate_dmabuf_buffer(
    size: Size<i32, BufferCoord>,
    format: Fourcc,
    region: CaptureRegion,
) -> Result<(), DmabufBufferValidationError> {
    if !is_supported_dmabuf_capture_format(format) {
        return Err(DmabufBufferValidationError::UnsupportedFormat);
    }
    if size.w != region.width || size.h != region.height {
        return Err(DmabufBufferValidationError::DimensionMismatch);
    }
    Ok(())
}

/// Bytes per pixel for 32-bit RGBA/XRGB/BGRA/XBGR formats.
pub(crate) const BYTES_PER_PIXEL: usize = 4;

/// Clamped, non-empty capture rectangle in output-local physical pixels (`1x` scale).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct CaptureRegion {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) width: i32,
    pub(crate) height: i32,
}

impl CaptureRegion {
    /// Minimum tightly-packed row stride in bytes (`width * 4`), checked against overflow.
    #[must_use]
    pub(crate) fn min_stride_bytes(self) -> Option<usize> {
        usize::try_from(self.width)
            .ok()
            .and_then(|w| w.checked_mul(BYTES_PER_PIXEL))
    }

    /// Minimum tightly-packed stride as a `u32` for the Wayland `buffer` event.
    #[must_use]
    pub(crate) fn advertised_stride_u32(self) -> Option<u32> {
        self.min_stride_bytes()
            .and_then(|bytes| u32::try_from(bytes).ok())
    }
}

/// Pure validation errors for a client-supplied `wl_shm` capture buffer.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum ShmBufferValidationError {
    /// Client supplied a pixel format different from the expected screencopy format.
    FormatMismatch,
    /// Client buffer dimensions do not match the clamped capture region.
    DimensionMismatch,
    /// Client buffer stride is negative or smaller than `width * 4`.
    InvalidStride,
    /// Client buffer offset is negative or extends past the end of the `wl_shm_pool`.
    OutOfBounds,
}

/// Validated byte layout for copying pixels into a client `wl_shm` buffer.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct ValidatedShmLayout {
    pub(crate) offset: usize,
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) stride: usize,
    pub(crate) row_bytes: usize,
    pub(crate) format: wl_shm::Format,
}

/// Clamps a requested capture rectangle `(x, y, width, height)` in output-local coordinates to
/// `[0..output_size.w, 0..output_size.h]`.
///
/// Returns `None` if `output_size` is non-positive, the requested dimensions are non-positive,
/// or the rectangle does not intersect the output bounds.
#[must_use]
pub(crate) fn clamp_capture_region(
    output_size: LogicalSize,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> Option<CaptureRegion> {
    if output_size.w <= 0 || output_size.h <= 0 || width <= 0 || height <= 0 {
        return None;
    }

    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = x.saturating_add(width).min(output_size.w);
    let y1 = y.saturating_add(height).min(output_size.h);

    let clamped_w = x1.checked_sub(x0)?;
    let clamped_h = y1.checked_sub(y0)?;
    if clamped_w <= 0 || clamped_h <= 0 {
        return None;
    }

    Some(CaptureRegion {
        x: x0,
        y: y0,
        width: clamped_w,
        height: clamped_h,
    })
}

/// Validates that a client `wl_shm` [`BufferData`] matches `region` and `expected_format` and
/// lies completely inside `pool_len` bytes without arithmetic overflow.
pub(crate) fn validate_shm_buffer(
    spec: BufferData,
    pool_len: usize,
    region: CaptureRegion,
    expected_format: wl_shm::Format,
) -> Result<ValidatedShmLayout, ShmBufferValidationError> {
    if spec.format != expected_format {
        return Err(ShmBufferValidationError::FormatMismatch);
    }
    if spec.width != region.width || spec.height != region.height {
        return Err(ShmBufferValidationError::DimensionMismatch);
    }

    let width =
        usize::try_from(spec.width).map_err(|_| ShmBufferValidationError::DimensionMismatch)?;
    let height =
        usize::try_from(spec.height).map_err(|_| ShmBufferValidationError::DimensionMismatch)?;
    let row_bytes = width
        .checked_mul(BYTES_PER_PIXEL)
        .ok_or(ShmBufferValidationError::InvalidStride)?;
    let stride =
        usize::try_from(spec.stride).map_err(|_| ShmBufferValidationError::InvalidStride)?;
    if stride < row_bytes {
        return Err(ShmBufferValidationError::InvalidStride);
    }

    let offset = usize::try_from(spec.offset).map_err(|_| ShmBufferValidationError::OutOfBounds)?;
    let required_bytes = if height == 0 {
        0
    } else {
        // Last row only needs `row_bytes`, preceding rows advance by `stride`.
        (height - 1)
            .checked_mul(stride)
            .and_then(|rows| rows.checked_add(row_bytes))
            .ok_or(ShmBufferValidationError::OutOfBounds)?
    };
    let end = offset
        .checked_add(required_bytes)
        .ok_or(ShmBufferValidationError::OutOfBounds)?;
    if end > pool_len {
        return Err(ShmBufferValidationError::OutOfBounds);
    }

    Ok(ValidatedShmLayout {
        offset,
        width,
        height,
        stride,
        row_bytes,
        format: spec.format,
    })
}

/// Converts a single tightly-packed row of GLES `Abgr8888` (`[R, G, B, A]` in memory) pixels into
/// `target_format` bytes inside `dst_row`.
///
/// Returns `true` when `target_format` is supported and slice lengths match `4 * pixel_count`.
#[must_use]
pub(crate) fn convert_abgr8888_row(
    src_row: &[u8],
    dst_row: &mut [u8],
    target_format: wl_shm::Format,
) -> bool {
    if src_row.len() != dst_row.len() || !src_row.len().is_multiple_of(BYTES_PER_PIXEL) {
        return false;
    }

    let (src_pixels, _) = src_row.as_chunks::<BYTES_PER_PIXEL>();
    let (dst_pixels, _) = dst_row.as_chunks_mut::<BYTES_PER_PIXEL>();

    match target_format {
        wl_shm::Format::Xrgb8888 => {
            for (src, dst) in src_pixels.iter().zip(dst_pixels.iter_mut()) {
                // [R, G, B, A] -> [B, G, R, 0xFF] (little-endian XRGB8888)
                *dst = [src[2], src[1], src[0], 0xFF];
            }
            true
        }
        wl_shm::Format::Argb8888 => {
            for (src, dst) in src_pixels.iter().zip(dst_pixels.iter_mut()) {
                // [R, G, B, A] -> [B, G, R, A] (little-endian ARGB8888)
                *dst = [src[2], src[1], src[0], src[3]];
            }
            true
        }
        wl_shm::Format::Xbgr8888 => {
            for (src, dst) in src_pixels.iter().zip(dst_pixels.iter_mut()) {
                // [R, G, B, A] -> [R, G, B, 0xFF] (little-endian XBGR8888)
                *dst = [src[0], src[1], src[2], 0xFF];
            }
            true
        }
        wl_shm::Format::Abgr8888 => {
            dst_row.copy_from_slice(src_row);
            true
        }
        _ => false,
    }
}

/// Splits a monotonic [`Duration`] into `(tv_sec_hi, tv_sec_lo, tv_nsec)` for
/// `zwlr_screencopy_frame_v1::ready`.
#[must_use]
pub(crate) const fn split_timestamp(duration: Duration) -> (u32, u32, u32) {
    let secs = duration.as_secs();
    #[allow(clippy::cast_possible_truncation)]
    let tv_sec_hi = (secs >> 32) as u32;
    #[allow(clippy::cast_possible_truncation)]
    let tv_sec_lo = (secs & 0xFFFF_FFFF) as u32;
    let tv_nsec = duration.subsec_nanos();
    (tv_sec_hi, tv_sec_lo, tv_nsec)
}

/// Per-manager tracking of the last copied damage generation per output for `copy_with_damage`.
#[derive(Debug, Default)]
pub(crate) struct ManagerCopyState {
    last_copied_gen: Mutex<SecondaryMap<OutputId, u64>>,
}

impl ManagerCopyState {
    fn last_gen(&self, output_id: OutputId) -> u64 {
        self.last_copied_gen
            .lock()
            .ok()
            .and_then(|map| map.get(output_id).copied())
            .unwrap_or(0)
    }

    fn set_last_gen(&self, output_id: OutputId, generation: u64) {
        if let Ok(mut map) = self.last_copied_gen.lock() {
            map.insert(output_id, generation);
        }
    }
}

/// Parameters frozen at `zwlr_screencopy_frame_v1` creation time.
#[derive(Clone, Debug)]
struct FrameSpec {
    output_id: OutputId,
    region: CaptureRegion,
    overlay_cursor: bool,
    format: wl_shm::Format,
    manager_state: Arc<ManagerCopyState>,
}

/// Wayland resource user data attached to every `zwlr_screencopy_frame_v1`.
#[derive(Debug)]
pub(crate) struct ScreencopyFrameData {
    /// `None` when the frame already failed during `capture_output[_region]` creation.
    spec: Option<FrameSpec>,
    /// Guards against sending `copy` / `copy_with_damage` more than once on the same frame.
    used: AtomicBool,
}

/// Backing buffer kind validated for a queued capture request.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum CaptureBufferKind {
    Shm,
    Dmabuf,
}

/// A validated client screencopy request waiting for backend GLES capture.
struct PendingScreencopy {
    frame: ZwlrScreencopyFrameV1,
    buffer: WlBuffer,
    kind: CaptureBufferKind,
    spec: FrameSpec,
    with_damage: bool,
}

/// Queued `wlr-screencopy` protocol state stored inside [`crate::state::ProtocolState`].
pub(crate) struct ScreencopyState {
    /// Keeps the `zwlr_screencopy_manager_v1` global registered for the compositor lifetime.
    _global: GlobalId,
    pending: Vec<PendingScreencopy>,
    /// Monotonic visual-damage counter per output (starts at `1` so the first `copy_with_damage`
    /// on a newly bound manager captures immediately rather than waiting indefinitely).
    output_damage_gen: SecondaryMap<OutputId, u64>,
    /// Reusable single-row conversion buffer avoiding per-row heap allocations during readback.
    row_scratch: Vec<u8>,
}

impl ScreencopyState {
    /// Registers the `zwlr_screencopy_manager_v1` (version 3) global on `display_handle`.
    pub(crate) fn new(display_handle: &DisplayHandle) -> Self {
        let global = display_handle
            .create_global::<CompositorState, ZwlrScreencopyManagerV1, _>(SCREENCOPY_VERSION, ());
        Self {
            _global: global,
            pending: Vec::new(),
            output_damage_gen: SecondaryMap::new(),
            row_scratch: Vec::new(),
        }
    }

    /// Returns the current damage generation for `output_id` (minimum `1`).
    fn damage_gen(&self, output_id: OutputId) -> u64 {
        self.output_damage_gen.get(output_id).copied().unwrap_or(1)
    }

    /// Records that `output_id` produced genuine visual damage on this frame, waking any
    /// `copy_with_damage` requests targeting `output_id`.
    pub(crate) fn record_output_damaged(&mut self, output_id: OutputId) {
        let next = self.damage_gen(output_id).saturating_add(1);
        self.output_damage_gen.insert(output_id, next);
    }

    /// Records visual damage across all active outputs (used by combined-canvas `backend/winit.rs`).
    pub(crate) fn record_all_outputs_damaged(&mut self, topology: &gwm_core::Topology) {
        for (output_id, record) in topology.iter() {
            if record.presence == OutputPresence::Active {
                self.record_output_damaged(output_id);
            }
        }
    }

    /// Returns `true` when `output_id` has damage newer than `manager_state`'s last capture.
    fn output_has_unseen_damage(
        &self,
        output_id: OutputId,
        manager_state: &ManagerCopyState,
    ) -> bool {
        self.damage_gen(output_id) > manager_state.last_gen(output_id)
    }

    /// Returns `true` when `req` is ready to be fulfilled now.
    fn is_actionable(&self, req: &PendingScreencopy) -> bool {
        !req.with_damage
            || self.output_has_unseen_damage(req.spec.output_id, &req.spec.manager_state)
    }

    /// Fast-path O(1) check when empty: returns `true` if any pending request across any output
    /// is actionable right now.
    #[must_use]
    pub(crate) fn has_actionable_pending(&self) -> bool {
        !self.pending.is_empty() && self.pending.iter().any(|req| self.is_actionable(req))
    }

    /// Fast-path O(1) check when empty: returns `true` if any pending request for `output_id`
    /// is actionable right now.
    #[must_use]
    pub(crate) fn has_actionable_pending_for(&self, output_id: OutputId) -> bool {
        !self.pending.is_empty()
            && self
                .pending
                .iter()
                .any(|req| req.spec.output_id == output_id && self.is_actionable(req))
    }

    /// Removes any queued request matching `frame` (called on `destroy` or client disconnect).
    fn remove_frame(&mut self, frame: &ZwlrScreencopyFrameV1) {
        self.pending.retain(|req| req.frame != *frame);
    }

    /// Fails and removes all queued requests targeting `output_id` (e.g. when the output is
    /// DPMS-parked, disconnected, or the VT session is paused).
    pub(crate) fn fail_pending_for_output(&mut self, output_id: OutputId) {
        if self.pending.is_empty() {
            return;
        }
        let mut idx = 0;
        while idx < self.pending.len() {
            if self.pending[idx].spec.output_id == output_id {
                let req = self.pending.swap_remove(idx);
                if req.frame.is_alive() {
                    req.frame.failed();
                }
            } else {
                idx += 1;
            }
        }
    }

    /// Fails and removes every queued request across all outputs.
    pub(crate) fn fail_all_pending(&mut self) {
        for req in self.pending.drain(..) {
            if req.frame.is_alive() {
                req.frame.failed();
            }
        }
    }

    /// Drains all actionable pending captures targeting `output_id`, dropping dead client frames.
    fn take_actionable_for_output(&mut self, output_id: OutputId) -> Vec<PendingScreencopy> {
        let mut ready = Vec::new();
        let mut idx = 0;
        while idx < self.pending.len() {
            if !self.pending[idx].frame.is_alive() || !self.pending[idx].buffer.is_alive() {
                let dead = self.pending.swap_remove(idx);
                if dead.frame.is_alive() {
                    dead.frame.failed();
                }
                continue;
            }
            if self.pending[idx].spec.output_id == output_id
                && self.is_actionable(&self.pending[idx])
            {
                ready.push(self.pending.swap_remove(idx));
            } else {
                idx += 1;
            }
        }
        ready
    }
}

/// Fulfills all actionable screencopy captures targeting `output_id` via offscreen GLES
/// rendering and [`ExportMem::copy_framebuffer`] readback.
///
/// Returns the number of capture requests processed (both succeeded and failed). Fast-returns `0`
/// with zero allocations and zero GL calls when no captures are queued for `output_id`.
pub(crate) fn fulfill_output_captures(
    renderer: &mut GlesRenderer,
    state: &mut CompositorState,
    render_cache: &mut RenderCache,
    elements_buf: &mut Vec<GwmRenderElement>,
    output_id: OutputId,
) -> usize {
    if !state
        .protocols
        .screencopy
        .has_actionable_pending_for(output_id)
    {
        return 0;
    }

    let requests = state
        .protocols
        .screencopy
        .take_actionable_for_output(output_id);
    if requests.is_empty() {
        return 0;
    }
    let count = requests.len();

    let Some((output_size, role, presence)) = state.core.topology.get(output_id).map(|record| {
        (
            record.spec.logical_bounds.size(),
            record.spec.role,
            record.presence,
        )
    }) else {
        fail_requests(requests);
        return count;
    };

    if presence != OutputPresence::Active || output_size.w <= 0 || output_size.h <= 0 {
        fail_requests(requests);
        return count;
    }

    let (with_cursor, without_cursor): (Vec<PendingScreencopy>, Vec<PendingScreencopy>) = requests
        .into_iter()
        .partition(|req| req.spec.overlay_cursor);

    if !without_cursor.is_empty() {
        render_and_readback_group(
            renderer,
            state,
            render_cache,
            elements_buf,
            output_id,
            output_size,
            role,
            false,
            without_cursor,
        );
    }
    if !with_cursor.is_empty() {
        render_and_readback_group(
            renderer,
            state,
            render_cache,
            elements_buf,
            output_id,
            output_size,
            role,
            true,
            with_cursor,
        );
    }

    count
}

/// Fulfills all actionable screencopy captures across every output in [`gwm_core::Topology`].
///
/// Used by `backend/winit.rs`, whose single host window composites all outputs on one canvas.
/// Returns the total number of processed capture requests (if `> 0`, `winit.rs` must clear its
/// `surface_current` flag because offscreen FBO rendering binds a surfaceless EGL context).
pub(crate) fn fulfill_all_pending_captures(
    renderer: &mut GlesRenderer,
    state: &mut CompositorState,
    render_cache: &mut RenderCache,
    elements_buf: &mut Vec<GwmRenderElement>,
) -> usize {
    if !state.protocols.screencopy.has_actionable_pending() {
        return 0;
    }

    let output_ids: Vec<OutputId> = state.core.topology.iter().map(|(id, _)| id).collect();
    let mut total = 0;
    for output_id in output_ids {
        total += fulfill_output_captures(renderer, state, render_cache, elements_buf, output_id);
    }
    total
}

/// Renders `elements` directly into a client DMA-BUF `wl_buffer` via `GlesRenderer` (`Bind<Dmabuf>`)
/// with zero intermediate offscreen texture and zero CPU readback.
pub(crate) fn render_elements_into_dmabuf(
    renderer: &mut GlesRenderer,
    buffer: &WlBuffer,
    phys_size: Size<i32, Physical>,
    clear_color: Color32F,
    scale: Scale<f64>,
    elements: &[GwmRenderElement],
) -> Result<(), &'static str> {
    let mut dmabuf = get_dmabuf(buffer)
        .map_err(|_| "buffer is not a linux-dmabuf")?
        .clone();
    let mut target = renderer
        .bind(&mut dmabuf)
        .map_err(|_| "failed binding client dmabuf as GLES render target")?;
    let full_damage = [Rectangle::from_size(phys_size)];

    let mut frame = renderer
        .render(&mut target, phys_size, Transform::Normal)
        .map_err(|_| "failed starting GLES frame on client dmabuf")?;
    frame
        .clear(clear_color, &full_damage)
        .map_err(|_| "failed clearing client dmabuf")?;
    let _ = draw_render_elements(&mut frame, scale, elements, &full_damage)
        .map_err(|_| "failed drawing elements into client dmabuf")?;
    let sync = frame
        .finish()
        .map_err(|_| "failed finishing GLES frame on client dmabuf")?;
    let _ = renderer.wait(&sync);
    Ok(())
}

/// GPU-blits `region` from an already-rendered offscreen [`GlesTexture`] directly into a client
/// DMA-BUF `wl_buffer` via `GlesRenderer::render` + `render_texture_from_to` (zero CPU readback).
pub(crate) fn blit_texture_region_into_dmabuf(
    renderer: &mut GlesRenderer,
    src_texture: &GlesTexture,
    region: CaptureRegion,
    buffer: &WlBuffer,
) -> Result<(), &'static str> {
    let mut dmabuf = get_dmabuf(buffer)
        .map_err(|_| "buffer is not a linux-dmabuf")?
        .clone();
    let mut dst_target = renderer
        .bind(&mut dmabuf)
        .map_err(|_| "failed binding client dmabuf as GLES blit target")?;
    let dst_size = Size::<i32, Physical>::from((region.width, region.height));
    let dst_rect = Rectangle::from_size(dst_size);
    let src_rect = Rectangle::<f64, BufferCoord>::new(
        (f64::from(region.x), f64::from(region.y)).into(),
        (f64::from(region.width), f64::from(region.height)).into(),
    );

    let mut frame = renderer
        .render(&mut dst_target, dst_size, Transform::Normal)
        .map_err(|_| "failed starting GLES blit frame on client dmabuf")?;
    frame
        .render_texture_from_to(
            src_texture,
            src_rect,
            dst_rect,
            &[dst_rect],
            &[dst_rect],
            Transform::Normal,
            1.0,
            None,
            &[],
        )
        .map_err(|_| "failed GPU-blitting offscreen texture into client dmabuf")?;
    let sync = frame
        .finish()
        .map_err(|_| "failed finishing GLES blit frame on client dmabuf")?;
    let _ = renderer.wait(&sync);
    Ok(())
}

/// Reads back `region` from a bound GLES `target` into a client `wl_shm` buffer.
pub(crate) fn readback_target_region_to_shm(
    renderer: &mut GlesRenderer,
    target: &GlesTarget<'_>,
    region: CaptureRegion,
    buffer: &WlBuffer,
    expected_format: wl_shm::Format,
    row_scratch: &mut Vec<u8>,
) -> Result<(), &'static str> {
    let read_rect = Rectangle::<i32, BufferCoord>::new(
        (region.x, region.y).into(),
        (region.width, region.height).into(),
    );
    let mapping = renderer
        .copy_framebuffer(target, read_rect, Fourcc::Abgr8888)
        .map_err(|_| "GLES copy_framebuffer failed")?;
    let pixels = renderer
        .map_texture(&mapping)
        .map_err(|_| "GLES map_texture failed")?;
    write_pixels_to_shm_buffer(buffer, pixels, region, expected_format, row_scratch)
}

/// Emits `flags` + optional `damage` + `ready` on a completed `zwlr_screencopy_frame_v1`.
fn complete_screencopy_frame(
    output_id: OutputId,
    overlay_cursor: bool,
    req: &PendingScreencopy,
    (tv_sec_hi, tv_sec_lo, tv_nsec): (u32, u32, u32),
    current_damage_gen: u64,
) {
    // `GlesRenderer::render(..., Transform::Normal)` places Wayland top-left (0, 0) at buffer
    // row 0 for both DMA-BUF EGLImage targets and `glReadPixels`, so the raster is upright.
    req.frame.flags(zwlr_screencopy_frame_v1::Flags::empty());
    if req.with_damage {
        req.spec
            .manager_state
            .set_last_gen(output_id, current_damage_gen);
        if req.frame.version() >= 2
            && let (Ok(w), Ok(h)) = (
                u32::try_from(req.spec.region.width),
                u32::try_from(req.spec.region.height),
            )
        {
            req.frame.damage(0, 0, w, h);
        }
    }
    req.frame.ready(tv_sec_hi, tv_sec_lo, tv_nsec);
    trace!(
        ?output_id,
        kind = ?req.kind,
        region = ?req.spec.region,
        overlay_cursor,
        with_damage = req.with_damage,
        "completed wlr-screencopy frame"
    );
}

/// Renders `output_id` into client DMA-BUF targets (direct zero-copy when full-output single
/// capture, or shared offscreen GPU blit for sub-regions/multi-client batches) and/or `wl_shm`
/// targets via [`ExportMem::copy_framebuffer`].
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn render_and_readback_group(
    renderer: &mut GlesRenderer,
    state: &mut CompositorState,
    render_cache: &mut RenderCache,
    elements_buf: &mut Vec<GwmRenderElement>,
    output_id: OutputId,
    output_size: LogicalSize,
    role: gwm_core::MonitorRole,
    overlay_cursor: bool,
    group: Vec<PendingScreencopy>,
) {
    let scale = Scale::from(1.0);
    if overlay_cursor {
        render::build_output_elements(
            renderer,
            state,
            render_cache,
            output_id,
            scale,
            elements_buf,
        );
    } else {
        let saved_cursor = state.cursor.status().clone();
        state.cursor.set_status(CursorImageStatus::Hidden);
        render::build_output_elements(
            renderer,
            state,
            render_cache,
            output_id,
            scale,
            elements_buf,
        );
        state.cursor.set_status(saved_cursor);
    }

    let phys_size = Size::<i32, Physical>::from((output_size.w, output_size.h));
    let clear_color = Color32F::from(render::background_color_for_role(role));
    let full_region = CaptureRegion {
        x: 0,
        y: 0,
        width: output_size.w,
        height: output_size.h,
    };

    // Fast zero-copy path: single full-output DMA-BUF capture renders directly into the client's
    // DMA-BUF without allocating an intermediate offscreen texture or blitting.
    if group.len() == 1
        && group[0].kind == CaptureBufferKind::Dmabuf
        && group[0].spec.region == full_region
    {
        let req = &group[0];
        let capture_time = Duration::from(state.clock.now());
        let timestamp = split_timestamp(capture_time);
        let current_damage_gen = state.protocols.screencopy.damage_gen(output_id);
        match render_elements_into_dmabuf(
            renderer,
            &req.buffer,
            phys_size,
            clear_color,
            scale,
            elements_buf,
        ) {
            Ok(()) => {
                complete_screencopy_frame(
                    output_id,
                    overlay_cursor,
                    req,
                    timestamp,
                    current_damage_gen,
                );
            }
            Err(err) => {
                warn!(
                    ?output_id,
                    err, "zero-copy direct DMA-BUF screencopy render failed"
                );
                req.frame.failed();
            }
        }
        return;
    }

    let buffer_size = Size::<i32, BufferCoord>::from((output_size.w, output_size.h));
    let mut offscreen: GlesTexture = match renderer.create_buffer(Fourcc::Abgr8888, buffer_size) {
        Ok(tex) => tex,
        Err(err) => {
            warn!(
                ?output_id,
                ?err,
                "failed to allocate offscreen screencopy texture"
            );
            fail_requests(group);
            return;
        }
    };

    let full_damage = [Rectangle::from_size(phys_size)];
    let capture_time = Duration::from(state.clock.now());
    let timestamp = split_timestamp(capture_time);
    let current_damage_gen = state.protocols.screencopy.damage_gen(output_id);

    {
        let mut target = match renderer.bind(&mut offscreen) {
            Ok(target) => target,
            Err(err) => {
                warn!(
                    ?output_id,
                    ?err,
                    "failed to bind offscreen screencopy texture"
                );
                fail_requests(group);
                return;
            }
        };

        let render_res = (|| -> Result<(), smithay::backend::renderer::gles::GlesError> {
            let mut frame = renderer.render(&mut target, phys_size, Transform::Normal)?;
            frame.clear(clear_color, &full_damage)?;
            let _ = draw_render_elements(&mut frame, scale, elements_buf, &full_damage)?;
            let sync = frame.finish()?;
            let _ = renderer.wait(&sync);
            Ok(())
        })();

        if let Err(err) = render_res {
            warn!(
                ?output_id,
                ?err,
                "failed rendering offscreen screencopy frame"
            );
            drop(target);
            fail_requests(group);
            return;
        }

        // 1. Fulfill SHM requests while `target` is bound to `offscreen`.
        for req in group.iter().filter(|r| r.kind == CaptureBufferKind::Shm) {
            match readback_target_region_to_shm(
                renderer,
                &target,
                req.spec.region,
                &req.buffer,
                req.spec.format,
                &mut state.protocols.screencopy.row_scratch,
            ) {
                Ok(()) => complete_screencopy_frame(
                    output_id,
                    overlay_cursor,
                    req,
                    timestamp,
                    current_damage_gen,
                ),
                Err(err) => {
                    warn!(
                        ?output_id,
                        err, "failed writing screencopy pixels to wl_shm buffer"
                    );
                    req.frame.failed();
                }
            }
        }
    }

    // 2. Fulfill DMA-BUF requests via zero-copy GPU texture blit from `offscreen`.
    for req in group.iter().filter(|r| r.kind == CaptureBufferKind::Dmabuf) {
        match blit_texture_region_into_dmabuf(renderer, &offscreen, req.spec.region, &req.buffer) {
            Ok(()) => complete_screencopy_frame(
                output_id,
                overlay_cursor,
                req,
                timestamp,
                current_damage_gen,
            ),
            Err(err) => {
                warn!(
                    ?output_id,
                    err, "failed GPU-blitting screencopy region into client dmabuf"
                );
                req.frame.failed();
            }
        }
    }
}

/// Writes tightly-packed `Abgr8888` `src_pixels` into `buffer`'s `wl_shm` pool using
/// `ptr::copy_nonoverlapping` so no Rust `&mut [u8]` slice ever aliases client-shared memory.
fn write_pixels_to_shm_buffer(
    buffer: &WlBuffer,
    src_pixels: &[u8],
    region: CaptureRegion,
    expected_format: wl_shm::Format,
    row_scratch: &mut Vec<u8>,
) -> Result<(), &'static str> {
    let mut inner_result: Result<(), &'static str> = Ok(());

    let access_res = shm::with_buffer_contents_mut(buffer, |pool_ptr, pool_len, spec| {
        let Ok(layout) = validate_shm_buffer(spec, pool_len, region, expected_format) else {
            inner_result = Err("wl_shm buffer layout no longer valid");
            return;
        };

        let Some(expected_src_len) = layout.height.checked_mul(layout.row_bytes) else {
            inner_result = Err("source pixel byte count overflow");
            return;
        };
        if src_pixels.len() < expected_src_len {
            inner_result = Err("GLES readback slice shorter than expected capture dimensions");
            return;
        }

        row_scratch.resize(layout.row_bytes, 0);

        for row in 0..layout.height {
            let src_start = row * layout.row_bytes;
            let src_end = src_start + layout.row_bytes;
            if !convert_abgr8888_row(&src_pixels[src_start..src_end], row_scratch, layout.format) {
                inner_result = Err("unsupported target wl_shm pixel format");
                return;
            }

            let dst_offset = layout.offset + row * layout.stride;
            write_shm_row(pool_ptr, pool_len, dst_offset, row_scratch);
        }
    });

    match access_res {
        Ok(()) => inner_result,
        Err(BufferAccessError::NotManaged) => Err("buffer is not managed by wl_shm"),
        Err(BufferAccessError::BadMap) => Err("wl_shm pool SIGBUS / bad mapping"),
        Err(BufferAccessError::NotReadable) => Err("wl_shm pool is not readable"),
        Err(BufferAccessError::NotWritable) => Err("wl_shm pool is not writable"),
    }
}

/// Minimal safe wrapper around `ptr::copy_nonoverlapping` into a `wl_shm` pool row.
#[allow(unsafe_code)]
fn write_shm_row(pool_ptr: *mut u8, pool_len: usize, dst_offset: usize, row_bytes: &[u8]) {
    if dst_offset
        .checked_add(row_bytes.len())
        .is_none_or(|end| end > pool_len)
    {
        return;
    }
    // SAFETY:
    // - `pool_ptr` is valid for `pool_len` writable bytes for the duration of
    //   `shm::with_buffer_contents_mut`'s closure (with SIGBUS protection installed by Smithay).
    // - The bounds check above guarantees `[dst_offset .. dst_offset + row_bytes.len()]` stays
    //   strictly within `[0 .. pool_len]`.
    // - `row_bytes` points to compositor-private heap memory disjoint from the client's shm mmap.
    // - Using raw `copy_nonoverlapping` avoids constructing a Rust `&mut [u8]` into client-shared
    //   memory, preventing aliasing UB even if a misbehaving client mutates the shm pool concurrently.
    unsafe {
        ptr::copy_nonoverlapping(
            row_bytes.as_ptr(),
            pool_ptr.add(dst_offset),
            row_bytes.len(),
        );
    }
}

fn fail_requests(requests: Vec<PendingScreencopy>) {
    for req in requests {
        if req.frame.is_alive() {
            req.frame.failed();
        }
    }
}

/// Handles `capture_output` and `capture_output_region`, initializing the frame resource and
/// emitting `buffer` + (v3) `buffer_done` or `failed`.
#[allow(clippy::too_many_arguments)]
fn start_capture_frame(
    state: &CompositorState,
    frame_new: New<ZwlrScreencopyFrameV1>,
    data_init: &mut DataInit<'_, CompositorState>,
    manager_state: &Arc<ManagerCopyState>,
    overlay_cursor: bool,
    wl_output: &WlOutput,
    region_override: Option<(i32, i32, i32, i32)>,
) {
    if state.is_session_locked() {
        let frame = data_init.init(
            frame_new,
            ScreencopyFrameData {
                spec: None,
                used: AtomicBool::new(false),
            },
        );
        frame.failed();
        debug!("denying wlr-screencopy capture while session is locked");
        return;
    }

    let resolved = Output::from_resource(wl_output)
        .and_then(|output| CompositorState::output_id_of(&output))
        .and_then(|output_id| {
            let record = state.core.topology.get(output_id)?;
            if record.presence != OutputPresence::Active {
                return None;
            }
            let size = record.spec.logical_bounds.size();
            let region = match region_override {
                Some((x, y, w, h)) => clamp_capture_region(size, x, y, w, h)?,
                None => clamp_capture_region(size, 0, 0, size.w, size.h)?,
            };
            let width_u32 = u32::try_from(region.width).ok()?;
            let height_u32 = u32::try_from(region.height).ok()?;
            let stride_u32 = region.advertised_stride_u32()?;
            Some((output_id, region, width_u32, height_u32, stride_u32))
        });

    let Some((output_id, region, width_u32, height_u32, stride_u32)) = resolved else {
        let frame = data_init.init(
            frame_new,
            ScreencopyFrameData {
                spec: None,
                used: AtomicBool::new(false),
            },
        );
        debug!("wlr-screencopy capture request failed: inactive output or empty clamped region");
        frame.failed();
        return;
    };

    let frame = data_init.init(
        frame_new,
        ScreencopyFrameData {
            spec: Some(FrameSpec {
                output_id,
                region,
                overlay_cursor,
                format: ADVERTISED_SHM_FORMAT,
                manager_state: Arc::clone(manager_state),
            }),
            used: AtomicBool::new(false),
        },
    );

    frame.buffer(ADVERTISED_SHM_FORMAT, width_u32, height_u32, stride_u32);
    if frame.version() >= 3 {
        if state.protocols.dmabuf_feedback.is_some() {
            frame.linux_dmabuf(ADVERTISED_DMABUF_FORMAT as u32, width_u32, height_u32);
        }
        frame.buffer_done();
    }
}

/// Validates and enqueues a `copy` or `copy_with_damage` request for `frame`.
fn enqueue_copy_request(
    state: &mut CompositorState,
    frame: &ZwlrScreencopyFrameV1,
    data: &ScreencopyFrameData,
    buffer: WlBuffer,
    with_damage: bool,
) {
    if data.used.swap(true, Ordering::AcqRel) {
        frame.post_error(
            zwlr_screencopy_frame_v1::Error::AlreadyUsed,
            "screencopy frame already used to copy a buffer",
        );
        return;
    }

    let Some(spec) = data.spec.clone() else {
        // `failed` was already sent at frame creation time.
        return;
    };

    let kind = if let Ok(dmabuf) = get_dmabuf(&buffer) {
        if state.protocols.dmabuf_feedback.is_none() {
            debug!("rejecting linux-dmabuf screencopy buffer while dmabuf feedback is inactive");
            frame.post_error(
                zwlr_screencopy_frame_v1::Error::InvalidBuffer,
                "linux-dmabuf screencopy is unavailable on this backend",
            );
            return;
        }
        if let Err(reason) =
            validate_dmabuf_buffer(dmabuf.size(), dmabuf.format().code, spec.region)
        {
            debug!(
                ?reason,
                size = ?dmabuf.size(),
                format = ?dmabuf.format().code,
                "rejecting invalid linux-dmabuf buffer on wlr-screencopy copy"
            );
            frame.post_error(
                zwlr_screencopy_frame_v1::Error::InvalidBuffer,
                "invalid linux-dmabuf buffer format or dimensions",
            );
            return;
        }
        CaptureBufferKind::Dmabuf
    } else {
        let validation = shm::with_buffer_contents_mut(&buffer, |_, pool_len, buf_data| {
            validate_shm_buffer(buf_data, pool_len, spec.region, spec.format)
        });

        match validation {
            Ok(Ok(_layout)) => CaptureBufferKind::Shm,
            Ok(Err(reason)) => {
                debug!(
                    ?reason,
                    "rejecting invalid wl_shm buffer on wlr-screencopy copy"
                );
                frame.post_error(
                    zwlr_screencopy_frame_v1::Error::InvalidBuffer,
                    "invalid wl_shm buffer format, size, stride, or pool bounds",
                );
                return;
            }
            Err(BufferAccessError::NotManaged) => {
                debug!("rejecting unsupported buffer type on wlr-screencopy copy");
                frame.post_error(
                    zwlr_screencopy_frame_v1::Error::InvalidBuffer,
                    "screencopy buffer must be a wl_shm or linux-dmabuf buffer",
                );
                return;
            }
            Err(BufferAccessError::NotReadable | BufferAccessError::NotWritable) => {
                debug!("rejecting non-writable wl_shm buffer on wlr-screencopy copy");
                frame.post_error(
                    zwlr_screencopy_frame_v1::Error::InvalidBuffer,
                    "screencopy wl_shm buffer must be writable",
                );
                return;
            }
            Err(BufferAccessError::BadMap) => {
                warn!("wl_shm buffer pool mapping failed during screencopy validation");
                frame.failed();
                return;
            }
        }
    };

    let output_id = spec.output_id;
    let should_schedule = !with_damage
        || state
            .protocols
            .screencopy
            .output_has_unseen_damage(output_id, &spec.manager_state);

    state.protocols.screencopy.pending.push(PendingScreencopy {
        frame: frame.clone(),
        buffer,
        kind,
        spec,
        with_damage,
    });

    // Wake idle outputs immediately so `grim` and initial `xdg-desktop-portal-wlr` frames never
    // stall waiting for unrelated surface damage.
    if should_schedule {
        state.mark_output_dirty(output_id);
    }
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        (): &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, Arc::new(ManagerCopyState::default()));
    }

    fn can_view(client: Client, (): &()) -> bool {
        crate::protocols::security::client_allows_privileged_global(&client)
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, Arc<ManagerCopyState>> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrScreencopyManagerV1,
        request: zwlr_screencopy_manager_v1::Request,
        manager_state: &Arc<ManagerCopyState>,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_screencopy_manager_v1::Request::CaptureOutput {
                frame,
                overlay_cursor,
                output,
            } => {
                start_capture_frame(
                    state,
                    frame,
                    data_init,
                    manager_state,
                    overlay_cursor != 0,
                    &output,
                    None,
                );
            }
            zwlr_screencopy_manager_v1::Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x,
                y,
                width,
                height,
            } => {
                start_capture_frame(
                    state,
                    frame,
                    data_init,
                    manager_state,
                    overlay_cursor != 0,
                    &output,
                    Some((x, y, width, height)),
                );
            }
            zwlr_screencopy_manager_v1::Request::Destroy | _ => {}
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, ScreencopyFrameData> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrScreencopyFrameV1,
        request: zwlr_screencopy_frame_v1::Request,
        data: &ScreencopyFrameData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_screencopy_frame_v1::Request::Copy { buffer } => {
                enqueue_copy_request(state, resource, data, buffer, false);
            }
            zwlr_screencopy_frame_v1::Request::CopyWithDamage { buffer } => {
                enqueue_copy_request(state, resource, data, buffer, true);
            }
            zwlr_screencopy_frame_v1::Request::Destroy => {
                state.protocols.screencopy.remove_frame(resource);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwlrScreencopyFrameV1,
        _data: &ScreencopyFrameData,
    ) {
        state.protocols.screencopy.remove_frame(resource);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_capture_region_handles_full_partial_out_of_bounds_and_overflow() {
        let output = LogicalSize::new(2560, 1440);

        // Full output capture.
        assert_eq!(
            clamp_capture_region(output, 0, 0, 2560, 1440),
            Some(CaptureRegion {
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
            })
        );

        // Region overhanging top-left and bottom-right edges clamps cleanly.
        assert_eq!(
            clamp_capture_region(output, -40, -20, 140, 120),
            Some(CaptureRegion {
                x: 0,
                y: 0,
                width: 100,
                height: 100,
            })
        );
        assert_eq!(
            clamp_capture_region(output, 2500, 1400, 200, 200),
            Some(CaptureRegion {
                x: 2500,
                y: 1400,
                width: 60,
                height: 40,
            })
        );

        // Large coordinates saturate without signed overflow.
        assert_eq!(
            clamp_capture_region(output, 100, 200, i32::MAX, i32::MAX),
            Some(CaptureRegion {
                x: 100,
                y: 200,
                width: 2460,
                height: 1240,
            })
        );

        // Completely outside or non-positive sizes return None.
        assert_eq!(clamp_capture_region(output, 2560, 0, 100, 100), None);
        assert_eq!(clamp_capture_region(output, -100, -100, 100, 100), None);
        assert_eq!(clamp_capture_region(output, 10, 10, 0, 100), None);
        assert_eq!(clamp_capture_region(output, 10, 10, 100, -5), None);
        assert_eq!(
            clamp_capture_region(LogicalSize::new(0, 1080), 0, 0, 10, 10),
            None
        );
    }

    #[test]
    fn validate_shm_buffer_enforces_format_dimensions_stride_and_pool_bounds() {
        let region = CaptureRegion {
            x: 10,
            y: 20,
            width: 100,
            height: 50,
        };
        assert_eq!(region.min_stride_bytes(), Some(400));
        assert_eq!(region.advertised_stride_u32(), Some(400));

        // Exact tightly-packed buffer passes.
        let exact = BufferData {
            offset: 0,
            width: 100,
            height: 50,
            stride: 400,
            format: wl_shm::Format::Xrgb8888,
        };
        assert_eq!(
            validate_shm_buffer(exact, 20_000, region, wl_shm::Format::Xrgb8888),
            Ok(ValidatedShmLayout {
                offset: 0,
                width: 100,
                height: 50,
                stride: 400,
                row_bytes: 400,
                format: wl_shm::Format::Xrgb8888,
            })
        );

        // Larger aligned stride with non-zero offset passes when pool is big enough.
        let padded = BufferData {
            offset: 64,
            width: 100,
            height: 50,
            stride: 512,
            format: wl_shm::Format::Xrgb8888,
        };
        let min_pool = 64 + 49 * 512 + 400;
        assert!(validate_shm_buffer(padded, min_pool, region, wl_shm::Format::Xrgb8888).is_ok());
        assert_eq!(
            validate_shm_buffer(padded, min_pool - 1, region, wl_shm::Format::Xrgb8888),
            Err(ShmBufferValidationError::OutOfBounds)
        );

        // Wrong format rejected.
        let bad_fmt = BufferData {
            format: wl_shm::Format::Argb8888,
            ..exact
        };
        assert_eq!(
            validate_shm_buffer(bad_fmt, 20_000, region, wl_shm::Format::Xrgb8888),
            Err(ShmBufferValidationError::FormatMismatch)
        );

        // Wrong dimensions rejected.
        let bad_dims = BufferData { width: 99, ..exact };
        assert_eq!(
            validate_shm_buffer(bad_dims, 20_000, region, wl_shm::Format::Xrgb8888),
            Err(ShmBufferValidationError::DimensionMismatch)
        );

        // Undersized or negative stride rejected.
        let bad_stride = BufferData {
            stride: 396,
            ..exact
        };
        assert_eq!(
            validate_shm_buffer(bad_stride, 20_000, region, wl_shm::Format::Xrgb8888),
            Err(ShmBufferValidationError::InvalidStride)
        );
        let neg_offset = BufferData {
            offset: -4,
            ..exact
        };
        assert_eq!(
            validate_shm_buffer(neg_offset, 20_000, region, wl_shm::Format::Xrgb8888),
            Err(ShmBufferValidationError::OutOfBounds)
        );
    }

    #[test]
    fn convert_abgr8888_row_swizzles_channels_accurately_across_formats() {
        // Two pixels in GLES Abgr8888 memory order: [R, G, B, A].
        let src = [0x11, 0x22, 0x33, 0x44, 0xAA, 0xBB, 0xCC, 0x80];
        let mut dst = [0_u8; 8];

        assert!(convert_abgr8888_row(
            &src,
            &mut dst,
            wl_shm::Format::Xrgb8888
        ));
        assert_eq!(dst, [0x33, 0x22, 0x11, 0xFF, 0xCC, 0xBB, 0xAA, 0xFF]);

        assert!(convert_abgr8888_row(
            &src,
            &mut dst,
            wl_shm::Format::Argb8888
        ));
        assert_eq!(dst, [0x33, 0x22, 0x11, 0x44, 0xCC, 0xBB, 0xAA, 0x80]);

        assert!(convert_abgr8888_row(
            &src,
            &mut dst,
            wl_shm::Format::Xbgr8888
        ));
        assert_eq!(dst, [0x11, 0x22, 0x33, 0xFF, 0xAA, 0xBB, 0xCC, 0xFF]);

        assert!(convert_abgr8888_row(
            &src,
            &mut dst,
            wl_shm::Format::Abgr8888
        ));
        assert_eq!(dst, src);

        // Unsupported format or mismatched lengths return false cleanly.
        assert!(!convert_abgr8888_row(
            &src,
            &mut dst,
            wl_shm::Format::Rgb565
        ));
        assert!(!convert_abgr8888_row(
            &src[..4],
            &mut dst,
            wl_shm::Format::Xrgb8888
        ));
    }

    #[test]
    fn split_timestamp_preserves_64bit_seconds_and_nanoseconds() {
        let dur = Duration::new((3_u64 << 32) | 0x1234_5678, 987_654_321);
        assert_eq!(split_timestamp(dur), (3, 0x1234_5678, 987_654_321));
    }

    #[test]
    fn validate_dmabuf_buffer_accepts_32bit_formats_and_rejects_mismatches() {
        let region = CaptureRegion {
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
        };
        let exact = Size::<i32, BufferCoord>::from((2560, 1440));
        for format in SUPPORTED_DMABUF_CAPTURE_FORMATS {
            assert!(is_supported_dmabuf_capture_format(format));
            assert_eq!(validate_dmabuf_buffer(exact, format, region), Ok(()));
        }

        // Unsupported format rejected.
        assert!(!is_supported_dmabuf_capture_format(Fourcc::Nv12));
        assert_eq!(
            validate_dmabuf_buffer(exact, Fourcc::Nv12, region),
            Err(DmabufBufferValidationError::UnsupportedFormat)
        );

        // Wrong dimensions rejected.
        assert_eq!(
            validate_dmabuf_buffer((1920, 1080).into(), Fourcc::Xrgb8888, region),
            Err(DmabufBufferValidationError::DimensionMismatch)
        );
    }
}
