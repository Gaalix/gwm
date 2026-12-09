//! Frame pacing, presentation feedback, content-type, and alpha-modifier protocols:
//! - `wp-presentation` (`presentation-time` v2)
//! - `wp-fifo-v1` (managed FIFO commit barriers)
//! - `wp-commit-timing-v1` (managed timestamp-gated commits)
//! - `wp-content-type-v1` (game / video / photo heuristics for VRR & shaders)
//! - `wp-alpha-modifier-v1` (double-buffered surface alpha multiplier tracking)

use std::sync::Mutex;
use std::time::Duration;

use gwm_core::{MonitorRole, OutputId, OutputPresence, VrrConfig, VrrMode};
use smithay::backend::drm::{DrmEventMetadata, DrmEventTime};
use smithay::desktop::{PopupManager, Window, layer_map_for_output};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::wp::content_type::v1::server::wp_content_type_v1;
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DisplayHandle, Resource, Weak};
use smithay::utils::Monotonic;
use smithay::wayland::alpha_modifier::{AlphaModifierState, AlphaModifierSurfaceCachedState};
use smithay::wayland::commit_timing::{
    CommitTimerBarrierStateUserData, CommitTimerStateUserData, CommitTimingManagerState, Timestamp,
};
use smithay::wayland::compositor::{
    CompositorHandler, SurfaceAttributes, SurfaceData, TraversalAction, add_pre_commit_hook,
    get_parent, with_states, with_surface_tree_downward,
};
use smithay::wayland::content_type::{ContentTypeState, ContentTypeSurfaceCachedState};
use smithay::wayland::fifo::{FifoBarrierCachedState, FifoCachedState, FifoManagerState};
use smithay::wayland::presentation::{
    PresentationFeedbackCachedState, PresentationFeedbackCallback, PresentationState, Refresh,
};
use tracing::trace;

use crate::protocols::xwayland;
use crate::state::CompositorState;

/// Wayland protocol states for presentation timing, FIFO/commit-timing pacing, content type,
/// and surface alpha modification.
pub(crate) struct FramePacingState {
    /// Keeps the `wp_presentation` (v2) global registered (`CLOCK_MONOTONIC`).
    pub(crate) _presentation: PresentationState,
    /// Keeps the `wp_fifo_manager_v1` (v1, managed) global registered.
    pub(crate) _fifo: FifoManagerState,
    /// Keeps the `wp_commit_timing_manager_v1` (v1, managed) global registered.
    pub(crate) _commit_timing: CommitTimingManagerState,
    /// Keeps the `wp_content_type_manager_v1` (v1) global registered.
    pub(crate) _content_type: ContentTypeState,
    /// Keeps the `wp_alpha_modifier_v1` (v1) global registered.
    pub(crate) _alpha_modifier: AlphaModifierState,
    /// Surfaces that recently committed a `wp-fifo-v1` barrier or `wp-commit-timing-v1`
    /// timestamp, kept so idle outputs and offscreen/minimized surfaces still signal barriers
    /// and wake commit-timing deadlines without deadlocking clients.
    tracked_barriers: Vec<Weak<WlSurface>>,
}

impl FramePacingState {
    /// Registers `wp-presentation`, `wp-fifo-v1`, `wp-commit-timing-v1`, `wp-content-type-v1`,
    /// and `wp-alpha-modifier-v1` on `display_handle`.
    pub(crate) fn new(display_handle: &DisplayHandle) -> Self {
        #[allow(clippy::cast_sign_loss)]
        let monotonic_clk_id = libc::CLOCK_MONOTONIC as u32;
        Self {
            _presentation: PresentationState::new::<CompositorState>(
                display_handle,
                monotonic_clk_id,
            ),
            _fifo: FifoManagerState::new::<CompositorState>(display_handle),
            _commit_timing: CommitTimingManagerState::new::<CompositorState>(display_handle),
            _content_type: ContentTypeState::new::<CompositorState>(display_handle),
            _alpha_modifier: AlphaModifierState::new::<CompositorState>(display_handle),
            tracked_barriers: Vec::new(),
        }
    }

    /// Records `surface` as holding a pending FIFO or commit-timing barrier (deduplicated).
    pub(crate) fn track_barrier_surface(&mut self, surface: &WlSurface) {
        let already_tracked = self
            .tracked_barriers
            .iter()
            .any(|weak| weak.upgrade().is_ok_and(|existing| existing == *surface));
        if !already_tracked {
            self.tracked_barriers.push(surface.downgrade());
        }
    }

    /// Returns `true` when at least one tracked surface may hold an active FIFO or commit timer.
    #[must_use]
    pub(crate) fn has_tracked_barriers(&self) -> bool {
        !self.tracked_barriers.is_empty()
    }
}

/// Presentation timing feedback callbacks drained from surfaces at frame submission time and
/// completed on the matching `VBlank` / swap completion (or automatically discarded on drop).
#[derive(Debug, Default)]
pub(crate) struct PendingPresentationFeedbacks {
    callbacks: Vec<PresentationFeedbackCallback>,
}

impl PendingPresentationFeedbacks {
    /// Creates a new container holding `callbacks`.
    #[must_use]
    pub(crate) const fn new(callbacks: Vec<PresentationFeedbackCallback>) -> Self {
        Self { callbacks }
    }

