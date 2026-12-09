//! Resolution-independent window memory model and initial placement resolver.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::config::{RuleMode, WindowRule};
use crate::error::CoreError;
use crate::geometry::{LogicalRect, LogicalSize, NormalizedRect, SnapPreset, snap_rect};
use crate::ids::{MonitorRole, OutputId, WindowId};
use crate::topology::{OutputRecord, Topology};
use crate::window::{WindowArena, WindowMode, WindowRecord};

/// Pixel offset applied per overlapping floating instance of the same `app_id`.
pub const FLOATING_CASCADE_OFFSET_PX: i32 = 24;

/// Separator between `app_id` and `xdg-toplevel-tag-v1` tag in `window_memory.json` keys.
pub const MEMORY_TAG_SEPARATOR: &str = "::";

/// Builds the canonical `window_memory.json` lookup/storage key for `(app_id, tag)`.
///
/// Backwards-compatible: when `tag` is `None` or empty/whitespace-only, returns `app_id`
/// verbatim; when a non-empty tag is present, returns `"{app_id}::{tag}"` so distinct roles
/// within one application (e.g. main window vs `PiP` vs `DevTools`) never collide.
#[must_use]
pub fn format_memory_key(app_id: &str, tag: Option<&str>) -> String {
    match tag.map(str::trim).filter(|t| !t.is_empty()) {
        Some(tag) => format!("{app_id}{MEMORY_TAG_SEPARATOR}{tag}"),
        None => app_id.to_owned(),
    }
}

/// Default floating dimensions for dialogs without a client-provided preferred size.
pub const DEFAULT_DIALOG_SIZE: LogicalSize = LogicalSize::new(560, 360);

/// Maximum cascade steps to guarantee bounded termination in tight work areas.
const MAX_CASCADE_STEPS: usize = 64;

/// Presentation mode persisted in `window_memory.json`.
///
/// Explicitly excludes [`WindowMode::Fullscreen`] so games or fullscreen videos never
/// persist sticky fullscreen entries across launches.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistedMode {
    /// Free-floating window restored via [`WindowMemoryEntry::floating`].
    Floating,
    /// Snapped to a [`SnapPreset`] within the output's `usable_bounds`.
    Snapped(SnapPreset),
    /// Maximized to the output's `usable_bounds`.
    Maximized,
}

impl PersistedMode {
    /// Converts a runtime [`WindowMode`] into a [`PersistedMode`].
    ///
    /// Returns `None` for [`WindowMode::Fullscreen`], which is never persisted.
    #[must_use]
    pub const fn from_window_mode(mode: WindowMode) -> Option<Self> {
        match mode {
            WindowMode::Floating(_) => Some(Self::Floating),
            WindowMode::Snapped(SnapPreset::Maximize) | WindowMode::Maximized => {
                Some(Self::Maximized)
            }
            WindowMode::Snapped(preset) => Some(Self::Snapped(preset)),
            WindowMode::Fullscreen { .. } => None,
        }
    }

    /// Converts this persisted mode back into a runtime [`WindowMode`].
    #[must_use]
    pub const fn to_window_mode(self, floating_rect: LogicalRect) -> WindowMode {
        match self {
            Self::Floating => WindowMode::Floating(floating_rect),
            Self::Snapped(SnapPreset::Maximize) | Self::Maximized => WindowMode::Maximized,
            Self::Snapped(preset) => WindowMode::Snapped(preset),
        }
    }
}

/// Persisted placement entry for a single Wayland `app_id`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowMemoryEntry {
    /// Stable `EDID` identifier of the owning output (e.g. `"GSM5C7C"`, `"9987"`).
    pub output_edid: String,
    /// Last persisted presentation mode (never `Fullscreen`).
    pub mode: PersistedMode,
    /// Last floating rectangle normalized relative to the owning output's `usable_bounds`.
    pub floating: NormalizedRect,
}

const fn default_schema_version() -> u32 {
    WindowMemoryStore::CURRENT_VERSION
}

/// Deterministic in-memory store for `window_memory.json`.
///
/// Backed by a [`BTreeMap`] so serialized JSON keys remain stably sorted across saves.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowMemoryStore {
    /// File format version for forward-compatible schema evolution.
    #[serde(default = "default_schema_version")]
    pub version: u32,
    /// Per-`app_id` remembered placements sorted by `app_id`.
    #[serde(default)]
    pub entries: BTreeMap<String, WindowMemoryEntry>,
}

impl Default for WindowMemoryStore {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowMemoryStore {
    /// Current JSON persistence schema version.
    pub const CURRENT_VERSION: u32 = 1;

