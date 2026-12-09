//! Native DRM/KMS + `libseat` + `libinput` backend targeting `/dev/dri/card1`.
//!
//! All hardware, DRM/GBM/EGL, libseat session, libinput device, and per-CRTC vblank
//! scheduling state is isolated inside [`UdevLoopData`], keeping `gwm-core` and
//! `backend/winit.rs` completely free of kernel/GPU dependencies.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsStr;
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gwm_core::{
    AccelProfile, CoalesceAction, CoalescedMotion, DRM_HDR_OUTPUT_METADATA_LEN,
    DesktopPointerCoalescer, DpmsAction, FollowUpCoalesce, InputConfig, IpcEvent, LogicalPoint,
    MonitorRole, MonitorSpec, MonitorTarget, OutputId, OutputPhysicalInfo, OutputPresence,
    OutputSnapshot, ScrollMethod, SurfaceImageDescription, Topology, WindowMode,
};
use slotmap::SecondaryMap;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::allocator::{Format, Fourcc, Modifier};
use smithay::backend::drm::compositor::{DrmCompositor, FrameFlags, PrimaryPlaneElement};
use smithay::backend::drm::exporter::gbm::GbmFramebufferExporter;
use smithay::backend::drm::exporter::{ExportBuffer, ExportFramebuffer};
use smithay::backend::drm::gbm::GbmFramebuffer;
use smithay::backend::drm::{
    DrmDevice, DrmDeviceFd, DrmEvent, DrmEventMetadata, DrmNode, NodeType, VrrSupport,
};
use smithay::backend::egl::context::ContextPriority;
use smithay::backend::egl::{EGLContext, EGLDisplay};
use smithay::backend::input::{
    AbsolutePositionEvent, ButtonState, Event, InputBackend, InputEvent, KeyState,
    KeyboardKeyEvent, PointerButtonEvent, PointerMotionEvent,
};
use smithay::backend::libinput::{LibinputInputBackend, LibinputSessionInterface};
use smithay::backend::renderer::element::{RenderElement as _, UnderlyingStorage};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::utils::Buffer as WaylandBuffer;
use smithay::backend::renderer::{Color32F, ImportDma as _};
use smithay::backend::session::libseat::LibSeatSession;
use smithay::backend::session::{Event as SessionEvent, Session};
use smithay::backend::udev::{UdevBackend, UdevEvent};
use smithay::desktop::layer_map_for_output;
use smithay::input::keyboard::{ModifiersState, keysyms};
use smithay::output::{Mode as OutputMode, Output};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{
    EventLoop, Interest, LoopHandle, Mode, PostAction, RegistrationToken,
};
use smithay::reexports::drm::control::{
    AtomicCommitFlags, Device as ControlDevice, Mode as DrmMode, ModeFlags, ModeTypeFlags,
    PageFlipFlags, atomic::AtomicModeReq, connector, crtc, plane, property,
};
use smithay::reexports::drm::{Device as BasicDrmDevice, DriverCapability};
use smithay::reexports::input::{
    AccelProfile as LibinputAccelProfile, Device as LibinputDevice, Libinput,
    ScrollMethod as LibinputScrollMethod,
};
use smithay::reexports::rustix::fs::OFlags;
use smithay::reexports::rustix::io::{Errno, read as rustix_read};
use smithay::reexports::rustix::time::{
    Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec, timerfd_create,
    timerfd_settime,
};
use smithay::reexports::wayland_server::Display;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{DeviceFd, Logical, Rectangle, Scale};
use smithay::wayland::commit_timing::Timestamp;
use smithay::wayland::shell::wlr_layer::Layer;
use smithay::wayland::socket::ListeningSocketSource;
use tracing::{debug, error, info, trace, warn};

use crate::config::RuntimeOptions;
use crate::error::CompositorError;
use crate::input;
use crate::ipc;
use crate::protocols::{
    color_management, companion, dmabuf, drm_syncobj, frame_pacing, image_copy_capture, input_ext,
    layer_shell, pointer_constraints, screencopy, tearing_control, xwayland,
};
use crate::render::{self, GwmRenderElement, RenderCache};
use crate::shaders::{self, DirectScanoutEligibility, OutputShaderPass};
use crate::state::{CompositorState, OutputSet, from_smithay_point, to_smithay_size};

/// Fixed DRM primary node for the single-NVIDIA-GPU workstation (`/dev/dri/card1`).
const TARGET_DRM_NODE_NAME: &str = "card1";
/// Minimum interval between fallback `wl_surface::frame` callbacks when no pixels changed
/// (prevents idle/occluded frame-callback-polling clients from spinning `DrmCompositor::render_frame`).
const EMPTY_FRAME_CALLBACK_MIN_INTERVAL: Duration = Duration::from_millis(16);

/// Preferred primary-plane scanout color formats tested in priority order.
///
/// NVIDIA 580 primary planes on RTX 4070 Ti SUPER accept `AB30`/`XB30` (`Abgr2101010` /
/// `Xbgr2101010`) for 10-bit SDR scanout (`AR30`/`XR30` silently fail scanout and fall back to
/// 8-bit `AR24`). 8-bit formats remain as fallbacks for HDMI/driver compatibility.
const PREFERRED_COLOR_FORMATS: [Fourcc; 6] = [
    Fourcc::Abgr2101010,
    Fourcc::Xbgr2101010,
    Fourcc::Argb8888,
    Fourcc::Xrgb8888,
    Fourcc::Abgr8888,
    Fourcc::Xbgr8888,
];

/// Concrete GBM-backed [`DrmCompositor`] alias for native `card1` outputs.
///
/// Uses [`drm_syncobj::RetainedFrameBuffers`] as its frame `user_data` so sampled Wayland
/// client buffers stay alive until `DrmEvent::VBlank` -> `frame_submitted()` completes,
/// signaling `linux-drm-syncobj-v1` release timelines accurately after scanout.
type GbmDrmCompositor = DrmCompositor<
    GbmAllocator<DrmDeviceFd>,
    GbmFramebufferExporter<DrmDeviceFd>,
    drm_syncobj::RetainedFrameBuffers,
    DrmDeviceFd,
>;

/// Minimum safety margin before the predicted `VBlank` to start rendering (`1.4 ms`).
const MIN_RENDER_DEADLINE_MARGIN: Duration = Duration::from_micros(1_400);
/// Extra safety headroom added on top of measured EWMA render time for `VBlank`-phased scheduling.
const RENDER_DEADLINE_SAFETY_HEADROOM: Duration = Duration::from_micros(700);
/// Minimum timer delay worth arming a `calloop::Timer` for (shorter delays render immediately).
const MIN_DEADLINE_TIMER_THRESHOLD: Duration = Duration::from_micros(250);
/// Grace window past an expected `VBlank` before dynamic triple buffering pre-renders frame #2.
const TRIPLE_BUFFER_MISSED_VBLANK_GRACE: Duration = Duration::from_micros(600);
/// Initial EWMA render-time estimate before the first frame completes.
const INITIAL_ESTIMATED_RENDER_TIME: Duration = Duration::from_micros(900);

/// Follow-up scheduling decision returned by [`RenderState::on_vblank`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum VBlankNextAction {
    /// No pending damage; CRTC is now idle.
    Idle,
    /// Damage accumulated while the flip was in flight; schedule the next frame (via `VBlank`
    /// deadline pacing or immediately for VRR/async).
    ScheduleNext,
    /// A triple-buffered `queued_frame` was just promoted to `pending_frame` by
    /// `DrmCompositor::frame_submitted()`; stay awaiting its `VBlank`.
    KeepWaitingForPromoted,
}

/// Per-output decoupled vblank & redraw scheduling state machine.
///
/// Each CRTC advances independently (`DP-1` at 240 Hz, `HDMI-A-1` at 100 Hz) with zero
/// cross-monitor pacing lock. Supports `VBlank`-phased render deadlines (lowest drag/input latency)
/// and GNOME Mutter-style dynamic triple buffering (up to 2 frames in flight in `DrmCompositor`
/// only when a heavy frame overruns a `VBlank`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum RenderState {
    /// No frame is queued, waiting for deadline, or waiting for a vblank on this CRTC.
    #[default]
    Idle,
    /// Output has pending damage and should render at the next dispatch flush.
    Scheduled,
    /// Output has pending damage waiting for its `VBlank`-phased render deadline timer to fire.
    WaitingForDeadline,
    /// One page flip is in flight on this CRTC (`DrmCompositor.pending_frame` is `Some`).
    WaitingForVBlank {
        /// Set when new damage/input arrived while the previous flip was still pending.
        dirty: bool,
    },
    /// One page flip is in flight AND a second pre-rendered frame is queued in
    /// `DrmCompositor.queued_frame` (dynamic triple buffering).
    WaitingForVBlankWithQueued {
        /// Set when even newer damage arrived after the queued frame was rendered.
        dirty: bool,
    },
}

impl RenderState {
    /// Returns `true` when at least one page flip is currently in flight on this CRTC.
    #[must_use]
    pub(crate) const fn is_flip_in_flight(self) -> bool {
        matches!(
            self,
            Self::WaitingForVBlank { .. } | Self::WaitingForVBlankWithQueued { .. }
        )
    }

    /// Marks this output dirty. Returns `true` when transitioning from `Idle` to `Scheduled`.
    pub(crate) const fn mark_dirty(&mut self) -> bool {
        match self {
            Self::Idle => {
                *self = Self::Scheduled;
                true
            }
            Self::Scheduled | Self::WaitingForDeadline => false,
            Self::WaitingForVBlank { dirty } | Self::WaitingForVBlankWithQueued { dirty } => {
                *dirty = true;
                false
            }
        }
    }

    /// Transitions `Idle` or `Scheduled` into `WaitingForDeadline` when deferring until just
    /// before the next predicted `VBlank`.
    pub(crate) const fn arm_deadline(&mut self) {
        if matches!(self, Self::Idle | Self::Scheduled) {
            *self = Self::WaitingForDeadline;
        }
    }

    /// Fires when the `VBlank`-phased render deadline timer expires.
    ///
    /// Returns `true` if the state transitioned from `WaitingForDeadline` to `Scheduled`.
    pub(crate) const fn on_deadline_fired(&mut self) -> bool {
        if matches!(self, Self::WaitingForDeadline) {
            *self = Self::Scheduled;
            true
        } else {
            false
        }
    }

    /// Transitions after `DrmCompositor::queue_frame` succeeds (supports both double-buffered
    /// submission and dynamic triple-buffered pre-queuing while a flip is already in flight).
    pub(crate) const fn on_frame_queued(&mut self) {
        match *self {
            Self::WaitingForVBlank { .. } => {
                *self = Self::WaitingForVBlankWithQueued { dirty: false };
            }
            _ => {
                *self = Self::WaitingForVBlank { dirty: false };
            }
        }
    }

    /// Transitions when `render_frame` produced an empty frame (no damage), preserving any
    /// already in-flight flip if this was a triple-buffer attempt.
    pub(crate) const fn on_empty_frame(&mut self) {
        match *self {
            Self::WaitingForVBlank { .. } => {
                *self = Self::WaitingForVBlank { dirty: false };
            }
            Self::WaitingForVBlankWithQueued { .. } => {}
            Self::Idle | Self::Scheduled | Self::WaitingForDeadline => {
                *self = Self::Idle;
            }
        }
    }

    /// Handles `DrmEvent::VBlank(crtc)` for this output.
    pub(crate) const fn on_vblank(&mut self) -> VBlankNextAction {
        match *self {
            Self::WaitingForVBlankWithQueued { dirty } => {
                *self = Self::WaitingForVBlank { dirty };
                VBlankNextAction::KeepWaitingForPromoted
            }
            Self::WaitingForVBlank { dirty: true } | Self::Scheduled | Self::WaitingForDeadline => {
                *self = Self::Scheduled;
                VBlankNextAction::ScheduleNext
            }
            Self::WaitingForVBlank { dirty: false } | Self::Idle => {
                *self = Self::Idle;
                VBlankNextAction::Idle
            }
        }
    }

    /// Recovers cleanly if `DrmCompositor::frame_submitted()` failed while promoting a queued frame.
    pub(crate) const fn on_vblank_submit_error(&mut self) {
        *self = Self::Scheduled;
    }

    /// Resets scheduling state (used when parking a CRTC or pausing the VT session).
    pub(crate) const fn reset(&mut self) {
        *self = Self::Idle;
    }
}

/// Computes how long to wait before starting a render so the compositor batches incoming commits
/// and 8K pointer motion right up to `next_vblank - render_margin` (lowest input-to-scanout lag).
///
/// Returns `None` when the output should render immediately:
/// - VRR or async tearing is active (no fixed `VBlank` target to wait for),
/// - waking from idle (`elapsed >= 1.5 * period`), or
/// - already inside the render deadline window (`remaining <= MIN_DEADLINE_TIMER_THRESHOLD`).
#[must_use]
pub(crate) fn compute_render_deadline_delay(
    now: Instant,
    last_vblank: Option<Instant>,
    refresh_period: Duration,
    estimated_render_time: Duration,
    vrr_active: bool,
    async_tearing: bool,
) -> Option<Duration> {
    if vrr_active || async_tearing || refresh_period.is_zero() {
        return None;
    }
    let last = last_vblank?;
    let elapsed = now.saturating_duration_since(last);
    let idle_cutoff = refresh_period.saturating_add(refresh_period / 2);
    if elapsed >= idle_cutoff {
        return None;
    }

    let max_margin = refresh_period.saturating_mul(3) / 4;
    let target_margin = estimated_render_time
        .saturating_add(RENDER_DEADLINE_SAFETY_HEADROOM)
        .max(MIN_RENDER_DEADLINE_MARGIN)
        .min(max_margin);

    let period_ns = refresh_period.as_nanos().max(1);
    let periods_ahead = u32::try_from(elapsed.as_nanos() / period_ns)
        .unwrap_or(1)
        .saturating_add(1);
    let next_vblank = last + refresh_period.saturating_mul(periods_ahead);
    let deadline = next_vblank.checked_sub(target_margin).unwrap_or(now);
    let wait = deadline.saturating_duration_since(now);
    (wait >= MIN_DEADLINE_TIMER_THRESHOLD).then_some(wait)
}

/// Updates the EWMA render-time estimate (alpha = 0.25) clamped to `[200µs, 8ms]`.
#[must_use]
pub(crate) fn update_render_time_ewma(prev: Duration, sample: Duration) -> Duration {
    let clamped = sample.clamp(Duration::from_micros(200), Duration::from_millis(8));
    let prev_us = prev.as_micros();
    let sample_us = clamped.as_micros();
    let blended_us = (prev_us.saturating_mul(3).saturating_add(sample_us)) / 4;
    Duration::from_micros(u64::try_from(blended_us).unwrap_or(8_000))
}

/// Distinguishes intentional user/idle DPMS sleep from transient physical link-loss (e.g. LG WOLED HPD drop).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum ParkReason {
    /// Parked explicitly via `gwmctl dpms off` / `DpmsToggle` or the idle DPMS timer.
    ///
    /// Ignores spurious udev HPD reconnect pulses; wakes on user input or `gwmctl dpms on`.
    UserOrIdle,
    /// Parked automatically because DRM reported connector disconnect / link-loss.
    ///
    /// Automatically wakes as soon as udev reports the connector `Connected` again.
    LinkLoss,
}

/// Pure, hardware-independent mode descriptor used for deterministic mode selection and testing.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct ModeSpec {
    /// Horizontal active pixels.
    pub(crate) width: u16,
    /// Vertical active pixels.
    pub(crate) height: u16,
    /// Refresh rate in millihertz (e.g. `240_000` for 240 Hz).
    pub(crate) refresh_mhz: u32,
    /// True if DRM flagged `DRM_MODE_TYPE_PREFERRED`.
    pub(crate) preferred: bool,
    /// True if DRM flagged `DRM_MODE_FLAG_INTERLACE`.
    pub(crate) interlaced: bool,
}

impl ModeSpec {
    fn from_drm_mode(mode: &DrmMode) -> Self {
        let (width, height) = mode.size();
        Self {
            width,
            height,
            refresh_mhz: drm_mode_refresh_mhz(mode),
            preferred: mode.mode_type().contains(ModeTypeFlags::PREFERRED),
            interlaced: mode.flags().contains(ModeFlags::INTERLACE),
        }
    }
}

/// Parsed EDID identification and physical size fields used to verify physical displays against
/// [`Topology`] and populate `wl_output` `PhysicalProperties`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct EdidInfo {
    /// 3-letter PNP manufacturer code (e.g. `"GSM"`, `"AOC"`).
    pub(crate) manufacturer_id: String,
    /// 3-letter PNP ID + 4-digit hex product code (e.g. `"GSM5C7C"`).
    pub(crate) pnp_id: String,
    /// Raw 16-bit little-endian EDID product code.
    pub(crate) product_code: u16,
    /// Optional ASCII monitor name from EDID descriptor `0xFC`.
    pub(crate) monitor_name: Option<String>,
    /// Optional ASCII serial string from EDID descriptor `0xFF`.
    pub(crate) serial_number: Option<String>,
    /// Optional physical display dimensions `(width_mm, height_mm)` parsed from EDID.
    pub(crate) physical_size_mm: Option<(u32, u32)>,
}

impl EdidInfo {
    /// Returns `true` when `expected` (from [`MonitorSpec::edid_id`]) matches the parsed EDID
    /// PNP ID, decimal/hex product code, monitor name, or serial number.
    #[must_use]
    pub(crate) fn matches_expected(&self, expected: &str) -> bool {
        let expected = expected.trim();
        if expected.is_empty() {
            return true;
        }
        if self.pnp_id.eq_ignore_ascii_case(expected) {
            return true;
        }
        let dec = self.product_code.to_string();
        if dec.eq_ignore_ascii_case(expected) {
            return true;
        }
        let hex = format!("{:04X}", self.product_code);
        if hex.eq_ignore_ascii_case(expected) {
            return true;
        }
        if self
            .monitor_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(expected))
        {
            return true;
        }
        self.serial_number
            .as_deref()
            .is_some_and(|serial| serial.eq_ignore_ascii_case(expected))
    }
}

/// Pure snapshot of a scanned DRM connector for diffing and matching.
#[derive(Clone, Debug)]
struct ScannedConnector {
    handle: connector::Handle,
    name: String,
    state: connector::State,
    size_mm: Option<(u32, u32)>,
    edid: Option<EdidInfo>,
    modes: Vec<DrmMode>,
    current_encoder: Option<smithay::reexports::drm::control::encoder::Handle>,
    encoders: Vec<smithay::reexports::drm::control::encoder::Handle>,
}

/// Connector connection transitions computed between successive DRM scans.
#[derive(Default)]
struct ConnectorScanDiff {
    disconnected: Vec<(connector::Handle, String)>,
}

/// Lightweight DRM connector scanner tracking connection transitions across udev hotplug events.
#[derive(Default)]
struct DrmScanner {
    known: HashMap<connector::Handle, (String, connector::State)>,
}

impl DrmScanner {
    fn scan(
        &mut self,
        drm: &DrmDevice,
        force_probe: bool,
    ) -> Result<(Vec<ScannedConnector>, ConnectorScanDiff), CompositorError> {
        let resources = drm
            .resource_handles()
            .map_err(|err| CompositorError::Drm(format!("failed to query DRM resources: {err}")))?;

        let mut all = Vec::with_capacity(resources.connectors().len());
        let mut diff = ConnectorScanDiff::default();

        for &handle in resources.connectors() {
            let info = match drm.get_connector(handle, force_probe) {
                Ok(info) => info,
                Err(err) => {
                    warn!(?handle, %err, "failed to query DRM connector info");
                    continue;
                }
            };
            let name = format!("{info}");
            let state = info.state();
            let edid = if state == connector::State::Connected {
                read_connector_edid(drm, handle)
            } else {
                None
            };
            let size_mm = if state == connector::State::Connected {
                info.size().filter(|&(w, h)| w > 0 && h > 0)
            } else {
                None
            };
            let scanned = ScannedConnector {
                handle,
                name: name.clone(),
                state,
                size_mm,
                edid,
                modes: info.modes().to_vec(),
                current_encoder: info.current_encoder(),
                encoders: info.encoders().to_vec(),
            };

            let prev_state = self
                .known
                .insert(handle, (name.clone(), state))
                .map(|p| p.1);
            if matches!(prev_state, Some(connector::State::Connected))
                && matches!(
                    state,
                    connector::State::Disconnected | connector::State::Unknown
                )
            {
                diff.disconnected.push((handle, name));
            }

            all.push(scanned);
        }

        Ok((all, diff))
    }
}

/// Guards DRM `VRR_ENABLED` transitions against the Smithay 0.7 `use_vrr` bug (where
/// `AtomicDrmSurface::use_vrr` tests stale `pending.vrr` before updating it, so an incompatible
/// transition only surfaces later as a `DrmCompositor::queue_frame` error).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct VrrGuardState {
    /// Last applied DRM `VRR_ENABLED` state.
    pub(crate) active: bool,
    /// `true` while a fresh `VRR_ENABLED = 1` transition has not yet survived a `queue_frame`.
    pub(crate) enable_pending_commit: bool,
    /// Latched `true` after a `queue_frame` error forced fallback to `VRR_ENABLED = 0`; clears
    /// automatically as soon as `want_vrr` becomes `false` (leaving fullscreen) to avoid
    /// 240 Hz enable/fail oscillation.
    pub(crate) fallback_latched: bool,
}

impl VrrGuardState {
    #[must_use]
    pub(crate) const fn new(active: bool) -> Self {
        Self {
            active,
            enable_pending_commit: false,
            fallback_latched: false,
        }
    }

    /// Computes the effective target `VRR_ENABLED` state given raw policy `want_vrr`, resetting
    /// any latched fallback once fullscreen exits (`want_vrr == false`).
    pub(crate) const fn desired_vrr(&mut self, want_vrr: bool) -> bool {
        if !want_vrr {
            self.fallback_latched = false;
            return false;
        }
        !self.fallback_latched
    }

    /// Records the outcome of calling `DrmCompositor::use_vrr(target)`.
    pub(crate) const fn on_use_vrr_result(&mut self, target: bool, actual_enabled: bool) {
        self.active = actual_enabled;
        self.enable_pending_commit = target && actual_enabled;
    }

    /// Marks the active VRR state healthy once `DrmCompositor::queue_frame` succeeds.
    pub(crate) const fn on_queue_frame_ok(&mut self) {
        self.enable_pending_commit = false;
    }

    /// Returns `true` when a `queue_frame` failure should trigger a graceful `use_vrr(false)`
    /// recovery fallback.
    #[must_use]
    pub(crate) const fn should_fallback_on_queue_failure(self) -> bool {
        self.active || self.enable_pending_commit
    }

    /// Records that `queue_frame` failed and we fell back to `use_vrr(false)`.
    pub(crate) const fn on_fallback_applied(&mut self, actual_enabled: bool) {
        self.active = actual_enabled;
        self.enable_pending_commit = false;
        self.fallback_latched = true;
    }
}

/// Probed DRM connector & CRTC property handles required for atomic HDR10 (`Colorspace=BT2020_RGB`
/// + `HDR_OUTPUT_METADATA` Static Metadata Type 1 + legacy `GAMMA_LUT=0` clear) switching on `DP-1`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct ConnectorHdrProps {
    connector: connector::Handle,
    crtc: crtc::Handle,
    colorspace_prop: property::Handle,
    colorspace_default: u64,
    colorspace_bt2020_rgb: u64,
    hdr_metadata_prop: property::Handle,
    gamma_lut_prop: Option<property::Handle>,
    degamma_lut_prop: Option<property::Handle>,
    ctm_prop: Option<property::Handle>,
}

/// Live DRM HDR10 connector state tracked per active output (zero per-frame ioctl churn).
#[derive(Copy, Clone, Debug, Default)]
struct ConnectorHdrState {
    props: Option<ConnectorHdrProps>,
    active: bool,
    active_blob_id: Option<u64>,
    active_light_levels: Option<(u16, u16)>,
    /// Latched when a DRM error rejects an HDR10 transition; cleared upon fullscreen exit
    /// so we gracefully stay in GLES SDR tone-mapping instead of stalling or spamming modesets.
    fallback_latched: bool,
}

impl ConnectorHdrState {
    fn new(props: Option<ConnectorHdrProps>) -> Self {
        Self {
            props,
            active: false,
            active_blob_id: None,
            active_light_levels: None,
            fallback_latched: false,
        }
    }

    fn build_atomic_req(
        props: ConnectorHdrProps,
        colorspace_val: u64,
        blob_val: property::Value<'static>,
    ) -> AtomicModeReq {
        let mut req = AtomicModeReq::new();
        req.add_raw_property(
            props.connector.into(),
            props.colorspace_prop,
            colorspace_val,
        );
        req.add_property(props.connector, props.hdr_metadata_prop, blob_val);
        // Ensure legacy console/fbcon CRTC LUTs never stay active (matches Mutter/KWin).
        if let Some(prop) = props.gamma_lut_prop {
            req.add_property(props.crtc, prop, property::Value::Blob(0));
        }
        if let Some(prop) = props.degamma_lut_prop {
            req.add_property(props.crtc, prop, property::Value::Blob(0));
        }
        if let Some(prop) = props.ctm_prop {
            req.add_property(props.crtc, prop, property::Value::Blob(0));
        }
        req
    }

    fn is_busy_error(err: &std::io::Error) -> bool {
        err.kind() == std::io::ErrorKind::ResourceBusy || err.raw_os_error() == Some(libc::EBUSY)
    }

    /// Only transitions on `SDR -> HDR10` (never re-modesets mid-video when already in HDR10).
    fn needs_hdr10_enable(&self) -> bool {
        self.props.is_some() && !self.fallback_latched && !self.active
    }

    fn needs_sdr_reset(&self, force: bool) -> bool {
        self.props.is_some() && (force || self.active || self.active_blob_id.is_some())
    }

    /// Stages `Colorspace=BT2020_RGB` + `HDR_OUTPUT_METADATA` + `GAMMA_LUT=0` on an **inactive**
    /// (`CRTC_ID=0`, `ACTIVE=0`, after `DrmCompositor::clear()`) connector so Smithay's very next
    /// `AtomicDrmSurface::commit()` brings `DP-1` cleanly from `ACTIVE=0 -> 1` directly into
    /// native HDR10 with the first PQ framebuffer (avoiding NVIDIA `NVKMS_IOCTL_SET_MODE` hangs on
    /// active DP 1.4 DSC heads).
    fn stage_hdr10_inactive(
        &mut self,
        fd: &DrmDeviceFd,
        metadata_bytes: [u8; DRM_HDR_OUTPUT_METADATA_LEN],
        light_levels: (u16, u16),
    ) -> Result<bool, CompositorError> {
        let Some(props) = self.props else {
            return Ok(false);
        };
        if self.fallback_latched || self.active {
            return Ok(false);
        }

        let _normal_prio = crate::rt::temporarily_drop_rt_priority();

        let blob_val = fd.create_property_blob(&metadata_bytes).map_err(|err| {
            CompositorError::Drm(format!("failed to create HDR_OUTPUT_METADATA blob: {err}"))
        })?;
        let property::Value::Blob(new_blob_id) = blob_val else {
            return Err(CompositorError::Drm(String::from(
                "create_property_blob did not return Value::Blob",
            )));
        };

        let req = Self::build_atomic_req(props, props.colorspace_bt2020_rgb, blob_val);
        if let Err(err) = fd.atomic_commit(AtomicCommitFlags::ALLOW_MODESET, req) {
            let _ = fd.destroy_property_blob(new_blob_id);
            return Err(CompositorError::Drm(format!(
                "inactive HDR10 property staging failed: {err}"
            )));
        }

        if let Some(old_blob) = self.active_blob_id.replace(new_blob_id)
            && old_blob != new_blob_id
        {
            let _ = fd.destroy_property_blob(old_blob);
        }
        self.active = true;
        self.active_light_levels = Some(light_levels);
        Ok(true)
    }

    /// Stages `Colorspace=Default` + `HDR_OUTPUT_METADATA=0` + `GAMMA_LUT=0` (pure 10-bit SDR).
    /// Call after `DrmCompositor::clear()` on live outputs, or directly during idle boot/park/exit.
    fn reset_to_sdr(&mut self, fd: &DrmDeviceFd, force: bool) -> Result<bool, CompositorError> {
        self.fallback_latched = false;
        let Some(props) = self.props else {
            return Ok(false);
        };
        if !force && !self.active && self.active_blob_id.is_none() {
            return Ok(false);
        }

        let _normal_prio = crate::rt::temporarily_drop_rt_priority();
        let req = Self::build_atomic_req(props, props.colorspace_default, property::Value::Blob(0));
        fd.atomic_commit(AtomicCommitFlags::ALLOW_MODESET, req)
            .map_err(|err| {
                CompositorError::Drm(format!("atomic SDR property restore failed: {err}"))
            })?;

        if let Some(old_blob) = self.active_blob_id.take() {
            let _ = fd.destroy_property_blob(old_blob);
        }
        self.active = false;
        self.active_light_levels = None;
        Ok(true)
    }
}

