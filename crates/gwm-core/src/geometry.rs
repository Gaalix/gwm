//! Coordinate types, normalized window memory geometry, snap presets, and cross-output scaling.

use serde::{Deserialize, Serialize};

/// A point in global logical compositor coordinates.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogicalPoint {
    /// Horizontal coordinate in logical pixels.
    pub x: f64,
    /// Vertical coordinate in logical pixels.
    pub y: f64,
}

impl LogicalPoint {
    /// Creates a new logical point.
    #[must_use]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// A 2D extent in logical pixels.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct LogicalSize {
    /// Width in logical pixels.
    pub w: i32,
    /// Height in logical pixels.
    pub h: i32,
}

impl LogicalSize {
    /// Creates a new logical size.
    #[must_use]
    pub const fn new(w: i32, h: i32) -> Self {
        Self { w, h }
    }

    /// Returns `true` if both width and height are strictly positive.
    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.w > 0 && self.h > 0
    }

    /// Returns `true` if neither width nor height is negative.
    #[must_use]
    pub const fn is_non_negative(self) -> bool {
        self.w >= 0 && self.h >= 0
    }

    /// Clamps negative width or height components to `0`.
    #[must_use]
    pub const fn clamped_non_negative(self) -> Self {
        Self {
            w: if self.w < 0 { 0 } else { self.w },
            h: if self.h < 0 { 0 } else { self.h },
        }
    }
}

/// An axis-aligned rectangle in global logical coordinates.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct LogicalRect {
    /// Left edge X coordinate.
    pub x: i32,
    /// Top edge Y coordinate.
    pub y: i32,
    /// Width in logical pixels.
    pub w: i32,
    /// Height in logical pixels.
    pub h: i32,
}

impl LogicalRect {
    /// Creates a new logical rectangle.
    #[must_use]
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    /// Creates a rectangle from an origin and [`LogicalSize`].
    #[must_use]
    pub const fn from_origin_size(x: i32, y: i32, size: LogicalSize) -> Self {
        Self {
            x,
            y,
            w: size.w,
            h: size.h,
        }
    }

    /// Returns the rectangle's [`LogicalSize`].
    #[must_use]
    pub const fn size(self) -> LogicalSize {
        LogicalSize {
            w: self.w,
            h: self.h,
        }
    }

    /// Exclusive right edge (`x + w`, saturating).
    #[must_use]
    pub const fn right(self) -> i32 {
        self.x.saturating_add(self.w)
    }

    /// Exclusive bottom edge (`y + h`, saturating).
    #[must_use]
    pub const fn bottom(self) -> i32 {
        self.y.saturating_add(self.h)
    }

    /// Geometric center point of the rectangle.
    #[must_use]
    pub fn center(self) -> LogicalPoint {
        LogicalPoint {
            x: f64::from(self.x) + f64::from(self.w) * 0.5,
            y: f64::from(self.y) + f64::from(self.h) * 0.5,
        }
    }

    /// Returns `true` if `point` lies inside the half-open bounds `[x, right) x [y, bottom)`.
    #[must_use]
    pub fn contains_point(self, point: LogicalPoint) -> bool {
        if self.w <= 0 || self.h <= 0 {
            return false;
        }
        let x0 = f64::from(self.x);
        let y0 = f64::from(self.y);
        let x1 = f64::from(self.right());
        let y1 = f64::from(self.bottom());
        point.x >= x0 && point.x < x1 && point.y >= y0 && point.y < y1
    }

