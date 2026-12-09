//! `linux-drm-syncobj-v1` explicit synchronization protocol support for NVIDIA DRM/KMS.
//!
//! Explicit synchronization eliminates GPU read-before-write flicker and premature buffer reuse
//! races between Wayland/XWayland GPU clients and the compositor:
//!
//! 1. **Acquire fence (pre-commit blocker):**
//!    [`attach_surface_commit_hook`] registers [`pre_commit_hook`] on every `WlSurface` from
//!    `CompositorHandler::new_surface`. On each `wl_surface::commit`, before Smithay's transaction
//!    applies pending state into current state, [`pre_commit_hook`] checks
//!    [`DrmSyncobjCachedState::pending`] for an unsignaled acquire [`DrmSyncPoint`]. When found,
//!    it attaches a [`DrmSyncPointBlocker`](smithay::wayland::drm_syncobj::DrmSyncPointBlocker)
//!    via [`compositor::add_blocker`] and enqueues its paired [`DrmSyncPointSource`] in
//!    [`PendingSyncBlockerQueue`]. Immediately after `Display::dispatch_clients()`, `backend/udev.rs`
//!    calls [`register_pending_blockers`] to arm each `eventfd` source on `calloop`; once NVIDIA's
//!    GPU signals the timeline point, the callback invokes
//!    [`CompositorClientState::blocker_cleared`](smithay::wayland::compositor::CompositorClientState::blocker_cleared)
//!    so the surface commit applies and triggers a redraw with zero texture-sampling race.
//!
//! 2. **Release fence (post-vblank buffer retention):**
//!    Smithay's `on_commit_buffer_handler` moves the committed acquire/release [`DrmSyncPoint`]s
//!    into its reference-counted [`WaylandBuffer`], whose `Drop` implementation signals both
//!    `wl_buffer::release` and `release_point.signal()`. Because Phase 3 composites via GLES
//!    (`FrameFlags::empty()`), `DrmCompositor` only retains the primary swapchain buffer on its
//!    own. Passing [`RetainedFrameBuffers`] as the `DrmCompositor` `user_data` payload keeps every
//!    sampled client [`WaylandBuffer`] alive until `DrmCompositor::frame_submitted()` returns on
//!    `DrmEvent::VBlank`, then [`RetainedFrameBuffers::clear`] drops them (signaling release
//!    timelines accurately while preserving the backing `Vec` capacity for zero-allocation reuse at
//!    240 Hz).

use smithay::backend::drm::DrmDeviceFd;
use smithay::backend::renderer::Renderer;
use smithay::backend::renderer::element::{RenderElement, UnderlyingStorage};
use smithay::backend::renderer::sync::Fence;
use smithay::backend::renderer::utils::Buffer as WaylandBuffer;
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DisplayHandle, Resource, Weak};
use smithay::utils::DevPath;
use smithay::wayland::compositor::{self, BufferAssignment, CompositorHandler, SurfaceAttributes};
use smithay::wayland::dmabuf::get_dmabuf;
use smithay::wayland::drm_syncobj::{
    DrmSyncPoint, DrmSyncPointSource, DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState,
    supports_syncobj_eventfd,
};
use tracing::{debug, error, info, trace, warn};

use crate::render::GwmRenderElement;
use crate::state::CompositorState;

/// A [`DrmSyncPointSource`] paired with the committing Wayland client/surface, awaiting
/// registration on the backend's `calloop` event loop.
#[derive(Debug)]
pub(crate) struct PendingSyncBlocker {
    client: Client,
    surface: Weak<WlSurface>,
    source: DrmSyncPointSource,
}

/// Split-borrow-friendly queue of acquire-fence `eventfd` sources created during
/// `Display::dispatch_clients()` and registered into `calloop` immediately afterward.
#[derive(Debug, Default)]
pub(crate) struct PendingSyncBlockerQueue {
    pending: Vec<PendingSyncBlocker>,
}

impl PendingSyncBlockerQueue {
    /// Enqueues a newly created syncobj blocker source for registration into `calloop`.
    pub(crate) fn push(&mut self, blocker: PendingSyncBlocker) {
        self.pending.push(blocker);
    }

    /// Drains all queued blocker sources in FIFO order.
    pub(crate) fn drain(&mut self) -> std::vec::Drain<'_, PendingSyncBlocker> {
        self.pending.drain(..)
    }
}