/// In-flight or currently scanning-out direct async page-flip framebuffer + retained client buffers.
struct InFlightAsyncFlip {
    /// Keeps the exported DRM framebuffer alive until replaced by a subsequent flip.
    _fb: GbmFramebuffer,
    /// Keeps sampled client Wayland buffers alive until scanout completes (`linux-drm-syncobj-v1`).
    retained: drm_syncobj::RetainedFrameBuffers,
}

/// Per-frame `wp-presentation` metadata queued in FIFO order (depth `<= 2` with triple buffering)
/// so each `DrmEvent::VBlank` completes the exact matching frame's presentation callbacks.
#[derive(Debug)]
struct InFlightPresentation {
    feedbacks: frame_pacing::PendingPresentationFeedbacks,
    direct_scanout: bool,
    is_async: bool,
}

/// Live DRM scanout surface owned by an active output.
#[allow(clippy::struct_excessive_bools)]
struct ActiveOutputSurface {
    compositor: GbmDrmCompositor,
    crtc: crtc::Handle,
    /// Connector VRR capability queried at modeset (`VRR_ENABLED` starts explicitly `0`).
    vrr_support: VrrSupport,
    /// Tracked DRM `VRR_ENABLED` state and Smithay 0.7 `use_vrr` failure-recovery guard.
    vrr: VrrGuardState,
    /// Tracked DRM HDR10 connector state (`DP-1` only; starts explicitly SDR).
    hdr: ConnectorHdrState,
    /// Last `CompositorState::hdr_render_generation` applied to this output's damage tracker.
    applied_hdr_generation: u64,
    /// Active `wp-tearing-control-v1` async presentation hint on this output.
    async_tearing_requested: bool,
    /// Primary plane `FB_ID` property handle probed at modeset for atomic async page flips.
    primary_fb_id_prop: Option<property::Handle>,
    /// Latched when a non-transient async flip ioctl error occurs; reset on tearing/fullscreen change.
    async_fallback_latched: bool,
    /// Direct async page flip currently in flight awaiting `DrmEvent::VBlank`.
    pending_async_flip: Option<InFlightAsyncFlip>,
    /// Last completed async page flip still scanning out until superseded by the next flip.
    current_async_flip: Option<InFlightAsyncFlip>,
    /// FIFO queue of drained `wp-presentation` callbacks matching in-flight / queued frames.
    pending_presentations: VecDeque<InFlightPresentation>,
    /// Fallback monotonic vblank sequence counter when kernel metadata omits sequence numbers.
    presentation_seq: u64,
    /// Active DRM mode refresh rate in millihertz (used for `wp-presentation` & `VBlank` pacing).
    mode_refresh_mhz: u32,
    /// Monotonic timestamp of the most recent `DrmEvent::VBlank` on this CRTC.
    last_vblank_at: Option<Instant>,
    /// Exponentially weighted moving average of CPU+GLES frame preparation time.
    estimated_render_time: Duration,
    /// Latched when a hardware cursor-plane commit fails with a DRM error; falls back cleanly
    /// to GLES cursor compositing for the remainder of this output's modeset.
    cursor_plane_fallback: bool,
    /// Whether the most recently prepared frame placed a cursor element on the hardware plane.
    last_frame_used_cursor_plane: bool,
}

/// Per-[`OutputId`] hardware state tracked inside [`UdevLoopData`].
#[derive(Default)]
struct OutputSlot {
    active: Option<ActiveOutputSurface>,
    render_state: RenderState,
    /// `true` when non-cursor scene contents (windows, layers, borders, shaders, HDR) changed
    /// since the last render; `false` allows cursor-only moves to skip rebuilding the offscreen
    /// post-process FBO completely.
    scene_dirty: bool,
    park_reason: Option<ParkReason>,
    /// Persistent one-shot `VBlank`-phased render deadline `timerfd` (registered once per output
    /// in `calloop` for zero per-frame source insert/remove churn).
    render_deadline_timer: Option<PointerCoalesceTimer>,
    /// Persistent one-shot dynamic triple-buffering watchdog `timerfd` (registered once per output
    /// in `calloop` for zero per-frame source insert/remove churn).
    triple_buffer_timer: Option<PointerCoalesceTimer>,
    /// One-shot refresh-paced timer delivering fallback `wl_surface::frame` callbacks
    /// when a client commits bare frame callbacks or `DrmCompositor::render_frame` is empty.
    frame_callback_timer: Option<RegistrationToken>,
    /// One-shot timer scheduling the first frame (or retry) right after a non-blocking DRM
    /// HDR10/SDR connector flip completes on `DP-1`.
    hdr_retry_timer: Option<RegistrationToken>,
    /// Set when `DP-1` deferred an HDR transition because another output on `card1` (`HDMI-A-1`)
    /// had an in-flight flip on the shared GPU EVO channel.
    hdr_waiting_other_vblank: bool,
    /// Recycled post-vblank buffer holder avoiding per-frame allocations at 240 Hz.
    spare_retained_buffers: drm_syncobj::RetainedFrameBuffers,
}

/// Zeroed `itimerspec` that disarms a `timerfd` and clears any unread kernel expiration count.
const DISARM_TIMER_SPEC: Itimerspec = Itimerspec {
    it_interval: Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    },
    it_value: Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    },
};

/// Persistent one-shot `CLOCK_MONOTONIC` `timerfd` registered once in `calloop` for 8000 Hz
/// desktop pointer coalescing.
///
/// Re-arming and disarming via `timerfd_settime` eliminates per-burst `calloop::Timer`
/// `insert_source`/`remove` churn (and the resulting `Received an event for non-existent source`
/// warning flood when a 1 ms timer expires in the same `epoll_wait` batch as `libinput`), with
/// zero steady-state heap allocations.
struct PointerCoalesceTimer {
    fd: Arc<OwnedFd>,
    armed: bool,
}

impl PointerCoalesceTimer {
    /// Creates a new disarmed non-blocking monotonic `timerfd`.
    fn new() -> Result<Self, CompositorError> {
        let fd = timerfd_create(
            TimerfdClockId::Monotonic,
            TimerfdFlags::CLOEXEC | TimerfdFlags::NONBLOCK,
        )
        .map_err(|err| {
            CompositorError::EventLoop(format!("failed to create pointer coalesce timerfd: {err}"))
        })?;
        Ok(Self {
            fd: Arc::new(fd),
            armed: false,
        })
    }

    /// Returns a persistent level-triggered `calloop` source sharing the underlying `timerfd`.
    fn event_source(&self) -> Generic<Arc<OwnedFd>> {
        Generic::new(Arc::clone(&self.fd), Interest::READ, Mode::Level)
    }

    /// Returns `true` while a one-shot flush timeout is currently armed.
    #[must_use]
    const fn is_armed(&self) -> bool {
        self.armed
    }

    /// Arms a one-shot flush timeout after `delay_us` microseconds (clamped to `>= 1 µs`).
    ///
    /// No-op when already armed so high-rate 8K reports within an active coalescing window make
    /// zero syscalls.
    fn arm(&mut self, delay_us: u64) -> Result<(), Errno> {
        if self.armed {
            return Ok(());
        }
        let spec = oneshot_timer_spec(delay_us);
        timerfd_settime(&self.fd, TimerfdTimerFlags::empty(), &spec)?;
        self.armed = true;
        Ok(())
    }

    /// Arms or re-arms a one-shot timeout after `delay`, replacing any previously armed deadline
    /// with a single `timerfd_settime` syscall and zero `calloop` source churn.
    fn rearm_duration(&mut self, delay: Duration) -> Result<(), Errno> {
        let delay_us = u64::try_from(delay.as_micros()).unwrap_or(u64::MAX).max(1);
        let spec = oneshot_timer_spec(delay_us);
        timerfd_settime(&self.fd, TimerfdTimerFlags::empty(), &spec)?;
        self.armed = true;
        Ok(())
    }

    /// Disarms any pending one-shot timeout and clears unread kernel expirations.
    ///
    /// No-op when not armed (zero syscalls).
    fn cancel(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        if let Err(err) = timerfd_settime(&self.fd, TimerfdTimerFlags::empty(), &DISARM_TIMER_SPEC)
        {
            warn!(?err, "failed to disarm pointer coalescing timerfd");
        }
    }

    /// Drains any unread kernel expiration count from the persistent `timerfd`.
    ///
    /// Returns `true` only when a genuine expiration for the currently armed timeout was consumed.
    /// If the timer was already disarmed (or disarmed and re-armed) earlier in the same
    /// `epoll_wait` batch, the non-blocking read yields `EAGAIN` and returns `false` without
    /// disturbing `self.armed`.
    fn consume_expiration(&mut self) -> bool {
        let mut buf = [0_u8; 8];
        loop {
            match rustix_read(&self.fd, &mut buf) {
                Ok(8) => {
                    let expirations = u64::from_ne_bytes(buf);
                    if expirations > 0 {
                        let was_armed = self.armed;
                        self.armed = false;
                        return was_armed;
                    }
                    return false;
                }
                Ok(_) => {
                    self.armed = false;
                    return false;
                }
                Err(Errno::INTR) => {}
                Err(Errno::AGAIN) => return false,
                Err(err) => {
                    warn!(?err, "failed to read pointer coalescing timerfd");
                    self.armed = false;
                    return false;
                }
            }
        }
    }
}

/// Builds a one-shot relative `Itimerspec` for `delay_us` microseconds (clamped to `>= 1 µs`).
#[must_use]
fn oneshot_timer_spec(delay_us: u64) -> Itimerspec {
    let clamped_us = delay_us.max(1);
    let secs = i64::try_from(clamped_us / 1_000_000).unwrap_or(i64::MAX);
    let nanos = i64::try_from((clamped_us % 1_000_000) * 1_000).unwrap_or(999_999_000);
    Itimerspec {
        it_interval: Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
        it_value: Timespec {
            tv_sec: secs,
            tv_nsec: nanos,
        },
    }
}

/// Top-level `calloop` state for the native DRM/KMS + `libseat` + `libinput` backend.
struct UdevLoopData {
    state: CompositorState,
    display: Display<CompositorState>,
    session: LibSeatSession,
    session_active: bool,
    drm_device: DrmDevice,
    drm_node: DrmNode,
    /// Probed kernel DRM async page-flip capabilities (`AtomicASyncPageFlip` / `ASyncPageFlip`).
    async_flip_support: tearing_control::AsyncPageFlipSupport,
    /// Shared GBM device for hardware DRM cursor-plane buffer allocation.
    gbm: GbmDevice<DrmDeviceFd>,
    allocator: GbmAllocator<DrmDeviceFd>,
    exporter: GbmFramebufferExporter<DrmDeviceFd>,
    renderer: GlesRenderer,
    libinput_context: Libinput,
    input_devices: Vec<LibinputDevice>,
    scanner: DrmScanner,
    outputs: SecondaryMap<OutputId, OutputSlot>,
    loop_handle: LoopHandle<'static, Self>,
    idle_timer_token: Option<RegistrationToken>,
    /// One-shot wakeup timer for the earliest pending `wp-commit-timing-v1` deadline.
    commit_timer_token: Option<RegistrationToken>,
    /// Monotonic origin timestamp for zero-allocation microsecond coalescing timestamps.
    loop_started_at: Instant,
    /// Lossless <=1000 Hz desktop pointer motion coalescer for 8000 Hz HID mice (bypassed 100%
    /// when `PointerConstraint::Locked` is active for FPS games).
    pointer_coalescer: DesktopPointerCoalescer,
    /// Persistent `timerfd` flushing deferred desktop pointer deltas within <= 1 ms when mouse
    /// motion stops mid-window (registered once at loop startup; zero source churn).
    pointer_coalesce_timer: PointerCoalesceTimer,
    /// Timestamp of the last genuine user input event (avoids `calloop::Timer` churn on mouse motion).
    last_input_at: Instant,
    applied_config_generation: u64,
    /// Shared per-window border & backdrop ID cache for [`OutputDamageTracker`] stability.
    render_cache: RenderCache,
    /// Reusable per-frame raw element buffer avoiding top-level heap allocations at 240 Hz.
    elements_buf: Vec<GwmRenderElement>,
    /// Reusable per-frame `[cursor..., PostProcessElement]` buffer so the hardware cursor plane
    /// stays active above per-output GLES post-processing shaders with zero per-frame allocations.
    post_elements_buf: Vec<GwmRenderElement>,
    /// Reusable scratch buffer for `flush_scheduled_outputs` (zero per-frame heap allocations).
    scheduled_outputs_buf: Vec<OutputId>,
}

xwayland::delegate_xwm_backend!(UdevLoopData, state, |data: &mut Self| {
    apply_pending_redraw(data);
});

/// Probes DRM driver async page-flip capabilities (`DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP` and
/// `DRM_CAP_ASYNC_PAGE_FLIP`) once at device startup.
fn probe_async_page_flip_support(drm_device: &DrmDevice) -> tearing_control::AsyncPageFlipSupport {
    let atomic_async = drm_device
        .get_driver_capability(DriverCapability::AtomicASyncPageFlip)
        .is_ok_and(|val| val != 0);
    let legacy_async = drm_device
        .get_driver_capability(DriverCapability::ASyncPageFlip)
        .is_ok_and(|val| val != 0);
    tearing_control::AsyncPageFlipSupport {
        atomic_async,
        legacy_async,
    }
}

/// Probes the `FB_ID` property handle on `plane_handle` for atomic async page-flip submission.
fn probe_plane_fb_id_prop(
    drm_device: &DrmDevice,
    plane_handle: plane::Handle,
) -> Option<property::Handle> {
    let props = drm_device.get_properties(plane_handle).ok()?;
    for &prop_handle in props.as_props_and_values().0 {
        if let Ok(info) = drm_device.get_property(prop_handle)
            && info.name().to_str() == Ok("FB_ID")
        {
            return Some(prop_handle);
        }
    }
    None
}

/// Initialized DRM + GBM + EGL/GLES stack bound to `/dev/dri/card1`.
struct Card1Graphics {
    drm_device: DrmDevice,
    drm_notifier: smithay::backend::drm::DrmDeviceNotifier,
    drm_node: DrmNode,
    async_flip_support: tearing_control::AsyncPageFlipSupport,
    gbm: GbmDevice<DrmDeviceFd>,
    allocator: GbmAllocator<DrmDeviceFd>,
    exporter: GbmFramebufferExporter<DrmDeviceFd>,
    renderer: GlesRenderer,
}

/// Opens `/dev/dri/card1` via `libseat` and initializes DRM, GBM, EGL, and GLES.
fn open_card1_graphics(
    session: &mut LibSeatSession,
    target_gpu_path: &Path,
) -> Result<Card1Graphics, CompositorError> {
    let owned_fd = session
        .open(
            target_gpu_path,
            OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
        )
        .map_err(|err| {
            CompositorError::Drm(format!(
                "failed to open DRM device {} via libseat: {err}",
                target_gpu_path.display()
            ))
        })?;
    let drm_fd = DrmDeviceFd::new(DeviceFd::from(owned_fd));
    let (drm_device, drm_notifier) = DrmDevice::new(drm_fd.clone(), false).map_err(|err| {
        CompositorError::Drm(format!(
            "failed to initialize DrmDevice on {}: {err}",
            target_gpu_path.display()
        ))
    })?;

    let drm_node = DrmNode::from_file(drm_fd.as_fd())
        .map_err(|err| CompositorError::Drm(format!("failed to resolve primary DrmNode: {err}")))?;
    let render_node = drm_node
        .node_with_type(NodeType::Render)
        .transpose()
        .ok()
        .flatten()
        .unwrap_or(drm_node);
    let async_flip_support = probe_async_page_flip_support(&drm_device);
    info!(
        primary_node = ?drm_node.dev_path(),
        render_node = ?render_node.dev_path(),
        atomic = drm_device.is_atomic(),
        atomic_async_page_flip = async_flip_support.atomic_async,
        legacy_async_page_flip = async_flip_support.legacy_async,
        "initialized card1 DRM device"
    );

    let gbm = GbmDevice::new(drm_fd)
        .map_err(|err| CompositorError::Gbm(format!("failed to initialize GbmDevice: {err}")))?;
    let egl_display = create_egl_display(gbm.clone())?;
    let egl_context = match EGLContext::new_with_priority(&egl_display, ContextPriority::High) {
        Ok(ctx) => {
            info!("created high-priority EGL context (EGL_IMG_context_priority=High)");
            ctx
        }
        Err(err) => {
            warn!(
                ?err,
                "high-priority EGL context rejected; falling back to default priority"
            );
            EGLContext::new(&egl_display).map_err(|fallback_err| {
                CompositorError::Egl(format!("failed to create EGLContext: {fallback_err}"))
            })?
        }
    };
    let renderer = create_gles_renderer(egl_context)?;

    let allocator = GbmAllocator::new(
        gbm.clone(),
        GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
    );
    // Pass the resolved render node (`renderD128`) as `import_node` so `DrmCompositor` can
    // import client DMA-BUFs for zero-copy primary-plane Direct Scanout on `DP-1` whenever
    // `FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT` is enabled.
    let render_node_for_scanout = dmabuf::resolve_render_node(drm_node);
    let exporter = GbmFramebufferExporter::new(gbm.clone(), Some(render_node_for_scanout));

    Ok(Card1Graphics {
        drm_device,
        drm_notifier,
        drm_node,
        async_flip_support,
        gbm,
        allocator,
        exporter,
        renderer,
    })
}

/// Runs the native DRM/KMS + `libseat` + `libinput` compositor on `/dev/dri/card1` until exit.
#[allow(clippy::too_many_lines)]
pub(crate) fn run(options: &RuntimeOptions) -> Result<(), CompositorError> {
    let (mut session, session_notifier) = LibSeatSession::new().map_err(|err| {
        CompositorError::Session(format!("failed to open libseat session: {err}"))
    })?;
    let seat_name = session.seat();
    let session_active = session.is_active();
    info!(seat = %seat_name, session_active, "opened libseat session");

    let udev_backend = UdevBackend::new(&seat_name)
        .map_err(|err| CompositorError::Udev(format!("failed to create udev backend: {err}")))?;
    let target_gpu_path = find_target_drm_device(&udev_backend)?;
    info!(path = %target_gpu_path.display(), "selected target DRM device");

    let Card1Graphics {
        drm_device,
        drm_notifier,
        drm_node,
        async_flip_support,
        gbm,
        allocator,
        exporter,
        mut renderer,
    } = open_card1_graphics(&mut session, &target_gpu_path)?;

    let mut display = Display::<CompositorState>::new()
        .map_err(|err| CompositorError::Wayland(err.to_string()))?;
    let display_handle = display.handle();
    let wayland_fd = display
        .backend()
        .poll_fd()
        .try_clone_to_owned()
        .map_err(|err| CompositorError::Wayland(err.to_string()))?;

    let socket = ListeningSocketSource::new_auto()
        .map_err(|err| CompositorError::Wayland(err.to_string()))?;
    let socket_name = socket.socket_name().to_os_string();

    let (scanner, initial_scanned, topology) = scan_initial_topology(&drm_device)?;
    let mut state = CompositorState::new(display_handle, topology, socket_name, options)?;
    let ipc_socket_path = state.ipc_socket_path.clone();

    init_card1_protocols(&mut state, drm_node, &drm_device, &renderer);

    let mut libinput_context =
        Libinput::new_with_udev(LibinputSessionInterface::from(session.clone()));
    libinput_context
        .udev_assign_seat(&seat_name)
        .map_err(|()| {
            CompositorError::Libinput(format!("failed to assign libinput udev seat '{seat_name}'"))
        })?;
    let libinput_backend = LibinputInputBackend::new(libinput_context.clone());

    let mut event_loop: EventLoop<'static, UdevLoopData> =
        EventLoop::try_new().map_err(|err| CompositorError::EventLoop(err.to_string()))?;
    let loop_handle = event_loop.handle();
    let pointer_coalesce_timer = PointerCoalesceTimer::new()?;
    let protocol_loop_fd = state.clone_protocol_loop_fd()?;

    register_event_sources(
        &loop_handle,
        socket,
        wayland_fd,
        protocol_loop_fd,
        &ipc_socket_path,
        session_notifier,
        drm_notifier,
        udev_backend,
        libinput_backend,
        pointer_coalesce_timer.event_source(),
    )?;

    maybe_start_xwayland(options, &mut state, &loop_handle);

    let mut outputs = SecondaryMap::new();
    for (output_id, _) in state.core.topology.iter() {
        let deadline_timer = PointerCoalesceTimer::new()?;
        let triple_timer = PointerCoalesceTimer::new()?;
        loop_handle
            .insert_source(deadline_timer.event_source(), move |_, _, data| {
                handle_render_deadline_timer(data, output_id);
                Ok(PostAction::Continue)
            })
            .map_err(|err| CompositorError::EventLoop(err.to_string()))?;
        loop_handle
            .insert_source(triple_timer.event_source(), move |_, _, data| {
                handle_triple_buffer_timer(data, output_id);
                Ok(PostAction::Continue)
            })
            .map_err(|err| CompositorError::EventLoop(err.to_string()))?;
        outputs.insert(
            output_id,
            OutputSlot {
                render_deadline_timer: Some(deadline_timer),
                triple_buffer_timer: Some(triple_timer),
                ..OutputSlot::default()
            },
        );
    }

    let applied_config_generation = state.config_generation;
    let mut render_cache = RenderCache::new();
    render_cache.precompile_shaders(&mut renderer);
    let mut loop_data = UdevLoopData {
        state,
        display,
        session,
        session_active,
        drm_device,
        drm_node,
        async_flip_support,
        gbm,
        allocator,
        exporter,
        renderer,
        libinput_context,
        input_devices: Vec::new(),
        scanner,
        outputs,
        loop_handle,
        idle_timer_token: None,
        commit_timer_token: None,
        loop_started_at: Instant::now(),
        pointer_coalescer: DesktopPointerCoalescer::default(),
        pointer_coalesce_timer,
        last_input_at: Instant::now(),
        applied_config_generation,
        render_cache,
        elements_buf: Vec::with_capacity(64),
        post_elements_buf: Vec::with_capacity(8),
        scheduled_outputs_buf: Vec::with_capacity(4),
    };

    initial_modeset(&mut loop_data, &initial_scanned)?;
    arm_idle_timer(&mut loop_data);

    let run_result = run_event_loop(&mut event_loop, &mut loop_data);
    teardown_outputs(&mut loop_data);
    loop_data.state.shutdown();
    run_result?;

    info!("gwm native udev/DRM compositor shut down cleanly");
    Ok(())
}

/// Starts `XWayland` when enabled by CLI options, degrading gracefully without panicking on error.
fn maybe_start_xwayland(
    options: &RuntimeOptions,
    state: &mut CompositorState,
    loop_handle: &LoopHandle<'static, UdevLoopData>,
) {
    if !options.xwayland {
        return;
    }
    match xwayland::start_xwayland(
        &state.display_handle,
        loop_handle,
        |data: &mut UdevLoopData| &mut data.state,
        |data: &mut UdevLoopData| {
            schedule_all_active_outputs(data);
        },
    ) {
        Ok(display) => {
            state.protocols.xwayland.set_pending_display(display);
        }
        Err(err) => {
            warn!(%err, "failed to start XWayland on native udev backend; continuing without X11 support");
        }
    }
}

/// Starts autostart commands, schedules the initial scanout frame, and drives the `calloop` loop.
fn run_event_loop(
    event_loop: &mut EventLoop<'static, UdevLoopData>,
    loop_data: &mut UdevLoopData,
) -> Result<(), CompositorError> {
    let loop_signal = event_loop.get_signal();
    let display_name = loop_data.state.socket_name.to_string_lossy().into_owned();
    info!(
        wayland_display = %display_name,
        gwm_socket = %loop_data.state.ipc_socket_path.display(),
        "gwm native udev/DRM compositor ready on card1"
    );

    loop_data.state.run_autostart();
    let startup_loop_handle = event_loop.handle();
    loop_data
        .state
        .schedule_startup_apps(&startup_loop_handle, |data| &mut data.state);
    schedule_all_active_outputs(loop_data);
    flush_scheduled_outputs(loop_data);

    let loop_result = event_loop
        .run(None, loop_data, |data| {
            let iter_started = Instant::now();
            data.state.cleanup_dead_windows();
            layer_shell::cleanup_dead_layers(&mut data.state);
            data.render_cache.prune(&data.state);

            let t_dispatch = Instant::now();
            if let Err(err) = data.display.dispatch_clients(&mut data.state) {
                error!(?err, "failed to dispatch wayland clients");
            }
            let dispatch_ms = t_dispatch.elapsed().as_secs_f64() * 1_000.0;

            let t_drain = Instant::now();
            drain_protocol_queues(data);
            drain_pending_backend_actions(data);
            sync_live_config_if_reloaded(data);
            let drain_ms = t_drain.elapsed().as_secs_f64() * 1_000.0;

            let t_redraw = Instant::now();
            apply_pending_redraw(data);
            let redraw_ms = t_redraw.elapsed().as_secs_f64() * 1_000.0;

            let t_flush_out = Instant::now();
            flush_scheduled_outputs(data);
            let flush_out_ms = t_flush_out.elapsed().as_secs_f64() * 1_000.0;

            let t_flush_clients = Instant::now();
            if let Err(err) = data.display.flush_clients() {
                error!(?err, "failed to flush wayland clients");
            }
            let flush_clients_ms = t_flush_clients.elapsed().as_secs_f64() * 1_000.0;

            let total_elapsed = iter_started.elapsed();
            if total_elapsed >= SLOW_STALL_WARN_THRESHOLD {
                warn!(
                    total_ms = total_elapsed.as_secs_f64() * 1_000.0,
                    dispatch_ms,
                    drain_ms,
                    redraw_ms,
                    flush_out_ms,
                    flush_clients_ms,
                    "slow udev event-loop post-dispatch stall"
                );
            }
            if !data.state.running {
                loop_signal.stop();
            }
        })
        .map_err(|err| CompositorError::EventLoop(err.to_string()));

    // Always restore DP-1 to pure SDR before exiting so the next session/TTY never inherits HDR10.
    reset_all_outputs_hdr_to_sdr(loop_data);
    loop_result
}

/// Registers `zwp_linux_dmabuf_v1` v4/v5 feedback (targeting `renderD128`) and `linux-drm-syncobj-v1`.
fn init_card1_protocols(
    state: &mut CompositorState,
    drm_node: DrmNode,
    drm_device: &DrmDevice,
    renderer: &GlesRenderer,
) {
    match dmabuf::init_dmabuf_feedback(state, drm_node, renderer.dmabuf_formats()) {
        Ok(reg) => {
            info!(
                render_node = ?reg.render_node().dev_path(),
                "registered card1 zwp_linux_dmabuf_v1 feedback"
            );
        }
        Err(err) => {
            warn!(
                %err,
                "failed to initialize zwp_linux_dmabuf_v1 feedback; continuing with wl_shm"
            );
        }
    }
    let syncobj_enabled = drm_syncobj::init_drm_syncobj(state, drm_device.device_fd());
    info!(
        syncobj_enabled,
        "configured card1 dmabuf and explicit sync protocols"
    );
}

/// Minimal safe wrapper around `EGLDisplay::new` with documented invariants.
#[allow(unsafe_code)]
fn create_egl_display(gbm: GbmDevice<DrmDeviceFd>) -> Result<EGLDisplay, CompositorError> {
    // SAFETY: Smithay exclusively creates and owns the `EGLDisplay` for this `GbmDevice`;
    // no external code calls `eglGetPlatformDisplay` or `eglTerminate` on it.
    unsafe { EGLDisplay::new(gbm) }
        .map_err(|err| CompositorError::Egl(format!("failed to create EGLDisplay: {err}")))
}

/// Minimal safe wrapper around `GlesRenderer::new` with documented invariants.
#[allow(unsafe_code)]
fn create_gles_renderer(context: EGLContext) -> Result<GlesRenderer, CompositorError> {
    // SAFETY: `context` is freshly created, unshared, and owned exclusively by this renderer.
    unsafe { GlesRenderer::new(context) }
        .map_err(|err| CompositorError::Egl(format!("failed to initialize GlesRenderer: {err}")))
}