    /// Creates an empty [`WindowMemoryStore`] at [`Self::CURRENT_VERSION`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            version: Self::CURRENT_VERSION,
            entries: BTreeMap::new(),
        }
    }

    /// Returns the number of remembered `app_id` entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no `app_id` entries are stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Looks up the remembered entry for `app_id` (exact match first, then ASCII case-insensitive).
    #[must_use]
    pub fn get(&self, app_id: &str) -> Option<&WindowMemoryEntry> {
        self.entries.get(app_id).or_else(|| {
            self.entries
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(app_id))
                .map(|(_, entry)| entry)
        })
    }

    /// Looks up the remembered entry for `(app_id, tag)` using [`format_memory_key`].
    ///
    /// When `tag` is `None` or blank, matches the legacy plain `app_id` key. When `tag` is
    /// present, matches only the tagged key (`"{app_id}::{tag}"`) so main windows, `PiP` popouts,
    /// and `DevTools` never collide.
    #[must_use]
    pub fn get_for_window(&self, app_id: &str, tag: Option<&str>) -> Option<&WindowMemoryEntry> {
        let key = format_memory_key(app_id, tag);
        self.get(&key)
    }

    /// Inserts or replaces the remembered entry for `app_id`.
    pub fn upsert(&mut self, app_id: impl Into<String>, entry: WindowMemoryEntry) {
        self.entries.insert(app_id.into(), entry);
    }

    /// Removes the remembered entry for `app_id` (exact match first, then ASCII case-insensitive),
    /// returning it if it existed.
    pub fn forget(&mut self, app_id: &str) -> Option<WindowMemoryEntry> {
        if let Some(removed) = self.entries.remove(app_id) {
            return Some(removed);
        }
        let matching_key = self
            .entries
            .keys()
            .find(|key| key.eq_ignore_ascii_case(app_id))
            .cloned()?;
        self.entries.remove(&matching_key)
    }

    /// Iterates over all `(app_id, entry)` pairs in deterministic sorted order.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &WindowMemoryEntry)> {
        self.entries.iter()
    }

    /// Records a managed window's current output, mode, and normalized floating bounds.
    ///
    /// Returns `true` if the store changed and should be scheduled for debounced persistence.
    /// Dialog windows, windows without an `app_id`, and fullscreen windows are ignored.
    /// Existing keys differing only in ASCII case are updated in place to avoid duplicate entries.
    pub fn record_window(&mut self, record: &WindowRecord, topology: &Topology) -> bool {
        self.record_window_with_tag(record, None, topology)
    }

    /// Variant of [`Self::record_window`] incorporating an optional `xdg-toplevel-tag-v1` tag
    /// into the persistence key via [`format_memory_key`].
    pub fn record_window_with_tag(
        &mut self,
        record: &WindowRecord,
        tag: Option<&str>,
        topology: &Topology,
    ) -> bool {
        if record.is_dialog {
            return false;
        }
        let Some(app_id) = record.app_id.as_deref().filter(|id| !id.is_empty()) else {
            return false;
        };
        let Some(mode) = PersistedMode::from_window_mode(record.mode) else {
            return false;
        };
        let Some(output) = topology.get(record.output) else {
            return false;
        };

        let floating =
            NormalizedRect::from_logical_rect(record.floating_rect, output.usable_bounds);
        let next = WindowMemoryEntry {
            output_edid: output.spec.edid_id.clone(),
            mode,
            floating,
        };

        let key = format_memory_key(app_id, tag);
        let storage_key = if self.entries.contains_key(&key) {
            key
        } else {
            self.entries
                .keys()
                .find(|existing| existing.eq_ignore_ascii_case(&key))
                .cloned()
                .unwrap_or(key)
        };

        if self.entries.get(&storage_key) == Some(&next) {
            return false;
        }
        self.entries.insert(storage_key, next);
        true
    }

    /// Serializes this store into deterministic pretty-printed JSON.
    pub fn to_json_pretty(&self) -> Result<String, CoreError> {
        serde_json::to_string_pretty(self).map_err(|err| CoreError::JsonCodec(err.to_string()))
    }

    /// Parses a [`WindowMemoryStore`] from a JSON string.
    pub fn from_json_str(input: &str) -> Result<Self, CoreError> {
        serde_json::from_str(input).map_err(|err| CoreError::JsonCodec(err.to_string()))
    }
}

/// Inputs describing a newly mapping toplevel window for [`resolve_initial_placement`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlacementRequest<'a> {
    /// Wayland `xdg_toplevel` `app_id`, if provided by the client.
    pub app_id: Option<&'a str>,
    /// Wayland `xdg_toplevel` `title`, if provided by the client.
    pub title: Option<&'a str>,
    /// `true` for transient child dialogs (`parent.is_some()`) or fixed-size dialogs (`min == max`).
    pub is_dialog: bool,
    /// Client-requested preferred logical size (e.g. fixed dialog size), if known.
    pub preferred_size: Option<LogicalSize>,
    /// Parent window handle when this is a transient child dialog.
    pub parent_window: Option<WindowId>,
    /// Currently active output (under pointer or focused window).
    pub active_output: OutputId,
}

/// Precedence tier that determined an [`InitialPlacement`].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum PlacementSource {
    /// Transient or fixed-size dialog centered over parent (or active output).
    Dialog,
    /// Static `[[window_rules]]` entry from `config.toml`.
    WindowRule,
    /// Remembered entry from `window_memory.json`.
    Memory,
    /// Unseen application default floating inset.
    DefaultFloating,
}

