//! Configuration loading, live reloading, and isolated child process spawning.

use std::env;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use gwm_core::GwmConfig;
use tracing::{debug, info, warn};

use crate::error::CompositorError;

/// Runtime options parsed from CLI flags and passed to the active backend.
#[derive(Debug, Clone)]
pub(crate) struct RuntimeOptions {
    /// Explicit `--config <path>` override, if provided.
    pub(crate) config_path: Option<PathBuf>,
    /// Explicit `--state-file <path>` override, if provided.
    pub(crate) state_file: Option<PathBuf>,
    /// Whether `config.autostart` commands should be launched after startup.
    pub(crate) autostart: bool,
    /// `true` when running the nested `--winit` dev backend.
    pub(crate) dev_mode: bool,
    /// Whether eager `XWayland` startup is enabled (default `true` in `--udev`, opt-in via
    /// `--xwayland` in `--winit`).
    pub(crate) xwayland: bool,
}

impl Default for RuntimeOptions {
    fn default() -> Self {
        Self {
            config_path: None,
            state_file: None,
            autostart: false,
            dev_mode: true,
            xwayland: false,
        }
    }
}

/// Resolves the default `config.toml` path (`$XDG_CONFIG_HOME/gwm/config.toml` or
/// `$HOME/.config/gwm/config.toml`).
pub(crate) fn default_config_path() -> PathBuf {
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg).join("gwm").join("config.toml");
    }
    if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home)
            .join(".config")
            .join("gwm")
            .join("config.toml");
    }
    PathBuf::from("config.toml")
}

/// Resolves the effective config path from CLI options and loads `config.toml`,
/// falling back to [`GwmConfig::default`] if the file does not exist.
pub(crate) fn load_config(
    explicit_path: Option<&Path>,
) -> Result<(GwmConfig, PathBuf), CompositorError> {
    let path = explicit_path.map_or_else(default_config_path, Path::to_path_buf);
    let config = load_config_from_path(&path)?;
    Ok((config, path))
}

/// Loads `config.toml` from `path`, falling back to [`GwmConfig::default`] if absent.
pub(crate) fn load_config_from_path(path: &Path) -> Result<GwmConfig, CompositorError> {
    match fs::read_to_string(path) {
        Ok(contents) => {
            let parsed = GwmConfig::from_toml_str(&contents).map_err(|err| {
                CompositorError::Config(format!("failed to parse {}: {err}", path.display()))
            })?;
            info!(path = %path.display(), "loaded gwm configuration");
            Ok(parsed)
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            info!(
                path = %path.display(),
                "config file not found; using built-in default configuration"
            );
            Ok(GwmConfig::default())
        }
        Err(err) => Err(CompositorError::Config(format!(
            "failed to read {}: {err}",
            path.display()
        ))),
    }
}

/// Re-reads and validates `config.toml` for live reload without mutating live state on error.
pub(crate) fn reload_config(path: &Path) -> Result<GwmConfig, CompositorError> {
    load_config_from_path(path)
}

