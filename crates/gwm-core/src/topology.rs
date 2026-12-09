//! Multi-output display topology, DPMS parking, and proportional seam cursor mapping.

use serde::{Deserialize, Serialize};
use slotmap::SlotMap;

use crate::error::CoreError;
use crate::geometry::{LogicalPoint, LogicalRect, LogicalSize};
use crate::ids::{MonitorRole, OutputId, OutputPresence};

/// Static hardware & layout specification for a single physical output.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MonitorSpec {
    /// Asymmetric UX role of this display.
    pub role: MonitorRole,
    /// DRM connector name (e.g. `"DP-1"`, `"HDMI-A-1"`).
    pub connector: String,
    /// Stable EDID identifier (e.g. `"GSM5C7C"`, `"9987"`).
    pub edid_id: String,
    /// Global logical bounds in compositor coordinate space.
    pub logical_bounds: LogicalRect,
    /// Target refresh rate in millihertz (e.g. `240_000` for 240 Hz).
    pub refresh_mhz: u32,
}

/// Physical display metadata advertised via `wl_output.geometry` (millimeter dimensions,
/// manufacturer/make, and model name).
///
/// Defaults to zero dimensions and `None` make/model so nested `winit` and headless tests
/// fall back safely to `(0, 0)` / `"gwm"` / [`MonitorSpec::edid_id`].
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct OutputPhysicalInfo {
    /// Physical display width in millimeters (`0` when unknown).
    pub width_mm: u32,
    /// Physical display height in millimeters (`0` when unknown).
    pub height_mm: u32,
    /// Display manufacturer/make parsed from EDID (e.g. `"LG Electronics"`, `"AOC"`).
    pub make: Option<String>,
    /// Display model name parsed from EDID (e.g. `"27GS95QE"`, `"27B3HA2"`).
    pub model: Option<String>,
}

impl OutputPhysicalInfo {
    /// Returns `true` when no physical dimensions or make/model metadata are populated.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.width_mm == 0
            && self.height_mm == 0
            && self.make.as_deref().is_none_or(|s| s.trim().is_empty())
            && self.model.as_deref().is_none_or(|s| s.trim().is_empty())
    }
}

/// Runtime output entry stored in [`Topology`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct OutputRecord {
    /// Immutable hardware & layout specification.
    pub spec: MonitorSpec,
    /// Active usable work area after subtracting layer-shell exclusive zones.
    ///
    /// Defaults to `spec.logical_bounds` and is always clamped inside it.
    pub usable_bounds: LogicalRect,
    /// Current power / connection presence state.
    pub presence: OutputPresence,
    /// Physical display metadata discovered from DRM/EDID (if available).
    #[serde(default)]
    pub physical: OutputPhysicalInfo,
}

/// Result of mapping a proposed cursor move across [`Topology`].
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct CursorMoveResult {
    /// Final clamped cursor position in global logical coordinates.
    pub position: LogicalPoint,
    /// Output containing `position`, or `None` if no active outputs exist.
    pub output: Option<OutputId>,
    /// `Some((from, to))` when this movement crossed the seam between two outputs.
    pub crossed_seam: Option<(OutputId, OutputId)>,
}

/// Single source of truth for display layout, presence, and cursor seam geometry.
#[derive(Clone, Debug, Default)]
pub struct Topology {
    outputs: SlotMap<OutputId, OutputRecord>,
}

impl Topology {
    /// Creates an empty topology.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Production hardware topology (secondary vertically centered on primary):
    /// - `DP-1` (`GSM5C7C`): 2560x1440 @ 240 Hz at `(0, 0)`
    /// - `HDMI-A-1` (`9987`): 1920x1080 @ 100 Hz at `(2560, 180)`
    #[must_use]
    pub fn hardware_default() -> Self {
        let primary = LogicalRect::new(0, 0, 2560, 1440);
        let secondary = centered_right_bounds(primary, 1920, 1080);

        let mut topology = Self::new();
        topology.insert_validated_preset(MonitorSpec {
            role: MonitorRole::Primary,
            connector: String::from("DP-1"),
            edid_id: String::from("GSM5C7C"),
            logical_bounds: primary,
            refresh_mhz: 240_000,
        });
        topology.insert_validated_preset(MonitorSpec {
            role: MonitorRole::Secondary,
            connector: String::from("HDMI-A-1"),
            edid_id: String::from("9987"),
            logical_bounds: secondary,
            refresh_mhz: 100_000,
        });
        topology
    }