    /// Intersects `self` with `bounds`, returning the sub-rectangle clamped inside `bounds`.
    ///
    /// Width or height is `0` when `self` does not overlap `bounds` with positive area.
    #[must_use]
    pub fn clamp_within(self, bounds: Self) -> Self {
        let bx0 = bounds.x;
        let by0 = bounds.y;
        let bx1 = bounds.right();
        let by1 = bounds.bottom();

        let x0 = self.x.clamp(bx0, bx1);
        let y0 = self.y.clamp(by0, by1);
        let x1 = self.right().clamp(x0, bx1);
        let y1 = self.bottom().clamp(y0, by1);

        Self::new(x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0))
    }

    /// Shifts and (only if larger than `bounds`) shrinks `self` so it stays completely inside
    /// `bounds` while preserving its dimensions whenever possible.
    #[must_use]
    pub fn clamp_position_within(self, bounds: Self) -> Self {
        if !bounds.size().is_valid() {
            return bounds;
        }
        let w = self.w.clamp(1, bounds.w);
        let h = self.h.clamp(1, bounds.h);
        let max_x = bounds.right().saturating_sub(w);
        let max_y = bounds.bottom().saturating_sub(h);
        let x = self.x.clamp(bounds.x, max_x);
        let y = self.y.clamp(bounds.y, max_y);
        Self::new(x, y, w, h)
    }

    /// Creates a rectangle of `size` centered inside `container`.
    #[must_use]
    pub const fn centered_in(size: LogicalSize, container: Self) -> Self {
        let w = if size.w < 1 { 1 } else { size.w };
        let h = if size.h < 1 { 1 } else { size.h };
        let x = container
            .x
            .saturating_add(container.w.saturating_sub(w) / 2);
        let y = container
            .y
            .saturating_add(container.h.saturating_sub(h) / 2);
        Self::new(x, y, w, h)
    }
}

/// Resolution-independent rectangle stored as fractions (`0.0..=1.0`) of an output's bounds.
///
/// Single source of truth for percentage-based window memory (`window_memory.json`) and
/// cross-monitor proportional layout transfer.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NormalizedRect {
    /// Horizontal offset relative to output origin as a fraction of output width.
    pub x_pct: f64,
    /// Vertical offset relative to output origin as a fraction of output height.
    pub y_pct: f64,
    /// Width as a fraction of output width.
    pub w_pct: f64,
    /// Height as a fraction of output height.
    pub h_pct: f64,
}

impl NormalizedRect {
    /// Default inset floating placement used for unseen applications on any output.
    pub const DEFAULT_FLOATING: Self = Self::new(0.08, 0.08, 0.70, 0.76);

    /// Creates a new normalized rectangle.
    #[must_use]
    pub const fn new(x_pct: f64, y_pct: f64, w_pct: f64, h_pct: f64) -> Self {
        Self {
            x_pct,
            y_pct,
            w_pct,
            h_pct,
        }
    }

    /// Converts a logical rectangle relative to `bounds` into normalized percentages.
    ///
    /// Returns an all-zero [`NormalizedRect`] if `bounds` has non-positive dimensions.
    #[must_use]
    pub fn from_logical_rect(rect: LogicalRect, bounds: LogicalRect) -> Self {
        if bounds.w <= 0 || bounds.h <= 0 {
            return Self::new(0.0, 0.0, 0.0, 0.0);
        }
        let bw = f64::from(bounds.w);
        let bh = f64::from(bounds.h);
        Self {
            x_pct: f64::from(rect.x.saturating_sub(bounds.x)) / bw,
            y_pct: f64::from(rect.y.saturating_sub(bounds.y)) / bh,
            w_pct: f64::from(rect.w) / bw,
            h_pct: f64::from(rect.h) / bh,
        }
    }

    /// Materializes this normalized rectangle inside `bounds`.
    #[must_use]
    pub fn to_logical_rect(self, bounds: LogicalRect) -> LogicalRect {
        let bw = f64::from(bounds.w.max(0));
        let bh = f64::from(bounds.h.max(0));
        LogicalRect {
            x: bounds.x.saturating_add(round_clamped_i32(self.x_pct * bw)),
            y: bounds.y.saturating_add(round_clamped_i32(self.y_pct * bh)),
            w: round_clamped_i32(self.w_pct * bw).max(0),
            h: round_clamped_i32(self.h_pct * bh).max(0),
        }
    }
}

