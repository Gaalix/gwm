//! Debounced, atomic persistence for `window_memory.json` on a dedicated worker thread.

use std::env;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gwm_core::{ShaderPatch, ShaderState, VrrMode, WindowMemoryStore};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::error::CompositorError;

/// Debounce window collapsing rapid drag/resize updates into a single atomic disk write.
pub(crate) const DEBOUNCE_DURATION: Duration = Duration::from_millis(300);

/// Resolves the default window memory path (`$XDG_STATE_HOME/gwm/window_memory[.dev].json`
/// or `$HOME/.local/state/gwm/window_memory[.dev].json`).
pub(crate) fn default_state_path(dev_mode: bool) -> PathBuf {
    let filename = if dev_mode {
        "window_memory.dev.json"
    } else {
        "window_memory.json"
    };

    if let Some(xdg_state) = env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg_state).join("gwm").join(filename);
    }
    if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("gwm")
            .join(filename);
    }
    PathBuf::from(filename)
}

/// Resolves the effective window memory file path from CLI options.
pub(crate) fn resolve_state_path(explicit_path: Option<&Path>, dev_mode: bool) -> PathBuf {
    explicit_path.map_or_else(|| default_state_path(dev_mode), Path::to_path_buf)
}

/// Resolves the persisted shader state file (`shader_state[.dev].json`) beside `state_path`
/// (which defaults to `$XDG_STATE_HOME/gwm/` or `$HOME/.local/state/gwm/`).
#[must_use]
pub(crate) fn resolve_shader_state_path(state_path: &Path, dev_mode: bool) -> PathBuf {
    let filename = if dev_mode {
        "shader_state.dev.json"
    } else {
        "shader_state.json"
    };
    state_path.with_file_name(filename)
}

/// Loads persisted [`ShaderState`] overrides from `path`, layering them over `defaults`.
///
/// Missing files yield `defaults`. Corrupt or unreadable files emit a `tracing::warn!`, back up
/// the corrupt file beside the original, and fall back cleanly to `defaults`.
#[must_use]
pub(crate) fn load_shader_state(path: &Path, mut defaults: ShaderState) -> ShaderState {
    let raw = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            debug!(
                path = %path.display(),
                "shader state file does not exist yet; using config defaults"
            );
            return defaults;
        }
        Err(err) => {
            warn!(
                path = %path.display(),
                %err,
                "failed to read shader state file; using config defaults"
            );
            backup_corrupt_file(path);
            return defaults;
        }
    };

    match serde_json::from_str::<ShaderPatch>(&raw) {
        Ok(persisted) => {
            defaults.apply_patch(&persisted);
            defaults.dp1_dim_current = 1.0;
            info!(
                path = %path.display(),
                srgb_clamp = defaults.srgb_clamp,
                ips_sharpen = defaults.ips_sharpen,
                oled_idle_dim = defaults.oled_idle_dim,
                "loaded persisted shader state"
            );
            defaults
        }
        Err(err) => {
            warn!(
                path = %path.display(),
                %err,
                "corrupt shader state file; backing up and using config defaults"
            );
            backup_corrupt_file(path);
            defaults
        }
    }
}

/// Atomically writes persistent [`ShaderState`] user toggles/parameters to `path`.
pub(crate) fn write_shader_state_atomic(
    path: &Path,
    state: &ShaderState,
) -> Result<(), CompositorError> {
    let persisted = ShaderPatch {
        srgb_clamp: Some(state.srgb_clamp),
        oled_idle_dim: Some(state.oled_idle_dim),
        oled_idle_timeout_secs: Some(state.oled_idle_timeout_secs),
        oled_dim_factor: Some(state.oled_dim_factor),
        ips_sharpen: Some(state.ips_sharpen),
        ips_sharpen_strength: Some(state.ips_sharpen_strength),
    };
    let payload = serde_json::to_string_pretty(&persisted).map_err(|err| {
        CompositorError::Memory(format!("failed to serialize shader state: {err}"))
    })?;
    write_payload_atomic(path, &payload, "shader_state.json")?;
    debug!(
        path = %path.display(),
        srgb_clamp = state.srgb_clamp,
        ips_sharpen = state.ips_sharpen,
        oled_idle_dim = state.oled_idle_dim,
        "atomically persisted shader state"
    );
    Ok(())
}