/// Registers all `calloop` event sources for the native `udev` backend.
#[allow(clippy::too_many_arguments)]
fn register_event_sources(
    loop_handle: &LoopHandle<'static, UdevLoopData>,
    socket: ListeningSocketSource,
    wayland_fd: OwnedFd,
    protocol_loop_fd: OwnedFd,
    ipc_socket_path: &Path,
    session_notifier: smithay::backend::session::libseat::LibSeatSessionNotifier,
    drm_notifier: smithay::backend::drm::DrmDeviceNotifier,
    udev_backend: UdevBackend,
    libinput_backend: LibinputInputBackend,
    pointer_coalesce_source: Generic<Arc<OwnedFd>>,
) -> Result<(), CompositorError> {
    // 1. Accept incoming Wayland clients on WAYLAND_DISPLAY.
    loop_handle
        .insert_source(socket, |client_stream, (), data| {
            data.state.accept_client(client_stream);
        })
        .map_err(|err| CompositorError::EventLoop(err.to_string()))?;

    // 2. Dispatch Wayland client messages whenever the display fd becomes readable.
    loop_handle
        .insert_source(
            Generic::new(wayland_fd, Interest::READ, Mode::Level),
            |_, _, data| {
                if let Err(err) = data.display.dispatch_clients(&mut data.state) {
                    error!(?err, "failed to dispatch wayland client requests");
                }
                drain_protocol_queues(data);
                apply_pending_redraw(data);
                Ok(PostAction::Continue)
            },
        )
        .map_err(|err| CompositorError::EventLoop(err.to_string()))?;

    // 2b. Dispatch nested protocol `calloop` (`ext-idle-notify-v1` timers & `wp-security-context-v1`
    //     sandbox socket listeners) whenever its epoll fd becomes readable.
    loop_handle
        .insert_source(
            Generic::new(protocol_loop_fd, Interest::READ, Mode::Level),
            |_, _, data| {
                data.state.dispatch_protocol_loop();
                Ok(PostAction::Continue)
            },
        )
        .map_err(|err| CompositorError::EventLoop(err.to_string()))?;

    // 3. Bind non-blocking Unix domain socket IPC server (`GWM_SOCKET`) into calloop.
    ipc::register_ipc_sources(
        loop_handle,
        ipc_socket_path,
        |data: &mut UdevLoopData| &mut data.state,
        |data: &mut UdevLoopData| {
            drain_pending_backend_actions(data);
            sync_live_config_if_reloaded(data);
            apply_pending_redraw(data);
        },
    )?;

    // 4. Session pause / activate (VT switching via libseat).
    loop_handle
        .insert_source(session_notifier, |event, (), data| {
            handle_session_event(data, event);
        })
        .map_err(|err| CompositorError::EventLoop(err.to_string()))?;

    // 5. Decoupled per-CRTC DRM VBlank / page-flip completion notifications.
    loop_handle
        .insert_source(drm_notifier, |event, metadata, data| {
            handle_drm_event(data, event, *metadata);
        })
        .map_err(|err| CompositorError::EventLoop(err.to_string()))?;

    // 6. Udev DRM hotplug / link-change notifications (filtered to `/dev/dri/card1`).
    loop_handle
        .insert_source(udev_backend, |event, (), data| {
            handle_udev_event(data, event);
        })
        .map_err(|err| CompositorError::EventLoop(err.to_string()))?;

    // 7. Native libinput keyboard & pointer events.
    loop_handle
        .insert_source(libinput_backend, |event, (), data| {
            handle_libinput_event(data, event);
        })
        .map_err(|err| CompositorError::EventLoop(err.to_string()))?;

    // 8. Persistent one-shot timerfd flushing deferred 8K desktop pointer coalescing deltas
    //    without per-burst calloop source insert/remove churn.
    loop_handle
        .insert_source(pointer_coalesce_source, |_, _, data| {
            handle_pointer_coalesce_timer(data);
            Ok(PostAction::Continue)
        })
        .map_err(|err| CompositorError::EventLoop(err.to_string()))?;

    Ok(())
}

/// Locates `/dev/dri/card1` from the initial `udev` device snapshot, logging and ignoring
/// any non-target DRM nodes.
fn find_target_drm_device(
    udev_backend: &UdevBackend,
) -> Result<std::path::PathBuf, CompositorError> {
    let mut matched = None;
    for (dev_id, path) in udev_backend.device_list() {
        if is_target_drm_node(path) {
            matched = Some(path.to_path_buf());
        } else {
            info!(
                dev_id,
                path = %path.display(),
                target = TARGET_DRM_NODE_NAME,
                "ignoring non-target DRM node"
            );
        }
    }

    matched.ok_or_else(|| {
        CompositorError::Udev(format!(
            "target DRM node /dev/dri/{TARGET_DRM_NODE_NAME} not found on seat"
        ))
    })
}

/// Returns `true` strictly for the fixed target DRM primary node (`card1`).
#[must_use]
pub(crate) fn is_target_drm_node(path: &Path) -> bool {
    path.file_name().and_then(OsStr::to_str) == Some(TARGET_DRM_NODE_NAME)
}

/// Performs the initial forced DRM connector scan and populates discovered physical dimensions
/// (mm) and EDID make/model into `Topology::hardware_default()` before publishing `wl_output`s.
fn scan_initial_topology(
    drm_device: &DrmDevice,
) -> Result<(DrmScanner, Vec<ScannedConnector>, Topology), CompositorError> {
    let mut scanner = DrmScanner::default();
    let (connectors, _) = scanner.scan(drm_device, true)?;
    let mut topology = Topology::hardware_default();
    apply_scanned_physical_info(&mut topology, &connectors);
    Ok((scanner, connectors, topology))
}

/// Populates discovered DRM/EDID physical dimensions (mm) and make/model into `topology`
/// before `CompositorState::new` publishes initial `wl_output` globals.
fn apply_scanned_physical_info(topology: &mut Topology, scanned: &[ScannedConnector]) {
    for conn in scanned {
        if conn.state != connector::State::Connected {
            continue;
        }
        let Some((output_id, _)) = match_connector_to_topology(topology, &conn.name) else {
            continue;
        };
        let physical = resolve_output_physical_info(conn.size_mm, conn.edid.as_ref());
        if !physical.is_empty() {
            let _ = topology.set_physical_info(output_id, physical);
        }
    }
}

/// Brings up matched outputs from `Topology::hardware_default()` using the startup connector scan.
fn initial_modeset(
    data: &mut UdevLoopData,
    scanned: &[ScannedConnector],
) -> Result<(), CompositorError> {
    let resources = data
        .drm_device
        .resource_handles()
        .map_err(|err| CompositorError::Drm(format!("failed to query DRM resources: {err}")))?;

    let mut matched_ids = Vec::new();
    for conn in scanned {
        let Some((output_id, spec)) =
            match_connector_to_topology(&data.state.core.topology, &conn.name)
        else {
            debug!(connector = %conn.name, state = ?conn.state, "ignoring unmatched DRM connector");
            continue;
        };
        matched_ids.push(output_id);

        if conn.state != connector::State::Connected {
            warn!(
                connector = %conn.name,
                state = ?conn.state,
                "topology output is not connected at startup; parking without disturbing topology"
            );
            park_output_logical_only(data, output_id, ParkReason::LinkLoss);
            continue;
        }

        verify_connector_edid(&conn.name, &spec, conn.edid.as_ref());
        if let Err(err) = activate_scanned_connector(data, output_id, &spec, conn, &resources) {
            error!(
                connector = %conn.name,
                %err,
                "failed to modeset matched connector at startup; leaving parked"
            );
            park_output_logical_only(data, output_id, ParkReason::LinkLoss);
        }
    }

    // Any topology output not reported at all by DRM starts cleanly parked.
    let topology_ids: Vec<OutputId> = data.state.core.topology.iter().map(|(id, _)| id).collect();
    for output_id in topology_ids {
        if !matched_ids.contains(&output_id) {
            park_output_logical_only(data, output_id, ParkReason::LinkLoss);
        }
    }

    Ok(())
}

/// Activates a connected DRM connector onto its dedicated CRTC and [`DrmCompositor`].
#[allow(clippy::too_many_lines)]
fn activate_scanned_connector(
    data: &mut UdevLoopData,
    output_id: OutputId,
    spec: &MonitorSpec,
    conn: &ScannedConnector,
    resources: &smithay::reexports::drm::control::ResourceHandles,
) -> Result<(), CompositorError> {
    let selected_mode = select_drm_mode(&conn.modes, spec).ok_or_else(|| {
        CompositorError::Drm(format!(
            "connector {} reported no usable DRM modes",
            conn.name
        ))
    })?;

    let preferred_crtc = conn
        .current_encoder
        .and_then(|enc| data.drm_device.get_encoder(enc).ok())
        .and_then(|enc_info| enc_info.crtc());

    let mut possible_crtcs = Vec::new();
    for &enc in &conn.encoders {
        if let Ok(enc_info) = data.drm_device.get_encoder(enc) {
            for crtc_handle in resources.filter_crtcs(enc_info.possible_crtcs()) {
                if !possible_crtcs.contains(&crtc_handle) {
                    possible_crtcs.push(crtc_handle);
                }
            }
        }
    }

    let used_crtcs: Vec<crtc::Handle> = data
        .outputs
        .iter()
        .filter(|&(id, _)| id != output_id)
        .filter_map(|(_, slot)| slot.active.as_ref().map(|a| a.crtc))
        .collect();

    let crtc_handle =
        assign_crtc(preferred_crtc, &possible_crtcs, &used_crtcs).ok_or_else(|| {
            CompositorError::Drm(format!(
                "no free CRTC available for connector {}",
                conn.name
            ))
        })?;

    let physical = resolve_output_physical_info(conn.size_mm, conn.edid.as_ref());
    data.state.update_output_physical_info(output_id, physical);

    let output = data
        .state
        .desktop
        .outputs
        .get(output_id)
        .cloned()
        .ok_or_else(|| {
            CompositorError::Drm(format!(
                "missing Smithay Output projection for {}",
                conn.name
            ))
        })?;

    // Synchronize Smithay `Output` mode to the exact selected DRM mode while keeping
    // the logical origin and integer scale owned by `Topology`.
    let output_mode = OutputMode::from(selected_mode);
    output.change_current_state(
        Some(output_mode),
        Some(smithay::utils::Transform::Normal),
        Some(smithay::output::Scale::Integer(1)),
        Some((spec.logical_bounds.x, spec.logical_bounds.y).into()),
    );
    output.set_preferred(output_mode);

    let hw_cursor_enabled = !hw_cursor_disabled_by_env();
    let mut compositor = create_drm_compositor_with_fallback(
        &mut data.drm_device,
        &data.gbm,
        hw_cursor_enabled,
        &data.allocator,
        &data.exporter,
        &data.renderer,
        &output,
        crtc_handle,
        selected_mode,
        conn.handle,
        &conn.name,
    )?;

    let (vrr_support, vrr_active) = init_connector_vrr(&mut compositor, conn.handle, &conn.name);
    clear_crtc_legacy_color_luts(&data.drm_device, crtc_handle, &conn.name);
    let hdr_props = if matches!(spec.role, MonitorRole::Primary) {
        probe_connector_hdr_props(&data.drm_device, conn.handle, crtc_handle, &conn.name)
    } else {
        None
    };
    let mut hdr_state = ConnectorHdrState::new(hdr_props);
    if hdr_props.is_some()
        && let Err(err) = hdr_state.reset_to_sdr(data.drm_device.device_fd(), true)
    {
        warn!(
            connector = %conn.name,
            %err,
            "failed to explicitly initialize DP-1 connector to SDR at modeset"
        );
    }

    let chosen_format = compositor.format();
    let chosen_modifiers = compositor.modifiers().to_vec();
    let refresh_mhz = drm_mode_refresh_mhz(&selected_mode);
    let (mode_w, mode_h) = selected_mode.size();
    let primary_fb_id_prop = probe_plane_fb_id_prop(&data.drm_device, compositor.plane());

    info!(
        connector = %conn.name,
        ?crtc_handle,
        width = mode_w,
        height = mode_h,
        refresh_mhz,
        format = ?chosen_format,
        modifiers = ?chosen_modifiers,
        ?vrr_support,
        vrr_active,
        hdr_capable = hdr_props.is_some(),
        async_fb_prop = primary_fb_id_prop.is_some(),
        hw_cursor_enabled,
        "activated DRM output with independent DrmCompositor"
    );

    if let Some(slot) = data.outputs.get_mut(output_id) {
        slot.active = Some(ActiveOutputSurface {
            compositor,
            crtc: crtc_handle,
            vrr_support,
            vrr: VrrGuardState::new(vrr_active),
            hdr: hdr_state,
            applied_hdr_generation: data.state.hdr_render_generation,
            async_tearing_requested: false,
            primary_fb_id_prop,
            async_fallback_latched: false,
            pending_async_flip: None,
            current_async_flip: None,
            pending_presentations: VecDeque::with_capacity(2),
            presentation_seq: 0,
            mode_refresh_mhz: refresh_mhz,
            last_vblank_at: None,
            estimated_render_time: INITIAL_ESTIMATED_RENDER_TIME,
            cursor_plane_fallback: !hw_cursor_enabled,
            last_frame_used_cursor_plane: false,
        });
        slot.park_reason = None;
        slot.scene_dirty = true;
        slot.render_state.mark_dirty();
    }

    if matches!(spec.role, MonitorRole::Primary) {
        data.state.set_dp1_hdr_capable(hdr_props.is_some());
        data.state.set_dp1_hdr_active(false, None, None);
    }
    data.state
        .update_output_telemetry(output_id, false, vrr_active);
    set_topology_presence_and_emit(&mut data.state, output_id, OutputPresence::Active);
    Ok(())
}

/// Probes CRTC legacy color properties (`GAMMA_LUT`, `DEGAMMA_LUT`, `CTM`) and clears any
/// non-zero blobs inherited from `fbcon`/`greetd` (matching GNOME Mutter & `KWin`).
fn probe_crtc_legacy_color_props(
    drm_device: &DrmDevice,
    crtc_handle: crtc::Handle,
) -> (
    Option<property::Handle>,
    Option<property::Handle>,
    Option<property::Handle>,
    bool,
) {
    let Ok(props) = drm_device.get_properties(crtc_handle) else {
        return (None, None, None, false);
    };
    let mut gamma = None;
    let mut degamma = None;
    let mut ctm = None;
    let mut has_nonzero = false;

    for (&prop_handle, &value) in props.iter() {
        let Ok(info) = drm_device.get_property(prop_handle) else {
            continue;
        };
        let Ok(name) = info.name().to_str() else {
            continue;
        };
        match name {
            "GAMMA_LUT" => {
                gamma = Some(prop_handle);
                has_nonzero |= value != 0;
            }
            "DEGAMMA_LUT" => {
                degamma = Some(prop_handle);
                has_nonzero |= value != 0;
            }
            "CTM" => {
                ctm = Some(prop_handle);
                has_nonzero |= value != 0;
            }
            _ => {}
        }
    }
    (gamma, degamma, ctm, has_nonzero)
}

/// Clears any inherited `fbcon`/`greetd` `GAMMA_LUT`/`DEGAMMA_LUT`/`CTM` blobs on `crtc_handle`.
fn clear_crtc_legacy_color_luts(
    drm_device: &DrmDevice,
    crtc_handle: crtc::Handle,
    connector_name: &str,
) {
    let (gamma, degamma, ctm, has_nonzero) = probe_crtc_legacy_color_props(drm_device, crtc_handle);
    if !has_nonzero {
        return;
    }
    let _normal_prio = crate::rt::temporarily_drop_rt_priority();
    let mut req = AtomicModeReq::new();
    if let Some(prop) = gamma {
        req.add_property(crtc_handle, prop, property::Value::Blob(0));
    }
    if let Some(prop) = degamma {
        req.add_property(crtc_handle, prop, property::Value::Blob(0));
    }
    if let Some(prop) = ctm {
        req.add_property(crtc_handle, prop, property::Value::Blob(0));
    }
    match drm_device
        .device_fd()
        .atomic_commit(AtomicCommitFlags::ALLOW_MODESET, req)
    {
        Ok(()) => info!(
            connector = connector_name,
            ?crtc_handle,
            "cleared inherited legacy CRTC GAMMA_LUT/DEGAMMA_LUT/CTM blobs"
        ),
        Err(err) => warn!(
            connector = connector_name,
            ?crtc_handle,
            %err,
            "failed clearing inherited CRTC GAMMA_LUT/DEGAMMA_LUT/CTM blobs"
        ),
    }
}

/// Probes `Colorspace` (`Default` / `BT2020_RGB`), `HDR_OUTPUT_METADATA`, and CRTC legacy LUT
/// property handles so `DP-1` can atomically toggle hardware HDR10 strictly on fullscreen HDR content.
fn probe_connector_hdr_props(
    drm_device: &DrmDevice,
    connector_handle: connector::Handle,
    crtc_handle: crtc::Handle,
    connector_name: &str,
) -> Option<ConnectorHdrProps> {
    let props = drm_device.get_properties(connector_handle).ok()?;
    let mut colorspace_prop = None;
    let mut colorspace_default = 0_u64;
    let mut colorspace_bt2020_rgb = None;
    let mut hdr_metadata_prop = None;

    for (&prop_handle, _) in props.iter() {
        let Ok(info) = drm_device.get_property(prop_handle) else {
            continue;
        };
        let Ok(name) = info.name().to_str() else {
            continue;
        };
        match name {
            "Colorspace" => {
                if let property::ValueType::Enum(enum_values) = info.value_type() {
                    let (_, enums) = enum_values.values();
                    for ev in enums {
                        if let Ok(ev_name) = ev.name().to_str() {
                            if ev_name == "Default" {
                                colorspace_default = ev.value();
                            } else if ev_name == "BT2020_RGB" {
                                colorspace_bt2020_rgb = Some(ev.value());
                            }
                        }
                    }
                    colorspace_prop = Some(prop_handle);
                }
            }
            "HDR_OUTPUT_METADATA" => {
                hdr_metadata_prop = Some(prop_handle);
            }
            _ => {}
        }
    }

    let (gamma_lut_prop, degamma_lut_prop, ctm_prop, _) =
        probe_crtc_legacy_color_props(drm_device, crtc_handle);

    match (colorspace_prop, colorspace_bt2020_rgb, hdr_metadata_prop) {
        (Some(cs_prop), Some(bt2020_val), Some(hdr_prop)) => {
            debug!(
                connector = connector_name,
                colorspace_default,
                colorspace_bt2020_rgb = bt2020_val,
                "probed DRM HDR10 connector properties (Colorspace + HDR_OUTPUT_METADATA)"
            );
            Some(ConnectorHdrProps {
                connector: connector_handle,
                crtc: crtc_handle,
                colorspace_prop: cs_prop,
                colorspace_default,
                colorspace_bt2020_rgb: bt2020_val,
                hdr_metadata_prop: hdr_prop,
                gamma_lut_prop,
                degamma_lut_prop,
                ctm_prop,
            })
        }
        _ => None,
    }
}

/// Restores all active outputs from HDR10 back to pure SDR (called on VT pause and compositor exit).
fn reset_all_outputs_hdr_to_sdr(data: &mut UdevLoopData) {
    if !data.session_active {
        return;
    }
    let fd = data.drm_device.device_fd();
    for (_, slot) in &mut data.outputs {
        if let Some(active) = slot.active.as_mut() {
            if active.hdr.active {
                let _ = active.compositor.clear();
            }
            if let Err(err) = active.hdr.reset_to_sdr(fd, false) {
                debug!(%err, "failed to reset connector HDR state to SDR");
            }
        }
    }
    data.state.set_dp1_hdr_active(false, None, None);
}

/// Probes connector VRR support and explicitly locks `VRR_ENABLED = 0` at desktop startup to
/// prevent WOLED dark-scene gamma flicker until an eligible fullscreen surface engages VRR.
fn init_connector_vrr(
    compositor: &mut GbmDrmCompositor,
    connector_handle: connector::Handle,
    connector_name: &str,
) -> (VrrSupport, bool) {
    let vrr_support = compositor
        .vrr_supported(connector_handle)
        .unwrap_or(VrrSupport::NotSupported);
    if !matches!(vrr_support, VrrSupport::NotSupported)
        && let Err(err) = compositor.use_vrr(false)
    {
        warn!(
            connector = connector_name,
            ?err,
            "failed to explicitly initialize VRR_ENABLED=0 at modeset"
        );
    }
    (vrr_support, compositor.vrr_enabled())
}

/// Splits queried EGL render formats into:
/// - primary explicit tiled/vendor formats (excluding `Modifier::Invalid` and `Modifier::Linear`
///   when explicit vendor modifiers exist, so `gbm_bo_create_with_modifiers2` never fails `EINVAL`
///   due to `DRM_FORMAT_MOD_INVALID` mixed into the primary list), and
/// - linear/implicit fallback formats used if explicit modifier allocation fails.
#[must_use]
fn partition_drm_render_formats(renderer_formats: &[Format]) -> (Vec<Format>, Vec<Format>) {
    let explicit: Vec<Format> = renderer_formats
        .iter()
        .copied()
        .filter(|fmt| !matches!(fmt.modifier, Modifier::Invalid | Modifier::Linear))
        .collect();

    let mut fallback: Vec<Format> = renderer_formats
        .iter()
        .copied()
        .filter(|fmt| matches!(fmt.modifier, Modifier::Linear | Modifier::Invalid))
        .collect();
    if fallback.is_empty() {
        for code in PREFERRED_COLOR_FORMATS {
            fallback.push(Format {
                code,
                modifier: Modifier::Linear,
            });
            fallback.push(Format {
                code,
                modifier: Modifier::Invalid,
            });
        }
    }

    let primary = if explicit.is_empty() {
        fallback.clone()
    } else {
        explicit
    };
    (primary, fallback)
}

/// Returns `true` when the user explicitly disabled DRM hardware cursor planes via
/// `GWM_DISABLE_HW_CURSOR=1|true|yes` (kill-switch for driver troubleshooting).
fn hw_cursor_disabled_by_env() -> bool {
    std::env::var("GWM_DISABLE_HW_CURSOR").is_ok_and(|val| {
        matches!(
            val.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes"
        )
    })
}

/// Allocates a [`GbmDrmCompositor`] using queried EGL render formats/modifiers, logging the
/// chosen `(Fourcc, &[Modifier])` and automatically falling back to linear/implicit modifiers
/// if explicit NVIDIA modifiers are rejected during surface initialization.
#[allow(clippy::too_many_arguments)]
fn create_drm_compositor_with_fallback(
    drm_device: &mut DrmDevice,
    gbm: &GbmDevice<DrmDeviceFd>,
    hw_cursor_enabled: bool,
    allocator: &GbmAllocator<DrmDeviceFd>,
    exporter: &GbmFramebufferExporter<DrmDeviceFd>,
    renderer: &GlesRenderer,
    output: &Output,
    crtc_handle: crtc::Handle,
    mode: DrmMode,
    connector_handle: connector::Handle,
    connector_name: &str,
) -> Result<GbmDrmCompositor, CompositorError> {
    let renderer_formats: Vec<Format> = renderer
        .egl_context()
        .dmabuf_render_formats()
        .iter()
        .copied()
        .collect();
    let (primary_formats, fallback_formats) = partition_drm_render_formats(&renderer_formats);
    let cursor_size = drm_device.cursor_size();
    let cursor_gbm = hw_cursor_enabled.then(|| gbm.clone());

    // Attempt 1: Deterministic explicit vendor/tiled modifiers (no `Modifier::Invalid` mixed in).
    let surface = drm_device
        .create_surface(crtc_handle, mode, &[connector_handle])
        .map_err(|err| {
            CompositorError::Drm(format!(
                "failed to create DrmSurface for {connector_name}: {err}"
            ))
        })?;

    match DrmCompositor::new(
        output,
        surface,
        None,
        allocator.clone(),
        exporter.clone(),
        PREFERRED_COLOR_FORMATS,
        primary_formats,
        cursor_size,
        cursor_gbm.clone(),
    ) {
        Ok(compositor) => Ok(compositor),
        Err(explicit_err) => {
            warn!(
                connector = connector_name,
                ?explicit_err,
                "explicit modifier DrmCompositor init failed; retrying with linear/implicit modifiers"
            );

            let fallback_surface = drm_device
                .create_surface(crtc_handle, mode, &[connector_handle])
                .map_err(|err| {
                    CompositorError::Drm(format!(
                        "failed to recreate fallback DrmSurface for {connector_name}: {err}"
                    ))
                })?;

            DrmCompositor::new(
                output,
                fallback_surface,
                None,
                allocator.clone(),
                exporter.clone(),
                PREFERRED_COLOR_FORMATS,
                fallback_formats,
                cursor_size,
                cursor_gbm,
            )
            .map_err(|err| {
                CompositorError::Drm(format!(
                    "failed to initialize DrmCompositor for {connector_name} even with linear/implicit fallback: {err}"
                ))
            })
        }
    }
}

/// Handles decoupled per-CRTC `DrmEvent::VBlank(crtc)` and DRM error notifications.
#[allow(clippy::too_many_lines)]
fn handle_drm_event(data: &mut UdevLoopData, event: DrmEvent, metadata: Option<DrmEventMetadata>) {
    match event {
        DrmEvent::VBlank(crtc_handle) => {
            if !data.session_active {
                return;
            }
            let Some(output_id) = output_id_for_crtc(&data.outputs, crtc_handle) else {
                trace!(?crtc_handle, "ignoring vblank for untracked CRTC");
                return;
            };

            let vblank_instant = Instant::now();
            let fallback_now = Duration::from(data.state.clock.now());
            let (pres_time, has_hw_clock) =
                frame_pacing::drm_event_monotonic_time(metadata.as_ref(), fallback_now);
            let mut completed_presentation: Option<(
                frame_pacing::PendingPresentationFeedbacks,
                smithay::wayland::presentation::Refresh,
                u64,
                smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind,
            )> = None;
            let mut frame_submitted_failed = false;

            cancel_render_deadline_timer(data, output_id);
            cancel_triple_buffer_timer(data, output_id);

            if let Some(slot) = data.outputs.get_mut(output_id)
                && let Some(active) = slot.active.as_mut()
            {
                active.last_vblank_at = Some(vblank_instant);
                if let Some(completed_async) = active.pending_async_flip.take() {
                    if let Some(mut prev_async) = active.current_async_flip.replace(completed_async)
                    {
                        prev_async.retained.clear();
                        slot.spare_retained_buffers = prev_async.retained;
                    }
                } else {
                    match active.compositor.frame_submitted() {
                        Ok(Some(mut released)) => {
                            // Drop sampled client Wayland buffers post-vblank so explicit-sync
                            // release timelines signal accurately, while recycling Vec capacity.
                            released.clear();
                            slot.spare_retained_buffers = released;
                        }
                        Ok(None) => {}
                        Err(err) => {
                            warn!(?crtc_handle, ?err, "frame_submitted failed on vblank");
                            frame_submitted_failed = true;
                        }
                    }
                    // A vsync flip has now replaced any older async scanout framebuffer.
                    if let Some(mut prev_async) = active.current_async_flip.take() {
                        prev_async.retained.clear();
                        slot.spare_retained_buffers = prev_async.retained;
                    }
                }

                let seq = if let Some(meta) = metadata {
                    let s = u64::from(meta.sequence);
                    active.presentation_seq = s;
                    s
                } else {
                    active.presentation_seq = active.presentation_seq.saturating_add(1);
                    active.presentation_seq
                };
                let refresh =
                    frame_pacing::presentation_refresh(active.mode_refresh_mhz, active.vrr.active);
                if let Some(entry) = active.pending_presentations.pop_front() {
                    let flags =
                        frame_pacing::presentation_flags(frame_pacing::PresentationOutcome {
                            vsync: !entry.is_async,
                            hw_clock: has_hw_clock,
                            hw_completion: true,
                            zero_copy: entry.direct_scanout,
                        });
                    completed_presentation = Some((entry.feedbacks, refresh, seq, flags));
                }
                if frame_submitted_failed {
                    while let Some(mut orphaned) = active.pending_presentations.pop_front() {
                        orphaned.feedbacks.discard_all();
                    }
                }
            }

            if let Some((mut pending, refresh, seq, flags)) = completed_presentation
                && let Some(output) = data.state.desktop.outputs.get(output_id)
            {
                pending.presented(output, pres_time, refresh, seq, flags);
            }

            cancel_fallback_frame_callback_timer(data, output_id);

            // Signal `wp-fifo-v1` barriers and due `wp-commit-timing-v1` timestamps for this CRTC.
            let now = data.state.clock.now();
            let barriers_cleared = frame_pacing::signal_output_frame_barriers(
                &mut data.state,
                output_id,
                Timestamp::from(now),
            );

            // Flush any VBlank-throttled interactive resize configure for this output right before
            // waking clients with `wl_surface::frame` so the client receives both in one flush.
            data.state.flush_pending_resize_configure(Some(output_id));

            // Deliver `wl_surface::frame` callbacks ONLY for this CRTC's output so DP-1 (240 Hz)
            // and HDMI-A-1 (100 Hz) remain completely decoupled.
            render::send_output_frame_callbacks(&data.state, output_id, now, Some(Duration::ZERO));

            if frame_submitted_failed {
                if let Some(slot) = data.outputs.get_mut(output_id) {
                    slot.scene_dirty = true;
                    slot.render_state.on_vblank_submit_error();
                }
                render_output(data, output_id);
            } else {
                let next_action = data
                    .outputs
                    .get_mut(output_id)
                    .map_or(VBlankNextAction::Idle, |slot| slot.render_state.on_vblank());
                match next_action {
                    VBlankNextAction::KeepWaitingForPromoted => {
                        // `frame_submitted()` just promoted the triple-buffered `queued_frame`
                        // to `pending_frame`; re-arm the missed-vblank watchdog for it.
                        arm_triple_buffer_timer(data, output_id);
                    }
                    VBlankNextAction::ScheduleNext => {
                        schedule_or_render_output(data, output_id);
                    }
                    VBlankNextAction::Idle => {}
                }
            }
            if barriers_cleared {
                apply_pending_redraw(data);
            }

            // If DP-1 deferred an HDR transition waiting for this output's in-flight flip on the
            // shared GPU EVO channel to finish, wake DP-1 now.
            let waiting_hdr_output = data
                .outputs
                .iter()
                .find(|&(id, slot)| id != output_id && slot.hdr_waiting_other_vblank)
                .map(|(id, _)| id);
            if let Some(hdr_out_id) = waiting_hdr_output
                && !other_output_waiting_for_vblank(&data.outputs, hdr_out_id)
            {
                let should_render_hdr = data.outputs.get_mut(hdr_out_id).is_some_and(|slot| {
                    slot.hdr_waiting_other_vblank = false;
                    slot.render_state.mark_dirty()
                });
                if should_render_hdr {
                    render_output(data, hdr_out_id);
                }
            }
            let vblank_elapsed = vblank_instant.elapsed();
            if vblank_elapsed >= SLOW_STALL_WARN_THRESHOLD {
                warn!(
                    ?output_id,
                    total_ms = vblank_elapsed.as_secs_f64() * 1_000.0,
                    barriers_cleared,
                    frame_submitted_failed,
                    "slow DRM VBlank handler stall"
                );
            }
        }
        DrmEvent::Error(err) => {
            error!(?err, "DRM device event error on card1");
        }
    }
}

