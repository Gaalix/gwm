//! Pure unconstrained desktop pointer-motion coalescing for high-polling-rate mice (e.g. 8000 Hz).
//!
//! Accumulates sub-pixel `(dx, dy)` and unaccelerated `(dx_unaccel, dy_unaccel)` deltas with zero
//! lost motion while capping unconstrained desktop `wl_pointer.motion` dispatch frequency to
//! `<= 1000 Hz` (`1000 µs` interval). Locked FPS relative pointer motion (`PointerConstraint::Locked`)
//! bypasses this coalescer completely to preserve raw 8000 Hz precision.

/// Minimum interval in microseconds between unconstrained desktop pointer motion dispatches
/// (`1000 µs` = `1000 Hz` maximum).
///
/// Well below the `4167 µs` period of a 240 Hz display while preventing 8000 Hz HID mice from
/// flooding browsers, Electron apps, and `XWayland` with 8,000 hit-tests and Wayland frames/sec.
pub const DESKTOP_POINTER_COALESCE_INTERVAL_US: u64 = 1_000;

/// Accumulated lossless relative pointer motion ready for a single compositor dispatch.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct CoalescedRelativeMotion {
    /// Accumulated accelerated logical X delta.
    pub dx: f64,
    /// Accumulated accelerated logical Y delta.
    pub dy: f64,
    /// Accumulated unaccelerated X delta (forwarded to `zwp_relative_pointer_v1`).
    pub dx_unaccel: f64,
    /// Accumulated unaccelerated Y delta (forwarded to `zwp_relative_pointer_v1`).
    pub dy_unaccel: f64,
    /// Latest kernel monotonic event timestamp in microseconds (`utime`).
    pub utime_us: u64,
    /// Latest Wayland millisecond event timestamp (`time`).
    pub time_msec: u32,
}

impl CoalescedRelativeMotion {
    /// Returns `true` when both accelerated and unaccelerated deltas are exactly zero.
    #[must_use]
    pub fn is_zero(&self) -> bool {
        self.dx == 0.0 && self.dy == 0.0 && self.dx_unaccel == 0.0 && self.dy_unaccel == 0.0
    }
}

/// Coalesced absolute pointer motion holding the latest absolute coordinates and timestamps.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct CoalescedAbsoluteMotion {
    /// Latest transformed global logical X coordinate.
    pub x: f64,
    /// Latest transformed global logical Y coordinate.
    pub y: f64,
    /// Latest kernel monotonic event timestamp in microseconds (`utime`).
    pub utime_us: u64,
    /// Latest Wayland millisecond event timestamp (`time`).
    pub time_msec: u32,
}

/// Unified coalesced desktop pointer motion payload emitted by [`DesktopPointerCoalescer`].
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum CoalescedMotion {
    /// Losslessly summed relative pointer deltas (`PointerMotion`).
    Relative(CoalescedRelativeMotion),
    /// Latest absolute pointer position (`PointerMotionAbsolute`).
    Absolute(CoalescedAbsoluteMotion),
}

/// Decision returned by [`DesktopPointerCoalescer::push_relative`] and
/// [`DesktopPointerCoalescer::push_absolute`].
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum CoalesceAction {
    /// Dispatch this motion immediately (elapsed time since last dispatch `>= interval_us`).
    Dispatch(CoalescedMotion),
    /// Event was accumulated/buffered into pending state; schedule a one-shot flush timer after
    /// `flush_after_us` microseconds if one is not already armed.
    Deferred {
        /// Remaining microseconds until the coalescing window elapses (`>= 1`).
        flush_after_us: u64,
    },
    /// A pending motion of the opposite kind must be flushed first, while the new event is now
    /// buffered (or ready) as described by `next`.
    FlushThen {
        /// Previously buffered motion that must be dispatched immediately in chronological order.
        prior: CoalescedMotion,
        /// Follow-up action for the newly pushed event.
        next: FollowUpCoalesce,
    },
}