/// Hotkey-driven and drag-snap window layouts for hybrid floating + preset workflows.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapPreset {
    /// 100% edge-to-edge fill with zero outer border or split gap.
    Maximize,
    /// Left 65% pane of a 65/35 developer split.
    #[serde(alias = "dev-split-left", alias = "left_65", alias = "left-65")]
    DevSplitLeft,
    /// Right 35% pane of a 65/35 developer split.
    #[serde(alias = "dev-split-right", alias = "right_35", alias = "right-35")]
    DevSplitRight,
    /// Left 50% pane of a balanced 50/50 vertical split.
    #[serde(alias = "half-left", alias = "left_half", alias = "left-half")]
    HalfLeft,
    /// Right 50% pane of a balanced 50/50 vertical split.
    #[serde(alias = "half-right", alias = "right_half", alias = "right-half")]
    HalfRight,
    /// Top 50% pane of a balanced 50/50 horizontal split.
    #[serde(alias = "top-half", alias = "half_top", alias = "half-top")]
    TopHalf,
    /// Bottom 50% pane of a balanced 50/50 horizontal split.
    #[serde(alias = "bottom-half", alias = "half_bottom", alias = "half-bottom")]
    BottomHalf,
    /// Top-left 2×2 quarter pane.
    #[serde(alias = "top-left")]
    TopLeft,
    /// Top-right 2×2 quarter pane.
    #[serde(alias = "top-right")]
    TopRight,
    /// Bottom-left 2×2 quarter pane.
    #[serde(alias = "bottom-left")]
    BottomLeft,
    /// Bottom-right 2×2 quarter pane.
    #[serde(alias = "bottom-right")]
    BottomRight,
}

/// Computes the canonical logical rectangle for `preset` within `output_bounds`.
///
/// `SnapPreset::Maximize` always fills 100% of `output_bounds` with zero gap/border.
/// Split and quarter presets reserve `split_gap_px` (clamped to `[0, axis_extent]`) along
/// interior seams so adjacent halves and quarters tile seamlessly without overhang or overlap,
/// even on odd pixel dimensions.
#[must_use]
pub fn snap_rect(output_bounds: LogicalRect, preset: SnapPreset, split_gap_px: i32) -> LogicalRect {
    match preset {
        SnapPreset::Maximize => output_bounds,
        SnapPreset::DevSplitLeft => {
            let (left_w, _, _) = split_axis(output_bounds.w, split_gap_px, 0.65);
            LogicalRect::new(output_bounds.x, output_bounds.y, left_w, output_bounds.h)
        }
        SnapPreset::DevSplitRight => {
            let (left_w, gap, right_w) = split_axis(output_bounds.w, split_gap_px, 0.65);
            LogicalRect::new(
                output_bounds.x.saturating_add(left_w).saturating_add(gap),
                output_bounds.y,
                right_w,
                output_bounds.h,
            )
        }
        SnapPreset::HalfLeft => {
            let (left_w, _, _) = split_axis(output_bounds.w, split_gap_px, 0.50);
            LogicalRect::new(output_bounds.x, output_bounds.y, left_w, output_bounds.h)
        }
        SnapPreset::HalfRight => {
            let (left_w, gap, right_w) = split_axis(output_bounds.w, split_gap_px, 0.50);
            LogicalRect::new(
                output_bounds.x.saturating_add(left_w).saturating_add(gap),
                output_bounds.y,
                right_w,
                output_bounds.h,
            )
        }
        SnapPreset::TopHalf => {
            let (top_h, _, _) = split_axis(output_bounds.h, split_gap_px, 0.50);
            LogicalRect::new(output_bounds.x, output_bounds.y, output_bounds.w, top_h)
        }
        SnapPreset::BottomHalf => {
            let (top_h, gap, bottom_h) = split_axis(output_bounds.h, split_gap_px, 0.50);
            LogicalRect::new(
                output_bounds.x,
                output_bounds.y.saturating_add(top_h).saturating_add(gap),
                output_bounds.w,
                bottom_h,
            )
        }
        SnapPreset::TopLeft => {
            let (left_w, _, _) = split_axis(output_bounds.w, split_gap_px, 0.50);
            let (top_h, _, _) = split_axis(output_bounds.h, split_gap_px, 0.50);
            LogicalRect::new(output_bounds.x, output_bounds.y, left_w, top_h)
        }
        SnapPreset::TopRight => {
            let (left_w, x_gap, right_w) = split_axis(output_bounds.w, split_gap_px, 0.50);
            let (top_h, _, _) = split_axis(output_bounds.h, split_gap_px, 0.50);
            LogicalRect::new(
                output_bounds.x.saturating_add(left_w).saturating_add(x_gap),
                output_bounds.y,
                right_w,
                top_h,
            )
        }
        SnapPreset::BottomLeft => {
            let (left_w, _, _) = split_axis(output_bounds.w, split_gap_px, 0.50);
            let (top_h, y_gap, bottom_h) = split_axis(output_bounds.h, split_gap_px, 0.50);
            LogicalRect::new(
                output_bounds.x,
                output_bounds.y.saturating_add(top_h).saturating_add(y_gap),
                left_w,
                bottom_h,
            )
        }
        SnapPreset::BottomRight => {
            let (left_w, x_gap, right_w) = split_axis(output_bounds.w, split_gap_px, 0.50);
            let (top_h, y_gap, bottom_h) = split_axis(output_bounds.h, split_gap_px, 0.50);
            LogicalRect::new(
                output_bounds.x.saturating_add(left_w).saturating_add(x_gap),
                output_bounds.y.saturating_add(top_h).saturating_add(y_gap),
                right_w,
                bottom_h,
            )
        }
    }
}

