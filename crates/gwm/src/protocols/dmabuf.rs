//! `zwp_linux_dmabuf_v1` (DMA-BUF feedback v4/v5) protocol initialization and handler.
//!
//! Advertises the workstation's NVIDIA render node (`/dev/dri/renderD128`, derived from
//! `/dev/dri/card1`) and the active `GlesRenderer`'s supported `(Fourcc, Modifier)` pairs via
//! [`DmabufFeedbackBuilder`] so GPU clients allocate zero-copy VRAM buffers directly.
//!
//! To uphold `ARCHITECTURE.md`'s split-borrow discipline (no `Rc<RefCell<...>>` webs and no
//! hardware renderer leaked into `CompositorState`), [`DmabufHandler::dmabuf_imported`] enqueues
//! incoming client imports into [`DmabufImportQueue`]. The active backend drains that queue
//! synchronously against its `GlesRenderer` right after `Display::dispatch_clients()` and before
//! rendering or flushing clients.

use std::io;

use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::{Buffer as AllocatorBuffer, Format};
use smithay::backend::drm::{DrmNode, NodeType};
use smithay::backend::renderer::ImportDma;
use smithay::wayland::dmabuf::{
    DmabufFeedback, DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier,
};
use tracing::{debug, info, warn};

use crate::state::CompositorState;

/// Registered `zwp_linux_dmabuf_v1` v4/v5 feedback global bound to the GPU's render node.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DmabufFeedbackRegistration {
    global: DmabufGlobal,
    render_node: DrmNode,
}

impl DmabufFeedbackRegistration {
    /// Returns the registered Smithay [`DmabufGlobal`] handle.
    pub(crate) const fn global(&self) -> DmabufGlobal {
        self.global
    }

    /// Returns the DRM render node (e.g. `/dev/dri/renderD128`) advertised as `main_device`.
    pub(crate) const fn render_node(&self) -> DrmNode {
        self.render_node
    }
}

/// Client DMA-BUF buffer import queued during `Display::dispatch_clients` for immediate
/// validation against the active [`ImportDma`] renderer.
#[derive(Debug)]
struct PendingDmabufImport {
    dmabuf: Dmabuf,
    notifier: ImportNotifier,
}

/// Split-borrow-friendly queue bridging [`DmabufHandler::dmabuf_imported`] to the backend's
/// `GlesRenderer` without `Rc<RefCell<...>>`.
#[derive(Debug, Default)]
pub(crate) struct DmabufImportQueue {
    pending: Vec<PendingDmabufImport>,
}

impl DmabufImportQueue {
    /// Queues a client DMA-BUF import to be validated by the active renderer after dispatch.
    pub(crate) fn push(&mut self, dmabuf: Dmabuf, notifier: ImportNotifier) {
        self.pending.push(PendingDmabufImport { dmabuf, notifier });
    }

    /// Validates every queued client DMA-BUF against `renderer` via [`ImportDma::import_dmabuf`]
    /// and resolves each [`ImportNotifier`] (`successful` or `failed`).
    ///
    /// Returns the number of queued imports processed.
    pub(crate) fn drain_with_renderer<R: ImportDma>(&mut self, renderer: &mut R) -> usize {
        let mut processed = 0;
        for entry in self.pending.drain(..) {
            processed += 1;
            match renderer.import_dmabuf(&entry.dmabuf, None) {
                Ok(_texture) => {
                    if let Err(err) = entry.notifier.successful::<CompositorState>() {
                        debug!(
                            ?err,
                            "dmabuf client disconnected before import confirmation"
                        );
                    }
                }
                Err(err) => {
                    warn!(
                        ?err,
                        format = ?entry.dmabuf.format(),
                        size = ?entry.dmabuf.size(),
                        "failed to import client dmabuf into renderer"
                    );
                    entry.notifier.failed();
                }
            }
        }
        processed
    }
}

impl Drop for DmabufImportQueue {
    fn drop(&mut self) {
        // Resolve any undrained notifiers on shutdown so Smithay's drop guard never logs a warning.
        for entry in self.pending.drain(..) {
            entry.notifier.failed();
        }
    }
}

/// Resolves the `NodeType::Render` node (e.g. `/dev/dri/renderD128`) corresponding to `drm_node`
/// (e.g. `/dev/dri/card1`), falling back to `drm_node` if no separate render node exists.
pub(crate) fn resolve_render_node(drm_node: DrmNode) -> DrmNode {
    if drm_node.ty() == NodeType::Render {
        return drm_node;
    }

    match drm_node.node_with_type(NodeType::Render) {
        Some(Ok(render_node)) => render_node,
        Some(Err(err)) => {
            warn!(
                ?err,
                primary = ?drm_node.dev_path(),
                "failed to resolve DRM render node; falling back to primary node for dmabuf feedback"
            );
            drm_node
        }
        None => {
            warn!(
                primary = ?drm_node.dev_path(),
                "DRM device exposes no render node; falling back to primary node for dmabuf feedback"
            );
            drm_node
        }
    }
}