/// Follow-up action paired with [`CoalesceAction::FlushThen`].
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum FollowUpCoalesce {
    /// Dispatch the new motion immediately after `prior`.
    Dispatch(CoalescedMotion),
    /// Keep the new motion buffered and ensure a flush timer is armed for `flush_after_us`.
    Deferred {
        /// Remaining microseconds until the coalescing window elapses (`>= 1`).
        flush_after_us: u64,
    },
}

/// Zero-allocation, lossless unconstrained desktop pointer-motion coalescer.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct DesktopPointerCoalescer {
    interval_us: u64,
    last_dispatch_us: Option<u64>,
    pending: Option<CoalescedMotion>,
}

impl Default for DesktopPointerCoalescer {
    fn default() -> Self {
        Self::new(DESKTOP_POINTER_COALESCE_INTERVAL_US)
    }
}

impl DesktopPointerCoalescer {
    /// Creates a coalescer enforcing `interval_us` minimum spacing between unconstrained dispatches.
    ///
    /// Passing `0` disables throttling (every motion dispatches immediately).
    #[must_use]
    pub const fn new(interval_us: u64) -> Self {
        Self {
            interval_us,
            last_dispatch_us: None,
            pending: None,
        }
    }

    /// Returns the configured minimum dispatch interval in microseconds.
    #[must_use]
    pub const fn interval_us(&self) -> u64 {
        self.interval_us
    }

    /// Returns `true` if there is buffered motion waiting to be flushed.
    #[must_use]
    pub const fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Pushes a relative pointer motion event observed at monotonic timestamp `now_us`.
    ///
    /// - First motion after idle (or when `now_us - last_dispatch_us >= interval_us`) dispatches
    ///   immediately with `0 ms` added latency (including any previously buffered relative deltas).
    /// - Intermediate motions within `interval_us` losslessly accumulate `(dx, dy)` and
    ///   `(dx_unaccel, dy_unaccel)` and return [`CoalesceAction::Deferred`].
    #[allow(clippy::too_many_arguments)]
    pub fn push_relative(
        &mut self,
        now_us: u64,
        dx: f64,
        dy: f64,
        unaccel_x: f64,
        unaccel_y: f64,
        utime_us: u64,
        time_msec: u32,
    ) -> CoalesceAction {
        let incoming = CoalescedRelativeMotion {
            dx,
            dy,
            dx_unaccel: unaccel_x,
            dy_unaccel: unaccel_y,
            utime_us,
            time_msec,
        };

        let merged = match self.pending.take() {
            // If an absolute motion is buffered, flush it first to preserve exact ordering.
            Some(prior @ CoalescedMotion::Absolute(_)) => {
                self.last_dispatch_us = Some(now_us);
                if self.interval_us == 0 {
                    return CoalesceAction::FlushThen {
                        prior,
                        next: FollowUpCoalesce::Dispatch(CoalescedMotion::Relative(incoming)),
                    };
                }
                self.pending = Some(CoalescedMotion::Relative(incoming));
                return CoalesceAction::FlushThen {
                    prior,
                    next: FollowUpCoalesce::Deferred {
                        flush_after_us: self.interval_us,
                    },
                };
            }
            Some(CoalescedMotion::Relative(prev)) => CoalescedRelativeMotion {
                dx: prev.dx + incoming.dx,
                dy: prev.dy + incoming.dy,
                dx_unaccel: prev.dx_unaccel + incoming.dx_unaccel,
                dy_unaccel: prev.dy_unaccel + incoming.dy_unaccel,
                utime_us: incoming.utime_us,
                time_msec: incoming.time_msec,
            },
            None => incoming,
        };

        if let Some(remaining) = self.remaining_window_us(now_us) {
            self.pending = Some(CoalescedMotion::Relative(merged));
            CoalesceAction::Deferred {
                flush_after_us: remaining,
            }
        } else {
            self.last_dispatch_us = Some(now_us);
            CoalesceAction::Dispatch(CoalescedMotion::Relative(merged))
        }
    }