/// Computes `(first_extent, effective_gap, second_extent)` so `first + gap + second == total`.
fn split_axis(total: i32, split_gap_px: i32, first_fraction: f64) -> (i32, i32, i32) {
    let total = total.max(0);
    let gap = split_gap_px.clamp(0, total);
    let usable = total - gap;
    let first = round_clamped_i32(f64::from(usable) * first_fraction).clamp(0, usable);
    let second = usable - first;
    (first, gap, second)
}

/// Computes the vertical height scale ratio `to_height / from_height` between two outputs.
///
/// For example:
/// - `scale_ratio(1440, 1080) == 0.75`
/// - `scale_ratio(1080, 1440) == 1.3333...`
///
/// Returns `1.0` if either height is non-positive.
#[must_use]
pub fn scale_ratio(from_height: i32, to_height: i32) -> f64 {
    if from_height <= 0 || to_height <= 0 {
        return 1.0;
    }
    f64::from(to_height) / f64::from(from_height)
}

/// Rescales `window_rect` when a live pointer drag crosses from `from_output` to `to_output`.
///
/// Width and height scale uniformly by `min(to_w / from_w, to_h / from_h)` so the window
/// preserves its aspect ratio without overflowing when one monitor has a top bar exclusive
/// zone (e.g. `960x508` -> `1280x720` uses `4/3` instead of `720/508`). Resulting dimensions
/// are additionally clamped to `[1, to_output.w]` x `[1, to_output.h]`, while keeping the
/// pointer's relative grab anchor inside `[0.0, 1.0]` so the cursor stays smoothly anchored
/// on the titlebar across the physical bezel seam.
#[must_use]
pub fn rescale_window_for_output_transition(
    window_rect: LogicalRect,
    pointer_pos: LogicalPoint,
    from_output: LogicalRect,
    to_output: LogicalRect,
) -> LogicalRect {
    let ratio_w = scale_ratio(from_output.w, to_output.w);
    let ratio_h = scale_ratio(from_output.h, to_output.h);
    let ratio = ratio_w.min(ratio_h);

    let (new_x, new_w) = if window_rect.w > 0 {
        let rel_x =
            ((pointer_pos.x - f64::from(window_rect.x)) / f64::from(window_rect.w)).clamp(0.0, 1.0);
        let mut scaled_w = round_clamped_i32(f64::from(window_rect.w) * ratio).max(1);
        if to_output.w > 0 {
            scaled_w = scaled_w.min(to_output.w);
        }
        let anchored_x = round_clamped_i32(pointer_pos.x - rel_x * f64::from(scaled_w));
        (anchored_x, scaled_w)
    } else {
        (window_rect.x, 0)
    };

    let (new_y, new_h) = if window_rect.h > 0 {
        let rel_y =
            ((pointer_pos.y - f64::from(window_rect.y)) / f64::from(window_rect.h)).clamp(0.0, 1.0);
        let mut scaled_h = round_clamped_i32(f64::from(window_rect.h) * ratio).max(1);
        if to_output.h > 0 {
            scaled_h = scaled_h.min(to_output.h);
        }
        let anchored_y = round_clamped_i32(pointer_pos.y - rel_y * f64::from(scaled_h));
        (anchored_y, scaled_h)
    } else {
        (window_rect.y, 0)
    };

    LogicalRect::new(new_x, new_y, new_w, new_h)
}

