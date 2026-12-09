//! `zwlr_data_control_manager_v1` and `ext_data_control_manager_v1` protocol handlers.
//!
//! Exposes both Smithay `0.7`'s `wlr_data_control` (version 2) and standard `ext_data_control`
//! (version 1) globals so headless clipboard utilities (`wl-copy`, `wl-paste`, `cliphist`, and
//! modern `ext-data-control-v1` clients) can observe and update both the regular clipboard and
//! primary selection without holding Wayland keyboard focus.
//!
//! Both globals are hidden from sandboxed `wp_security_context_v1` clients via
//! [`security::client_allows_privileged_global`].
//!
//! Selection handoff shares [`CompositorState`]'s existing [`SelectionHandler`] and unified
//! `SeatData` with `wl_data_device`, `zwp_primary_selection_v1`, and `xwayland.rs`:
//! - Wayland/data-control selection updates flow through `SelectionHandler::new_selection` to
//!   `X11Wm`, and Smithay broadcasts offers to focused `wl_data_device` clients as well as every
//!   connected `zwlr_data_control_device_v1` and `ext_data_control_device_v1` client.
//! - X11 selection updates (`XwmHandler::new_selection`) install a compositor-backed selection on
//!   `SeatData`, which broadcasts offers to both `wlr_data_control` and `ext_data_control`
//!   clients and fulfills reads via `SelectionHandler::send_selection` ->
//!   `xwayland::on_wayland_send_selection`.
//! - X11 reads of a `wl-copy` / `ext-data-control` selection (`XwmHandler::send_selection`) call
//!   `request_data_device_client_selection` / `request_primary_client_selection`, which Smithay
//!   dispatches transparently to `SelectionSourceProvider::WlrDataControl` and
//!   `SelectionSourceProvider::ExtDataControl`.

use smithay::reexports::wayland_server::DisplayHandle;
use smithay::wayland::selection::ext_data_control::{
    DataControlHandler as ExtDataControlHandler, DataControlState as ExtDataControlState,
};
use smithay::wayland::selection::primary_selection::PrimarySelectionState;
use smithay::wayland::selection::wlr_data_control::{DataControlHandler, DataControlState};

use crate::protocols::security;
use crate::state::CompositorState;

/// Registers the `zwlr_data_control_manager_v1` (v2) global linked to `primary_selection`,
/// hidden from sandboxed `wp_security_context_v1` clients.
pub(crate) fn init_data_control(
    display_handle: &DisplayHandle,
    primary_selection: &PrimarySelectionState,
) -> DataControlState {
    DataControlState::new::<CompositorState, _>(
        display_handle,
        Some(primary_selection),
        security::client_allows_privileged_global,
    )
}

/// Registers the `ext_data_control_manager_v1` (v1) global linked to `primary_selection`,
/// hidden from sandboxed `wp_security_context_v1` clients.
pub(crate) fn init_ext_data_control(
    display_handle: &DisplayHandle,
    primary_selection: &PrimarySelectionState,
) -> ExtDataControlState {
    ExtDataControlState::new::<CompositorState, _>(
        display_handle,
        Some(primary_selection),
        security::client_allows_privileged_global,
    )
}

impl DataControlHandler for CompositorState {
    fn data_control_state(&self) -> &DataControlState {
        &self.protocols.data_control
    }
}

impl ExtDataControlHandler for CompositorState {
    fn data_control_state(&self) -> &ExtDataControlState {
        &self.protocols.ext_data_control
    }
}