    /// Pushes an absolute pointer motion event observed at monotonic timestamp `now_us`.
    ///
    /// Consecutive deferred absolute events keep the latest `(x, y)` coordinate with zero lost
    /// final position.
    pub fn push_absolute(
        &mut self,
        now_us: u64,
        x: f64,
        y: f64,
        utime_us: u64,
        time_msec: u32,
    ) -> CoalesceAction {
        let incoming = CoalescedAbsoluteMotion {
            x,
            y,
            utime_us,
            time_msec,
        };

        // If a relative motion is buffered, flush it first so relative deltas are never dropped.
        if matches!(self.pending, Some(CoalescedMotion::Relative(_)))
            && let Some(prior) = self.pending.take()
        {
            self.last_dispatch_us = Some(now_us);
            if self.interval_us == 0 {
                return CoalesceAction::FlushThen {
                    prior,
                    next: FollowUpCoalesce::Dispatch(CoalescedMotion::Absolute(incoming)),
                };
            }
            self.pending = Some(CoalescedMotion::Absolute(incoming));
            return CoalesceAction::FlushThen {
                prior,
                next: FollowUpCoalesce::Deferred {
                    flush_after_us: self.interval_us,
                },
            };
        }

        if let Some(remaining) = self.remaining_window_us(now_us) {
            self.pending = Some(CoalescedMotion::Absolute(incoming));
            CoalesceAction::Deferred {
                flush_after_us: remaining,
            }
        } else {
            self.last_dispatch_us = Some(now_us);
            CoalesceAction::Dispatch(CoalescedMotion::Absolute(incoming))
        }
    }

    /// Flushes and returns any buffered motion immediately (for timer expiration, pointer button
    /// press/release, scroll axis, keyboard events, or entering a locked pointer constraint).
    pub fn flush(&mut self, now_us: u64) -> Option<CoalescedMotion> {
        let pending = self.pending.take()?;
        self.last_dispatch_us = Some(now_us);
        Some(pending)
    }

    /// Clears all buffered state and dispatch timing (used on VT switch pause/resume).
    pub const fn reset(&mut self) {
        self.last_dispatch_us = None;
        self.pending = None;
    }

    const fn remaining_window_us(&self, now_us: u64) -> Option<u64> {
        if self.interval_us == 0 {
            return None;
        }
        let Some(last) = self.last_dispatch_us else {
            return None;
        };
        let elapsed = now_us.saturating_sub(last);
        if elapsed >= self.interval_us {
            None
        } else {
            Some(self.interval_us - elapsed)
        }
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::float_cmp, clippy::unwrap_used, clippy::panic))]
mod tests {
    use super::*;

    #[test]
    fn coalesces_8khz_burst_into_1khz_with_zero_lost_motion() {
        let mut coalescer = DesktopPointerCoalescer::default();
        assert_eq!(
            coalescer.interval_us(),
            DESKTOP_POINTER_COALESCE_INTERVAL_US
        );
        assert!(!coalescer.has_pending());

        // Simulate 16 reports at 8000 Hz (125 us apart), each moving (+0.5, -0.25) logical px
        // and (+1.0, -0.5) unaccelerated px.
        let mut dispatched: Vec<CoalescedRelativeMotion> = Vec::new();
        for step in 0_u64..16 {
            let now_us = step * 125;
            let action = coalescer.push_relative(
                now_us,
                0.5,
                -0.25,
                1.0,
                -0.5,
                10_000 + now_us,
                u32::try_from((10_000 + now_us) / 1000).unwrap(),
            );
            match action {
                CoalesceAction::Dispatch(CoalescedMotion::Relative(m)) => dispatched.push(m),
                CoalesceAction::Deferred { flush_after_us } => {
                    assert!((1..=1_000).contains(&flush_after_us));
                }
                other => panic!("unexpected action: {other:?}"),
            }
        }

        // Report 0 (t=0) dispatches immediately; reports 1..7 defer; report 8 (t=1000) flushes 1..8;
        // reports 9..15 stay buffered until flush timer fires.
        assert_eq!(dispatched.len(), 2);
        assert_eq!(dispatched[0].dx, 0.5);
        assert_eq!(dispatched[0].dy, -0.25);
        assert_eq!(dispatched[1].dx, 4.0);
        assert_eq!(dispatched[1].dy, -2.0);
        assert_eq!(dispatched[1].dx_unaccel, 8.0);
        assert_eq!(dispatched[1].dy_unaccel, -4.0);
        assert_eq!(dispatched[1].utime_us, 11_000);
        assert!(coalescer.has_pending());

        // Flush timer fires at t=2000 us -> delivers remaining 7 reports losslessly.
        let Some(CoalescedMotion::Relative(tail)) = coalescer.flush(2_000) else {
            panic!("expected buffered tail relative motion");
        };
        assert_eq!(tail.dx, 3.5);
        assert_eq!(tail.dy, -1.75);
        assert_eq!(tail.dx_unaccel, 7.0);
        assert_eq!(tail.dy_unaccel, -3.5);
        assert!(!coalescer.has_pending());

        // Total distance across all 16 reports is bit-exact.
        let sum_x = dispatched.iter().map(|m| m.dx).sum::<f64>() + tail.dx;
        let sum_y = dispatched.iter().map(|m| m.dy).sum::<f64>() + tail.dy;
        let sum_unaccel_x = dispatched.iter().map(|m| m.dx_unaccel).sum::<f64>() + tail.dx_unaccel;
        let sum_unaccel_y = dispatched.iter().map(|m| m.dy_unaccel).sum::<f64>() + tail.dy_unaccel;
        assert_eq!(sum_x, 8.0);
        assert_eq!(sum_y, -4.0);
        assert_eq!(sum_unaccel_x, 16.0);
        assert_eq!(sum_unaccel_y, -8.0);
    }

