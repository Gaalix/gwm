//! `wp_color_management_v1` protocol handler for Fullscreen Auto-HDR10 on `DP-1`.
//!
//! Advertises `wp_color_manager_v1` (v1) so Chromium/Chrome (`YouTube` HDR), `mpv`/Ferrite,
//! Firefox, and Vulkan WSI games can query `DP-1`'s HDR10 capabilities and attach parametric
//! (`ST2084 PQ`, `HLG`, `ExtLinear`, `sRGB`) or `Windows-scRGB` image descriptions to surfaces
//! and child video subsurfaces.
//!
//! Hardware HDR10 switching remains strictly fullscreen-gated in `backend/udev.rs`:
//! - On desktop, `DP-1` stays 100% pure 10-bit SDR sRGB while advertising HDR10 capability on
//!   `wp_color_management_output_v1` so players unlock HDR streams.
//! - Windowed HDR surfaces (e.g. non-fullscreen `YouTube` HDR) are tone-mapped to SDR in GLES.
//! - Fullscreen HDR surfaces on `DP-1` atomically flip `Colorspace=BT2020_RGB` +
//!   `HDR_OUTPUT_METADATA` (CTA-861.G Type 1 ST2084 PQ) and snap back cleanly to SDR on exit.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use gwm_core::{
    ChromaticityPrimaries, ColorPrimaries, HdrConfig, HdrMode, MasteringDisplayMetadata,
    MonitorRole, OutputId, SurfaceImageDescription, TransferFunction,
};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::wp::color_management::v1::server::{
    wp_color_management_output_v1::{self, WpColorManagementOutputV1},
    wp_color_management_surface_feedback_v1::{self, WpColorManagementSurfaceFeedbackV1},
    wp_color_management_surface_v1::{self, WpColorManagementSurfaceV1},
    wp_color_manager_v1::{self, Feature, Primaries, RenderIntent, WpColorManagerV1},
    wp_image_description_creator_icc_v1::WpImageDescriptionCreatorIccV1,
    wp_image_description_creator_params_v1::{self, WpImageDescriptionCreatorParamsV1},
    wp_image_description_info_v1::WpImageDescriptionInfoV1,
    wp_image_description_v1::{self, WpImageDescriptionV1},
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum, Weak,
};
use smithay::wayland::compositor::{
    Cacheable, SurfaceData, TraversalAction, with_states, with_surface_tree_downward,
};
use tracing::{info, trace};

use crate::state::CompositorState;

/// Advertised protocol version for `wp_color_manager_v1` (broadest client compatibility:
/// Chromium, `mpv`/libplacebo, Firefox, Mesa, NVIDIA Vulkan WSI).
const COLOR_MANAGER_VERSION: u32 = 1;

/// Monotonic non-zero 32-bit identity allocator for `wp_image_description_v1::ready` events.
static NEXT_IMAGE_DESC_ID: AtomicU32 = AtomicU32::new(1);

fn allocate_image_desc_id() -> u32 {
    loop {
        let id = NEXT_IMAGE_DESC_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

/// Double-buffered `wp_color_management_surface_v1` state attached to a `WlSurface`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct SurfaceColorCachedState {
    description: Option<SurfaceImageDescription>,
    changed_on_commit: bool,
}

impl Cacheable for SurfaceColorCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        let out = *self;
        self.changed_on_commit = false;
        out
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        let changed = into.description != self.description || self.changed_on_commit;
        into.description = self.description;
        into.changed_on_commit = changed;
    }
}

/// Per-surface guard ensuring at most one active `wp_color_management_surface_v1` per `WlSurface`.
#[derive(Default)]
struct ColorSurfaceSlot {
    active: AtomicBool,
}

/// Immutable payload attached to a `wp_image_description_v1` protocol object.
#[derive(Clone, Debug)]
pub(crate) struct ImageDescriptionData {
    /// `true` once `ready` has been emitted.
    ready: bool,
    /// `true` when `get_information` is permitted (output and surface-feedback descriptions only).
    allows_info: bool,
    /// Decoded colorimetric description.
    description: SurfaceImageDescription,
    /// Output/feedback target luminance payload for `wp_image_description_info_v1`.
    info_payload: Option<OutputColorInfo>,
}

/// Parametric output/feedback description payload serialized on `get_information`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct OutputColorInfo {
    is_hdr10: bool,
    primaries: Primaries,
    primaries_xy: ChromaticityPrimaries,
    tf: wp_color_manager_v1::TransferFunction,
    min_lum_10k: u32,
    max_lum: u32,
    reference_lum: u32,
    target_min_lum_10k: u32,
    target_max_lum: u32,
    target_max_cll: Option<u32>,
    target_max_fall: Option<u32>,
}

impl OutputColorInfo {
    fn sdr_srgb() -> Self {
        Self {
            is_hdr10: false,
            primaries: Primaries::Srgb,
            primaries_xy: ChromaticityPrimaries::SRGB,
            tf: wp_color_manager_v1::TransferFunction::Srgb,
            min_lum_10k: 2000, // 0.2 cd/m² sRGB reference default
            max_lum: 80,
            reference_lum: 80,
            target_min_lum_10k: 2000,
            target_max_lum: 80,
            target_max_cll: None,
            target_max_fall: None,
        }
    }

