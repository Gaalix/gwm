//! Pure drag-snap edge detection and Ubuntu 26.10-style top-center Snap Layouts pill geometry.
//!
//! Single source of truth shared between compositor pointer hit-testing (`crates/gwm`) and
//! Quickshell overlay rendering (`configs/quickshell/overlays/SnapOverlay.qml`).
//! Every function here is zero-allocation and 100% deterministic.

use serde::{Deserialize, Serialize};

use crate::geometry::{LogicalPoint, LogicalRect, SnapPreset, snap_rect};
use crate::topology::OutputRecord;

/// Vertical margin from the top of `usable_bounds` to the top edge of the Snap Layouts pill.
pub const SNAP_PILL_TOP_MARGIN: i32 = 12;
/// Inner padding on all four sides of the Snap Layouts pill container.
pub const SNAP_PILL_PADDING: i32 = 12;
/// Horizontal gap between adjacent layout icons inside the Snap Layouts pill.
pub const SNAP_PILL_LAYOUT_GAP: i32 = 10;
/// Width of each layout icon slot inside the Snap Layouts pill.
pub const SNAP_PILL_LAYOUT_WIDTH: i32 = 64;
/// Height of each layout icon slot inside the Snap Layouts pill.
pub const SNAP_PILL_LAYOUT_HEIGHT: i32 = 44;
/// Inner gap between adjacent cells inside multi-cell layout icons (halves & 2×2 quarters).
pub const SNAP_PILL_CELL_GAP: i32 = 3;
/// Number of layout icons side-by-side inside the Snap Layouts pill:
/// `[Top/Bottom Halves] [Left/Right Halves] [2×2 Quarters] [Maximize]`.
pub const SNAP_PILL_LAYOUT_COUNT: i32 = 4;
/// Canonical total width of the Snap Layouts pill (`2*12 + 4*64 + 3*10 = 310px`).
pub const SNAP_PILL_WIDTH: i32 = 2 * SNAP_PILL_PADDING
    + SNAP_PILL_LAYOUT_COUNT * SNAP_PILL_LAYOUT_WIDTH
    + (SNAP_PILL_LAYOUT_COUNT - 1) * SNAP_PILL_LAYOUT_GAP;
/// Canonical total height of the Snap Layouts pill (`2*12 + 44 = 68px`).
pub const SNAP_PILL_HEIGHT: i32 = 2 * SNAP_PILL_PADDING + SNAP_PILL_LAYOUT_HEIGHT;
/// Vertical depth below `usable_bounds.y` of the top-center band that opens the pill.
pub const SNAP_PILL_TRIGGER_HEIGHT: i32 = 28;
/// Horizontal expansion on each side of `pill_rect` for the top-center trigger band.
pub const SNAP_PILL_TRIGGER_PAD_X: i32 = 40;
/// Left/right/bottom padding around `pill_rect` that keeps the pill open while hovered.
pub const SNAP_PILL_HOVER_PAD: i32 = 24;
/// Distance from left/right/top edges of `usable_bounds` that triggers edge snapping.
pub const SNAP_EDGE_THRESHOLD: i32 = 18;
/// Corner height at the top/bottom of left and right screen edges mapping to quarter snapping.
pub const SNAP_CORNER_HEIGHT: i32 = 120;

/// Target drop zone produced by live edge snapping or top-center Snap Layouts pill hover.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapDropZone {
    /// Left 50% vertical half.
    #[serde(alias = "left-half", alias = "half_left", alias = "half-left")]
    LeftHalf,
    /// Right 50% vertical half.
    #[serde(alias = "right-half", alias = "half_right", alias = "half-right")]
    RightHalf,
    /// Top 50% horizontal half.
    #[serde(alias = "top-half")]
    TopHalf,
    /// Bottom 50% horizontal half.
    #[serde(alias = "bottom-half")]
    BottomHalf,
    /// Top-left 2×2 quarter.
    #[serde(alias = "top-left")]
    TopLeft,
    /// Top-right 2×2 quarter.
    #[serde(alias = "top-right")]
    TopRight,
    /// Bottom-left 2×2 quarter.
    #[serde(alias = "bottom-left")]
    BottomLeft,
    /// Bottom-right 2×2 quarter.
    #[serde(alias = "bottom-right")]
    BottomRight,
    /// Full usable work-area maximize.
    Maximize,
}