/// Retains client [`WaylandBuffer`] references sampled during a composited DRM frame until the
/// matching page flip completes (`DrmEvent::VBlank` -> `DrmCompositor::frame_submitted()`).
///
/// Designed to be passed as the `DrmCompositor` `user_data` type `U` and recycled across frames
/// via [`Self::clear`] + [`Self::refill_from_elements`] for zero steady-state allocations at
/// 240 Hz.
#[derive(Debug, Default)]
pub(crate) struct RetainedFrameBuffers {
    buffers: Vec<WaylandBuffer>,
}

impl RetainedFrameBuffers {
    /// Replaces the retained set with every Wayland client buffer referenced by `elements`,
    /// including surfaces wrapped in GLES color-transform (HDR10/scRGB) or window-animation
    /// elements whose [`RenderElement::underlying_storage`] intentionally returns `None`.
    pub(crate) fn refill_from_gwm_elements(
        &mut self,
        renderer: &mut smithay::backend::renderer::gles::GlesRenderer,
        elements: &[GwmRenderElement],
    ) {
        self.buffers.clear();
        self.extend_from_gwm_elements(renderer, elements);
    }

    /// Appends every Wayland client buffer referenced by `elements` (including shader-wrapped
    /// HDR/rounded/animated elements) into the retained set.
    pub(crate) fn extend_from_gwm_elements(
        &mut self,
        renderer: &mut smithay::backend::renderer::gles::GlesRenderer,
        elements: &[GwmRenderElement],
    ) {
        for element in elements {
            if let Some(buffer) = element.retained_wayland_buffer(renderer) {
                self.buffers.push(buffer);
            }
        }
    }

    /// Replaces the retained set with every Wayland client buffer referenced by `elements`.
    #[allow(dead_code)]
    pub(crate) fn refill_from_elements<R, E>(&mut self, renderer: &mut R, elements: &[E])
    where
        R: Renderer,
        E: RenderElement<R>,
    {
        self.buffers.clear();
        self.extend_from_elements(renderer, elements);
    }

    /// Appends every Wayland client buffer referenced by `elements` into the retained set.
    #[allow(dead_code)]
    pub(crate) fn extend_from_elements<R, E>(&mut self, renderer: &mut R, elements: &[E])
    where
        R: Renderer,
        E: RenderElement<R>,
    {
        for element in elements {
            if let Some(UnderlyingStorage::Wayland(buffer)) = element.underlying_storage(renderer) {
                self.buffers.push(buffer.clone());
            }
        }
    }

    /// Drops all retained [`WaylandBuffer`] references (allowing Smithay to signal
    /// `linux-drm-syncobj-v1` release points and `wl_buffer::release` once no surface holds them)
    /// while keeping the allocated `Vec` capacity for reuse on the next frame.
    pub(crate) fn clear(&mut self) {
        self.buffers.clear();
    }
}

/// Probes `import_device` (e.g. `drm_device.device_fd()` for `/dev/dri/card1`) for
/// `DRM_IOCTL_SYNCOBJ_EVENTFD` support and registers `wp_linux_drm_syncobj_manager_v1` on `state`
/// when supported.
///
/// Returns `true` if `linux-drm-syncobj-v1` is active, or `false` if the kernel/driver does not
/// support syncobj eventfd signaling.
pub(crate) fn init_drm_syncobj(state: &mut CompositorState, import_device: &DrmDeviceFd) -> bool {
    if !supports_syncobj_eventfd(import_device) {
        warn!(
            device = ?import_device.dev_path(),
            "DRM device does not support syncobj_eventfd; linux-drm-syncobj-v1 disabled"
        );
        return false;
    }

    if let Some(existing) = state.protocols.drm_syncobj.as_mut() {
        existing.update_device(import_device.clone());
        info!(
            device = ?import_device.dev_path(),
            "updated linux-drm-syncobj-v1 import device"
        );
        return true;
    }

    let syncobj_state =
        DrmSyncobjState::new::<CompositorState>(&state.display_handle, import_device.clone());
    state.protocols.drm_syncobj = Some(syncobj_state);
    info!(
        device = ?import_device.dev_path(),
        "initialized linux-drm-syncobj-v1 explicit sync"
    );
    true
}

/// Registers the explicit-sync acquire-fence pre-commit hook on a newly created [`WlSurface`].
///
/// Must be called from `CompositorHandler::new_surface` so blockers are attached to the surface's
/// pending transaction *before* Smithay finalizes and applies `wl_surface::commit`.
pub(crate) fn attach_surface_commit_hook(surface: &WlSurface) {
    compositor::add_pre_commit_hook::<CompositorState, _>(surface, pre_commit_hook);
}