    fn hdr10_for_config(cfg: &HdrConfig) -> Self {
        let min_lum_10k = cfg.min_luminance_10k.max(1);
        let max_lum = u32::from(cfg.clamped_max_luminance_nits());
        let max_fall = u32::from(cfg.clamped_max_fall_nits());
        let ref_lum = u32::from(cfg.clamped_sdr_white_nits());
        Self {
            is_hdr10: true,
            primaries: Primaries::Bt2020,
            primaries_xy: ChromaticityPrimaries::BT2020,
            tf: wp_color_manager_v1::TransferFunction::St2084Pq,
            // Per wp_color_management_v1 spec, ST2084 PQ primary color volume spans 10000 cd/m²,
            // while target_luminance communicates the physical panel peak (604 cd/m² on LG 27GS95QE).
            min_lum_10k,
            max_lum: 10_000,
            reference_lum: ref_lum,
            target_min_lum_10k: min_lum_10k,
            target_max_lum: max_lum,
            target_max_cll: Some(max_lum),
            target_max_fall: Some(max_fall),
        }
    }

    fn to_surface_description(self) -> SurfaceImageDescription {
        if self.is_hdr10 {
            SurfaceImageDescription {
                transfer_function: TransferFunction::St2084Pq,
                primaries: ColorPrimaries::Bt2020,
                primaries_xy: ChromaticityPrimaries::BT2020,
                #[allow(clippy::cast_possible_truncation)]
                reference_white_nits: self.reference_lum.min(u32::from(u16::MAX)) as u16,
                mastering: MasteringDisplayMetadata {
                    primaries: Some(ChromaticityPrimaries::BT2020),
                    min_luminance_10k: Some(self.target_min_lum_10k),
                    max_luminance_nits: Some(self.target_max_lum),
                    max_cll: self.target_max_cll,
                    max_fall: self.target_max_fall,
                },
            }
        } else {
            SurfaceImageDescription::sdr_srgb()
        }
    }
}

/// Mutable builder state attached to a `wp_image_description_creator_params_v1`.
#[derive(Debug, Default)]
pub(crate) struct ParametricCreatorData {
    inner: Mutex<ParametricCreatorInner>,
}

#[derive(Debug, Default)]
struct ParametricCreatorInner {
    tf: Option<TransferFunction>,
    primaries: Option<(ColorPrimaries, ChromaticityPrimaries)>,
    luminances: Option<(u32, u32, u32)>,
    reference_white_nits: Option<u16>,
    mastering_primaries: Option<ChromaticityPrimaries>,
    mastering_luminance: Option<(u32, u32)>,
    max_cll: Option<u32>,
    max_fall: Option<u32>,
}

/// User data attached to `wp_color_management_output_v1`.
#[derive(Clone, Debug)]
pub(crate) struct ColorOutputData {
    output_id: Option<OutputId>,
}

/// User data attached to `wp_color_management_surface_feedback_v1`.
#[derive(Clone, Debug)]
pub(crate) struct ColorFeedbackData {
    surface: Weak<WlSurface>,
}

/// Holds the registered `wp_color_manager_v1` Wayland global and tracks live output/feedback
/// objects so HDR mode/state changes notify connected clients cleanly.
pub(crate) struct ColorManagementState {
    _global: GlobalId,
    output_objects: Vec<(OutputId, Weak<WpColorManagementOutputV1>)>,
    feedback_objects: Vec<(Weak<WpColorManagementSurfaceFeedbackV1>, Weak<WlSurface>)>,
    /// Newly created `wp_image_description_info_v1` objects awaiting their destructor `done`
    /// event immediately after `Display::dispatch_clients()` returns.
    ///
    /// `wayland-backend` attaches `child_data` for a `new_id` child AFTER `Dispatch::request`
    /// returns; sending a `type="destructor"` event (`done`) inside `Dispatch::request` removes
    /// the child from the client's object map prematurely and panics inside `wayland-backend`.
    pending_info_done: Vec<WpImageDescriptionInfoV1>,
}

impl ColorManagementState {
    /// Registers the `wp_color_manager_v1` (v1) global on `display_handle`.
    pub(crate) fn new(display_handle: &DisplayHandle) -> Self {
        let global = display_handle
            .create_global::<CompositorState, WpColorManagerV1, ()>(COLOR_MANAGER_VERSION, ());
        Self {
            _global: global,
            output_objects: Vec::new(),
            feedback_objects: Vec::new(),
            pending_info_done: Vec::new(),
        }
    }

    /// Sends deferred `wp_image_description_info_v1::done` destructor events safely outside
    /// `Dispatch::request` (before `Display::flush_clients()` so clients still receive the full
    /// info sequence + `done` in the exact same wire flush).
    pub(crate) fn flush_pending_info_done(&mut self) {
        for info_obj in self.pending_info_done.drain(..) {
            if info_obj.is_alive() {
                info_obj.done();
            }
        }
    }