/// Rounds a finite `f64` to the nearest `i32`, clamping to `[i32::MIN, i32::MAX]`.
#[allow(clippy::cast_possible_truncation)]
fn round_clamped_i32(value: f64) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    value
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
mod tests {
    use super::*;

    const EPS: f64 = 1e-6;

    #[test]
    fn logical_rect_helpers() {
        let r = LogicalRect::new(100, 50, 800, 600);
        assert_eq!(r.right(), 900);
        assert_eq!(r.bottom(), 650);
        assert!((r.center().x - 500.0).abs() < EPS);
        assert!((r.center().y - 350.0).abs() < EPS);
        assert!(r.contains_point(LogicalPoint::new(100.0, 50.0)));
        assert!(r.contains_point(LogicalPoint::new(899.9, 649.9)));
        assert!(!r.contains_point(LogicalPoint::new(900.0, 50.0)));
        assert!(!r.contains_point(LogicalPoint::new(100.0, 650.0)));
    }

    #[test]
    fn scale_ratio_matches_dual_monitor_heights() {
        assert!((scale_ratio(1440, 1080) - 0.75).abs() < EPS);
        assert!((scale_ratio(1080, 1440) - (4.0 / 3.0)).abs() < EPS);
        assert!((scale_ratio(720, 540) - 0.75).abs() < EPS);
        assert!((scale_ratio(540, 720) - (4.0 / 3.0)).abs() < EPS);
        assert!((scale_ratio(0, 1080) - 1.0).abs() < EPS);
    }

    #[test]
    fn normalized_rect_roundtrips_across_mismatched_outputs() {
        let primary = LogicalRect::new(0, 0, 2560, 1440);
        let secondary = LogicalRect::new(2560, 180, 1920, 1080);

        let win_on_primary = LogicalRect::new(256, 144, 1280, 720);
        let norm = NormalizedRect::from_logical_rect(win_on_primary, primary);
        assert!((norm.x_pct - 0.10).abs() < EPS);
        assert!((norm.y_pct - 0.10).abs() < EPS);
        assert!((norm.w_pct - 0.50).abs() < EPS);
        assert!((norm.h_pct - 0.50).abs() < EPS);

        let win_on_secondary = norm.to_logical_rect(secondary);
        assert_eq!(win_on_secondary, LogicalRect::new(2752, 288, 960, 540));

        let roundtrip =
            NormalizedRect::from_logical_rect(win_on_secondary, secondary).to_logical_rect(primary);
        assert_eq!(roundtrip, win_on_primary);
    }

