//! Backend selection and adapters for `gwm`.

pub(crate) mod udev;
pub(crate) mod winit;

use crate::config::RuntimeOptions;
use crate::error::CompositorError;

/// Supported compositor backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BackendKind {
    /// Nested development backend running inside an existing session via `winit`.
    Winit,
    /// Native DRM/KMS + `libseat` + `libinput` backend targeting `/dev/dri/card1`.
    Udev,
}

/// Runs the selected compositor backend until exit.
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run(backend: BackendKind, options: RuntimeOptions) -> Result<(), CompositorError> {
    match backend {
        BackendKind::Winit => winit::run(&options),
        BackendKind::Udev => udev::run(&options),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn backend_kinds_are_distinct_and_udev_targets_card1() {
        assert_ne!(BackendKind::Winit, BackendKind::Udev);
        assert!(udev::is_target_drm_node(Path::new("/dev/dri/card1")));
        assert!(!udev::is_target_drm_node(Path::new("/dev/dri/card0")));
    }
}