    /// Phase 1 nested `winit` development topology (exact 4:3 height ratio, vertically centered):
    /// - `DP-1` (`GSM5C7C`): 1280x720 @ 60 Hz at `(0, 0)`
    /// - `HDMI-A-1` (`9987`): 960x540 @ 60 Hz at `(1280, 90)`
    #[must_use]
    pub fn nested_dev() -> Self {
        let primary = LogicalRect::new(0, 0, 1280, 720);
        let secondary = centered_right_bounds(primary, 960, 540);

        let mut topology = Self::new();
        topology.insert_validated_preset(MonitorSpec {
            role: MonitorRole::Primary,
            connector: String::from("DP-1"),
            edid_id: String::from("GSM5C7C"),
            logical_bounds: primary,
            refresh_mhz: 60_000,
        });
        topology.insert_validated_preset(MonitorSpec {
            role: MonitorRole::Secondary,
            connector: String::from("HDMI-A-1"),
            edid_id: String::from("9987"),
            logical_bounds: secondary,
            refresh_mhz: 60_000,
        });
        topology
    }

    fn insert_validated_preset(&mut self, spec: MonitorSpec) {
        let usable_bounds = spec.logical_bounds;
        self.outputs.insert(OutputRecord {
            spec,
            usable_bounds,
            presence: OutputPresence::Active,
            physical: OutputPhysicalInfo::default(),
        });
    }

    /// Inserts a new active output after validating strictly positive dimensions.
    pub fn add_output(&mut self, spec: MonitorSpec) -> Result<OutputId, CoreError> {
        let size = spec.logical_bounds.size();
        if !size.is_valid() {
            return Err(CoreError::InvalidOutputDimensions {
                width: size.w,
                height: size.h,
            });
        }
        let usable_bounds = spec.logical_bounds;
        Ok(self.outputs.insert(OutputRecord {
            spec,
            usable_bounds,
            presence: OutputPresence::Active,
            physical: OutputPhysicalInfo::default(),
        }))
    }

    /// Returns the number of configured outputs (including parked/disconnected outputs).
    #[must_use]
    pub fn len(&self) -> usize {
        self.outputs.len()
    }

