//! Lightweight compositor window animations (`Open`, `Minimize`, `Unminimize`, and
//! `Maximize`/`Snap`/`MoveOutput` geometry glides) driven directly by each output's native
//! `VBlank` cadence (`240 Hz` on `DP-1`, `100 Hz` on `HDMI-A-1`).
//!
//! Design invariants:
//! - **Buffer-size-agnostic geometry glides:** `Geometry` animations map the window's *live*
//!   committed outer rectangle (`actual_outer`) onto the interpolated `lerp(from_rect, to_rect, e)`
//!   rectangle every frame. Even while the client still has its pre-configure buffer attached for
//!   1–4 frames during maximize/unmaximize/snap, frame 0 is pixel-identical to `from_rect` and
//!   the transition stays 100% continuous when the resized buffer arrives — zero flash or jump.
//! - **Zero steady-state overhead:** when [`WindowAnimationManager::is_empty`] is `true`, no
//!   allocations, timers, or extra render wrappers run and Direct Scanout / occlusion culling
//!   operate completely untouched.
//! - **Never interferes with gaming or dragging:** interactive move/resize grabs and VRR/HDR
//!   fullscreen windows cancel animations immediately so input stays 1:1 and games hit Direct
//!   Scanout on frame 1.
//! - **Runtime kill switch:** `GWM_DISABLE_ANIMATIONS=1|true|yes` disables all window animations
//!   cleanly.

use std::time::{Duration, Instant};

use gwm_core::{LogicalRect, OutputId, WindowId};
use slotmap::SecondaryMap;

/// Duration of the window open fade + subtle scale-in animation (`160 ms`).
const OPEN_DURATION: Duration = Duration::from_millis(160);
/// Duration of the window minimize fade + downward slide animation (`150 ms`).
const MINIMIZE_DURATION: Duration = Duration::from_millis(150);
/// Duration of the window unminimize / restore fade + upward slide animation (`160 ms`).
const UNMINIMIZE_DURATION: Duration = Duration::from_millis(160);
/// Duration of maximize / unmaximize / snap / output-move geometry transitions (`180 ms`).
const GEOMETRY_DURATION: Duration = Duration::from_millis(180);

/// Initial scale factor for window open pop-in (`94% -> 100%`).
const OPEN_START_SCALE: f64 = 0.94;
/// Initial downward logical pixel offset for window open (`+14 px -> 0 px`).
const OPEN_START_OFFSET_Y: f64 = 14.0;
/// Target scale factor for window minimize (`100% -> 92%`).
const MINIMIZE_END_SCALE: f64 = 0.92;
/// Target downward logical pixel offset for window minimize (`0 px -> +24 px`).
const MINIMIZE_END_OFFSET_Y: f64 = 24.0;

/// Pivot anchor used when scaling an animated window's render elements.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum ScaleAnchor {
    /// Scale symmetrically around the window's outer center (`Open`, `Minimize`, `Unminimize`).
    Center,
    /// Scale from the window's top-left outer corner (`Geometry` glides mapping `actual -> desired`).
    TopLeft,
}

/// Kind of active compositor window animation.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum AnimationKind {
    Open,
    Minimize {
        /// Exact pre-minimize global outer rectangle captured before `Space::unmap_elem`.
        origin_rect: LogicalRect,
    },
    Unminimize,
    Geometry {
        from_rect: LogicalRect,
        to_rect: LogicalRect,
    },
}

/// Evaluated per-frame visual transform applied to a window's render elements while animating.
#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) struct WindowVisualTransform {
    /// Pivot point for `(scale_x, scale_y)`.
    pub(crate) anchor: ScaleAnchor,
    /// Horizontal logical-pixel translation applied to the window geometry.
    pub(crate) offset_x: f64,
    /// Vertical logical-pixel translation applied to the window geometry.
    pub(crate) offset_y: f64,
    /// Horizontal scale factor anchored around `anchor`.
    pub(crate) scale_x: f64,
    /// Vertical scale factor anchored around `anchor`.
    pub(crate) scale_y: f64,
    /// Opacity multiplier in `[0.0, 1.0]`.
    pub(crate) alpha: f32,
}

#[derive(Copy, Clone, Debug)]
struct ActiveWindowAnimation {
    output_id: OutputId,
    kind: AnimationKind,
    started_at: Instant,
    duration: Duration,
}

/// Cubic ease-out curve (`1 - (1 - t)^3`), matching GNOME Mutter's instant-response deceleration.
#[must_use]
pub(crate) fn ease_out_cubic(t: f64) -> f64 {
    let clamped = t.clamp(0.0, 1.0);
    let inv = 1.0 - clamped;
    1.0 - inv * inv * inv
}

