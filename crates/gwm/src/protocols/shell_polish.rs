//! Desktop shell polish Wayland protocols:
//! - `xdg-toplevel-icon-v1`: per-window icon name & SHM buffer metadata (exposed in `WindowSnapshot`)
//! - `xdg-toplevel-tag-v1`: per-window tag & description incorporated into `window_memory.json` keys
//! - `xdg-system-bell-v1`: emits `IpcEvent::SystemBell { window_id }`
//! - `ext-foreign-toplevel-list-v1`: keeps foreign toplevel handles synced with mapped windows

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use gwm_core::{IpcEvent, WindowId};
use slotmap::SecondaryMap;
use smithay::desktop::find_popup_root_surface;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::XdgToplevel;
use smithay::reexports::wayland_protocols::xdg::toplevel_icon::v1::server::{
    xdg_toplevel_icon_manager_v1::{self, XdgToplevelIconManagerV1},
    xdg_toplevel_icon_v1::{self, XdgToplevelIconV1},
};
use smithay::reexports::wayland_server::backend::{GlobalId, ObjectId};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::wayland::compositor::{Cacheable, get_parent, with_states};
use smithay::wayland::foreign_toplevel_list::{
    ForeignToplevelHandle, ForeignToplevelListHandler, ForeignToplevelListState,
};
use smithay::wayland::shm::with_buffer_contents;
use smithay::wayland::xdg_system_bell::{XdgSystemBellHandler, XdgSystemBellState};
use smithay::wayland::xdg_toplevel_tag::{XdgToplevelTagHandler, XdgToplevelTagManager};
use tracing::debug;

use crate::protocols::security;
use crate::state::CompositorState;

/// Standard square icon sizes advertised to `xdg-toplevel-icon-v1` clients.
const ADVERTISED_ICON_SIZES: [i32; 5] = [16, 24, 32, 48, 64];

/// Pixel buffer metadata attached via `xdg-toplevel-icon-v1`.
///
/// Captures dimensions and scale eagerly at `add_buffer` time so clients (Qt6/Dolphin, Chromium,
/// Electron) can safely destroy their temporary `wl_buffer` after `set_icon` without triggering
/// Smithay `0.7.0`'s overly strict `NoBuffer` protocol error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ToplevelIconBuffer {
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) scale: i32,
}

/// Committed `xdg-toplevel-icon-v1` metadata stored per managed window.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ToplevelIconMetadata {
    pub(crate) icon_name: Option<String>,
    pub(crate) buffers: Vec<ToplevelIconBuffer>,
}

impl ToplevelIconMetadata {
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.icon_name.is_none() && self.buffers.is_empty()
    }
}

/// Double-buffered `xdg-toplevel-icon-v1` cached surface state.
#[derive(Clone, Debug, Default)]
struct GwmToplevelIconCachedState(ToplevelIconMetadata);

impl Cacheable for GwmToplevelIconCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        self.clone()
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

/// Per-resource user data for `xdg_toplevel_icon_v1`.
#[derive(Debug, Default)]
pub(crate) struct GwmToplevelIconUserData {
    builder: Mutex<ToplevelIconMetadata>,
    frozen: OnceLock<ToplevelIconMetadata>,
}

impl GwmToplevelIconUserData {
    fn is_immutable(&self) -> bool {
        self.frozen.get().is_some()
    }

    fn freeze(&self) -> ToplevelIconMetadata {
        self.frozen
            .get_or_init(|| {
                self.builder
                    .lock()
                    .map(|mut guard| std::mem::take(&mut *guard))
                    .unwrap_or_default()
            })
            .clone()
    }
}