    /// Returns `true` if no outputs are configured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.outputs.is_empty()
    }

    /// Looks up an output by its generational [`OutputId`].
    #[must_use]
    pub fn get(&self, id: OutputId) -> Option<&OutputRecord> {
        self.outputs.get(id)
    }

    /// Iterates over all outputs in the topology.
    pub fn iter(&self) -> impl Iterator<Item = (OutputId, &OutputRecord)> {
        self.outputs.iter()
    }

    /// Finds the output whose logical bounds contain `point`.
    #[must_use]
    pub fn output_at(&self, point: LogicalPoint) -> Option<(OutputId, &OutputRecord)> {
        self.outputs
            .iter()
            .find(|(_, record)| record.spec.logical_bounds.contains_point(point))
    }

    /// Finds the first output matching `role`.
    #[must_use]
    pub fn output_by_role(&self, role: MonitorRole) -> Option<(OutputId, &OutputRecord)> {
        self.outputs
            .iter()
            .find(|(_, record)| record.spec.role == role)
    }

    /// Finds the first output matching `edid_id`.
    #[must_use]
    pub fn output_by_edid(&self, edid_id: &str) -> Option<(OutputId, &OutputRecord)> {
        self.outputs
            .iter()
            .find(|(_, record)| record.spec.edid_id == edid_id)
    }

    /// Finds the first output matching DRM `connector` (e.g. `"DP-1"`, `"HDMI-A-1"`).
    #[must_use]
    pub fn output_by_connector(&self, connector: &str) -> Option<(OutputId, &OutputRecord)> {
        self.outputs
            .iter()
            .find(|(_, record)| record.spec.connector == connector)
    }

    /// Resolves a human or config output selector (`"primary"`, `"secondary"`, connector name,
    /// or `EDID` identifier) to an output in this topology.
    #[must_use]
    pub fn resolve_output_selector(&self, selector: &str) -> Option<(OutputId, &OutputRecord)> {
        if selector.eq_ignore_ascii_case("primary") {
            return self.output_by_role(MonitorRole::Primary);
        }
        if selector.eq_ignore_ascii_case("secondary") {
            return self.output_by_role(MonitorRole::Secondary);
        }
        self.output_by_connector(selector)
            .or_else(|| self.output_by_edid(selector))
    }

    /// Returns another output distinct from `id` (the peer monitor in a dual-monitor setup).
    #[must_use]
    pub fn other_output(&self, id: OutputId) -> Option<(OutputId, &OutputRecord)> {
        if !self.outputs.contains_key(id) {
            return None;
        }
        self.outputs.iter().find(|&(candidate, _)| candidate != id)
    }

    /// Updates an output's usable work area (`usable_bounds`), clamping `rect` strictly inside
    /// `spec.logical_bounds`.
    ///
    /// Returns the clamped [`LogicalRect`], or [`CoreError::InvalidOutputDimensions`] if the
    /// clamped intersection has non-positive width or height.
    pub fn set_usable_bounds(
        &mut self,
        id: OutputId,
        rect: LogicalRect,
    ) -> Result<LogicalRect, CoreError> {
        let record = self.outputs.get_mut(id).ok_or(CoreError::UnknownOutput)?;
        let clamped = rect.clamp_within(record.spec.logical_bounds);
        if !clamped.size().is_valid() {
            return Err(CoreError::InvalidOutputDimensions {
                width: clamped.w,
                height: clamped.h,
            });
        }
        record.usable_bounds = clamped;
        Ok(clamped)
    }

    /// Updates an output's [`OutputPresence`] without altering its logical bounds.
    ///
    /// Preserving logical bounds during DPMS sleep or transient disconnects guarantees
    /// that anchored windows are never scrambled when the monitor wakes.
    pub fn set_presence(
        &mut self,
        id: OutputId,
        presence: OutputPresence,
    ) -> Result<(), CoreError> {
        let record = self.outputs.get_mut(id).ok_or(CoreError::UnknownOutput)?;
        record.presence = presence;
        Ok(())
    }

    /// Updates an output's discovered physical display metadata (millimeter dimensions & make/model).
    pub fn set_physical_info(
        &mut self,
        id: OutputId,
        physical: OutputPhysicalInfo,
    ) -> Result<(), CoreError> {
        let record = self.outputs.get_mut(id).ok_or(CoreError::UnknownOutput)?;
        record.physical = physical;
        Ok(())
    }

    /// Computes the overall bounding extent covering all configured outputs.
    ///
    /// Returns `0x0` for an empty topology.
    #[must_use]
    pub fn total_bounding_size(&self) -> LogicalSize {
        let mut iter = self
            .outputs
            .values()
            .map(|record| record.spec.logical_bounds);
        let Some(first) = iter.next() else {
            return LogicalSize::new(0, 0);
        };

        let (min_x, min_y, max_right, max_bottom) = iter.fold(
            (first.x, first.y, first.right(), first.bottom()),
            |(min_x, min_y, max_r, max_b), rect| {
                (
                    min_x.min(rect.x),
                    min_y.min(rect.y),
                    max_r.max(rect.right()),
                    max_b.max(rect.bottom()),
                )
            },
        );

        LogicalSize::new(
            max_right.saturating_sub(min_x).max(0),
            max_bottom.saturating_sub(min_y).max(0),
        )
    }

    /// Maps a cursor movement from `current` to `proposed` across active outputs.
    ///
    /// When crossing a vertical seam between adjacent outputs of different heights, Y is
    /// proportionally remapped using only each output's [`MonitorSpec::logical_bounds`]:
    ///
    /// `normalized_y = (y - src.y) / src.h` -> `mapped_y = dst.y + normalized_y * dst.h`
    ///
    /// This eliminates dead-zones along the taller monitor's edge and clamps the cursor
    /// inside active output bounds so it can never escape into dead space below a shorter
    /// monitor.
    #[must_use]
    pub fn map_cursor_move(
        &self,
        current: LogicalPoint,
        proposed: LogicalPoint,
    ) -> CursorMoveResult {
        let Some((src_id, src_record)) = self.active_output_for_origin(current) else {
            return CursorMoveResult {
                position: current,
                output: None,
                crossed_seam: None,
            };
        };

        let src_bounds = src_record.spec.logical_bounds;
        let src_left = f64::from(src_bounds.x);
        let src_right = f64::from(src_bounds.right());

        // Check horizontal seam crossings first so cursor near the bottom of a taller
        // monitor transitions smoothly into the shorter monitor instead of hitting a wall.
        if proposed.x >= src_right
            && let Some((dst_id, dst_record)) =
                self.find_active_output_right_of(src_id, src_bounds, proposed.x)
        {
            let allow_right_seam =
                self.has_active_output_right_of(dst_id, dst_record.spec.logical_bounds);
            return Self::map_across_vertical_seam(
                src_id,
                src_bounds,
                dst_id,
                dst_record.spec.logical_bounds,
                proposed,
                allow_right_seam,
            );
        }

        if proposed.x < src_left
            && let Some((dst_id, dst_record)) =
                self.find_active_output_left_of(src_id, src_bounds, proposed.x)
        {
            let allow_right_seam =
                self.has_active_output_right_of(dst_id, dst_record.spec.logical_bounds);
            return Self::map_across_vertical_seam(
                src_id,
                src_bounds,
                dst_id,
                dst_record.spec.logical_bounds,
                proposed,
                allow_right_seam,
            );
        }

        // Handle vertical seam crossings if outputs are ever stacked vertically.
        if let Some((dst_id, dst_record)) = self.active_output_at(proposed)
            && dst_id != src_id
        {
            let allow_right_seam =
                self.has_active_output_right_of(dst_id, dst_record.spec.logical_bounds);
            let clamped =
                clamp_point_to_rect(proposed, dst_record.spec.logical_bounds, allow_right_seam);
            return CursorMoveResult {
                position: clamped,
                output: Some(dst_id),
                crossed_seam: Some((src_id, dst_id)),
            };
        }

        // Stay on source output and clamp inside its bounds (never escape into dead space
        // or onto the exclusive bottom/right pixel boundary).
        let allow_right_seam = self.has_active_output_right_of(src_id, src_bounds);
        let clamped = clamp_point_to_rect(proposed, src_bounds, allow_right_seam);
        CursorMoveResult {
            position: clamped,
            output: Some(src_id),
            crossed_seam: None,
        }
    }

    fn map_across_vertical_seam(
        src_id: OutputId,
        src_bounds: LogicalRect,
        dst_id: OutputId,
        dst_bounds: LogicalRect,
        proposed: LogicalPoint,
        allow_right_seam: bool,
    ) -> CursorMoveResult {
        let src_h = f64::from(src_bounds.h);
        let dst_h = f64::from(dst_bounds.h);
        let normalized_y = ((proposed.y - f64::from(src_bounds.y)) / src_h).clamp(0.0, 1.0);
        let mapped_y = f64::from(dst_bounds.y) + normalized_y * dst_h;
        let clamped = clamp_point_to_rect(
            LogicalPoint::new(proposed.x, mapped_y),
            dst_bounds,
            allow_right_seam,
        );

        CursorMoveResult {
            position: clamped,
            output: Some(dst_id),
            crossed_seam: Some((src_id, dst_id)),
        }
    }

    fn has_active_output_right_of(&self, src_id: OutputId, src_bounds: LogicalRect) -> bool {
        self.active_outputs()
            .any(|(id, record)| id != src_id && record.spec.logical_bounds.x >= src_bounds.right())
    }

    fn active_outputs(&self) -> impl Iterator<Item = (OutputId, &OutputRecord)> {
        self.outputs
            .iter()
            .filter(|(_, record)| record.presence == OutputPresence::Active)
    }

    fn active_output_at(&self, point: LogicalPoint) -> Option<(OutputId, &OutputRecord)> {
        self.active_outputs()
            .find(|(_, record)| record.spec.logical_bounds.contains_point(point))
    }

    fn active_output_for_origin(&self, point: LogicalPoint) -> Option<(OutputId, &OutputRecord)> {
        if let Some(exact) = self.active_output_at(point) {
            return Some(exact);
        }
        self.active_outputs().min_by(|(_, a), (_, b)| {
            let da = squared_distance_to_rect(point, a.spec.logical_bounds);
            let db = squared_distance_to_rect(point, b.spec.logical_bounds);
            da.total_cmp(&db)
        })
    }

    fn find_active_output_right_of(
        &self,
        src_id: OutputId,
        src_bounds: LogicalRect,
        target_x: f64,
    ) -> Option<(OutputId, &OutputRecord)> {
        self.active_outputs()
            .filter(|&(id, record)| {
                id != src_id && record.spec.logical_bounds.x >= src_bounds.right()
            })
            .min_by(|(_, a), (_, b)| {
                let da = horizontal_distance_to_span(target_x, a.spec.logical_bounds);
                let db = horizontal_distance_to_span(target_x, b.spec.logical_bounds);
                da.total_cmp(&db)
            })
    }

    fn find_active_output_left_of(
        &self,
        src_id: OutputId,
        src_bounds: LogicalRect,
        target_x: f64,
    ) -> Option<(OutputId, &OutputRecord)> {
        self.active_outputs()
            .filter(|&(id, record)| {
                id != src_id && record.spec.logical_bounds.right() <= src_bounds.x
            })
            .min_by(|(_, a), (_, b)| {
                let da = horizontal_distance_to_span(target_x, a.spec.logical_bounds);
                let db = horizontal_distance_to_span(target_x, b.spec.logical_bounds);
                da.total_cmp(&db)
            })
    }
}