impl SnapDropZone {
    /// Converts this drop zone into its corresponding [`SnapPreset`].
    #[must_use]
    pub const fn to_snap_preset(self) -> SnapPreset {
        match self {
            Self::LeftHalf => SnapPreset::HalfLeft,
            Self::RightHalf => SnapPreset::HalfRight,
            Self::TopHalf => SnapPreset::TopHalf,
            Self::BottomHalf => SnapPreset::BottomHalf,
            Self::TopLeft => SnapPreset::TopLeft,
            Self::TopRight => SnapPreset::TopRight,
            Self::BottomLeft => SnapPreset::BottomLeft,
            Self::BottomRight => SnapPreset::BottomRight,
            Self::Maximize => SnapPreset::Maximize,
        }
    }
}

/// Pure result of evaluating a pointer position during an interactive window drag.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct DragSnapEvaluation {
    /// `true` when the top-center Snap Layouts pill should be displayed.
    pub pill_visible: bool,
    /// Active snap drop zone (either from a hovered pill cell or a screen edge), if any.
    pub hovered_zone: Option<SnapDropZone>,
    /// Preview rectangle for [`Self::hovered_zone`] in the same coordinate space as `usable`.
    pub preview_rect: Option<LogicalRect>,
    /// Bounding rectangle of the top-center Snap Layouts pill in the same coordinate space as `usable`.
    pub pill_rect: LogicalRect,
}

/// Computes the canonical bounding rectangle of the top-center Snap Layouts pill inside `usable`.
#[must_use]
pub const fn snap_pill_rect(usable: LogicalRect) -> LogicalRect {
    let x = usable
        .x
        .saturating_add(usable.w.saturating_sub(SNAP_PILL_WIDTH) / 2);
    let y = usable.y.saturating_add(SNAP_PILL_TOP_MARGIN);
    LogicalRect::new(x, y, SNAP_PILL_WIDTH, SNAP_PILL_HEIGHT)
}

/// Converts an output's global `usable_bounds` into output-local coordinates relative to
/// `output.spec.logical_bounds.(x, y)`.
///
/// For example, on `HDMI-A-1` (`logical_bounds = (2560, 180, 1920, 1080)`, `usable_bounds =
/// (2560, 216, 1920, 1044)` with a 36px top bar), this returns `(0, 36, 1920, 1044)` — matching
/// Quickshell's full-output `PanelWindow` (`ExclusionMode.Ignore`) coordinate space 1:1.
#[must_use]
pub const fn output_local_usable_bounds(output: &OutputRecord) -> LogicalRect {
    LogicalRect::new(
        output
            .usable_bounds
            .x
            .saturating_sub(output.spec.logical_bounds.x),
        output
            .usable_bounds
            .y
            .saturating_sub(output.spec.logical_bounds.y),
        output.usable_bounds.w,
        output.usable_bounds.h,
    )
}

/// Evaluates drag-snap state directly from a global pointer position and target [`OutputRecord`],
/// returning output-local `pill_rect` and `preview_rect` coordinates ready for IPC and Quickshell.
#[must_use]
pub fn evaluate_drag_snap_on_output(
    cursor_global: LogicalPoint,
    output: &OutputRecord,
    pill_was_visible: bool,
) -> DragSnapEvaluation {
    let cursor_local = LogicalPoint::new(
        cursor_global.x - f64::from(output.spec.logical_bounds.x),
        cursor_global.y - f64::from(output.spec.logical_bounds.y),
    );
    let usable_local = output_local_usable_bounds(output);
    evaluate_drag_snap(cursor_local, usable_local, pill_was_visible)
}