    #[test]
    fn snap_presets_exact_geometry() {
        let primary = LogicalRect::new(0, 0, 2560, 1440);
        let secondary = LogicalRect::new(2560, 180, 1920, 1080);

        // Maximize ignores gap and fills 100% edge-to-edge (preserving non-zero y).
        assert_eq!(snap_rect(primary, SnapPreset::Maximize, 1), primary);
        assert_eq!(snap_rect(secondary, SnapPreset::Maximize, 8), secondary);

        // 65/35 DevSplit with 1px divider fills exact width with no overhang.
        let dev_l = snap_rect(primary, SnapPreset::DevSplitLeft, 1);
        let dev_r = snap_rect(primary, SnapPreset::DevSplitRight, 1);
        assert_eq!(dev_l.x, 0);
        assert_eq!(dev_l.y, 0);
        assert_eq!(dev_l.h, 1440);
        assert_eq!(dev_r.x, dev_l.right() + 1);
        assert_eq!(dev_r.right(), primary.right());
        assert_eq!(dev_l.w + 1 + dev_r.w, primary.w);
        assert_eq!(dev_l.w, 1663);
        assert_eq!(dev_r.w, 896);

        // 50/50 HalfSplit on vertically centered secondary monitor with 0px and 1px gap.
        let left_no_gap = snap_rect(secondary, SnapPreset::HalfLeft, 0);
        let right_no_gap = snap_rect(secondary, SnapPreset::HalfRight, 0);
        assert_eq!(left_no_gap, LogicalRect::new(2560, 180, 960, 1080));
        assert_eq!(right_no_gap, LogicalRect::new(3520, 180, 960, 1080));

        let left_with_gap = snap_rect(secondary, SnapPreset::HalfLeft, 1);
        let right_with_gap = snap_rect(secondary, SnapPreset::HalfRight, 1);
        assert_eq!(left_with_gap.y, 180);
        assert_eq!(right_with_gap.y, 180);
        assert_eq!(right_with_gap.x, left_with_gap.right() + 1);
        assert_eq!(right_with_gap.right(), secondary.right());
        assert_eq!(left_with_gap.w + 1 + right_with_gap.w, secondary.w);
    }

    #[test]
    fn snap_presets_halves_and_quarters_tile_seamlessly_on_even_and_odd_bounds() {
        // Odd width and odd height with non-zero origin (e.g. bar offset).
        let odd = LogicalRect::new(10, 37, 1921, 1049);

        // 0px gap: adjacent halves and quarters share exact edges with 0px gap and 0px overlap.
        let left = snap_rect(odd, SnapPreset::HalfLeft, 0);
        let right = snap_rect(odd, SnapPreset::HalfRight, 0);
        assert_eq!(left.x, odd.x);
        assert_eq!(left.right(), right.x);
        assert_eq!(right.right(), odd.right());
        assert_eq!(left.w + right.w, odd.w);
        assert_eq!(left.h, odd.h);
        assert_eq!(right.h, odd.h);

        let top = snap_rect(odd, SnapPreset::TopHalf, 0);
        let bottom = snap_rect(odd, SnapPreset::BottomHalf, 0);
        assert_eq!(top.y, odd.y);
        assert_eq!(top.bottom(), bottom.y);
        assert_eq!(bottom.bottom(), odd.bottom());
        assert_eq!(top.h + bottom.h, odd.h);
        assert_eq!(top.w, odd.w);
        assert_eq!(bottom.w, odd.w);

        let tl = snap_rect(odd, SnapPreset::TopLeft, 0);
        let tr = snap_rect(odd, SnapPreset::TopRight, 0);
        let bl = snap_rect(odd, SnapPreset::BottomLeft, 0);
        let br = snap_rect(odd, SnapPreset::BottomRight, 0);
        assert_eq!(tl.x, odd.x);
        assert_eq!(tl.y, odd.y);
        assert_eq!(tl.right(), tr.x);
        assert_eq!(tr.right(), odd.right());
        assert_eq!(bl.x, odd.x);
        assert_eq!(bl.right(), br.x);
        assert_eq!(br.right(), odd.right());
        assert_eq!(tl.bottom(), bl.y);
        assert_eq!(tr.bottom(), br.y);
        assert_eq!(bl.bottom(), odd.bottom());
        assert_eq!(br.bottom(), odd.bottom());
        assert_eq!(tl.w, bl.w);
        assert_eq!(tr.w, br.w);
        assert_eq!(tl.h, tr.h);
        assert_eq!(bl.h, br.h);

        // 1px gap: interior seams preserve exact 1px crosshair without overhang.
        let tl1 = snap_rect(odd, SnapPreset::TopLeft, 1);
        let tr1 = snap_rect(odd, SnapPreset::TopRight, 1);
        let bl1 = snap_rect(odd, SnapPreset::BottomLeft, 1);
        let br1 = snap_rect(odd, SnapPreset::BottomRight, 1);
        assert_eq!(tl1.right() + 1, tr1.x);
        assert_eq!(tr1.right(), odd.right());
        assert_eq!(tl1.bottom() + 1, bl1.y);
        assert_eq!(bl1.bottom(), odd.bottom());
        assert_eq!(br1.right(), odd.right());
        assert_eq!(br1.bottom(), odd.bottom());
    }