/// Places a secondary output immediately to the right of `primary`, vertically centered.
const fn centered_right_bounds(
    primary: LogicalRect,
    secondary_w: i32,
    secondary_h: i32,
) -> LogicalRect {
    let centered_y = primary
        .y
        .saturating_add(primary.h.saturating_sub(secondary_h) / 2);
    LogicalRect::new(primary.right(), centered_y, secondary_w, secondary_h)
}

/// Clamps `point` inside visible logical pixel bounds `[x, right - 1]` x `[y, bottom - 1]`.
///
/// Always clamps `y <= rect.bottom() - 1` so rounding to integer pixel coordinates never places
/// the cursor hotspot at `rect.bottom()` (which would push the entire cursor sprite off the
/// bottom edge of the display). When `allow_right_seam_subpixel` is `true` (an active output
/// sits immediately to the right of `rect`), `x` may accumulate sub-pixel motion up to
/// `rect.right().next_down()` so slow pointer steps never stall before crossing the vertical seam;
/// otherwise outer right edges clamp strictly to `rect.right() - 1`.
fn clamp_point_to_rect(
    point: LogicalPoint,
    rect: LogicalRect,
    allow_right_seam_subpixel: bool,
) -> LogicalPoint {
    let min_x = f64::from(rect.x);
    let max_x = if allow_right_seam_subpixel {
        f64::from(rect.right()).next_down().max(min_x)
    } else {
        f64::from(rect.right().saturating_sub(1)).max(min_x)
    };
    let min_y = f64::from(rect.y);
    let max_y = f64::from(rect.bottom().saturating_sub(1)).max(min_y);

    LogicalPoint::new(point.x.clamp(min_x, max_x), point.y.clamp(min_y, max_y))
}

