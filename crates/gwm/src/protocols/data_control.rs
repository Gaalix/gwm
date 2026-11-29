//! `zwlr_data_control_manager_v1` protocol handler (`Milestone 4A.1`).
//!
//! Exposes Smithay `0.7`'s `wlr_data_control` global (version 2) so headless clipboard utilities
//! (`wl-copy`, `wl-paste --watch cliphist store`) can observe and update both the regular
//! clipboard and primary selection without holding Wayland keyboard focus.
//!
//! Selection handoff shares [`CompositorState`]'s existing [`SelectionHandler`] and unified
//! `SeatData` with `wl_data_device`, `zwp_primary_selection_v1`, and `xwayland.rs`:
//! - Wayland/data-control selection updates flow through `SelectionHandler::new_selection` to
//!   `X11Wm`, and Smithay broadcasts offers to both focused `wl_data_device` clients and every
//!   connected `zwlr_data_control_device_v1` client.
//! - X11 selection updates (`XwmHandler::new_selection`) install a compositor-backed selection on
//!   `SeatData`, which broadcasts offers to `zwlr_data_control_device_v1` clients and fulfills
//!   reads via `SelectionHandler::send_selection` -> `xwayland::on_wayland_send_selection`.
//! - X11 reads of a `wl-copy` selection (`XwmHandler::send_selection`) call
//!   `request_data_device_client_selection` / `request_primary_client_selection`, which Smithay
//!   dispatches transparently to `SelectionSourceProvider::WlrDataControl`.

use smithay::reexports::wayland_server::{Client, DisplayHandle};
use smithay::wayland::selection::primary_selection::PrimarySelectionState;
use smithay::wayland::selection::wlr_data_control::{DataControlHandler, DataControlState};

use crate::state::CompositorState;

/// Predicate deciding whether a connected Wayland client may bind `zwlr_data_control_manager_v1`.
///
/// Permits local session utilities (`wl-copy`, `wl-paste`, `cliphist`, Quickshell helpers).
const fn client_can_bind_data_control(_client: &Client) -> bool {
    true
}

/// Registers the `zwlr_data_control_manager_v1` (v2) global linked to `primary_selection`.
///
/// Passing `primary_selection` enables `zwlr_data_control_device_v1::set_primary_selection` and
/// `primary_selection` offer events alongside standard clipboard selection.
pub(crate) fn init_data_control(
    display_handle: &DisplayHandle,
    primary_selection: &PrimarySelectionState,
) -> DataControlState {
    DataControlState::new::<CompositorState, _>(
        display_handle,
        Some(primary_selection),
        client_can_bind_data_control,
    )
}

impl DataControlHandler for CompositorState {
    fn data_control_state(&self) -> &DataControlState {
        &self.protocols.data_control
    }
}
