//! Pure server-side window decoration (SSD) layout geometry and pointer hit-testing.
//!
//! Shared single source of truth between compositor input hit-testing (`crates/gwm/src/input.rs`)
//! and Obsidian titlebar / rounded-corner rendering (`crates/gwm/src/render.rs`).

use serde::{Deserialize, Serialize};

use crate::geometry::{LogicalPoint, LogicalRect, SnapPreset};
use crate::window::WindowMode;

/// Height of the Obsidian server-side titlebar in logical pixels.
pub const SSD_TITLEBAR_HEIGHT: i32 = 32;
/// Width of each titlebar window-control button (Minimize, Maximize, Close) in logical pixels.
pub const SSD_BUTTON_WIDTH: i32 = 36;
/// Right margin between the Close button and the outer right edge of the titlebar.
pub const SSD_BUTTON_RIGHT_INSET: i32 = 4;
/// Default rounded corner radius in logical pixels for floating and snapped windows.
pub const SSD_CORNER_RADIUS: i32 = 10;
/// Outer hairline border width in logical pixels.
pub const SSD_BORDER_WIDTH: i32 = 1;

/// Interactive window-control button inside the Obsidian SSD titlebar.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SsdButton {
    /// Minimize window button (`−`).
    Minimize,
    /// Toggle maximize / restore button (`□`).
    Maximize,
    /// Close window button (`×`).
    Close,
}

/// Result of hit-testing a pointer position against an [`SsdLayout`].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SsdHit {
    /// Point lies outside the decorated window.
    None,
    /// Point lies on the draggable titlebar strip (outside any button).
    Titlebar,
    /// Point lies on one of the right-aligned window-control buttons.
    Button(SsdButton),
    /// Point lies inside the client surface content region.
    Client,
}

/// Computed layout rectangles and corner radius for a managed window's SSD frame.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct SsdLayout {
    /// Full outer bounding rectangle (titlebar + client surface).
    pub outer_rect: LogicalRect,
    /// Whether the server-side titlebar is active for this window and presentation mode.
    pub has_ssd: bool,
    /// Top `32px` titlebar strip, or `None` when `!has_ssd` or `WindowMode::Fullscreen`.
    pub titlebar_rect: Option<LogicalRect>,
    /// Client surface content rectangle placed beneath the titlebar (or equal to `outer_rect`).
    pub content_rect: LogicalRect,
    /// Right-aligned Close button hit rectangle (`36×32`, `4px` right inset), if active.
    pub close_rect: Option<LogicalRect>,
    /// Maximize / Restore button hit rectangle immediately left of Close, if active.
    pub maximize_rect: Option<LogicalRect>,
    /// Minimize button hit rectangle immediately left of Maximize, if active.
    pub minimize_rect: Option<LogicalRect>,
    /// Outer corner radius in logical pixels (`0` for `Maximized`/`Fullscreen`, else `10`).
    pub corner_radius: i32,
}

impl SsdLayout {
    /// Associated alias for [`SSD_TITLEBAR_HEIGHT`].
    pub const TITLEBAR_HEIGHT: i32 = SSD_TITLEBAR_HEIGHT;
    /// Associated alias for [`SSD_BUTTON_WIDTH`].
    pub const BUTTON_WIDTH: i32 = SSD_BUTTON_WIDTH;
    /// Associated alias for [`SSD_BUTTON_RIGHT_INSET`].
    pub const BUTTON_RIGHT_INSET: i32 = SSD_BUTTON_RIGHT_INSET;
    /// Associated alias for [`SSD_CORNER_RADIUS`].
    pub const CORNER_RADIUS: i32 = SSD_CORNER_RADIUS;
    /// Associated alias for [`SSD_BORDER_WIDTH`].
    pub const BORDER_WIDTH: i32 = SSD_BORDER_WIDTH;