/// Pure, zero-allocation evaluator for live edge snapping and the top-center Snap Layouts pill.
///
/// Expects `cursor_local` and `usable` in the same coordinate space (canonically output-local
/// logical coordinates where `(0, 0)` is the output's top-left corner and `usable.y` is any
/// top-bar exclusive zone height).
///
/// - **Top-center pill trigger:** cursor inside `[pill.x - 40, pill.right() + 40]` and top `28px`
///   of `usable` (including any top-bar area above `usable.y` down to `min(0, usable.y)`) opens
///   the pill (`pill_visible = true`).
/// - **Pill hover retention:** once open, the pill stays open while cursor remains inside
///   `pill_rect` padded by `24px` on left/right/bottom (and up to `min(0, usable.y)`) or inside
///   the trigger band, closing immediately upon exit.
/// - **Pill cell hit-testing:** when `pill_visible` is `true`, hovering any of the 4 layout
///   slots selects the corresponding [`SnapDropZone`] (`TopHalf`/`BottomHalf`,
///   `LeftHalf`/`RightHalf`, `TopLeft`/`TopRight`/`BottomLeft`/`BottomRight`, or `Maximize`).
/// - **Edge snapping (when `!pill_visible`):**
///   - Left edge (`x <= usable.x + 18`): top/bottom `120px` corners -> `TopLeft`/`BottomLeft`,
///     middle -> `LeftHalf`.
///   - Right edge (`x >= usable.right() - 18`): top/bottom `120px` corners ->
///     `TopRight`/`BottomRight`, middle -> `RightHalf`.
///   - Top edge outside the center pill trigger band (`y <= usable.y + 18`) -> `Maximize`.
#[must_use]
pub fn evaluate_drag_snap(
    cursor_local: LogicalPoint,
    usable: LogicalRect,
    pill_was_visible: bool,
) -> DragSnapEvaluation {
    let pill_rect = snap_pill_rect(usable);
    if !usable.size().is_valid() {
        return DragSnapEvaluation {
            pill_visible: false,
            hovered_zone: None,
            preview_rect: None,
            pill_rect,
        };
    }

    let top_min_y = f64::from(usable.y.min(0));
    let in_trigger_band = cursor_local.x
        >= f64::from(pill_rect.x.saturating_sub(SNAP_PILL_TRIGGER_PAD_X))
        && cursor_local.x <= f64::from(pill_rect.right().saturating_add(SNAP_PILL_TRIGGER_PAD_X))
        && cursor_local.y >= top_min_y
        && cursor_local.y <= f64::from(usable.y.saturating_add(SNAP_PILL_TRIGGER_HEIGHT));

    let in_hover_box = cursor_local.x >= f64::from(pill_rect.x.saturating_sub(SNAP_PILL_HOVER_PAD))
        && cursor_local.x <= f64::from(pill_rect.right().saturating_add(SNAP_PILL_HOVER_PAD))
        && cursor_local.y >= top_min_y
        && cursor_local.y <= f64::from(pill_rect.bottom().saturating_add(SNAP_PILL_HOVER_PAD));

    let pill_visible = if pill_was_visible {
        in_hover_box || in_trigger_band
    } else {
        in_trigger_band
    };

    let hovered_zone = if pill_visible {
        hit_test_pill(cursor_local, pill_rect)
    } else {
        hit_test_edges(cursor_local, usable, top_min_y)
    };

    let preview_rect = hovered_zone.map(|zone| snap_rect(usable, zone.to_snap_preset(), 0));

    DragSnapEvaluation {
        pill_visible,
        hovered_zone,
        preview_rect,
        pill_rect,
    }
}

