//! `ext-image-capture-source-v1` + `ext-image-copy-capture-v1` implementation.
//!
//! Exposes:
//! - `ext_output_image_capture_source_manager_v1` (v1) for capturing outputs
//! - `ext_foreign_toplevel_image_capture_source_manager_v1` (v1) for capturing toplevel windows
//! - `ext_image_copy_capture_manager_v1` (v1), `ext_image_copy_capture_session_v1`,
//!   `ext_image_copy_capture_frame_v1`, and `ext_image_copy_capture_cursor_session_v1`
//!
//! Reuses `render.rs` element building (`build_output_elements`, `build_window_capture_elements`)
//! and `screencopy.rs` zero-copy DMA-BUF (`Bind<Dmabuf>`) + `wl_shm` readback primitives.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gwm_core::{LogicalSize, OutputId, OutputPresence, SsdLayout, WindowId};
use slotmap::SecondaryMap;
use smithay::backend::allocator::{Buffer as AllocatorBuffer, Fourcc, Modifier};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::utils::draw_render_elements;
use smithay::backend::renderer::{Bind, Color32F, Frame, Offscreen, Renderer};
use smithay::input::pointer::CursorImageStatus;
use smithay::output::Output;
use smithay::reexports::wayland_protocols::ext::foreign_toplevel_list::v1::server::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1;
use smithay::reexports::wayland_protocols::ext::image_capture_source::v1::server::{
    ext_foreign_toplevel_image_capture_source_manager_v1::{
        self, ExtForeignToplevelImageCaptureSourceManagerV1,
    },
    ext_image_capture_source_v1::{self, ExtImageCaptureSourceV1},
    ext_output_image_capture_source_manager_v1::{self, ExtOutputImageCaptureSourceManagerV1},
};
use smithay::reexports::wayland_protocols::ext::image_copy_capture::v1::server::{
    ext_image_copy_capture_cursor_session_v1::{self, ExtImageCopyCaptureCursorSessionV1},
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1, FailureReason},
    ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1, Options},
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::{wl_output, wl_shm};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
};
use smithay::utils::{Buffer as BufferCoord, Physical, Point, Rectangle, Scale, Size, Transform};
use smithay::wayland::dmabuf::get_dmabuf;
use smithay::wayland::foreign_toplevel_list::ForeignToplevelHandle;
use smithay::wayland::shm;
use tracing::{debug, trace, warn};

use crate::protocols::screencopy::{
    CaptureRegion, SUPPORTED_DMABUF_CAPTURE_FORMATS, readback_target_region_to_shm,
    render_elements_into_dmabuf, split_timestamp, validate_dmabuf_buffer, validate_shm_buffer,
};
use crate::render::{self, GwmRenderElement, RenderCache};
use crate::state::CompositorState;

/// Protocol version advertised for `ext-image-capture-source-v1` and `ext-image-copy-capture-v1`.
const IMAGE_COPY_CAPTURE_VERSION: u32 = 1;

/// Supported `wl_shm` formats advertised on `ext_image_copy_capture_session_v1::shm_format`.
pub(crate) const ADVERTISED_SHM_FORMATS: [wl_shm::Format; 4] = [
    wl_shm::Format::Xrgb8888,
    wl_shm::Format::Argb8888,
    wl_shm::Format::Xbgr8888,
    wl_shm::Format::Abgr8888,
];

/// Default logical cursor capture buffer dimension (pixels) for cursor capture sessions.
const DEFAULT_CURSOR_CAPTURE_SIZE: i32 = 64;

/// Encodes a Linux `dev_t` (`u64`) into the Wayland byte array expected by
/// `ext_image_copy_capture_session_v1::dmabuf_device`.
#[must_use]
pub(crate) fn encode_dmabuf_device(dev_id: u64) -> Vec<u8> {
    dev_id.to_ne_bytes().to_vec()
}

/// Encodes a slice of DRM format [`Modifier`]s into the packed 64-bit little-/native-endian byte
/// array expected by `ext_image_copy_capture_session_v1::dmabuf_format`.
#[must_use]
pub(crate) fn encode_dmabuf_modifiers(modifiers: &[Modifier]) -> Vec<u8> {
    let mut out = Vec::with_capacity(modifiers.len().saturating_mul(8));
    for modifier in modifiers {
        let raw = u64::from(*modifier);
        out.extend_from_slice(&raw.to_ne_bytes());
    }
    out
}

/// Validates a `damage_buffer(x, y, width, height)` request per the
/// `ext_image_copy_capture_frame_v1` specification (`x >= 0`, `y >= 0`, `width > 0`, `height > 0`).
#[must_use]
pub(crate) const fn is_valid_buffer_damage(x: i32, y: i32, width: i32, height: i32) -> bool {
    x >= 0 && y >= 0 && width > 0 && height > 0
}

/// Returns `true` when `format` is one of the SHM formats advertised by capture sessions.
#[must_use]
pub(crate) const fn is_supported_shm_capture_format(format: wl_shm::Format) -> bool {
    matches!(
        format,
        wl_shm::Format::Xrgb8888
            | wl_shm::Format::Argb8888
            | wl_shm::Format::Xbgr8888
            | wl_shm::Format::Abgr8888
    )
}

/// Returns `true` when a capture target format preserves an alpha channel.
#[must_use]
pub(crate) const fn shm_format_has_alpha(format: wl_shm::Format) -> bool {
    matches!(format, wl_shm::Format::Argb8888 | wl_shm::Format::Abgr8888)
}

/// Underlying target captured by an `ext_image_capture_source_v1` object.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum CaptureSourceTarget {
    /// Captures a full physical/logical output (`wl_output`).
    Output(OutputId),
    /// Captures a managed toplevel window (`ext_foreign_toplevel_handle_v1`).
    Toplevel(WindowId),
    /// Captures the seat's pointer cursor associated with a parent source.
    Cursor { parent: CursorParentTarget },
    /// Inert source created from a disconnected output or closed toplevel.
    Invalid,
}

/// Parent source of a pointer cursor capture session.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum CursorParentTarget {
    Output(OutputId),
    Toplevel(WindowId),
    Invalid,
}