/// Protocol globals and per-window metadata for desktop shell polish protocols.
pub(crate) struct ShellPolishState {
    /// Keeps `xdg_toplevel_icon_manager_v1` registered for the compositor lifetime.
    pub(crate) _toplevel_icon_global: GlobalId,
    /// Keeps `xdg_toplevel_tag_manager_v1` registered for the compositor lifetime.
    pub(crate) _toplevel_tag: XdgToplevelTagManager,
    /// Keeps `xdg_system_bell_v1` registered for the compositor lifetime.
    pub(crate) _system_bell: XdgSystemBellState,
    /// `ext_foreign_toplevel_list_v1` global state.
    pub(crate) foreign_toplevel_list: ForeignToplevelListState,
    /// Committed `xdg-toplevel-icon-v1` metadata per mapped window.
    pub(crate) window_icons: SecondaryMap<WindowId, ToplevelIconMetadata>,
    /// Pre-map `xdg-toplevel-tag-v1` tags keyed by `wl_surface` object ID.
    pub(crate) pending_tags: HashMap<ObjectId, String>,
    /// Pre-map `xdg-toplevel-tag-v1` descriptions keyed by `wl_surface` object ID.
    pub(crate) pending_descriptions: HashMap<ObjectId, String>,
    /// Active `xdg-toplevel-tag-v1` tags per mapped window.
    pub(crate) window_tags: SecondaryMap<WindowId, String>,
    /// Active `xdg-toplevel-tag-v1` descriptions per mapped window.
    pub(crate) window_descriptions: SecondaryMap<WindowId, String>,
    /// Live `ext-foreign-toplevel-list-v1` handles per mapped window.
    pub(crate) foreign_handles: SecondaryMap<WindowId, ForeignToplevelHandle>,
}

impl ShellPolishState {
    /// Registers all four desktop shell polish protocol globals.
    pub(crate) fn new(display_handle: &DisplayHandle) -> Self {
        let toplevel_icon_global =
            display_handle.create_global::<CompositorState, XdgToplevelIconManagerV1, _>(1, ());
        let toplevel_tag = XdgToplevelTagManager::new::<CompositorState>(display_handle);
        let system_bell = XdgSystemBellState::new::<CompositorState>(display_handle);
        let foreign_toplevel_list = ForeignToplevelListState::new_with_filter::<CompositorState>(
            display_handle,
            security::client_allows_privileged_global,
        );

        Self {
            _toplevel_icon_global: toplevel_icon_global,
            _toplevel_tag: toplevel_tag,
            _system_bell: system_bell,
            foreign_toplevel_list,
            window_icons: SecondaryMap::new(),
            pending_tags: HashMap::new(),
            pending_descriptions: HashMap::new(),
            window_tags: SecondaryMap::new(),
            window_descriptions: SecondaryMap::new(),
            foreign_handles: SecondaryMap::new(),
        }
    }

    /// Returns the committed `xdg-toplevel-icon-v1` icon name for `window_id`, if set.
    #[must_use]
    pub(crate) fn icon_name(&self, window_id: WindowId) -> Option<&str> {
        self.window_icons
            .get(window_id)
            .and_then(|meta| meta.icon_name.as_deref())
    }

    /// Returns the committed `xdg-toplevel-icon-v1` metadata for `window_id`, if any.
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn icon_metadata(&self, window_id: WindowId) -> Option<&ToplevelIconMetadata> {
        self.window_icons.get(window_id)
    }

    /// Returns the `xdg-toplevel-tag-v1` tag for `window_id`, if set.
    #[must_use]
    pub(crate) fn window_tag(&self, window_id: WindowId) -> Option<&str> {
        self.window_tags.get(window_id).map(String::as_str)
    }

    /// Returns the pre-map `xdg-toplevel-tag-v1` tag for a pending toplevel surface, if set.
    #[must_use]
    pub(crate) fn pending_tag(&self, surface: &WlSurface) -> Option<&str> {
        self.pending_tags.get(&surface.id()).map(String::as_str)
    }

    /// Drops any pre-map tag/description metadata for a destroyed pending toplevel surface.
    pub(crate) fn remove_pending_surface(&mut self, surface: &WlSurface) {
        let id = surface.id();
        self.pending_tags.remove(&id);
        self.pending_descriptions.remove(&id);
    }
}