/// Resolved initial geometry and presentation mode for a newly mapping window.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct InitialPlacement {
    /// Output assigned to the window.
    pub output: OutputId,
    /// Resolved presentation mode (`Floating`, `Snapped`, or `Maximized`).
    pub mode: WindowMode,
    /// Preserved floating rectangle (matches `effective_rect` when floating).
    pub floating_rect: LogicalRect,
    /// Effective initial logical rectangle for `xdg_toplevel::configure`.
    pub effective_rect: LogicalRect,
    /// Precedence tier that produced this placement.
    pub source: PlacementSource,
}

/// Resolves initial window placement using the canonical 5-step Phase 2 precedence:
///
/// 1. **Dialogs (`is_dialog`)**: centered floating over parent window (or active output's
///    `usable_bounds`), never persisted.
/// 2. **Static `[[window_rules]]`**: first matching rule applies unless `rule.remember == true`
///    and a memory entry already exists for `app_id`.
/// 3. **Existing [`WindowMemoryStore`] entry**: resolves output by `output_edid` (falling back
///    to `active_output`), materializes `NormalizedRect` inside `usable_bounds`, restores mode.
/// 4. **Unseen app**: floating at [`NormalizedRect::DEFAULT_FLOATING`] on `active_output`.
/// 5. **Floating cascade**: if resolved mode is `Floating` and another floating window with the
///    same `app_id` occupies the same `(x, y)` on that output, shifts by `(+24, +24)` px per
///    overlapping instance clamped inside `usable_bounds`.
pub fn resolve_initial_placement(
    request: &PlacementRequest<'_>,
    topology: &Topology,
    windows: &WindowArena,
    memory: &WindowMemoryStore,
    rules: &[WindowRule],
    split_gap_px: i32,
) -> Result<InitialPlacement, CoreError> {
    resolve_initial_placement_with_tag(
        request,
        None,
        topology,
        windows,
        memory,
        rules,
        split_gap_px,
    )
}

/// Variant of [`resolve_initial_placement`] incorporating an optional `xdg-toplevel-tag-v1` tag
/// when looking up `window_memory.json` entries (backwards-compatible when `tag` is `None`).
pub fn resolve_initial_placement_with_tag(
    request: &PlacementRequest<'_>,
    tag: Option<&str>,
    topology: &Topology,
    windows: &WindowArena,
    memory: &WindowMemoryStore,
    rules: &[WindowRule],
    split_gap_px: i32,
) -> Result<InitialPlacement, CoreError> {
    let (active_id, active_rec) = resolve_active_output(topology, request.active_output)?;

    // Step 1: Dialogs always float centered over parent (or active output) and skip persistence.
    if request.is_dialog {
        return Ok(resolve_dialog_placement(
            request,
            topology,
            windows,
            active_id,
            active_rec,
            split_gap_px,
        ));
    }

    let existing_memory = request.app_id.and_then(|id| memory.get_for_window(id, tag));
    let matching_rule = rules
        .iter()
        .find(|rule| rule.matches(request.app_id, request.title));

    // Step 2 -> Step 3 -> Step 4.
    let (target_id, target_rec, persisted_mode, mut floating_rect, source) = if let Some(rule) =
        matching_rule
        && !(rule.remember && existing_memory.is_some())
    {
        let (out_id, out_rec) = rule
            .output
            .as_deref()
            .and_then(|sel| topology.resolve_output_selector(sel))
            .unwrap_or((active_id, active_rec));
        let rect = materialize_floating(
            rule.rect.unwrap_or(NormalizedRect::DEFAULT_FLOATING),
            out_rec.usable_bounds,
        );
        let mode = rule
            .mode
            .map_or(PersistedMode::Floating, RuleMode::to_persisted_mode);
        (out_id, out_rec, mode, rect, PlacementSource::WindowRule)
    } else if let Some(entry) = existing_memory {
        let (out_id, out_rec) = topology
            .output_by_edid(&entry.output_edid)
            .unwrap_or((active_id, active_rec));
        let rect = materialize_floating(entry.floating, out_rec.usable_bounds);
        (out_id, out_rec, entry.mode, rect, PlacementSource::Memory)
    } else {
        let rect = materialize_floating(NormalizedRect::DEFAULT_FLOATING, active_rec.usable_bounds);
        (
            active_id,
            active_rec,
            PersistedMode::Floating,
            rect,
            PlacementSource::DefaultFloating,
        )
    };

    // Step 5: Cascade overlapping same-app_id floating instances by (+24, +24)px inside usable_bounds.
    if persisted_mode == PersistedMode::Floating
        && let Some(app_id) = request.app_id.filter(|id| !id.is_empty())
    {
        floating_rect = cascade_floating_rect(
            floating_rect,
            target_rec.usable_bounds,
            target_id,
            app_id,
            windows,
        );
    }

    let mode = persisted_mode.to_window_mode(floating_rect);
    let effective_rect = match mode {
        WindowMode::Floating(r) => r,
        WindowMode::Snapped(preset) => snap_rect(target_rec.usable_bounds, preset, split_gap_px),
        WindowMode::Maximized => target_rec.usable_bounds,
        WindowMode::Fullscreen { .. } => target_rec.spec.logical_bounds,
    };

    Ok(InitialPlacement {
        output: target_id,
        mode,
        floating_rect,
        effective_rect,
        source,
    })
}

