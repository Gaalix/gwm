//! `wp-tearing-control-v1` protocol handler (`Milestone 4B.1`).
//!
//! Tracks per-`WlSurface` double-buffered presentation hints (`Vsync` vs `Async`, default `Vsync`)
//! so `backend/udev.rs` can engage asynchronous page flips strictly for fullscreen gaming surfaces
//! on `DP-1` that explicitly opt in, while keeping desktop presentation tear-free.

use std::sync::atomic::{AtomicBool, Ordering};

use smithay::reexports::wayland_protocols::wp::tearing_control::v1::server::{
    wp_tearing_control_manager_v1::{self, WpTearingControlManagerV1},
    wp_tearing_control_v1::{self, PresentationHint, WpTearingControlV1},
};
use smithay::reexports::wayland_server::backend::GlobalId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum, Weak,
};
use smithay::wayland::compositor::{Cacheable, with_states};
use tracing::debug;

use crate::state::CompositorState;

/// Advertised protocol version for `wp_tearing_control_manager_v1`.
const TEARING_CONTROL_VERSION: u32 = 1;

/// Double-buffered `wp_tearing_control_v1` presentation hint attached to a `WlSurface`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct TearingControlCachedState {
    hint: PresentationHint,
}

impl Default for TearingControlCachedState {
    fn default() -> Self {
        Self {
            hint: PresentationHint::Vsync,
        }
    }
}

impl Cacheable for TearingControlCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        *self
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

/// Per-surface flag tracking whether a live `wp_tearing_control_v1` object is attached so
/// duplicate `get_tearing_control` requests cleanly raise `tearing_control_exists`.
#[derive(Default)]
struct TearingControlSlot {
    active: AtomicBool,
}

/// Pure predicate deciding whether a presentation hint requests asynchronous (tearing) flips.
#[must_use]
pub(crate) const fn hint_wants_tearing(hint: PresentationHint) -> bool {
    matches!(hint, PresentationHint::Async)
}

/// DRM driver capabilities required for real asynchronous (tearing) page flips.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct AsyncPageFlipSupport {
    /// `DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP` (`DriverCapability::AtomicASyncPageFlip`).
    pub(crate) atomic_async: bool,
    /// `DRM_CAP_ASYNC_PAGE_FLIP` (`DriverCapability::ASyncPageFlip`).
    pub(crate) legacy_async: bool,
}

impl AsyncPageFlipSupport {
    /// Returns `true` when the active DRM path (`is_legacy` vs atomic) supports async page flips.
    #[must_use]
    pub(crate) const fn supports_path(self, is_legacy: bool) -> bool {
        if is_legacy {
            self.legacy_async
        } else {
            self.atomic_async
        }
    }
}

/// Inputs deciding whether a single direct-scanout DRM frame may submit a real async page flip.
#[allow(clippy::struct_excessive_bools)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct AsyncFlipEligibility {
    pub(crate) async_tearing_requested: bool,
    pub(crate) direct_scanout_active: bool,
    pub(crate) has_overlays_or_cursor: bool,
    pub(crate) hdr_transitioned: bool,
    pub(crate) commit_pending: bool,
    pub(crate) fallback_latched: bool,
    pub(crate) is_legacy: bool,
    pub(crate) has_primary_fb_id_prop: bool,
    pub(crate) support: AsyncPageFlipSupport,
}

/// Pure gate deciding whether `backend/udev.rs` should attempt a real DRM async page flip
/// (`DRM_MODE_PAGE_FLIP_ASYNC`) instead of a standard vsync `DrmCompositor::queue_frame`.
#[must_use]
pub(crate) const fn can_submit_async_flip(input: AsyncFlipEligibility) -> bool {
    if !input.async_tearing_requested
        || !input.direct_scanout_active
        || input.has_overlays_or_cursor
        || input.hdr_transitioned
        || input.commit_pending
        || input.fallback_latched
    {
        return false;
    }
    if !input.support.supports_path(input.is_legacy) {
        return false;
    }
    input.is_legacy || input.has_primary_fb_id_prop
}

/// Classifies whether an async DRM flip error is transient (`EBUSY` / `EAGAIN`) or persistent
/// (`EINVAL` / `EOPNOTSUPP`, which latches vsync fallback until tearing/fullscreen state resets).
#[must_use]
pub(crate) fn is_transient_async_flip_error(err: &std::io::Error) -> bool {
    matches!(err.raw_os_error(), Some(libc::EBUSY | libc::EAGAIN))
}

/// Holds the registered `wp_tearing_control_manager_v1` Wayland global.
pub(crate) struct TearingControlState {
    _global: GlobalId,
}

impl TearingControlState {
    /// Registers the `wp_tearing_control_manager_v1` (v1) global on `display_handle`.
    pub(crate) fn new(display_handle: &DisplayHandle) -> Self {
        let global = display_handle
            .create_global::<CompositorState, WpTearingControlManagerV1, ()>(
                TEARING_CONTROL_VERSION,
                (),
            );
        Self { _global: global }
    }
}

/// Returns `true` when `surface`'s committed `wp_tearing_control_v1` hint is `Async`.
///
/// Zero-allocation hot-path query intended for `backend/udev.rs` fullscreen presentation.
#[must_use]
pub(crate) fn surface_wants_tearing(surface: &WlSurface) -> bool {
    with_states(surface, |states| {
        let hint = states
            .cached_state
            .get::<TearingControlCachedState>()
            .current()
            .hint;
        hint_wants_tearing(hint)
    })
}