    #[test]
    fn snap_preset_serde_supports_canonical_and_alias_names() {
        let cases = [
            ("\"maximize\"", SnapPreset::Maximize),
            ("\"dev_split_left\"", SnapPreset::DevSplitLeft),
            ("\"left_65\"", SnapPreset::DevSplitLeft),
            ("\"left-65\"", SnapPreset::DevSplitLeft),
            ("\"dev_split_right\"", SnapPreset::DevSplitRight),
            ("\"right_35\"", SnapPreset::DevSplitRight),
            ("\"half_left\"", SnapPreset::HalfLeft),
            ("\"left_half\"", SnapPreset::HalfLeft),
            ("\"left-half\"", SnapPreset::HalfLeft),
            ("\"half_right\"", SnapPreset::HalfRight),
            ("\"right_half\"", SnapPreset::HalfRight),
            ("\"top_half\"", SnapPreset::TopHalf),
            ("\"top-half\"", SnapPreset::TopHalf),
            ("\"bottom_half\"", SnapPreset::BottomHalf),
            ("\"bottom-half\"", SnapPreset::BottomHalf),
            ("\"top_left\"", SnapPreset::TopLeft),
            ("\"top_right\"", SnapPreset::TopRight),
            ("\"bottom_left\"", SnapPreset::BottomLeft),
            ("\"bottom_right\"", SnapPreset::BottomRight),
        ];
        for (raw, expected) in cases {
            let decoded: SnapPreset = serde_json::from_str(raw).unwrap();
            assert_eq!(decoded, expected);
        }
    }

    #[test]
    fn normalized_rect_handles_invalid_bounds_without_nan() {
        let zero_bounds = LogicalRect::new(0, 0, 0, 0);
        let norm =
            NormalizedRect::from_logical_rect(LogicalRect::new(10, 20, 100, 100), zero_bounds);
        assert!((norm.x_pct).abs() < EPS);
        assert!((norm.y_pct).abs() < EPS);
        assert!((norm.w_pct).abs() < EPS);
        assert!((norm.h_pct).abs() < EPS);
        assert_eq!(norm.to_logical_rect(zero_bounds), zero_bounds);
    }

    #[test]
    fn rescale_drag_down_0_75x_preserves_grab_anchor() {
        let primary = LogicalRect::new(0, 0, 2560, 1440);
        let secondary = LogicalRect::new(2560, 180, 1920, 1080);

        // 800x600 window grabbed at horizontal center (50%) and 20px down titlebar (1/30).
        // Crossing at mapped pointer y = 225 (inside centered secondary y >= 180).
        let win = LogicalRect::new(2160, 205, 800, 600);
        let pointer = LogicalPoint::new(2560.0, 225.0);

        let scaled = rescale_window_for_output_transition(win, pointer, primary, secondary);
        assert_eq!(scaled.w, 600);
        assert_eq!(scaled.h, 450);

        // Cursor must stay at 50% width and 1/30 height (15px down titlebar -> y = 210).
        assert_eq!(scaled.x, 2260);
        assert_eq!(scaled.y, 210);
        let rel_x = (pointer.x - f64::from(scaled.x)) / f64::from(scaled.w);
        let rel_y = (pointer.y - f64::from(scaled.y)) / f64::from(scaled.h);
        assert!((rel_x - 0.5).abs() < EPS);
        assert!((rel_y - (20.0 / 600.0)).abs() < EPS);
    }

