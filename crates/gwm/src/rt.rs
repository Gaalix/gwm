//! Ryzen 9 7900X Dual-CCD CPU affinity pinning, `SCHED_RR` realtime scheduling, and `mlockall`
//! memory locking (`Milestone 4B.3`).
//!
//! Strictly follows `ARCHITECTURE.md` Section 4:
//! - Every `unsafe` FFI call (`libc::sched_getaffinity`, `libc::sched_setaffinity`,
//!   `libc::sched_setscheduler`, `libc::mlockall`, `libc::CPU_ZERO`, `libc::CPU_SET`) is isolated
//!   inside minimal safe wrappers with explicit `// SAFETY:` documentation.
//! - Realtime scheduling ALWAYS sets `SCHED_RESET_ON_FORK`, and child commands spawned by `gwm`
//!   restore the pre-pin CPU affinity mask and `SCHED_OTHER` inside `pre_exec` so apps never
//!   inherit `SCHED_RR` (`RLIMIT_RTTIME` `SIGKILL`) or compositor-only CCD pinning.
//! - Failures due to missing capabilities (`CAP_SYS_NICE`) or low `RLIMIT_MEMLOCK` log structured
//!   `tracing::warn!` messages and NEVER abort compositor startup.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::OnceLock;

use gwm_core::RuntimeConfig;
use tracing::{debug, info, warn};

/// Linux sysfs CPU topology root containing `cpu*/cache/index3/shared_cpu_list`.
const SYSFS_CPU_ROOT: &str = "/sys/devices/system/cpu";

/// Maximum CPU index supported by glibc's fixed-size `libc::cpu_set_t`.
#[allow(clippy::cast_sign_loss)]
const MAX_CPU_SET_INDEX: usize = libc::CPU_SETSIZE as usize;

/// Original process CPU affinity mask captured before `gwm` pins itself to a single CCD.
///
/// Read via lock-free `OnceLock::get()` inside `CommandExt::pre_exec` so every spawned child
/// inherits all host CPUs rather than `gwm`'s dedicated compositor CCD.
static ORIGINAL_CPU_AFFINITY: OnceLock<libc::cpu_set_t> = OnceLock::new();

/// Parses a Linux sysfs CPU list specification (e.g. `"0-5,12-17"`, `"6-11,18-23"`, `"0,2,4"`)
/// into a sorted, deduplicated list of logical CPU indices.
///
/// Malformed or reversed ranges are safely ignored without panicking.
#[must_use]
pub(crate) fn parse_cpu_list(spec: &str) -> Vec<usize> {
    let mut cpus = Vec::new();
    for token in spec.split(',') {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((start_str, end_str)) = trimmed.split_once('-') {
            let Ok(start) = start_str.trim().parse::<usize>() else {
                continue;
            };
            let Ok(end) = end_str.trim().parse::<usize>() else {
                continue;
            };
            if start <= end && end < MAX_CPU_SET_INDEX {
                cpus.extend(start..=end);
            }
        } else if let Ok(cpu) = trimmed.parse::<usize>()
            && cpu < MAX_CPU_SET_INDEX
        {
            cpus.push(cpu);
        }
    }
    cpus.sort_unstable();
    cpus.dedup();
    cpus
}

/// Groups raw sysfs L3 `shared_cpu_list` entries into unique, deterministically ordered CCD
/// CPU sets (sorted by each CCD's lowest logical CPU index: CCD 0 first, CCD 1 second, etc.).
#[must_use]
pub(crate) fn discover_ccds_from_entries<'a>(
    entries: impl IntoIterator<Item = &'a str>,
) -> Vec<Vec<usize>> {
    let mut ccds: Vec<Vec<usize>> = Vec::new();
    for entry in entries {
        let parsed = parse_cpu_list(entry);
        if !parsed.is_empty() && !ccds.contains(&parsed) {
            ccds.push(parsed);
        }
    }
    ccds.sort_by_key(|group| group.first().copied().unwrap_or(usize::MAX));
    ccds
}