/// Spawns a detached shell command with `WAYLAND_DISPLAY`, `GWM_SOCKET`, and optional
/// `XWayland` `DISPLAY` strictly scoped to the child process.
///
/// Never mutates global compositor, systemd, or D-Bus environment variables. When
/// `xwayland_display` is `None` (e.g. `--winit` without `--xwayland`), `DISPLAY` is
/// explicitly removed from the child environment so host X11 servers never leak in.
pub(crate) fn spawn_command(
    command: &str,
    wayland_display: &str,
    gwm_socket: &Path,
    xwayland_display: Option<&str>,
) -> Result<Child, CompositorError> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Err(CompositorError::Config(String::from(
            "refusing to spawn empty command",
        )));
    }

    let normalized_display = xwayland_display.map(str::trim).filter(|d| !d.is_empty());

    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(trimmed)
        .env("WAYLAND_DISPLAY", wayland_display)
        .env("GWM_SOCKET", gwm_socket)
        .env_remove("WAYLAND_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);

    if let Some(display) = normalized_display {
        cmd.env("DISPLAY", display);
    } else {
        cmd.env_remove("DISPLAY");
    }

    // SAFETY: `pre_exec` executes in the forked child before `exec`, where only async-signal-safe
    // operations are allowed. `crate::rt::reset_child_process_scheduling` performs only a
    // lock-free `OnceLock::get` atomic read and direct `sched_setscheduler` + `sched_setaffinity`
    // syscalls (zero heap allocations, mutexes, or logging).
    #[allow(unsafe_code)]
    unsafe {
        cmd.pre_exec(|| {
            crate::rt::reset_child_process_scheduling();
            Ok(())
        });
    }

    let child = cmd.spawn().map_err(|err| {
        warn!(command = %trimmed, %err, "failed to spawn child command");
        CompositorError::Config(format!("failed to spawn `{trimmed}`: {err}"))
    })?;

    debug!(
        pid = child.id(),
        command = %trimmed,
        wayland_display = %wayland_display,
        xwayland_display = ?normalized_display,
        gwm_socket = %gwm_socket.display(),
        "spawned detached child command"
    );
    Ok(child)
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!(
            "gwm-config-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_config_falls_back_to_default() {
        let dir = unique_temp_dir("missing");
        let missing = dir.join("does-not-exist.toml");
        let (cfg, resolved) = load_config(Some(&missing)).unwrap();
        assert_eq!(resolved, missing);
        assert_eq!(cfg, GwmConfig::default());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_reload_and_invalid_edit_resilience() {
        let dir = unique_temp_dir("reload");
        let path = dir.join("config.toml");

        fs::write(
            &path,
            r#"
[commands]
terminal = "ghostty"
"#,
        )
        .unwrap();

        let (mut active_cfg, resolved) = load_config(Some(&path)).unwrap();
        assert_eq!(resolved, path);
        assert_eq!(active_cfg.commands.terminal, "ghostty");

        // Write invalid TOML -> reload returns typed error and leaves active_cfg intact.
        fs::write(&path, "keybindings = [unterminated").unwrap();
        let err = reload_config(&path).unwrap_err();
        assert!(matches!(err, CompositorError::Config(_)));
        assert_eq!(active_cfg.commands.terminal, "ghostty");

        // Fix TOML -> reload succeeds with updated values.
        fs::write(
            &path,
            r#"
[commands]
terminal = "alacritty"
"#,
        )
        .unwrap();
        active_cfg = reload_config(&path).unwrap();
        assert_eq!(active_cfg.commands.terminal, "alacritty");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn spawn_command_sets_wayland_display_gwm_socket_and_optional_xwayland_display() {
        let dir = unique_temp_dir("spawn");
        let with_x11 = dir.join("with_x11.txt");
        let without_x11 = dir.join("without_x11.txt");
        let sock_path = dir.join("wayland-99.sock");

        let cmd_with = format!(
            "printf '%s|%s|%s' \"$WAYLAND_DISPLAY\" \"$GWM_SOCKET\" \"${{DISPLAY-UNSET}}\" > '{}'",
            with_x11.display()
        );
        let mut child_with =
            spawn_command(&cmd_with, "wayland-99", &sock_path, Some(":7")).unwrap();
        assert!(child_with.wait().unwrap().success());
        assert_eq!(
            fs::read_to_string(&with_x11).unwrap(),
            format!("wayland-99|{}|:7", sock_path.display())
        );

        let cmd_without = format!(
            "printf '%s|%s|%s' \"$WAYLAND_DISPLAY\" \"$GWM_SOCKET\" \"${{DISPLAY-UNSET}}\" > '{}'",
            without_x11.display()
        );
        let mut child_without =
            spawn_command(&cmd_without, "wayland-99", &sock_path, None).unwrap();
        assert!(child_without.wait().unwrap().success());
        assert_eq!(
            fs::read_to_string(&without_x11).unwrap(),
            format!("wayland-99|{}|UNSET", sock_path.display())
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn spawn_empty_command_returns_error() {
        let err =
            spawn_command("   ", "wayland-1", Path::new("/tmp/gwm.sock"), Some(":1")).unwrap_err();
        assert!(matches!(err, CompositorError::Config(_)));
    }
}