/// Hit-tests `cursor` against the 4 layout icon slots inside `pill_rect`.
fn hit_test_pill(cursor: LogicalPoint, pill_rect: LogicalRect) -> Option<SnapDropZone> {
    let slot_top_px = pill_rect.y.saturating_add(SNAP_PILL_PADDING);
    let slot_top = f64::from(slot_top_px);
    let slot_bottom = f64::from(slot_top_px.saturating_add(SNAP_PILL_LAYOUT_HEIGHT));

    if cursor.y < slot_top || cursor.y >= slot_bottom {
        return None;
    }

    let stride = SNAP_PILL_LAYOUT_WIDTH + SNAP_PILL_LAYOUT_GAP;
    let half_w = f64::from(SNAP_PILL_LAYOUT_WIDTH) * 0.5;
    let half_h = f64::from(SNAP_PILL_LAYOUT_HEIGHT) * 0.5;

    for slot_idx in 0..SNAP_PILL_LAYOUT_COUNT {
        let slot_left_px = pill_rect
            .x
            .saturating_add(SNAP_PILL_PADDING)
            .saturating_add(slot_idx * stride);
        let slot_left = f64::from(slot_left_px);
        let slot_right = f64::from(slot_left_px.saturating_add(SNAP_PILL_LAYOUT_WIDTH));

        if cursor.x >= slot_left && cursor.x < slot_right {
            let is_left = cursor.x < slot_left + half_w;
            let is_top = cursor.y < slot_top + half_h;
            return match slot_idx {
                0 => Some(if is_top {
                    SnapDropZone::TopHalf
                } else {
                    SnapDropZone::BottomHalf
                }),
                1 => Some(if is_left {
                    SnapDropZone::LeftHalf
                } else {
                    SnapDropZone::RightHalf
                }),
                2 => Some(match (is_left, is_top) {
                    (true, true) => SnapDropZone::TopLeft,
                    (false, true) => SnapDropZone::TopRight,
                    (true, false) => SnapDropZone::BottomLeft,
                    (false, false) => SnapDropZone::BottomRight,
                }),
                3 => Some(SnapDropZone::Maximize),
                _ => None,
            };
        }
    }

    None
}