/// Evaluates `kind` at normalized progress `raw_t` (`0.0..=1.0`) for a window whose live rendered
/// global outer rectangle (matching its currently committed buffer size) is `actual_outer`.
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn evaluate_animation(
    kind: AnimationKind,
    raw_t: f64,
    actual_outer: LogicalRect,
) -> WindowVisualTransform {
    match kind {
        AnimationKind::Open => {
            let e = ease_out_cubic(raw_t);
            let scale = OPEN_START_SCALE + (1.0 - OPEN_START_SCALE) * e;
            let offset_y = OPEN_START_OFFSET_Y * (1.0 - e);
            WindowVisualTransform {
                anchor: ScaleAnchor::Center,
                offset_x: 0.0,
                offset_y,
                scale_x: scale,
                scale_y: scale,
                alpha: e.clamp(0.0, 1.0) as f32,
            }
        }
        AnimationKind::Minimize { .. } => {
            // Use ease-out so minimize begins gliding smoothly on frame 0 with zero hesitation.
            let e = ease_out_cubic(raw_t);
            let scale = 1.0 + (MINIMIZE_END_SCALE - 1.0) * e;
            let offset_y = MINIMIZE_END_OFFSET_Y * e;
            WindowVisualTransform {
                anchor: ScaleAnchor::Center,
                offset_x: 0.0,
                offset_y,
                scale_x: scale,
                scale_y: scale,
                alpha: (1.0 - e).clamp(0.0, 1.0) as f32,
            }
        }
        AnimationKind::Unminimize => {
            let e = ease_out_cubic(raw_t);
            let scale = MINIMIZE_END_SCALE + (1.0 - MINIMIZE_END_SCALE) * e;
            let offset_y = MINIMIZE_END_OFFSET_Y * (1.0 - e);
            WindowVisualTransform {
                anchor: ScaleAnchor::Center,
                offset_x: 0.0,
                offset_y,
                scale_x: scale,
                scale_y: scale,
                alpha: e.clamp(0.0, 1.0) as f32,
            }
        }
        AnimationKind::Geometry { from_rect, to_rect } => {
            let e = ease_out_cubic(raw_t);
            let inv = 1.0 - e;

            let desired_x = f64::from(from_rect.x) * inv + f64::from(to_rect.x) * e;
            let desired_y = f64::from(from_rect.y) * inv + f64::from(to_rect.y) * e;
            let desired_w = f64::from(from_rect.w.max(1)) * inv + f64::from(to_rect.w.max(1)) * e;
            let desired_h = f64::from(from_rect.h.max(1)) * inv + f64::from(to_rect.h.max(1)) * e;

            // Map `actual_outer` (whatever buffer size the client currently has committed!) onto
            // `desired` cleanly from its top-left corner so old->new buffer transitions mid-glide
            // never flash, overshoot, or jump position.
            let actual_w = f64::from(actual_outer.w.max(1));
            let actual_h = f64::from(actual_outer.h.max(1));
            let scale_x = (desired_w / actual_w).clamp(0.15, 6.0);
            let scale_y = (desired_h / actual_h).clamp(0.15, 6.0);
            let offset_x = desired_x - f64::from(actual_outer.x);
            let offset_y = desired_y - f64::from(actual_outer.y);

            WindowVisualTransform {
                anchor: ScaleAnchor::TopLeft,
                offset_x,
                offset_y,
                scale_x,
                scale_y,
                alpha: 1.0,
            }
        }
    }
}

/// Manages active compositor-side window animations per [`WindowId`].
pub(crate) struct WindowAnimationManager {
    entries: SecondaryMap<WindowId, ActiveWindowAnimation>,
    enabled: bool,
}

impl Default for WindowAnimationManager {
    fn default() -> Self {
        Self::new_from_env()
    }
}

impl WindowAnimationManager {
    /// Creates an animation manager enabled by default unless `GWM_DISABLE_ANIMATIONS=1|true|yes`.
    #[must_use]
    pub(crate) fn new_from_env() -> Self {
        let disabled = std::env::var("GWM_DISABLE_ANIMATIONS")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
        Self {
            entries: SecondaryMap::new(),
            enabled: !disabled,
        }
    }

    /// Returns `true` when no window animations are currently running (O(1) idle fast path).
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns `true` if `window_id` currently has an active animation.
    #[must_use]
    pub(crate) fn is_animating(&self, window_id: WindowId) -> bool {
        self.entries.contains_key(window_id)
    }

    /// Returns the captured pre-minimize global outer rectangle if `window_id` is currently
    /// running a minimize fade-out animation (so it renders from its exact pre-minimize location
    /// even after `Space::unmap_elem`).
    #[must_use]
    pub(crate) fn minimizing_origin_rect(&self, window_id: WindowId) -> Option<LogicalRect> {
        match self.entries.get(window_id)?.kind {
            AnimationKind::Minimize { origin_rect } => Some(origin_rect),
            _ => None,
        }
    }