/// User data stored on every `ext_image_capture_source_v1`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct CaptureSourceData {
    pub(crate) target: CaptureSourceTarget,
}

/// Shared state for a live `ext_image_copy_capture_session_v1`.
#[derive(Debug)]
pub(crate) struct CaptureSessionData {
    target: CaptureSourceTarget,
    paint_cursors: bool,
    stopped: AtomicBool,
    has_live_frame: AtomicBool,
    first_frame_completed: AtomicBool,
    last_captured_gen: AtomicU64,
    constraints_size: Mutex<Option<LogicalSize>>,
    resource: Mutex<Option<ExtImageCopyCaptureSessionV1>>,
}

impl CaptureSessionData {
    fn new(
        target: CaptureSourceTarget,
        paint_cursors: bool,
        initial_size: Option<LogicalSize>,
    ) -> Self {
        Self {
            target,
            paint_cursors,
            stopped: AtomicBool::new(false),
            has_live_frame: AtomicBool::new(false),
            first_frame_completed: AtomicBool::new(false),
            last_captured_gen: AtomicU64::new(0),
            constraints_size: Mutex::new(initial_size),
            resource: Mutex::new(None),
        }
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    fn stop(&self) {
        if !self.stopped.swap(true, Ordering::AcqRel)
            && let Ok(guard) = self.resource.lock()
            && let Some(session) = guard.as_ref()
            && session.is_alive()
        {
            session.stopped();
        }
    }

    fn current_constraints_size(&self) -> Option<LogicalSize> {
        self.constraints_size.lock().ok().and_then(|g| *g)
    }

    fn set_constraints_size(&self, size: LogicalSize) {
        if let Ok(mut guard) = self.constraints_size.lock() {
            *guard = Some(size);
        }
    }
}

/// User data attached to an `ext_image_copy_capture_cursor_session_v1`.
#[derive(Debug)]
pub(crate) struct CursorSessionData {
    parent: CursorParentTarget,
    capture_session_created: AtomicBool,
    entered: AtomicBool,
}

/// Mutable per-frame state attached to every `ext_image_copy_capture_frame_v1`.
#[derive(Debug)]
struct FrameMutableState {
    buffer: Option<WlBuffer>,
    has_damage: bool,
}

/// User data attached to every `ext_image_copy_capture_frame_v1`.
#[derive(Debug)]
pub(crate) struct CaptureFrameData {
    session: Arc<CaptureSessionData>,
    captured: AtomicBool,
    state: Mutex<FrameMutableState>,
}

/// Validated buffer specification for a queued `ext_image_copy_capture_frame_v1`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum ValidatedTargetBuffer {
    Dmabuf { format: Fourcc },
    Shm { format: wl_shm::Format },
}

/// A validated `ext-image-copy-capture-v1` frame waiting for backend GLES rendering.
struct PendingImageCaptureFrame {
    frame: ExtImageCopyCaptureFrameV1,
    session: Arc<CaptureSessionData>,
    buffer: WlBuffer,
    target_buffer: ValidatedTargetBuffer,
    size: LogicalSize,
}

/// Protocol state stored in [`crate::state::ProtocolState`] for `ext-image-capture-source-v1`
/// and `ext-image-copy-capture-v1`.
pub(crate) struct ImageCopyCaptureState {
    _output_source_global: GlobalId,
    _toplevel_source_global: GlobalId,
    _manager_global: GlobalId,
    sessions: Vec<Arc<CaptureSessionData>>,
    pending_frames: Vec<PendingImageCaptureFrame>,
    output_damage_gen: SecondaryMap<OutputId, u64>,
    window_damage_gen: SecondaryMap<WindowId, u64>,
    cursor_damage_gen: u64,
    row_scratch: Vec<u8>,
}

impl ImageCopyCaptureState {
    /// Registers `ext_output_image_capture_source_manager_v1`,
    /// `ext_foreign_toplevel_image_capture_source_manager_v1`, and
    /// `ext_image_copy_capture_manager_v1` (all version 1) on `display_handle`.
    pub(crate) fn new(display_handle: &DisplayHandle) -> Self {
        let output_source_global = display_handle
            .create_global::<CompositorState, ExtOutputImageCaptureSourceManagerV1, ()>(
                IMAGE_COPY_CAPTURE_VERSION,
                (),
            );
        let toplevel_source_global = display_handle
            .create_global::<CompositorState, ExtForeignToplevelImageCaptureSourceManagerV1, ()>(
                IMAGE_COPY_CAPTURE_VERSION,
                (),
            );
        let manager_global = display_handle
            .create_global::<CompositorState, ExtImageCopyCaptureManagerV1, ()>(
                IMAGE_COPY_CAPTURE_VERSION,
                (),
            );
        Self {
            _output_source_global: output_source_global,
            _toplevel_source_global: toplevel_source_global,
            _manager_global: manager_global,
            sessions: Vec::new(),
            pending_frames: Vec::new(),
            output_damage_gen: SecondaryMap::new(),
            window_damage_gen: SecondaryMap::new(),
            cursor_damage_gen: 1,
            row_scratch: Vec::new(),
        }
    }

    fn output_gen(&self, output_id: OutputId) -> u64 {
        self.output_damage_gen.get(output_id).copied().unwrap_or(1)
    }

    fn window_gen(&self, window_id: WindowId) -> u64 {
        self.window_damage_gen.get(window_id).copied().unwrap_or(1)
    }

    fn source_gen(&self, target: CaptureSourceTarget) -> u64 {
        match target {
            CaptureSourceTarget::Output(output_id) => self.output_gen(output_id),
            CaptureSourceTarget::Toplevel(window_id) => self.window_gen(window_id),
            CaptureSourceTarget::Cursor { .. } => self.cursor_damage_gen,
            CaptureSourceTarget::Invalid => 0,
        }
    }

    /// Records visual damage for `output_id` (and any windows mapped on `output_id`), waking
    /// waiting `ext-image-copy-capture-v1` capture sessions.
    pub(crate) fn record_output_damaged(&mut self, output_id: OutputId) {
        let next = self.output_gen(output_id).saturating_add(1);
        self.output_damage_gen.insert(output_id, next);
        self.cursor_damage_gen = self.cursor_damage_gen.saturating_add(1);
    }