    /// Delivers `presented` events to every queued callback with the completed frame's timing.
    pub(crate) fn presented(
        &mut self,
        output: &Output,
        time: Duration,
        refresh: Refresh,
        seq: u64,
        flags: wp_presentation_feedback::Kind,
    ) {
        for callback in self.callbacks.drain(..) {
            callback.presented(output, time, refresh, seq, flags);
        }
    }

    /// Discards all queued callbacks (e.g. when an output parks or a flip is aborted).
    pub(crate) fn discard_all(&mut self) {
        for callback in self.callbacks.drain(..) {
            callback.discarded();
        }
    }
}

/// Parameters describing how a completed frame was presented for `wp-presentation` feedback.
#[allow(clippy::struct_excessive_bools)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct PresentationOutcome {
    pub(crate) vsync: bool,
    pub(crate) hw_clock: bool,
    pub(crate) hw_completion: bool,
    pub(crate) zero_copy: bool,
}

/// Converts a refresh rate in millihertz (e.g. `240_000` for 240 Hz, `59_940` for 59.94 Hz) into
/// a frame period [`Duration`], returning [`Duration::ZERO`] if `refresh_mhz == 0`.
#[must_use]
pub(crate) const fn refresh_period_from_mhz(refresh_mhz: u32) -> Duration {
    if refresh_mhz == 0 {
        return Duration::ZERO;
    }
    let nanos = 1_000_000_000_000_u64 / (refresh_mhz as u64);
    Duration::from_nanos(nanos)
}

/// Builds the `wp-presentation` [`Refresh`] value from `refresh_mhz` and `vrr_active`.
#[must_use]
pub(crate) const fn presentation_refresh(refresh_mhz: u32, vrr_active: bool) -> Refresh {
    let period = refresh_period_from_mhz(refresh_mhz);
    if period.is_zero() {
        Refresh::Unknown
    } else if vrr_active {
        Refresh::Variable(period)
    } else {
        Refresh::Fixed(period)
    }
}

/// Builds `wp_presentation_feedback::Kind` flags from [`PresentationOutcome`].
#[must_use]
pub(crate) fn presentation_flags(outcome: PresentationOutcome) -> wp_presentation_feedback::Kind {
    let mut flags = wp_presentation_feedback::Kind::empty();
    if outcome.vsync {
        flags |= wp_presentation_feedback::Kind::Vsync;
    }
    if outcome.hw_clock {
        flags |= wp_presentation_feedback::Kind::HwClock;
    }
    if outcome.hw_completion {
        flags |= wp_presentation_feedback::Kind::HwCompletion;
    }
    if outcome.zero_copy {
        flags |= wp_presentation_feedback::Kind::ZeroCopy;
    }
    flags
}

/// Resolves a `CLOCK_MONOTONIC` timestamp and hardware-clock flag from Smithay's optional
/// [`DrmEventMetadata`], falling back to `fallback_now` when monotonic DRM timestamps are absent.
#[must_use]
pub(crate) fn drm_event_monotonic_time(
    metadata: Option<&DrmEventMetadata>,
    fallback_now: Duration,
) -> (Duration, bool) {
    match metadata.map(|meta| meta.time) {
        Some(DrmEventTime::Monotonic(time)) => (time, true),
        Some(DrmEventTime::Realtime(_)) | None => (fallback_now, false),
    }
}

/// Drains all committed `wp_presentation_feedback` callbacks from every surface in `root`'s tree.
fn take_surface_tree_presentation_feedbacks(
    root: &WlSurface,
    out: &mut Vec<PresentationFeedbackCallback>,
) {
    with_surface_tree_downward(
        root,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |_, states, &()| {
            let mut guard = states.cached_state.get::<PresentationFeedbackCachedState>();
            let current = guard.current();
            if !current.callbacks.is_empty() {
                out.append(&mut current.callbacks);
            }
        },
        |_, _, &()| true,
    );
}

/// Drains committed `wp_presentation_feedback` callbacks from all visible windows, layer surfaces,
/// cursor surface, and active `DnD` icon on `output_id`.
#[must_use]
pub(crate) fn take_output_presentation_feedbacks(
    state: &CompositorState,
    output_id: OutputId,
) -> PendingPresentationFeedbacks {
    let Some(output) = state.desktop.outputs.get(output_id) else {
        return PendingPresentationFeedbacks::default();
    };
    let Some(output_bounds) = state
        .core
        .topology
        .get(output_id)
        .map(|record| record.spec.logical_bounds)
    else {
        return PendingPresentationFeedbacks::default();
    };

    let mut callbacks = Vec::new();

    for window in state.desktop.space.elements() {
        if CompositorState::window_id_of(window).is_some_and(|window_id| {
            state.is_window_minimized(window_id) || state.is_window_occluded(window_id)
        }) {
            continue;
        }
        let on_output = if let Some(window_id) = CompositorState::window_id_of(window) {
            state
                .core
                .windows
                .get(window_id)
                .is_some_and(|record| record.output == output_id)
        } else {
            state
                .desktop
                .space
                .element_location(window)
                .is_some_and(|loc| {
                    let bbox = window.bbox();
                    let rect = smithay::utils::Rectangle::new(
                        (loc.x + bbox.loc.x, loc.y + bbox.loc.y).into(),
                        bbox.size,
                    );
                    crate::render::rect_intersects_output(rect, output_bounds)
                })
        };
        if on_output && let Some(root) = xwayland::window_wl_surface(window) {
            take_surface_tree_presentation_feedbacks(&root, &mut callbacks);
            for (popup, _) in PopupManager::popups_for_surface(&root) {
                take_surface_tree_presentation_feedbacks(popup.wl_surface(), &mut callbacks);
            }
        }
    }

    let layer_map = layer_map_for_output(output);
    for layer in layer_map.layers() {
        take_surface_tree_presentation_feedbacks(layer.wl_surface(), &mut callbacks);
        for (popup, _) in PopupManager::popups_for_surface(layer.wl_surface()) {
            take_surface_tree_presentation_feedbacks(popup.wl_surface(), &mut callbacks);
        }
    }

    if crate::render::cursor_belongs_to_output(
        &state.core.topology,
        state.pointer_location,
        output_id,
    ) {
        if let Some(cursor_surface) = state.cursor.active_surface() {
            take_surface_tree_presentation_feedbacks(cursor_surface, &mut callbacks);
        }
        if let Some(dnd_surface) = state.active_dnd_icon_surface() {
            take_surface_tree_presentation_feedbacks(dnd_surface, &mut callbacks);
        }
    }

    PendingPresentationFeedbacks::new(callbacks)
}