    #[test]
    fn coalesces_absolute_motion_keeping_latest_position_and_preserving_relative_order() {
        let mut coalescer = DesktopPointerCoalescer::new(1_000);

        // First absolute event dispatches immediately.
        assert_eq!(
            coalescer.push_absolute(0, 100.0, 200.0, 100, 1),
            CoalesceAction::Dispatch(CoalescedMotion::Absolute(CoalescedAbsoluteMotion {
                x: 100.0,
                y: 200.0,
                utime_us: 100,
                time_msec: 1,
            }))
        );

        // Intermediate absolute events replace with the latest coordinate.
        assert_eq!(
            coalescer.push_absolute(200, 150.0, 210.0, 300, 1),
            CoalesceAction::Deferred {
                flush_after_us: 800,
            }
        );
        assert_eq!(
            coalescer.push_absolute(500, 300.0, 400.0, 600, 1),
            CoalesceAction::Deferred {
                flush_after_us: 500,
            }
        );

        // Switching from buffered absolute to relative flushes absolute first without losing either.
        let action = coalescer.push_relative(600, 5.0, -3.0, 5.0, -3.0, 700, 1);
        assert_eq!(
            action,
            CoalesceAction::FlushThen {
                prior: CoalescedMotion::Absolute(CoalescedAbsoluteMotion {
                    x: 300.0,
                    y: 400.0,
                    utime_us: 600,
                    time_msec: 1,
                }),
                next: FollowUpCoalesce::Deferred {
                    flush_after_us: 1_000,
                },
            }
        );

        assert_eq!(
            coalescer.flush(1_600),
            Some(CoalescedMotion::Relative(CoalescedRelativeMotion {
                dx: 5.0,
                dy: -3.0,
                dx_unaccel: 5.0,
                dy_unaccel: -3.0,
                utime_us: 700,
                time_msec: 1,
            }))
        );
    }

    #[test]
    fn zero_interval_dispatches_every_event_immediately_and_reset_clears_state() {
        let mut passthrough = DesktopPointerCoalescer::new(0);
        for step in 0_u64..4 {
            assert!(matches!(
                passthrough.push_relative(step * 125, 1.0, 0.0, 1.0, 0.0, step * 125, 0),
                CoalesceAction::Dispatch(CoalescedMotion::Relative(_))
            ));
        }
        assert!(!passthrough.has_pending());

        let mut coalescer = DesktopPointerCoalescer::default();
        let _ = coalescer.push_relative(0, 1.0, 0.0, 1.0, 0.0, 0, 0);
        let _ = coalescer.push_relative(125, 2.0, 0.0, 2.0, 0.0, 125, 0);
        assert!(coalescer.has_pending());
        coalescer.reset();
        assert!(!coalescer.has_pending());
        assert_eq!(coalescer.flush(200), None);
    }
}