/// Handles `udev` DRM hotplug/link-loss events strictly for our target `/dev/dri/card1` device.
fn handle_udev_event(data: &mut UdevLoopData, event: UdevEvent) {
    match event {
        UdevEvent::Added { device_id, path } => {
            if is_target_drm_node(&path) {
                info!(device_id, path = %path.display(), "target DRM node added event");
            } else {
                debug!(device_id, path = %path.display(), "ignoring non-target udev Added event");
            }
        }
        UdevEvent::Changed { device_id } => {
            if device_id != data.drm_node.dev_id() {
                debug!(device_id, "ignoring udev Changed event for non-target GPU");
                return;
            }
            if !data.session_active {
                debug!("deferring udev Changed connector rescan while session is paused");
                return;
            }
            rescan_and_reconcile_connectors(data);
        }
        UdevEvent::Removed { device_id } => {
            if device_id == data.drm_node.dev_id() {
                error!(device_id, "target DRM device card1 was removed");
                data.state.running = false;
            } else {
                debug!(device_id, "ignoring udev Removed event for non-target GPU");
            }
        }
    }
}

/// Rescans DRM connectors after a udev hotplug or VT resume, parking disconnected displays
/// without altering window coordinates and cleanly waking reconnected displays.
fn rescan_and_reconcile_connectors(data: &mut UdevLoopData) {
    let (scanned, diff) = match data.scanner.scan(&data.drm_device, true) {
        Ok(res) => res,
        Err(err) => {
            warn!(%err, "failed to rescan DRM connectors after udev change");
            return;
        }
    };

    for (_, name) in diff.disconnected {
        if let Some((output_id, _)) = match_connector_to_topology(&data.state.core.topology, &name)
        {
            let reason = data
                .outputs
                .get(output_id)
                .and_then(|slot| slot.park_reason)
                .unwrap_or(ParkReason::LinkLoss);
            info!(
                connector = %name,
                ?reason,
                "DRM connector disconnected; parking output with zero window scrambling"
            );
            park_output(data, output_id, reason);
        }
    }

    let Ok(resources) = data.drm_device.resource_handles() else {
        warn!("failed to query DRM resources during connector reconciliation");
        return;
    };

    for conn in &scanned {
        if conn.state != connector::State::Connected {
            continue;
        }
        let Some((output_id, spec)) =
            match_connector_to_topology(&data.state.core.topology, &conn.name)
        else {
            continue;
        };

        let Some(slot) = data.outputs.get(output_id) else {
            continue;
        };
        if slot.active.is_some() {
            continue;
        }
        if !should_auto_wake_on_reconnect(slot.park_reason) {
            debug!(
                connector = %conn.name,
                "ignoring udev reconnect pulse while output is intentionally DPMS-parked"
            );
            continue;
        }

        info!(
            connector = %conn.name,
            "DRM connector reconnected; recreating DrmCompositor and restoring output"
        );
        verify_connector_edid(&conn.name, &spec, conn.edid.as_ref());
        if let Err(err) = activate_scanned_connector(data, output_id, &spec, conn, &resources) {
            warn!(connector = %conn.name, %err, "failed to reactivate reconnected DRM output");
        }
    }
}

/// Handles `libseat` session pause (VT switch away) and activate (VT switch back).
fn handle_session_event(data: &mut UdevLoopData, event: SessionEvent) {
    match event {
        SessionEvent::PauseSession => {
            info!("libseat session paused — suspending libinput and pausing card1 DRM device");
            reset_all_outputs_hdr_to_sdr(data);
            data.session_active = false;
            data.state.protocols.screencopy.fail_all_pending();
            data.state.protocols.image_copy_capture.fail_all_pending();
            pointer_constraints::deactivate_active_constraint(&mut data.state);
            cancel_pointer_coalesce_timer(data);
            data.pointer_coalescer.reset();
            cancel_idle_timer(data);
            cancel_commit_timer(data);
            cancel_all_fallback_frame_callback_timers(data);
            frame_pacing::signal_all_fifo_barriers(&mut data.state);
            data.libinput_context.suspend();
            data.drm_device.pause();
            for (_, slot) in &mut data.outputs {
                if let Some(active) = slot.active.as_mut() {
                    while let Some(mut entry) = active.pending_presentations.pop_front() {
                        entry.feedbacks.discard_all();
                    }
                    active.pending_async_flip = None;
                    active.current_async_flip = None;
                    active.last_vblank_at = None;
                }
                slot.scene_dirty = true;
                slot.render_state.reset();
            }
        }
        SessionEvent::ActivateSession => {
            info!("libseat session activated — resuming card1 DRM device and libinput");
            data.session_active = true;

            if let Err(err) = data.drm_device.activate(true) {
                error!(?err, "failed to reactivate DRM device on VT resume");
            }

            // Clear any stale modifier keys held across the VT switch.
            data.state.modifiers = ModifiersState::default();
            data.state.last_raw_pointer = None;
            cancel_pointer_coalesce_timer(data);
            data.pointer_coalescer.reset();
            if let Some(keyboard) = data.state.seat.get_keyboard() {
                keyboard.set_modifier_state(ModifiersState::default());
            }

            if let Err(()) = data.libinput_context.resume() {
                warn!("failed to resume libinput context on VT resume");
            }

            // Reset existing active compositors and reconcile any connector changes from while away.
            let output_ids: Vec<OutputId> = data.outputs.keys().collect();
            for output_id in output_ids {
                let needs_recreate = if let Some(slot) = data.outputs.get_mut(output_id)
                    && let Some(active) = slot.active.as_mut()
                {
                    active.compositor.reset_buffers();
                    if let Err(err) = active.compositor.reset_state() {
                        warn!(
                            ?output_id,
                            ?err,
                            "DrmCompositor::reset_state failed on VT resume; recreating"
                        );
                        true
                    } else {
                        slot.render_state.mark_dirty();
                        false
                    }
                } else {
                    false
                };

                if needs_recreate {
                    if let Some(slot) = data.outputs.get_mut(output_id) {
                        slot.active = None;
                    }
                    let _ = wake_output(data, output_id);
                }
            }

            rescan_and_reconcile_connectors(data);
            schedule_all_active_outputs(data);
            data.last_input_at = Instant::now();
            arm_idle_timer(data);
        }
    }
}

/// Returns `true` when an input event represents active user intent that should reset the idle
/// DPMS timer and wake user/idle-parked displays.
///
/// Key and pointer button *releases* are excluded so releasing `Return` after `gwmctl dpms off`
/// or releasing `DpmsToggle` hotkey modifiers never immediately wakes freshly parked outputs.
fn is_user_activity_event<B: InputBackend>(event: &InputEvent<B>) -> bool {
    match event {
        InputEvent::Keyboard { event } => is_key_activity(event.state()),
        InputEvent::PointerButton { event } => is_button_activity(event.state()),
        InputEvent::PointerMotion { .. }
        | InputEvent::PointerMotionAbsolute { .. }
        | InputEvent::PointerAxis { .. }
        | InputEvent::GestureSwipeBegin { .. }
        | InputEvent::GestureSwipeUpdate { .. }
        | InputEvent::GesturePinchBegin { .. }
        | InputEvent::GesturePinchUpdate { .. }
        | InputEvent::GestureHoldBegin { .. }
        | InputEvent::TouchDown { .. }
        | InputEvent::TouchMotion { .. }
        | InputEvent::TabletToolAxis { .. }
        | InputEvent::TabletToolProximity { .. }
        | InputEvent::TabletToolTip { .. }
        | InputEvent::TabletToolButton { .. } => true,
        _ => false,
    }
}

/// Pure predicate deciding whether a keyboard transition counts as wake/idle-reset activity.
#[must_use]
const fn is_key_activity(state: KeyState) -> bool {
    matches!(state, KeyState::Pressed)
}

/// Pure predicate deciding whether a pointer button transition counts as wake/idle-reset activity.
#[must_use]
const fn is_button_activity(state: ButtonState) -> bool {
    matches!(state, ButtonState::Pressed)
}

/// Returns monotonic elapsed microseconds since compositor loop startup (clamped cleanly to `u64`).
fn monotonic_now_us(started_at: Instant) -> u64 {
    u64::try_from(started_at.elapsed().as_micros()).unwrap_or(u64::MAX)
}

/// Disarms any pending one-shot desktop pointer coalescing flush timeout without removing the
/// persistent `timerfd` source from `calloop`.
fn cancel_pointer_coalesce_timer(data: &mut UdevLoopData) {
    data.pointer_coalesce_timer.cancel();
}

/// Arms the persistent one-shot `timerfd` for deferred desktop pointer motion (zero syscalls while
/// already armed, zero `calloop` source churn).
fn arm_pointer_coalesce_timer(data: &mut UdevLoopData, delay_us: u64) {
    if data.pointer_coalesce_timer.is_armed() || !data.session_active {
        return;
    }
    if let Err(err) = data.pointer_coalesce_timer.arm(delay_us) {
        warn!(?err, "failed to arm desktop pointer coalescing flush timer");
        let now_us = monotonic_now_us(data.loop_started_at);
        if let Some(motion) = data.pointer_coalescer.flush(now_us) {
            dispatch_coalesced_desktop_motion(data, motion);
        }
    }
}

/// Handles readability on the persistent pointer-coalescing `timerfd`.
fn handle_pointer_coalesce_timer(data: &mut UdevLoopData) {
    if !data.pointer_coalesce_timer.consume_expiration() {
        return;
    }
    if !data.session_active {
        data.pointer_coalescer.reset();
        return;
    }
    let now_us = monotonic_now_us(data.loop_started_at);
    if let Some(motion) = data.pointer_coalescer.flush(now_us) {
        dispatch_coalesced_desktop_motion(data, motion);
        apply_pending_redraw(data);
    }
}

/// Dispatches a single coalesced desktop motion payload and marks only affected outputs dirty.
fn dispatch_coalesced_desktop_motion(data: &mut UdevLoopData, motion: CoalescedMotion) {
    let old_pointer = data.state.pointer_location;
    let was_cursor_visible = data.state.has_visible_pointer_overlay();

    match motion {
        CoalescedMotion::Relative(rel) => {
            input::process_coalesced_relative_motion(&mut data.state, rel);
        }
        CoalescedMotion::Absolute(abs) => {
            input::process_coalesced_absolute_motion(&mut data.state, abs);
        }
    }

    mark_pointer_move_dirty_outputs(data, old_pointer, was_cursor_visible);
}

/// Flushes any buffered desktop pointer motion immediately before a button, scroll, or key event
/// so clicks and shortcuts always observe the exact latest microsecond cursor position.
fn flush_pending_desktop_motion(data: &mut UdevLoopData) {
    if !data.pointer_coalescer.has_pending() {
        return;
    }
    cancel_pointer_coalesce_timer(data);
    let now_us = monotonic_now_us(data.loop_started_at);
    if let Some(motion) = data.pointer_coalescer.flush(now_us) {
        dispatch_coalesced_desktop_motion(data, motion);
    }
}

/// Executes a [`CoalesceAction`] produced by [`DesktopPointerCoalescer`].
fn handle_coalesced_motion_action(data: &mut UdevLoopData, action: CoalesceAction) {
    match action {
        CoalesceAction::Dispatch(motion) => {
            cancel_pointer_coalesce_timer(data);
            dispatch_coalesced_desktop_motion(data, motion);
        }
        CoalesceAction::Deferred { flush_after_us } => {
            arm_pointer_coalesce_timer(data, flush_after_us);
        }
        CoalesceAction::FlushThen { prior, next } => {
            cancel_pointer_coalesce_timer(data);
            dispatch_coalesced_desktop_motion(data, prior);
            match next {
                FollowUpCoalesce::Dispatch(motion) => {
                    dispatch_coalesced_desktop_motion(data, motion);
                }
                FollowUpCoalesce::Deferred { flush_after_us } => {
                    arm_pointer_coalesce_timer(data, flush_after_us);
                }
            }
        }
    }
}

fn mark_pointer_move_dirty_outputs(
    data: &mut UdevLoopData,
    old_pointer: LogicalPoint,
    was_cursor_visible: bool,
) {
    let is_cursor_visible = data.state.has_visible_pointer_overlay();
    let pointer_dirty = pointer_motion_dirty_outputs(
        &data.state.core.topology,
        old_pointer,
        data.state.pointer_location,
        was_cursor_visible || is_cursor_visible,
    );
    if !pointer_dirty.is_empty() && data.session_active {
        for (output_id, record) in data.state.core.topology.iter() {
            if record.presence == OutputPresence::Active
                && pointer_dirty.contains(output_id)
                && let Some(slot) = data.outputs.get_mut(output_id)
                && slot.active.is_some()
            {
                // Intentionally do NOT set `slot.scene_dirty = true` here: if only the cursor
                // moved (no window drag, hover, or client commit), the post-process shader pass
                // reuses its cached offscreen FBO with zero GLES work while `DrmCompositor`
                // repositions the hardware cursor plane directly.
                slot.render_state.mark_dirty();
            }
        }
    }
}

/// Handles `libinput` device add/remove and keyboard/pointer events.
#[allow(clippy::too_many_lines)]
fn handle_libinput_event(data: &mut UdevLoopData, event: InputEvent<LibinputInputBackend>) {
    match event {
        InputEvent::DeviceAdded { mut device } => {
            apply_input_config_to_device(&mut device, &data.state.config.input);
            input_ext::on_tablet_device_added(&data.state, &device);
            info!(
                device = device.name(),
                sysname = device.sysname(),
                accel_profile = ?data.state.config.input.accel_profile,
                pointer_speed = data.state.config.input.clamped_pointer_speed(),
                natural_scroll = data.state.config.input.natural_scroll,
                tap_to_click = data.state.config.input.tap_to_click,
                disable_while_typing = data.state.config.input.disable_while_typing,
                middle_emulation = ?data.state.config.input.middle_emulation,
                scroll_method = ?data.state.config.input.scroll_method,
                left_handed = data.state.config.input.left_handed,
                "configured new libinput device"
            );
            data.input_devices.push(device);
            return;
        }
        InputEvent::DeviceRemoved { device } => {
            input_ext::on_tablet_device_removed(&data.state, &device);
            info!(
                device = device.name(),
                sysname = device.sysname(),
                "removed libinput device"
            );
            data.input_devices.retain(|d| d != &device);
            return;
        }
        _ => {}
    }

    if !data.session_active {
        return;
    }

    let is_user_activity = is_user_activity_event(&event);
    let was_user_parked = is_user_activity && has_user_parked_outputs(data);

    let mut deferred_motion = false;
    match event {
        InputEvent::PointerMotion { event } => {
            // CRITICAL: Keep locked FPS relative pointer motion 100% unthrottled (raw 8000 Hz)
            // while coalescing unconstrained desktop motion to <=1000 Hz with zero lost deltas.
            if pointer_constraints::is_pointer_locked(&data.state) {
                cancel_pointer_coalesce_timer(data);
                data.pointer_coalescer.reset();
                input::process_input_event_with_scale::<LibinputInputBackend>(
                    &mut data.state,
                    InputEvent::PointerMotion { event },
                    None,
                );
            } else {
                let delta = event.delta();
                let delta_unaccel = event.delta_unaccel();
                let utime_us = Event::time(&event);
                let time_msec = Event::time_msec(&event);
                let now_us = monotonic_now_us(data.loop_started_at);
                let action = data.pointer_coalescer.push_relative(
                    now_us,
                    delta.x,
                    delta.y,
                    delta_unaccel.x,
                    delta_unaccel.y,
                    utime_us,
                    time_msec,
                );
                deferred_motion = matches!(action, CoalesceAction::Deferred { .. });
                handle_coalesced_motion_action(data, action);
            }
        }
        InputEvent::PointerMotionAbsolute { event } => {
            if pointer_constraints::is_pointer_locked(&data.state) {
                cancel_pointer_coalesce_timer(data);
                data.pointer_coalescer.reset();
                input::process_input_event_with_scale::<LibinputInputBackend>(
                    &mut data.state,
                    InputEvent::PointerMotionAbsolute { event },
                    None,
                );
            } else {
                let total_size = to_smithay_size(data.state.core.topology.total_bounding_size());
                let raw = from_smithay_point(event.position_transformed(total_size));
                let utime_us = Event::time(&event);
                let time_msec = Event::time_msec(&event);
                let now_us = monotonic_now_us(data.loop_started_at);
                let action = data
                    .pointer_coalescer
                    .push_absolute(now_us, raw.x, raw.y, utime_us, time_msec);
                deferred_motion = matches!(action, CoalesceAction::Deferred { .. });
                handle_coalesced_motion_action(data, action);
            }
        }
        other => {
            // Flush any buffered desktop pointer deltas before buttons, scrolls, or keystrokes
            // so clicks and shortcuts always land at the exact latest cursor position.
            flush_pending_desktop_motion(data);
            let old_pointer = data.state.pointer_location;
            let was_cursor_visible = data.state.has_visible_pointer_overlay();
            input::process_input_event_with_scale(&mut data.state, other, None);
            mark_pointer_move_dirty_outputs(data, old_pointer, was_cursor_visible);
        }
    }

    // Fast path for deferred 8000 Hz desktop motion: no state mutated and no outputs woke, so
    // skip backend action draining, config reload checks, and redraw/occlusion passes.
    if deferred_motion && !was_user_parked {
        if is_user_activity {
            data.last_input_at = Instant::now();
            ensure_idle_timer_armed(data);
        }
        return;
    }

    // If a keybinding explicitly queued a DPMS action (e.g. `DpmsToggle`), let that action
    // drive park/wake cleanly without double-toggling via input-wake.
    let had_explicit_dpms = !data.state.pending_dpms.is_empty();
    drain_pending_backend_actions(data);

    if is_user_activity {
        data.last_input_at = Instant::now();
        ensure_idle_timer_armed(data);
        if was_user_parked && !had_explicit_dpms {
            wake_user_parked_outputs(data);
        }
    }

    sync_live_config_if_reloaded(data);
    apply_pending_redraw(data);
}

/// Drains pending VT switch and DPMS requests queued by `input.rs` or IPC handlers.
fn drain_pending_backend_actions(data: &mut UdevLoopData) {
    if let Some(vt) = data.state.take_pending_vt_switch() {
        request_vt_switch(data, vt);
    }
    for req in data.state.drain_pending_dpms() {
        apply_dpms_action(data, req.action, req.target);
    }
}

/// Requests a VT switch via `libseat` (invoked for hardcoded `Ctrl+Alt+F1..F12` / `XF86Switch_VT_1..12`).
fn request_vt_switch(data: &mut UdevLoopData, vt: i32) {
    info!(vt, "switching virtual terminal via libseat");
    if let Err(err) = data.session.change_vt(vt) {
        warn!(vt, ?err, "libseat change_vt failed");
    }
}

/// Maps `XF86Switch_VT_1..=XF86Switch_VT_12` keysyms to virtual terminal numbers `1..=12`.
#[must_use]
pub(crate) const fn vt_number_for_keysym(keysym_raw: u32) -> Option<i32> {
    if keysym_raw >= keysyms::KEY_XF86Switch_VT_1 && keysym_raw <= keysyms::KEY_XF86Switch_VT_12 {
        #[allow(clippy::cast_possible_wrap)]
        let offset = (keysym_raw - keysyms::KEY_XF86Switch_VT_1) as i32;
        Some(1 + offset)
    } else {
        None
    }
}

/// Applies an explicit [`DpmsAction`] (`Off`, `On`, `Toggle`) to either one target output
/// or all configured outputs, without ever removing or moving windows.
fn apply_dpms_action(data: &mut UdevLoopData, action: DpmsAction, target: Option<MonitorTarget>) {
    let output_ids = resolve_dpms_target_outputs(&data.state.core.topology, target);
    for output_id in output_ids {
        let current = data
            .state
            .core
            .topology
            .get(output_id)
            .map_or(OutputPresence::Active, |r| r.presence);
        match resolve_dpms_target_presence(current, action) {
            OutputPresence::DpmsParked => park_output(data, output_id, ParkReason::UserOrIdle),
            OutputPresence::Active => {
                if let Err(err) = wake_output(data, output_id) {
                    warn!(?output_id, %err, "failed to wake DPMS-parked output");
                }
            }
            OutputPresence::Disconnected => {}
        }
    }
}

/// Parks an output into [`OutputPresence::DpmsParked`], disabling its CRTC cleanly while
/// preserving every window's logical bounds in `WindowArena` and `Space`.
fn park_output(data: &mut UdevLoopData, output_id: OutputId, reason: ParkReason) {
    cancel_fallback_frame_callback_timer(data, output_id);
    cancel_render_deadline_timer(data, output_id);
    cancel_triple_buffer_timer(data, output_id);
    data.state
        .protocols
        .screencopy
        .fail_pending_for_output(output_id);
    data.state
        .protocols
        .image_copy_capture
        .stop_sessions_for_output(output_id);
    data.state.update_output_telemetry(output_id, false, false);
    if data
        .state
        .core
        .topology
        .get(output_id)
        .is_some_and(|record| record.spec.role == MonitorRole::Primary)
    {
        data.state.set_dp1_hdr_active(false, None, None);
    }
    cancel_hdr_retry_timer(data, output_id);
    if let Some(slot) = data.outputs.get_mut(output_id) {
        slot.hdr_waiting_other_vblank = false;
        if let Some(mut active) = slot.active.take() {
            while let Some(mut entry) = active.pending_presentations.pop_front() {
                entry.feedbacks.discard_all();
            }
            active.pending_async_flip = None;
            active.current_async_flip = None;
            if data.session_active {
                if let Err(err) = active.compositor.clear() {
                    debug!(
                        ?output_id,
                        ?err,
                        "DrmCompositor::clear returned error while parking"
                    );
                }
                let _ = active.hdr.reset_to_sdr(data.drm_device.device_fd(), false);
            }
        }
        slot.park_reason = Some(reason);
        slot.render_state.reset();
    }
    set_topology_presence_and_emit(&mut data.state, output_id, OutputPresence::DpmsParked);
}

/// Parks an output's logical presence when no active CRTC was created yet (e.g. disconnected on boot).
fn park_output_logical_only(data: &mut UdevLoopData, output_id: OutputId, reason: ParkReason) {
    cancel_fallback_frame_callback_timer(data, output_id);
    cancel_render_deadline_timer(data, output_id);
    cancel_triple_buffer_timer(data, output_id);
    data.state
        .protocols
        .screencopy
        .fail_pending_for_output(output_id);
    data.state
        .protocols
        .image_copy_capture
        .stop_sessions_for_output(output_id);
    data.state.update_output_telemetry(output_id, false, false);
    if let Some(slot) = data.outputs.get_mut(output_id) {
        slot.active = None;
        slot.park_reason = Some(reason);
        slot.render_state.reset();
    }
    set_topology_presence_and_emit(&mut data.state, output_id, OutputPresence::DpmsParked);
}

/// Wakes a DPMS-parked output by re-probing DRM connectors, recreating its [`DrmCompositor`],
/// flipping presence back to [`OutputPresence::Active`], and scheduling a full redraw.
fn wake_output(data: &mut UdevLoopData, output_id: OutputId) -> Result<(), CompositorError> {
    if !data.session_active {
        return Ok(());
    }
    if data
        .outputs
        .get(output_id)
        .is_some_and(|slot| slot.active.is_some())
    {
        set_topology_presence_and_emit(&mut data.state, output_id, OutputPresence::Active);
        if let Some(slot) = data.outputs.get_mut(output_id) {
            slot.park_reason = None;
            slot.scene_dirty = true;
            slot.render_state.mark_dirty();
        }
        data.last_input_at = Instant::now();
        ensure_idle_timer_armed(data);
        return Ok(());
    }

    let Some(spec) = data
        .state
        .core
        .topology
        .get(output_id)
        .map(|record| record.spec.clone())
    else {
        return Ok(());
    };

    let (scanned, _) = data.scanner.scan(&data.drm_device, true)?;
    let resources = data
        .drm_device
        .resource_handles()
        .map_err(|err| CompositorError::Drm(format!("failed to query DRM resources: {err}")))?;

    let Some(conn) = scanned
        .iter()
        .find(|c| c.name == spec.connector && c.state == connector::State::Connected)
    else {
        warn!(
            connector = %spec.connector,
            "cannot wake output: DRM connector is currently disconnected"
        );
        if let Some(slot) = data.outputs.get_mut(output_id) {
            slot.park_reason = Some(ParkReason::LinkLoss);
        }
        return Ok(());
    };

    activate_scanned_connector(data, output_id, &spec, conn, &resources)?;
    data.last_input_at = Instant::now();
    ensure_idle_timer_armed(data);
    Ok(())
}

/// Returns `true` if any output is currently parked due to user DPMS or idle timeout
/// (zero-allocation fast check on the pointer/keyboard hot path).
fn has_user_parked_outputs(data: &UdevLoopData) -> bool {
    data.state.core.topology.iter().any(|(id, record)| {
        let reason = data.outputs.get(id).and_then(|s| s.park_reason);
        should_wake_on_input(record.presence, reason)
    })
}

/// Wakes all outputs parked by user DPMS or idle timeout upon qualifying user input.
fn wake_user_parked_outputs(data: &mut UdevLoopData) {
    let to_wake: Vec<OutputId> = data
        .state
        .core
        .topology
        .iter()
        .filter_map(|(id, record)| {
            let reason = data.outputs.get(id).and_then(|s| s.park_reason);
            should_wake_on_input(record.presence, reason).then_some(id)
        })
        .collect();

    for output_id in to_wake {
        info!(?output_id, "waking DPMS-parked output on user input");
        if let Err(err) = wake_output(data, output_id) {
            warn!(?output_id, %err, "failed to wake output on user input");
        }
    }
}

/// Updates [`Topology::set_presence`] and broadcasts [`IpcEvent::OutputPresenceChanged`] when changed.
fn set_topology_presence_and_emit(
    state: &mut CompositorState,
    output_id: OutputId,
    presence: OutputPresence,
) {
    let changed = state
        .core
        .topology
        .get(output_id)
        .is_some_and(|record| record.presence != presence);
    if !changed {
        return;
    }
    if let Err(err) = state.core.topology.set_presence(output_id, presence) {
        warn!(?output_id, ?presence, %err, "failed to update output presence");
        return;
    }
    state.sync_output_windows_suspended_state(output_id);
    if let Some(record) = state.core.topology.get(output_id) {
        let snapshot = OutputSnapshot::from_record(output_id, record);
        state.emit_ipc_event(&IpcEvent::OutputPresenceChanged { output: snapshot });
    }
}