/// Attaches the pre-commit hook tracking surfaces that commit `wp-fifo-v1` barriers or
/// `wp-commit-timing-v1` timestamps (must be called from `CompositorHandler::new_surface` so it
/// runs before Smithay's managed `get_fifo`/`get_timer` hooks consume the pending state).
///
/// Also scrubs invalid negative/overflowing damage rectangles from `SurfaceAttributes::pending()`
/// before Smithay's transaction commit merges them into current state.
pub(crate) fn attach_surface_commit_hook(surface: &WlSurface) {
    add_pre_commit_hook::<CompositorState, _>(surface, |state, _dh, wl_surface| {
        let has_pacing_state = with_states(wl_surface, |states| {
            {
                let mut attrs = states.cached_state.get::<SurfaceAttributes>();
                let pending = attrs.pending();
                if !pending.damage.is_empty() {
                    crate::render::sanitize_damage_list(&mut pending.damage);
                }
            }
            let has_timer = states
                .data_map
                .get::<CommitTimerStateUserData>()
                .is_some_and(|cell| cell.borrow().timestamp.is_some());
            if has_timer {
                return true;
            }
            let fifo = *states.cached_state.get::<FifoCachedState>().pending();
            fifo.set_barrier || fifo.wait_barrier
        });
        if has_pacing_state {
            state
                .protocols
                .frame_pacing
                .track_barrier_surface(wl_surface);
        }
    });
}

/// Returns `true` when any surface in `root`'s tree currently holds an active committed
/// `wp-fifo-v1` barrier awaiting a refresh cycle.
#[must_use]
pub(crate) fn surface_tree_has_fifo_barrier(root: &WlSurface) -> bool {
    let mut found = false;
    with_surface_tree_downward(
        root,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |_, states, &()| {
            if !found
                && states
                    .cached_state
                    .get::<FifoBarrierCachedState>()
                    .current()
                    .barrier
                    .is_some()
            {
                found = true;
            }
        },
        |_, _, &()| true,
    );
    found
}

/// Signals any committed `wp-fifo-v1` barrier and any due `wp-commit-timing-v1` barriers (up to
/// `deadline`) from an already-locked [`SurfaceData`] (safe inside `with_surface_tree_downward`
/// without re-acquiring Smithay's non-reentrant `SurfaceData` mutex).
fn signal_surface_barriers_from_states(
    surface: &WlSurface,
    states: &SurfaceData,
    deadline: Timestamp,
    signal_fifo: bool,
    cleared_clients: &mut Vec<Client>,
) -> bool {
    let mut signaled = false;
    if signal_fifo {
        let fifo_barrier = states
            .cached_state
            .get::<FifoBarrierCachedState>()
            .current()
            .barrier
            .take();
        if let Some(barrier) = fifo_barrier {
            barrier.signal();
            signaled = true;
        }
    }
    if let Some(timer_state) = states.data_map.get::<CommitTimerBarrierStateUserData>()
        && let Ok(mut guard) = timer_state.lock()
        && guard.signal_until(deadline)
    {
        signaled = true;
    }

    if signaled
        && let Some(client) = surface.client()
        && !cleared_clients.iter().any(|existing| existing == &client)
    {
        cleared_clients.push(client);
    }
    signaled
}

/// Signals any committed `wp-fifo-v1` barrier and any due `wp-commit-timing-v1` barriers (up to
/// `deadline`) on `surface`, pushing the owning [`Client`] into `cleared_clients` if any barrier
/// transitioned to signaled.
///
/// Do NOT call from inside `with_states` or `with_surface_tree_downward`; use
/// [`signal_surface_barriers_from_states`] instead.
fn signal_surface_barriers(
    surface: &WlSurface,
    deadline: Timestamp,
    signal_fifo: bool,
    cleared_clients: &mut Vec<Client>,
) -> bool {
    with_states(surface, |states| {
        signal_surface_barriers_from_states(surface, states, deadline, signal_fifo, cleared_clients)
    })
}

/// Signals FIFO and due commit-timing barriers across `root`'s entire surface tree.
fn signal_surface_tree_barriers(
    root: &WlSurface,
    deadline: Timestamp,
    signal_fifo: bool,
    cleared_clients: &mut Vec<Client>,
) {
    with_surface_tree_downward(
        root,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |surface, states, &()| {
            let _ = signal_surface_barriers_from_states(
                surface,
                states,
                deadline,
                signal_fifo,
                cleared_clients,
            );
        },
        |_, _, &()| true,
    );
}

