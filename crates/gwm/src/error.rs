//! Typed error types for the `gwm` Wayland compositor binary.

use gwm_core::CoreError;
use thiserror::Error;

/// Top-level compositor errors returned by backends and runtime setup.
#[derive(Debug, Error)]
pub(crate) enum CompositorError {
    /// Domain error propagated from `gwm-core`.
    #[error(transparent)]
    Core(#[from] CoreError),

    /// Failed to create or run the `calloop` event loop.
    #[error("event loop error: {0}")]
    EventLoop(String),

    /// Failed to create the Wayland display or listening socket.
    #[error("wayland display/socket error: {0}")]
    Wayland(String),

    /// Failed to initialize or render with the nested `winit` backend.
    #[error("winit backend error: {0}")]
    Winit(String),

    /// Failed to initialize keyboard/seat input state.
    #[error("input initialization error: {0}")]
    Input(String),

    /// Failed to load, parse, or reload `config.toml`.
    #[error("configuration error: {0}")]
    Config(String),

    /// Failed to load or persist window memory state.
    #[error("window memory error: {0}")]
    Memory(String),

    /// Failed to bind or serve the Unix domain IPC socket.
    #[error("ipc error: {0}")]
    Ipc(String),

    /// Failed to initialize or switch VT on the `libseat` session.
    #[error("libseat session error: {0}")]
    Session(String),

    /// Failed to initialize or monitor the `udev` backend.
    #[error("udev backend error: {0}")]
    Udev(String),

    /// Failed to initialize, modeset, or submit frames on a DRM/KMS device.
    #[error("DRM/KMS error: {0}")]
    Drm(String),

    /// Failed to create a GBM device or allocate scanout buffers.
    #[error("GBM allocator error: {0}")]
    Gbm(String),

    /// Failed to initialize EGL display/context or GLES renderer.
    #[error("EGL/GLES renderer error: {0}")]
    Egl(String),

    /// Failed to initialize or resume the `libinput` input backend.
    #[error("libinput backend error: {0}")]
    Libinput(String),
}