fn resolve_active_output(
    topology: &Topology,
    active_output: OutputId,
) -> Result<(OutputId, &OutputRecord), CoreError> {
    topology
        .get(active_output)
        .map(|rec| (active_output, rec))
        .or_else(|| topology.output_by_role(MonitorRole::Primary))
        .or_else(|| topology.iter().next())
        .ok_or(CoreError::EmptyTopology)
}

fn resolve_dialog_placement(
    request: &PlacementRequest<'_>,
    topology: &Topology,
    windows: &WindowArena,
    active_id: OutputId,
    active_rec: &OutputRecord,
    split_gap_px: i32,
) -> InitialPlacement {
    let (target_id, target_rec, container) = request
        .parent_window
        .and_then(|parent_id| windows.get(parent_id))
        .and_then(|parent_rec| {
            topology.get(parent_rec.output).map(|out_rec| {
                let parent_rect = parent_rec.effective_rect_on(out_rec, split_gap_px);
                (parent_rec.output, out_rec, parent_rect)
            })
        })
        .unwrap_or((active_id, active_rec, active_rec.usable_bounds));

    let desired_size = request
        .preferred_size
        .filter(|size| size.is_valid())
        .unwrap_or(DEFAULT_DIALOG_SIZE);
    let clamped_size = LogicalSize::new(
        desired_size.w.min(target_rec.usable_bounds.w).max(1),
        desired_size.h.min(target_rec.usable_bounds.h).max(1),
    );
    let rect = LogicalRect::centered_in(clamped_size, container)
        .clamp_position_within(target_rec.usable_bounds);

    InitialPlacement {
        output: target_id,
        mode: WindowMode::Floating(rect),
        floating_rect: rect,
        effective_rect: rect,
        source: PlacementSource::Dialog,
    }
}

fn materialize_floating(norm: NormalizedRect, usable_bounds: LogicalRect) -> LogicalRect {
    let raw = norm.to_logical_rect(usable_bounds);
    let valid = if raw.size().is_valid() {
        raw
    } else {
        NormalizedRect::DEFAULT_FLOATING.to_logical_rect(usable_bounds)
    };
    valid.clamp_position_within(usable_bounds)
}