    /// Notifies all clients holding `wp_color_management_output_v1` for `output_id` that its
    /// advertised image description changed (e.g. `gwmctl hdr mode off|fullscreen` or hotplug).
    pub(crate) fn notify_output_image_description_changed(&mut self, output_id: OutputId) {
        self.output_objects.retain(|(id, weak)| {
            let Ok(obj) = weak.upgrade() else {
                return false;
            };
            if *id == output_id {
                obj.image_description_changed();
            }
            true
        });
    }

    /// Notifies all live `wp_color_management_surface_feedback_v1` objects (e.g. when `DP-1`
    /// toggles between SDR and HDR10 or HDR config changes) with a fresh preferred identity.
    pub(crate) fn notify_all_surface_feedback_changed(&mut self) {
        let new_id = allocate_image_desc_id();
        self.feedback_objects.retain(|(weak_fb, weak_surf)| {
            let Ok(fb) = weak_fb.upgrade() else {
                return false;
            };
            if weak_surf.upgrade().is_err() {
                return false;
            }
            fb.preferred_changed(new_id);
            true
        });
    }

    /// Notifies `wp_color_management_surface_feedback_v1` objects belonging to `root` (and its
    /// child `wl_subsurface`s) when a window enters or exits fullscreen on `DP-1`, prompting
    /// Chromium/Chrome to re-query `get_preferred()` and switch cleanly between SDR and HDR10.
    pub(crate) fn notify_surface_tree_feedback_changed(&mut self, root: &WlSurface) {
        let mut tree_surfaces = Vec::new();
        with_surface_tree_downward(
            root,
            (),
            |_, _, &()| TraversalAction::DoChildren(()),
            |s, _, &()| tree_surfaces.push(s.clone()),
            |_, _, &()| true,
        );
        let new_id = allocate_image_desc_id();
        self.feedback_objects.retain(|(weak_fb, weak_surf)| {
            let Ok(fb) = weak_fb.upgrade() else {
                return false;
            };
            let Ok(surf) = weak_surf.upgrade() else {
                return false;
            };
            if tree_surfaces.iter().any(|s| s == &surf) {
                fb.preferred_changed(new_id);
            }
            true
        });
    }
}

/// Returns the committed `wp_color_management_v1` [`SurfaceImageDescription`] directly from an
/// already-locked [`SurfaceData`] (safe to call inside `with_states` / `with_surface_tree_downward`
/// without re-acquiring the non-reentrant `SurfaceData` mutex).
#[must_use]
pub(crate) fn surface_image_description_from_states(
    states: &SurfaceData,
) -> Option<SurfaceImageDescription> {
    states
        .cached_state
        .get::<SurfaceColorCachedState>()
        .current()
        .description
}

/// Returns the committed `wp_color_management_v1` [`SurfaceImageDescription`] attached to
/// `surface`, or `None` if the surface uses default unmanaged sRGB.
///
/// Do NOT call this from inside `with_states` or `with_surface_tree_downward`; use
/// [`surface_image_description_from_states`] instead.
#[must_use]
pub(crate) fn surface_image_description(surface: &WlSurface) -> Option<SurfaceImageDescription> {
    with_states(surface, surface_image_description_from_states)
}

/// Walks `root` and all child `wl_subsurface` nodes downward, returning the best committed HDR
/// [`SurfaceImageDescription`] found (e.g. Chromium's fullscreen `YouTube` HDR video overlay
/// subsurface, `mpv`/Ferrite's root video surface, or a Vulkan HDR swapchain).
///
/// Prioritizes any surface with [`SurfaceImageDescription::has_hdr_headroom`] over an SDR-in-PQ
/// container (e.g. Chromium's fullscreen primary plane with `max_cll == reference_white_nits`) so
/// a real HDR video subsurface always wins while SDR-in-PQ surfaces are still detected for GLES
/// PQ->SDR decoding when `DP-1` stays in SDR.
#[must_use]
pub(crate) fn find_tree_hdr_description(root: &WlSurface) -> Option<SurfaceImageDescription> {
    let mut found: Option<SurfaceImageDescription> = None;
    with_surface_tree_downward(
        root,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |_, states, &()| {
            if found.is_some_and(|d| d.has_hdr_headroom()) {
                return;
            }
            if let Some(desc) = states
                .cached_state
                .get::<SurfaceColorCachedState>()
                .current()
                .description
                && desc.is_hdr()
                && (desc.has_hdr_headroom() || found.is_none())
            {
                found = Some(desc);
            }
        },
        |_, _, &()| true,
    );
    found
}

/// Consumes and returns `true` if `surface` (or any child subsurface) committed a color-description
/// change on this commit so `protocols/mod.rs` marks owning outputs visually dirty.
pub(crate) fn take_tree_color_changed(root: &WlSurface) -> bool {
    let mut changed = false;
    with_surface_tree_downward(
        root,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |_, states, &()| {
            let mut guard = states.cached_state.get::<SurfaceColorCachedState>();
            let current = guard.current();
            if current.changed_on_commit {
                current.changed_on_commit = false;
                changed = true;
            }
        },
        |_, _, &()| true,
    );
    changed
}