fn horizontal_distance_to_span(x: f64, rect: LogicalRect) -> f64 {
    let left = f64::from(rect.x);
    let right = f64::from(rect.right());
    if x < left {
        left - x
    } else if x >= right {
        x - right
    } else {
        0.0
    }
}

fn squared_distance_to_rect(point: LogicalPoint, rect: LogicalRect) -> f64 {
    let clamped = clamp_point_to_rect(point, rect, false);
    let dx = point.x - clamped.x;
    let dy = point.y - clamped.y;
    dx * dx + dy * dy
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
mod tests {
    use super::*;

    const EPS: f64 = 1e-6;

    #[test]
    fn preset_topologies_have_expected_bounds_and_bounding_sizes() {
        let hw = Topology::hardware_default();
        assert_eq!(hw.len(), 2);
        assert_eq!(hw.total_bounding_size(), LogicalSize::new(4480, 1440));
        let (primary_id, primary) = hw.output_by_role(MonitorRole::Primary).unwrap();
        let (secondary_id, secondary) = hw.output_by_role(MonitorRole::Secondary).unwrap();
        assert_eq!(primary.spec.connector, "DP-1");
        assert_eq!(primary.spec.edid_id, "GSM5C7C");
        assert_eq!(
            primary.spec.logical_bounds,
            LogicalRect::new(0, 0, 2560, 1440)
        );
        assert_eq!(primary.spec.refresh_mhz, 240_000);
        assert_eq!(secondary.spec.connector, "HDMI-A-1");
        assert_eq!(secondary.spec.edid_id, "9987");
        assert_eq!(
            secondary.spec.logical_bounds,
            LogicalRect::new(2560, 180, 1920, 1080)
        );
        assert_eq!(secondary.spec.refresh_mhz, 100_000);
        assert_eq!(hw.other_output(primary_id).unwrap().0, secondary_id);
        assert_eq!(hw.other_output(secondary_id).unwrap().0, primary_id);
        assert_eq!(hw.output_by_edid("GSM5C7C").unwrap().0, primary_id);
        assert_eq!(
            hw.output_at(LogicalPoint::new(3000.0, 500.0)).unwrap().0,
            secondary_id
        );
        // Top and bottom dead-space regions outside centered HDMI-A-1 are not inside any output.
        assert!(hw.output_at(LogicalPoint::new(3000.0, 100.0)).is_none());
        assert!(hw.output_at(LogicalPoint::new(3000.0, 1300.0)).is_none());

        let dev = Topology::nested_dev();
        assert_eq!(dev.len(), 2);
        assert_eq!(dev.total_bounding_size(), LogicalSize::new(2240, 720));
        let (_, dev_primary) = dev.output_by_role(MonitorRole::Primary).unwrap();
        let (_, dev_secondary) = dev.output_by_role(MonitorRole::Secondary).unwrap();
        assert_eq!(
            dev_primary.spec.logical_bounds,
            LogicalRect::new(0, 0, 1280, 720)
        );
        assert_eq!(
            dev_secondary.spec.logical_bounds,
            LogicalRect::new(1280, 90, 960, 540)
        );
    }

    #[test]
    fn empty_topology_behaves_safely() {
        let empty = Topology::new();
        assert!(empty.is_empty());
        assert_eq!(empty.total_bounding_size(), LogicalSize::new(0, 0));
        let res =
            empty.map_cursor_move(LogicalPoint::new(10.0, 20.0), LogicalPoint::new(30.0, 40.0));
        assert_eq!(res.output, None);
        assert_eq!(res.crossed_seam, None);
        assert!((res.position.x - 10.0).abs() < EPS);
        assert!((res.position.y - 20.0).abs() < EPS);
    }

    #[test]
    fn rejects_invalid_output_dimensions() {
        let mut topo = Topology::new();
        let err = topo
            .add_output(MonitorSpec {
                role: MonitorRole::Primary,
                connector: String::from("DP-1"),
                edid_id: String::from("TEST"),
                logical_bounds: LogicalRect::new(0, 0, 0, 1080),
                refresh_mhz: 60_000,
            })
            .unwrap_err();
        assert_eq!(
            err,
            CoreError::InvalidOutputDimensions {
                width: 0,
                height: 1080
            }
        );
    }

    #[test]
    fn hardware_default_seam_crossing_top_center_and_bottom_strips() {
        let topo = Topology::hardware_default();
        let (dp_id, dp) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let (hdmi_id, hdmi) = topo.output_by_role(MonitorRole::Secondary).unwrap();

        // Top strip on DP-1 (y = 60 < secondary.y = 180): 180 + (60/1440)*1080 = 225.
        let top_right = topo.map_cursor_move(
            LogicalPoint::new(2558.0, 60.0),
            LogicalPoint::new(2564.0, 60.0),
        );
        assert_eq!(top_right.output, Some(hdmi_id));
        assert_eq!(top_right.crossed_seam, Some((dp_id, hdmi_id)));
        assert!((top_right.position.x - 2564.0).abs() < EPS);
        assert!((top_right.position.y - 225.0).abs() < EPS);
        assert!(hdmi.spec.logical_bounds.contains_point(top_right.position));

        // Roundtrip from top strip back to DP-1 restores exact y = 60.
        let top_left = topo.map_cursor_move(
            LogicalPoint::new(2564.0, 225.0),
            LogicalPoint::new(2558.0, 225.0),
        );
        assert_eq!(top_left.output, Some(dp_id));
        assert_eq!(top_left.crossed_seam, Some((hdmi_id, dp_id)));
        assert!((top_left.position.y - 60.0).abs() < EPS);
        assert!(dp.spec.logical_bounds.contains_point(top_left.position));

        // Exact vertical center: y = 720 -> 180 + 0.5*1080 = 720 (zero vertical shift at center).
        let mid_right = topo.map_cursor_move(
            LogicalPoint::new(2555.0, 720.0),
            LogicalPoint::new(2565.0, 720.0),
        );
        assert_eq!(mid_right.output, Some(hdmi_id));
        assert_eq!(mid_right.crossed_seam, Some((dp_id, hdmi_id)));
        assert!((mid_right.position.x - 2565.0).abs() < EPS);
        assert!((mid_right.position.y - 720.0).abs() < EPS);

        // Bottom strip on DP-1 (y = 1300 >= secondary.bottom() = 1260): 180 + 975 = 1155.
        let bottom_strip_right = topo.map_cursor_move(
            LogicalPoint::new(2558.0, 1300.0),
            LogicalPoint::new(2564.0, 1300.0),
        );
        assert_eq!(bottom_strip_right.output, Some(hdmi_id));
        assert_eq!(bottom_strip_right.crossed_seam, Some((dp_id, hdmi_id)));
        assert!((bottom_strip_right.position.x - 2564.0).abs() < EPS);
        assert!((bottom_strip_right.position.y - 1155.0).abs() < EPS);
        assert!(
            hdmi.spec
                .logical_bounds
                .contains_point(bottom_strip_right.position)
        );

        // Very top (y = 0) and very bottom (y = 1439) map strictly inside HDMI-A-1 [180, 1260).
        let top_edge = topo.map_cursor_move(
            LogicalPoint::new(2559.0, 0.0),
            LogicalPoint::new(2561.0, 0.0),
        );
        assert!((top_edge.position.y - 180.0).abs() < EPS);
        assert!(hdmi.spec.logical_bounds.contains_point(top_edge.position));

        let bottom_edge = topo.map_cursor_move(
            LogicalPoint::new(2559.0, 1439.0),
            LogicalPoint::new(2561.0, 1439.0),
        );
        assert_eq!(bottom_edge.output, Some(hdmi_id));
        assert_eq!(bottom_edge.crossed_seam, Some((dp_id, hdmi_id)));
        assert!(
            hdmi.spec
                .logical_bounds
                .contains_point(bottom_edge.position)
        );

        // Crossing back HDMI-A-1 -> DP-1 from y = 1155 restores exact y = 1300.
        let back_left = topo.map_cursor_move(
            LogicalPoint::new(2564.0, 1155.0),
            LogicalPoint::new(2558.0, 1155.0),
        );
        assert_eq!(back_left.output, Some(dp_id));
        assert_eq!(back_left.crossed_seam, Some((hdmi_id, dp_id)));
        assert!((back_left.position.x - 2558.0).abs() < EPS);
        assert!((back_left.position.y - 1300.0).abs() < EPS);
        assert!(dp.spec.logical_bounds.contains_point(back_left.position));
    }

    #[test]
    fn nested_dev_seam_crossing_all_strips_and_top_bottom_dead_space_clamp() {
        let topo = Topology::nested_dev();
        let (dp_id, dp) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let (hdmi_id, hdmi) = topo.output_by_role(MonitorRole::Secondary).unwrap();

        // Top strip on nested_dev (y = 40 < 90): 90 + (40/720)*540 = 120.
        let top_right = topo.map_cursor_move(
            LogicalPoint::new(1278.0, 40.0),
            LogicalPoint::new(1284.0, 40.0),
        );
        assert_eq!(top_right.output, Some(hdmi_id));
        assert_eq!(top_right.crossed_seam, Some((dp_id, hdmi_id)));
        assert!((top_right.position.y - 120.0).abs() < EPS);
        assert!(hdmi.spec.logical_bounds.contains_point(top_right.position));

        let top_left = topo.map_cursor_move(
            LogicalPoint::new(1284.0, 120.0),
            LogicalPoint::new(1276.0, 120.0),
        );
        assert_eq!(top_left.output, Some(dp_id));
        assert_eq!(top_left.crossed_seam, Some((hdmi_id, dp_id)));
        assert!((top_left.position.y - 40.0).abs() < EPS);

        // Center (y = 360 -> 360).
        let center_right = topo.map_cursor_move(
            LogicalPoint::new(1278.0, 360.0),
            LogicalPoint::new(1284.0, 360.0),
        );
        assert!((center_right.position.y - 360.0).abs() < EPS);

        // Bottom strip on nested_dev (y = 640 >= 630): 90 + (640/720)*540 = 570.
        let bottom_right = topo.map_cursor_move(
            LogicalPoint::new(1278.0, 640.0),
            LogicalPoint::new(1284.0, 640.0),
        );
        assert_eq!(bottom_right.output, Some(hdmi_id));
        assert_eq!(bottom_right.crossed_seam, Some((dp_id, hdmi_id)));
        assert!((bottom_right.position.x - 1284.0).abs() < EPS);
        assert!((bottom_right.position.y - 570.0).abs() < EPS);
        assert!(
            hdmi.spec
                .logical_bounds
                .contains_point(bottom_right.position)
        );

        // Crossing back HDMI-A-1 -> DP-1 restores y = 640.
        let bottom_left = topo.map_cursor_move(
            LogicalPoint::new(1284.0, 570.0),
            LogicalPoint::new(1276.0, 570.0),
        );
        assert_eq!(bottom_left.output, Some(dp_id));
        assert_eq!(bottom_left.crossed_seam, Some((hdmi_id, dp_id)));
        assert!((bottom_left.position.x - 1276.0).abs() < EPS);
        assert!((bottom_left.position.y - 640.0).abs() < EPS);
        assert!(dp.spec.logical_bounds.contains_point(bottom_left.position));

        // Moving above centered HDMI-A-1 into top dead space clamps to y = 90.
        let clamp_top = topo.map_cursor_move(
            LogicalPoint::new(1600.0, 95.0),
            LogicalPoint::new(1600.0, 10.0),
        );
        assert_eq!(clamp_top.output, Some(hdmi_id));
        assert_eq!(clamp_top.crossed_seam, None);
        assert!(hdmi.spec.logical_bounds.contains_point(clamp_top.position));
        assert!((clamp_top.position.y - 90.0).abs() < EPS);

        // Moving below centered HDMI-A-1 into bottom dead space clamps strictly below 630.
        let clamp_bottom = topo.map_cursor_move(
            LogicalPoint::new(1600.0, 625.0),
            LogicalPoint::new(1600.0, 700.0),
        );
        assert_eq!(clamp_bottom.output, Some(hdmi_id));
        assert_eq!(clamp_bottom.crossed_seam, None);
        assert!(
            hdmi.spec
                .logical_bounds
                .contains_point(clamp_bottom.position)
        );
        assert!(clamp_bottom.position.y < 630.0);
    }

    #[test]
    fn dpms_parking_preserves_bounds_and_keeps_cursor_on_active_output() {
        let mut topo = Topology::hardware_default();
        let (dp_id, _) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let (hdmi_id, _) = topo.output_by_role(MonitorRole::Secondary).unwrap();
        let original_hdmi_bounds = topo.get(hdmi_id).unwrap().spec.logical_bounds;

        topo.set_presence(hdmi_id, OutputPresence::DpmsParked)
            .unwrap();
        let hdmi_after = topo.get(hdmi_id).unwrap();
        assert_eq!(hdmi_after.presence, OutputPresence::DpmsParked);
        assert_eq!(hdmi_after.spec.logical_bounds, original_hdmi_bounds);

        // Cursor does not wander onto a parked monitor.
        let move_right = topo.map_cursor_move(
            LogicalPoint::new(2555.0, 500.0),
            LogicalPoint::new(2600.0, 500.0),
        );
        assert_eq!(move_right.output, Some(dp_id));
        assert_eq!(move_right.crossed_seam, None);
        assert!(move_right.position.x < 2560.0);
    }

    #[test]
    fn usable_bounds_defaults_to_logical_bounds_and_clamps_inside_output() {
        let mut topo = Topology::hardware_default();
        let (dp_id, dp) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let (hdmi_id, hdmi) = topo.output_by_role(MonitorRole::Secondary).unwrap();

        assert_eq!(dp.usable_bounds, dp.spec.logical_bounds);
        assert_eq!(hdmi.usable_bounds, hdmi.spec.logical_bounds);

        // Normal 32px top bar on HDMI-A-1 (y = 180 -> 212, h = 1080 -> 1048).
        let set = topo
            .set_usable_bounds(hdmi_id, LogicalRect::new(2560, 212, 1920, 1048))
            .unwrap();
        assert_eq!(set, LogicalRect::new(2560, 212, 1920, 1048));
        assert_eq!(topo.get(hdmi_id).unwrap().usable_bounds, set);

        // Over-sized rect extending beyond all 4 edges clamps strictly inside spec.logical_bounds.
        let clamped = topo
            .set_usable_bounds(dp_id, LogicalRect::new(-100, -50, 4000, 3000))
            .unwrap();
        assert_eq!(clamped, LogicalRect::new(0, 0, 2560, 1440));

        // Disjoint / empty rect returns InvalidOutputDimensions without corrupting usable_bounds.
        let err = topo
            .set_usable_bounds(hdmi_id, LogicalRect::new(0, 0, 100, 100))
            .unwrap_err();
        assert_eq!(
            err,
            CoreError::InvalidOutputDimensions {
                width: 0,
                height: 0
            }
        );
        assert_eq!(topo.get(hdmi_id).unwrap().usable_bounds, set);

        // Selectors match role, connector, and EDID.
        assert_eq!(topo.resolve_output_selector("primary").unwrap().0, dp_id);
        assert_eq!(
            topo.resolve_output_selector("SECONDARY").unwrap().0,
            hdmi_id
        );
        assert_eq!(topo.resolve_output_selector("DP-1").unwrap().0, dp_id);
        assert_eq!(topo.resolve_output_selector("HDMI-A-1").unwrap().0, hdmi_id);
        assert_eq!(topo.resolve_output_selector("9987").unwrap().0, hdmi_id);
        assert!(topo.resolve_output_selector("NONEXISTENT").is_none());
    }

    #[test]
    fn outer_bottom_and_right_edges_clamp_to_last_visible_pixel_never_offscreen() {
        let topo = Topology::hardware_default();
        let (dp_id, dp) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let (hdmi_id, hdmi) = topo.output_by_role(MonitorRole::Secondary).unwrap();

        // Bottom edge of DP-1 (0..1440): clamps to 1439.0 so rounding NEVER reaches 1440.
        let dp_bottom = topo.map_cursor_move(
            LogicalPoint::new(1000.0, 1430.0),
            LogicalPoint::new(1000.0, 1500.0),
        );
        assert_eq!(dp_bottom.output, Some(dp_id));
        assert_eq!(dp_bottom.crossed_seam, None);
        assert!((dp_bottom.position.y - 1439.0).abs() < EPS);
        assert!((dp_bottom.position.y.round() - 1439.0).abs() < EPS);
        assert!(dp.spec.logical_bounds.contains_point(dp_bottom.position));

        // Bottom edge of HDMI-A-1 (180..1260): clamps to 1259.0 (NEVER 1260 or DP-1's 1440).
        let hdmi_bottom = topo.map_cursor_move(
            LogicalPoint::new(3500.0, 1250.0),
            LogicalPoint::new(3500.0, 1400.0),
        );
        assert_eq!(hdmi_bottom.output, Some(hdmi_id));
        assert_eq!(hdmi_bottom.crossed_seam, None);
        assert!((hdmi_bottom.position.y - 1259.0).abs() < EPS);
        assert!((hdmi_bottom.position.y.round() - 1259.0).abs() < EPS);
        assert!(
            hdmi.spec
                .logical_bounds
                .contains_point(hdmi_bottom.position)
        );

        // Outer right edge of HDMI-A-1 (2560..4480): clamps to 4479.0 so rounding NEVER reaches 4480.
        let hdmi_right = topo.map_cursor_move(
            LogicalPoint::new(4470.0, 600.0),
            LogicalPoint::new(4600.0, 600.0),
        );
        assert_eq!(hdmi_right.output, Some(hdmi_id));
        assert!((hdmi_right.position.x - 4479.0).abs() < EPS);
        assert!((hdmi_right.position.x.round() - 4479.0).abs() < EPS);

        // Crossing bottom edge DP-1 (y=1439) -> HDMI-A-1 lands <= 1259.0 (never 1259.999.../1260).
        let bottom_seam = topo.map_cursor_move(
            LogicalPoint::new(2559.0, 1439.0),
            LogicalPoint::new(2560.5, 1439.5),
        );
        assert_eq!(bottom_seam.output, Some(hdmi_id));
        assert_eq!(bottom_seam.crossed_seam, Some((dp_id, hdmi_id)));
        assert!(bottom_seam.position.y <= 1259.0);
        assert!(bottom_seam.position.y.round() <= 1259.0);

        // Slow sub-pixel motion across the internal DP-1 -> HDMI-A-1 seam never stalls at 2559.0.
        let mut pos = LogicalPoint::new(2559.0, 720.0);
        let mut crossed = false;
        for _ in 0..5 {
            let res = topo.map_cursor_move(pos, LogicalPoint::new(pos.x + 0.4, pos.y));
            pos = res.position;
            if res.crossed_seam == Some((dp_id, hdmi_id)) {
                crossed = true;
                assert_eq!(res.output, Some(hdmi_id));
                break;
            }
        }
        assert!(
            crossed,
            "sub-pixel motion must cross internal vertical seam"
        );
    }
}
