//! Pure Rust domain model for `gwm`.
//!
//! Provides display topology, usable work-area bounds, proportional dual-monitor seam &
//! drag rescaling math, resolution-independent normalized window geometry, snap presets,
//! generational window state, window placement memory, `config.toml` schema, and `NDJSON`
//! IPC DTOs with zero Wayland, Smithay, or OS I/O dependencies.

pub mod color;
pub mod config;
pub mod decoration;
pub mod error;
pub mod geometry;
pub mod ids;
pub mod ipc;
pub mod memory;
pub mod pointer;
pub mod snap;
pub mod switcher;
pub mod topology;
pub mod window;

pub use color::{
    ChromaticityPrimaries, ColorPrimaries, DEFAULT_HDR_MAX_FALL_NITS,
    DEFAULT_HDR_MAX_LUMINANCE_NITS, DEFAULT_HDR_MIN_LUMINANCE_10K, DEFAULT_HDR_SDR_WHITE_NITS,
    DRM_HDMI_EOTF_SMPTE_ST2084, DRM_HDMI_STATIC_METADATA_TYPE1, DRM_HDR_OUTPUT_METADATA_LEN,
    HdrConfig, HdrMode, HdrPatch, HdrState, MAX_HDR_SDR_WHITE_NITS, MIN_HDR_SDR_WHITE_NITS,
    MasteringDisplayMetadata, SurfaceImageDescription, TransferFunction,
};
pub use config::{
    AccelProfile, CommandConfig, DEFAULT_LOCK_COMMAND, DEFAULT_STARTUP_DELAY_MS, GwmConfig,
    IdleConfig, InputConfig, KeyAction, KeybindingSpec, Modifier, ModifierFlags, RuleMode,
    RuntimeConfig, ScrollMethod, ShaderConfig, StartupAppConfig, StartupAppMode, VrrConfig,
    VrrMode, WindowRule, default_keybindings, default_vrr_allow_app_ids,
};
pub use decoration::{
    SSD_BORDER_WIDTH, SSD_BUTTON_RIGHT_INSET, SSD_BUTTON_WIDTH, SSD_CORNER_RADIUS,
    SSD_RESIZE_CORNER_SIZE, SSD_RESIZE_INNER_MARGIN, SSD_RESIZE_OUTER_MARGIN, SSD_TITLEBAR_HEIGHT,
    SsdButton, SsdHit, SsdLayout, SsdResizeEdge,
};
pub use error::CoreError;
pub use geometry::{
    LogicalPoint, LogicalRect, LogicalSize, NormalizedRect, SnapPreset,
    rescale_window_for_output_transition, scale_ratio, snap_rect,
};
pub use ids::{MonitorRole, OutputId, OutputPresence, WindowId, WorkspaceId};
pub use ipc::{
    DpmsAction, IpcEvent, IpcRequest, IpcResponse, MemorySnapshot, MonitorTarget, OsdKind,
    OutputSnapshot, OverlayKind, ShaderPatch, ShaderState, StateSnapshot, VrrState, WindowSnapshot,
    decode_ndjson_line, encode_ndjson_line,
};
pub use memory::{
    DEFAULT_DIALOG_SIZE, FLOATING_CASCADE_OFFSET_PX, InitialPlacement, MEMORY_TAG_SEPARATOR,
    PersistedMode, PlacementRequest, PlacementSource, WindowMemoryEntry, WindowMemoryStore,
    format_memory_key, resolve_initial_placement, resolve_initial_placement_with_tag,
};
pub use pointer::{
    CoalesceAction, CoalescedAbsoluteMotion, CoalescedMotion, CoalescedRelativeMotion,
    DESKTOP_POINTER_COALESCE_INTERVAL_US, DesktopPointerCoalescer, FollowUpCoalesce,
};
pub use snap::{
    DragSnapEvaluation, SNAP_CORNER_HEIGHT, SNAP_EDGE_THRESHOLD, SNAP_PILL_CELL_GAP,
    SNAP_PILL_HEIGHT, SNAP_PILL_HOVER_PAD, SNAP_PILL_LAYOUT_COUNT, SNAP_PILL_LAYOUT_GAP,
    SNAP_PILL_LAYOUT_HEIGHT, SNAP_PILL_LAYOUT_WIDTH, SNAP_PILL_PADDING, SNAP_PILL_TOP_MARGIN,
    SNAP_PILL_TRIGGER_HEIGHT, SNAP_PILL_TRIGGER_PAD_X, SNAP_PILL_WIDTH, SnapDropZone,
    evaluate_drag_snap, evaluate_drag_snap_on_output, output_local_usable_bounds, snap_pill_rect,
};
pub use switcher::WindowSwitcherState;
pub use topology::{CursorMoveResult, MonitorSpec, OutputPhysicalInfo, OutputRecord, Topology};
pub use window::{WindowArena, WindowMode, WindowRecord};