fn release_surface_color_management(weak_surface: Option<&Weak<WlSurface>>) {
    if let Some(weak) = weak_surface
        && let Ok(surface) = weak.upgrade()
    {
        with_states(&surface, |states| {
            if let Some(slot) = states.data_map.get::<ColorSurfaceSlot>() {
                slot.active.store(false, Ordering::Release);
            }
            let mut guard = states.cached_state.get::<SurfaceColorCachedState>();
            let pending = guard.pending();
            if pending.description.take().is_some() {
                pending.changed_on_commit = true;
            }
        });
    }
}

fn output_color_info_for(state: &CompositorState, output_id: OutputId) -> OutputColorInfo {
    let is_primary = state
        .core
        .topology
        .get(output_id)
        .is_some_and(|record| record.spec.role == MonitorRole::Primary);
    if is_primary && state.dp1_hdr_capable && matches!(state.config.hdr.mode, HdrMode::Fullscreen) {
        OutputColorInfo::hdr10_for_config(&state.config.hdr)
    } else {
        OutputColorInfo::sdr_srgb()
    }
}

/// Resolves the preferred [`OutputColorInfo`] for a surface given `DP-1` HDR capability, `[hdr]`
/// config, and whether the surface belongs to a fullscreen window on `DP-1`.
///
/// Fullscreen windows on HDR-capable `DP-1` advertise `HDR10` so Chromium computes `SupportsHDR()`
/// from `wp_color_management_surface_feedback_v1::get_preferred()` and unlocks HDR streams;
/// hardware HDR10 switching in `udev.rs` separately requires [`SurfaceImageDescription::has_hdr_headroom`]
/// so SDR-in-PQ primary planes (`max_cll <= reference_white_nits`) never trigger HDR10 modesets.
#[must_use]
fn resolve_preferred_color_info(
    dp1_hdr_capable: bool,
    cfg: &HdrConfig,
    surface_is_fullscreen_on_primary: bool,
) -> OutputColorInfo {
    if dp1_hdr_capable
        && matches!(cfg.mode, HdrMode::Fullscreen)
        && surface_is_fullscreen_on_primary
    {
        OutputColorInfo::hdr10_for_config(cfg)
    } else {
        OutputColorInfo::sdr_srgb()
    }
}

fn preferred_color_info_for_surface(
    state: &CompositorState,
    surface: &WlSurface,
) -> OutputColorInfo {
    // Only prefer HDR10 when this surface belongs to an active fullscreen window on DP-1 while
    // Fullscreen Auto-HDR10 is enabled. Windowed desktop apps and HDMI-A-1 stay pure SDR sRGB.
    if !state.dp1_hdr_capable || !matches!(state.config.hdr.mode, HdrMode::Fullscreen) {
        return OutputColorInfo::sdr_srgb();
    }
    let Some((primary_id, _)) = state.core.topology.output_by_role(MonitorRole::Primary) else {
        return OutputColorInfo::sdr_srgb();
    };
    let surface_is_fullscreen_on_primary =
        state
            .core
            .windows
            .windows_on_output(primary_id)
            .any(|(wid, rec)| {
                if !matches!(rec.mode, gwm_core::WindowMode::Fullscreen { .. }) || rec.minimized {
                    return false;
                }
                let Some(win) = state.desktop.windows.get(wid) else {
                    return false;
                };
                let Some(root) = crate::protocols::xwayland::window_wl_surface(win) else {
                    return false;
                };
                let mut matched = false;
                with_surface_tree_downward(
                    &root,
                    (),
                    |_, _, &()| TraversalAction::DoChildren(()),
                    |s, _, &()| {
                        if !matched && s == surface {
                            matched = true;
                        }
                    },
                    |_, _, &()| true,
                );
                matched
            });

    resolve_preferred_color_info(
        state.dp1_hdr_capable,
        &state.config.hdr,
        surface_is_fullscreen_on_primary,
    )
}

fn parse_named_tf(tf: wp_color_manager_v1::TransferFunction) -> Option<TransferFunction> {
    match tf {
        wp_color_manager_v1::TransferFunction::Srgb
        | wp_color_manager_v1::TransferFunction::ExtSrgb
        | wp_color_manager_v1::TransferFunction::Bt1886 => Some(TransferFunction::Srgb),
        wp_color_manager_v1::TransferFunction::Gamma22 => Some(TransferFunction::Gamma22),
        wp_color_manager_v1::TransferFunction::Gamma28 => Some(TransferFunction::Gamma28),
        wp_color_manager_v1::TransferFunction::ExtLinear => Some(TransferFunction::ExtLinear),
        wp_color_manager_v1::TransferFunction::St2084Pq => Some(TransferFunction::St2084Pq),
        wp_color_manager_v1::TransferFunction::Hlg => Some(TransferFunction::Hlg),
        _ => None,
    }
}

fn parse_named_primaries(primaries: Primaries) -> Option<(ColorPrimaries, ChromaticityPrimaries)> {
    match primaries {
        Primaries::Srgb => Some((ColorPrimaries::Srgb, ChromaticityPrimaries::SRGB)),
        Primaries::Bt2020 => Some((ColorPrimaries::Bt2020, ChromaticityPrimaries::BT2020)),
        Primaries::DisplayP3 => {
            Some((ColorPrimaries::DisplayP3, ChromaticityPrimaries::DISPLAY_P3))
        }
        Primaries::DciP3 => Some((ColorPrimaries::DciP3, ChromaticityPrimaries::DCI_P3)),
        _ => None,
    }
}