/// Hit-tests `cursor` against the left, right, and top screen edges when the pill is closed.
fn hit_test_edges(
    cursor: LogicalPoint,
    usable: LogicalRect,
    top_min_y: f64,
) -> Option<SnapDropZone> {
    let min_x = f64::from(usable.x.min(0));
    let max_x = f64::from(usable.right());
    let max_y = f64::from(usable.bottom());

    if cursor.x < min_x || cursor.x > max_x || cursor.y < top_min_y || cursor.y > max_y {
        return None;
    }

    let left_limit = f64::from(usable.x.saturating_add(SNAP_EDGE_THRESHOLD));
    let right_limit = f64::from(usable.right().saturating_sub(SNAP_EDGE_THRESHOLD));
    let top_edge_limit = f64::from(usable.y.saturating_add(SNAP_EDGE_THRESHOLD));
    let top_corner_limit = f64::from(usable.y.saturating_add(SNAP_CORNER_HEIGHT));
    let bottom_corner_limit = f64::from(usable.bottom().saturating_sub(SNAP_CORNER_HEIGHT));

    if cursor.x <= left_limit {
        if cursor.y <= top_corner_limit {
            return Some(SnapDropZone::TopLeft);
        }
        if cursor.y >= bottom_corner_limit {
            return Some(SnapDropZone::BottomLeft);
        }
        return Some(SnapDropZone::LeftHalf);
    }

    if cursor.x >= right_limit {
        if cursor.y <= top_corner_limit {
            return Some(SnapDropZone::TopRight);
        }
        if cursor.y >= bottom_corner_limit {
            return Some(SnapDropZone::BottomRight);
        }
        return Some(SnapDropZone::RightHalf);
    }

    if cursor.y <= top_edge_limit {
        return Some(SnapDropZone::Maximize);
    }

    None
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
mod tests {
    use super::*;
    use crate::ids::MonitorRole;
    use crate::topology::Topology;

    #[test]
    fn pill_dimensions_and_centering_match_canonical_constants() {
        assert_eq!(SNAP_PILL_WIDTH, 310);
        assert_eq!(SNAP_PILL_HEIGHT, 68);

        let dp = LogicalRect::new(0, 0, 2560, 1440);
        assert_eq!(snap_pill_rect(dp), LogicalRect::new(1125, 12, 310, 68));

        let hdmi_with_bar = LogicalRect::new(0, 36, 1920, 1044);
        assert_eq!(
            snap_pill_rect(hdmi_with_bar),
            LogicalRect::new(805, 48, 310, 68)
        );
    }

    #[test]
    fn pill_opens_in_top_center_trigger_band_and_stays_open_within_hover_box() {
        let dp = LogicalRect::new(0, 0, 2560, 1440);
        let pill = snap_pill_rect(dp);

        // Center of screen: pill stays closed and no zone hovered.
        let idle = evaluate_drag_snap(LogicalPoint::new(1280.0, 720.0), dp, false);
        assert!(!idle.pill_visible);
        assert_eq!(idle.hovered_zone, None);
        assert_eq!(idle.preview_rect, None);
        assert_eq!(idle.pill_rect, pill);

        // Entering the top 28px trigger wing (pill.x - 35) opens the pill.
        let opened = evaluate_drag_snap(LogicalPoint::new(f64::from(pill.x - 35), 10.0), dp, false);
        assert!(opened.pill_visible);
        assert_eq!(opened.hovered_zone, None);

        // Moving inside the expanded hover box below the pill (pill.bottom() + 20) keeps it open.
        let kept = evaluate_drag_snap(
            LogicalPoint::new(f64::from(pill.x + 150), f64::from(pill.bottom() + 20)),
            dp,
            true,
        );
        assert!(kept.pill_visible);
        assert_eq!(kept.hovered_zone, None);

        // Leaving the expanded hover box (pill.bottom() + 25) closes the pill cleanly.
        let closed = evaluate_drag_snap(
            LogicalPoint::new(f64::from(pill.x + 150), f64::from(pill.bottom() + 25)),
            dp,
            true,
        );
        assert!(!closed.pill_visible);
        assert_eq!(closed.hovered_zone, None);
        assert_eq!(closed.preview_rect, None);
    }

    #[test]
    fn pill_hit_tests_all_nine_drop_zones_accurately() {
        let dp = LogicalRect::new(0, 0, 2560, 1440);
        let pill = snap_pill_rect(dp);
        let slot_y = f64::from(pill.y + SNAP_PILL_PADDING);
        let stride = SNAP_PILL_LAYOUT_WIDTH + SNAP_PILL_LAYOUT_GAP;

        let slot_x = |idx: i32| f64::from(pill.x + SNAP_PILL_PADDING + idx * stride);

        let cases = [
            // Slot 0: Top / Bottom Halves
            (slot_x(0) + 32.0, slot_y + 10.0, SnapDropZone::TopHalf),
            (slot_x(0) + 32.0, slot_y + 34.0, SnapDropZone::BottomHalf),
            // Slot 1: Left / Right Halves
            (slot_x(1) + 14.0, slot_y + 22.0, SnapDropZone::LeftHalf),
            (slot_x(1) + 50.0, slot_y + 22.0, SnapDropZone::RightHalf),
            // Slot 2: 2x2 Quarters
            (slot_x(2) + 14.0, slot_y + 10.0, SnapDropZone::TopLeft),
            (slot_x(2) + 50.0, slot_y + 10.0, SnapDropZone::TopRight),
            (slot_x(2) + 14.0, slot_y + 34.0, SnapDropZone::BottomLeft),
            (slot_x(2) + 50.0, slot_y + 34.0, SnapDropZone::BottomRight),
            // Slot 3: Maximize
            (slot_x(3) + 32.0, slot_y + 22.0, SnapDropZone::Maximize),
        ];

        for (x, y, expected_zone) in cases {
            let eval = evaluate_drag_snap(LogicalPoint::new(x, y), dp, true);
            assert!(eval.pill_visible);
            assert_eq!(eval.hovered_zone, Some(expected_zone));
            assert_eq!(
                eval.preview_rect,
                Some(snap_rect(dp, expected_zone.to_snap_preset(), 0))
            );
        }

        // Hovering the 10px gap between slot 0 and slot 1 keeps pill open with no hovered zone.
        let between_slots =
            evaluate_drag_snap(LogicalPoint::new(slot_x(0) + 68.0, slot_y + 22.0), dp, true);
        assert!(between_slots.pill_visible);
        assert_eq!(between_slots.hovered_zone, None);
        assert_eq!(between_slots.preview_rect, None);
    }

    #[test]
    fn edge_snapping_covers_left_right_corners_and_top_maximize() {
        let dp = LogicalRect::new(0, 0, 2560, 1440);

        // Left edge: top corner, middle, bottom corner.
        let tl = evaluate_drag_snap(LogicalPoint::new(5.0, 50.0), dp, false);
        assert!(!tl.pill_visible);
        assert_eq!(tl.hovered_zone, Some(SnapDropZone::TopLeft));
        assert_eq!(tl.preview_rect, Some(LogicalRect::new(0, 0, 1280, 720)));

        let lh = evaluate_drag_snap(LogicalPoint::new(10.0, 720.0), dp, false);
        assert!(!lh.pill_visible);
        assert_eq!(lh.hovered_zone, Some(SnapDropZone::LeftHalf));
        assert_eq!(lh.preview_rect, Some(LogicalRect::new(0, 0, 1280, 1440)));

        let bl = evaluate_drag_snap(LogicalPoint::new(18.0, 1380.0), dp, false);
        assert!(!bl.pill_visible);
        assert_eq!(bl.hovered_zone, Some(SnapDropZone::BottomLeft));
        assert_eq!(bl.preview_rect, Some(LogicalRect::new(0, 720, 1280, 720)));

        // Right edge: top corner, middle, bottom corner.
        let tr = evaluate_drag_snap(LogicalPoint::new(2555.0, 80.0), dp, false);
        assert_eq!(tr.hovered_zone, Some(SnapDropZone::TopRight));
        assert_eq!(tr.preview_rect, Some(LogicalRect::new(1280, 0, 1280, 720)));

        let rh = evaluate_drag_snap(LogicalPoint::new(2545.0, 720.0), dp, false);
        assert_eq!(rh.hovered_zone, Some(SnapDropZone::RightHalf));
        assert_eq!(rh.preview_rect, Some(LogicalRect::new(1280, 0, 1280, 1440)));

        let br = evaluate_drag_snap(LogicalPoint::new(2559.0, 1400.0), dp, false);
        assert_eq!(br.hovered_zone, Some(SnapDropZone::BottomRight));
        assert_eq!(
            br.preview_rect,
            Some(LogicalRect::new(1280, 720, 1280, 720))
        );

        // Top edge outside the center pill trigger band triggers Maximize.
        let top_max = evaluate_drag_snap(LogicalPoint::new(400.0, 8.0), dp, false);
        assert!(!top_max.pill_visible);
        assert_eq!(top_max.hovered_zone, Some(SnapDropZone::Maximize));
        assert_eq!(top_max.preview_rect, Some(dp));
    }

    #[test]
    fn evaluate_drag_snap_on_secondary_output_with_top_bar_uses_output_local_coords() {
        let mut topo = Topology::hardware_default();
        let (hdmi_id, _) = topo.output_by_role(MonitorRole::Secondary).unwrap();
        // 36px top Mission Control bar on HDMI-A-1 (global logical origin (2560, 180)).
        topo.set_usable_bounds(hdmi_id, LogicalRect::new(2560, 216, 1920, 1044))
            .unwrap();
        let hdmi = topo.get(hdmi_id).unwrap();

        assert_eq!(
            output_local_usable_bounds(hdmi),
            LogicalRect::new(0, 36, 1920, 1044)
        );

        // Dragging to top-center of HDMI-A-1 (even slamming into the 36px top bar at y=188 -> local y=8)
        // opens the pill positioned 12px below the bar (local y=48).
        let eval =
            evaluate_drag_snap_on_output(LogicalPoint::new(2560.0 + 960.0, 188.0), hdmi, false);
        assert!(eval.pill_visible);
        assert_eq!(eval.pill_rect, LogicalRect::new(805, 48, 310, 68));

        // Dragging to right-middle edge of HDMI-A-1 yields output-local right half below the 36px bar.
        let right = evaluate_drag_snap_on_output(
            LogicalPoint::new(2560.0 + 1915.0, 180.0 + 540.0),
            hdmi,
            false,
        );
        assert!(!right.pill_visible);
        assert_eq!(right.hovered_zone, Some(SnapDropZone::RightHalf));
        assert_eq!(
            right.preview_rect,
            Some(LogicalRect::new(960, 36, 960, 1044))
        );
    }
}