    /// Returns `true` when at least one active animation targets `output_id`.
    #[must_use]
    pub(crate) fn has_active_on_output(&self, output_id: OutputId) -> bool {
        self.entries
            .values()
            .any(|entry| entry.output_id == output_id)
    }

    /// Starts a smooth open fade + scale-in animation for a newly mapped window.
    pub(crate) fn start_open(&mut self, window_id: WindowId, output_id: OutputId, now: Instant) {
        if !self.enabled {
            return;
        }
        self.entries.insert(
            window_id,
            ActiveWindowAnimation {
                output_id,
                kind: AnimationKind::Open,
                started_at: now,
                duration: OPEN_DURATION,
            },
        );
    }

    /// Starts a smooth minimize fade + downward slide animation from the exact pre-minimize `origin_rect`.
    pub(crate) fn start_minimize(
        &mut self,
        window_id: WindowId,
        output_id: OutputId,
        origin_rect: LogicalRect,
        now: Instant,
    ) {
        if !self.enabled {
            return;
        }
        self.entries.insert(
            window_id,
            ActiveWindowAnimation {
                output_id,
                kind: AnimationKind::Minimize { origin_rect },
                started_at: now,
                duration: MINIMIZE_DURATION,
            },
        );
    }

    /// Starts a smooth unminimize / restore fade + upward slide animation.
    pub(crate) fn start_unminimize(
        &mut self,
        window_id: WindowId,
        output_id: OutputId,
        now: Instant,
    ) {
        if !self.enabled {
            return;
        }
        self.entries.insert(
            window_id,
            ActiveWindowAnimation {
                output_id,
                kind: AnimationKind::Unminimize,
                started_at: now,
                duration: UNMINIMIZE_DURATION,
            },
        );
    }

    /// Starts a smooth maximize / unmaximize / snap / output-move geometry glide from `from_rect`
    /// to `to_rect` (no-op when disabled or rects are identical).
    ///
    /// If `window_id` is already mid-glide (e.g. rapid double-toggle), chains seamlessly from its
    /// current visually interpolated rectangle instead of snapping back to an old endpoint.
    #[allow(clippy::cast_possible_truncation)]
    pub(crate) fn start_geometry(
        &mut self,
        window_id: WindowId,
        output_id: OutputId,
        from_rect: LogicalRect,
        to_rect: LogicalRect,
        now: Instant,
    ) {
        if !self.enabled || from_rect == to_rect {
            return;
        }
        let effective_from = if let Some(existing) = self.entries.get(window_id)
            && let AnimationKind::Geometry {
                from_rect: prev_from,
                to_rect: prev_to,
            } = existing.kind
        {
            let elapsed = now.saturating_duration_since(existing.started_at);
            if elapsed < existing.duration {
                let raw_t = elapsed.as_secs_f64() / existing.duration.as_secs_f64().max(1e-6);
                let e = ease_out_cubic(raw_t);
                let inv = 1.0 - e;
                LogicalRect::new(
                    (f64::from(prev_from.x) * inv + f64::from(prev_to.x) * e).round() as i32,
                    (f64::from(prev_from.y) * inv + f64::from(prev_to.y) * e).round() as i32,
                    (f64::from(prev_from.w.max(1)) * inv + f64::from(prev_to.w.max(1)) * e)
                        .round()
                        .max(1.0) as i32,
                    (f64::from(prev_from.h.max(1)) * inv + f64::from(prev_to.h.max(1)) * e)
                        .round()
                        .max(1.0) as i32,
                )
            } else {
                from_rect
            }
        } else {
            from_rect
        };
        if effective_from == to_rect {
            self.entries.remove(window_id);
            return;
        }
        self.entries.insert(
            window_id,
            ActiveWindowAnimation {
                output_id,
                kind: AnimationKind::Geometry {
                    from_rect: effective_from,
                    to_rect,
                },
                started_at: now,
                duration: GEOMETRY_DURATION,
            },
        );
    }

    /// Cancels any active animation on `window_id` immediately (used on unmap, interactive drag
    /// or resize start, and entering VRR/HDR fullscreen).
    pub(crate) fn cancel(&mut self, window_id: WindowId) {
        self.entries.remove(window_id);
    }

