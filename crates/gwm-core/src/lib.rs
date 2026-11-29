//! Pure Rust domain model for `gwm`.
//!
//! Provides display topology, usable work-area bounds, proportional dual-monitor seam &
//! drag rescaling math, resolution-independent normalized window geometry, snap presets,
//! generational window state, window placement memory, `config.toml` schema, and `NDJSON`
//! IPC DTOs with zero Wayland, Smithay, or OS I/O dependencies.

pub mod config;
pub mod error;
pub mod geometry;
pub mod ids;
pub mod ipc;
pub mod memory;
pub mod topology;
pub mod window;

pub use config::{
    AccelProfile, CommandConfig, GwmConfig, IdleConfig, InputConfig, KeyAction, KeybindingSpec,
    Modifier, ModifierFlags, RuleMode, WindowRule, default_keybindings,
};
pub use error::CoreError;
pub use geometry::{
    LogicalPoint, LogicalRect, LogicalSize, NormalizedRect, SnapPreset,
    rescale_window_for_output_transition, scale_ratio, snap_rect,
};
pub use ids::{MonitorRole, OutputId, OutputPresence, WindowId, WorkspaceId};
pub use ipc::{
    DpmsAction, IpcEvent, IpcRequest, IpcResponse, MemorySnapshot, MonitorTarget, OutputSnapshot,
    StateSnapshot, WindowSnapshot, decode_ndjson_line, encode_ndjson_line,
};
pub use memory::{
    DEFAULT_DIALOG_SIZE, FLOATING_CASCADE_OFFSET_PX, InitialPlacement, PersistedMode,
    PlacementRequest, PlacementSource, WindowMemoryEntry, WindowMemoryStore,
    resolve_initial_placement,
};
pub use topology::{CursorMoveResult, MonitorSpec, OutputRecord, Topology};
pub use window::{WindowArena, WindowMode, WindowRecord};