/// Pre-commit hook that inspects `DrmSyncobjCachedState` for an unsignaled acquire fence and
/// attaches a `DrmSyncPointBlocker` to delay transaction application until NVIDIA's GPU signals.
pub(crate) fn pre_commit_hook(
    state: &mut CompositorState,
    _dh: &DisplayHandle,
    surface: &WlSurface,
) {
    // Fast path for nested backends or drivers without syncobj_eventfd: avoid locking surface state.
    if state.protocols.drm_syncobj.is_none() {
        return;
    }

    let Some(acquire_point) = pending_acquire_point(surface) else {
        return;
    };

    if acquire_point.is_signaled() {
        trace!("drm_syncobj acquire point already signaled; committing immediately");
        return;
    }

    let Some(client) = surface.client() else {
        debug!("ignoring drm_syncobj acquire point for disconnected client surface");
        return;
    };

    match acquire_point.generate_blocker() {
        Ok((blocker, source)) => {
            compositor::add_blocker(surface, blocker);
            state.protocols.syncobj_blockers.push(PendingSyncBlocker {
                client,
                surface: surface.downgrade(),
                source,
            });
            trace!("attached DrmSyncPointBlocker awaiting GPU acquire fence");
        }
        Err(err) => {
            warn!(
                ?err,
                "failed to create DrmSyncPointBlocker; committing surface without acquire barrier"
            );
        }
    }
}

/// Registers every queued [`PendingSyncBlocker`] onto `loop_handle` so `calloop` wakes when the
/// kernel signals each syncobj `eventfd`, unblocks the client's pending surface transaction via
/// `CompositorClientState::blocker_cleared`, and invokes `on_cleared` to schedule a redraw.
///
/// Returns the number of blocker sources successfully inserted into `calloop`.
pub(crate) fn register_pending_blockers<Data, GetState, OnCleared>(
    state: &mut CompositorState,
    loop_handle: &LoopHandle<'static, Data>,
    get_state: GetState,
    on_cleared: OnCleared,
) -> usize
where
    Data: 'static,
    GetState: Fn(&mut Data) -> &mut CompositorState + Clone + 'static,
    OnCleared: Fn(&mut Data, Option<&WlSurface>) + Clone + 'static,
{
    let mut registered = 0;
    for pending in state.protocols.syncobj_blockers.drain() {
        let get_state = get_state.clone();
        let on_cleared = on_cleared.clone();
        let client = pending.client;
        let weak_surface = pending.surface;

        match loop_handle.insert_source(pending.source, move |(), (), data| {
            let compositor_state = get_state(data);
            let dh = compositor_state.display_handle.clone();
            let client_state =
                CompositorHandler::client_compositor_state(compositor_state, &client);
            client_state.blocker_cleared(compositor_state, &dh);

            let surface = weak_surface.upgrade().ok();
            on_cleared(data, surface.as_ref());
            Ok(())
        }) {
            Ok(_token) => {
                registered += 1;
            }
            Err(err) => {
                error!(
                    ?err,
                    "failed to register DrmSyncPointSource in calloop; surface commit may stall"
                );
            }
        }
    }
    registered
}

/// Extracts the pending acquire [`DrmSyncPoint`] for a valid explicit-sync DMA-BUF commit without
/// mutating cached state (so Smithay's own validation hook and `on_commit_buffer_handler` observe
/// the complete pending/current state).
fn pending_acquire_point(surface: &WlSurface) -> Option<DrmSyncPoint> {
    compositor::with_states(surface, |states| {
        let mut attrs_guard = states.cached_state.get::<SurfaceAttributes>();
        let has_new_dmabuf = matches!(
            attrs_guard.pending().buffer.as_ref(),
            Some(BufferAssignment::NewBuffer(buffer)) if get_dmabuf(buffer).is_ok()
        );
        if !has_new_dmabuf {
            return None;
        }

        let mut sync_guard = states.cached_state.get::<DrmSyncobjCachedState>();
        let pending = sync_guard.pending();
        pending.release_point.as_ref()?;
        pending.acquire_point.clone()
    })
}

impl DrmSyncobjHandler for CompositorState {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.protocols.drm_syncobj.as_mut()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retained_frame_buffers_clear_preserves_capacity() {
        let mut retained = RetainedFrameBuffers {
            buffers: Vec::with_capacity(8),
        };
        assert!(retained.buffers.is_empty());
        assert!(retained.buffers.capacity() >= 8);
        retained.clear();
        assert!(retained.buffers.is_empty());
        assert!(retained.buffers.capacity() >= 8);
    }

    #[test]
    fn pending_blocker_queue_starts_empty() {
        let mut queue = PendingSyncBlockerQueue::default();
        assert_eq!(queue.drain().count(), 0);
    }
}