fn release_surface_tearing_control(weak_surface: Option<&Weak<WlSurface>>) {
    if let Some(weak) = weak_surface
        && let Ok(surface) = weak.upgrade()
    {
        with_states(&surface, |states| {
            if let Some(slot) = states.data_map.get::<TearingControlSlot>() {
                slot.active.store(false, Ordering::Release);
            }
            states
                .cached_state
                .get::<TearingControlCachedState>()
                .pending()
                .hint = PresentationHint::Vsync;
        });
    }
}

impl GlobalDispatch<WpTearingControlManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<WpTearingControlManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WpTearingControlManagerV1, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &WpTearingControlManagerV1,
        request: wp_tearing_control_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_tearing_control_manager_v1::Request::GetTearingControl { id, surface } = request {
            let already_exists = with_states(&surface, |states| {
                let _ = states
                    .data_map
                    .insert_if_missing_threadsafe(TearingControlSlot::default);
                states
                    .data_map
                    .get::<TearingControlSlot>()
                    .is_some_and(|s| s.active.swap(true, Ordering::AcqRel))
            });

            if already_exists {
                resource.post_error(
                    wp_tearing_control_manager_v1::Error::TearingControlExists,
                    "surface already has a wp_tearing_control_v1 object",
                );
                return;
            }

            data_init.init(id, Some(surface.downgrade()));
            debug!(surface_id = %surface.id(), "created wp_tearing_control_v1 for surface");
        }
    }
}

impl Dispatch<WpTearingControlV1, Option<Weak<WlSurface>>> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WpTearingControlV1,
        request: wp_tearing_control_v1::Request,
        data: &Option<Weak<WlSurface>>,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_tearing_control_v1::Request::SetPresentationHint { hint } => {
                let WEnum::Value(parsed_hint) = hint else {
                    return;
                };
                if let Some(weak) = data.as_ref()
                    && let Ok(surface) = weak.upgrade()
                {
                    with_states(&surface, |states| {
                        states
                            .cached_state
                            .get::<TearingControlCachedState>()
                            .pending()
                            .hint = parsed_hint;
                    });
                    debug!(
                        surface_id = %surface.id(),
                        hint = ?parsed_hint,
                        "updated pending wp_tearing_control_v1 presentation hint"
                    );
                }
            }
            wp_tearing_control_v1::Request::Destroy => {
                release_surface_tearing_control(data.as_ref());
            }
            _ => {}
        }
    }

    fn destroyed(
        _state: &mut Self,
        _client: smithay::reexports::wayland_server::backend::ClientId,
        _resource: &WpTearingControlV1,
        data: &Option<Weak<WlSurface>>,
    ) {
        release_surface_tearing_control(data.as_ref());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_tearing_hint_is_vsync_and_only_async_enables_tearing() {
        let default_state = TearingControlCachedState::default();
        assert_eq!(default_state.hint, PresentationHint::Vsync);
        assert!(!hint_wants_tearing(default_state.hint));
        assert!(!hint_wants_tearing(PresentationHint::Vsync));
        assert!(hint_wants_tearing(PresentationHint::Async));
    }

    #[test]
    fn async_flip_eligibility_requires_capability_direct_scanout_and_clean_plane_state() {
        let atomic_ready = AsyncFlipEligibility {
            async_tearing_requested: true,
            direct_scanout_active: true,
            has_overlays_or_cursor: false,
            hdr_transitioned: false,
            commit_pending: false,
            fallback_latched: false,
            is_legacy: false,
            has_primary_fb_id_prop: true,
            support: AsyncPageFlipSupport {
                atomic_async: true,
                legacy_async: false,
            },
        };
        assert!(can_submit_async_flip(atomic_ready));

        // Missing atomic capability falls back safely to vsync.
        assert!(!can_submit_async_flip(AsyncFlipEligibility {
            support: AsyncPageFlipSupport {
                atomic_async: false,
                legacy_async: true,
            },
            ..atomic_ready
        }));

        // Legacy DRM path uses `legacy_async` without needing atomic `FB_ID` property handle.
        assert!(can_submit_async_flip(AsyncFlipEligibility {
            is_legacy: true,
            has_primary_fb_id_prop: false,
            support: AsyncPageFlipSupport {
                atomic_async: false,
                legacy_async: true,
            },
            ..atomic_ready
        }));

        // Any blocking condition cleanly forces vsync fallback.
        assert!(!can_submit_async_flip(AsyncFlipEligibility {
            direct_scanout_active: false,
            ..atomic_ready
        }));
        assert!(!can_submit_async_flip(AsyncFlipEligibility {
            has_overlays_or_cursor: true,
            ..atomic_ready
        }));
        assert!(!can_submit_async_flip(AsyncFlipEligibility {
            hdr_transitioned: true,
            ..atomic_ready
        }));
        assert!(!can_submit_async_flip(AsyncFlipEligibility {
            commit_pending: true,
            ..atomic_ready
        }));
        assert!(!can_submit_async_flip(AsyncFlipEligibility {
            fallback_latched: true,
            ..atomic_ready
        }));
        assert!(!can_submit_async_flip(AsyncFlipEligibility {
            has_primary_fb_id_prop: false,
            ..atomic_ready
        }));

        // Transient vs persistent ioctl error classification.
        assert!(is_transient_async_flip_error(
            &std::io::Error::from_raw_os_error(libc::EBUSY)
        ));
        assert!(is_transient_async_flip_error(
            &std::io::Error::from_raw_os_error(libc::EAGAIN)
        ));
        assert!(!is_transient_async_flip_error(
            &std::io::Error::from_raw_os_error(libc::EINVAL)
        ));
        assert!(!is_transient_async_flip_error(
            &std::io::Error::from_raw_os_error(libc::EOPNOTSUPP)
        ));
    }
}