fn is_supported_render_intent(intent: RenderIntent) -> bool {
    matches!(
        intent,
        RenderIntent::Perceptual | RenderIntent::Relative | RenderIntent::RelativeBpc
    )
}

impl GlobalDispatch<WpColorManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<WpColorManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());

        manager.supported_intent(RenderIntent::Perceptual);
        manager.supported_intent(RenderIntent::Relative);
        manager.supported_intent(RenderIntent::RelativeBpc);

        manager.supported_feature(Feature::Parametric);
        manager.supported_feature(Feature::SetPrimaries);
        manager.supported_feature(Feature::SetLuminances);
        manager.supported_feature(Feature::SetMasteringDisplayPrimaries);
        manager.supported_feature(Feature::ExtendedTargetVolume);
        manager.supported_feature(Feature::WindowsScrgb);

        manager.supported_tf_named(wp_color_manager_v1::TransferFunction::Bt1886);
        manager.supported_tf_named(wp_color_manager_v1::TransferFunction::Gamma22);
        manager.supported_tf_named(wp_color_manager_v1::TransferFunction::Gamma28);
        manager.supported_tf_named(wp_color_manager_v1::TransferFunction::ExtLinear);
        manager.supported_tf_named(wp_color_manager_v1::TransferFunction::Srgb);
        manager.supported_tf_named(wp_color_manager_v1::TransferFunction::ExtSrgb);
        manager.supported_tf_named(wp_color_manager_v1::TransferFunction::St2084Pq);
        manager.supported_tf_named(wp_color_manager_v1::TransferFunction::Hlg);

        manager.supported_primaries_named(Primaries::Srgb);
        manager.supported_primaries_named(Primaries::Bt2020);
        manager.supported_primaries_named(Primaries::DciP3);
        manager.supported_primaries_named(Primaries::DisplayP3);

        manager.done();
    }
}

impl Dispatch<WpColorManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpColorManagerV1,
        request: wp_color_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_color_manager_v1::Request::GetOutput { id, output } => {
                let output_id = Output::from_resource(&output).and_then(|o| Self::output_id_of(&o));
                let obj = data_init.init(id, ColorOutputData { output_id });
                if let Some(oid) = output_id {
                    state
                        .protocols
                        .color_management
                        .output_objects
                        .push((oid, obj.downgrade()));
                }
            }
            wp_color_manager_v1::Request::GetSurface { id, surface } => {
                let already_exists = with_states(&surface, |states| {
                    let _ = states
                        .data_map
                        .insert_if_missing_threadsafe(ColorSurfaceSlot::default);
                    states
                        .data_map
                        .get::<ColorSurfaceSlot>()
                        .is_some_and(|s| s.active.swap(true, Ordering::AcqRel))
                });
                if already_exists {
                    resource.post_error(
                        wp_color_manager_v1::Error::SurfaceExists,
                        "wl_surface already has a wp_color_management_surface_v1",
                    );
                    return;
                }
                data_init.init(id, Some(surface.downgrade()));
                trace!(surface_id = %surface.id(), "created wp_color_management_surface_v1");
            }
            wp_color_manager_v1::Request::GetSurfaceFeedback { id, surface } => {
                let weak_surface = surface.downgrade();
                let obj = data_init.init(
                    id,
                    ColorFeedbackData {
                        surface: weak_surface.clone(),
                    },
                );
                state
                    .protocols
                    .color_management
                    .feedback_objects
                    .push((obj.downgrade(), weak_surface));
            }
            wp_color_manager_v1::Request::CreateParametricCreator { obj } => {
                data_init.init(obj, ParametricCreatorData::default());
            }
            wp_color_manager_v1::Request::CreateWindowsScrgb { image_description } => {
                let identity = allocate_image_desc_id();
                let desc_obj = data_init.init(
                    image_description,
                    ImageDescriptionData {
                        ready: true,
                        allows_info: false,
                        description: SurfaceImageDescription::windows_scrgb(),
                        info_payload: None,
                    },
                );
                desc_obj.ready(identity);
            }
            wp_color_manager_v1::Request::CreateIccCreator { .. } => {
                resource.post_error(
                    wp_color_manager_v1::Error::UnsupportedFeature,
                    "icc_v2_v4 feature is not advertised",
                );
            }
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionCreatorIccV1, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WpImageDescriptionCreatorIccV1,
        _request: smithay::reexports::wayland_protocols::wp::color_management::v1::server::wp_image_description_creator_icc_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<WpColorManagementOutputV1, ColorOutputData> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WpColorManagementOutputV1,
        request: wp_color_management_output_v1::Request,
        data: &ColorOutputData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_color_management_output_v1::Request::GetImageDescription { image_description } =
            request
        {
            let Some(output_id) = data.output_id else {
                let desc_obj = data_init.init(
                    image_description,
                    ImageDescriptionData {
                        ready: false,
                        allows_info: false,
                        description: SurfaceImageDescription::sdr_srgb(),
                        info_payload: None,
                    },
                );
                desc_obj.failed(
                    wp_image_description_v1::Cause::NoOutput,
                    String::from("output is no longer present"),
                );
                return;
            };
            let info = output_color_info_for(state, output_id);
            let identity = allocate_image_desc_id();
            let desc_obj = data_init.init(
                image_description,
                ImageDescriptionData {
                    ready: true,
                    allows_info: true,
                    description: info.to_surface_description(),
                    info_payload: Some(info),
                },
            );
            desc_obj.ready(identity);
        }
    }
}

