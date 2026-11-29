//! Ryzen 9 7900X Dual-CCD CPU affinity pinning, `SCHED_RR` realtime scheduling, and `mlockall`
//! memory locking (`Milestone 4B.3`).
//!
//! Strictly follows `ARCHITECTURE.md` Section 4:
//! - Every `unsafe` FFI call (`libc::sched_setaffinity`, `libc::sched_setscheduler`,
//!   `libc::mlockall`, `libc::CPU_ZERO`, `libc::CPU_SET`) is isolated inside minimal safe wrappers
//!   with explicit `// SAFETY:` documentation.
//! - Failures due to missing capabilities (`CAP_SYS_NICE`) or low `RLIMIT_MEMLOCK` log structured
//!   `tracing::warn!` messages and NEVER abort compositor startup.

use std::fs;
use std::io;
use std::path::Path;

use gwm_core::RuntimeConfig;
use tracing::{debug, info, warn};

/// Linux sysfs CPU topology root containing `cpu*/cache/index3/shared_cpu_list`.
const SYSFS_CPU_ROOT: &str = "/sys/devices/system/cpu";

/// Maximum CPU index supported by glibc's fixed-size `libc::cpu_set_t`.
#[allow(clippy::cast_sign_loss)]
const MAX_CPU_SET_INDEX: usize = libc::CPU_SETSIZE as usize;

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

/// Enables `SCHED_RR` realtime scheduling on the current thread with clamped `priority`.
fn enable_sched_rr(priority: i32) -> io::Result<()> {
    let clamped = clamp_rt_priority(priority);
    let param = libc::sched_param {
        sched_priority: clamped,
    };

    // SAFETY: `pid = 0` targets the calling thread; `param` is a valid initialized
    // `libc::sched_param` whose `sched_priority` is clamped into POSIX `[1, 99]`, and
    // `sched_setscheduler` only reads `&param` during the syscall.
    #[allow(unsafe_code)]
    let rc = unsafe { libc::sched_setscheduler(0, libc::SCHED_RR, &raw const param) };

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
            Ok(()) => info!(priority = prio, "enabled SCHED_RR realtime scheduling"),
            Err(err) => warn!(
                priority = prio,
                %err,
                "failed to enable SCHED_RR (grant CAP_SYS_NICE via `setcap cap_sys_nice+ep`); continuing with default scheduler"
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
}