/// Notifies Smithay's per-client transaction queue that blockers cleared so queued `wp-fifo-v1`
/// and `wp-commit-timing-v1` commits apply immediately.
fn notify_clients_blocker_cleared(state: &mut CompositorState, clients: Vec<Client>) {
    if clients.is_empty() {
        return;
    }
    let dh = state.display_handle.clone();
    for client in clients {
        let client_state = CompositorHandler::client_compositor_state(state, &client);
        client_state.blocker_cleared(state, &dh);
    }
}

/// Pure cross-monitor pacing decision for `tracked_barriers` fallback signaling:
/// - Always signal surfaces owned by `vblank_output`.
/// - NEVER prematurely signal a `wp-fifo-v1` barrier owned by a DIFFERENT active output
///   (prevents `HDMI-A-1` 100 Hz `VBlanks` from breaking `DP-1` 240 Hz game pacing and vice versa!).
/// - Always signal unmapped, minimized, occluded, or DPMS-parked surfaces so background clients
///   never stall indefinitely.
#[must_use]
pub(crate) fn should_signal_tracked_barrier_on_output(
    owner_output: Option<OutputId>,
    owner_active: bool,
    vblank_output: OutputId,
) -> bool {
    match owner_output {
        Some(owner) if owner_active => owner == vblank_output,
        _ => true,
    }
}

/// Resolves the root `WlSurface` of `surface` by walking `wl_subsurface` parents (bounded to
/// guard against malformed cycles).
fn root_surface_of(surface: &WlSurface) -> WlSurface {
    let mut current = surface.clone();
    for _ in 0..32 {
        let Some(parent) = get_parent(&current) else {
            break;
        };
        current = parent;
    }
    current
}

/// Returns `(owner_output, owner_is_active)` when `surface` (or its parent window/layer tree) is
/// currently mapped and visible on an output; returns `None` for unmapped, minimized, or occluded
/// surfaces so fallback barrier signaling keeps them advancing.
fn visible_surface_owner(state: &CompositorState, surface: &WlSurface) -> Option<(OutputId, bool)> {
    let root = root_surface_of(surface);

    if let Some(window_id) = state.window_id_for_surface(&root) {
        let record = state.core.windows.get(window_id)?;
        if record.minimized || state.is_window_occluded(window_id) {
            return None;
        }
        let active = state
            .core
            .topology
            .get(record.output)
            .is_some_and(|out| out.presence == OutputPresence::Active);
        return Some((record.output, active));
    }

    for (out_id, output) in &state.desktop.outputs {
        let layer_map = layer_map_for_output(output);
        if layer_map
            .layers()
            .any(|layer| layer.wl_surface() == &root)
        {
            let active = state
                .core
                .topology
                .get(out_id)
                .is_some_and(|out| out.presence == OutputPresence::Active);
            return Some((out_id, active));
        }
    }

    let is_pointer_overlay = state.cursor.active_surface().is_some_and(|s| s == &root)
        || state.active_dnd_icon_surface().is_some_and(|s| s == &root);
    if is_pointer_overlay
        && let Some((out_id, out_rec)) = state.core.topology.output_at(state.pointer_location)
    {
        return Some((out_id, out_rec.presence == OutputPresence::Active));
    }

    None
}

/// Signals committed `wp-fifo-v1` barriers and due `wp-commit-timing-v1` timestamps for every
/// visible surface on `output_id` (called on `DrmEvent::VBlank` in `udev.rs` and post-swap in
/// `winit.rs`).
///
/// Strictly isolates `wp-fifo-v1` pacing per active CRTC so `HDMI-A-1` (100 Hz) `VBlanks` never
/// prematurely signal barriers belonging to `DP-1` (240 Hz) games/apps or vice versa.
///
/// Returns `true` if at least one client blocker was cleared.
pub(crate) fn signal_output_frame_barriers(
    state: &mut CompositorState,
    output_id: OutputId,
    deadline: Timestamp,
) -> bool {
    let mut surfaces: Vec<WlSurface> = Vec::new();
    if let Some(output) = state.desktop.outputs.get(output_id) {
        let output_bounds = state
            .core
            .topology
            .get(output_id)
            .map(|record| record.spec.logical_bounds);
        for window in state.desktop.space.elements() {
            let on_output = if let Some(wid) = CompositorState::window_id_of(window) {
                state
                    .core
                    .windows
                    .get(wid)
                    .is_some_and(|rec| rec.output == output_id)
            } else {
                output_bounds.is_some_and(|bounds| {
                    state
                        .desktop
                        .space
                        .element_location(window)
                        .is_some_and(|loc| {
                            let bbox = window.bbox();
                            let rect = smithay::utils::Rectangle::new(
                                (loc.x + bbox.loc.x, loc.y + bbox.loc.y).into(),
                                (bbox.size.w.max(1), bbox.size.h.max(1)).into(),
                            );
                            crate::render::rect_intersects_output(rect, bounds)
                        })
                })
            };
            if on_output && let Some(root) = xwayland::window_wl_surface(window) {
                surfaces.push(root);
            }
        }
        let layer_map = layer_map_for_output(output);
        for layer in layer_map.layers() {
            surfaces.push(layer.wl_surface().clone());
        }
        if crate::render::cursor_belongs_to_output(
            &state.core.topology,
            state.pointer_location,
            output_id,
        ) {
            if let Some(cursor_surface) = state.cursor.active_surface() {
                surfaces.push(cursor_surface.clone());
            }
            if let Some(dnd_surface) = state.active_dnd_icon_surface() {
                surfaces.push(dnd_surface.clone());
            }
        }
    }

    let mut cleared_clients = Vec::new();
    for root in &surfaces {
        signal_surface_tree_barriers(root, deadline, true, &mut cleared_clients);
    }

    // Advance tracked barrier surfaces that are unmapped/offscreen/minimized/parked (or owned by
    // `output_id`), while NEVER prematurely signaling FIFO barriers visibly owned by a DIFFERENT
    // active output (preserves decoupled 240 Hz DP-1 vs 100 Hz HDMI-A-1 pacing).
    let tracked = state.protocols.frame_pacing.tracked_barriers.clone();
    for weak in &tracked {
        if let Ok(surface) = weak.upgrade() {
            let owner = visible_surface_owner(state, &surface);
            let (owner_output, owner_active) = match owner {
                Some((id, active)) => (Some(id), active),
                None => (None, false),
            };
            let allow_fifo =
                should_signal_tracked_barrier_on_output(owner_output, owner_active, output_id);
            let _ = signal_surface_barriers(&surface, deadline, allow_fifo, &mut cleared_clients);
        }
    }

    prune_settled_barriers(state);

    let any_cleared = !cleared_clients.is_empty();
    notify_clients_blocker_cleared(state, cleared_clients);
    if any_cleared {
        trace!(?output_id, "signaled wp-fifo / wp-commit-timing barriers");
    }
    any_cleared
}