/// Arms the idle DPMS timer only if no timer is currently registered (zero-allocation on hot path).
fn ensure_idle_timer_armed(data: &mut UdevLoopData) {
    if data.idle_timer_token.is_none()
        && data
            .state
            .config
            .idle
            .effective_dpms_timeout_secs()
            .is_some()
    {
        arm_idle_timer(data);
    }
}

/// Computes remaining time before idle DPMS should engage, or `None` once `elapsed >= timeout`.
#[must_use]
pub(crate) fn remaining_idle_duration(timeout: Duration, elapsed: Duration) -> Option<Duration> {
    (elapsed < timeout).then(|| timeout.saturating_sub(elapsed))
}

/// Arms or resets the built-in idle DPMS timer from `config.idle.dpms_timeout_secs`.
fn arm_idle_timer(data: &mut UdevLoopData) {
    cancel_idle_timer(data);
    let Some(secs) = data.state.config.idle.effective_dpms_timeout_secs() else {
        return;
    };
    let duration = Duration::from_secs(secs);
    match data.loop_handle.insert_source(
        Timer::from_duration(duration),
        move |_deadline, (), loop_data| handle_idle_timeout(loop_data),
    ) {
        Ok(token) => {
            data.idle_timer_token = Some(token);
        }
        Err(err) => {
            warn!(?err, "failed to arm idle DPMS timer");
        }
    }
}

/// Cancels any currently armed idle DPMS timer.
fn cancel_idle_timer(data: &mut UdevLoopData) {
    if let Some(token) = data.idle_timer_token.take() {
        data.loop_handle.remove(token);
    }
}

/// Fires when the idle DPMS timer elapses; re-arms for the remaining window if newer input
/// arrived since the timer was scheduled, avoiding `calloop` timer churn on high-rate mouse input.
fn handle_idle_timeout(data: &mut UdevLoopData) -> TimeoutAction {
    if !data.session_active {
        data.idle_timer_token = None;
        return TimeoutAction::Drop;
    }

    let Some(secs) = data.state.config.idle.effective_dpms_timeout_secs() else {
        data.idle_timer_token = None;
        return TimeoutAction::Drop;
    };
    let timeout = Duration::from_secs(secs);

    if let Some(remaining) = remaining_idle_duration(timeout, data.last_input_at.elapsed()) {
        return TimeoutAction::ToDuration(remaining);
    }

    if should_inhibit_idle(&data.state) {
        debug!(
            timeout_secs = secs,
            "idle DPMS timeout deferred: inhibited by fullscreen window or idle inhibitor"
        );
        return TimeoutAction::ToDuration(timeout);
    }

    let active_outputs: Vec<OutputId> = data
        .state
        .core
        .topology
        .iter()
        .filter_map(|(id, record)| (record.presence == OutputPresence::Active).then_some(id))
        .collect();

    if !active_outputs.is_empty() {
        info!(
            timeout_secs = secs,
            count = active_outputs.len(),
            "idle DPMS timeout reached — parking active outputs"
        );
        for output_id in active_outputs {
            park_output(data, output_id, ParkReason::UserOrIdle);
        }
    }

    data.idle_timer_token = None;
    TimeoutAction::Drop
}

/// Returns `true` when idle DPMS blanking must be inhibited (any fullscreen window is present,
/// or an alive, mapped surface currently holds a `zwp_idle_inhibit_v1` inhibitor).
#[must_use]
pub(crate) fn should_inhibit_idle(state: &CompositorState) -> bool {
    let has_fullscreen = state
        .core
        .windows
        .iter()
        .any(|(_, record)| matches!(record.mode, WindowMode::Fullscreen { .. }));
    has_fullscreen || companion::has_active_idle_inhibitor(state)
}

/// Applies `[input]` pointer/touchpad settings (`accel_profile`, `pointer_speed`,
/// `natural_scroll`, `tap_to_click`, `disable_while_typing`, `middle_emulation`, `scroll_method`,
/// `left_handed`) to a single connected `libinput` device.
fn apply_input_config_to_device(device: &mut LibinputDevice, cfg: &InputConfig) {
    if device.config_accel_is_available() {
        let profile = libinput_accel_profile(cfg.accel_profile);
        if let Err(err) = device.config_accel_set_profile(profile) {
            debug!(
                device = device.name(),
                ?profile,
                ?err,
                "libinput device rejected accel profile"
            );
        }
        let speed = cfg.clamped_pointer_speed();
        if let Err(err) = device.config_accel_set_speed(speed) {
            debug!(
                device = device.name(),
                speed,
                ?err,
                "libinput device rejected pointer speed"
            );
        }
    }

    if device.config_scroll_has_natural_scroll()
        && let Err(err) = device.config_scroll_set_natural_scroll_enabled(cfg.natural_scroll)
    {
        debug!(
            device = device.name(),
            natural_scroll = cfg.natural_scroll,
            ?err,
            "libinput device rejected natural scroll setting"
        );
    }

    if device.config_tap_finger_count() > 0
        && let Err(err) = device.config_tap_set_enabled(cfg.tap_to_click)
    {
        debug!(
            device = device.name(),
            tap_to_click = cfg.tap_to_click,
            ?err,
            "libinput device rejected tap-to-click setting"
        );
    }

    if device.config_dwt_is_available()
        && let Err(err) = device.config_dwt_set_enabled(cfg.disable_while_typing)
    {
        debug!(
            device = device.name(),
            disable_while_typing = cfg.disable_while_typing,
            ?err,
            "libinput device rejected disable-while-typing setting"
        );
    }

    if let Some(middle_emulation) = cfg.middle_emulation
        && device.config_middle_emulation_is_available()
        && let Err(err) = device.config_middle_emulation_set_enabled(middle_emulation)
    {
        debug!(
            device = device.name(),
            middle_emulation,
            ?err,
            "libinput device rejected middle-emulation setting"
        );
    }

    if let Some(method) = cfg.scroll_method {
        let libinput_method = libinput_scroll_method(method);
        if device.config_scroll_methods().contains(&libinput_method)
            && let Err(err) = device.config_scroll_set_method(libinput_method)
        {
            debug!(
                device = device.name(),
                ?method,
                ?err,
                "libinput device rejected scroll method setting"
            );
        }
    }

    if device.config_left_handed_is_available()
        && let Err(err) = device.config_left_handed_set(cfg.left_handed)
    {
        debug!(
            device = device.name(),
            left_handed = cfg.left_handed,
            ?err,
            "libinput device rejected left-handed setting"
        );
    }
}

/// Re-applies `libinput` device settings and idle DPMS timer whenever `config.toml` has been
/// live-reloaded (`ReloadConfig`; XKB keymap/repeat is already applied in `CompositorState::reload_config`).
fn sync_live_config_if_reloaded(data: &mut UdevLoopData) {
    if data.state.config_generation == data.applied_config_generation {
        return;
    }
    data.applied_config_generation = data.state.config_generation;
    apply_live_input_and_idle_config(data);
}

/// Re-applies `[input]` and `[idle]` settings across all tracked `libinput` devices and timer.
fn apply_live_input_and_idle_config(data: &mut UdevLoopData) {
    let input_cfg = data.state.config.input.clone();
    for device in &mut data.input_devices {
        apply_input_config_to_device(device, &input_cfg);
    }
    data.last_input_at = Instant::now();
    arm_idle_timer(data);
    info!(
        devices = data.input_devices.len(),
        accel_profile = ?input_cfg.accel_profile,
        pointer_speed = input_cfg.clamped_pointer_speed(),
        natural_scroll = input_cfg.natural_scroll,
        dpms_timeout_secs = ?data.state.config.idle.effective_dpms_timeout_secs(),
        "re-applied live input and idle configuration"
    );
}

/// Maps `gwm_core::AccelProfile` to `libinput`'s `AccelProfile`.
#[must_use]
const fn libinput_accel_profile(profile: AccelProfile) -> LibinputAccelProfile {
    match profile {
        AccelProfile::Flat => LibinputAccelProfile::Flat,
        AccelProfile::Adaptive => LibinputAccelProfile::Adaptive,
    }
}

/// Maps `gwm_core::ScrollMethod` to `libinput`'s `ScrollMethod`.
#[must_use]
const fn libinput_scroll_method(method: ScrollMethod) -> LibinputScrollMethod {
    match method {
        ScrollMethod::NoScroll => LibinputScrollMethod::NoScroll,
        ScrollMethod::TwoFinger => LibinputScrollMethod::TwoFinger,
        ScrollMethod::Edge => LibinputScrollMethod::Edge,
        ScrollMethod::OnButtonDown => LibinputScrollMethod::OnButtonDown,
    }
}

/// Computes the refresh-paced fallback delay for delivering `wl_surface::frame` callbacks
/// when no visual damage occurred (`is_empty` or bare frame-callback commit).
#[must_use]
pub(crate) fn fallback_frame_callback_interval(refresh_mhz: u32) -> Duration {
    let refresh = if refresh_mhz > 0 {
        Duration::from_nanos(1_000_000_000_000 / u64::from(refresh_mhz))
    } else {
        EMPTY_FRAME_CALLBACK_MIN_INTERVAL
    };
    refresh.max(EMPTY_FRAME_CALLBACK_MIN_INTERVAL)
}

/// Computes which outputs need a redraw for a pointer move (`old_pos -> new_pos`).
///
/// Marks strictly the owning output of `old_pos` and the owning output of `new_pos` so seam
/// crossings atomically clear the source output and render the post-warp cursor on the
/// destination output without ever waking the adjacent output before crossing.
///
/// Returns an empty [`OutputSet`] when the cursor is hidden or stationary (e.g. `PointerConstraint::Locked`).
#[must_use]
fn pointer_motion_dirty_outputs(
    topology: &Topology,
    old_pos: LogicalPoint,
    new_pos: LogicalPoint,
    cursor_visible: bool,
) -> OutputSet {
    let mut set = OutputSet::default();
    if !cursor_visible || old_pos == new_pos {
        return set;
    }
    if let Some((old_id, _)) = topology.output_at(old_pos) {
        set.mark(old_id);
    }
    if let Some((new_id, _)) = topology.output_at(new_pos) {
        set.mark(new_id);
    }
    set
}

/// Arms a one-shot refresh-paced fallback timer to deliver pending `wl_surface::frame` callbacks
/// on `output_id` without invoking `DrmCompositor::render_frame` or binding GPU framebuffers.
fn arm_fallback_frame_callback_timer(data: &mut UdevLoopData, output_id: OutputId) {
    if !data.session_active {
        return;
    }
    let Some(slot) = data.outputs.get(output_id) else {
        return;
    };
    if slot.active.is_none()
        || slot.frame_callback_timer.is_some()
        || slot.render_state.is_flip_in_flight()
    {
        return;
    }

    let refresh_mhz = data
        .state
        .core
        .topology
        .get(output_id)
        .map_or(0, |record| record.spec.refresh_mhz);
    let interval = fallback_frame_callback_interval(refresh_mhz);

    match data
        .loop_handle
        .insert_source(Timer::from_duration(interval), move |_, (), loop_data| {
            if let Some(slot) = loop_data.outputs.get_mut(output_id) {
                slot.frame_callback_timer = None;
                if !loop_data.session_active
                    || slot.active.is_none()
                    || slot.render_state.is_flip_in_flight()
                {
                    return TimeoutAction::Drop;
                }
            }
            render::send_output_frame_callbacks(
                &loop_data.state,
                output_id,
                loop_data.state.clock.now(),
                Some(Duration::ZERO),
            );
            TimeoutAction::Drop
        }) {
        Ok(token) => {
            if let Some(slot) = data.outputs.get_mut(output_id) {
                slot.frame_callback_timer = Some(token);
            }
        }
        Err(err) => {
            warn!(
                ?output_id,
                ?err,
                "failed to arm fallback frame-callback timer"
            );
        }
    }
}

/// Cancels any pending one-shot fallback frame-callback timer for `output_id`.
fn cancel_fallback_frame_callback_timer(data: &mut UdevLoopData, output_id: OutputId) {
    if let Some(slot) = data.outputs.get_mut(output_id)
        && let Some(token) = slot.frame_callback_timer.take()
    {
        data.loop_handle.remove(token);
    }
}

/// Disarms any armed `VBlank`-phased render deadline `timerfd` for `output_id` (zero source churn).
fn cancel_render_deadline_timer(data: &mut UdevLoopData, output_id: OutputId) {
    if let Some(slot) = data.outputs.get_mut(output_id)
        && let Some(timer) = slot.render_deadline_timer.as_mut()
    {
        timer.cancel();
    }
}

/// Handles readability on `output_id`'s persistent `VBlank`-phased render deadline `timerfd`.
fn handle_render_deadline_timer(data: &mut UdevLoopData, output_id: OutputId) {
    let expired = data
        .outputs
        .get_mut(output_id)
        .and_then(|slot| slot.render_deadline_timer.as_mut())
        .is_some_and(PointerCoalesceTimer::consume_expiration);
    if !expired {
        return;
    }
    let should_render = data.outputs.get_mut(output_id).is_some_and(|slot| {
        data.session_active && slot.active.is_some() && slot.render_state.on_deadline_fired()
    });
    if should_render {
        render_output(data, output_id);
    }
}

/// Arms `output_id`'s persistent `VBlank`-phased render deadline `timerfd` for `delay`.
fn arm_render_deadline_timer(data: &mut UdevLoopData, output_id: OutputId, delay: Duration) {
    if !data.session_active {
        return;
    }
    let armed = data
        .outputs
        .get_mut(output_id)
        .and_then(|slot| {
            let timer = slot.render_deadline_timer.as_mut()?;
            match timer.rearm_duration(delay) {
                Ok(()) => {
                    slot.render_state.arm_deadline();
                    Some(())
                }
                Err(err) => {
                    warn!(?output_id, ?err, "failed to arm render deadline timerfd");
                    None
                }
            }
        })
        .is_some();
    if !armed {
        render_output(data, output_id);
    }
}

/// Disarms any armed dynamic triple-buffering missed-`VBlank` watchdog `timerfd` for `output_id`.
fn cancel_triple_buffer_timer(data: &mut UdevLoopData, output_id: OutputId) {
    if let Some(slot) = data.outputs.get_mut(output_id)
        && let Some(timer) = slot.triple_buffer_timer.as_mut()
    {
        timer.cancel();
    }
}

/// Handles readability on `output_id`'s persistent dynamic triple-buffering watchdog `timerfd`.
fn handle_triple_buffer_timer(data: &mut UdevLoopData, output_id: OutputId) {
    let expired = data
        .outputs
        .get_mut(output_id)
        .and_then(|slot| slot.triple_buffer_timer.as_mut())
        .is_some_and(PointerCoalesceTimer::consume_expiration);
    if !expired {
        return;
    }
    let should_queue_second = data.outputs.get_mut(output_id).is_some_and(|slot| {
        let can_triple = slot.active.as_ref().is_some_and(|active| {
            !active.vrr.active
                && !active.async_tearing_requested
                && active.pending_async_flip.is_none()
        });
        data.session_active
            && can_triple
            && !slot.hdr_waiting_other_vblank
            && matches!(
                slot.render_state,
                RenderState::WaitingForVBlank { dirty: true }
            )
    });
    if should_queue_second {
        trace!(
            ?output_id,
            "heavy frame missed VBlank; pre-rendering dynamic triple-buffered frame"
        );
        render_output(data, output_id);
    }
}

/// Arms the GNOME Mutter-style dynamic triple-buffering watchdog slightly past the expected
/// `VBlank` for the currently in-flight frame. If `VBlank` arrives on time, the `timerfd` is
/// disarmed with zero added latency and zero `calloop` source churn; if the GPU overruns `VBlank`
/// while new damage is pending, the watchdog pre-renders frame #2 into `DrmCompositor.queued_frame`
/// so GPU clocks stay boosted and the next `VBlank` flips immediately with zero pipeline bubble.
fn arm_triple_buffer_timer(data: &mut UdevLoopData, output_id: OutputId) {
    if !data.session_active {
        return;
    }
    let delay = {
        let Some(slot) = data.outputs.get(output_id) else {
            return;
        };
        let Some(active) = slot.active.as_ref() else {
            return;
        };
        if active.vrr.active
            || active.async_tearing_requested
            || active.pending_async_flip.is_some()
            || slot.hdr_waiting_other_vblank
            || !matches!(slot.render_state, RenderState::WaitingForVBlank { .. })
        {
            return;
        }
        let period = frame_pacing::refresh_period_from_mhz(active.mode_refresh_mhz);
        if period.is_zero() {
            return;
        }
        let now = Instant::now();
        let target = if let Some(last) = active.last_vblank_at {
            let elapsed = now.saturating_duration_since(last);
            let period_ns = period.as_nanos().max(1);
            let periods_ahead = u32::try_from(elapsed.as_nanos() / period_ns)
                .unwrap_or(1)
                .saturating_add(1);
            last + period.saturating_mul(periods_ahead) + TRIPLE_BUFFER_MISSED_VBLANK_GRACE
        } else {
            now + period + TRIPLE_BUFFER_MISSED_VBLANK_GRACE
        };
        target
            .saturating_duration_since(now)
            .max(Duration::from_micros(500))
    };

    if let Some(slot) = data.outputs.get_mut(output_id)
        && let Some(timer) = slot.triple_buffer_timer.as_mut()
        && let Err(err) = timer.rearm_duration(delay)
    {
        warn!(
            ?output_id,
            ?err,
            "failed to arm dynamic triple-buffering watchdog timerfd"
        );
    }
}

/// Cancels all per-output pacing, fallback frame-callback, and HDR retry timers (VT pause/shutdown).
fn cancel_all_fallback_frame_callback_timers(data: &mut UdevLoopData) {
    data.scheduled_outputs_buf.clear();
    for (id, slot) in &data.outputs {
        if slot.frame_callback_timer.is_some()
            || slot.hdr_retry_timer.is_some()
            || slot
                .render_deadline_timer
                .as_ref()
                .is_some_and(PointerCoalesceTimer::is_armed)
            || slot
                .triple_buffer_timer
                .as_ref()
                .is_some_and(PointerCoalesceTimer::is_armed)
        {
            data.scheduled_outputs_buf.push(id);
        }
    }
    for idx in 0..data.scheduled_outputs_buf.len() {
        let output_id = data.scheduled_outputs_buf[idx];
        cancel_fallback_frame_callback_timer(data, output_id);
        cancel_render_deadline_timer(data, output_id);
        cancel_triple_buffer_timer(data, output_id);
        cancel_hdr_retry_timer(data, output_id);
        if let Some(slot) = data.outputs.get_mut(output_id) {
            slot.hdr_waiting_other_vblank = false;
        }
    }
}

/// Returns `true` when any other active output on `card1` currently has a page flip in flight.
fn other_output_waiting_for_vblank(
    outputs: &SecondaryMap<OutputId, OutputSlot>,
    exclude: OutputId,
) -> bool {
    outputs.iter().any(|(id, slot)| {
        id != exclude && slot.active.is_some() && slot.render_state.is_flip_in_flight()
    })
}

/// Arms a short one-shot timer to render (or retry) `output_id` right after a non-blocking DRM
/// HDR10/SDR connector flip completes on `DP-1`.
fn arm_hdr_retry_timer(data: &mut UdevLoopData, output_id: OutputId, delay: Duration) {
    if !data.session_active {
        return;
    }
    let Some(slot) = data.outputs.get(output_id) else {
        return;
    };
    if slot.active.is_none() || slot.hdr_retry_timer.is_some() {
        return;
    }

    match data
        .loop_handle
        .insert_source(Timer::from_duration(delay), move |_, (), loop_data| {
            let should_render = loop_data.outputs.get_mut(output_id).is_some_and(|slot| {
                slot.hdr_retry_timer = None;
                slot.scene_dirty = true;
                loop_data.session_active && slot.active.is_some() && slot.render_state.mark_dirty()
            });
            if should_render {
                render_output(loop_data, output_id);
            }
            TimeoutAction::Drop
        }) {
        Ok(token) => {
            if let Some(slot) = data.outputs.get_mut(output_id) {
                slot.hdr_retry_timer = Some(token);
            }
        }
        Err(err) => {
            warn!(
                ?output_id,
                ?err,
                "failed to arm HDR post-commit retry timer"
            );
        }
    }
}

/// Cancels any pending one-shot HDR post-commit retry timer for `output_id`.
fn cancel_hdr_retry_timer(data: &mut UdevLoopData, output_id: OutputId) {
    if let Some(slot) = data.outputs.get_mut(output_id)
        && let Some(token) = slot.hdr_retry_timer.take()
    {
        data.loop_handle.remove(token);
    }
}

/// Applies accumulated per-output visual damage and pure frame-callback work from [`CompositorState`],
/// never waking unrelated outputs or invoking GPU rendering for bare `wl_surface::frame` commits.
fn apply_pending_redraw(data: &mut UdevLoopData) {
    let pending = data.state.take_pending_redraw();
    let has_screencopy = data.state.protocols.screencopy.has_actionable_pending();
    let has_image_copy = data
        .state
        .protocols
        .image_copy_capture
        .has_actionable_pending();
    let has_capture = has_screencopy || has_image_copy;
    if pending.dirty.is_empty() && pending.frame_callbacks.is_empty() && !has_capture {
        return;
    }
    let unoccluded = if !pending.dirty.is_empty() || has_image_copy {
        data.state.recompute_window_occlusion();
        data.state.take_pending_redraw()
    } else {
        crate::state::PendingRedraw::default()
    };
    if !data.session_active {
        if has_screencopy {
            data.state.protocols.screencopy.fail_all_pending();
        }
        if has_image_copy {
            data.state.protocols.image_copy_capture.fail_all_pending();
        }
        return;
    }

    data.scheduled_outputs_buf.clear();
    let mut inactive_outputs: [Option<OutputId>; 8] = [None; 8];
    let mut inactive_len = 0_usize;

    for (output_id, record) in data.state.core.topology.iter() {
        let slot_active = data
            .outputs
            .get(output_id)
            .is_some_and(|slot| slot.active.is_some());
        if record.presence != OutputPresence::Active || !slot_active {
            if has_capture && inactive_len < inactive_outputs.len() {
                inactive_outputs[inactive_len] = Some(output_id);
                inactive_len += 1;
            }
            continue;
        }
        let needs_capture = (has_screencopy
            && data
                .state
                .protocols
                .screencopy
                .has_actionable_pending_for(output_id))
            || (has_image_copy
                && data
                    .state
                    .protocols
                    .image_copy_capture
                    .has_actionable_pending_for(&data.state.core.windows, output_id));
        let is_dirty = pending.dirty.contains(output_id) || unoccluded.dirty.contains(output_id);
        let has_frame_cbs = pending.frame_callbacks.contains(output_id)
            || unoccluded.frame_callbacks.contains(output_id);
        if is_dirty || needs_capture {
            if let Some(slot) = data.outputs.get_mut(output_id)
                && slot.active.is_some()
            {
                slot.scene_dirty = true;
                slot.render_state.mark_dirty();
            }
        } else if has_frame_cbs {
            data.scheduled_outputs_buf.push(output_id);
        }
    }

    for output_id in inactive_outputs.into_iter().take(inactive_len).flatten() {
        data.state
            .protocols
            .screencopy
            .fail_pending_for_output(output_id);
        data.state
            .protocols
            .image_copy_capture
            .stop_sessions_for_output(output_id);
    }

    for idx in 0..data.scheduled_outputs_buf.len() {
        let output_id = data.scheduled_outputs_buf[idx];
        arm_fallback_frame_callback_timer(data, output_id);
    }
}

/// Marks every active, unparked output dirty so it renders on the next dispatch flush.
fn schedule_all_active_outputs(data: &mut UdevLoopData) {
    if !data.session_active {
        return;
    }
    for (output_id, record) in data.state.core.topology.iter() {
        if record.presence != OutputPresence::Active {
            continue;
        }
        if let Some(slot) = data.outputs.get_mut(output_id)
            && slot.active.is_some()
        {
            slot.scene_dirty = true;
            slot.render_state.mark_dirty();
        }
    }
}

/// Schedules `output_id` via `VBlank`-phased render deadline pacing when inside an active refresh
/// stream, or renders immediately when waking from idle, running VRR/async tearing, or already
/// within the render deadline window.
fn schedule_or_render_output(data: &mut UdevLoopData, output_id: OutputId) {
    if !data.session_active {
        return;
    }
    let delay = data.outputs.get(output_id).and_then(|slot| {
        let active = slot.active.as_ref()?;
        if slot.hdr_waiting_other_vblank {
            return None;
        }
        let period = frame_pacing::refresh_period_from_mhz(active.mode_refresh_mhz);
        compute_render_deadline_delay(
            Instant::now(),
            active.last_vblank_at,
            period,
            active.estimated_render_time,
            active.vrr.active,
            active.async_tearing_requested,
        )
    });
    if let Some(wait) = delay {
        arm_render_deadline_timer(data, output_id, wait);
    } else {
        render_output(data, output_id);
    }
}

/// Renders or deadline-schedules every active output whose [`RenderState`] is currently
/// [`RenderState::Scheduled`], reusing `scheduled_outputs_buf` for zero per-frame heap allocation.
fn flush_scheduled_outputs(data: &mut UdevLoopData) {
    if !data.session_active {
        return;
    }
    data.scheduled_outputs_buf.clear();
    for (id, slot) in &data.outputs {
        if slot.active.is_some() && slot.render_state == RenderState::Scheduled {
            data.scheduled_outputs_buf.push(id);
        }
    }

    for idx in 0..data.scheduled_outputs_buf.len() {
        let output_id = data.scheduled_outputs_buf[idx];
        schedule_or_render_output(data, output_id);
    }
}

/// Snapshot of per-output window and layer state used for Direct Scanout, VRR, HDR10, and async tearing.
#[derive(Default)]
#[allow(clippy::struct_excessive_bools)]
struct OutputScanoutInspection {
    has_single_eligible_window: bool,
    has_vrr_eligible_fullscreen: bool,
    fullscreen_surface: Option<WlSurface>,
    fullscreen_hdr_description: Option<SurfaceImageDescription>,
    /// `true` only when the fullscreen root surface itself is native `BT.2020 + ST2084 PQ`
    /// (eligible for zero-copy HDR10 Direct Scanout without GLES color conversion).
    fullscreen_hdr_passthrough: bool,
    /// `true` when every surface in the fullscreen tree has opaque `wp-alpha-modifier-v1` (`1.0`).
    fullscreen_opaque_alpha: bool,
    has_blocking_layers: bool,
}

/// Inspects visible windows and `Overlay`/`Top` layers on `output_id` for Direct Scanout, VRR, & HDR10.
fn inspect_output_scanout_state(
    state: &CompositorState,
    output_id: OutputId,
) -> OutputScanoutInspection {
    let mut visible_count = 0_usize;
    let mut eligible_window = false;
    let mut vrr_fullscreen = false;
    let mut fullscreen_surface = None;

    for (window_id, record) in state.core.windows.windows_on_output(output_id) {
        if record.minimized || state.is_window_occluded(window_id) {
            continue;
        }
        visible_count += 1;
        match record.mode {
            WindowMode::Fullscreen { vrr_eligible } => {
                eligible_window = true;
                if vrr_eligible {
                    vrr_fullscreen = true;
                }
                if (fullscreen_surface.is_none() || state.core.windows.focused() == Some(window_id))
                    && let Some(win) = state.desktop.windows.get(window_id)
                {
                    fullscreen_surface = xwayland::window_wl_surface(win);
                }
            }
            WindowMode::Maximized => {
                // Solo zero-SSD zero-border maximized windows on DP-1 can direct-scanout cleanly.
                if !state.window_has_ssd(window_id) {
                    eligible_window = true;
                }
            }
            WindowMode::Floating(_) | WindowMode::Snapped(_) => {}
        }
    }

    let fullscreen_hdr_description = fullscreen_surface
        .as_ref()
        .and_then(color_management::find_tree_hdr_description);
    let fullscreen_hdr_passthrough = fullscreen_surface
        .as_ref()
        .and_then(color_management::surface_image_description)
        .is_some_and(|desc| desc.is_direct_hdr10_passthrough());
    let fullscreen_opaque_alpha = fullscreen_surface
        .as_ref()
        .is_none_or(frame_pacing::surface_tree_is_opaque_alpha);

    let has_blocking_layers = state.desktop.outputs.get(output_id).is_some_and(|output| {
        let map = layer_map_for_output(output);
        map.layers_on(Layer::Overlay).next().is_some() || map.layers_on(Layer::Top).next().is_some()
    });

    let animating_on_output = state.animations.has_active_on_output(output_id);
    OutputScanoutInspection {
        has_single_eligible_window: !animating_on_output && visible_count == 1 && eligible_window,
        has_vrr_eligible_fullscreen: vrr_fullscreen,
        fullscreen_surface,
        fullscreen_hdr_description,
        fullscreen_hdr_passthrough,
        fullscreen_opaque_alpha,
        has_blocking_layers,
    }
}