/// Discovers host CCD L3 cache domains by reading `/sys/devices/system/cpu/cpu*/cache/index3/shared_cpu_list`.
#[must_use]
pub(crate) fn discover_system_ccds() -> Vec<Vec<usize>> {
    let Ok(entries) = fs::read_dir(SYSFS_CPU_ROOT) else {
        return Vec::new();
    };
    let mut raw_lists = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("cpu")
            || !name_str[3..].bytes().all(|b| b.is_ascii_digit())
            || name_str.len() <= 3
        {
            continue;
        }
        let shared_path = entry.path().join(Path::new("cache/index3/shared_cpu_list"));
        if let Ok(contents) = fs::read_to_string(&shared_path) {
            raw_lists.push(contents);
        }
    }
    discover_ccds_from_entries(raw_lists.iter().map(String::as_str))
}

/// Validates and normalizes a CPU affinity list against `libc::CPU_SETSIZE`.
pub(crate) fn validate_cpu_mask(cpus: &[usize]) -> Result<Vec<usize>, &'static str> {
    if cpus.is_empty() {
        return Err("CPU affinity mask must contain at least one CPU");
    }
    let mut validated = Vec::with_capacity(cpus.len());
    for &cpu in cpus {
        if cpu >= MAX_CPU_SET_INDEX {
            return Err("CPU index exceeds libc::CPU_SETSIZE");
        }
        validated.push(cpu);
    }
    validated.sort_unstable();
    validated.dedup();
    Ok(validated)
}

/// Selects the logical CPU slice belonging to `target_ccd`, if discovered.
#[must_use]
pub(crate) fn select_ccd_cpus(ccds: &[Vec<usize>], target_ccd: u8) -> Option<&[usize]> {
    ccds.get(usize::from(target_ccd))
        .filter(|cpus| !cpus.is_empty())
        .map(Vec::as_slice)
}

/// Clamps a configured `SCHED_RR` priority into POSIX's valid `[1, 99]` realtime priority range.
#[must_use]
pub(crate) fn clamp_rt_priority(priority: i32) -> i32 {
    priority.clamp(1, 99)
}

/// Returns the Linux scheduling policy flags used for the compositor realtime thread:
/// `SCHED_RR | SCHED_RESET_ON_FORK` so forked children automatically revert to `SCHED_OTHER`.
#[must_use]
pub(crate) const fn sched_rr_policy_flags() -> libc::c_int {
    libc::SCHED_RR | libc::SCHED_RESET_ON_FORK
}