impl Dispatch<WpColorManagementSurfaceV1, Option<Weak<WlSurface>>> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &WpColorManagementSurfaceV1,
        request: wp_color_management_surface_v1::Request,
        data: &Option<Weak<WlSurface>>,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_color_management_surface_v1::Request::Destroy => {
                release_surface_color_management(data.as_ref());
            }
            wp_color_management_surface_v1::Request::SetImageDescription {
                image_description,
                render_intent,
            } => {
                let Some(surface) = data.as_ref().and_then(|w| w.upgrade().ok()) else {
                    resource.post_error(
                        wp_color_management_surface_v1::Error::Inert,
                        "wl_surface has been destroyed",
                    );
                    return;
                };
                let WEnum::Value(intent) = render_intent else {
                    resource.post_error(
                        wp_color_management_surface_v1::Error::RenderIntent,
                        "unknown render intent",
                    );
                    return;
                };
                if !is_supported_render_intent(intent) {
                    resource.post_error(
                        wp_color_management_surface_v1::Error::RenderIntent,
                        "unsupported render intent",
                    );
                    return;
                }
                let Some(desc_data) = image_description.data::<ImageDescriptionData>() else {
                    resource.post_error(
                        wp_color_management_surface_v1::Error::ImageDescription,
                        "missing image description state",
                    );
                    return;
                };
                if !desc_data.ready {
                    resource.post_error(
                        wp_color_management_surface_v1::Error::ImageDescription,
                        "image description is not ready",
                    );
                    return;
                }
                let desc = desc_data.description;
                let mut changed = false;
                with_states(&surface, |states| {
                    let mut guard = states.cached_state.get::<SurfaceColorCachedState>();
                    let pending = guard.pending();
                    if pending.description != Some(desc) {
                        pending.description = Some(desc);
                        pending.changed_on_commit = true;
                        changed = true;
                    }
                });
                if changed {
                    info!(
                        surface_id = %surface.id(),
                        tf = ?desc.transfer_function,
                        primaries = ?desc.primaries,
                        hdr = desc.is_hdr(),
                        hdr_headroom = desc.has_hdr_headroom(),
                        ref_white = desc.reference_white_nits,
                        max_lum = ?desc.mastering.max_luminance_nits,
                        max_cll = ?desc.mastering.max_cll,
                        max_fall = ?desc.mastering.max_fall,
                        "wp_color_management_v1 surface image description changed"
                    );
                }
            }
            wp_color_management_surface_v1::Request::UnsetImageDescription => {
                let Some(surface) = data.as_ref().and_then(|w| w.upgrade().ok()) else {
                    resource.post_error(
                        wp_color_management_surface_v1::Error::Inert,
                        "wl_surface has been destroyed",
                    );
                    return;
                };
                let mut changed = false;
                with_states(&surface, |states| {
                    let mut guard = states.cached_state.get::<SurfaceColorCachedState>();
                    let pending = guard.pending();
                    if pending.description.take().is_some() {
                        pending.changed_on_commit = true;
                        changed = true;
                    }
                });
                if changed {
                    info!(
                        surface_id = %surface.id(),
                        "wp_color_management_v1 surface image description unset"
                    );
                }
            }
            _ => {}
        }
    }

    fn destroyed(
        _state: &mut Self,
        _client: ClientId,
        _resource: &WpColorManagementSurfaceV1,
        data: &Option<Weak<WlSurface>>,
    ) {
        release_surface_color_management(data.as_ref());
    }
}