/// Threshold above which `render_output`, `VBlank`, and main-loop stalls emit a structured
/// diagnostic warning with millisecond phase timings (silent at normal 240 Hz frame times).
const SLOW_STALL_WARN_THRESHOLD: Duration = Duration::from_millis(12);

/// Retry pacing delay for transient `-EBUSY` on `DrmCompositor::queue_frame`.
const HDR_NONBLOCK_RETRY_DELAY: Duration = Duration::from_millis(6);

/// Synchronizes `DP-1` hardware HDR10 (`Colorspace=BT2020_RGB` + `HDR_OUTPUT_METADATA` +
/// `GAMMA_LUT=0`) strictly on `SDR <-> HDR10` fullscreen transitions BEFORE frame elements are
/// built, returning `(hdr_active, hdr_transitioned)`.
///
/// Uses a clean Smithay-native `DrmCompositor::clear()` (`ACTIVE=0, CRTC_ID=0`) -> stage inactive
/// connector/CRTC color properties -> Smithay `AtomicDrmSurface::commit()` (`ACTIVE=1, MODE_ID,
/// CRTC_ID`, first real target-transfer-function framebuffer) under `ScopedNormalPriority`,
/// matching GNOME Mutter's proven `NVKMS_IOCTL_SET_MODE` sequence on NVIDIA `DisplayPort` 1.4 DSC.
#[allow(clippy::too_many_lines)]
fn sync_output_hdr(
    data: &mut UdevLoopData,
    output_id: OutputId,
    role: MonitorRole,
    scanout: &OutputScanoutInspection,
) -> (bool, bool) {
    if !matches!(role, MonitorRole::Primary) {
        return (false, false);
    }

    let hdr_cfg = data.state.config.hdr;
    let desired_hdr = if hdr_cfg.allows_fullscreen_hdr(role) {
        scanout
            .fullscreen_hdr_description
            .filter(SurfaceImageDescription::has_hdr_headroom)
    } else {
        None
    };

    let (needs_commit, current_active) =
        match data.outputs.get(output_id).and_then(|s| s.active.as_ref()) {
            Some(active) => {
                let needs = if desired_hdr.is_some() {
                    active.hdr.needs_hdr10_enable()
                } else {
                    active.hdr.needs_sdr_reset(false)
                };
                (needs, active.hdr.active)
            }
            None => return (false, false),
        };

    // Wait for HDMI-A-1 (or any other active output on card1) to finish any in-flight flip on
    // the shared GPU EVO channel before running a clean DP-1 HDR modeset transition.
    if needs_commit && other_output_waiting_for_vblank(&data.outputs, output_id) {
        if let Some(slot) = data.outputs.get_mut(output_id) {
            slot.hdr_waiting_other_vblank = true;
        }
        return (current_active, false);
    }

    let Some(slot) = data.outputs.get_mut(output_id) else {
        return (false, false);
    };
    slot.hdr_waiting_other_vblank = false;
    let Some(active) = slot.active.as_mut() else {
        return (false, false);
    };
    let fd = data.drm_device.device_fd();

    let (hdr_active, transitioned, light_levels) = if let Some(desc) = desired_hdr {
        if needs_commit {
            let blob = desc.to_drm_hdr_metadata_blob(&hdr_cfg);
            let levels = desc.resolved_light_levels(&hdr_cfg);
            info!(
                ?output_id,
                tf = ?desc.transfer_function,
                primaries = ?desc.primaries,
                max_cll = levels.0,
                max_fall = levels.1,
                "clearing DP-1 CRTC for clean HDR10 modeset (BT2020_RGB + ST2084 PQ)"
            );
            let _normal_prio = crate::rt::temporarily_drop_rt_priority();
            if let Err(err) = active.compositor.clear() {
                warn!(
                    ?output_id,
                    ?err,
                    "DrmCompositor::clear failed before DP-1 HDR10 transition; latching SDR fallback"
                );
                active.hdr.fallback_latched = true;
                (active.hdr.active, false, active.hdr.active_light_levels)
            } else {
                match active.hdr.stage_hdr10_inactive(fd, blob, levels) {
                    Ok(true) => {
                        info!(
                            ?output_id,
                            max_cll = levels.0,
                            max_fall = levels.1,
                            "staged DP-1 HDR10 connector properties; committing fresh HDR10 frame"
                        );
                        (true, true, Some(levels))
                    }
                    Ok(false) => (active.hdr.active, true, active.hdr.active_light_levels),
                    Err(err) => {
                        warn!(
                            ?output_id,
                            %err,
                            "failed staging DP-1 HDR10 properties; restoring SDR fallback"
                        );
                        let _ = active.hdr.reset_to_sdr(fd, true);
                        active.hdr.fallback_latched = true;
                        (false, true, None)
                    }
                }
            }
        } else {
            (active.hdr.active, false, active.hdr.active_light_levels)
        }
    } else if needs_commit {
        info!(
            ?output_id,
            "clearing DP-1 CRTC for clean restore to pure 10-bit SDR sRGB"
        );
        let _normal_prio = crate::rt::temporarily_drop_rt_priority();
        if let Err(err) = active.compositor.clear() {
            warn!(
                ?output_id,
                ?err,
                "DrmCompositor::clear failed before DP-1 SDR restore; attempting property reset"
            );
        }
        match active.hdr.reset_to_sdr(fd, false) {
            Ok(changed) => {
                if changed {
                    info!(
                        ?output_id,
                        "staged DP-1 SDR connector properties; committing fresh SDR frame"
                    );
                }
                (false, true, None)
            }
            Err(err) => {
                warn!(?output_id, %err, "failed restoring DP-1 connector to SDR");
                (active.hdr.active, true, active.hdr.active_light_levels)
            }
        }
    } else {
        active.hdr.fallback_latched = false;
        (false, false, None)
    };

    let hdr_gen_changed = active.applied_hdr_generation != data.state.hdr_render_generation;
    if hdr_gen_changed {
        active.applied_hdr_generation = data.state.hdr_render_generation;
    }
    if transitioned || hdr_gen_changed {
        active.compositor.reset_buffers();
        data.render_cache.shaders.invalidate_output(output_id);
    }

    let (max_cll, max_fall) = match light_levels {
        Some((cll, fall)) if hdr_active => (Some(cll), Some(fall)),
        _ => (None, None),
    };
    data.state.set_dp1_hdr_active(hdr_active, max_cll, max_fall);
    (hdr_active, transitioned)
}

/// Applies conditional fullscreen-only VRR (`DP-1`) and tracks `wp-tearing-control-v1` hints,
/// mutating DRM properties strictly on state transitions (zero per-frame ioctl churn).
fn sync_output_vrr_and_tearing(
    active: &mut ActiveOutputSurface,
    state: &CompositorState,
    async_flip_support: tearing_control::AsyncPageFlipSupport,
    output_id: OutputId,
    role: MonitorRole,
    scanout: &OutputScanoutInspection,
) -> bool {
    let vrr_capable = !matches!(active.vrr_support, VrrSupport::NotSupported);
    let policy_want_vrr =
        shaders::should_enable_vrr(role, vrr_capable, scanout.has_vrr_eligible_fullscreen);
    let want_vrr = active.vrr.desired_vrr(policy_want_vrr);
    if want_vrr != active.vrr.active {
        match active.compositor.use_vrr(want_vrr) {
            Ok(()) => {
                let actual = active.compositor.vrr_enabled();
                active.vrr.on_use_vrr_result(want_vrr, actual);
                info!(
                    ?output_id,
                    vrr_active = active.vrr.active,
                    "updated DP-1 conditional fullscreen-only VRR_ENABLED state"
                );
            }
            Err(err) => {
                warn!(
                    ?output_id,
                    want_vrr,
                    ?err,
                    "failed to toggle DRM VRR_ENABLED"
                );
                let actual = active.compositor.vrr_enabled();
                active.vrr.on_use_vrr_result(false, actual);
                if want_vrr && !actual {
                    active.vrr.fallback_latched = true;
                }
            }
        }
    }

    let wants_tearing = scanout
        .fullscreen_surface
        .as_ref()
        .is_some_and(|surface| state.surface_wants_tearing(surface));
    let want_async = shaders::should_request_async_tearing(
        role,
        scanout.fullscreen_surface.is_some(),
        active.vrr.active,
        wants_tearing,
    );
    if want_async != active.async_tearing_requested {
        active.async_tearing_requested = want_async;
        active.async_fallback_latched = false;
        let supported = async_flip_support.supports_path(active.compositor.surface().is_legacy());
        debug!(
            ?output_id,
            async_tearing = want_async,
            drm_async_supported = supported,
            "updated fullscreen wp-tearing-control-v1 presentation hint"
        );
    }

    active.vrr.active
}

/// Whether the underlying DRM surface commits via atomic KMS or legacy page-flip ioctls.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum DrmCommitMode {
    Atomic,
    Legacy,
}

/// Primary-plane Direct Scanout policy for a single output frame.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum PrimaryScanoutPolicy {
    /// Never bypass GLES compositing (e.g. multiple windows, overlays, or post-process active).
    Disabled,
    /// Allow Direct Scanout only when the client buffer matches the `AB30` swapchain format
    /// (safe for solo maximized desktop windows without triggering NVIDIA `AB30 <-> XR24` flips).
    MatchSwapchainFormat,
    /// Allow cross-format Direct Scanout (`ALLOW_PRIMARY_PLANE_SCANOUT_ANY`) on atomic DRM for
    /// true `WindowMode::Fullscreen` windows (8-bit SDR games & `XB30` HDR games on `AB30`).
    AllowAnyFormat,
}

/// Computes `DrmCompositor::render_frame` flags for an output frame.
///
/// - Hardware cursor-plane scanout (`ALLOW_CURSOR_PLANE_SCANOUT`) is enabled whenever
///   `allow_hw_cursor` is true (active SDR output without a latched cursor-plane driver fallback) —
///   including on desktop when `srgb_clamp` / `ips_sharpen` post-processing is active, because
///   cursor elements are kept on top of `PostProcessElement` rather than baked into the offscreen FBO.
/// - Primary-plane direct scanout (`ALLOW_PRIMARY_PLANE_SCANOUT`) remains strictly gated on
///   `!has_post_process` and `primary_scanout != PrimaryScanoutPolicy::Disabled`.
/// - Cross-format atomic direct scanout (`ALLOW_PRIMARY_PLANE_SCANOUT_ANY`) is strictly limited to
///   `PrimaryScanoutPolicy::AllowAnyFormat` (true `WindowMode::Fullscreen` windows) so maximized
///   8-bit desktop apps (Chrome, Electron, IDEs) never trigger NVIDIA `ATOMIC_TEST_ONLY` or
///   `AB30 <-> XR24` primary-plane format switching during 240 Hz cursor motion.
#[must_use]
pub(crate) fn compute_frame_flags(
    primary_scanout: PrimaryScanoutPolicy,
    has_post_process: bool,
    allow_hw_cursor: bool,
    commit_mode: DrmCommitMode,
) -> FrameFlags {
    let mut flags = FrameFlags::empty();
    if allow_hw_cursor {
        flags |= FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT;
    }
    if !has_post_process && primary_scanout != PrimaryScanoutPolicy::Disabled {
        flags |= FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT;
        if commit_mode == DrmCommitMode::Atomic
            && primary_scanout == PrimaryScanoutPolicy::AllowAnyFormat
        {
            flags |= FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT_ANY;
        }
    }
    flags
}

fn prepare_locked_output_frame_elements(
    data: &mut UdevLoopData,
    output_id: OutputId,
    scale: Scale<f64>,
    allow_hw_cursor: bool,
    commit_mode: DrmCommitMode,
) -> (bool, FrameFlags) {
    data.elements_buf.clear();
    data.post_elements_buf.clear();
    data.render_cache.shaders.invalidate_output(output_id);
    render::build_raw_output_elements(
        &mut data.renderer,
        &mut data.state,
        &mut data.render_cache,
        output_id,
        scale,
        &mut data.elements_buf,
    );
    (
        false,
        compute_frame_flags(
            PrimaryScanoutPolicy::Disabled,
            false,
            allow_hw_cursor,
            commit_mode,
        ),
    )
}

/// Builds raw elements for `output_id`, executes any active per-output GLES post-process shader
/// pass on the scene (excluding the cursor so desktop cursor motion stays on the hardware cursor
/// plane), and returns `(use_post_elements_buf, frame_flags)`.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn prepare_output_frame_elements(
    data: &mut UdevLoopData,
    output_id: OutputId,
    role: MonitorRole,
    bounds: gwm_core::LogicalRect,
    clear_color: Color32F,
    scanout: &OutputScanoutInspection,
    hdr_active: bool,
    scene_dirty: bool,
    allow_hw_cursor: bool,
    commit_mode: DrmCommitMode,
) -> (bool, FrameFlags) {
    let scale = Scale::from(1.0);
    if data.state.is_session_locked() {
        return prepare_locked_output_frame_elements(
            data,
            output_id,
            scale,
            allow_hw_cursor,
            commit_mode,
        );
    }
    let now = Instant::now();
    let shader_cfg = *data.state.shader_state();
    let dim_mult = data.state.oled_dim_multiplier(now);
    // Gate primary-plane Direct Scanout when GLES color conversion is needed:
    // - HDR10 output active with non-PQ/BT.2020 surface (e.g. scRGB FP16, HLG, or SDR overlays)
    // - SDR output hosting an HDR surface (e.g. HDR mode = "off") that needs HDR->SDR tone-mapping.
    let hdr_requires_gles_transform = if hdr_active {
        !scanout.fullscreen_hdr_passthrough
    } else {
        scanout.fullscreen_hdr_description.is_some()
    };
    let has_dnd_icon_on_output = data.state.active_dnd_icon().is_some()
        && render::cursor_belongs_to_output(
            &data.state.core.topology,
            data.state.pointer_location,
            output_id,
        );
    let ds_eligible = !hdr_requires_gles_transform
        && scanout.fullscreen_opaque_alpha
        && shaders::is_direct_scanout_eligible(DirectScanoutEligibility {
            role,
            has_single_eligible_window: scanout.has_single_eligible_window,
            has_blocking_layers: scanout.has_blocking_layers || has_dnd_icon_on_output,
            has_pending_screencopy: data
                .state
                .protocols
                .screencopy
                .has_actionable_pending_for(output_id)
                || data
                    .state
                    .protocols
                    .image_copy_capture
                    .has_actionable_pending_for(&data.state.core.windows, output_id),
            oled_dim_active: !hdr_active && shader_cfg.oled_idle_dim && dim_mult < 0.999,
        });
    // Never run the sRGB gamut-clamp / SDR idle-dim post-process pass on an active HDR10 PQ frame.
    let pass = if hdr_active {
        OutputShaderPass::None
    } else {
        render::output_shader_pass(&data.state, output_id, now, ds_eligible)
    };

    data.post_elements_buf.clear();

    let use_post_buf = if matches!(pass, OutputShaderPass::None) {
        data.elements_buf.clear();
        data.render_cache.shaders.invalidate_output(output_id);
        render::build_raw_output_elements(
            &mut data.renderer,
            &mut data.state,
            &mut data.render_cache,
            output_id,
            scale,
            &mut data.elements_buf,
        );
        false
    } else {
        let dest_local = Rectangle::<i32, Logical>::new((0, 0).into(), (bounds.w, bounds.h).into());
        // Cursor-only fast path: when only the pointer moved (`!scene_dirty`), reuse the already-
        // rendered offscreen post-process texture without rebuilding scene elements, binding the
        // offscreen FBO, or touching GLES. `DrmCompositor` then updates ONLY the hardware cursor
        // plane (`primary_plane.skip = true`).
        let maybe_post = if !scene_dirty && !has_dnd_icon_on_output {
            data.render_cache
                .shaders
                .cached_output_pass(output_id, dest_local, scale, pass)
        } else {
            None
        };
        let (post_elem, reused_cached) = if let Some(cached) = maybe_post {
            data.elements_buf.clear();
            (Some(cached), true)
        } else {
            data.elements_buf.clear();
            // Render ONLY non-cursor scene layers into the cached offscreen post-process FBO so
            // moving the mouse never invalidates the offscreen FBO or triggers a full GLES pass.
            render::build_raw_output_scene_elements(
                &mut data.renderer,
                &mut data.state,
                &mut data.render_cache,
                output_id,
                scale,
                &mut data.elements_buf,
            );
            (
                data.render_cache.shaders.render_output_pass(
                    &mut data.renderer,
                    output_id,
                    dest_local,
                    scale,
                    clear_color,
                    &data.elements_buf,
                    pass,
                ),
                false,
            )
        };
        let _ = reused_cached;
        if let Some(post_elem) = post_elem {
            // Keep cursor elements in front of `PostProcessElement` (`Kind::Cursor` at z-index 0)
            // so `DrmCompositor` assigns them to the hardware DRM cursor plane on desktop.
            render::push_output_cursor_elements(
                &mut data.renderer,
                &mut data.state,
                output_id,
                scale,
                &mut data.post_elements_buf,
            );
            render::push_output_dnd_icon_elements(
                &mut data.renderer,
                &data.state,
                &mut data.render_cache,
                output_id,
                scale,
                &mut data.post_elements_buf,
            );
            data.post_elements_buf
                .push(GwmRenderElement::PostProcess(post_elem));
            true
        } else {
            // Post-process shader failed: rebuild full raw elements including cursor cleanly.
            data.elements_buf.clear();
            render::build_raw_output_elements(
                &mut data.renderer,
                &mut data.state,
                &mut data.render_cache,
                output_id,
                scale,
                &mut data.elements_buf,
            );
            false
        }
    };

    let primary_scanout = if !ds_eligible {
        PrimaryScanoutPolicy::Disabled
    } else if scanout.fullscreen_surface.is_some() {
        PrimaryScanoutPolicy::AllowAnyFormat
    } else {
        PrimaryScanoutPolicy::MatchSwapchainFormat
    };
    let frame_flags = compute_frame_flags(primary_scanout, use_post_buf, allow_hw_cursor, commit_mode);
    (use_post_buf, frame_flags)
}

/// Renders and queues a single frame for `output_id` via its independent [`DrmCompositor`],
/// applying Direct Scanout + conditional fullscreen-only VRR (`DP-1`) and per-output GLES
/// post-process shaders (`DP-1` OLED sRGB/idle-dim, `HDMI-A-1` CAS sharpening).
#[allow(clippy::too_many_lines)]
fn render_output(data: &mut UdevLoopData, output_id: OutputId) {
    if !data.session_active {
        return;
    }
    let render_started_at = Instant::now();
    if data.state.animations.tick(render_started_at) {
        data.state.recompute_window_occlusion();
    }
    let has_active_animations = data.state.animations.has_active_on_output(output_id);
    cancel_render_deadline_timer(data, output_id);
    let Some((role, bounds)) = data
        .state
        .core
        .topology
        .get(output_id)
        .map(|record| (record.spec.role, record.spec.logical_bounds))
    else {
        return;
    };
    let clear_color = if data.state.is_session_locked() {
        Color32F::from(render::OLED_PRIMARY_BG)
    } else {
        Color32F::from(render::background_color_for_role(role))
    };
    let scanout = if data.state.is_session_locked() {
        OutputScanoutInspection::default()
    } else {
        inspect_output_scanout_state(&data.state, output_id)
    };
    // Sync DP-1 hardware HDR10 BEFORE building frame elements so color-transform shaders and
    // Direct Scanout eligibility match the target transfer function on this exact frame.
    let (hdr_active, hdr_transitioned) = sync_output_hdr(data, output_id, role, &scanout);
    let (scene_dirty, allow_hw_cursor, commit_mode) = data.outputs.get_mut(output_id).map_or(
        (true, false, DrmCommitMode::Legacy),
        |slot| {
            let dirty = slot.scene_dirty || hdr_transitioned || has_active_animations;
            slot.scene_dirty = false;
            let (hw_cursor, mode) =
                slot.active
                    .as_ref()
                    .map_or((false, DrmCommitMode::Legacy), |active| {
                        let mode = if active.compositor.surface().is_legacy() {
                            DrmCommitMode::Legacy
                        } else {
                            DrmCommitMode::Atomic
                        };
                        (!hdr_active && !active.cursor_plane_fallback, mode)
                    });
            (dirty, hw_cursor, mode)
        },
    );
    let t_prepare = Instant::now();
    let (use_post_buf, frame_flags) = prepare_output_frame_elements(
        data,
        output_id,
        role,
        bounds,
        clear_color,
        &scanout,
        hdr_active,
        scene_dirty,
        allow_hw_cursor,
        commit_mode,
    );
    let prepare_ms = t_prepare.elapsed().as_secs_f64() * 1_000.0;

    let Some(slot) = data.outputs.get_mut(output_id) else {
        return;
    };
    let Some(active) = slot.active.as_mut() else {
        slot.render_state.reset();
        return;
    };

    let vrr_active = sync_output_vrr_and_tearing(
        active,
        &data.state,
        data.async_flip_support,
        output_id,
        role,
        &scanout,
    );
    let render_elements = if use_post_buf {
        &data.post_elements_buf
    } else {
        &data.elements_buf
    };

    let t_render_frame = Instant::now();
    let render_result = match active.compositor.render_frame(
        &mut data.renderer,
        render_elements,
        clear_color,
        frame_flags,
    ) {
        Ok(res) => res,
        Err(err) => {
            warn!(
                ?output_id,
                crtc = ?active.crtc,
                ?err,
                "DrmCompositor::render_frame failed"
            );
            slot.render_state.on_empty_frame();
            return;
        }
    };
    let render_frame_ms = t_render_frame.elapsed().as_secs_f64() * 1_000.0;

    let direct_scanout_active = matches!(
        render_result.primary_element,
        PrimaryPlaneElement::Element(_)
    );
    let used_cursor_plane = render_result.cursor_element.is_some();
    active.last_frame_used_cursor_plane = used_cursor_plane;

    if render_result.is_empty {
        drop(render_result);
        slot.render_state.on_empty_frame();
        if hdr_transitioned {
            // Never leave an output cleared/inactive after an HDR modeset transition.
            arm_hdr_retry_timer(data, output_id, HDR_NONBLOCK_RETRY_DELAY);
        }
        data.state
            .update_output_telemetry(output_id, direct_scanout_active, vrr_active);
        if data.state.is_session_locked() {
            let _ = data
                .state
                .protocols
                .session_lock_runtime
                .note_output_cleared(output_id, &data.state.core.topology);
        }
        maybe_fulfill_screencopy(data, output_id);
        if has_active_animations {
            let period = data
                .outputs
                .get(output_id)
                .and_then(|s| s.active.as_ref())
                .map_or(Duration::from_millis(8), |a| {
                    frame_pacing::refresh_period_from_mhz(a.mode_refresh_mhz)
                        .max(Duration::from_millis(4))
                });
            if let Some(slot) = data.outputs.get_mut(output_id) {
                slot.scene_dirty = true;
            }
            arm_render_deadline_timer(data, output_id, period);
        }
        if render::has_pending_frame_callbacks(&data.state, output_id) {
            arm_fallback_frame_callback_timer(data, output_id);
        }
        return;
    }

    let needs_sync = render_result.needs_sync();
    let t_sync_wait = Instant::now();
    if needs_sync
        && let PrimaryPlaneElement::Swapchain(ref swap_elem) = render_result.primary_element
        && let Err(err) = swap_elem.sync.wait()
    {
        warn!(
            ?output_id,
            ?err,
            "failed waiting on swapchain render sync point"
        );
    }
    let sync_wait_ms = t_sync_wait.elapsed().as_secs_f64() * 1_000.0;

    // Check whether this direct-scanout frame is eligible for a real DRM async (tearing) flip.
    let async_candidate_buf: Option<WaylandBuffer> = if !slot.render_state.is_flip_in_flight()
        && tearing_control::can_submit_async_flip(tearing_control::AsyncFlipEligibility {
            async_tearing_requested: active.async_tearing_requested,
            direct_scanout_active,
            has_overlays_or_cursor: !render_result.overlay_elements.is_empty()
                || render_result.cursor_element.is_some(),
            hdr_transitioned,
            commit_pending: active.compositor.surface().commit_pending(),
            fallback_latched: active.async_fallback_latched,
            is_legacy: active.compositor.surface().is_legacy(),
            has_primary_fb_id_prop: active.primary_fb_id_prop.is_some(),
            support: data.async_flip_support,
        })
        && let PrimaryPlaneElement::Element(primary_elem) = render_result.primary_element
    {
        match primary_elem.underlying_storage(&mut data.renderer) {
            Some(UnderlyingStorage::Wayland(buf)) => Some(buf.clone()),
            _ => None,
        }
    } else {
        None
    };

    // Drop `RenderFrameResult` before queuing to ensure primary swapchain slots are released promptly.
    drop(render_result);

    // Always retain client buffers from the raw `elements_buf` (including shader-wrapped HDR
    // `ColorTransformSurfaceElement` and `AnimatedWindowElement` surfaces) plus any client cursor
    // surface in `post_elements_buf` so `linux-drm-syncobj-v1` release timelines signal strictly
    // after scanout completes.
    let mut retained = std::mem::take(&mut slot.spare_retained_buffers);
    retained.refill_from_gwm_elements(&mut data.renderer, &data.elements_buf);
    if use_post_buf {
        retained.extend_from_gwm_elements(&mut data.renderer, &data.post_elements_buf);
    }

    // Drain committed `wp-presentation` callbacks right before submitting this frame.
    let mut presentation_feedbacks = Some(frame_pacing::take_output_presentation_feedbacks(
        &data.state,
        output_id,
    ));

    let mut async_submitted = false;
    let retained = if let Some(ref wayland_buf) = async_candidate_buf {
        match try_submit_async_flip(slot, output_id, &data.exporter, wayland_buf, retained) {
            Ok(()) => {
                if let Some(active) = slot.active.as_mut() {
                    active.estimated_render_time = update_render_time_ewma(
                        active.estimated_render_time,
                        render_started_at.elapsed(),
                    );
                    if let Some(feedbacks) = presentation_feedbacks.take() {
                        active
                            .pending_presentations
                            .push_back(InFlightPresentation {
                                feedbacks,
                                direct_scanout: true,
                                is_async: true,
                            });
                    }
                }
                async_submitted = true;
                None
            }
            Err(returned_retained) => Some(returned_retained),
        }
    } else {
        Some(retained)
    };

    let t_queue_frame = Instant::now();
    let mut should_arm_triple_buffer = false;
    let vrr_active = if async_submitted {
        vrr_active
    } else {
        let retained = retained.unwrap_or_default();
        let (vrr_active, retry_busy, hdr_failed) = {
            let _normal_prio = hdr_transitioned.then(crate::rt::temporarily_drop_rt_priority);
            submit_queued_output_frame(slot, output_id, retained, vrr_active, hdr_transitioned)
        };
        if hdr_failed {
            let fd = data.drm_device.device_fd();
            if let Some(active) = data
                .outputs
                .get_mut(output_id)
                .and_then(|s| s.active.as_mut())
            {
                let _ = active.hdr.reset_to_sdr(fd, true);
                active.hdr.fallback_latched = true;
                active.compositor.reset_buffers();
            }
            data.render_cache.shaders.invalidate_output(output_id);
            data.state.set_dp1_hdr_active(false, None, None);
            arm_hdr_retry_timer(data, output_id, HDR_NONBLOCK_RETRY_DELAY);
            return;
        }
        if retry_busy {
            arm_hdr_retry_timer(data, output_id, HDR_NONBLOCK_RETRY_DELAY);
            return;
        }
        if let Some(active) = slot.active.as_mut() {
            active.estimated_render_time =
                update_render_time_ewma(active.estimated_render_time, render_started_at.elapsed());
            if let Some(feedbacks) = presentation_feedbacks.take() {
                active
                    .pending_presentations
                    .push_back(InFlightPresentation {
                        feedbacks,
                        direct_scanout: direct_scanout_active,
                        is_async: false,
                    });
            }
        }
        should_arm_triple_buffer =
            !hdr_transitioned && matches!(slot.render_state, RenderState::WaitingForVBlank { .. });
        vrr_active
    };
    let queue_frame_ms = t_queue_frame.elapsed().as_secs_f64() * 1_000.0;

    let total_render_elapsed = render_started_at.elapsed();
    if total_render_elapsed >= SLOW_STALL_WARN_THRESHOLD {
        warn!(
            ?output_id,
            total_ms = total_render_elapsed.as_secs_f64() * 1_000.0,
            prepare_ms,
            render_frame_ms,
            sync_wait_ms,
            queue_frame_ms,
            needs_sync,
            use_post_buf,
            direct_scanout_active,
            used_cursor_plane,
            scene_dirty,
            vrr_active,
            hdr_active,
            "slow render_output frame stall"
        );
    }

    if should_arm_triple_buffer {
        arm_triple_buffer_timer(data, output_id);
    }

    // Keep driving smooth 240 Hz / 100 Hz frames strictly on outputs with active animations.
    if has_active_animations && let Some(slot) = data.outputs.get_mut(output_id) {
        slot.scene_dirty = true;
        slot.render_state.mark_dirty();
    }

    data.state
        .update_output_telemetry(output_id, direct_scanout_active, vrr_active);
    if data.state.is_session_locked() {
        let _ = data
            .state
            .protocols
            .session_lock_runtime
            .note_output_cleared(output_id, &data.state.core.topology);
    }
    data.state
        .protocols
        .screencopy
        .record_output_damaged(output_id);
    data.state
        .protocols
        .image_copy_capture
        .record_output_damaged(output_id);
    maybe_fulfill_screencopy(data, output_id);
}