/// Normalizes a raw protocol string (`icon_name`, `tag`, `description`), returning `None`
/// when empty or whitespace-only.
#[must_use]
pub(crate) fn normalize_non_empty(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Reads the current committed `GwmToplevelIconCachedState` for `surface`.
#[must_use]
fn read_committed_icon_metadata(surface: &WlSurface) -> ToplevelIconMetadata {
    with_states(surface, |states| {
        states
            .cached_state
            .get::<GwmToplevelIconCachedState>()
            .current()
            .0
            .clone()
    })
}

/// Transfers any pre-map tag/description/icon metadata to `window_id` and creates its
/// `ext-foreign-toplevel-list-v1` handle upon initial mapping.
pub(crate) fn on_wayland_window_mapped(
    state: &mut CompositorState,
    window_id: WindowId,
    wl_surface: &WlSurface,
) {
    let surface_id = wl_surface.id();
    if let Some(tag) = state
        .protocols
        .shell_polish
        .pending_tags
        .remove(&surface_id)
    {
        state
            .protocols
            .shell_polish
            .window_tags
            .insert(window_id, tag);
    }
    if let Some(desc) = state
        .protocols
        .shell_polish
        .pending_descriptions
        .remove(&surface_id)
    {
        state
            .protocols
            .shell_polish
            .window_descriptions
            .insert(window_id, desc);
    }

    let icon_meta = read_committed_icon_metadata(wl_surface);
    if !icon_meta.is_empty() {
        state
            .protocols
            .shell_polish
            .window_icons
            .insert(window_id, icon_meta);
    }

    sync_foreign_toplevel(state, window_id);
}

/// Synchronizes committed `xdg-toplevel-icon-v1` state on `wl_surface::commit`.
///
/// Returns `true` when the exposed `icon_name` changed for a mapped window (so callers can emit
/// `IpcEvent::WindowChanged`).
pub(crate) fn sync_committed_icon(state: &mut CompositorState, surface: &WlSurface) -> bool {
    let Some(window_id) = state.window_id_for_surface(surface) else {
        return false;
    };
    let next = read_committed_icon_metadata(surface);
    let prev = state
        .protocols
        .shell_polish
        .window_icons
        .get(window_id)
        .cloned()
        .unwrap_or_default();
    if prev == next {
        return false;
    }

    let icon_name_changed = prev.icon_name != next.icon_name;
    if next.is_empty() {
        state.protocols.shell_polish.window_icons.remove(window_id);
    } else {
        state
            .protocols
            .shell_polish
            .window_icons
            .insert(window_id, next);
    }
    icon_name_changed
}

/// Ensures `window_id` has an up-to-date `ext-foreign-toplevel-list-v1` handle matching its
/// current `title` and `app_id` (works identically for both Wayland and `XWayland` windows).
pub(crate) fn sync_foreign_toplevel(state: &mut CompositorState, window_id: WindowId) {
    let Some((title, app_id)) = state.core.windows.get(window_id).map(|record| {
        (
            record.title.clone().unwrap_or_default(),
            record.app_id.clone().unwrap_or_default(),
        )
    }) else {
        return;
    };

    if let Some(handle) = state
        .protocols
        .shell_polish
        .foreign_handles
        .get(window_id)
        .cloned()
    {
        let title_changed = handle.title() != title;
        let app_id_changed = handle.app_id() != app_id;
        if title_changed {
            handle.send_title(&title);
        }
        if app_id_changed {
            handle.send_app_id(&app_id);
        }
        if title_changed || app_id_changed {
            handle.send_done();
        }
        return;
    }

    let handle = state
        .protocols
        .shell_polish
        .foreign_toplevel_list
        .new_toplevel::<CompositorState>(title, app_id);
    // Attach exact `WindowId` so `ext-image-copy-capture-v1` toplevel sources resolve in O(1).
    handle.user_data().insert_if_missing(|| window_id);
    state
        .protocols
        .shell_polish
        .foreign_handles
        .insert(window_id, handle);
}

/// Cleans up per-window icon/tag metadata and closes/removes the `ext-foreign-toplevel-list-v1`
/// handle when `window_id` is unmapped.
pub(crate) fn on_window_unmapped(state: &mut CompositorState, window_id: WindowId) {
    state.protocols.shell_polish.window_icons.remove(window_id);
    state.protocols.shell_polish.window_tags.remove(window_id);
    state
        .protocols
        .shell_polish
        .window_descriptions
        .remove(window_id);
    if let Some(handle) = state
        .protocols
        .shell_polish
        .foreign_handles
        .remove(window_id)
    {
        state
            .protocols
            .shell_polish
            .foreign_toplevel_list
            .remove_toplevel(&handle);
    }
}

/// Resolves the root managed [`WindowId`] for a `wl_surface` (walking subsurfaces and popups).
fn resolve_window_id_for_bell_surface(
    state: &CompositorState,
    surface: &WlSurface,
) -> Option<WindowId> {
    let mut root = surface.clone();
    while let Some(parent) = get_parent(&root) {
        root = parent;
    }
    if let Some(popup) = state.protocols.popups.find_popup(&root)
        && let Ok(popup_root) = find_popup_root_surface(&popup)
    {
        root = popup_root;
    }
    state.window_id_for_surface(&root)
}

impl GlobalDispatch<XdgToplevelIconManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<XdgToplevelIconManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        for size in ADVERTISED_ICON_SIZES {
            manager.icon_size(size);
        }
        manager.done();
    }
}