    /// Prunes all animations whose duration has elapsed at `now`.
    ///
    /// Returns `true` if at least one animation completed on this tick (so callers can refresh
    /// occlusion / `xdg_toplevel::State::Suspended` immediately).
    pub(crate) fn tick(&mut self, now: Instant) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        let before = self.entries.len();
        self.entries
            .retain(|_, entry| now.saturating_duration_since(entry.started_at) < entry.duration);
        self.entries.len() != before
    }

    /// Evaluates the active visual transform for `window_id` at `now`, returning `None` ONLY when
    /// no animation is running or its duration has elapsed (never drops frame 0 of `Minimize`).
    #[must_use]
    pub(crate) fn transform_for(
        &self,
        window_id: WindowId,
        actual_outer: LogicalRect,
        now: Instant,
    ) -> Option<WindowVisualTransform> {
        let entry = self.entries.get(window_id)?;
        let elapsed = now.saturating_duration_since(entry.started_at);
        if elapsed >= entry.duration {
            return None;
        }
        let raw_t = elapsed.as_secs_f64() / entry.duration.as_secs_f64().max(1e-6);
        Some(evaluate_animation(entry.kind, raw_t, actual_outer))
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::float_cmp, clippy::unwrap_used))]
mod tests {
    use super::*;

    #[test]
    fn easing_curve_hits_exact_endpoints_and_starts_responsively() {
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert!(ease_out_cubic(0.1) > 0.25);
        assert!(ease_out_cubic(0.5) > 0.8);
    }

    #[test]
    fn open_and_minimize_transforms_preserve_frame_zero_and_interpolate_smoothly() {
        let rect = LogicalRect::new(100, 100, 1000, 700);
        let open_start = evaluate_animation(AnimationKind::Open, 0.0, rect);
        assert_eq!(open_start.anchor, ScaleAnchor::Center);
        assert_eq!(open_start.alpha, 0.0);
        assert!((open_start.scale_x - OPEN_START_SCALE).abs() < 1e-6);
        assert!((open_start.offset_y - OPEN_START_OFFSET_Y).abs() < 1e-6);

        let min_start =
            evaluate_animation(AnimationKind::Minimize { origin_rect: rect }, 0.0, rect);
        assert_eq!(min_start.alpha, 1.0);
        assert_eq!(min_start.scale_x, 1.0);
        assert_eq!(min_start.offset_y, 0.0);

        let min_end = evaluate_animation(AnimationKind::Minimize { origin_rect: rect }, 1.0, rect);
        assert_eq!(min_end.alpha, 0.0);
        assert!((min_end.scale_x - MINIMIZE_END_SCALE).abs() < 1e-6);
        assert!((min_end.offset_y - MINIMIZE_END_OFFSET_Y).abs() < 1e-6);
    }

    #[test]
    fn unmaximize_geometry_glide_has_zero_flash_before_and_after_client_buffer_resize() {
        let from_max = LogicalRect::new(0, 0, 2560, 1440);
        let to_float = LogicalRect::new(680, 320, 1200, 800);
        let kind = AnimationKind::Geometry {
            from_rect: from_max,
            to_rect: to_float,
        };

        // Frame 0: Space moved origin to (680, 320), but client STILL has old 2560x1440 buffer!
        let actual_before_resize = LogicalRect::new(680, 320, 2560, 1440);
        let tf0 = evaluate_animation(kind, 0.0, actual_before_resize);
        assert_eq!(tf0.anchor, ScaleAnchor::TopLeft);
        assert!((tf0.scale_x - 1.0).abs() < 1e-6);
        assert!((tf0.scale_y - 1.0).abs() < 1e-6);
        assert!((f64::from(actual_before_resize.x) + tf0.offset_x - 0.0).abs() < 1e-6);
        assert!((f64::from(actual_before_resize.y) + tf0.offset_y - 0.0).abs() < 1e-6);

        // Mid-glide (t = 0.25): compare rendered rect right before vs right after client commits
        // the new 1200x800 buffer — both must land on the EXACT same rendered rectangle!
        let tf_old_buf = evaluate_animation(kind, 0.25, actual_before_resize);
        let tf_new_buf = evaluate_animation(kind, 0.25, to_float);
        let old_box = (
            f64::from(actual_before_resize.x) + tf_old_buf.offset_x,
            f64::from(actual_before_resize.w) * tf_old_buf.scale_x,
            f64::from(actual_before_resize.h) * tf_old_buf.scale_y,
        );
        let new_box = (
            f64::from(to_float.x) + tf_new_buf.offset_x,
            f64::from(to_float.w) * tf_new_buf.scale_x,
            f64::from(to_float.h) * tf_new_buf.scale_y,
        );
        assert!((old_box.0 - new_box.0).abs() < 1e-4);
        assert!((old_box.1 - new_box.1).abs() < 1e-4);
        assert!((old_box.2 - new_box.2).abs() < 1e-4);

        // End of glide (t = 1.0) with resized buffer: exact 1:1 identity at `to_float`.
        let tf_end = evaluate_animation(kind, 1.0, to_float);
        assert!((tf_end.scale_x - 1.0).abs() < 1e-6);
        assert!((tf_end.scale_y - 1.0).abs() < 1e-6);
        assert!(tf_end.offset_x.abs() < 1e-6);
        assert!(tf_end.offset_y.abs() < 1e-6);
    }
}