impl Dispatch<WpColorManagementSurfaceFeedbackV1, ColorFeedbackData> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpColorManagementSurfaceFeedbackV1,
        request: wp_color_management_surface_feedback_v1::Request,
        data: &ColorFeedbackData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_color_management_surface_feedback_v1::Request::GetPreferred {
                image_description,
            }
            | wp_color_management_surface_feedback_v1::Request::GetPreferredParametric {
                image_description,
            } => {
                let Ok(surface) = data.surface.upgrade() else {
                    resource.post_error(
                        wp_color_management_surface_feedback_v1::Error::Inert,
                        "wl_surface has been destroyed",
                    );
                    return;
                };
                let info = preferred_color_info_for_surface(state, &surface);
                let identity = allocate_image_desc_id();
                let desc_obj = data_init.init(
                    image_description,
                    ImageDescriptionData {
                        ready: true,
                        allows_info: true,
                        description: info.to_surface_description(),
                        info_payload: Some(info),
                    },
                );
                desc_obj.ready(identity);
            }
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionCreatorParamsV1, ParametricCreatorData> for CompositorState {
    #[allow(clippy::too_many_lines)]
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &WpImageDescriptionCreatorParamsV1,
        request: wp_image_description_creator_params_v1::Request,
        data: &ParametricCreatorData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let Ok(mut params) = data.inner.lock() else {
            return;
        };

        match request {
            wp_image_description_creator_params_v1::Request::SetTfNamed { tf } => {
                if params.tf.is_some() {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::AlreadySet,
                        "transfer function already set",
                    );
                    return;
                }
                let WEnum::Value(tf_enum) = tf else {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::InvalidTf,
                        "unknown transfer function",
                    );
                    return;
                };
                let Some(parsed) = parse_named_tf(tf_enum) else {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::InvalidTf,
                        "unsupported named transfer function",
                    );
                    return;
                };
                params.tf = Some(parsed);
            }
            wp_image_description_creator_params_v1::Request::SetTfPower { .. } => {
                resource.post_error(
                    wp_image_description_creator_params_v1::Error::UnsupportedFeature,
                    "set_tf_power feature is not advertised",
                );
            }
            wp_image_description_creator_params_v1::Request::SetPrimariesNamed { primaries } => {
                if params.primaries.is_some() {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::AlreadySet,
                        "primaries already set",
                    );
                    return;
                }
                let WEnum::Value(prim_enum) = primaries else {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::InvalidPrimariesNamed,
                        "unknown named primaries",
                    );
                    return;
                };
                let Some(parsed) = parse_named_primaries(prim_enum) else {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::InvalidPrimariesNamed,
                        "unsupported named primaries",
                    );
                    return;
                };
                params.primaries = Some(parsed);
            }
            wp_image_description_creator_params_v1::Request::SetPrimaries {
                r_x,
                r_y,
                g_x,
                g_y,
                b_x,
                b_y,
                w_x,
                w_y,
            } => {
                if params.primaries.is_some() {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::AlreadySet,
                        "primaries already set",
                    );
                    return;
                }
                let xy = ChromaticityPrimaries {
                    red: (r_x, r_y),
                    green: (g_x, g_y),
                    blue: (b_x, b_y),
                    white: (w_x, w_y),
                };
                params.primaries = Some((xy.classify_nearest(), xy));
            }
            wp_image_description_creator_params_v1::Request::SetLuminances {
                min_lum,
                max_lum,
                reference_lum,
            } => {
                if params.luminances.is_some() {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::AlreadySet,
                        "luminances already set",
                    );
                    return;
                }
                let min_scaled = u64::from(min_lum);
                let ref_scaled = u64::from(reference_lum).saturating_mul(10_000);
                if ref_scaled <= min_scaled {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::InvalidLuminance,
                        "reference_lum must exceed min_lum",
                    );
                    return;
                }
                params.luminances = Some((min_lum, max_lum, reference_lum));
                #[allow(clippy::cast_possible_truncation)]
                let ref_u16 = reference_lum.min(u32::from(u16::MAX)) as u16;
                params.reference_white_nits = Some(ref_u16);
            }
            wp_image_description_creator_params_v1::Request::SetMasteringDisplayPrimaries {
                r_x,
                r_y,
                g_x,
                g_y,
                b_x,
                b_y,
                w_x,
                w_y,
            } => {
                if params.mastering_primaries.is_some() {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::AlreadySet,
                        "mastering display primaries already set",
                    );
                    return;
                }
                params.mastering_primaries = Some(ChromaticityPrimaries {
                    red: (r_x, r_y),
                    green: (g_x, g_y),
                    blue: (b_x, b_y),
                    white: (w_x, w_y),
                });
            }
            wp_image_description_creator_params_v1::Request::SetMasteringLuminance {
                min_lum,
                max_lum,
            } => {
                if params.mastering_luminance.is_some() {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::AlreadySet,
                        "mastering luminance already set",
                    );
                    return;
                }
                if u64::from(max_lum).saturating_mul(10_000) <= u64::from(min_lum) {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::InvalidLuminance,
                        "mastering max_lum must exceed min_lum",
                    );
                    return;
                }
                params.mastering_luminance = Some((min_lum, max_lum));
            }
            wp_image_description_creator_params_v1::Request::SetMaxCll { max_cll } => {
                if params.max_cll.is_some() {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::AlreadySet,
                        "max_cll already set",
                    );
                    return;
                }
                params.max_cll = Some(max_cll);
            }
            wp_image_description_creator_params_v1::Request::SetMaxFall { max_fall } => {
                if params.max_fall.is_some() {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::AlreadySet,
                        "max_fall already set",
                    );
                    return;
                }
                params.max_fall = Some(max_fall);
            }
            wp_image_description_creator_params_v1::Request::Create { image_description } => {
                let (Some(tf), Some((primaries, primaries_xy))) = (params.tf, params.primaries)
                else {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::IncompleteSet,
                        "transfer function and primaries must both be set before create",
                    );
                    return;
                };

                if let Some((min_lum, max_lum, _)) = params.luminances
                    && !matches!(tf, TransferFunction::St2084Pq)
                    && u64::from(max_lum).saturating_mul(10_000) <= u64::from(min_lum)
                {
                    resource.post_error(
                        wp_image_description_creator_params_v1::Error::InvalidLuminance,
                        "max_lum must exceed min_lum for non-PQ transfer functions",
                    );
                    return;
                }

                let default_ref = if tf.is_hdr() { 203 } else { 80 };
                let description = SurfaceImageDescription {
                    transfer_function: tf,
                    primaries,
                    primaries_xy,
                    reference_white_nits: params.reference_white_nits.unwrap_or(default_ref),
                    mastering: MasteringDisplayMetadata {
                        primaries: params.mastering_primaries,
                        min_luminance_10k: params.mastering_luminance.map(|(min, _)| min),
                        max_luminance_nits: params.mastering_luminance.map(|(_, max)| max),
                        max_cll: params.max_cll,
                        max_fall: params.max_fall,
                    },
                };

                let identity = allocate_image_desc_id();
                let desc_obj = data_init.init(
                    image_description,
                    ImageDescriptionData {
                        ready: true,
                        allows_info: false,
                        description,
                        info_payload: None,
                    },
                );
                desc_obj.ready(identity);
            }
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionV1, ImageDescriptionData> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpImageDescriptionV1,
        request: wp_image_description_v1::Request,
        data: &ImageDescriptionData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_image_description_v1::Request::GetInformation { information } = request {
            if !data.ready {
                resource.post_error(
                    wp_image_description_v1::Error::NotReady,
                    "image description is not ready",
                );
                return;
            }
            if !data.allows_info {
                resource.post_error(
                    wp_image_description_v1::Error::NoInformation,
                    "get_information is not allowed on client-created image descriptions",
                );
                return;
            }
            let info_obj = data_init.init(information, ());
            let info = data.info_payload.unwrap_or_else(OutputColorInfo::sdr_srgb);

            let xy = info.primaries_xy;
            info_obj.primaries(
                xy.red.0, xy.red.1, xy.green.0, xy.green.1, xy.blue.0, xy.blue.1, xy.white.0,
                xy.white.1,
            );
            info_obj.primaries_named(info.primaries);
            info_obj.tf_named(info.tf);
            info_obj.luminances(info.min_lum_10k, info.max_lum, info.reference_lum);
            info_obj.target_primaries(
                xy.red.0, xy.red.1, xy.green.0, xy.green.1, xy.blue.0, xy.blue.1, xy.white.0,
                xy.white.1,
            );
            info_obj.target_luminance(info.target_min_lum_10k, info.target_max_lum);
            if let Some(max_cll) = info.target_max_cll {
                info_obj.target_max_cll(max_cll);
            }
            if let Some(max_fall) = info.target_max_fall {
                info_obj.target_max_fall(max_fall);
            }
            // Defer destructor event `done` until right after `Display::dispatch_clients()`
            // completes attaching `info_obj`'s user_data in `wayland-backend`.
            state
                .protocols
                .color_management
                .pending_info_done
                .push(info_obj);
        }
    }
}