/// Builds a v4/v5 [`DmabufFeedback`] targeting `render_node` and registers (or updates) the
/// `zwp_linux_dmabuf_v1` global on `state`.
///
/// Clients binding version 4+ receive the sealed format table and `main_device` feedback
/// pointing at `/dev/dri/renderD128`; legacy v3 clients automatically receive the main tranche's
/// `(Fourcc, Modifier)` pairs.
pub(crate) fn init_dmabuf_feedback(
    state: &mut CompositorState,
    drm_node: DrmNode,
    formats: impl IntoIterator<Item = Format>,
) -> Result<DmabufFeedbackRegistration, io::Error> {
    let render_node = resolve_render_node(drm_node);
    let format_list: Vec<Format> = formats.into_iter().collect();
    let format_count = format_list.len();
    if format_count == 0 {
        warn!(
            render_node = ?render_node.dev_path(),
            "initializing dmabuf feedback with zero renderer formats"
        );
    }

    let default_feedback = build_default_feedback(render_node, format_list)?;

    if let Some(existing) = state.protocols.dmabuf_feedback.as_mut() {
        state
            .protocols
            .dmabuf
            .set_default_feedback(&existing.global, &default_feedback);
        existing.render_node = render_node;
        info!(
            render_node = ?render_node.dev_path(),
            dev_id = render_node.dev_id(),
            format_count,
            "updated zwp_linux_dmabuf_v1 default feedback"
        );
        return Ok(*existing);
    }

    let global = state
        .protocols
        .dmabuf
        .create_global_with_default_feedback::<CompositorState>(
            &state.display_handle,
            &default_feedback,
        );
    let registration = DmabufFeedbackRegistration {
        global,
        render_node,
    };
    state.protocols.dmabuf_feedback = Some(registration);

    info!(
        render_node = ?render_node.dev_path(),
        dev_id = render_node.dev_id(),
        format_count,
        "initialized zwp_linux_dmabuf_v1 v4/v5 feedback"
    );
    Ok(registration)
}

/// Drains all pending client DMA-BUF imports queued during `Display::dispatch_clients` against
/// the active `renderer` (typically `GlesRenderer` in `backend/udev.rs`).
pub(crate) fn drain_pending_imports<R: ImportDma>(
    state: &mut CompositorState,
    renderer: &mut R,
) -> usize {
    state.protocols.dmabuf_imports.drain_with_renderer(renderer)
}

/// Constructs a [`DmabufFeedback`] sealed format table targeting `render_node.dev_id()`.
fn build_default_feedback(
    render_node: DrmNode,
    formats: impl IntoIterator<Item = Format>,
) -> Result<DmabufFeedback, io::Error> {
    DmabufFeedbackBuilder::new(render_node.dev_id(), formats).build()
}

impl DmabufHandler for CompositorState {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.protocols.dmabuf
    }

    fn dmabuf_imported(&mut self, global: &DmabufGlobal, dmabuf: Dmabuf, notifier: ImportNotifier) {
        if self
            .protocols
            .dmabuf_feedback
            .as_ref()
            .is_some_and(|reg| reg.global() == *global)
        {
            self.protocols.dmabuf_imports.push(dmabuf, notifier);
        } else {
            warn!(
                ?global,
                "rejecting dmabuf import for inactive dmabuf global"
            );
            notifier.failed();
        }
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used))]
mod tests {
    use smithay::backend::allocator::{Fourcc, Modifier};

    use super::*;

    #[test]
    fn dmabuf_feedback_builder_seals_standard_formats() {
        let formats = [
            Format {
                code: Fourcc::Argb8888,
                modifier: Modifier::Linear,
            },
            Format {
                code: Fourcc::Xrgb8888,
                modifier: Modifier::Linear,
            },
            Format {
                code: Fourcc::Argb8888,
                modifier: Modifier::Invalid,
            },
        ];

        // Synthetic Linux dev_t for major 226, minor 128 (/dev/dri/renderD128) without
        // depending on host /dev/dri nodes or a direct `libc` crate dependency.
        let dev_id = (226_u64 << 8) | 128_u64;
        let feedback = DmabufFeedbackBuilder::new(dev_id, formats).build();
        assert!(feedback.is_ok());
    }

    #[test]
    fn empty_import_queue_drains_zero() {
        let queue = DmabufImportQueue::default();
        assert!(queue.pending.is_empty());
    }
}