/// Resolves the persisted VRR mode file (`vrr_state[.dev].json`) beside `state_path`.
#[must_use]
pub(crate) fn resolve_vrr_state_path(state_path: &Path, dev_mode: bool) -> PathBuf {
    let filename = if dev_mode {
        "vrr_state.dev.json"
    } else {
        "vrr_state.json"
    };
    state_path.with_file_name(filename)
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct PersistedVrrState {
    mode: VrrMode,
}

/// Loads persisted [`VrrMode`] from `path`, falling back cleanly to `default_mode`.
#[must_use]
pub(crate) fn load_vrr_mode(path: &Path, default_mode: VrrMode) -> VrrMode {
    let raw = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            debug!(
                path = %path.display(),
                "VRR state file does not exist yet; using config default"
            );
            return default_mode;
        }
        Err(err) => {
            warn!(
                path = %path.display(),
                %err,
                "failed to read VRR state file; using config default"
            );
            backup_corrupt_file(path);
            return default_mode;
        }
    };

    match serde_json::from_str::<PersistedVrrState>(&raw) {
        Ok(persisted) => {
            info!(
                path = %path.display(),
                mode = ?persisted.mode,
                "loaded persisted VRR mode"
            );
            persisted.mode
        }
        Err(err) => {
            warn!(
                path = %path.display(),
                %err,
                "corrupt VRR state file; backing up and using config default"
            );
            backup_corrupt_file(path);
            default_mode
        }
    }
}

/// Atomically writes persistent [`VrrMode`] to `path`.
pub(crate) fn write_vrr_mode_atomic(path: &Path, mode: VrrMode) -> Result<(), CompositorError> {
    let persisted = PersistedVrrState { mode };
    let payload = serde_json::to_string_pretty(&persisted)
        .map_err(|err| CompositorError::Memory(format!("failed to serialize VRR state: {err}")))?;
    write_payload_atomic(path, &payload, "vrr_state.json")?;
    debug!(
        path = %path.display(),
        ?mode,
        "atomically persisted VRR mode"
    );
    Ok(())
}

/// Loads `window_memory.json` from `path`.
///
/// Missing files yield an empty [`WindowMemoryStore`]. Corrupt or unreadable files emit a
/// `tracing::warn!`, back up the corrupt file beside the original, and fall back cleanly
/// without ever panicking.
pub(crate) fn load_memory_store(path: &Path) -> WindowMemoryStore {
    let raw = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            debug!(path = %path.display(), "window memory file does not exist yet; starting empty");
            return WindowMemoryStore::new();
        }
        Err(err) => {
            warn!(
                path = %path.display(),
                %err,
                "failed to read window memory file; starting with empty store"
            );
            backup_corrupt_file(path);
            return WindowMemoryStore::new();
        }
    };

    match WindowMemoryStore::from_json_str(&raw) {
        Ok(store) => {
            info!(
                path = %path.display(),
                entries = store.len(),
                "loaded window memory store"
            );
            store
        }
        Err(err) => {
            warn!(
                path = %path.display(),
                %err,
                "corrupt window memory file; backing up and starting with empty store"
            );
            backup_corrupt_file(path);
            WindowMemoryStore::new()
        }
    }
}

fn backup_corrupt_file(path: &Path) {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let file_name = path.file_name().map_or_else(
        || String::from("window_memory.json"),
        |n| n.to_string_lossy().into_owned(),
    );
    let backup_name = format!("{file_name}.corrupt.{stamp}.bak");
    let backup_path = path.with_file_name(backup_name);

    match fs::rename(path, &backup_path) {
        Ok(()) => {
            warn!(
                original = %path.display(),
                backup = %backup_path.display(),
                "backed up corrupt window memory file"
            );
        }
        Err(rename_err) => {
            if let Err(copy_err) = fs::copy(path, &backup_path) {
                warn!(
                    original = %path.display(),
                    backup = %backup_path.display(),
                    %rename_err,
                    %copy_err,
                    "failed to back up corrupt window memory file"
                );
            } else {
                warn!(
                    original = %path.display(),
                    backup = %backup_path.display(),
                    "copied corrupt window memory file to backup"
                );
            }
        }
    }
}