impl Dispatch<XdgToplevelIconManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &XdgToplevelIconManagerV1,
        request: xdg_toplevel_icon_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel_icon_manager_v1::Request::CreateIcon { id } => {
                data_init.init(id, GwmToplevelIconUserData::default());
            }
            xdg_toplevel_icon_manager_v1::Request::SetIcon { toplevel, icon } => {
                let Some(wl_surface) = state
                    .protocols
                    .xdg_shell
                    .get_toplevel(&toplevel)
                    .map(|surface| surface.wl_surface().clone())
                else {
                    return;
                };
                let next_meta = icon
                    .as_ref()
                    .and_then(|icon_res| icon_res.data::<GwmToplevelIconUserData>())
                    .map(GwmToplevelIconUserData::freeze)
                    .unwrap_or_default();
                with_states(&wl_surface, |states| {
                    let mut cached = states.cached_state.get::<GwmToplevelIconCachedState>();
                    cached.pending().0 = next_meta;
                });
                debug!(
                    surface = ?wl_surface.id(),
                    "received pending xdg-toplevel-icon-v1 update"
                );
            }
            xdg_toplevel_icon_manager_v1::Request::Destroy | _ => {}
        }
    }
}

impl Dispatch<XdgToplevelIconV1, GwmToplevelIconUserData> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        icon: &XdgToplevelIconV1,
        request: xdg_toplevel_icon_v1::Request,
        data: &GwmToplevelIconUserData,
        dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel_icon_v1::Request::SetName { icon_name } => {
                if data.is_immutable() {
                    dh.post_error(
                        icon,
                        xdg_toplevel_icon_v1::Error::Immutable as u32,
                        String::from(
                            "Request made after the icon has been assigned to a toplevel via 'set_icon'",
                        ),
                    );
                    return;
                }
                if let Ok(mut guard) = data.builder.lock() {
                    guard.icon_name = normalize_non_empty(&icon_name);
                }
            }
            xdg_toplevel_icon_v1::Request::AddBuffer { buffer, scale } => {
                if data.is_immutable() {
                    dh.post_error(
                        icon,
                        xdg_toplevel_icon_v1::Error::Immutable as u32,
                        String::from(
                            "Request made after the icon has been assigned to a toplevel via 'set_icon'",
                        ),
                    );
                    return;
                }
                let Ok((width, height)) =
                    with_buffer_contents(&buffer, |_ptr, _len, spec| (spec.width, spec.height))
                else {
                    dh.post_error(
                        icon,
                        xdg_toplevel_icon_v1::Error::InvalidBuffer as u32,
                        String::from("The wl_buffer must be backed by wl_shm"),
                    );
                    return;
                };
                if width != height || width <= 0 {
                    dh.post_error(
                        icon,
                        xdg_toplevel_icon_v1::Error::InvalidBuffer as u32,
                        String::from("The wl_buffer must be a square"),
                    );
                    return;
                }
                if let Ok(mut guard) = data.builder.lock() {
                    let entry = ToplevelIconBuffer {
                        width,
                        height,
                        scale,
                    };
                    if let Some(existing) = guard
                        .buffers
                        .iter_mut()
                        .find(|b| b.width == width && b.height == height && b.scale == scale)
                    {
                        *existing = entry;
                    } else {
                        guard.buffers.push(entry);
                    }
                }
            }
            xdg_toplevel_icon_v1::Request::Destroy | _ => {}
        }
    }
}

impl XdgToplevelTagHandler for CompositorState {
    fn set_tag(&mut self, toplevel: XdgToplevel, tag: String) {
        let Some(wl_surface) = self
            .protocols
            .xdg_shell
            .get_toplevel(&toplevel)
            .map(|surface| surface.wl_surface().clone())
        else {
            return;
        };
        let normalized = normalize_non_empty(&tag);
        if let Some(window_id) = self.window_id_for_surface(&wl_surface) {
            match normalized {
                Some(value) => {
                    self.protocols
                        .shell_polish
                        .window_tags
                        .insert(window_id, value);
                }
                None => {
                    self.protocols.shell_polish.window_tags.remove(window_id);
                }
            }
            debug!(?window_id, tag = %tag, "updated xdg-toplevel-tag-v1 tag for mapped window");
        } else {
            let id = wl_surface.id();
            match normalized {
                Some(value) => {
                    self.protocols.shell_polish.pending_tags.insert(id, value);
                }
                None => {
                    self.protocols.shell_polish.pending_tags.remove(&id);
                }
            }
            debug!(surface = ?wl_surface.id(), tag = %tag, "stored pending xdg-toplevel-tag-v1 tag");
        }
    }