/// Signals every `wp-commit-timing-v1` barrier whose timestamp is at or before `state.clock.now()`
/// and returns the relative wait duration until the earliest remaining future commit-timer
/// deadline (if any), allowing `udev.rs` to arm a precise wakeup timer even when outputs are idle.
pub(crate) fn process_due_commit_timers(state: &mut CompositorState) -> Option<Duration> {
    if !state.protocols.frame_pacing.has_tracked_barriers() {
        return None;
    }

    let now = state.clock.now();
    let now_ts = Timestamp::from(now);
    let now_dur = Duration::from(now);

    let tracked = state.protocols.frame_pacing.tracked_barriers.clone();
    let mut cleared_clients = Vec::new();
    let mut earliest_future: Option<Timestamp> = None;

    for weak in &tracked {
        let Ok(surface) = weak.upgrade() else {
            continue;
        };
        let _ = signal_surface_barriers(&surface, now_ts, false, &mut cleared_clients);
        let next_ts = with_states(&surface, |states| {
            states
                .data_map
                .get::<CommitTimerBarrierStateUserData>()
                .and_then(|cell| cell.lock().ok())
                .and_then(|guard| guard.next_deadline())
        });
        if let Some(ts) = next_ts {
            earliest_future = Some(match earliest_future {
                Some(current) => current.min(ts),
                None => ts,
            });
        }
    }

    prune_settled_barriers(state);
    notify_clients_blocker_cleared(state, cleared_clients);

    earliest_future.map(|ts| {
        let target: smithay::utils::Time<Monotonic> = ts.into();
        let target_dur = Duration::from(target);
        target_dur.saturating_sub(now_dur)
    })
}

/// Signals all tracked FIFO barriers across all surfaces (used when all outputs are DPMS-parked
/// or the VT session pauses so hidden clients do not deadlock waiting on an unlit CRTC).
pub(crate) fn signal_all_fifo_barriers(state: &mut CompositorState) {
    if !state.protocols.frame_pacing.has_tracked_barriers() {
        return;
    }
    let now_ts = Timestamp::from(state.clock.now());
    let tracked = state.protocols.frame_pacing.tracked_barriers.clone();
    let mut cleared_clients = Vec::new();
    for weak in &tracked {
        if let Ok(surface) = weak.upgrade() {
            let _ = signal_surface_barriers(&surface, now_ts, true, &mut cleared_clients);
        }
    }
    prune_settled_barriers(state);
    notify_clients_blocker_cleared(state, cleared_clients);
}

fn prune_settled_barriers(state: &mut CompositorState) {
    state
        .protocols
        .frame_pacing
        .tracked_barriers
        .retain(|weak| {
            let Ok(surface) = weak.upgrade() else {
                return false;
            };
            with_states(&surface, |states| {
                let has_fifo = states
                    .cached_state
                    .get::<FifoBarrierCachedState>()
                    .current()
                    .barrier
                    .is_some();
                let has_pending_fifo = {
                    let mut guard = states.cached_state.get::<FifoCachedState>();
                    let pending = guard.pending();
                    pending.set_barrier || pending.wait_barrier
                };
                let has_timer = states
                    .data_map
                    .get::<CommitTimerBarrierStateUserData>()
                    .and_then(|cell| cell.lock().ok())
                    .is_some_and(|guard| guard.next_deadline().is_some());
                has_fifo || has_pending_fifo || has_timer
            })
        });
}

// ---------------------------------------------------------------------------
// `wp-content-type-v1`: gaming / video / photo heuristics
// ---------------------------------------------------------------------------

/// Tracks the last observed `wp_content_type_v1::Type` on a `WlSurface` to detect metadata-only
/// commits without fresh buffer damage.
struct LastCommittedContentType(Mutex<wp_content_type_v1::Type>);