    /// Records visual damage across all active outputs (used by `backend/winit.rs`).
    pub(crate) fn record_all_outputs_damaged(&mut self, topology: &gwm_core::Topology) {
        for (output_id, record) in topology.iter() {
            if record.presence == OutputPresence::Active {
                self.record_output_damaged(output_id);
            }
        }
    }

    /// Records visual damage for a specific managed window `window_id`.
    pub(crate) fn record_window_damaged(&mut self, window_id: WindowId) {
        let next = self.window_gen(window_id).saturating_add(1);
        self.window_damage_gen.insert(window_id, next);
    }

    fn is_frame_actionable(&self, req: &PendingImageCaptureFrame) -> bool {
        if !req.session.first_frame_completed.load(Ordering::Acquire) {
            return true;
        }
        let current_gen = self.source_gen(req.session.target);
        current_gen > req.session.last_captured_gen.load(Ordering::Acquire)
    }

    /// O(1) fast path when empty: returns `true` if any queued capture frame is actionable now.
    #[must_use]
    pub(crate) fn has_actionable_pending(&self) -> bool {
        !self.pending_frames.is_empty()
            && self
                .pending_frames
                .iter()
                .any(|req| self.is_frame_actionable(req))
    }

    /// O(1) fast path when empty: returns `true` if any queued capture frame belonging to
    /// `output_id` (output capture, toplevel currently on `output_id`, or cursor on `output_id`)
    /// is actionable now.
    #[must_use]
    pub(crate) fn has_actionable_pending_for(
        &self,
        windows: &gwm_core::WindowArena,
        output_id: OutputId,
    ) -> bool {
        !self.pending_frames.is_empty()
            && self.pending_frames.iter().any(|req| {
                self.is_frame_actionable(req)
                    && target_belongs_to_output(req.session.target, windows, output_id)
            })
    }

    /// Returns `true` when at least one active per-window `ext-image-copy-capture-v1` session is
    /// currently capturing `window_id` (used by occlusion culling so captured windows keep
    /// receiving frame callbacks and are never marked `Suspended` while covered).
    #[must_use]
    pub(crate) fn has_active_session_for_window(&self, window_id: WindowId) -> bool {
        self.sessions.iter().any(|session| {
            !session.stopped.load(Ordering::Acquire)
                && matches!(
                    session.target,
                    CaptureSourceTarget::Toplevel(wid)
                        | CaptureSourceTarget::Cursor {
                            parent: CursorParentTarget::Toplevel(wid),
                        }
                        if wid == window_id
                )
        })
    }

    /// Stops all sessions targeting `output_id` and fails their queued frames with `Stopped`.
    pub(crate) fn stop_sessions_for_output(&mut self, output_id: OutputId) {
        for session in &self.sessions {
            let matches = match session.target {
                CaptureSourceTarget::Output(id)
                | CaptureSourceTarget::Cursor {
                    parent: CursorParentTarget::Output(id),
                } => id == output_id,
                _ => false,
            };
            if matches {
                session.stop();
            }
        }
        self.fail_stopped_frames();
        self.prune_dead_sessions();
    }

    /// Stops all sessions targeting `window_id` (called when a window closes/unregisters).
    pub(crate) fn stop_sessions_for_window(&mut self, window_id: WindowId) {
        for session in &self.sessions {
            let matches = match session.target {
                CaptureSourceTarget::Toplevel(id)
                | CaptureSourceTarget::Cursor {
                    parent: CursorParentTarget::Toplevel(id),
                } => id == window_id,
                _ => false,
            };
            if matches {
                session.stop();
            }
        }
        self.fail_stopped_frames();
        self.prune_dead_sessions();
    }

    /// Fails all queued capture frames across all outputs (e.g. VT switch pause or shutdown).
    pub(crate) fn fail_all_pending(&mut self) {
        for req in self.pending_frames.drain(..) {
            if req.frame.is_alive() {
                req.frame.failed(FailureReason::Unknown);
            }
        }
    }

    fn remove_frame(&mut self, frame: &ExtImageCopyCaptureFrameV1) {
        self.pending_frames.retain(|req| req.frame != *frame);
    }

    fn fail_stopped_frames(&mut self) {
        let mut idx = 0;
        while idx < self.pending_frames.len() {
            if self.pending_frames[idx].session.is_stopped() {
                let req = self.pending_frames.swap_remove(idx);
                if req.frame.is_alive() {
                    req.frame.failed(FailureReason::Stopped);
                }
            } else {
                idx += 1;
            }
        }
    }

    fn prune_dead_sessions(&mut self) {
        self.sessions.retain(|session| {
            !session.is_stopped()
                && session
                    .resource
                    .lock()
                    .is_ok_and(|g| g.as_ref().is_some_and(Resource::is_alive))
        });
    }

    fn take_actionable_for_output(
        &mut self,
        windows: &gwm_core::WindowArena,
        output_id: OutputId,
    ) -> Vec<PendingImageCaptureFrame> {
        let mut ready = Vec::new();
        let mut idx = 0;
        while idx < self.pending_frames.len() {
            if !self.pending_frames[idx].frame.is_alive()
                || !self.pending_frames[idx].buffer.is_alive()
            {
                let dead = self.pending_frames.swap_remove(idx);
                if dead.frame.is_alive() {
                    dead.frame.failed(FailureReason::Unknown);
                }
                continue;
            }
            if target_belongs_to_output(self.pending_frames[idx].session.target, windows, output_id)
                && self.is_frame_actionable(&self.pending_frames[idx])
            {
                ready.push(self.pending_frames.swap_remove(idx));
            } else {
                idx += 1;
            }
        }
        ready
    }