    fn set_description(&mut self, toplevel: XdgToplevel, description: String) {
        let Some(wl_surface) = self
            .protocols
            .xdg_shell
            .get_toplevel(&toplevel)
            .map(|surface| surface.wl_surface().clone())
        else {
            return;
        };
        let normalized = normalize_non_empty(&description);
        if let Some(window_id) = self.window_id_for_surface(&wl_surface) {
            match normalized {
                Some(value) => {
                    self.protocols
                        .shell_polish
                        .window_descriptions
                        .insert(window_id, value);
                }
                None => {
                    self.protocols
                        .shell_polish
                        .window_descriptions
                        .remove(window_id);
                }
            }
        } else {
            let id = wl_surface.id();
            match normalized {
                Some(value) => {
                    self.protocols
                        .shell_polish
                        .pending_descriptions
                        .insert(id, value);
                }
                None => {
                    self.protocols.shell_polish.pending_descriptions.remove(&id);
                }
            }
        }
    }
}

impl XdgSystemBellHandler for CompositorState {
    fn ring(&mut self, surface: Option<WlSurface>) {
        let window_id = surface
            .as_ref()
            .and_then(|surf| resolve_window_id_for_bell_surface(self, surf))
            .map(WindowId::to_raw);
        debug!(?window_id, "received xdg-system-bell-v1 ring");
        self.emit_ipc_event(&IpcEvent::SystemBell { window_id });
    }
}

impl ForeignToplevelListHandler for CompositorState {
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.protocols.shell_polish.foreign_toplevel_list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_non_empty_trims_and_filters_blank_strings() {
        assert_eq!(normalize_non_empty(""), None);
        assert_eq!(normalize_non_empty("   \t\n "), None);
        assert_eq!(
            normalize_non_empty("  picture-in-picture  "),
            Some(String::from("picture-in-picture"))
        );
        assert_eq!(
            normalize_non_empty("org.mozilla.firefox"),
            Some(String::from("org.mozilla.firefox"))
        );
    }

    #[test]
    fn foreign_toplevel_list_tracks_create_update_and_close_lifecycle() {
        let mut display =
            smithay::reexports::wayland_server::Display::<CompositorState>::new().ok();
        let Some(display) = display.as_mut() else {
            return;
        };
        let dh = display.handle();
        let mut list = ForeignToplevelListState::new::<CompositorState>(&dh);

        let handle = list.new_toplevel::<CompositorState>("Initial Title", "firefox");
        assert_eq!(handle.title(), "Initial Title");
        assert_eq!(handle.app_id(), "firefox");
        assert!(!handle.is_closed());

        handle.send_title("Updated Title");
        handle.send_app_id("org.mozilla.firefox");
        handle.send_done();
        assert_eq!(handle.title(), "Updated Title");
        assert_eq!(handle.app_id(), "org.mozilla.firefox");

        list.remove_toplevel(&handle);
        assert!(handle.is_closed());
    }

    #[test]
    fn shell_polish_state_registers_globals_and_stores_icon_and_tag_metadata() {
        let mut display =
            smithay::reexports::wayland_server::Display::<CompositorState>::new().ok();
        let Some(display) = display.as_mut() else {
            return;
        };
        let mut polish = ShellPolishState::new(&display.handle());
        let win_id = WindowId::from_raw(1);

        assert_eq!(polish.icon_name(win_id), None);
        assert_eq!(polish.icon_metadata(win_id), None);
        assert_eq!(polish.window_tag(win_id), None);

        polish.window_icons.insert(
            win_id,
            ToplevelIconMetadata {
                icon_name: Some(String::from("org.gnome.Calculator")),
                buffers: Vec::new(),
            },
        );
        polish.window_tags.insert(win_id, String::from("pip"));

        assert_eq!(polish.icon_name(win_id), Some("org.gnome.Calculator"));
        assert!(polish.icon_metadata(win_id).is_some_and(|m| !m.is_empty()));
        assert_eq!(polish.window_tag(win_id), Some("pip"));
    }
}