    /// Computes the canonical SSD frame geometry for a window occupying `outer_rect`.
    ///
    /// - When `has_ssd && !matches!(mode, WindowMode::Fullscreen { .. })`:
    ///   - Reserves the top `32px` for `titlebar_rect` with right-aligned `36×32`
    ///     `Minimize`, `Maximize`, `Close` hitboxes inset `4px` from the right edge.
    ///   - Sets `content_rect` directly below the titlebar with `h = (outer.h - 32).max(1)`.
    ///   - Sets `corner_radius = 0` when maximized, else `10`.
    /// - Otherwise (`!has_ssd` or `Fullscreen`):
    ///   - `titlebar_rect` and button rects are `None`, `content_rect == outer_rect`.
    ///   - `corner_radius = 0` when `Fullscreen` or `Maximized`, else `10`.
    #[must_use]
    pub fn compute(outer_rect: LogicalRect, has_ssd: bool, mode: WindowMode) -> Self {
        let is_fullscreen = matches!(mode, WindowMode::Fullscreen { .. });
        let is_maximized = matches!(
            mode,
            WindowMode::Maximized | WindowMode::Snapped(SnapPreset::Maximize)
        );
        let corner_radius = if is_fullscreen || is_maximized {
            0
        } else {
            SSD_CORNER_RADIUS
        };

        if !has_ssd || is_fullscreen {
            return Self {
                outer_rect,
                has_ssd: false,
                titlebar_rect: None,
                content_rect: outer_rect,
                close_rect: None,
                maximize_rect: None,
                minimize_rect: None,
                corner_radius,
            };
        }

        let titlebar_rect = LogicalRect::new(
            outer_rect.x,
            outer_rect.y,
            outer_rect.w,
            SSD_TITLEBAR_HEIGHT,
        );
        let content_rect = LogicalRect::new(
            outer_rect.x,
            outer_rect.y.saturating_add(SSD_TITLEBAR_HEIGHT),
            outer_rect.w,
            outer_rect.h.saturating_sub(SSD_TITLEBAR_HEIGHT).max(1),
        );

        let close_x = outer_rect
            .right()
            .saturating_sub(SSD_BUTTON_RIGHT_INSET)
            .saturating_sub(SSD_BUTTON_WIDTH);
        let max_x = close_x.saturating_sub(SSD_BUTTON_WIDTH);
        let min_x = max_x.saturating_sub(SSD_BUTTON_WIDTH);

        let close_rect =
            LogicalRect::new(close_x, outer_rect.y, SSD_BUTTON_WIDTH, SSD_TITLEBAR_HEIGHT)
                .clamp_within(titlebar_rect);
        let maximize_rect =
            LogicalRect::new(max_x, outer_rect.y, SSD_BUTTON_WIDTH, SSD_TITLEBAR_HEIGHT)
                .clamp_within(titlebar_rect);
        let minimize_rect =
            LogicalRect::new(min_x, outer_rect.y, SSD_BUTTON_WIDTH, SSD_TITLEBAR_HEIGHT)
                .clamp_within(titlebar_rect);

        Self {
            outer_rect,
            has_ssd: true,
            titlebar_rect: Some(titlebar_rect),
            content_rect,
            close_rect: Some(close_rect),
            maximize_rect: Some(maximize_rect),
            minimize_rect: Some(minimize_rect),
            corner_radius,
        }
    }

    /// Returns the active titlebar height (`32` when [`Self::titlebar_rect`] is `Some`, else `0`).
    #[must_use]
    pub const fn titlebar_height(&self) -> i32 {
        if self.titlebar_rect.is_some() {
            SSD_TITLEBAR_HEIGHT
        } else {
            0
        }
    }

