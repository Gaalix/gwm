//! `gwm` — Single-machine Wayland compositor built on `gwm-core` and Smithay `0.7`.

mod animations;
mod backend;
mod config;
mod cursor;
mod decorations;
mod error;
mod input;
mod ipc;
mod memory;
mod protocols;
mod render;
mod rt;
mod shaders;
mod state;
mod window_ops;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Args, Parser};
use tracing_subscriber::EnvFilter;

use crate::backend::BackendKind;
use crate::config::RuntimeOptions;

/// Command-line options for `gwm`.
#[derive(Debug, Parser)]
#[command(
    name = "gwm",
    version,
    about = "Single-machine dual-monitor Wayland compositor"
)]
struct Cli {
    #[command(flatten)]
    backend: BackendArgs,

    /// Path to a custom `config.toml` (defaults to `~/.config/gwm/config.toml`).
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,

    /// Path to the persisted window memory JSON file (defaults to `window_memory.dev.json`
    /// in `--winit` and `window_memory.json` in `--udev`).
    #[arg(long = "state-file", value_name = "PATH")]
    state_file: Option<PathBuf>,

    /// Execute `autostart` commands from `config.toml` on startup (off by default in `--winit`).
    #[arg(long)]
    autostart: bool,

    /// Enable eager `XWayland` + `X11Wm` startup (active by default in `--udev`; opt-in for `--winit`).
    #[arg(long, conflicts_with = "no_xwayland")]
    xwayland: bool,

    /// Disable `XWayland` startup even when running the native `--udev` backend.
    #[arg(long = "no-xwayland", conflicts_with = "xwayland")]
    no_xwayland: bool,
}

#[derive(Debug, Args)]
#[group(multiple = false)]
struct BackendArgs {
    /// Run inside a nested winit window simulating the dual-monitor topology.
    #[arg(long)]
    winit: bool,

    /// Run natively on DRM/KMS via `udev`/`libseat`/`libinput` targeting `/dev/dri/card1`.
    #[arg(long)]
    udev: bool,
}

impl BackendArgs {
    const fn kind(&self) -> BackendKind {
        if self.udev {
            BackendKind::Udev
        } else {
            BackendKind::Winit
        }
    }
}

impl Cli {
    const fn xwayland_enabled(&self) -> bool {
        if self.no_xwayland {
            false
        } else {
            self.xwayland || matches!(self.backend.kind(), BackendKind::Udev)
        }
    }

    fn runtime_options(&self) -> RuntimeOptions {
        let kind = self.backend.kind();
        let dev_mode = matches!(kind, BackendKind::Winit);
        RuntimeOptions {
            config_path: self.config.clone(),
            state_file: self.state_file.clone(),
            // `--autostart` is off by default in `--winit`; native `--udev` runs autostart
            // unless disabled or always when `--autostart` is passed.
            autostart: self.autostart || !dev_mode,
            dev_mode,
            xwayland: self.xwayland_enabled(),
        }
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
}

fn main() -> Result<()> {
    init_tracing();
    let cli = Cli::parse();
    let kind = cli.backend.kind();
    let options = cli.runtime_options();
    if let Ok((cfg, _)) = config::load_config(options.config_path.as_deref()) {
        rt::apply_runtime_hardening(&cfg.runtime, matches!(kind, BackendKind::Udev));
    }
    backend::run(kind, options)?;
    Ok(())
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used))]
mod tests {
    use super::*;

    #[test]
    fn cli_defaults_to_winit_and_parses_phase2_and_xwayland_flags() {
        let default_cli = Cli::try_parse_from(["gwm"]).unwrap();
        assert_eq!(default_cli.backend.kind(), BackendKind::Winit);
        let default_opts = default_cli.runtime_options();
        assert!(default_opts.dev_mode);
        assert!(!default_opts.autostart);
        assert!(!default_opts.xwayland);
        assert!(default_opts.config_path.is_none());
        assert!(default_opts.state_file.is_none());

        let winit_cli = Cli::try_parse_from([
            "gwm",
            "--winit",
            "--config",
            "configs/gwm/config.toml",
            "--state-file",
            "/tmp/custom.json",
            "--autostart",
            "--xwayland",
        ])
        .unwrap();
        assert_eq!(winit_cli.backend.kind(), BackendKind::Winit);
        let opts = winit_cli.runtime_options();
        assert!(opts.dev_mode);
        assert!(opts.autostart);
        assert!(opts.xwayland);
        assert_eq!(
            opts.config_path.as_deref(),
            Some(std::path::Path::new("configs/gwm/config.toml"))
        );
        assert_eq!(
            opts.state_file.as_deref(),
            Some(std::path::Path::new("/tmp/custom.json"))
        );

        let udev_cli = Cli::try_parse_from(["gwm", "--udev"]).unwrap();
        assert_eq!(udev_cli.backend.kind(), BackendKind::Udev);
        let udev_opts = udev_cli.runtime_options();
        assert!(!udev_opts.dev_mode);
        assert!(udev_opts.autostart);
        assert!(udev_opts.xwayland);

        let udev_no_xwayland = Cli::try_parse_from(["gwm", "--udev", "--no-xwayland"]).unwrap();
        assert!(!udev_no_xwayland.runtime_options().xwayland);

        assert!(Cli::try_parse_from(["gwm", "--winit", "--udev"]).is_err());
        assert!(Cli::try_parse_from(["gwm", "--xwayland", "--no-xwayland"]).is_err());
    }
}