/// Captures the current thread's CPU affinity mask via `libc::sched_getaffinity`.
fn capture_current_cpu_affinity() -> io::Result<libc::cpu_set_t> {
    // SAFETY: `cpu_set_t` is a plain C bitset struct; zero-initializing it produces a valid
    // buffer of size `size_of::<libc::cpu_set_t>()` that `sched_getaffinity(0, ...)` populates
    // for the calling thread.
    #[allow(unsafe_code)]
    let (rc, set) = unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        let rc = libc::sched_getaffinity(0, size_of::<libc::cpu_set_t>(), &raw mut set);
        (rc, set)
    };

    if rc == 0 {
        Ok(set)
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Captures and caches the process's original pre-pin CPU affinity mask once.
fn record_original_cpu_affinity_once() -> io::Result<()> {
    if ORIGINAL_CPU_AFFINITY.get().is_some() {
        return Ok(());
    }
    let mask = capture_current_cpu_affinity()?;
    let _ = ORIGINAL_CPU_AFFINITY.set(mask);
    Ok(())
}

/// Async-signal-safe child scheduling reset invoked inside `CommandExt::pre_exec`.
///
/// Resets the forked child process back to `SCHED_OTHER` (priority 0) and restores the original
/// pre-pin CPU affinity mask captured before `gwm` pinned itself to a single CCD.
///
/// Performs ONLY an atomic `OnceLock::get()` read and direct `sched_setscheduler` /
/// `sched_setaffinity` syscalls — zero heap allocations, zero locks, zero logging.
pub(crate) fn reset_child_process_scheduling() {
    let normal_param = libc::sched_param { sched_priority: 0 };
    // SAFETY: `sched_setscheduler(0, SCHED_OTHER, &normal_param)` is an async-signal-safe raw
    // syscall reading a valid stack-allocated `sched_param` with `sched_priority = 0`.
    #[allow(unsafe_code)]
    unsafe {
        let _ = libc::sched_setscheduler(0, libc::SCHED_OTHER, &raw const normal_param);
    }

    if let Some(original_mask) = ORIGINAL_CPU_AFFINITY.get() {
        // SAFETY: `OnceLock::get()` is a lock-free atomic load returning a `'static` reference to
        // a valid `libc::cpu_set_t` captured before `fork`; `sched_setaffinity(0, ...)` is an
        // async-signal-safe syscall that only reads from the pointer.
        #[allow(unsafe_code)]
        unsafe {
            let _ = libc::sched_setaffinity(
                0,
                size_of::<libc::cpu_set_t>(),
                std::ptr::from_ref(original_mask),
            );
        }
    }
}

/// Pins the current thread (the compositor's main DRM/event-loop thread) to `cpus` via
/// `libc::sched_setaffinity`.
fn pin_current_thread_to_cpus(cpus: &[usize]) -> io::Result<()> {
    let valid_cpus =
        validate_cpu_mask(cpus).map_err(|msg| io::Error::new(io::ErrorKind::InvalidInput, msg))?;

    // SAFETY: `cpu_set_t` is a plain C bitset struct; zero-initializing it via `std::mem::zeroed`
    // followed by `libc::CPU_ZERO` yields a valid empty set before setting validated indices
    // strictly `< libc::CPU_SETSIZE`, and `sched_setaffinity(0, sizeof(cpu_set_t), &set)` only
    // reads from `&set` for the duration of the syscall.
    #[allow(unsafe_code)]
    let rc = unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_ZERO(&mut set);
        for cpu in valid_cpus {
            libc::CPU_SET(cpu, &mut set);
        }
        libc::sched_setaffinity(0, size_of::<libc::cpu_set_t>(), &raw const set)
    };

    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Enables `SCHED_RR | SCHED_RESET_ON_FORK` realtime scheduling on the current thread with
/// clamped `priority` so forked children automatically reset to `SCHED_OTHER`.
fn enable_sched_rr(priority: i32) -> io::Result<()> {
    let clamped = clamp_rt_priority(priority);
    let param = libc::sched_param {
        sched_priority: clamped,
    };

    // SAFETY: `pid = 0` targets the calling thread; `param` is a valid initialized
    // `libc::sched_param` whose `sched_priority` is clamped into POSIX `[1, 99]`,
    // `sched_rr_policy_flags()` sets `SCHED_RR | SCHED_RESET_ON_FORK`, and `sched_setscheduler`
    // only reads `&param` during the syscall.
    #[allow(unsafe_code)]
    let rc = unsafe { libc::sched_setscheduler(0, sched_rr_policy_flags(), &raw const param) };

    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Locks all current and future compositor RSS pages in RAM via `mlockall(MCL_CURRENT | MCL_FUTURE)`.
fn lock_process_memory() -> io::Result<()> {
    // SAFETY: `mlockall` takes only bitflags (`MCL_CURRENT | MCL_FUTURE`) with no pointers or
    // aliasing preconditions; kernel enforces `RLIMIT_MEMLOCK` and returns `-1` with `errno`
    // cleanly if unpermitted.
    #[allow(unsafe_code)]
    let rc = unsafe { libc::mlockall(libc::MCL_CURRENT | libc::MCL_FUTURE) };

    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// RAII guard that temporarily drops the compositor thread from `SCHED_RR`/`SCHED_FIFO` back to
/// `SCHED_OTHER` around DRM atomic commits where `nvidia-modeset` may call `nvkms_yield()`
/// (`schedule()`), preventing RT priority inversion against `SCHED_OTHER` `nvidia-modeset`
/// kernel worker threads on the same CCD.
pub(crate) struct ScopedNormalPriority {
    restore: Option<(libc::c_int, libc::sched_param)>,
}

impl Drop for ScopedNormalPriority {
    fn drop(&mut self) {
        if let Some((policy, param)) = self.restore.take() {
            // SAFETY: Restores the exact scheduling policy and `sched_param` previously returned
            // by `sched_getscheduler(0)` / `sched_getparam(0)` for the calling thread.
            #[allow(unsafe_code)]
            unsafe {
                let _ = libc::sched_setscheduler(0, policy, &raw const param);
            }
        }
    }
}

/// Temporarily lowers the calling thread from realtime (`SCHED_RR`/`SCHED_FIFO`) to `SCHED_OTHER`
/// until the returned [`ScopedNormalPriority`] guard is dropped. Safe no-op when already normal.
#[must_use]
pub(crate) fn temporarily_drop_rt_priority() -> ScopedNormalPriority {
    // SAFETY: `sched_getscheduler(0)` and `sched_getparam(0, &mut param)` query the calling
    // thread using stack-allocated `libc::sched_param`.
    #[allow(unsafe_code)]
    let current = unsafe {
        let policy = libc::sched_getscheduler(0);
        if policy < 0 {
            None
        } else {
            let mut param: libc::sched_param = std::mem::zeroed();
            if libc::sched_getparam(0, &raw mut param) == 0 {
                Some((policy, param))
            } else {
                None
            }
        }
    };

    let Some((policy, param)) = current else {
        return ScopedNormalPriority { restore: None };
    };
    let base_policy = policy & !libc::SCHED_RESET_ON_FORK;
    if base_policy != libc::SCHED_RR && base_policy != libc::SCHED_FIFO {
        return ScopedNormalPriority { restore: None };
    }

    let normal_param = libc::sched_param { sched_priority: 0 };
    // SAFETY: Lowers calling thread to `SCHED_OTHER` with priority 0 using stack-allocated param.
    #[allow(unsafe_code)]
    let rc = unsafe { libc::sched_setscheduler(0, libc::SCHED_OTHER, &raw const normal_param) };
    if rc == 0 {
        ScopedNormalPriority {
            restore: Some((policy | libc::SCHED_RESET_ON_FORK, param)),
        }
    } else {
        ScopedNormalPriority { restore: None }
    }
}

/// Applies configured Dual-CCD CPU pinning, `SCHED_RR`, and `mlockall` hardening for native
/// `--udev` sessions (skipped cleanly in nested `--winit` dev sessions).
///
/// Any individual hardening step that lacks OS privileges logs a non-fatal warning and never
/// blocks compositor startup.
pub(crate) fn apply_runtime_hardening(cfg: &RuntimeConfig, is_udev: bool) {
    if !is_udev {
        debug!("skipping RT/CCD/mlock hardening in nested winit dev mode");
        return;
    }

    if let Some(target_ccd) = cfg.pin_ccd {
        if let Err(err) = record_original_cpu_affinity_once() {
            warn!(
                %err,
                "failed to capture pre-pin CPU affinity mask; child processes may inherit CCD pinning"
            );
        }
        let ccds = discover_system_ccds();
        if let Some(cpus) = select_ccd_cpus(&ccds, target_ccd) {
            match pin_current_thread_to_cpus(cpus) {
                Ok(()) => info!(
                    ccd = target_ccd,
                    ?cpus,
                    discovered_ccds = ccds.len(),
                    "pinned compositor thread to target CCD"
                ),
                Err(err) => warn!(
                    ccd = target_ccd,
                    ?cpus,
                    %err,
                    "failed to pin compositor thread to target CCD; continuing unpinned"
                ),
            }
        } else {
            warn!(
                target_ccd,
                discovered_ccds = ccds.len(),
                "requested CCD index not found in sysfs L3 topology; continuing unpinned"
            );
        }
    }

    if let Some(raw_prio) = cfg.rt_priority {
        let prio = clamp_rt_priority(raw_prio);
        match enable_sched_rr(prio) {
            Ok(()) => info!(
                priority = prio,
                reset_on_fork = true,
                "enabled SCHED_RR realtime scheduling with SCHED_RESET_ON_FORK"
            ),
            Err(err) => warn!(
                priority = prio,
                %err,
                "failed to enable SCHED_RR (grant CAP_SYS_NICE via `setcap cap_sys_nice,cap_ipc_lock+ep`); continuing with default scheduler"
            ),
        }
    }

    if cfg.mlock {
        match lock_process_memory() {
            Ok(()) => info!("locked compositor memory pages via mlockall"),
            Err(err) => warn!(
                %err,
                "failed to lock compositor memory via mlockall (check RLIMIT_MEMLOCK / CAP_IPC_LOCK); continuing unlocked"
            ),
        }
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
mod tests {
    use super::*;

    #[test]
    fn parse_cpu_list_handles_ranges_singles_whitespace_and_malformed_tokens() {
        assert_eq!(
            parse_cpu_list("0-5,12-17\n"),
            vec![0, 1, 2, 3, 4, 5, 12, 13, 14, 15, 16, 17]
        );
        assert_eq!(
            parse_cpu_list(" 6-11 , 18-23 "),
            vec![6, 7, 8, 9, 10, 11, 18, 19, 20, 21, 22, 23]
        );
        assert_eq!(parse_cpu_list("3, 1, 3, 2"), vec![1, 2, 3]);
        assert_eq!(parse_cpu_list("9-2,abc,,7"), vec![7]);
        assert_eq!(parse_cpu_list(""), Vec::<usize>::new());
    }

    #[test]
    fn discover_ccds_groups_ryzen_7900x_dual_ccd_topology_deterministically() {
        // Simulated out-of-order sysfs `shared_cpu_list` reads across all 24 logical CPUs.
        let entries = [
            "6-11,18-23\n",
            "0-5,12-17\n",
            "6-11,18-23\n",
            "0-5,12-17\n",
            "",
        ];
        let ccds = discover_ccds_from_entries(entries);
        assert_eq!(ccds.len(), 2);
        assert_eq!(
            select_ccd_cpus(&ccds, 0),
            Some([0, 1, 2, 3, 4, 5, 12, 13, 14, 15, 16, 17].as_slice())
        );
        assert_eq!(
            select_ccd_cpus(&ccds, 1),
            Some([6, 7, 8, 9, 10, 11, 18, 19, 20, 21, 22, 23].as_slice())
        );
        assert_eq!(select_ccd_cpus(&ccds, 2), None);
    }

    #[test]
    fn validate_cpu_mask_and_rt_priority_enforce_safe_bounds() {
        assert!(validate_cpu_mask(&[]).is_err());
        assert!(validate_cpu_mask(&[MAX_CPU_SET_INDEX]).is_err());
        assert!(validate_cpu_mask(&[0, MAX_CPU_SET_INDEX + 10]).is_err());
        assert_eq!(validate_cpu_mask(&[18, 6, 18, 7]).unwrap(), vec![6, 7, 18]);

        assert_eq!(clamp_rt_priority(-5), 1);
        assert_eq!(clamp_rt_priority(0), 1);
        assert_eq!(clamp_rt_priority(10), 10);
        assert_eq!(clamp_rt_priority(150), 99);
    }

    #[test]
    fn sched_rr_policy_sets_reset_on_fork_flag() {
        let policy = sched_rr_policy_flags();
        assert_ne!(policy & libc::SCHED_RESET_ON_FORK, 0);
        assert_eq!(policy & !libc::SCHED_RESET_ON_FORK, libc::SCHED_RR);
    }

    #[test]
    fn child_scheduling_reset_restores_original_cpu_affinity_and_sched_other() {
        fn cpus_in_set(set: &libc::cpu_set_t) -> Vec<usize> {
            let mut cpus = Vec::new();
            for cpu in 0..MAX_CPU_SET_INDEX {
                // SAFETY: `cpu < libc::CPU_SETSIZE` and `set` is a valid initialized `cpu_set_t`.
                #[allow(unsafe_code)]
                let is_set = unsafe { libc::CPU_ISSET(cpu, set) };
                if is_set {
                    cpus.push(cpu);
                }
            }
            cpus
        }

        record_original_cpu_affinity_once().unwrap();
        let original = cpus_in_set(ORIGINAL_CPU_AFFINITY.get().unwrap());
        assert_ne!(original, Vec::<usize>::new());
        let single_cpu = original[0];

        let restored = std::thread::spawn(move || {
            pin_current_thread_to_cpus(&[single_cpu]).unwrap();
            let pinned = cpus_in_set(&capture_current_cpu_affinity().unwrap());
            assert_eq!(pinned, vec![single_cpu]);

            reset_child_process_scheduling();

            let after_reset = cpus_in_set(&capture_current_cpu_affinity().unwrap());
            // SAFETY: `sched_getscheduler(0)` queries the calling thread's scheduling policy.
            #[allow(unsafe_code)]
            let policy = unsafe { libc::sched_getscheduler(0) };
            (after_reset, policy)
        })
        .join()
        .unwrap();

        assert_eq!(restored.0, original);
        assert_eq!(restored.1 & !libc::SCHED_RESET_ON_FORK, libc::SCHED_OTHER);
    }

    #[test]
    fn scoped_normal_priority_is_noop_on_normal_thread() {
        let guard = temporarily_drop_rt_priority();
        assert!(guard.restore.is_none());
        drop(guard);
    }
}
