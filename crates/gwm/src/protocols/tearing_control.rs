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
                data_init.init(id, None);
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
}