    fn take_all_actionable(&mut self) -> Vec<PendingImageCaptureFrame> {
        let mut ready = Vec::new();
        let mut idx = 0;
        while idx < self.pending_frames.len() {
            if !self.pending_frames[idx].frame.is_alive()
                || !self.pending_frames[idx].buffer.is_alive()
            {
                let dead = self.pending_frames.swap_remove(idx);
                if dead.frame.is_alive() {
                    dead.frame.failed(FailureReason::Unknown);
                }
                continue;
            }
            if self.is_frame_actionable(&self.pending_frames[idx]) {
                ready.push(self.pending_frames.swap_remove(idx));
            } else {
                idx += 1;
            }
        }
        ready
    }
}

fn target_belongs_to_output(
    target: CaptureSourceTarget,
    windows: &gwm_core::WindowArena,
    output_id: OutputId,
) -> bool {
    match target {
        CaptureSourceTarget::Output(id)
        | CaptureSourceTarget::Cursor {
            parent: CursorParentTarget::Output(id),
        } => id == output_id,
        CaptureSourceTarget::Toplevel(wid)
        | CaptureSourceTarget::Cursor {
            parent: CursorParentTarget::Toplevel(wid),
        } => windows
            .get(wid)
            .is_some_and(|record| record.output == output_id),
        CaptureSourceTarget::Invalid
        | CaptureSourceTarget::Cursor {
            parent: CursorParentTarget::Invalid,
        } => false,
    }
}

/// Resolves the live [`LogicalSize`] of a capture source target, or `None` if inactive/unmapped.
fn resolve_source_size(
    state: &CompositorState,
    target: CaptureSourceTarget,
) -> Option<LogicalSize> {
    match target {
        CaptureSourceTarget::Output(output_id) => {
            let record = state.core.topology.get(output_id)?;
            if record.presence != OutputPresence::Active {
                return None;
            }
            let size = record.spec.logical_bounds.size();
            (size.w > 0 && size.h > 0).then_some(size)
        }
        CaptureSourceTarget::Toplevel(window_id) => {
            let info = state.window_decoration_info(window_id)?;
            if info.minimized {
                return None;
            }
            let layout = SsdLayout::compute(info.outer_rect, info.has_ssd, info.mode);
            let w = layout.outer_rect.w;
            let h = layout.outer_rect.h;
            (w > 0 && h > 0).then_some(LogicalSize::new(w, h))
        }
        CaptureSourceTarget::Cursor { parent } => match parent {
            CursorParentTarget::Output(output_id) => {
                let active = state
                    .core
                    .topology
                    .get(output_id)
                    .is_some_and(|r| r.presence == OutputPresence::Active);
                active.then_some(LogicalSize::new(
                    DEFAULT_CURSOR_CAPTURE_SIZE,
                    DEFAULT_CURSOR_CAPTURE_SIZE,
                ))
            }
            CursorParentTarget::Toplevel(window_id) => {
                state.core.windows.get(window_id).map(|_| {
                    LogicalSize::new(DEFAULT_CURSOR_CAPTURE_SIZE, DEFAULT_CURSOR_CAPTURE_SIZE)
                })
            }
            CursorParentTarget::Invalid => None,
        },
        CaptureSourceTarget::Invalid => None,
    }
}

/// Emits the complete batch of buffer constraint events (`buffer_size`, `shm_format`s, optional
/// `dmabuf_device` + `dmabuf_format`s, and `done`) on `session`.
fn send_session_constraints(
    state: &CompositorState,
    session: &ExtImageCopyCaptureSessionV1,
    session_data: &CaptureSessionData,
    size: LogicalSize,
) {
    let (Ok(w), Ok(h)) = (u32::try_from(size.w), u32::try_from(size.h)) else {
        session_data.stop();
        return;
    };
    session_data.set_constraints_size(size);
    session.buffer_size(w, h);
    for fmt in ADVERTISED_SHM_FORMATS {
        session.shm_format(fmt);
    }
    if let Some(dmabuf_reg) = state.protocols.dmabuf_feedback {
        let dev_bytes = encode_dmabuf_device(dmabuf_reg.render_node().dev_id());
        session.dmabuf_device(dev_bytes);
        let mod_bytes = encode_dmabuf_modifiers(&[Modifier::Linear, Modifier::Invalid]);
        for fourcc in SUPPORTED_DMABUF_CAPTURE_FORMATS {
            session.dmabuf_format(fourcc as u32, mod_bytes.clone());
        }
    }
    session.done();
}

/// Resolves a managed [`WindowId`] from an `ext_foreign_toplevel_handle_v1` resource.
///
/// Supports both explicit [`WindowId`] attachment in [`ForeignToplevelHandle::user_data`] (or
/// direct resource data) and fallback matching by `(app_id, title)` against `state.core.windows`.
fn resolve_window_for_foreign_toplevel(
    state: &CompositorState,
    handle_res: &ExtForeignToplevelHandleV1,
) -> Option<WindowId> {
    if let Some(&wid) = handle_res.data::<WindowId>() {
        return state.core.windows.get(wid).map(|_| wid);
    }
    let handle = ForeignToplevelHandle::from_resource(handle_res)?;
    if handle.is_closed() {
        return None;
    }
    if let Some(&wid) = handle.user_data().get::<WindowId>()
        && state.core.windows.get(wid).is_some()
    {
        return Some(wid);
    }
    let want_app_id = handle.app_id();
    let want_title = handle.title();
    let exact_match = state.core.windows.iter().find_map(|(wid, rec)| {
        let app_matches = rec.app_id.as_deref().unwrap_or_default() == want_app_id;
        let title_matches = rec.title.as_deref().unwrap_or_default() == want_title;
        (app_matches && title_matches).then_some(wid)
    });
    if exact_match.is_some() {
        return exact_match;
    }
    if !want_app_id.is_empty() {
        return state.core.windows.iter().find_map(|(wid, rec)| {
            (rec.app_id.as_deref() == Some(want_app_id.as_str())).then_some(wid)
        });
    }
    None
}

/// Fulfills all actionable `ext-image-copy-capture-v1` frames belonging to `output_id`.
///
/// Fast-returns `0` with zero allocations when no frames are queued.
pub(crate) fn fulfill_output_captures(
    renderer: &mut GlesRenderer,
    state: &mut CompositorState,
    render_cache: &mut RenderCache,
    elements_buf: &mut Vec<GwmRenderElement>,
    output_id: OutputId,
) -> usize {
    if !state
        .protocols
        .image_copy_capture
        .has_actionable_pending_for(&state.core.windows, output_id)
    {
        return 0;
    }
    let ready = state
        .protocols
        .image_copy_capture
        .take_actionable_for_output(&state.core.windows, output_id);
    fulfill_frame_batch(renderer, state, render_cache, elements_buf, ready)
}