    /// Hit-tests `point` (in the same coordinate space as [`Self::outer_rect`]) against the
    /// SSD buttons, titlebar strip, and client surface region.
    #[must_use]
    pub fn hit_test(&self, point: LogicalPoint) -> SsdHit {
        if self.close_rect.is_some_and(|r| r.contains_point(point)) {
            return SsdHit::Button(SsdButton::Close);
        }
        if self.maximize_rect.is_some_and(|r| r.contains_point(point)) {
            return SsdHit::Button(SsdButton::Maximize);
        }
        if self.minimize_rect.is_some_and(|r| r.contains_point(point)) {
            return SsdHit::Button(SsdButton::Minimize);
        }
        if self.titlebar_rect.is_some_and(|r| r.contains_point(point)) {
            return SsdHit::Titlebar;
        }
        if self.content_rect.contains_point(point) {
            return SsdHit::Client;
        }
        SsdHit::None
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
mod tests {
    use super::*;

    #[test]
    fn ssd_layout_floating_computes_exact_titlebar_content_buttons_and_hit_testing() {
        let outer = LogicalRect::new(100, 50, 800, 600);
        let layout = SsdLayout::compute(outer, true, WindowMode::Floating(outer));

        assert!(layout.has_ssd);
        assert_eq!(layout.titlebar_height(), 32);
        assert_eq!(layout.corner_radius, 10);
        assert_eq!(
            layout.titlebar_rect,
            Some(LogicalRect::new(100, 50, 800, 32))
        );
        assert_eq!(layout.content_rect, LogicalRect::new(100, 82, 800, 568));

        // Right edge is 900; 4px right inset -> close [860, 896), max [824, 860), min [788, 824).
        assert_eq!(layout.close_rect, Some(LogicalRect::new(860, 50, 36, 32)));
        assert_eq!(
            layout.maximize_rect,
            Some(LogicalRect::new(824, 50, 36, 32))
        );
        assert_eq!(
            layout.minimize_rect,
            Some(LogicalRect::new(788, 50, 36, 32))
        );

        // Hit tests across every region.
        assert_eq!(
            layout.hit_test(LogicalPoint::new(878.0, 66.0)),
            SsdHit::Button(SsdButton::Close)
        );
        assert_eq!(
            layout.hit_test(LogicalPoint::new(840.0, 66.0)),
            SsdHit::Button(SsdButton::Maximize)
        );
        assert_eq!(
            layout.hit_test(LogicalPoint::new(800.0, 66.0)),
            SsdHit::Button(SsdButton::Minimize)
        );
        // 4px right inset strip still belongs to titlebar.
        assert_eq!(
            layout.hit_test(LogicalPoint::new(898.0, 66.0)),
            SsdHit::Titlebar
        );
        assert_eq!(
            layout.hit_test(LogicalPoint::new(200.0, 66.0)),
            SsdHit::Titlebar
        );
        assert_eq!(
            layout.hit_test(LogicalPoint::new(200.0, 120.0)),
            SsdHit::Client
        );
        assert_eq!(layout.hit_test(LogicalPoint::new(50.0, 66.0)), SsdHit::None);
        assert_eq!(
            layout.hit_test(LogicalPoint::new(200.0, 700.0)),
            SsdHit::None
        );
    }

    #[test]
    fn ssd_layout_respects_maximized_snapped_fullscreen_and_csd_modes() {
        let outer = LogicalRect::new(0, 0, 2560, 1440);

        // Maximized with SSD keeps 32px titlebar but drops rounded corners to 0px.
        let max_ssd = SsdLayout::compute(outer, true, WindowMode::Maximized);
        assert!(max_ssd.has_ssd);
        assert_eq!(max_ssd.corner_radius, 0);
        assert_eq!(
            max_ssd.titlebar_rect,
            Some(LogicalRect::new(0, 0, 2560, 32))
        );
        assert_eq!(max_ssd.content_rect, LogicalRect::new(0, 32, 2560, 1408));

        // Snapped half with SSD keeps both 32px titlebar and 10px rounded corners.
        let half = LogicalRect::new(0, 0, 1280, 1440);
        let snapped_ssd = SsdLayout::compute(half, true, WindowMode::Snapped(SnapPreset::HalfLeft));
        assert!(snapped_ssd.has_ssd);
        assert_eq!(snapped_ssd.corner_radius, 10);
        assert_eq!(snapped_ssd.content_rect.h, 1408);

        // Fullscreen strips SSD completely and drops corner radius to 0px.
        let fs_ssd = SsdLayout::compute(outer, true, WindowMode::Fullscreen { vrr_eligible: true });
        assert!(!fs_ssd.has_ssd);
        assert_eq!(fs_ssd.titlebar_height(), 0);
        assert_eq!(fs_ssd.titlebar_rect, None);
        assert_eq!(fs_ssd.close_rect, None);
        assert_eq!(fs_ssd.content_rect, outer);
        assert_eq!(fs_ssd.corner_radius, 0);
        assert_eq!(
            fs_ssd.hit_test(LogicalPoint::new(100.0, 10.0)),
            SsdHit::Client
        );

        // Pure CSD floating window has no titlebar but keeps 10px rounded corners.
        let csd_rect = LogicalRect::new(200, 200, 900, 600);
        let csd_float = SsdLayout::compute(csd_rect, false, WindowMode::Floating(csd_rect));
        assert!(!csd_float.has_ssd);
        assert_eq!(csd_float.titlebar_rect, None);
        assert_eq!(csd_float.content_rect, csd_rect);
        assert_eq!(csd_float.corner_radius, 10);

        // Pure CSD maximized window has 0px corner radius.
        let csd_max = SsdLayout::compute(outer, false, WindowMode::Maximized);
        assert_eq!(csd_max.corner_radius, 0);
    }

    #[test]
    fn ssd_layout_clamps_content_height_to_at_least_one_pixel() {
        let tiny = LogicalRect::new(10, 10, 200, 20);
        let layout = SsdLayout::compute(tiny, true, WindowMode::Floating(tiny));
        assert_eq!(layout.content_rect.h, 1);
    }
}