/// Atomically writes `store` to `path` via sibling `.tmp` -> `sync_all` -> `rename`.
pub(crate) fn write_atomic(path: &Path, store: &WindowMemoryStore) -> Result<(), CompositorError> {
    let payload = store.to_json_pretty().map_err(|err| {
        CompositorError::Memory(format!("failed to serialize memory store: {err}"))
    })?;
    write_payload_atomic(path, &payload, "window_memory.json")?;
    debug!(
        path = %path.display(),
        entries = store.len(),
        "atomically persisted window memory store"
    );
    Ok(())
}

fn write_payload_atomic(
    path: &Path,
    payload: &str,
    default_name: &str,
) -> Result<(), CompositorError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| {
            CompositorError::Memory(format!(
                "failed to create state directory {}: {err}",
                parent.display()
            ))
        })?;
    }

    let file_name = path.file_name().map_or_else(
        || String::from(default_name),
        |n| n.to_string_lossy().into_owned(),
    );
    let tmp_path = path.with_file_name(format!(".{file_name}.tmp.{}", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        let mut file = File::create(&tmp_path)?;
        file.write_all(payload.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(CompositorError::Memory(format!(
            "failed to write temporary state file {}: {err}",
            tmp_path.display()
        )));
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(CompositorError::Memory(format!(
            "failed to rename {} to {}: {err}",
            tmp_path.display(),
            path.display()
        )));
    }
    Ok(())
}

enum MemoryCommand {
    Schedule(WindowMemoryStore),
    Flush(WindowMemoryStore, SyncSender<Result<(), CompositorError>>),
    Shutdown(
        Option<WindowMemoryStore>,
        SyncSender<Result<(), CompositorError>>,
    ),
}

/// Handle to the single dedicated background writer thread for `window_memory.json`.
pub(crate) struct MemoryWriter {
    path: PathBuf,
    tx: Option<Sender<MemoryCommand>>,
    worker: Option<JoinHandle<()>>,
}

impl MemoryWriter {
    /// Spawns the dedicated background persistence thread targeting `path` with the canonical
    /// 300 ms debounce duration.
    pub(crate) fn new(path: PathBuf) -> Result<Self, CompositorError> {
        Self::with_debounce(path, DEBOUNCE_DURATION)
    }

    /// Spawns the background persistence thread with a custom debounce interval (used in tests).
    pub(crate) fn with_debounce(
        path: PathBuf,
        debounce: Duration,
    ) -> Result<Self, CompositorError> {
        let (tx, rx) = mpsc::channel::<MemoryCommand>();
        let worker_path = path.clone();

        let worker = thread::Builder::new()
            .name(String::from("gwm-memory-writer"))
            .spawn(move || run_worker_loop(&worker_path, debounce, &rx))
            .map_err(|err| {
                CompositorError::Memory(format!("failed to spawn memory writer thread: {err}"))
            })?;

        Ok(Self {
            path,
            tx: Some(tx),
            worker: Some(worker),
        })
    }

    /// Schedules a debounced background save of `store` (non-blocking).
    pub(crate) fn schedule_save(&self, store: &WindowMemoryStore) {
        if let Some(tx) = &self.tx
            && let Err(err) = tx.send(MemoryCommand::Schedule(store.clone()))
        {
            warn!(%err, "memory writer channel closed; dropping debounced save");
        }
    }

    /// Flushes `store` synchronously to disk immediately on the worker thread.
    pub(crate) fn flush(&self, store: &WindowMemoryStore) -> Result<(), CompositorError> {
        let Some(tx) = &self.tx else {
            return write_atomic(&self.path, store);
        };
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        tx.send(MemoryCommand::Flush(store.clone(), ack_tx))
            .map_err(|err| CompositorError::Memory(format!("memory writer stopped: {err}")))?;
        ack_rx
            .recv()
            .map_err(|err| CompositorError::Memory(format!("memory flush ack failed: {err}")))?
    }

    /// Synchronously flushes any pending or provided state and joins the background thread.
    pub(crate) fn shutdown(
        &mut self,
        final_store: Option<&WindowMemoryStore>,
    ) -> Result<(), CompositorError> {
        let mut flush_result = if let Some(store) = final_store {
            self.flush(store)
        } else {
            Ok(())
        };
        if let Some(tx) = self.tx.take() {
            let (ack_tx, ack_rx) = mpsc::sync_channel(1);
            if tx.send(MemoryCommand::Shutdown(None, ack_tx)).is_ok()
                && let Ok(res) = ack_rx.recv()
                && flush_result.is_ok()
            {
                flush_result = res;
            }
        }
        if let Some(handle) = self.worker.take()
            && handle.join().is_err()
        {
            warn!("memory writer thread panicked during shutdown");
        }
        flush_result
    }
}

impl Drop for MemoryWriter {
    fn drop(&mut self) {
        let _ = self.shutdown(None);
    }
}

fn run_worker_loop(path: &Path, debounce: Duration, rx: &mpsc::Receiver<MemoryCommand>) {
    let mut pending: Option<WindowMemoryStore> = None;
    let mut deadline: Option<Instant> = None;

    loop {
        let recv_result = match deadline {
            Some(target) => {
                let remaining = target.saturating_duration_since(Instant::now());
                rx.recv_timeout(remaining)
            }
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };

        match recv_result {
            Ok(MemoryCommand::Schedule(store)) => {
                pending = Some(store);
                deadline = Some(Instant::now() + debounce);
            }
            Ok(MemoryCommand::Flush(store, ack)) => {
                pending = None;
                deadline = None;
                let res = write_atomic(path, &store);
                let _ = ack.send(res);
            }
            Ok(MemoryCommand::Shutdown(final_store, ack)) => {
                let to_write = final_store.or_else(|| pending.take());
                let res = match to_write {
                    Some(store) => write_atomic(path, &store),
                    None => Ok(()),
                };
                let _ = ack.send(res);
                break;
            }
            Err(RecvTimeoutError::Timeout) => {
                deadline = None;
                if let Some(store) = pending.take()
                    && let Err(err) = write_atomic(path, &store)
                {
                    warn!(path = %path.display(), %err, "debounced window memory write failed");
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                if let Some(store) = pending.take()
                    && let Err(err) = write_atomic(path, &store)
                {
                    warn!(path = %path.display(), %err, "final window memory write failed");
                }
                break;
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
mod tests {
    use gwm_core::{NormalizedRect, PersistedMode, WindowMemoryEntry};

    use super::*;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!(
            "gwm-memory-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn debounced_writer_collapses_rapid_updates_and_persists_atomically() {
        let dir = unique_temp_dir("debounce");
        let path = dir.join("window_memory.dev.json");
        let mut writer =
            MemoryWriter::with_debounce(path.clone(), Duration::from_millis(60)).unwrap();

        let mut store = WindowMemoryStore::new();
        for i in 0..5 {
            store.upsert(
                "foot",
                WindowMemoryEntry {
                    output_edid: String::from("GSM5C7C"),
                    mode: PersistedMode::Floating,
                    floating: NormalizedRect::new(0.1 + f64::from(i) * 0.01, 0.1, 0.5, 0.5),
                },
            );
            writer.schedule_save(&store);
        }

        // Wait past the debounce interval and confirm the latest update landed cleanly.
        thread::sleep(Duration::from_millis(160));
        let loaded = load_memory_store(&path);
        assert_eq!(loaded, store);

        // Synchronous flush persists immediately without waiting for debounce.
        store.upsert(
            "discord",
            WindowMemoryEntry {
                output_edid: String::from("9987"),
                mode: PersistedMode::Maximized,
                floating: NormalizedRect::DEFAULT_FLOATING,
            },
        );
        writer.flush(&store).unwrap();
        let loaded_after_flush = load_memory_store(&path);
        assert_eq!(loaded_after_flush, store);

        writer.shutdown(Some(&store)).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_memory_file_is_backed_up_and_returns_empty_store() {
        let dir = unique_temp_dir("corrupt");
        let path = dir.join("window_memory.json");
        let garbage = "{ not valid json !!!";
        fs::write(&path, garbage).unwrap();

        let loaded = load_memory_store(&path);
        assert!(loaded.is_empty());

        let backups: Vec<PathBuf> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().contains(".corrupt."))
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read_to_string(&backups[0]).unwrap(), garbage);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_memory_file_returns_empty_store() {
        let dir = unique_temp_dir("missing");
        let path = dir.join("nonexistent.json");
        let loaded = load_memory_store(&path);
        assert!(loaded.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shader_state_atomic_roundtrip_and_missing_or_corrupt_fallback() {
        let dir = unique_temp_dir("shader_state");
        let memory_path = dir.join("window_memory.json");
        let prod_path = resolve_shader_state_path(&memory_path, false);
        let dev_path = resolve_shader_state_path(&memory_path, true);
        assert_eq!(prod_path, dir.join("shader_state.json"));
        assert_eq!(dev_path, dir.join("shader_state.dev.json"));

        let defaults = ShaderState::default();
        assert_eq!(load_shader_state(&prod_path, defaults), defaults);

        let mut custom = defaults;
        custom.srgb_clamp = false;
        custom.ips_sharpen = true;
        custom.ips_sharpen_strength = 0.42;
        custom.oled_idle_dim = false;
        custom.oled_idle_timeout_secs = 450;
        custom.oled_dim_factor = 0.55;
        // Ephemeral live dim multiplier should always reset to 1.0 on reload.
        custom.dp1_dim_current = 0.6;

        write_shader_state_atomic(&prod_path, &custom).unwrap();
        let reloaded = load_shader_state(&prod_path, defaults);
        assert!(!reloaded.srgb_clamp);
        assert!(reloaded.ips_sharpen);
        assert!((reloaded.ips_sharpen_strength - 0.42).abs() < 1e-5);
        assert!(!reloaded.oled_idle_dim);
        assert_eq!(reloaded.oled_idle_timeout_secs, 450);
        assert!((reloaded.oled_dim_factor - 0.55).abs() < 1e-5);
        assert!((reloaded.dp1_dim_current - 1.0).abs() < 1e-5);

        // Corrupt JSON backs up cleanly and falls back to defaults.
        fs::write(&prod_path, "{ corrupt shader json").unwrap();
        let recovered = load_shader_state(&prod_path, defaults);
        assert_eq!(recovered, defaults);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vrr_mode_atomic_roundtrip_and_missing_or_corrupt_fallback() {
        let dir = unique_temp_dir("vrr_state");
        let memory_path = dir.join("window_memory.json");
        let prod_path = resolve_vrr_state_path(&memory_path, false);
        let dev_path = resolve_vrr_state_path(&memory_path, true);
        assert_eq!(prod_path, dir.join("vrr_state.json"));
        assert_eq!(dev_path, dir.join("vrr_state.dev.json"));

        assert_eq!(load_vrr_mode(&prod_path, VrrMode::Games), VrrMode::Games);

        write_vrr_mode_atomic(&prod_path, VrrMode::Off).unwrap();
        assert_eq!(load_vrr_mode(&prod_path, VrrMode::Games), VrrMode::Off);

        write_vrr_mode_atomic(&prod_path, VrrMode::Fullscreen).unwrap();
        assert_eq!(
            load_vrr_mode(&prod_path, VrrMode::Games),
            VrrMode::Fullscreen
        );

        fs::write(&prod_path, "{ corrupt vrr json").unwrap();
        assert_eq!(load_vrr_mode(&prod_path, VrrMode::Games), VrrMode::Games);

        let _ = fs::remove_dir_all(&dir);
    }
}