impl Dispatch<WpImageDescriptionInfoV1, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WpImageDescriptionInfoV1,
        _request: smithay::reexports::wayland_protocols::wp::color_management::v1::server::wp_image_description_info_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr10_output_info_advertises_st2084_container_and_lg_target_peak() {
        let cfg = HdrConfig::default();
        let info = OutputColorInfo::hdr10_for_config(&cfg);
        assert!(info.is_hdr10);
        assert_eq!(info.primaries, Primaries::Bt2020);
        assert_eq!(info.tf, wp_color_manager_v1::TransferFunction::St2084Pq);
        assert_eq!(info.max_lum, 10_000);
        assert_eq!(info.reference_lum, 203);
        assert_eq!(info.target_max_lum, 604);
        assert_eq!(info.target_max_cll, Some(604));
        assert_eq!(info.target_max_fall, Some(277));
        let desc = info.to_surface_description();
        assert!(desc.is_hdr());
        assert!(desc.is_direct_hdr10_passthrough());
    }

    #[test]
    fn allocate_image_desc_id_never_returns_zero() {
        let a = allocate_image_desc_id();
        let b = allocate_image_desc_id();
        assert_ne!(a, 0);
        assert_ne!(b, 0);
        assert_ne!(a, b);
    }

    #[test]
    fn preferred_color_info_unlocks_hdr10_for_fullscreen_primary_only() {
        let cfg = HdrConfig::default();

        // Fullscreen window on HDR-capable DP-1 advertises HDR10 preferred so Chromium enables
        // HDR streams (actual hardware HDR10 switching is gated on `has_hdr_headroom()`).
        let fullscreen_primary = resolve_preferred_color_info(true, &cfg, true);
        assert!(fullscreen_primary.is_hdr10);
        assert_eq!(fullscreen_primary, OutputColorInfo::hdr10_for_config(&cfg));

        // Windowed surfaces, non-HDR outputs, and HdrMode::Off always stay SDR sRGB.
        assert_eq!(
            resolve_preferred_color_info(true, &cfg, false),
            OutputColorInfo::sdr_srgb()
        );
        assert_eq!(
            resolve_preferred_color_info(false, &cfg, true),
            OutputColorInfo::sdr_srgb()
        );
        let off_cfg = HdrConfig {
            mode: HdrMode::Off,
            ..cfg
        };
        assert_eq!(
            resolve_preferred_color_info(true, &off_cfg, true),
            OutputColorInfo::sdr_srgb()
        );
    }
}