fn cascade_floating_rect(
    initial: LogicalRect,
    usable_bounds: LogicalRect,
    target_output: OutputId,
    app_id: &str,
    windows: &WindowArena,
) -> LogicalRect {
    let mut candidate = initial.clamp_position_within(usable_bounds);

    for _ in 0..MAX_CASCADE_STEPS {
        let overlaps_existing = windows.windows_on_output(target_output).any(|(_, rec)| {
            if rec.is_dialog {
                return false;
            }
            if !rec
                .app_id
                .as_deref()
                .is_some_and(|existing| existing.eq_ignore_ascii_case(app_id))
            {
                return false;
            }
            matches!(rec.mode, WindowMode::Floating(existing) if existing.x == candidate.x && existing.y == candidate.y)
        });

        if !overlaps_existing {
            break;
        }

        let shifted = LogicalRect::new(
            candidate.x.saturating_add(FLOATING_CASCADE_OFFSET_PX),
            candidate.y.saturating_add(FLOATING_CASCADE_OFFSET_PX),
            candidate.w,
            candidate.h,
        )
        .clamp_position_within(usable_bounds);

        if shifted == candidate {
            break;
        }
        candidate = shifted;
    }

    candidate
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
mod tests {
    use super::*;

    #[test]
    fn memory_store_excludes_dialogs_and_fullscreen_and_roundtrips_json() {
        let mut topo = Topology::hardware_default();
        let (dp_id, _) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let (hdmi_id, _) = topo.output_by_role(MonitorRole::Secondary).unwrap();
        // 32px top bar on HDMI-A-1.
        topo.set_usable_bounds(hdmi_id, LogicalRect::new(2560, 212, 1920, 1048))
            .unwrap();

        let mut store = WindowMemoryStore::new();

        // Dialog is never persisted.
        let dialog = WindowRecord {
            app_id: Some(String::from("foot")),
            title: Some(String::from("Confirm")),
            output: dp_id,
            mode: WindowMode::Floating(LogicalRect::new(100, 100, 400, 300)),
            floating_rect: LogicalRect::new(100, 100, 400, 300),
            is_dialog: true,
            minimized: false,
            urgent: false,
        };
        assert!(!store.record_window(&dialog, &topo));
        assert!(store.is_empty());

        // Fullscreen is never persisted.
        let fullscreen = WindowRecord {
            app_id: Some(String::from("game")),
            title: None,
            output: dp_id,
            mode: WindowMode::Fullscreen { vrr_eligible: true },
            floating_rect: LogicalRect::new(100, 100, 800, 600),
            is_dialog: false,
            minimized: false,
            urgent: false,
        };
        assert!(!store.record_window(&fullscreen, &topo));
        assert!(store.is_empty());

        // Snapped & Floating records persist cleanly with deterministic BTreeMap ordering.
        let snapped = WindowRecord {
            app_id: Some(String::from("code")),
            title: Some(String::from("VS Code")),
            output: dp_id,
            mode: WindowMode::Snapped(SnapPreset::DevSplitLeft),
            floating_rect: LogicalRect::new(256, 144, 1280, 720),
            is_dialog: false,
            minimized: false,
            urgent: false,
        };
        assert!(store.record_window(&snapped, &topo));
        // Recording identical state again reports unchanged (false) to avoid noisy writes.
        assert!(!store.record_window(&snapped, &topo));

        let maximized = WindowRecord {
            app_id: Some(String::from("discord")),
            title: Some(String::from("Discord")),
            output: hdmi_id,
            mode: WindowMode::Maximized,
            floating_rect: LogicalRect::new(2752, 316, 960, 524),
            is_dialog: false,
            minimized: false,
            urgent: false,
        };
        assert!(store.record_window(&maximized, &topo));
        assert_eq!(store.len(), 2);

        let json = store.to_json_pretty().unwrap();
        let reparsed = WindowMemoryStore::from_json_str(&json).unwrap();
        assert_eq!(reparsed, store);
        assert_eq!(reparsed.get("code").unwrap().output_edid, "GSM5C7C");
        assert_eq!(
            reparsed.get("code").unwrap().mode,
            PersistedMode::Snapped(SnapPreset::DevSplitLeft)
        );
        assert_eq!(reparsed.get("discord").unwrap().output_edid, "9987");
        assert_eq!(
            reparsed.get("discord").unwrap().mode,
            PersistedMode::Maximized
        );

        assert!(store.forget("code").is_some());
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn placement_step1_dialog_centers_over_parent_and_ignores_rules_and_memory() {
        let topo = Topology::hardware_default();
        let (dp_id, _) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let (hdmi_id, _) = topo.output_by_role(MonitorRole::Secondary).unwrap();

        let mut arena = WindowArena::new();
        let parent_rect = LogicalRect::new(2660, 280, 1000, 800);
        let parent_id = arena.insert(WindowRecord {
            app_id: Some(String::from("app")),
            title: Some(String::from("Main")),
            output: hdmi_id,
            mode: WindowMode::Floating(parent_rect),
            floating_rect: parent_rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });

        let rules = vec![WindowRule {
            app_id: String::from("app"),
            title_contains: None,
            output: Some(String::from("DP-1")),
            mode: Some(RuleMode::Maximized),
            rect: None,
            remember: false,
        }];
        let mut memory = WindowMemoryStore::new();
        memory.upsert(
            "app",
            WindowMemoryEntry {
                output_edid: String::from("GSM5C7C"),
                mode: PersistedMode::Maximized,
                floating: NormalizedRect::DEFAULT_FLOATING,
            },
        );

        let req = PlacementRequest {
            app_id: Some("app"),
            title: Some("Open File"),
            is_dialog: true,
            preferred_size: Some(LogicalSize::new(400, 200)),
            parent_window: Some(parent_id),
            active_output: dp_id,
        };
        let placed = resolve_initial_placement(&req, &topo, &arena, &memory, &rules, 1).unwrap();
        assert_eq!(placed.source, PlacementSource::Dialog);
        assert_eq!(placed.output, hdmi_id);
        // Centered inside (2660, 280, 1000, 800): x = 2660 + 300 = 2960, y = 280 + 300 = 580.
        assert_eq!(placed.effective_rect, LogicalRect::new(2960, 580, 400, 200));
        assert_eq!(
            placed.mode,
            WindowMode::Floating(LogicalRect::new(2960, 580, 400, 200))
        );
    }

    #[test]
    fn placement_step2_and_step3_rule_vs_memory_precedence() {
        let mut topo = Topology::hardware_default();
        let (dp_id, _) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let (hdmi_id, _) = topo.output_by_role(MonitorRole::Secondary).unwrap();
        topo.set_usable_bounds(hdmi_id, LogicalRect::new(2560, 212, 1920, 1048))
            .unwrap();

        let arena = WindowArena::new();
        let mut memory = WindowMemoryStore::new();
        memory.upsert(
            "discord",
            WindowMemoryEntry {
                output_edid: String::from("GSM5C7C"),
                mode: PersistedMode::Floating,
                floating: NormalizedRect::new(0.1, 0.1, 0.5, 0.5),
            },
        );
        memory.upsert(
            "code",
            WindowMemoryEntry {
                output_edid: String::from("9987"),
                mode: PersistedMode::Snapped(SnapPreset::HalfRight),
                floating: NormalizedRect::new(0.2, 0.2, 0.5, 0.5),
            },
        );

        let rules = vec![
            // remember = false -> static rule ALWAYS overrides memory.
            WindowRule {
                app_id: String::from("discord"),
                title_contains: None,
                output: Some(String::from("HDMI-A-1")),
                mode: Some(RuleMode::Maximized),
                rect: None,
                remember: false,
            },
            // remember = true -> seed only; existing memory wins!
            WindowRule {
                app_id: String::from("code"),
                title_contains: None,
                output: Some(String::from("DP-1")),
                mode: Some(RuleMode::DevSplitLeft),
                rect: None,
                remember: true,
            },
            // remember = true with NO existing memory -> rule seeds initial placement.
            WindowRule {
                app_id: String::from("obsidian"),
                title_contains: None,
                output: Some(String::from("DP-1")),
                mode: Some(RuleMode::DevSplitRight),
                rect: None,
                remember: true,
            },
        ];

        // 1) discord: remember=false rule overrides memory -> HDMI-A-1 Maximized in usable_bounds.
        let discord_req = PlacementRequest {
            app_id: Some("discord"),
            title: None,
            is_dialog: false,
            preferred_size: None,
            parent_window: None,
            active_output: dp_id,
        };
        let discord_place =
            resolve_initial_placement(&discord_req, &topo, &arena, &memory, &rules, 1).unwrap();
        assert_eq!(discord_place.source, PlacementSource::WindowRule);
        assert_eq!(discord_place.output, hdmi_id);
        assert_eq!(discord_place.mode, WindowMode::Maximized);
        assert_eq!(
            discord_place.effective_rect,
            LogicalRect::new(2560, 212, 1920, 1048)
        );

        // 2) code: remember=true and memory exists -> memory wins (HDMI-A-1 HalfRight).
        let code_req = PlacementRequest {
            app_id: Some("code"),
            title: None,
            is_dialog: false,
            preferred_size: None,
            parent_window: None,
            active_output: dp_id,
        };
        let code_place =
            resolve_initial_placement(&code_req, &topo, &arena, &memory, &rules, 1).unwrap();
        assert_eq!(code_place.source, PlacementSource::Memory);
        assert_eq!(code_place.output, hdmi_id);
        assert_eq!(code_place.mode, WindowMode::Snapped(SnapPreset::HalfRight));

        // 3) obsidian: remember=true and no memory yet -> rule seeds DP-1 DevSplitRight.
        let obs_req = PlacementRequest {
            app_id: Some("obsidian"),
            title: None,
            is_dialog: false,
            preferred_size: None,
            parent_window: None,
            active_output: hdmi_id,
        };
        let obs_place =
            resolve_initial_placement(&obs_req, &topo, &arena, &memory, &rules, 1).unwrap();
        assert_eq!(obs_place.source, PlacementSource::WindowRule);
        assert_eq!(obs_place.output, dp_id);
        assert_eq!(
            obs_place.mode,
            WindowMode::Snapped(SnapPreset::DevSplitRight)
        );
    }

    #[test]
    fn placement_step3_unknown_edid_falls_back_to_active_output() {
        let topo = Topology::hardware_default();
        let (hdmi_id, _) = topo.output_by_role(MonitorRole::Secondary).unwrap();
        let arena = WindowArena::new();
        let mut memory = WindowMemoryStore::new();
        memory.upsert(
            "foot",
            WindowMemoryEntry {
                output_edid: String::from("UNKNOWN-EDID"),
                mode: PersistedMode::Floating,
                floating: NormalizedRect::new(0.1, 0.1, 0.5, 0.5),
            },
        );

        let req = PlacementRequest {
            app_id: Some("foot"),
            title: None,
            is_dialog: false,
            preferred_size: None,
            parent_window: None,
            active_output: hdmi_id,
        };
        let placed = resolve_initial_placement(&req, &topo, &arena, &memory, &[], 1).unwrap();
        assert_eq!(placed.source, PlacementSource::Memory);
        assert_eq!(placed.output, hdmi_id);
        assert_eq!(
            placed.effective_rect,
            LogicalRect::new(2560 + 192, 180 + 108, 960, 540)
        );
    }

    #[test]
    fn placement_step4_and_step5_unseen_app_and_24px_cascade_clamped_to_usable_bounds() {
        let mut topo = Topology::nested_dev();
        let (hdmi_id, _) = topo.output_by_role(MonitorRole::Secondary).unwrap();
        // Reserve 40px top bar on nested HDMI-A-1 (960x540 at (1280, 90)) -> usable (1280, 130, 960, 500).
        let usable = topo
            .set_usable_bounds(hdmi_id, LogicalRect::new(1280, 130, 960, 500))
            .unwrap();

        let mut arena = WindowArena::new();
        let memory = WindowMemoryStore::new();
        let req = PlacementRequest {
            app_id: Some("foot"),
            title: None,
            is_dialog: false,
            preferred_size: None,
            parent_window: None,
            active_output: hdmi_id,
        };

        // 1st instance: unseen app defaults to Floating at DEFAULT_FLOATING on active output.
        let p1 = resolve_initial_placement(&req, &topo, &arena, &memory, &[], 1).unwrap();
        assert_eq!(p1.source, PlacementSource::DefaultFloating);
        assert_eq!(p1.output, hdmi_id);
        let r1 = p1.effective_rect;
        assert!(r1.x >= usable.x && r1.y >= usable.y);
        assert!(r1.right() <= usable.right() && r1.bottom() <= usable.bottom());

        arena.insert(WindowRecord {
            app_id: Some(String::from("foot")),
            title: None,
            output: hdmi_id,
            mode: p1.mode,
            floating_rect: p1.floating_rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });

        // 2nd instance of same app_id cascades by (+24, +24).
        let p2 = resolve_initial_placement(&req, &topo, &arena, &memory, &[], 1).unwrap();
        assert_eq!(p2.effective_rect.x, r1.x + FLOATING_CASCADE_OFFSET_PX);
        assert_eq!(p2.effective_rect.y, r1.y + FLOATING_CASCADE_OFFSET_PX);
        assert_eq!(p2.effective_rect.w, r1.w);
        assert_eq!(p2.effective_rect.h, r1.h);

        arena.insert(WindowRecord {
            app_id: Some(String::from("foot")),
            title: None,
            output: hdmi_id,
            mode: p2.mode,
            floating_rect: p2.floating_rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });

        // 3rd instance cascades again by (+24, +24) (total +48, +48) clamped inside usable_bounds.
        let p3 = resolve_initial_placement(&req, &topo, &arena, &memory, &[], 1).unwrap();
        assert_eq!(p3.effective_rect.x, r1.x + 2 * FLOATING_CASCADE_OFFSET_PX);
        assert_eq!(
            p3.effective_rect.y,
            (r1.y + 2 * FLOATING_CASCADE_OFFSET_PX).min(usable.bottom() - r1.h)
        );
        assert!(p3.effective_rect.right() <= usable.right());
        assert!(p3.effective_rect.bottom() <= usable.bottom());

        // Different app_id does NOT cascade off "foot".
        let other_req = PlacementRequest {
            app_id: Some("alacritty"),
            ..req
        };
        let p_other =
            resolve_initial_placement(&other_req, &topo, &arena, &memory, &[], 1).unwrap();
        assert_eq!(p_other.effective_rect, r1);
    }

    #[test]
    fn cascade_clamps_cleanly_at_bottom_right_corner_without_looping() {
        let topo = Topology::nested_dev();
        let (dp_id, dp) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let usable = dp.usable_bounds;

        let mut memory = WindowMemoryStore::new();
        // Near bottom-right corner: 10px away from right & bottom edge.
        let corner_rect = LogicalRect::new(usable.right() - 410, usable.bottom() - 310, 400, 300);
        memory.upsert(
            "term",
            WindowMemoryEntry {
                output_edid: String::from("GSM5C7C"),
                mode: PersistedMode::Floating,
                floating: NormalizedRect::from_logical_rect(corner_rect, usable),
            },
        );

        let mut arena = WindowArena::new();
        arena.insert(WindowRecord {
            app_id: Some(String::from("term")),
            title: None,
            output: dp_id,
            mode: WindowMode::Floating(corner_rect),
            floating_rect: corner_rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });

        let req = PlacementRequest {
            app_id: Some("term"),
            title: None,
            is_dialog: false,
            preferred_size: None,
            parent_window: None,
            active_output: dp_id,
        };
        let p2 = resolve_initial_placement(&req, &topo, &arena, &memory, &[], 1).unwrap();
        // +24px clamped cleanly to exact bottom-right edge of usable_bounds.
        assert_eq!(p2.effective_rect.right(), usable.right());
        assert_eq!(p2.effective_rect.bottom(), usable.bottom());

        // Inserting the corner-clamped window and opening a 3rd terminates immediately without looping.
        arena.insert(WindowRecord {
            app_id: Some(String::from("term")),
            title: None,
            output: dp_id,
            mode: p2.mode,
            floating_rect: p2.floating_rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        });
        let p3 = resolve_initial_placement(&req, &topo, &arena, &memory, &[], 1).unwrap();
        assert_eq!(p3.effective_rect, p2.effective_rect);
    }

    #[test]
    fn memory_lookup_and_recording_are_case_insensitive_and_beat_remember_true_rules() {
        let mut topo = Topology::hardware_default();
        let (dp_id, _) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let (hdmi_id, _) = topo.output_by_role(MonitorRole::Secondary).unwrap();
        topo.set_usable_bounds(hdmi_id, LogicalRect::new(2560, 216, 1920, 1044))
            .unwrap();

        let mut store = WindowMemoryStore::new();
        let slack_snapped = WindowRecord {
            app_id: Some(String::from("slack")),
            title: Some(String::from("Slack")),
            output: hdmi_id,
            mode: WindowMode::Snapped(SnapPreset::HalfLeft),
            floating_rect: LogicalRect::new(2660, 300, 900, 700),
            is_dialog: false,
            minimized: false,
            urgent: false,
        };
        assert!(store.record_window(&slack_snapped, &topo));
        assert_eq!(store.len(), 1);

        // Updating with differently-cased app_id updates existing key in place (no duplicate).
        let slack_floating = WindowRecord {
            app_id: Some(String::from("Slack")),
            mode: WindowMode::Floating(LogicalRect::new(2700, 320, 960, 720)),
            floating_rect: LogicalRect::new(2700, 320, 960, 720),
            ..slack_snapped
        };
        assert!(store.record_window(&slack_floating, &topo));
        assert_eq!(store.len(), 1);
        assert_eq!(store.get("Slack").unwrap().mode, PersistedMode::Floating);
        assert_eq!(store.get("slack").unwrap().mode, PersistedMode::Floating);

        // Rule with `remember = true` and `mode = Maximized` yields to saved Floating memory
        // even when rule casing ("Slack") and runtime app_id ("slack") differ.
        let rules = vec![WindowRule {
            app_id: String::from("Slack"),
            title_contains: None,
            output: Some(String::from("HDMI-A-1")),
            mode: Some(RuleMode::Maximized),
            rect: None,
            remember: true,
        }];
        let arena = WindowArena::new();
        let req = PlacementRequest {
            app_id: Some("slack"),
            title: Some("Slack"),
            is_dialog: false,
            preferred_size: None,
            parent_window: None,
            active_output: dp_id,
        };
        let placed = resolve_initial_placement(&req, &topo, &arena, &store, &rules, 1).unwrap();
        assert_eq!(placed.source, PlacementSource::Memory);
        assert_eq!(placed.output, hdmi_id);
        assert_eq!(
            placed.mode,
            WindowMode::Floating(LogicalRect::new(2700, 320, 960, 720))
        );

        // Case-insensitive forget removes the entry cleanly.
        assert!(store.forget("SLACK").is_some());
        assert!(store.is_empty());
    }

    #[test]
    fn format_memory_key_handles_empty_and_tagged_keys() {
        assert_eq!(format_memory_key("firefox", None), "firefox");
        assert_eq!(format_memory_key("firefox", Some("")), "firefox");
        assert_eq!(format_memory_key("firefox", Some("   ")), "firefox");
        assert_eq!(format_memory_key("firefox", Some("pip")), "firefox::pip");
        assert_eq!(
            format_memory_key("firefox", Some(" devtools ")),
            "firefox::devtools"
        );
    }

    #[test]
    fn toplevel_tag_separates_memory_keys_while_staying_backwards_compatible() {
        let topo = Topology::hardware_default();
        let (dp_id, _) = topo.output_by_role(MonitorRole::Primary).unwrap();
        let (hdmi_id, _) = topo.output_by_role(MonitorRole::Secondary).unwrap();
        let mut store = WindowMemoryStore::new();

        // Main untagged Firefox window maximized on DP-1.
        let main_rect = LogicalRect::new(100, 100, 1280, 720);
        let main_win = WindowRecord {
            app_id: Some(String::from("firefox")),
            title: Some(String::from("Mozilla Firefox")),
            output: dp_id,
            mode: WindowMode::Maximized,
            floating_rect: main_rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        };
        assert!(store.record_window_with_tag(&main_win, None, &topo));

        // Picture-in-Picture window with tag `"pip"` floating in corner of HDMI-A-1.
        let pip_rect = LogicalRect::new(3800, 820, 480, 270);
        let pip_win = WindowRecord {
            app_id: Some(String::from("firefox")),
            title: Some(String::from("Picture-in-Picture")),
            output: hdmi_id,
            mode: WindowMode::Floating(pip_rect),
            floating_rect: pip_rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        };
        assert!(store.record_window_with_tag(&pip_win, Some("pip"), &topo));

        // DevTools window with tag `"devtools"` snapped right on DP-1.
        let devtools_win = WindowRecord {
            app_id: Some(String::from("firefox")),
            title: Some(String::from("Developer Tools")),
            output: dp_id,
            mode: WindowMode::Snapped(SnapPreset::DevSplitRight),
            floating_rect: main_rect,
            is_dialog: false,
            minimized: false,
            urgent: false,
        };
        assert!(store.record_window_with_tag(&devtools_win, Some("devtools"), &topo));
        assert_eq!(store.len(), 3);

        // Verify JSON persistence preserves legacy key + tagged keys side by side.
        let json = store.to_json_pretty().unwrap();
        let reparsed = WindowMemoryStore::from_json_str(&json).unwrap();
        assert_eq!(
            reparsed.get("firefox").unwrap().mode,
            PersistedMode::Maximized
        );
        assert_eq!(
            reparsed.get_for_window("firefox", None).unwrap().mode,
            PersistedMode::Maximized
        );
        assert_eq!(
            reparsed
                .get_for_window("firefox", Some("pip"))
                .unwrap()
                .mode,
            PersistedMode::Floating
        );
        assert_eq!(
            reparsed
                .get_for_window("firefox", Some("devtools"))
                .unwrap()
                .mode,
            PersistedMode::Snapped(SnapPreset::DevSplitRight)
        );
        // Unseen tag does NOT collide with the untagged main window entry.
        assert!(
            reparsed
                .get_for_window("firefox", Some("library"))
                .is_none()
        );

        // Placement resolution restores each tagged role independently.
        let arena = WindowArena::new();
        let req = PlacementRequest {
            app_id: Some("firefox"),
            title: None,
            is_dialog: false,
            preferred_size: None,
            parent_window: None,
            active_output: dp_id,
        };
        let resolve = |tag: Option<&str>| {
            resolve_initial_placement_with_tag(&req, tag, &topo, &arena, &reparsed, &[], 1).unwrap()
        };
        let main_place = resolve(None);
        assert_eq!(main_place.source, PlacementSource::Memory);
        assert_eq!(main_place.output, dp_id);
        assert_eq!(main_place.mode, WindowMode::Maximized);

        let pip_place = resolve(Some("pip"));
        assert_eq!(pip_place.source, PlacementSource::Memory);
        assert_eq!(pip_place.output, hdmi_id);
        assert_eq!(pip_place.mode, WindowMode::Floating(pip_rect));

        let devtools_place = resolve(Some("devtools"));
        assert_eq!(devtools_place.source, PlacementSource::Memory);
        assert_eq!(devtools_place.output, dp_id);
        assert_eq!(
            devtools_place.mode,
            WindowMode::Snapped(SnapPreset::DevSplitRight)
        );
    }
}