    #[test]
    fn rescale_drag_up_4_3x_preserves_grab_anchor() {
        let primary = LogicalRect::new(0, 0, 2560, 1440);
        let secondary = LogicalRect::new(2560, 180, 1920, 1080);

        // 600x450 window grabbed at 25% width and 15px down titlebar on centered secondary.
        let win = LogicalRect::new(2410, 210, 600, 450);
        let pointer = LogicalPoint::new(2560.0, 225.0);

        let scaled = rescale_window_for_output_transition(win, pointer, secondary, primary);
        assert_eq!(scaled.w, 800);
        assert_eq!(scaled.h, 600);
        assert_eq!(scaled.x, 2360);
        assert_eq!(scaled.y, 205);
    }

    #[test]
    fn clamp_within_and_clamp_position_within_and_centered_in() {
        let bounds = LogicalRect::new(2560, 212, 1920, 1048);

        assert_eq!(
            LogicalRect::new(2500, 180, 2200, 1200).clamp_within(bounds),
            bounds
        );
        assert_eq!(
            LogicalRect::new(0, 0, 100, 100).clamp_within(bounds),
            LogicalRect::new(2560, 212, 0, 0)
        );

        let shifted = LogicalRect::new(4300, 1100, 400, 300).clamp_position_within(bounds);
        assert_eq!(shifted, LogicalRect::new(4080, 960, 400, 300));
        assert_eq!(shifted.right(), bounds.right());
        assert_eq!(shifted.bottom(), bounds.bottom());

        let centered = LogicalRect::centered_in(LogicalSize::new(400, 200), bounds);
        assert_eq!(centered, LogicalRect::new(3320, 636, 400, 200));
    }

    #[test]
    fn rescale_asymmetric_bar_usable_bounds_never_exceeds_target_output() {
        // Nested --winit DP-1 (1280x720) and HDMI-A-1 with 32px top Waybar (960x508).
        let dp_usable = LogicalRect::new(0, 0, 1280, 720);
        let hdmi_usable = LogicalRect::new(1280, 122, 960, 508);

        // Maximized 960x508 window dragged from HDMI-A-1 -> DP-1 must use min(1280/960, 720/508)
        // = 4/3, yielding 1280x677 (never 1361px > 1280px).
        let win = LogicalRect::new(800, 140, 960, 508);
        let pointer = LogicalPoint::new(1279.0, 160.0);
        let scaled = rescale_window_for_output_transition(win, pointer, hdmi_usable, dp_usable);
        assert_eq!(scaled.w, 1280);
        assert_eq!(scaled.h, 677);
        assert!(scaled.w <= dp_usable.w);
        assert!(scaled.h <= dp_usable.h);

        // Even an oversized pre-bar/CSD window (1000x540) dragged from HDMI-A-1 -> DP-1 clamps
        // strictly within DP-1's 1280x720 bounds.
        let oversized = LogicalRect::new(780, 100, 1000, 540);
        let clamped =
            rescale_window_for_output_transition(oversized, pointer, hdmi_usable, dp_usable);
        assert_eq!(clamped.w, 1280);
        assert_eq!(clamped.h, 720);
        assert!(clamped.w <= dp_usable.w);
        assert!(clamped.h <= dp_usable.h);

        // Dragging a full-size 1280x720 DP-1 window onto HDMI-A-1 (960x508) scales by 508/720
        // and fits cleanly inside 960x508.
        let dp_full = LogicalRect::new(0, 0, 1280, 720);
        let down = rescale_window_for_output_transition(
            dp_full,
            LogicalPoint::new(1280.0, 140.0),
            dp_usable,
            hdmi_usable,
        );
        assert!(down.w <= hdmi_usable.w);
        assert_eq!(down.h, hdmi_usable.h);
    }
}