/// Attempts a real asynchronous (tearing) DRM page flip (`DRM_MODE_PAGE_FLIP_ASYNC`) directly
/// from the fullscreen client's [`WaylandBuffer`] on `slot`'s primary plane.
///
/// On any export or ioctl failure, returns `Err(retained)` so [`render_output`] falls back
/// immediately and losslessly to a standard vsync `DrmCompositor::queue_frame` on the same frame.
fn try_submit_async_flip(
    slot: &mut OutputSlot,
    output_id: OutputId,
    exporter: &GbmFramebufferExporter<DrmDeviceFd>,
    wayland_buf: &WaylandBuffer,
    retained: drm_syncobj::RetainedFrameBuffers,
) -> Result<(), drm_syncobj::RetainedFrameBuffers> {
    let Some(active) = slot.active.as_mut() else {
        return Err(retained);
    };

    let surface = active.compositor.surface();
    let fd = surface.device_fd();
    let fb = match exporter.add_framebuffer(fd, ExportBuffer::Wayland(wayland_buf), true) {
        Ok(Some(fb)) => fb,
        Ok(None) => {
            debug!(
                ?output_id,
                "async flip buffer export returned None; falling back to vsync"
            );
            return Err(retained);
        }
        Err(err) => {
            debug!(
                ?output_id,
                ?err,
                "failed exporting direct-scanout framebuffer for async flip; falling back to vsync"
            );
            return Err(retained);
        }
    };

    let fb_handle = *fb.as_ref();
    let flip_result = if surface.is_legacy() {
        ControlDevice::page_flip(
            fd,
            surface.crtc(),
            fb_handle,
            PageFlipFlags::EVENT | PageFlipFlags::ASYNC,
            None,
        )
    } else if let Some(fb_id_prop) = active.primary_fb_id_prop {
        let mut req = AtomicModeReq::new();
        req.add_property(
            surface.plane(),
            fb_id_prop,
            property::Value::Framebuffer(Some(fb_handle)),
        );
        ControlDevice::atomic_commit(
            fd,
            AtomicCommitFlags::PAGE_FLIP_EVENT
                | AtomicCommitFlags::NONBLOCK
                | AtomicCommitFlags::PAGE_FLIP_ASYNC,
            req,
        )
    } else {
        Err(std::io::Error::from_raw_os_error(libc::EOPNOTSUPP))
    };

    match flip_result {
        Ok(()) => {
            active.pending_async_flip = Some(InFlightAsyncFlip { _fb: fb, retained });
            slot.render_state.on_frame_queued();
            trace!(?output_id, "submitted real DRM async (tearing) page flip");
            Ok(())
        }
        Err(err) => {
            if tearing_control::is_transient_async_flip_error(&err) {
                debug!(
                    ?output_id,
                    %err,
                    "transient DRM async page flip error; falling back to vsync for this frame"
                );
            } else {
                active.async_fallback_latched = true;
                warn!(
                    ?output_id,
                    %err,
                    "DRM async page flip rejected by driver; latching vsync fallback"
                );
            }
            Err(retained)
        }
    }
}

/// Submits a rendered frame to `DrmCompositor::queue_frame`, applying Smithay 0.7 `use_vrr`
/// error recovery (`VRR_ENABLED = 0` fallback + latch + immediate retry) if a VRR transition
/// causes `queue_frame` to fail, or signaling `hdr_failed` / `retry_busy` cleanly on HDR modesets.
fn submit_queued_output_frame(
    slot: &mut OutputSlot,
    output_id: OutputId,
    retained: drm_syncobj::RetainedFrameBuffers,
    vrr_active: bool,
    hdr_transitioned: bool,
) -> (bool, bool, bool) {
    let Some(active) = slot.active.as_mut() else {
        slot.render_state.reset();
        return (vrr_active, false, false);
    };

    match active.compositor.queue_frame(retained) {
        Ok(()) => {
            if hdr_transitioned {
                info!(
                    ?output_id,
                    hdr_active = active.hdr.active,
                    "completed DP-1 HDR/SDR modeset commit cleanly"
                );
            }
            active.vrr.on_queue_frame_ok();
            slot.render_state.on_frame_queued();
            (vrr_active, false, false)
        }
        Err(err) => {
            let is_busy = matches!(
                &err,
                smithay::backend::drm::compositor::FrameError::DrmError(
                    smithay::backend::drm::DrmError::Access(access)
                ) if ConnectorHdrState::is_busy_error(&access.source)
            );
            if is_busy {
                debug!(
                    ?output_id,
                    crtc = ?active.crtc,
                    "DrmCompositor::queue_frame returned EBUSY; retrying shortly"
                );
                slot.render_state.on_empty_frame();
                return (vrr_active, true, false);
            }
            warn!(
                ?output_id,
                crtc = ?active.crtc,
                vrr_active = active.vrr.active,
                hdr_active = active.hdr.active,
                hdr_transitioned,
                ?err,
                "DrmCompositor::queue_frame failed"
            );
            if hdr_transitioned && active.hdr.active {
                slot.render_state.on_empty_frame();
                return (vrr_active, false, true);
            }
            // If a hardware cursor-plane commit failed on this driver/output, latch software
            // cursor fallback and immediately reschedule a clean GLES-composited retry frame.
            if active.last_frame_used_cursor_plane && !active.cursor_plane_fallback {
                warn!(
                    ?output_id,
                    crtc = ?active.crtc,
                    "DRM queue_frame failed with hardware cursor plane active; falling back to GLES cursor compositing"
                );
                active.cursor_plane_fallback = true;
                active.last_frame_used_cursor_plane = false;
                slot.scene_dirty = true;
                slot.render_state.reset();
                slot.render_state.mark_dirty();
                return (vrr_active, false, false);
            }
            // Smithay 0.7 `AtomicDrmSurface::use_vrr` tests stale `pending.vrr` before mutating it;
            // if a VRR transition causes `queue_frame` to fail, gracefully fall back to
            // `VRR_ENABLED = 0`, latch until fullscreen exits, and reschedule a clean retry frame.
            if active.vrr.should_fallback_on_queue_failure() {
                warn!(
                    ?output_id,
                    crtc = ?active.crtc,
                    "falling back to VRR_ENABLED=0 after queue_frame failure on VRR transition"
                );
                if let Err(vrr_err) = active.compositor.use_vrr(false) {
                    warn!(
                        ?output_id,
                        ?vrr_err,
                        "failed disabling VRR_ENABLED during queue_frame recovery"
                    );
                }
                let actual = active.compositor.vrr_enabled();
                active.vrr.on_fallback_applied(actual);
                slot.render_state.reset();
                slot.render_state.mark_dirty();
                (active.vrr.active, false, false)
            } else {
                slot.render_state.on_empty_frame();
                (vrr_active, false, false)
            }
        }
    }
}

/// Fulfills any actionable `wlr-screencopy` captures targeting `output_id` via offscreen GLES
/// readback (O(1) no-op when no captures are queued).
fn maybe_fulfill_screencopy(data: &mut UdevLoopData, output_id: OutputId) {
    if data
        .state
        .protocols
        .screencopy
        .has_actionable_pending_for(output_id)
    {
        let _ = screencopy::fulfill_output_captures(
            &mut data.renderer,
            &mut data.state,
            &mut data.render_cache,
            &mut data.elements_buf,
            output_id,
        );
    }
    if data
        .state
        .protocols
        .image_copy_capture
        .has_actionable_pending_for(&data.state.core.windows, output_id)
    {
        let _ = image_copy_capture::fulfill_output_captures(
            &mut data.renderer,
            &mut data.state,
            &mut data.render_cache,
            &mut data.elements_buf,
            output_id,
        );
    }
}

/// Drains queued client DMA-BUF imports, explicit-sync acquire blockers, and X11 -> Wayland
/// selection transfers immediately after `Display::dispatch_clients()`.
fn drain_protocol_queues(data: &mut UdevLoopData) {
    data.state
        .protocols
        .color_management
        .flush_pending_info_done();
    let imported = dmabuf::drain_pending_imports(&mut data.state, &mut data.renderer);
    let blocked = drm_syncobj::register_pending_blockers(
        &mut data.state,
        &data.loop_handle,
        |loop_data: &mut UdevLoopData| &mut loop_data.state,
        |loop_data: &mut UdevLoopData, _surface| {
            apply_pending_redraw(loop_data);
        },
    );
    if data.state.protocols.xwayland.has_pending_selection_sends() {
        let loop_handle = data.loop_handle.clone();
        xwayland::drain_pending_selection_sends(
            data,
            &loop_handle,
            |loop_data: &mut UdevLoopData| &mut loop_data.state,
        );
    }
    sync_commit_timer_wakeup(data);
    if imported > 0 || blocked > 0 {
        trace!(
            imported,
            blocked, "processed dmabuf/syncobj protocol queues"
        );
    }
}

/// Cancels any armed `wp-commit-timing-v1` wakeup timer cleanly.
fn cancel_commit_timer(data: &mut UdevLoopData) {
    if let Some(token) = data.commit_timer_token.take() {
        data.loop_handle.remove(token);
    }
}

/// Signals any already-due `wp-commit-timing-v1` barriers and arms a single one-shot `calloop`
/// timer for the earliest remaining future deadline so idle outputs wake right on time.
fn sync_commit_timer_wakeup(data: &mut UdevLoopData) {
    let next_wait = frame_pacing::process_due_commit_timers(&mut data.state);
    cancel_commit_timer(data);
    let Some(delay) = next_wait else {
        return;
    };
    let timer = Timer::from_duration(delay.max(Duration::from_micros(250)));
    match data.loop_handle.insert_source(timer, |_, (), loop_data| {
        loop_data.commit_timer_token = None;
        sync_commit_timer_wakeup(loop_data);
        apply_pending_redraw(loop_data);
        TimeoutAction::Drop
    }) {
        Ok(token) => {
            data.commit_timer_token = Some(token);
        }
        Err(err) => {
            warn!(?err, "failed to arm wp-commit-timing-v1 wakeup timer");
        }
    }
}

/// Clears all active CRTCs cleanly on compositor shutdown.
fn teardown_outputs(data: &mut UdevLoopData) {
    data.state.protocols.screencopy.fail_all_pending();
    data.state.protocols.image_copy_capture.fail_all_pending();
    cancel_pointer_coalesce_timer(data);
    cancel_commit_timer(data);
    cancel_all_fallback_frame_callback_timers(data);
    if !data.session_active {
        return;
    }
    for (output_id, slot) in &mut data.outputs {
        if let Some(mut active) = slot.active.take()
            && let Err(err) = active.compositor.clear()
        {
            debug!(
                ?output_id,
                ?err,
                "DrmCompositor::clear on shutdown returned error"
            );
        }
    }
}

/// Finds the [`OutputId`] currently driving `crtc_handle`.
fn output_id_for_crtc(
    outputs: &SecondaryMap<OutputId, OutputSlot>,
    crtc_handle: crtc::Handle,
) -> Option<OutputId> {
    outputs.iter().find_map(|(id, slot)| {
        slot.active
            .as_ref()
            .is_some_and(|active| active.crtc == crtc_handle)
            .then_some(id)
    })
}

/// Resolves the [`OutputId`]s targeted by a DPMS IPC request.
#[must_use]
pub(crate) fn resolve_dpms_target_outputs(
    topology: &Topology,
    target: Option<MonitorTarget>,
) -> Vec<OutputId> {
    match target {
        Some(MonitorTarget::Primary) => topology
            .output_by_role(MonitorRole::Primary)
            .map(|(id, _)| id)
            .into_iter()
            .collect(),
        Some(MonitorTarget::Secondary) => topology
            .output_by_role(MonitorRole::Secondary)
            .map(|(id, _)| id)
            .into_iter()
            .collect(),
        Some(MonitorTarget::Other) | None => topology.iter().map(|(id, _)| id).collect(),
    }
}

/// Pure DPMS state transition from current [`OutputPresence`] + [`DpmsAction`].
#[must_use]
pub(crate) const fn resolve_dpms_target_presence(
    current: OutputPresence,
    action: DpmsAction,
) -> OutputPresence {
    match action {
        DpmsAction::Off => OutputPresence::DpmsParked,
        DpmsAction::On => OutputPresence::Active,
        DpmsAction::Toggle => match current {
            OutputPresence::Active => OutputPresence::DpmsParked,
            OutputPresence::DpmsParked | OutputPresence::Disconnected => OutputPresence::Active,
        },
    }
}

/// Returns `true` if a udev reconnect event should automatically wake an output.
#[must_use]
pub(crate) const fn should_auto_wake_on_reconnect(park_reason: Option<ParkReason>) -> bool {
    !matches!(park_reason, Some(ParkReason::UserOrIdle))
}

/// Returns `true` if user keyboard/pointer input should wake an output.
#[must_use]
pub(crate) const fn should_wake_on_input(
    presence: OutputPresence,
    park_reason: Option<ParkReason>,
) -> bool {
    matches!(presence, OutputPresence::DpmsParked)
        && matches!(park_reason, Some(ParkReason::UserOrIdle))
}

/// Matches a DRM connector name (`"DP-1"`, `"HDMI-A-1"`) against [`Topology`].
#[must_use]
pub(crate) fn match_connector_to_topology(
    topology: &Topology,
    connector_name: &str,
) -> Option<(OutputId, MonitorSpec)> {
    topology
        .output_by_connector(connector_name)
        .map(|(id, record)| (id, record.spec.clone()))
}

/// Logs an informational match or non-fatal warning when comparing connector EDID against [`MonitorSpec::edid_id`].
fn verify_connector_edid(connector_name: &str, spec: &MonitorSpec, edid: Option<&EdidInfo>) {
    match edid {
        Some(info) if info.matches_expected(&spec.edid_id) => {
            info!(
                connector = connector_name,
                expected_edid = %spec.edid_id,
                pnp_id = %info.pnp_id,
                monitor_name = ?info.monitor_name,
                "verified connector EDID against topology"
            );
        }
        Some(info) => {
            warn!(
                connector = connector_name,
                expected_edid = %spec.edid_id,
                pnp_id = %info.pnp_id,
                product_code = info.product_code,
                monitor_name = ?info.monitor_name,
                "connector EDID did not match expected topology spec; continuing modeset"
            );
        }
        None => {
            warn!(
                connector = connector_name,
                expected_edid = %spec.edid_id,
                "connector EDID blob unreadable; continuing modeset"
            );
        }
    }
}

/// Pure CRTC selection helper: prefers the connector's current CRTC if unused, otherwise picks
/// the first compatible CRTC not already claimed by another active output.
#[must_use]
pub(crate) fn assign_crtc<T: Copy + Eq>(
    preferred: Option<T>,
    possible: &[T],
    used: &[T],
) -> Option<T> {
    if let Some(pref) = preferred
        && possible.contains(&pref)
        && !used.contains(&pref)
    {
        return Some(pref);
    }
    possible.iter().copied().find(|crtc| !used.contains(crtc))
}

/// Computes the exact refresh rate in millihertz for a [`DrmMode`] using pixel clock + totals.
#[must_use]
pub(crate) fn drm_mode_refresh_mhz(mode: &DrmMode) -> u32 {
    let clock = u64::from(mode.clock());
    let htotal = u64::from(mode.hsync().2);
    let vtotal = u64::from(mode.vsync().2);

    if htotal == 0 || vtotal == 0 {
        return mode.vrefresh().saturating_mul(1_000);
    }

    let mut refresh = (clock.saturating_mul(1_000_000) / htotal + vtotal / 2) / vtotal;
    if mode.flags().contains(ModeFlags::INTERLACE) {
        refresh = refresh.saturating_mul(2);
    }
    if mode.flags().contains(ModeFlags::DBLSCAN) {
        refresh /= 2;
    }
    if mode.vscan() > 1 {
        refresh /= u64::from(mode.vscan());
    }
    u32::try_from(refresh).unwrap_or(u32::MAX)
}

/// Pure mode-selection helper picking the index of the best [`ModeSpec`] for `(target_w, target_h, target_refresh_mhz)`.
///
/// Selection precedence:
/// 1. Exact resolution match `(width == target_w && height == target_h)`:
///    - non-interlaced preferred over interlaced
///    - smallest `|refresh_mhz - target_refresh_mhz|`
///    - tie-breaker: higher `refresh_mhz`, then `preferred`
/// 2. Fallback if no exact resolution exists: `preferred` mode, else highest pixel count and refresh rate.
#[must_use]
pub(crate) fn select_best_mode_index(
    modes: &[ModeSpec],
    target_w: i32,
    target_h: i32,
    target_refresh_mhz: u32,
) -> Option<usize> {
    if modes.is_empty() {
        return None;
    }

    let exact_match = modes
        .iter()
        .enumerate()
        .filter(|(_, m)| i32::from(m.width) == target_w && i32::from(m.height) == target_h)
        .min_by_key(|(_, m)| {
            (
                m.interlaced,
                m.refresh_mhz.abs_diff(target_refresh_mhz),
                std::cmp::Reverse(m.refresh_mhz),
                !m.preferred,
            )
        })
        .map(|(idx, _)| idx);

    if exact_match.is_some() {
        return exact_match;
    }

    // Fallback: preferred non-interlaced mode, else largest resolution + highest refresh.
    modes
        .iter()
        .enumerate()
        .max_by_key(|(_, m)| {
            (
                m.preferred,
                !m.interlaced,
                u32::from(m.width).saturating_mul(u32::from(m.height)),
                m.refresh_mhz,
            )
        })
        .map(|(idx, _)| idx)
}

/// Selects the exact native [`DrmMode`] matching `spec`'s logical resolution and target refresh rate.
#[must_use]
fn select_drm_mode(modes: &[DrmMode], spec: &MonitorSpec) -> Option<DrmMode> {
    let candidates: Vec<ModeSpec> = modes.iter().map(ModeSpec::from_drm_mode).collect();
    let idx = select_best_mode_index(
        &candidates,
        spec.logical_bounds.w,
        spec.logical_bounds.h,
        spec.refresh_mhz,
    )?;
    modes.get(idx).copied()
}

/// Reads the raw `"EDID"` DRM property blob for a connector and parses its identifiers.
fn read_connector_edid(drm: &DrmDevice, handle: connector::Handle) -> Option<EdidInfo> {
    let props = drm.get_properties(handle).ok()?;
    let (ids, vals) = props.as_props_and_values();
    for (&prop_id, &raw_val) in ids.iter().zip(vals.iter()) {
        let Ok(info) = drm.get_property(prop_id) else {
            continue;
        };
        if info.name().to_str().ok() == Some("EDID") && raw_val != 0 {
            let blob = drm.get_property_blob(raw_val).ok()?;
            return parse_edid_info(&blob);
        }
    }
    None
}

/// Maps common 3-letter PNP IDs to human-readable monitor manufacturer names, falling back to
/// the 3-letter PNP code itself for unlisted vendors.
#[must_use]
pub(crate) fn pnp_manufacturer_name(code: &str) -> &str {
    match code {
        "ACI" | "AUS" => "ASUS",
        "ACR" => "Acer",
        "AOC" => "AOC",
        "APP" => "Apple",
        "BNQ" => "BenQ",
        "BOE" => "BOE",
        "DEL" => "Dell",
        "ENC" => "Eizo",
        "GBT" => "Gigabyte",
        "GSM" => "LG Electronics",
        "HPN" | "HWP" => "HP",
        "IVM" => "Iiyama",
        "LEN" => "Lenovo",
        "MSI" => "MSI",
        "NEC" => "NEC",
        "PHL" => "Philips",
        "SAM" => "Samsung",
        "SNY" => "Sony",
        "VSC" => "ViewSonic",
        other => other,
    }
}

/// Resolves [`OutputPhysicalInfo`] from DRM connector millimeter dimensions and parsed [`EdidInfo`].
///
/// Prefers DRM's kernel-parsed `(width_mm, height_mm)` when non-zero, falling back to EDID
/// physical dimensions in millimeters. Maps the 3-letter EDID PNP manufacturer code to `make` and
/// uses the EDID monitor name (falling back to the PNP ID) as `model`.
#[must_use]
pub(crate) fn resolve_output_physical_info(
    drm_size_mm: Option<(u32, u32)>,
    edid: Option<&EdidInfo>,
) -> OutputPhysicalInfo {
    let (width_mm, height_mm) = drm_size_mm
        .filter(|&(w, h)| w > 0 && h > 0)
        .or_else(|| edid.and_then(|e| e.physical_size_mm))
        .unwrap_or((0, 0));

    let make = edid.map(|e| pnp_manufacturer_name(&e.manufacturer_id).to_owned());
    let model = edid.map(|e| {
        e.monitor_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&e.pnp_id)
            .to_owned()
    });

    OutputPhysicalInfo {
        width_mm,
        height_mm,
        make,
        model,
    }
}

/// Parses standard 128-byte EDID v1.3/v1.4 base block fields (manufacturer, PNP ID, product code,
/// monitor name, serial, and physical dimensions in millimeters).
#[must_use]
pub(crate) fn parse_edid_info(edid: &[u8]) -> Option<EdidInfo> {
    const EDID_HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];
    if edid.len() < 128 || edid[..8] != EDID_HEADER {
        return None;
    }

    let mfg_raw = u16::from_be_bytes([edid[8], edid[9]]);
    let c1 = edid_letter(((mfg_raw >> 10) & 0x1F) as u8)?;
    let c2 = edid_letter(((mfg_raw >> 5) & 0x1F) as u8)?;
    let c3 = edid_letter((mfg_raw & 0x1F) as u8)?;
    let manufacturer_id = format!("{c1}{c2}{c3}");
    let product_code = u16::from_le_bytes([edid[10], edid[11]]);
    let pnp_id = format!("{manufacturer_id}{product_code:04X}");

    // Basic display parameters bytes 21..23: cm when BOTH are non-zero (per EDID 1.4, a single
    // non-zero byte encodes aspect ratio rather than physical dimensions).
    let basic_size_mm = (edid[21] > 0 && edid[22] > 0)
        .then(|| (u32::from(edid[21]) * 10, u32::from(edid[22]) * 10));

    let mut monitor_name = None;
    let mut serial_number = None;
    let mut dtd_size_mm = None;
    let (descriptors, _) = edid[54..126].as_chunks::<18>();
    for chunk in descriptors {
        if chunk[0] == 0 && chunk[1] == 0 && chunk[2] == 0 {
            match chunk[3] {
                0xFC => monitor_name = parse_edid_descriptor_text(&chunk[5..18]),
                0xFF => serial_number = parse_edid_descriptor_text(&chunk[5..18]),
                _ => {}
            }
        } else if dtd_size_mm.is_none() && (chunk[0] != 0 || chunk[1] != 0) {
            let w_mm = u32::from(chunk[12]) | (u32::from(chunk[14] >> 4) << 8);
            let h_mm = u32::from(chunk[13]) | (u32::from(chunk[14] & 0x0F) << 8);
            if w_mm > 0 && h_mm > 0 {
                dtd_size_mm = Some((w_mm, h_mm));
            }
        }
    }

    // Prefer exact millimeter precision from the preferred Detailed Timing Descriptor when it is
    // consistent with the basic cm size (guards against buggy EDIDs encoding aspect ratios such
    // as 16x9 in DTD mm fields).
    let physical_size_mm = match (dtd_size_mm, basic_size_mm) {
        (Some((dw, dh)), Some((bw, bh))) if dw.abs_diff(bw) <= 20 && dh.abs_diff(bh) <= 20 => {
            Some((dw, dh))
        }
        (_, Some(basic)) => Some(basic),
        (Some(dtd), None) => Some(dtd),
        (None, None) => None,
    };

    Some(EdidInfo {
        manufacturer_id,
        pnp_id,
        product_code,
        monitor_name,
        serial_number,
        physical_size_mm,
    })
}

fn edid_letter(five_bit: u8) -> Option<char> {
    if (1..=26).contains(&five_bit) {
        Some(char::from(b'A' + five_bit - 1))
    } else {
        None
    }
}