/// Priority ranking for merging content types across a surface and its child subsurfaces
/// (`Game > Video > Photo > None`).
#[must_use]
pub(crate) const fn content_type_priority(ct: wp_content_type_v1::Type) -> u8 {
    match ct {
        wp_content_type_v1::Type::Photo => 1,
        wp_content_type_v1::Type::Video => 2,
        wp_content_type_v1::Type::Game => 3,
        _ => 0,
    }
}

/// Merges two content-type hints, keeping the higher-priority hint (`Game > Video > Photo > None`).
#[must_use]
pub(crate) const fn merge_content_type(
    a: wp_content_type_v1::Type,
    b: wp_content_type_v1::Type,
) -> wp_content_type_v1::Type {
    if content_type_priority(b) > content_type_priority(a) {
        b
    } else {
        a
    }
}

/// Resolves the highest-priority committed `wp_content_type_v1::Type` across `root` and its
/// child subsurfaces (e.g. a video subsurface inside a browser or media player window).
#[must_use]
pub(crate) fn surface_tree_content_type(root: &WlSurface) -> wp_content_type_v1::Type {
    let mut resolved = wp_content_type_v1::Type::None;
    with_surface_tree_downward(
        root,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |_, states, &()| {
            let ct = *states
                .cached_state
                .get::<ContentTypeSurfaceCachedState>()
                .current()
                .content_type();
            resolved = merge_content_type(resolved, ct);
        },
        |_, _, &()| true,
    );
    resolved
}

/// Resolves the committed `wp_content_type_v1::Type` for a mapped [`Window`].
#[must_use]
pub(crate) fn window_content_type(window: &Window) -> wp_content_type_v1::Type {
    xwayland::window_wl_surface(window).map_or(wp_content_type_v1::Type::None, |surface| {
        surface_tree_content_type(&surface)
    })
}

/// Returns `true` if any surface in `root`'s tree changed its committed `wp-content-type-v1`
/// hint since the previous commit check.
#[must_use]
pub(crate) fn take_tree_content_type_changed(root: &WlSurface) -> bool {
    let mut changed = false;
    with_surface_tree_downward(
        root,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |_, states, &()| {
            let current = *states
                .cached_state
                .get::<ContentTypeSurfaceCachedState>()
                .current()
                .content_type();
            let tracker = states.data_map.get_or_insert_threadsafe(|| {
                LastCommittedContentType(Mutex::new(wp_content_type_v1::Type::None))
            });
            if let Ok(mut last) = tracker.0.lock()
                && *last != current
            {
                *last = current;
                changed = true;
            }
        },
        |_, _, &()| true,
    );
    changed
}

/// Returns `true` when `content_type` explicitly identifies a game surface for smart VRR
/// activation under [`VrrMode::Games`].
#[must_use]
pub(crate) const fn content_type_grants_vrr_in_games_mode(
    content_type: wp_content_type_v1::Type,
) -> bool {
    matches!(content_type, wp_content_type_v1::Type::Game)
}

/// Evaluates `DP-1` fullscreen VRR eligibility combining `[vrr]` policy (`app_id` allowlist and
/// denylist) with committed `wp-content-type-v1` metadata.
///
/// In [`VrrMode::Games`]:
/// - Explicit `deny_app_ids` entries still override everything (user control always wins).
/// - Otherwise, either a matching `app_id` allowlist/heuristic OR `ContentType::Game` engages VRR.
/// - `ContentType::Video` and `ContentType::Photo` do NOT force VRR in `games` mode so WOLED
///   desktop/video playback stays flicker-free at locked 240 Hz unless allowlisted.
#[must_use]
pub(crate) fn is_fullscreen_vrr_eligible_with_content_type(
    vrr_cfg: &VrrConfig,
    role: MonitorRole,
    app_id: Option<&str>,
    content_type: wp_content_type_v1::Type,
) -> bool {
    if role != MonitorRole::Primary {
        return false;
    }
    match vrr_cfg.mode {
        VrrMode::Off => false,
        VrrMode::Fullscreen => true,
        VrrMode::Games => {
            if let Some(raw) = app_id.map(str::trim).filter(|s| !s.is_empty()) {
                let lowered = raw.to_ascii_lowercase();
                if vrr_cfg.deny_app_ids.iter().any(|pattern| {
                    let pat = pattern.trim().to_ascii_lowercase();
                    !pat.is_empty() && (lowered == pat || lowered.starts_with(&pat))
                }) {
                    return false;
                }
            }
            vrr_cfg.is_fullscreen_vrr_eligible(role, app_id)
                || content_type_grants_vrr_in_games_mode(content_type)
        }
    }
}

/// Returns `true` when a fullscreen window's committed `wp-content-type-v1` indicates color- or
/// pixel-critical media (`Photo`, `Video`, or `Game`) that should bypass destructive post-process
/// sharpening (`HDMI-A-1` CAS) or desktop sRGB gamut clamping when presented fullscreen.
#[must_use]
pub(crate) const fn content_type_bypasses_sharpening(
    content_type: wp_content_type_v1::Type,
) -> bool {
    matches!(
        content_type,
        wp_content_type_v1::Type::Photo
            | wp_content_type_v1::Type::Video
            | wp_content_type_v1::Type::Game
    )
}

