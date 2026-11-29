//! Domain error types for `gwm-core`.

use thiserror::Error;

/// Errors returned by pure domain operations in `gwm-core`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CoreError {
    /// An output or usable work area was constructed with non-positive logical dimensions.
    #[error("invalid output dimensions {width}x{height}: width and height must be > 0")]
    InvalidOutputDimensions {
        /// Invalid width in logical pixels.
        width: i32,
        /// Invalid height in logical pixels.
        height: i32,
    },

    /// An operation referenced an [`crate::OutputId`] not present in the topology.
    #[error("unknown output handle")]
    UnknownOutput,

    /// An operation referenced a [`crate::WindowId`] not present in the window arena.
    #[error("unknown window handle")]
    UnknownWindow,

    /// An operation required at least one output in the topology.
    #[error("topology contains no outputs")]
    EmptyTopology,

    /// Failed to parse TOML configuration into [`crate::GwmConfig`].
    #[error("failed to parse config TOML: {0}")]
    ConfigParse(String),

    /// Failed to serialize [`crate::GwmConfig`] to TOML.
    #[error("failed to serialize config TOML: {0}")]
    ConfigSerialize(String),

    /// Failed to encode or decode a JSON payload (`window_memory.json` or IPC).
    #[error("JSON codec error: {0}")]
    JsonCodec(String),
}