/// Fulfills all actionable `ext-image-copy-capture-v1` frames across every output and toplevel
/// (used by combined-canvas `backend/winit.rs`).
pub(crate) fn fulfill_all_pending_captures(
    renderer: &mut GlesRenderer,
    state: &mut CompositorState,
    render_cache: &mut RenderCache,
    elements_buf: &mut Vec<GwmRenderElement>,
) -> usize {
    if !state.protocols.image_copy_capture.has_actionable_pending() {
        return 0;
    }
    let ready = state.protocols.image_copy_capture.take_all_actionable();
    fulfill_frame_batch(renderer, state, render_cache, elements_buf, ready)
}

fn fulfill_frame_batch(
    renderer: &mut GlesRenderer,
    state: &mut CompositorState,
    render_cache: &mut RenderCache,
    elements_buf: &mut Vec<GwmRenderElement>,
    ready: Vec<PendingImageCaptureFrame>,
) -> usize {
    let count = ready.len();
    for req in ready {
        fulfill_single_frame(renderer, state, render_cache, elements_buf, &req);
    }
    count
}

#[allow(clippy::too_many_lines)]
fn fulfill_single_frame(
    renderer: &mut GlesRenderer,
    state: &mut CompositorState,
    render_cache: &mut RenderCache,
    elements_buf: &mut Vec<GwmRenderElement>,
    req: &PendingImageCaptureFrame,
) {
    if req.session.is_stopped() {
        req.frame.failed(FailureReason::Stopped);
        return;
    }

    if state.is_session_locked() {
        req.frame.failed(FailureReason::Unknown);
        return;
    }

    let Some(live_size) = resolve_source_size(state, req.session.target) else {
        req.session.stop();
        req.frame.failed(FailureReason::Stopped);
        return;
    };

    if live_size != req.size {
        if let Ok(guard) = req.session.resource.lock()
            && let Some(session_res) = guard.as_ref()
            && session_res.is_alive()
        {
            send_session_constraints(state, session_res, &req.session, live_size);
        }
        req.frame.failed(FailureReason::BufferConstraints);
        return;
    }

    let scale = Scale::from(1.0);
    let clear_color = match req.session.target {
        CaptureSourceTarget::Output(output_id) => {
            let Some(role) = state.core.topology.get(output_id).map(|r| r.spec.role) else {
                req.session.stop();
                req.frame.failed(FailureReason::Stopped);
                return;
            };
            if req.session.paint_cursors {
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
            Color32F::from(render::background_color_for_role(role))
        }
        CaptureSourceTarget::Toplevel(window_id) => {
            let Some(built_size) = render::build_window_capture_elements(
                renderer,
                state,
                render_cache,
                window_id,
                scale,
                elements_buf,
            ) else {
                req.session.stop();
                req.frame.failed(FailureReason::Stopped);
                return;
            };
            if built_size != req.size {
                if let Ok(guard) = req.session.resource.lock()
                    && let Some(session_res) = guard.as_ref()
                    && session_res.is_alive()
                {
                    send_session_constraints(state, session_res, &req.session, built_size);
                }
                req.frame.failed(FailureReason::BufferConstraints);
                return;
            }
            let preserve_alpha = match req.target_buffer {
                ValidatedTargetBuffer::Dmabuf { format } => {
                    matches!(format, Fourcc::Argb8888 | Fourcc::Abgr8888)
                }
                ValidatedTargetBuffer::Shm { format } => shm_format_has_alpha(format),
            };
            if preserve_alpha {
                Color32F::new(0.0, 0.0, 0.0, 0.0)
            } else {
                Color32F::new(0.0, 0.0, 0.0, 1.0)
            }
        }
        CaptureSourceTarget::Cursor { .. } => {
            elements_buf.clear();
            let elapsed: Duration = state.clock.now().into();
            let elapsed_ms = u32::try_from(elapsed.as_millis() & u128::from(u32::MAX)).unwrap_or(0);
            state.cursor.push_render_elements(
                renderer,
                Point::new(0.0, 0.0),
                scale,
                elapsed_ms,
                elements_buf,
            );
            Color32F::new(0.0, 0.0, 0.0, 0.0)
        }
        CaptureSourceTarget::Invalid => {
            req.session.stop();
            req.frame.failed(FailureReason::Stopped);
            return;
        }
    };

    let phys_size = Size::<i32, Physical>::from((req.size.w, req.size.h));
    let region = CaptureRegion {
        x: 0,
        y: 0,
        width: req.size.w,
        height: req.size.h,
    };

    let capture_res = match req.target_buffer {
        ValidatedTargetBuffer::Dmabuf { .. } => render_elements_into_dmabuf(
            renderer,
            &req.buffer,
            phys_size,
            clear_color,
            scale,
            elements_buf,
        ),
        ValidatedTargetBuffer::Shm { format } => render_elements_to_shm(
            renderer,
            elements_buf,
            phys_size,
            clear_color,
            scale,
            region,
            &req.buffer,
            format,
            &mut state.protocols.image_copy_capture.row_scratch,
        ),
    };

    match capture_res {
        Ok(()) => {
            let capture_time = Duration::from(state.clock.now());
            let (tv_sec_hi, tv_sec_lo, tv_nsec) = split_timestamp(capture_time);
            let current_gen = state
                .protocols
                .image_copy_capture
                .source_gen(req.session.target);
            req.session
                .first_frame_completed
                .store(true, Ordering::Release);
            req.session
                .last_captured_gen
                .store(current_gen, Ordering::Release);

            req.frame.transform(wl_output::Transform::Normal);
            req.frame.damage(0, 0, req.size.w, req.size.h);
            req.frame.presentation_time(tv_sec_hi, tv_sec_lo, tv_nsec);
            req.frame.ready();
            trace!(
                target = ?req.session.target,
                buffer = ?req.target_buffer,
                size = ?req.size,
                "completed ext-image-copy-capture-v1 frame"
            );
        }
        Err(err) => {
            warn!(
                target = ?req.session.target,
                err, "ext-image-copy-capture-v1 frame capture failed"
            );
            req.frame.failed(FailureReason::Unknown);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_elements_to_shm(
    renderer: &mut GlesRenderer,
    elements: &[GwmRenderElement],
    phys_size: Size<i32, Physical>,
    clear_color: Color32F,
    scale: Scale<f64>,
    region: CaptureRegion,
    buffer: &WlBuffer,
    format: wl_shm::Format,
    row_scratch: &mut Vec<u8>,
) -> Result<(), &'static str> {
    let buffer_size = Size::<i32, BufferCoord>::from((region.width, region.height));
    let mut offscreen: GlesTexture = renderer
        .create_buffer(Fourcc::Abgr8888, buffer_size)
        .map_err(|_| "failed allocating offscreen texture for ext-image-copy-capture")?;
    let mut target = renderer
        .bind(&mut offscreen)
        .map_err(|_| "failed binding offscreen texture for ext-image-copy-capture")?;
    let full_damage = [Rectangle::from_size(phys_size)];

    {
        let mut frame = renderer
            .render(&mut target, phys_size, Transform::Normal)
            .map_err(|_| "failed starting offscreen GLES frame")?;
        frame
            .clear(clear_color, &full_damage)
            .map_err(|_| "failed clearing offscreen GLES frame")?;
        let _ = draw_render_elements(&mut frame, scale, elements, &full_damage)
            .map_err(|_| "failed drawing elements into offscreen GLES frame")?;
        let sync = frame
            .finish()
            .map_err(|_| "failed finishing offscreen GLES frame")?;
        let _ = renderer.wait(&sync);
    }

    readback_target_region_to_shm(renderer, &target, region, buffer, format, row_scratch)
}

/// Validates a client buffer attached to `ext_image_copy_capture_frame_v1` against `size`.
fn validate_attached_buffer(
    state: &CompositorState,
    buffer: &WlBuffer,
    size: LogicalSize,
) -> Result<ValidatedTargetBuffer, &'static str> {
    let region = CaptureRegion {
        x: 0,
        y: 0,
        width: size.w,
        height: size.h,
    };
    if let Ok(dmabuf) = get_dmabuf(buffer) {
        if state.protocols.dmabuf_feedback.is_none() {
            return Err("dmabuf capture unavailable");
        }
        let format = dmabuf.format().code;
        validate_dmabuf_buffer(dmabuf.size(), format, region)
            .map_err(|_| "dmabuf buffer violates session constraints")?;
        return Ok(ValidatedTargetBuffer::Dmabuf { format });
    }

    let mut shm_format_out: Option<wl_shm::Format> = None;
    let res = shm::with_buffer_contents_mut(buffer, |_, pool_len, spec| {
        if !is_supported_shm_capture_format(spec.format) {
            return Err("unsupported wl_shm capture format");
        }
        validate_shm_buffer(spec, pool_len, region, spec.format)
            .map_err(|_| "wl_shm buffer violates session constraints")?;
        shm_format_out = Some(spec.format);
        Ok(())
    });

    match res {
        Ok(Ok(())) => shm_format_out
            .map(|format| ValidatedTargetBuffer::Shm { format })
            .ok_or("missing validated wl_shm format"),
        Ok(Err(msg)) => Err(msg),
        Err(_) => Err("buffer is neither a valid dmabuf nor a writable wl_shm buffer"),
    }
}

// ---------------------------------------------------------------------------
// Wayland GlobalDispatch & Dispatch implementations
// ---------------------------------------------------------------------------

impl GlobalDispatch<ExtOutputImageCaptureSourceManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtOutputImageCaptureSourceManagerV1>,
        (): &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, (): &()) -> bool {
        crate::protocols::security::client_allows_privileged_global(&client)
    }
}