/// Returns `true` when `content_type` indicates media (`Game`, `Video`, or `Photo`) eligible for
/// fullscreen color/HDR passthrough priority when paired with an HDR image description.
#[must_use]
pub(crate) const fn content_type_is_media_or_game(content_type: wp_content_type_v1::Type) -> bool {
    matches!(
        content_type,
        wp_content_type_v1::Type::Game
            | wp_content_type_v1::Type::Video
            | wp_content_type_v1::Type::Photo
    )
}

// ---------------------------------------------------------------------------
// `wp-alpha-modifier-v1`: surface alpha multiplier helpers
// ---------------------------------------------------------------------------

/// Tracks the last observed `wp-alpha-modifier-v1` raw `u32` multiplier on a `WlSurface` so
/// alpha-only commits (without new buffer damage) still wake the owning output for redraw.
struct LastCommittedAlphaMultiplier(Mutex<Option<u32>>);

/// Converts a raw `wp_alpha_modifier_surface_v1` `u32` multiplier into a normalized `[0.0, 1.0]`
/// `f32` factor (`None` -> `1.0`).
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
pub(crate) fn normalized_alpha_multiplier(raw: Option<u32>) -> f32 {
    raw.map_or(1.0, |factor| {
        (f64::from(factor) / f64::from(u32::MAX)).clamp(0.0, 1.0) as f32
    })
}

/// Reads the committed `wp-alpha-modifier-v1` multiplier for `states` in `[0.0, 1.0]`.
#[must_use]
pub(crate) fn surface_alpha_multiplier(states: &SurfaceData) -> f32 {
    let raw = states
        .cached_state
        .get::<AlphaModifierSurfaceCachedState>()
        .current()
        .multiplier();
    normalized_alpha_multiplier(raw)
}

/// Combines a compositor base alpha with a committed `wp-alpha-modifier-v1` factor.
#[cfg(test)]
#[must_use]
pub(crate) fn effective_surface_alpha(base_alpha: f32, multiplier: Option<u32>) -> f32 {
    let base = if base_alpha.is_finite() {
        base_alpha.clamp(0.0, 1.0)
    } else {
        1.0
    };
    (base * normalized_alpha_multiplier(multiplier)).clamp(0.0, 1.0)
}

/// Returns `true` when every surface in `root`'s tree has a fully opaque alpha multiplier (`1.0`).
///
/// Fullscreen surfaces with an active alpha multiplier `< 1.0` must compose in GLES rather than
/// taking opaque primary-plane Direct Scanout.
#[must_use]
pub(crate) fn surface_tree_is_opaque_alpha(root: &WlSurface) -> bool {
    let mut opaque = true;
    with_surface_tree_downward(
        root,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |_, states, &()| {
            if opaque && surface_alpha_multiplier(states) < 1.0 {
                opaque = false;
            }
        },
        |_, _, &()| true,
    );
    opaque
}

/// Returns `true` if any surface in `root`'s tree changed its committed `wp-alpha-modifier-v1`
/// multiplier since the previous commit check.
#[must_use]
pub(crate) fn take_tree_alpha_changed(root: &WlSurface) -> bool {
    let mut changed = false;
    with_surface_tree_downward(
        root,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |_, states, &()| {
            let current = states
                .cached_state
                .get::<AlphaModifierSurfaceCachedState>()
                .current()
                .multiplier();
            let tracker = states
                .data_map
                .get_or_insert_threadsafe(|| LastCommittedAlphaMultiplier(Mutex::new(None)));
            if let Ok(mut last) = tracker.0.lock()
                && *last != current
            {
                *last = current;
                changed = true;
            }
        },
        |_, _, &()| true,
    );
    changed
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::float_cmp, clippy::unwrap_used))]
mod tests {
    use super::*;

    #[test]
    fn presentation_refresh_and_flags_cover_fixed_vrr_direct_scanout_and_tearing() {
        assert_eq!(refresh_period_from_mhz(0), Duration::ZERO);
        assert_eq!(
            refresh_period_from_mhz(240_000),
            Duration::from_nanos(4_166_666)
        );
        assert_eq!(
            refresh_period_from_mhz(100_000),
            Duration::from_nanos(10_000_000)
        );

        assert_eq!(
            presentation_refresh(240_000, false),
            Refresh::Fixed(Duration::from_nanos(4_166_666))
        );
        assert_eq!(
            presentation_refresh(240_000, true),
            Refresh::Variable(Duration::from_nanos(4_166_666))
        );
        assert_eq!(presentation_refresh(0, false), Refresh::Unknown);

        let vsync_ds = presentation_flags(PresentationOutcome {
            vsync: true,
            hw_clock: true,
            hw_completion: true,
            zero_copy: true,
        });
        assert!(vsync_ds.contains(wp_presentation_feedback::Kind::Vsync));
        assert!(vsync_ds.contains(wp_presentation_feedback::Kind::HwClock));
        assert!(vsync_ds.contains(wp_presentation_feedback::Kind::HwCompletion));
        assert!(vsync_ds.contains(wp_presentation_feedback::Kind::ZeroCopy));

        let async_tearing = presentation_flags(PresentationOutcome {
            vsync: false,
            hw_clock: true,
            hw_completion: true,
            zero_copy: true,
        });
        assert!(!async_tearing.contains(wp_presentation_feedback::Kind::Vsync));
        assert!(async_tearing.contains(wp_presentation_feedback::Kind::ZeroCopy));
    }