fn parse_edid_descriptor_text(bytes: &[u8]) -> Option<String> {
    let end = bytes
        .iter()
        .position(|&b| b == 0x0A || b == 0x00)
        .unwrap_or(bytes.len());
    let text = std::str::from_utf8(&bytes[..end]).ok()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
mod tests {
    use super::*;

    fn make_edid_block(mfg: [char; 3], product_code: u16, name: Option<&str>) -> [u8; 128] {
        let mut block = [0_u8; 128];
        block[0..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
        let c1 = u16::from((mfg[0] as u8) - b'A' + 1);
        let c2 = u16::from((mfg[1] as u8) - b'A' + 1);
        let c3 = u16::from((mfg[2] as u8) - b'A' + 1);
        let mfg_raw = (c1 << 10) | (c2 << 5) | c3;
        block[8..10].copy_from_slice(&mfg_raw.to_be_bytes());
        block[10..12].copy_from_slice(&product_code.to_le_bytes());

        if let Some(monitor_name) = name {
            block[54 + 3] = 0xFC;
            let bytes = monitor_name.as_bytes();
            let len = bytes.len().min(13);
            block[54 + 5..54 + 5 + len].copy_from_slice(&bytes[..len]);
            if len < 13 {
                block[54 + 5 + len] = 0x0A;
            }
        }
        block
    }

    #[test]
    fn target_drm_node_filter_accepts_only_card1() {
        assert!(is_target_drm_node(Path::new("/dev/dri/card1")));
        assert!(!is_target_drm_node(Path::new("/dev/dri/card0")));
        assert!(!is_target_drm_node(Path::new("/dev/dri/card2")));
        assert!(!is_target_drm_node(Path::new("/dev/dri/renderD128")));
    }

    #[test]
    fn mode_selection_picks_exact_native_modes_for_hardware_topology() {
        let topology = Topology::hardware_default();
        let (_, primary) = topology.output_by_role(MonitorRole::Primary).unwrap();
        let (_, secondary) = topology.output_by_role(MonitorRole::Secondary).unwrap();

        let p_w = u16::try_from(primary.spec.logical_bounds.w).unwrap();
        let p_h = u16::try_from(primary.spec.logical_bounds.h).unwrap();
        let dp_modes = [
            ModeSpec {
                width: p_w,
                height: p_h,
                refresh_mhz: 60_000,
                preferred: true,
                interlaced: false,
            },
            ModeSpec {
                width: p_w,
                height: p_h,
                refresh_mhz: 144_000,
                preferred: false,
                interlaced: false,
            },
            ModeSpec {
                width: p_w,
                height: p_h,
                refresh_mhz: 239_970,
                preferred: false,
                interlaced: false,
            },
            ModeSpec {
                width: 3840,
                height: 2160,
                refresh_mhz: 120_000,
                preferred: false,
                interlaced: false,
            },
        ];
        assert_eq!(
            select_best_mode_index(
                &dp_modes,
                primary.spec.logical_bounds.w,
                primary.spec.logical_bounds.h,
                primary.spec.refresh_mhz,
            ),
            Some(2)
        );

        let s_w = u16::try_from(secondary.spec.logical_bounds.w).unwrap();
        let s_h = u16::try_from(secondary.spec.logical_bounds.h).unwrap();
        let hdmi_modes = [
            ModeSpec {
                width: s_w,
                height: s_h,
                refresh_mhz: 60_000,
                preferred: true,
                interlaced: false,
            },
            ModeSpec {
                width: s_w,
                height: s_h,
                refresh_mhz: 100_000,
                preferred: false,
                interlaced: true,
            },
            ModeSpec {
                width: s_w,
                height: s_h,
                refresh_mhz: 99_930,
                preferred: false,
                interlaced: false,
            },
        ];
        // Prefers non-interlaced 99.93 Hz over interlaced 100 Hz and 60 Hz preferred.
        assert_eq!(
            select_best_mode_index(
                &hdmi_modes,
                secondary.spec.logical_bounds.w,
                secondary.spec.logical_bounds.h,
                secondary.spec.refresh_mhz,
            ),
            Some(2)
        );
    }

    #[test]
    fn mode_selection_falls_back_when_exact_resolution_absent() {
        let modes = [
            ModeSpec {
                width: 1280,
                height: 720,
                refresh_mhz: 60_000,
                preferred: false,
                interlaced: false,
            },
            ModeSpec {
                width: 1600,
                height: 900,
                refresh_mhz: 75_000,
                preferred: true,
                interlaced: false,
            },
        ];
        assert_eq!(select_best_mode_index(&modes, 2560, 1440, 240_000), Some(1));
        assert_eq!(select_best_mode_index(&[], 2560, 1440, 240_000), None);
    }

    #[test]
    fn edid_parser_matches_lg_pnp_id_and_aoc_product_code() {
        let lg_block = make_edid_block(['G', 'S', 'M'], 0x5C7C, Some("27GS95QE"));
        let lg = parse_edid_info(&lg_block).unwrap();
        assert_eq!(lg.pnp_id, "GSM5C7C");
        assert_eq!(lg.monitor_name.as_deref(), Some("27GS95QE"));
        assert!(lg.matches_expected("GSM5C7C"));
        assert!(lg.matches_expected("27GS95QE"));
        assert!(!lg.matches_expected("9987"));

        let aoc_block = make_edid_block(['A', 'O', 'C'], 9987, Some("27B3HA2"));
        let aoc = parse_edid_info(&aoc_block).unwrap();
        assert!(aoc.matches_expected("9987"));
        assert!(aoc.matches_expected("27B3HA2"));
        assert!(!aoc.matches_expected("GSM5C7C"));

        assert!(parse_edid_info(&[0_u8; 64]).is_none());
    }

    #[test]
    fn edid_parser_extracts_physical_mm_and_resolves_make_and_model() {
        // Basic display cm fallback (60 cm x 34 cm -> 600 mm x 340 mm).
        let mut lg_block = make_edid_block(['G', 'S', 'M'], 0x5C7C, Some("27GS95QE"));
        lg_block[21] = 60;
        lg_block[22] = 34;
        let lg_basic = parse_edid_info(&lg_block).unwrap();
        assert_eq!(lg_basic.manufacturer_id, "GSM");
        assert_eq!(lg_basic.physical_size_mm, Some((600, 340)));

        // Preferred DTD in descriptor slot 1 refines physical dimensions to exact mm (597 x 336).
        let [w_lo, w_hi] = 597_u16.to_le_bytes();
        let [h_lo, h_hi] = 336_u16.to_le_bytes();
        let dtd = &mut lg_block[72..90];
        dtd[0] = 0x56; // non-zero pixel clock -> Detailed Timing Descriptor
        dtd[1] = 0x5E;
        dtd[12] = w_lo;
        dtd[13] = h_lo;
        dtd[14] = (w_hi << 4) | (h_hi & 0x0F);
        let lg_dtd = parse_edid_info(&lg_block).unwrap();
        assert_eq!(lg_dtd.physical_size_mm, Some((597, 336)));

        // DRM size takes precedence over EDID mm when non-zero; falls back to EDID mm otherwise.
        let from_drm = resolve_output_physical_info(Some((598, 337)), Some(&lg_dtd));
        assert_eq!(from_drm.width_mm, 598);
        assert_eq!(from_drm.height_mm, 337);
        assert_eq!(from_drm.make.as_deref(), Some("LG Electronics"));
        assert_eq!(from_drm.model.as_deref(), Some("27GS95QE"));

        let from_edid = resolve_output_physical_info(Some((0, 0)), Some(&lg_dtd));
        assert_eq!(from_edid.width_mm, 597);
        assert_eq!(from_edid.height_mm, 336);
        assert_eq!(from_edid.make.as_deref(), Some("LG Electronics"));
        assert_eq!(from_edid.model.as_deref(), Some("27GS95QE"));

        // Bogus aspect-ratio DTD (16x9 mm) must not override valid basic cm (600x340 mm).
        let mut quirk_block = make_edid_block(['A', 'O', 'C'], 9987, Some("27B3HA2"));
        quirk_block[21] = 60;
        quirk_block[22] = 34;
        quirk_block[72] = 0x01;
        quirk_block[72 + 12] = 16;
        quirk_block[72 + 13] = 9;
        quirk_block[72 + 14] = 0;
        let aoc = parse_edid_info(&quirk_block).unwrap();
        assert_eq!(aoc.physical_size_mm, Some((600, 340)));
        let aoc_phys = resolve_output_physical_info(None, Some(&aoc));
        assert_eq!(aoc_phys.make.as_deref(), Some("AOC"));
        assert_eq!(aoc_phys.model.as_deref(), Some("27B3HA2"));

        // Single non-zero basic byte encodes aspect ratio per EDID 1.4, not physical mm.
        let mut aspect_only = make_edid_block(['X', 'Y', 'Z'], 0x1234, None);
        aspect_only[21] = 79;
        aspect_only[22] = 0;
        let unknown = parse_edid_info(&aspect_only).unwrap();
        assert_eq!(unknown.physical_size_mm, None);
        let unknown_phys = resolve_output_physical_info(None, Some(&unknown));
        assert_eq!(unknown_phys.width_mm, 0);
        assert_eq!(unknown_phys.height_mm, 0);
        assert_eq!(unknown_phys.make.as_deref(), Some("XYZ"));
        assert_eq!(unknown_phys.model.as_deref(), Some("XYZ1234"));

        // No DRM size and no EDID -> empty physical info (lets state.rs keep safe fallback).
        assert!(resolve_output_physical_info(None, None).is_empty());
    }

    #[test]
    fn connector_matching_and_crtc_assignment_work_deterministically() {
        let topology = Topology::hardware_default();
        let (dp_id, dp_spec) = match_connector_to_topology(&topology, "DP-1").unwrap();
        let (hdmi_id, hdmi_spec) = match_connector_to_topology(&topology, "HDMI-A-1").unwrap();
        assert_ne!(dp_id, hdmi_id);
        assert_eq!(dp_spec.role, MonitorRole::Primary);
        assert_eq!(hdmi_spec.role, MonitorRole::Secondary);
        assert!(match_connector_to_topology(&topology, "DP-2").is_none());

        assert_eq!(assign_crtc(Some(10), &[10, 11], &[]), Some(10));
        assert_eq!(assign_crtc(Some(10), &[10, 11], &[10]), Some(11));
        assert_eq!(assign_crtc(None, &[10, 11], &[10, 11]), None);
    }

    #[test]
    fn render_state_machine_coalesces_damage_and_reschedules_on_vblank() {
        let mut dp_state = RenderState::Idle;
        let mut hdmi_state = RenderState::Idle;

        assert!(dp_state.mark_dirty());
        assert_eq!(dp_state, RenderState::Scheduled);
        // Second dirty mark before render coalesces cleanly.
        assert!(!dp_state.mark_dirty());

        dp_state.on_frame_queued();
        assert_eq!(dp_state, RenderState::WaitingForVBlank { dirty: false });

        // Damage arriving mid-flip sets dirty without double-queuing.
        assert!(!dp_state.mark_dirty());
        assert_eq!(dp_state, RenderState::WaitingForVBlank { dirty: true });

        // DP-1 vblank fires -> reschedules DP-1; HDMI-A-1 stays Idle.
        assert_eq!(dp_state.on_vblank(), VBlankNextAction::ScheduleNext);
        assert_eq!(dp_state, RenderState::Scheduled);
        assert_eq!(hdmi_state, RenderState::Idle);

        // Next clean vblank with no queued damage settles to Idle.
        dp_state.on_frame_queued();
        assert_eq!(dp_state.on_vblank(), VBlankNextAction::Idle);
        assert_eq!(dp_state, RenderState::Idle);

        // Dynamic triple buffering: queuing a 2nd frame while WaitingForVBlank transitions cleanly.
        dp_state.mark_dirty();
        dp_state.on_frame_queued();
        dp_state.mark_dirty();
        assert_eq!(dp_state, RenderState::WaitingForVBlank { dirty: true });
        dp_state.on_frame_queued();
        assert_eq!(
            dp_state,
            RenderState::WaitingForVBlankWithQueued { dirty: false }
        );
        dp_state.mark_dirty();
        assert_eq!(
            dp_state,
            RenderState::WaitingForVBlankWithQueued { dirty: true }
        );
        // VBlank promotes queued_frame -> pending_frame while keeping dirty flag intact.
        assert_eq!(
            dp_state.on_vblank(),
            VBlankNextAction::KeepWaitingForPromoted
        );
        assert_eq!(dp_state, RenderState::WaitingForVBlank { dirty: true });
        assert_eq!(dp_state.on_vblank(), VBlankNextAction::ScheduleNext);
        assert_eq!(dp_state, RenderState::Scheduled);

        // HDMI-A-1 empty frame settles directly to Idle; from WaitingForVBlank preserves flip.
        assert!(hdmi_state.mark_dirty());
        hdmi_state.on_empty_frame();
        assert_eq!(hdmi_state, RenderState::Idle);
        assert!(hdmi_state.mark_dirty());
        hdmi_state.on_frame_queued();
        hdmi_state.mark_dirty();
        hdmi_state.on_empty_frame();
        assert_eq!(hdmi_state, RenderState::WaitingForVBlank { dirty: false });
    }

    #[test]
    fn render_deadline_delay_batches_mid_frame_and_renders_immediately_on_wake_or_vrr() {
        let period_240 = Duration::from_micros(4_167);
        let period_100 = Duration::from_millis(10);
        let base = Instant::now();

        // Waking from idle (> 1.5x period since last vblank) -> immediate 0ms render.
        assert_eq!(
            compute_render_deadline_delay(
                base + Duration::from_millis(20),
                Some(base),
                period_240,
                Duration::from_micros(800),
                false,
                false,
            ),
            None
        );

        // Active 240 Hz stream right after VBlank (+200us) -> defers until ~1.5ms before next VBlank.
        let delay_240 = compute_render_deadline_delay(
            base + Duration::from_micros(200),
            Some(base),
            period_240,
            Duration::from_micros(800),
            false,
            false,
        )
        .expect("expected mid-frame batching delay at 240 Hz");
        assert!(delay_240 >= Duration::from_micros(2_000));
        assert!(delay_240 <= Duration::from_micros(2_700));

        // Active 100 Hz stream right after VBlank (+200us) -> defers ~8ms to batch client commits.
        let delay_100 = compute_render_deadline_delay(
            base + Duration::from_micros(200),
            Some(base),
            period_100,
            Duration::from_micros(800),
            false,
            false,
        )
        .expect("expected mid-frame batching delay at 100 Hz");
        assert!(delay_100 >= Duration::from_millis(7));
        assert!(delay_100 <= Duration::from_millis(9));

        // VRR or async tearing -> always bypasses deadline delay (0ms latency).
        assert_eq!(
            compute_render_deadline_delay(
                base + Duration::from_micros(200),
                Some(base),
                period_240,
                Duration::from_micros(800),
                true,
                false,
            ),
            None
        );
        assert_eq!(
            compute_render_deadline_delay(
                base + Duration::from_micros(200),
                Some(base),
                period_240,
                Duration::from_micros(800),
                false,
                true,
            ),
            None
        );
    }

    #[test]
    fn dpms_state_machine_distinguishes_user_park_vs_link_loss() {
        assert_eq!(
            resolve_dpms_target_presence(OutputPresence::Active, DpmsAction::Off),
            OutputPresence::DpmsParked
        );
        assert_eq!(
            resolve_dpms_target_presence(OutputPresence::DpmsParked, DpmsAction::On),
            OutputPresence::Active
        );
        assert_eq!(
            resolve_dpms_target_presence(OutputPresence::Active, DpmsAction::Toggle),
            OutputPresence::DpmsParked
        );
        assert_eq!(
            resolve_dpms_target_presence(OutputPresence::DpmsParked, DpmsAction::Toggle),
            OutputPresence::Active
        );

        // User/idle DPMS ignores spurious udev HPD bounce, wakes on input.
        assert!(!should_auto_wake_on_reconnect(Some(ParkReason::UserOrIdle)));
        assert!(should_wake_on_input(
            OutputPresence::DpmsParked,
            Some(ParkReason::UserOrIdle)
        ));

        // Link-loss auto-wakes on udev reconnect, does not spam probe on every mouse event.
        assert!(should_auto_wake_on_reconnect(Some(ParkReason::LinkLoss)));
        assert!(!should_wake_on_input(
            OutputPresence::DpmsParked,
            Some(ParkReason::LinkLoss)
        ));
    }

    #[test]
    fn vt_switch_keysym_maps_f1_through_f12_only() {
        assert_eq!(vt_number_for_keysym(keysyms::KEY_XF86Switch_VT_1), Some(1));
        assert_eq!(vt_number_for_keysym(keysyms::KEY_XF86Switch_VT_2), Some(2));
        assert_eq!(vt_number_for_keysym(keysyms::KEY_XF86Switch_VT_3), Some(3));
        assert_eq!(
            vt_number_for_keysym(keysyms::KEY_XF86Switch_VT_12),
            Some(12)
        );
        assert_eq!(vt_number_for_keysym(keysyms::KEY_F1), None);
        assert_eq!(vt_number_for_keysym(keysyms::KEY_Escape), None);
    }

    #[test]
    fn user_wake_activity_ignores_key_and_button_releases_and_computes_idle_remaining() {
        // Pressed triggers wake & idle reset; Released must NEVER bounce freshly parked DPMS awake.
        assert!(is_key_activity(KeyState::Pressed));
        assert!(!is_key_activity(KeyState::Released));
        assert!(is_button_activity(ButtonState::Pressed));
        assert!(!is_button_activity(ButtonState::Released));

        let timeout = Duration::from_secs(300);
        assert_eq!(
            remaining_idle_duration(timeout, Duration::from_secs(120)),
            Some(Duration::from_secs(180))
        );
        assert_eq!(
            remaining_idle_duration(timeout, Duration::from_secs(300)),
            None
        );
        assert_eq!(
            remaining_idle_duration(timeout, Duration::from_secs(450)),
            None
        );
    }

    #[test]
    fn fallback_frame_callback_interval_paces_undamaged_frames_without_spinning() {
        // High-refresh monitors (240 Hz DP-1, 100 Hz HDMI-A-1) clamp empty/undamaged fallback
        // callbacks to >= 16 ms (~60 Hz) so idle frame-polling clients never spin at 240+ Hz.
        assert_eq!(
            fallback_frame_callback_interval(239_970),
            EMPTY_FRAME_CALLBACK_MIN_INTERVAL
        );
        assert_eq!(
            fallback_frame_callback_interval(100_000),
            EMPTY_FRAME_CALLBACK_MIN_INTERVAL
        );
        assert_eq!(
            fallback_frame_callback_interval(60_000),
            Duration::from_nanos(1_000_000_000_000 / 60_000)
        );
        // Slower panels honor their native refresh period (> 16 ms).
        assert_eq!(
            fallback_frame_callback_interval(30_000),
            Duration::from_nanos(1_000_000_000_000 / 30_000)
        );
        // Unknown/zero refresh safely falls back to the 16 ms floor.
        assert_eq!(
            fallback_frame_callback_interval(0),
            EMPTY_FRAME_CALLBACK_MIN_INTERVAL
        );
    }

    #[test]
    fn pointer_motion_dirty_outputs_scopes_to_affected_monitors_and_skips_locked_stationary() {
        let topology = Topology::hardware_default();
        let (primary_id, primary) = topology.output_by_role(MonitorRole::Primary).unwrap();
        let (secondary_id, secondary) = topology.output_by_role(MonitorRole::Secondary).unwrap();
        let p_bounds = primary.spec.logical_bounds;
        let s_bounds = secondary.spec.logical_bounds;

        // Moving inside DP-1 far from the seam marks ONLY DP-1 dirty (never wakes HDMI-A-1).
        let dp_a = LogicalPoint::new(f64::from(p_bounds.x + 400), f64::from(p_bounds.y + 400));
        let dp_b = LogicalPoint::new(f64::from(p_bounds.x + 412), f64::from(p_bounds.y + 405));
        let dp_only = pointer_motion_dirty_outputs(&topology, dp_a, dp_b, true);
        assert!(dp_only.contains(primary_id));
        assert!(!dp_only.contains(secondary_id));

        // Moving inside HDMI-A-1 far from the seam marks ONLY HDMI-A-1 dirty (never wakes DP-1).
        let hdmi_a = LogicalPoint::new(f64::from(s_bounds.x + 600), f64::from(s_bounds.y + 400));
        let hdmi_b = LogicalPoint::new(f64::from(s_bounds.x + 610), f64::from(s_bounds.y + 400));
        let hdmi_only = pointer_motion_dirty_outputs(&topology, hdmi_a, hdmi_b, true);
        assert!(!hdmi_only.contains(primary_id));
        assert!(hdmi_only.contains(secondary_id));

        // Moving right next to the shared vertical seam on DP-1 WITHOUT crossing marks ONLY DP-1
        // dirty so HDMI-A-1 never renders an un-warped ghost cursor before proportional seam warp.
        let near_seam_a = LogicalPoint::new(
            f64::from(p_bounds.right() - 10),
            f64::from(s_bounds.y + 300),
        );
        let near_seam_b =
            LogicalPoint::new(f64::from(p_bounds.right() - 2), f64::from(s_bounds.y + 300));
        let near_seam_only =
            pointer_motion_dirty_outputs(&topology, near_seam_a, near_seam_b, true);
        assert!(near_seam_only.contains(primary_id));
        assert!(!near_seam_only.contains(secondary_id));

        // Crossing the shared vertical seam marks BOTH outputs dirty atomically.
        let seam_left =
            LogicalPoint::new(f64::from(p_bounds.right() - 2), f64::from(s_bounds.y + 300));
        let seam_right =
            LogicalPoint::new(f64::from(p_bounds.right() + 2), f64::from(s_bounds.y + 300));
        let both = pointer_motion_dirty_outputs(&topology, seam_left, seam_right, true);
        assert!(both.contains(primary_id));
        assert!(both.contains(secondary_id));

        // Stationary pointer (e.g. Locked FPS pointer) or hidden cursor wakes NEITHER output.
        assert!(pointer_motion_dirty_outputs(&topology, dp_a, dp_a, true).is_empty());
        assert!(pointer_motion_dirty_outputs(&topology, dp_a, dp_b, false).is_empty());
    }

    #[test]
    fn partition_drm_render_formats_isolates_explicit_nvidia_modifiers_from_invalid_fallback() {
        let nvidia_tiled = Modifier::Unrecognized(0x0300_0000_0060_6015);
        let formats = vec![
            Format {
                code: Fourcc::Argb8888,
                modifier: Modifier::Invalid,
            },
            Format {
                code: Fourcc::Argb8888,
                modifier: nvidia_tiled,
            },
            Format {
                code: Fourcc::Argb8888,
                modifier: Modifier::Linear,
            },
        ];

        let (primary, fallback) = partition_drm_render_formats(&formats);
        assert_eq!(
            primary,
            vec![Format {
                code: Fourcc::Argb8888,
                modifier: nvidia_tiled,
            }]
        );
        assert!(fallback.contains(&Format {
            code: Fourcc::Argb8888,
            modifier: Modifier::Invalid,
        }));
        assert!(fallback.contains(&Format {
            code: Fourcc::Argb8888,
            modifier: Modifier::Linear,
        }));

        // When a driver only advertises Linear/Invalid, primary degrades cleanly to fallback.
        let linear_only = vec![Format {
            code: Fourcc::Xrgb8888,
            modifier: Modifier::Linear,
        }];
        let (primary_lin, fallback_lin) = partition_drm_render_formats(&linear_only);
        assert_eq!(primary_lin, linear_only);
        assert_eq!(fallback_lin, linear_only);
    }

    #[test]
    fn preferred_color_formats_prioritize_nvidia_10bit_ab30_xb30_with_8bit_fallback() {
        assert_eq!(PREFERRED_COLOR_FORMATS[0], Fourcc::Abgr2101010);
        assert_eq!(PREFERRED_COLOR_FORMATS[1], Fourcc::Xbgr2101010);
        assert_eq!(PREFERRED_COLOR_FORMATS[2], Fourcc::Argb8888);
        assert_eq!(PREFERRED_COLOR_FORMATS[3], Fourcc::Xrgb8888);
        // Never request AR30/XR30 (which silently fail scanout on NVIDIA 580 primary planes).
        assert!(!PREFERRED_COLOR_FORMATS.contains(&Fourcc::Argb2101010));
        assert!(!PREFERRED_COLOR_FORMATS.contains(&Fourcc::Xrgb2101010));
    }

    #[test]
    fn compute_frame_flags_gates_cursor_plane_and_primary_direct_scanout() {
        // Desktop with sRGB clamp post-process: hardware cursor plane ON, primary DS OFF.
        assert_eq!(
            compute_frame_flags(
                PrimaryScanoutPolicy::Disabled,
                true,
                true,
                DrmCommitMode::Atomic
            ),
            FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT
        );
        // Direct scanout blocked by post-process (e.g. OLED idle dim): cursor plane ON, DS OFF.
        assert_eq!(
            compute_frame_flags(
                PrimaryScanoutPolicy::AllowAnyFormat,
                true,
                true,
                DrmCommitMode::Atomic
            ),
            FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT
        );
        // Desktop without post-process: cursor plane ON, primary DS OFF.
        assert_eq!(
            compute_frame_flags(
                PrimaryScanoutPolicy::Disabled,
                false,
                true,
                DrmCommitMode::Atomic
            ),
            FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT
        );
        // Solo maximized desktop window (not true fullscreen): keeps swapchain-matching primary
        // scanout only — never triggers cross-format `AB30 <-> XR24` NVIDIA atomic format flips.
        assert_eq!(
            compute_frame_flags(
                PrimaryScanoutPolicy::MatchSwapchainFormat,
                false,
                true,
                DrmCommitMode::Atomic
            ),
            FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT | FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT
        );
        // Eligible true fullscreen on atomic DRM: allows cross-format Direct Scanout
        // (`ALLOW_PRIMARY_PLANE_SCANOUT_ANY`) so 8-bit SDR games (`XR24`/`AR24`) and `XB30` HDR
        // games bypass GLES even on a 10-bit `AB30` DP-1 swapchain!
        assert_eq!(
            compute_frame_flags(
                PrimaryScanoutPolicy::AllowAnyFormat,
                false,
                true,
                DrmCommitMode::Atomic
            ),
            FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT
                | FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT_ANY
                | FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT
        );
        // Legacy non-atomic DRM: restricts direct scanout to matching swapchain format.
        assert_eq!(
            compute_frame_flags(
                PrimaryScanoutPolicy::AllowAnyFormat,
                false,
                true,
                DrmCommitMode::Legacy
            ),
            FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT | FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT
        );
        // Hardware cursor fallback or HDR10 active: cursor plane OFF, atomic fullscreen DS still ON.
        assert_eq!(
            compute_frame_flags(
                PrimaryScanoutPolicy::AllowAnyFormat,
                false,
                false,
                DrmCommitMode::Atomic
            ),
            FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT | FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT_ANY
        );
        assert_eq!(
            compute_frame_flags(
                PrimaryScanoutPolicy::Disabled,
                true,
                false,
                DrmCommitMode::Atomic
            ),
            FrameFlags::empty()
        );
    }

    #[test]
    fn vrr_guard_recovers_from_queue_frame_failure_and_resets_on_fullscreen_exit() {
        let mut guard = VrrGuardState::new(false);
        assert!(!guard.desired_vrr(false));

        // Game enters fullscreen -> enables VRR.
        assert!(guard.desired_vrr(true));
        guard.on_use_vrr_result(true, true);
        assert!(guard.active);
        assert!(guard.should_fallback_on_queue_failure());

        // Simulated Smithay 0.7 `use_vrr` bug: `queue_frame` fails -> fall back to VRR=0 and latch.
        guard.on_fallback_applied(false);
        assert!(!guard.active);
        assert!(guard.fallback_latched);
        // Must NOT bounce back to true while still in the same fullscreen session.
        assert!(!guard.desired_vrr(true));

        // Leaving fullscreen clears the latch so future fullscreen games can attempt VRR again.
        assert!(!guard.desired_vrr(false));
        assert!(!guard.fallback_latched);
        assert!(guard.desired_vrr(true));

        // Healthy commit clears pending flag cleanly.
        guard.on_use_vrr_result(true, true);
        guard.on_queue_frame_ok();
        assert!(guard.active);
        assert!(!guard.enable_pending_commit);
    }

    #[test]
    fn oneshot_timer_spec_clamps_zero_and_splits_seconds_and_nanoseconds() {
        let clamped = oneshot_timer_spec(0);
        assert_eq!(clamped.it_interval.tv_sec, 0);
        assert_eq!(clamped.it_interval.tv_nsec, 0);
        assert_eq!(clamped.it_value.tv_sec, 0);
        assert_eq!(clamped.it_value.tv_nsec, 1_000);

        let one_ms = oneshot_timer_spec(1_000);
        assert_eq!(one_ms.it_value.tv_sec, 0);
        assert_eq!(one_ms.it_value.tv_nsec, 1_000_000);

        let mixed = oneshot_timer_spec(2_500_125);
        assert_eq!(mixed.it_value.tv_sec, 2);
        assert_eq!(mixed.it_value.tv_nsec, 500_125_000);
    }

    #[test]
    fn persistent_pointer_coalesce_timer_fires_cancels_and_handles_same_batch_races() {
        struct TestLoopState {
            timer: PointerCoalesceTimer,
            fired_count: u32,
        }

        let mut event_loop: EventLoop<'static, TestLoopState> = EventLoop::try_new().unwrap();
        let timer = PointerCoalesceTimer::new().unwrap();
        event_loop
            .handle()
            .insert_source(timer.event_source(), |_, _, state| {
                if state.timer.consume_expiration() {
                    state.fired_count += 1;
                }
                Ok(PostAction::Continue)
            })
            .unwrap();

        let mut state = TestLoopState {
            timer,
            fired_count: 0,
        };

        // 1. Disarmed cancel is a safe no-op; arming while armed is a no-op.
        state.timer.cancel();
        assert!(!state.timer.is_armed());
        state.timer.arm(1_000).unwrap();
        assert!(state.timer.is_armed());
        state.timer.arm(50_000).unwrap(); // ignored while already armed

        // 2. Fires once via persistent calloop source and disarms cleanly.
        event_loop
            .dispatch(Some(Duration::from_millis(50)), &mut state)
            .unwrap();
        assert_eq!(state.fired_count, 1);
        assert!(!state.timer.is_armed());

        // 3. Cancel before expiry produces zero firings.
        state.timer.arm(20_000).unwrap();
        state.timer.cancel();
        assert!(!state.timer.is_armed());
        event_loop
            .dispatch(Some(Duration::from_millis(25)), &mut state)
            .unwrap();
        assert_eq!(state.fired_count, 1);

        // 4. Same-batch race: timer expires in kernel, then libinput cancels before timer callback.
        state.timer.arm(1_000).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        state.timer.cancel();
        assert!(!state.timer.consume_expiration());
        event_loop
            .dispatch(Some(Duration::from_millis(5)), &mut state)
            .unwrap();
        assert_eq!(state.fired_count, 1);

        // 5. Same-batch cancel-then-rearm: expired timer is cancelled and re-armed before callback
        //    runs — consume_expiration() must return false without clearing the new armed state.
        state.timer.arm(1_000).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        state.timer.cancel();
        state.timer.arm(15_000).unwrap();
        assert!(!state.timer.consume_expiration());
        assert!(state.timer.is_armed());
        event_loop
            .dispatch(Some(Duration::from_millis(60)), &mut state)
            .unwrap();
        assert_eq!(state.fired_count, 2);
        assert!(!state.timer.is_armed());

        // 6. Rapid arm/cancel churn on the single persistent source works cleanly without re-insert.
        for _ in 0..100 {
            state.timer.arm(1_000).unwrap();
            state.timer.cancel();
        }
        state.timer.arm(1_000).unwrap();
        event_loop
            .dispatch(Some(Duration::from_millis(50)), &mut state)
            .unwrap();
        assert_eq!(state.fired_count, 3);
        assert!(!state.timer.is_armed());
    }

    #[test]
    fn libinput_scroll_method_maps_all_variants() {
        assert_eq!(
            libinput_scroll_method(ScrollMethod::NoScroll),
            LibinputScrollMethod::NoScroll
        );
        assert_eq!(
            libinput_scroll_method(ScrollMethod::TwoFinger),
            LibinputScrollMethod::TwoFinger
        );
        assert_eq!(
            libinput_scroll_method(ScrollMethod::Edge),
            LibinputScrollMethod::Edge
        );
        assert_eq!(
            libinput_scroll_method(ScrollMethod::OnButtonDown),
            LibinputScrollMethod::OnButtonDown
        );
    }
}