impl Dispatch<ExtOutputImageCaptureSourceManagerV1, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ExtOutputImageCaptureSourceManagerV1,
        request: ext_output_image_capture_source_manager_v1::Request,
        (): &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_output_image_capture_source_manager_v1::Request::CreateSource {
            source,
            output,
        } = request
        {
            let target = Output::from_resource(&output)
                .and_then(|out| Self::output_id_of(&out))
                .map_or(CaptureSourceTarget::Invalid, CaptureSourceTarget::Output);
            data_init.init(source, CaptureSourceData { target });
        }
    }
}

impl GlobalDispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtForeignToplevelImageCaptureSourceManagerV1>,
        (): &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, (): &()) -> bool {
        crate::protocols::security::client_allows_privileged_global(&client)
    }
}

impl Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ExtForeignToplevelImageCaptureSourceManagerV1,
        request: ext_foreign_toplevel_image_capture_source_manager_v1::Request,
        (): &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_foreign_toplevel_image_capture_source_manager_v1::Request::CreateSource {
            source,
            toplevel_handle,
        } = request
        {
            let target = resolve_window_for_foreign_toplevel(state, &toplevel_handle)
                .map_or(CaptureSourceTarget::Invalid, CaptureSourceTarget::Toplevel);
            data_init.init(source, CaptureSourceData { target });
        }
    }
}

impl Dispatch<ExtImageCaptureSourceV1, CaptureSourceData> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ExtImageCaptureSourceV1,
        _request: ext_image_capture_source_v1::Request,
        _data: &CaptureSourceData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl GlobalDispatch<ExtImageCopyCaptureManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtImageCopyCaptureManagerV1>,
        (): &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, (): &()) -> bool {
        crate::protocols::security::client_allows_privileged_global(&client)
    }
}

impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtImageCopyCaptureManagerV1,
        request: ext_image_copy_capture_manager_v1::Request,
        (): &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_manager_v1::Request::CreateSession {
                session,
                source,
                options,
            } => {
                let WEnum::Value(parsed_options) = options else {
                    resource.post_error(
                        ext_image_copy_capture_manager_v1::Error::InvalidOption,
                        "invalid ext_image_copy_capture_manager_v1 options bitfield",
                    );
                    return;
                };
                let paint_cursors = parsed_options.contains(Options::PaintCursors);
                let target = source
                    .data::<CaptureSourceData>()
                    .map_or(CaptureSourceTarget::Invalid, |d| d.target);
                init_capture_session(state, session, target, paint_cursors, data_init);
            }
            ext_image_copy_capture_manager_v1::Request::CreatePointerCursorSession {
                session,
                source,
                pointer: _,
            } => {
                let parent = match source
                    .data::<CaptureSourceData>()
                    .map_or(CaptureSourceTarget::Invalid, |d| d.target)
                {
                    CaptureSourceTarget::Output(id) => CursorParentTarget::Output(id),
                    CaptureSourceTarget::Toplevel(wid) => CursorParentTarget::Toplevel(wid),
                    CaptureSourceTarget::Cursor { parent } => parent,
                    CaptureSourceTarget::Invalid => CursorParentTarget::Invalid,
                };
                let cursor_data = Arc::new(CursorSessionData {
                    parent,
                    capture_session_created: AtomicBool::new(false),
                    entered: AtomicBool::new(false),
                });
                let cursor_res = data_init.init(session, Arc::clone(&cursor_data));
                if let Some((px, py)) = cursor_position_in_parent(state, parent) {
                    cursor_data.entered.store(true, Ordering::Release);
                    cursor_res.enter();
                    cursor_res.position(px, py);
                    cursor_res.hotspot(0, 0);
                }
            }
            ext_image_copy_capture_manager_v1::Request::Destroy | _ => {}
        }
    }
}

#[allow(clippy::cast_possible_truncation)]
fn cursor_position_in_parent(
    state: &CompositorState,
    parent: CursorParentTarget,
) -> Option<(i32, i32)> {
    match parent {
        CursorParentTarget::Output(output_id) => {
            let bounds = state.core.topology.get(output_id)?.spec.logical_bounds;
            if !render::cursor_belongs_to_output(
                &state.core.topology,
                state.pointer_location,
                output_id,
            ) {
                return None;
            }
            let local_x = (state.pointer_location.x - f64::from(bounds.x)).round() as i32;
            let local_y = (state.pointer_location.y - f64::from(bounds.y)).round() as i32;
            Some((local_x, local_y))
        }
        CursorParentTarget::Toplevel(window_id) => {
            let info = state.window_decoration_info(window_id)?;
            let rect = info.outer_rect;
            let local_x = (state.pointer_location.x - f64::from(rect.x)).round() as i32;
            let local_y = (state.pointer_location.y - f64::from(rect.y)).round() as i32;
            (local_x >= 0 && local_y >= 0 && local_x < rect.w && local_y < rect.h)
                .then_some((local_x, local_y))
        }
        CursorParentTarget::Invalid => None,
    }
}

fn init_capture_session(
    state: &mut CompositorState,
    session_new: New<ExtImageCopyCaptureSessionV1>,
    target: CaptureSourceTarget,
    paint_cursors: bool,
    data_init: &mut DataInit<'_, CompositorState>,
) {
    let initial_size = resolve_source_size(state, target);
    let session_data = Arc::new(CaptureSessionData::new(target, paint_cursors, initial_size));
    let session_res = data_init.init(session_new, Arc::clone(&session_data));
    if let Ok(mut guard) = session_data.resource.lock() {
        *guard = Some(session_res.clone());
    }

    if let Some(size) = initial_size {
        send_session_constraints(state, &session_res, &session_data, size);
        state
            .protocols
            .image_copy_capture
            .sessions
            .push(session_data);
    } else {
        session_data.stop();
    }
}