    #[test]
    fn drm_event_monotonic_time_prefers_hw_monotonic_and_rejects_realtime() {
        let fallback = Duration::from_secs(42);
        let mono_meta = DrmEventMetadata {
            time: DrmEventTime::Monotonic(Duration::from_millis(12_345)),
            sequence: 7,
        };
        assert_eq!(
            drm_event_monotonic_time(Some(&mono_meta), fallback),
            (Duration::from_millis(12_345), true)
        );

        let rt_meta = DrmEventMetadata {
            time: DrmEventTime::Realtime(std::time::SystemTime::UNIX_EPOCH),
            sequence: 8,
        };
        assert_eq!(
            drm_event_monotonic_time(Some(&rt_meta), fallback),
            (fallback, false)
        );
        assert_eq!(drm_event_monotonic_time(None, fallback), (fallback, false));
    }

    #[test]
    fn content_type_vrr_and_shader_heuristics_complement_allowlist_and_respect_denylist() {
        let mut cfg = VrrConfig::default();
        cfg.deny_app_ids.push(String::from("denied-game"));

        // Unlisted app_id with ContentType::Game activates VRR in Games mode.
        assert!(is_fullscreen_vrr_eligible_with_content_type(
            &cfg,
            MonitorRole::Primary,
            Some("unknown-indie-title"),
            wp_content_type_v1::Type::Game,
        ));
        // Video/Photo content types do NOT force VRR in Games mode (protects WOLED from flicker).
        assert!(!is_fullscreen_vrr_eligible_with_content_type(
            &cfg,
            MonitorRole::Primary,
            Some("unknown-video-player"),
            wp_content_type_v1::Type::Video,
        ));
        assert!(!is_fullscreen_vrr_eligible_with_content_type(
            &cfg,
            MonitorRole::Primary,
            Some("darktable"),
            wp_content_type_v1::Type::Photo,
        ));
        // User denylist always wins even if ContentType::Game is advertised.
        assert!(!is_fullscreen_vrr_eligible_with_content_type(
            &cfg,
            MonitorRole::Primary,
            Some("denied-game"),
            wp_content_type_v1::Type::Game,
        ));
        // Secondary monitor never enables VRR regardless of content type.
        assert!(!is_fullscreen_vrr_eligible_with_content_type(
            &cfg,
            MonitorRole::Secondary,
            Some("steam_app_730"),
            wp_content_type_v1::Type::Game,
        ));
        // ContentType priority & shader bypass checks.
        assert_eq!(
            merge_content_type(
                wp_content_type_v1::Type::Photo,
                wp_content_type_v1::Type::Video
            ),
            wp_content_type_v1::Type::Video
        );
        assert_eq!(
            merge_content_type(
                wp_content_type_v1::Type::Video,
                wp_content_type_v1::Type::Game
            ),
            wp_content_type_v1::Type::Game
        );
        assert!(!content_type_bypasses_sharpening(
            wp_content_type_v1::Type::None
        ));
        assert!(content_type_bypasses_sharpening(
            wp_content_type_v1::Type::Photo
        ));
        assert!(content_type_bypasses_sharpening(
            wp_content_type_v1::Type::Video
        ));
        assert!(content_type_bypasses_sharpening(
            wp_content_type_v1::Type::Game
        ));
        assert!(content_type_is_media_or_game(
            wp_content_type_v1::Type::Video
        ));
    }

    #[test]
    fn alpha_multiplier_normalization_and_composition_clamp_accurately() {
        assert_eq!(normalized_alpha_multiplier(None), 1.0);
        assert_eq!(normalized_alpha_multiplier(Some(0)), 0.0);
        assert_eq!(normalized_alpha_multiplier(Some(u32::MAX)), 1.0);
        let half = normalized_alpha_multiplier(Some(u32::MAX / 2));
        assert!((half - 0.5).abs() < 1e-6);

        assert_eq!(effective_surface_alpha(1.0, Some(0)), 0.0);
        assert_eq!(effective_surface_alpha(f32::NAN, None), 1.0);
        let quarter = effective_surface_alpha(0.5, Some(u32::MAX / 2));
        assert!((quarter - 0.25).abs() < 1e-6);
    }

    #[test]
    fn tracked_fifo_barrier_signaling_isolates_active_outputs_and_unblocks_hidden_or_parked() {
        let topology = gwm_core::Topology::hardware_default();
        let (dp1, _) = topology.output_by_role(MonitorRole::Primary).unwrap();
        let (hdmi1, _) = topology.output_by_role(MonitorRole::Secondary).unwrap();

        // Same active output signals its own FIFO barriers.
        assert!(should_signal_tracked_barrier_on_output(
            Some(dp1),
            true,
            dp1
        ));
        assert!(should_signal_tracked_barrier_on_output(
            Some(hdmi1),
            true,
            hdmi1
        ));
        // A different active output MUST NOT prematurely signal this output's FIFO barriers!
        assert!(!should_signal_tracked_barrier_on_output(
            Some(dp1),
            true,
            hdmi1
        ));
        assert!(!should_signal_tracked_barrier_on_output(
            Some(hdmi1),
            true,
            dp1
        ));
        // Parked/inactive output or unmapped/minimized/occluded surface (`None`) still advances
        // so background FIFO clients never stall.
        assert!(should_signal_tracked_barrier_on_output(
            Some(dp1),
            false,
            hdmi1
        ));
        assert!(should_signal_tracked_barrier_on_output(None, false, dp1));
        assert!(should_signal_tracked_barrier_on_output(None, true, hdmi1));
    }
}