impl Dispatch<ExtImageCopyCaptureCursorSessionV1, Arc<CursorSessionData>> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtImageCopyCaptureCursorSessionV1,
        request: ext_image_copy_capture_cursor_session_v1::Request,
        data: &Arc<CursorSessionData>,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_image_copy_capture_cursor_session_v1::Request::GetCaptureSession { session } =
            request
        {
            if data.capture_session_created.swap(true, Ordering::AcqRel) {
                resource.post_error(
                    ext_image_copy_capture_cursor_session_v1::Error::DuplicateSession,
                    "get_capture_session already called on this cursor session",
                );
                return;
            }
            init_capture_session(
                state,
                session,
                CaptureSourceTarget::Cursor {
                    parent: data.parent,
                },
                true,
                data_init,
            );
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, Arc<CaptureSessionData>> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtImageCopyCaptureSessionV1,
        request: ext_image_copy_capture_session_v1::Request,
        data: &Arc<CaptureSessionData>,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_session_v1::Request::CreateFrame { frame } => {
                if data.has_live_frame.swap(true, Ordering::AcqRel) {
                    resource.post_error(
                        ext_image_copy_capture_session_v1::Error::DuplicateFrame,
                        "create_frame sent before previous frame object was destroyed",
                    );
                    return;
                }
                data_init.init(
                    frame,
                    CaptureFrameData {
                        session: Arc::clone(data),
                        captured: AtomicBool::new(false),
                        state: Mutex::new(FrameMutableState {
                            buffer: None,
                            has_damage: false,
                        }),
                    },
                );
            }
            ext_image_copy_capture_session_v1::Request::Destroy => {
                state.protocols.image_copy_capture.prune_dead_sessions();
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ExtImageCopyCaptureSessionV1,
        _data: &Arc<CaptureSessionData>,
    ) {
        state.protocols.image_copy_capture.prune_dead_sessions();
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, CaptureFrameData> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtImageCopyCaptureFrameV1,
        request: ext_image_copy_capture_frame_v1::Request,
        data: &CaptureFrameData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_frame_v1::Request::AttachBuffer { buffer } => {
                if data.captured.load(Ordering::Acquire) {
                    resource.post_error(
                        ext_image_copy_capture_frame_v1::Error::AlreadyCaptured,
                        "attach_buffer sent after capture",
                    );
                    return;
                }
                if let Ok(mut guard) = data.state.lock() {
                    guard.buffer = Some(buffer);
                }
            }
            ext_image_copy_capture_frame_v1::Request::DamageBuffer {
                x,
                y,
                width,
                height,
            } => {
                if data.captured.load(Ordering::Acquire) {
                    resource.post_error(
                        ext_image_copy_capture_frame_v1::Error::AlreadyCaptured,
                        "damage_buffer sent after capture",
                    );
                    return;
                }
                if !is_valid_buffer_damage(x, y, width, height) {
                    resource.post_error(
                        ext_image_copy_capture_frame_v1::Error::InvalidBufferDamage,
                        "invalid negative or non-positive buffer damage coordinates",
                    );
                    return;
                }
                if let Ok(mut guard) = data.state.lock() {
                    guard.has_damage = true;
                }
            }
            ext_image_copy_capture_frame_v1::Request::Capture => {
                if data.captured.swap(true, Ordering::AcqRel) {
                    resource.post_error(
                        ext_image_copy_capture_frame_v1::Error::AlreadyCaptured,
                        "capture already sent on this frame",
                    );
                    return;
                }
                let attached = data.state.lock().ok().and_then(|mut g| g.buffer.take());
                let Some(buffer) = attached else {
                    resource.post_error(
                        ext_image_copy_capture_frame_v1::Error::NoBuffer,
                        "capture sent without attach_buffer",
                    );
                    return;
                };
                enqueue_capture_frame(state, resource, &data.session, buffer);
            }
            ext_image_copy_capture_frame_v1::Request::Destroy => {
                data.session.has_live_frame.store(false, Ordering::Release);
                state.protocols.image_copy_capture.remove_frame(resource);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ExtImageCopyCaptureFrameV1,
        data: &CaptureFrameData,
    ) {
        data.session.has_live_frame.store(false, Ordering::Release);
        state.protocols.image_copy_capture.remove_frame(resource);
    }
}

fn enqueue_capture_frame(
    state: &mut CompositorState,
    frame: &ExtImageCopyCaptureFrameV1,
    session: &Arc<CaptureSessionData>,
    buffer: WlBuffer,
) {
    if session.is_stopped() {
        frame.failed(FailureReason::Stopped);
        return;
    }

    let Some(live_size) = resolve_source_size(state, session.target) else {
        session.stop();
        frame.failed(FailureReason::Stopped);
        return;
    };

    if session.current_constraints_size() != Some(live_size) {
        if let Ok(guard) = session.resource.lock()
            && let Some(session_res) = guard.as_ref()
            && session_res.is_alive()
        {
            send_session_constraints(state, session_res, session, live_size);
        }
        frame.failed(FailureReason::BufferConstraints);
        return;
    }

    let target_buffer = match validate_attached_buffer(state, &buffer, live_size) {
        Ok(valid) => valid,
        Err(reason) => {
            debug!(
                target = ?session.target,
                reason,
                "failing ext-image-copy-capture frame due to buffer constraints mismatch"
            );
            frame.failed(FailureReason::BufferConstraints);
            return;
        }
    };

    let req = PendingImageCaptureFrame {
        frame: frame.clone(),
        session: Arc::clone(session),
        buffer,
        target_buffer,
        size: live_size,
    };
    let should_schedule = state.protocols.image_copy_capture.is_frame_actionable(&req);
    let wake_output = match session.target {
        CaptureSourceTarget::Output(id)
        | CaptureSourceTarget::Cursor {
            parent: CursorParentTarget::Output(id),
        } => Some(id),
        CaptureSourceTarget::Toplevel(wid)
        | CaptureSourceTarget::Cursor {
            parent: CursorParentTarget::Toplevel(wid),
        } => state.core.windows.get(wid).map(|rec| rec.output),
        CaptureSourceTarget::Invalid
        | CaptureSourceTarget::Cursor {
            parent: CursorParentTarget::Invalid,
        } => None,
    };

    state.protocols.image_copy_capture.pending_frames.push(req);

    if should_schedule && let Some(output_id) = wake_output {
        state.mark_output_dirty(output_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dmabuf_device_and_modifier_arrays_encode_exact_native_endian_bytes() {
        let dev_id: u64 = (226_u64 << 8) | 128_u64;
        let dev_bytes = encode_dmabuf_device(dev_id);
        assert_eq!(dev_bytes.len(), 8);
        assert_eq!(
            u64::from_ne_bytes(dev_bytes.try_into().unwrap_or([0; 8])),
            dev_id
        );

        let mods = [Modifier::Linear, Modifier::Invalid];
        let encoded = encode_dmabuf_modifiers(&mods);
        assert_eq!(encoded.len(), 16);
        let first = u64::from_ne_bytes(encoded[0..8].try_into().unwrap_or([0; 8]));
        let second = u64::from_ne_bytes(encoded[8..16].try_into().unwrap_or([0; 8]));
        assert_eq!(first, u64::from(Modifier::Linear));
        assert_eq!(second, u64::from(Modifier::Invalid));
    }

    #[test]
    fn buffer_damage_and_format_predicates_enforce_protocol_invariants() {
        assert!(is_valid_buffer_damage(0, 0, 1, 1));
        assert!(is_valid_buffer_damage(10, 20, 2560, 1440));
        assert!(!is_valid_buffer_damage(-1, 0, 10, 10));
        assert!(!is_valid_buffer_damage(0, -1, 10, 10));
        assert!(!is_valid_buffer_damage(0, 0, 0, 10));
        assert!(!is_valid_buffer_damage(0, 0, 10, 0));
        assert!(!is_valid_buffer_damage(0, 0, -5, 10));

        for fmt in ADVERTISED_SHM_FORMATS {
            assert!(is_supported_shm_capture_format(fmt));
        }
        assert!(!is_supported_shm_capture_format(wl_shm::Format::Rgb565));
        assert!(shm_format_has_alpha(wl_shm::Format::Argb8888));
        assert!(shm_format_has_alpha(wl_shm::Format::Abgr8888));
        assert!(!shm_format_has_alpha(wl_shm::Format::Xrgb8888));
        assert!(!shm_format_has_alpha(wl_shm::Format::Xbgr8888));
    }
}
