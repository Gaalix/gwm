#!/usr/bin/env python3
"""Wayland-native NVIDIA Ada undervolt + dynamic Ryzen per-CCD EPP perf daemon.

Zero external dependencies (Python 3 stdlib + ctypes against libnvidia-ml.so.1,
with nvidia-smi fallback for persistence/clocks/power limit).

Profiles (defaults tuned for RTX 4070 Ti SUPER + Ryzen 9 7900X + open-back MMX 330 PRO):
  - desktop (Responsive & Quiet Desktop):
      * GPU: GPC V/F offset 0 MHz, Mem V/F offset 0 MHz, reset locked clocks,
             power limit 150 W (prevents transient spikes from breaking 0-RPM fan stop).
      * CPU: all cores scaling_governor=powersave, EPP=balance_performance,
             scaling_min_freq=amd_pstate_lowest_nonlinear_freq (~3007 MHz; avoids
             415 MHz ramp stutter on 240 Hz desktop + 8K mouse); aligns PPD to balanced.
  - game (Cool & Quiet Ada Undervolt + Per-CCD Performance):
      * GPU: persistence=1, GPC V/F offset +150 MHz, Mem V/F offset 0 MHz,
             locked clocks 210..2610 MHz, power limit 220 W.
      * CPU: dynamic per-CCD EPP from /sys/.../cache/index3/shared_cpu_list:
             - CCD 0 (games):         governor=powersave, EPP=performance
             - CCD 1 (gwm+pipewire):  governor=powersave, EPP=balance_performance

Daemon control socket:
  Unix stream socket at /run/gwm-perf/control.sock (0660, group gal-borinc)
  accepting NDJSON requests:
    {"op": "set", "profile": "game" | "desktop"}
    {"op": "status"}
    {"op": "ping"}

Optional overrides: /etc/gwm-perf.conf (TOML or JSON).
"""

from __future__ import annotations

import argparse
import ctypes
import dataclasses
import grp
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time
import tomllib
from pathlib import Path
from typing import Any

DEFAULT_SOCKET_PATH = Path("/run/gwm-perf/control.sock")
DEFAULT_CONFIG_PATH = Path("/etc/gwm-perf.conf")
DEFAULT_GROUP = "gal-borinc"

# NVML enum constants (verified against NVIDIA driver 580.178.04)
NVML_SUCCESS = 0
NVML_FEATURE_DISABLED = 0
NVML_FEATURE_ENABLED = 1
NVML_CLOCK_GRAPHICS = 0
NVML_CLOCK_MEM = 2
NVML_TEMPERATURE_GPU = 0

# Safety clamps so config typos cannot pass dangerous GPU offsets
MIN_GPC_OFFSET_MHZ = -500
MAX_GPC_OFFSET_MHZ = 300
MIN_MEM_OFFSET_MHZ = -1000
MAX_MEM_OFFSET_MHZ = 2000

# Fallback Ryzen 9 7900X CCD topology if sysfs L3 shared_cpu_list is absent
FALLBACK_CCD0 = [0, 1, 2, 3, 4, 5, 12, 13, 14, 15, 16, 17]
FALLBACK_CCD1 = [6, 7, 8, 9, 10, 11, 18, 19, 20, 21, 22, 23]

VALID_PROFILES = ("desktop", "game")


def log(msg: str) -> None:
    ts = time.strftime("%Y-%m-%dT%H:%M:%S")
    print(f"[{ts}] [gwm-perf-helper] {msg}", file=sys.stderr, flush=True)


# ---------------------------------------------------------------------------
# Configuration (/etc/gwm-perf.conf with safe defaults)
# ---------------------------------------------------------------------------


@dataclasses.dataclass
class DesktopProfileConfig:
    gpu_gpc_vf_offset_mhz: int = 0
    gpu_mem_vf_offset_mhz: int = 0
    gpu_power_limit_w: int = 150
    cpu_governor: str = "powersave"
    cpu_epp: str = "balance_performance"
    cpu_set_min_freq: bool = False
    ppd_profile: str = "balanced"


@dataclasses.dataclass
class GameProfileConfig:
    gpu_persistence: bool = True
    gpu_gpc_vf_offset_mhz: int = 150
    gpu_mem_vf_offset_mhz: int = 0
    gpu_lock_clocks: bool = True
    gpu_lock_clock_min_mhz: int = 210
    gpu_lock_clock_max_mhz: int = 2610
    gpu_power_limit_w: int = 220
    cpu_ccd0_governor: str = "powersave"
    cpu_ccd0_epp: str = "performance"
    cpu_ccd1_governor: str = "powersave"
    cpu_ccd1_epp: str = "balance_performance"
    cpu_set_min_freq: bool = False
    ppd_profile: str = "balanced"


@dataclasses.dataclass
class PerfConfig:
    gpu_index: int = 0
    restore_power_limit_w: int = 285
    desktop: DesktopProfileConfig = dataclasses.field(default_factory=DesktopProfileConfig)
    game: GameProfileConfig = dataclasses.field(default_factory=GameProfileConfig)
    config_source: str = "defaults"


def _clamp(val: int, lo: int, hi: int) -> int:
    return max(lo, min(hi, val))


def _apply_section(target: Any, raw: Any) -> None:
    if not isinstance(raw, dict):
        return
    for field in dataclasses.fields(target):
        if field.name not in raw:
            continue
        val = raw[field.name]
        cur = getattr(target, field.name)
        if isinstance(cur, bool):
            setattr(target, field.name, bool(val))
        elif isinstance(cur, int):
            try:
                setattr(target, field.name, int(val))
            except (TypeError, ValueError):
                pass
        elif isinstance(cur, str):
            setattr(target, field.name, str(val))


def load_config(config_path: Path) -> PerfConfig:
    cfg = PerfConfig()
    if not config_path.is_file():
        return cfg

    try:
        raw_bytes = config_path.read_bytes()
        text = raw_bytes.decode("utf-8")
        stripped = text.lstrip()
        if config_path.suffix.lower() == ".json" or stripped.startswith("{"):
            data = json.loads(text)
        else:
            data = tomllib.loads(text)
    except (OSError, UnicodeDecodeError, json.JSONDecodeError, tomllib.TOMLDecodeError) as exc:
        log(f"warning: failed to parse {config_path} ({exc}); using built-in defaults")
        return cfg

    if not isinstance(data, dict):
        return cfg

    if "gpu_index" in data:
        try:
            cfg.gpu_index = max(0, int(data["gpu_index"]))
        except (TypeError, ValueError):
            pass
    if "restore_power_limit_w" in data:
        try:
            cfg.restore_power_limit_w = max(50, int(data["restore_power_limit_w"]))
        except (TypeError, ValueError):
            pass

    _apply_section(cfg.desktop, data.get("desktop"))
    _apply_section(cfg.game, data.get("game"))

    # Safety clamp V/F offsets
    cfg.desktop.gpu_gpc_vf_offset_mhz = _clamp(
        cfg.desktop.gpu_gpc_vf_offset_mhz, MIN_GPC_OFFSET_MHZ, MAX_GPC_OFFSET_MHZ
    )
    cfg.desktop.gpu_mem_vf_offset_mhz = _clamp(
        cfg.desktop.gpu_mem_vf_offset_mhz, MIN_MEM_OFFSET_MHZ, MAX_MEM_OFFSET_MHZ
    )
    cfg.game.gpu_gpc_vf_offset_mhz = _clamp(
        cfg.game.gpu_gpc_vf_offset_mhz, MIN_GPC_OFFSET_MHZ, MAX_GPC_OFFSET_MHZ
    )
    cfg.game.gpu_mem_vf_offset_mhz = _clamp(
        cfg.game.gpu_mem_vf_offset_mhz, MIN_MEM_OFFSET_MHZ, MAX_MEM_OFFSET_MHZ
    )
    cfg.config_source = str(config_path)
    return cfg


# ---------------------------------------------------------------------------
# NVML ctypes wrapper (with nvidia-smi fallback)
# ---------------------------------------------------------------------------


class NvmlError(RuntimeError):
    def __init__(self, code: int, message: str) -> None:
        super().__init__(f"NVML error {code}: {message}")
        self.code = code


class NvmlClient:
    """Thin, verified ctypes binding to libnvidia-ml.so.1."""

    def __init__(self, gpu_index: int = 0) -> None:
        self.gpu_index = gpu_index
        self._lib: ctypes.CDLL | None = None
        self._handle: ctypes.c_void_p | None = None
        self._initialized = False
        self.available = False
        self.init_error: str | None = None
        self._open()

    def _open(self) -> None:
        lib_candidates = (
            "libnvidia-ml.so.1",
            "/usr/lib/x86_64-linux-gnu/libnvidia-ml.so.1",
            "libnvidia-ml.so",
        )
        lib: ctypes.CDLL | None = None
        last_err: str | None = None
        for cand in lib_candidates:
            try:
                lib = ctypes.CDLL(cand)
                break
            except OSError as exc:
                last_err = str(exc)

        if lib is None:
            self.init_error = last_err or "libnvidia-ml.so.1 not found"
            return

        self._lib = lib
        self._bind_signatures(lib)

        rc = lib.nvmlInit_v2()
        if rc != NVML_SUCCESS:
            self.init_error = self._err_str(rc)
            return
        self._initialized = True

        dev = ctypes.c_void_p()
        rc = lib.nvmlDeviceGetHandleByIndex_v2(ctypes.c_uint(self.gpu_index), ctypes.byref(dev))
        if rc != NVML_SUCCESS:
            self.init_error = f"device {self.gpu_index}: {self._err_str(rc)}"
            return

        self._handle = dev
        self.available = True

    def _bind_signatures(self, lib: ctypes.CDLL) -> None:
        c_int = ctypes.c_int
        c_uint = ctypes.c_uint
        c_void_p = ctypes.c_void_p
        c_char_p = ctypes.c_char_p
        p_int = ctypes.POINTER(c_int)
        p_uint = ctypes.POINTER(c_uint)
        p_void_p = ctypes.POINTER(c_void_p)

        def bind(name: str, argtypes: list[Any], restype: Any = c_int) -> None:
            fn = getattr(lib, name, None)
            if fn is not None:
                fn.argtypes = argtypes
                fn.restype = restype

        bind("nvmlInit_v2", [])
        bind("nvmlShutdown", [])
        bind("nvmlErrorString", [c_int], c_char_p)
        bind("nvmlSystemGetDriverVersion", [c_char_p, c_uint])
        bind("nvmlDeviceGetHandleByIndex_v2", [c_uint, p_void_p])
        bind("nvmlDeviceGetName", [c_void_p, c_char_p, c_uint])
        bind("nvmlDeviceGetPowerUsage", [c_void_p, p_uint])
        bind("nvmlDeviceGetPowerManagementLimit", [c_void_p, p_uint])
        bind("nvmlDeviceGetPowerManagementDefaultLimit", [c_void_p, p_uint])
        bind("nvmlDeviceGetPowerManagementLimitConstraints", [c_void_p, p_uint, p_uint])
        bind("nvmlDeviceGetClockInfo", [c_void_p, c_uint, p_uint])
        bind("nvmlDeviceGetMaxClockInfo", [c_void_p, c_uint, p_uint])
        bind("nvmlDeviceGetTemperature", [c_void_p, c_uint, p_uint])
        bind("nvmlDeviceGetFanSpeed", [c_void_p, p_uint])
        bind("nvmlDeviceGetPersistenceMode", [c_void_p, p_uint])
        bind("nvmlDeviceGetGpcClkVfOffset", [c_void_p, p_int])
        bind("nvmlDeviceGetMemClkVfOffset", [c_void_p, p_int])
        # Mutating setters (require root / CAP_SYS_ADMIN)
        bind("nvmlDeviceSetPersistenceMode", [c_void_p, c_uint])
        bind("nvmlDeviceSetGpcClkVfOffset", [c_void_p, c_int])
        bind("nvmlDeviceSetMemClkVfOffset", [c_void_p, c_int])
        bind("nvmlDeviceSetGpuLockedClocks", [c_void_p, c_uint, c_uint])
        bind("nvmlDeviceResetGpuLockedClocks", [c_void_p])
        bind("nvmlDeviceSetPowerManagementLimit", [c_void_p, c_uint])

    def _err_str(self, rc: int) -> str:
        if self._lib is not None and hasattr(self._lib, "nvmlErrorString"):
            raw = self._lib.nvmlErrorString(rc)
            if raw:
                return raw.decode("utf-8", errors="replace")
        return f"code={rc}"

    def _check(self, rc: int, op: str) -> None:
        if rc != NVML_SUCCESS:
            raise NvmlError(rc, f"{op}: {self._err_str(rc)}")

    def close(self) -> None:
        if self._initialized and self._lib is not None:
            try:
                self._lib.nvmlShutdown()
            except Exception:
                pass
            self._initialized = False
            self._handle = None
            self.available = False

    def __enter__(self) -> NvmlClient:
        return self

    def __exit__(self, *_exc: Any) -> None:
        self.close()

    # -- Read-only queries (work unprivileged!) --

    def get_status(self) -> dict[str, Any]:
        if not self.available or self._lib is None or self._handle is None:
            return {"available": False, "backend": "none", "error": self.init_error}

        lib = self._lib
        dev = self._handle
        out: dict[str, Any] = {
            "available": True,
            "backend": "nvml-ctypes",
            "gpu_index": self.gpu_index,
        }

        drv_buf = ctypes.create_string_buffer(80)
        if lib.nvmlSystemGetDriverVersion(drv_buf, 80) == NVML_SUCCESS:
            out["driver_version"] = drv_buf.value.decode("utf-8", errors="replace")

        name_buf = ctypes.create_string_buffer(96)
        if lib.nvmlDeviceGetName(dev, name_buf, 96) == NVML_SUCCESS:
            out["name"] = name_buf.value.decode("utf-8", errors="replace")

        val_u = ctypes.c_uint()
        val_u2 = ctypes.c_uint()
        val_i = ctypes.c_int()

        if lib.nvmlDeviceGetPowerUsage(dev, ctypes.byref(val_u)) == NVML_SUCCESS:
            out["power_draw_w"] = round(val_u.value / 1000.0, 2)
        if lib.nvmlDeviceGetPowerManagementLimit(dev, ctypes.byref(val_u)) == NVML_SUCCESS:
            out["power_limit_w"] = round(val_u.value / 1000.0, 1)
        if lib.nvmlDeviceGetPowerManagementDefaultLimit(dev, ctypes.byref(val_u)) == NVML_SUCCESS:
            out["power_default_limit_w"] = round(val_u.value / 1000.0, 1)
        if (
            lib.nvmlDeviceGetPowerManagementLimitConstraints(
                dev, ctypes.byref(val_u), ctypes.byref(val_u2)
            )
            == NVML_SUCCESS
        ):
            out["power_min_limit_w"] = round(val_u.value / 1000.0, 1)
            out["power_max_limit_w"] = round(val_u2.value / 1000.0, 1)

        if lib.nvmlDeviceGetClockInfo(dev, NVML_CLOCK_GRAPHICS, ctypes.byref(val_u)) == NVML_SUCCESS:
            out["clock_graphics_mhz"] = int(val_u.value)
        if lib.nvmlDeviceGetClockInfo(dev, NVML_CLOCK_MEM, ctypes.byref(val_u)) == NVML_SUCCESS:
            out["clock_mem_mhz"] = int(val_u.value)
        if (
            lib.nvmlDeviceGetMaxClockInfo(dev, NVML_CLOCK_GRAPHICS, ctypes.byref(val_u))
            == NVML_SUCCESS
        ):
            out["clock_max_graphics_mhz"] = int(val_u.value)

        if hasattr(lib, "nvmlDeviceGetGpcClkVfOffset"):
            if lib.nvmlDeviceGetGpcClkVfOffset(dev, ctypes.byref(val_i)) == NVML_SUCCESS:
                out["gpc_vf_offset_mhz"] = int(val_i.value)
        if hasattr(lib, "nvmlDeviceGetMemClkVfOffset"):
            if lib.nvmlDeviceGetMemClkVfOffset(dev, ctypes.byref(val_i)) == NVML_SUCCESS:
                out["mem_vf_offset_mhz"] = int(val_i.value)

        if lib.nvmlDeviceGetTemperature(dev, NVML_TEMPERATURE_GPU, ctypes.byref(val_u)) == NVML_SUCCESS:
            out["temperature_c"] = int(val_u.value)
        if lib.nvmlDeviceGetFanSpeed(dev, ctypes.byref(val_u)) == NVML_SUCCESS:
            out["fan_speed_pct"] = int(val_u.value)
        if lib.nvmlDeviceGetPersistenceMode(dev, ctypes.byref(val_u)) == NVML_SUCCESS:
            out["persistence_mode"] = bool(val_u.value)

        return out

    def get_power_bounds_mw(self) -> tuple[int, int, int]:
        """Return (min_mw, max_mw, default_mw) with safe RTX 4070 Ti SUPER fallbacks."""
        min_mw, max_mw, def_mw = 100_000, 285_000, 285_000
        if not self.available or self._lib is None or self._handle is None:
            return min_mw, max_mw, def_mw
        lo = ctypes.c_uint()
        hi = ctypes.c_uint()
        df = ctypes.c_uint()
        if (
            self._lib.nvmlDeviceGetPowerManagementLimitConstraints(
                self._handle, ctypes.byref(lo), ctypes.byref(hi)
            )
            == NVML_SUCCESS
        ):
            min_mw, max_mw = int(lo.value), int(hi.value)
        if (
            self._lib.nvmlDeviceGetPowerManagementDefaultLimit(self._handle, ctypes.byref(df))
            == NVML_SUCCESS
        ):
            def_mw = int(df.value)
        return min_mw, max_mw, def_mw

    # -- Mutating setters (NVML primary, nvidia-smi fallback where applicable) --

    def _run_nvidia_smi(self, args: list[str]) -> None:
        smi = shutil.which("nvidia-smi")
        if not smi:
            raise RuntimeError("nvidia-smi not found for fallback")
        cmd = [smi, "-i", str(self.gpu_index), *args]
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=5.0, check=False)
        if proc.returncode != 0:
            err = (proc.stderr or proc.stdout).strip()
            raise RuntimeError(f"nvidia-smi {' '.join(args)} failed: {err}")

    def set_persistence_mode(self, enabled: bool) -> str:
        mode = NVML_FEATURE_ENABLED if enabled else NVML_FEATURE_DISABLED
        if self.available and self._lib is not None and self._handle is not None:
            try:
                rc = self._lib.nvmlDeviceSetPersistenceMode(self._handle, ctypes.c_uint(mode))
                self._check(rc, "nvmlDeviceSetPersistenceMode")
                return f"nvml:persistence={int(enabled)}"
            except NvmlError as exc:
                # Fallback to nvidia-smi
                self._run_nvidia_smi(["-pm", "1" if enabled else "0"])
                return f"nvidia-smi:persistence={int(enabled)} (after {exc})"
        self._run_nvidia_smi(["-pm", "1" if enabled else "0"])
        return f"nvidia-smi:persistence={int(enabled)}"

    def set_gpc_vf_offset(self, offset_mhz: int) -> str:
        if not self.available or self._lib is None or self._handle is None:
            raise RuntimeError("NVML unavailable for GPC V/F offset")
        if not hasattr(self._lib, "nvmlDeviceSetGpcClkVfOffset"):
            raise RuntimeError("nvmlDeviceSetGpcClkVfOffset symbol not found")
        rc = self._lib.nvmlDeviceSetGpcClkVfOffset(self._handle, ctypes.c_int(offset_mhz))
        self._check(rc, f"nvmlDeviceSetGpcClkVfOffset({offset_mhz})")
        return f"nvml:gpc_vf_offset={offset_mhz:+d}MHz"

    def set_mem_vf_offset(self, offset_mhz: int) -> str:
        if not self.available or self._lib is None or self._handle is None:
            raise RuntimeError("NVML unavailable for Mem V/F offset")
        if not hasattr(self._lib, "nvmlDeviceSetMemClkVfOffset"):
            raise RuntimeError("nvmlDeviceSetMemClkVfOffset symbol not found")
        rc = self._lib.nvmlDeviceSetMemClkVfOffset(self._handle, ctypes.c_int(offset_mhz))
        self._check(rc, f"nvmlDeviceSetMemClkVfOffset({offset_mhz})")
        return f"nvml:mem_vf_offset={offset_mhz:+d}MHz"

    def set_locked_clocks(self, min_mhz: int, max_mhz: int) -> str:
        if self.available and self._lib is not None and self._handle is not None:
            try:
                rc = self._lib.nvmlDeviceSetGpuLockedClocks(
                    self._handle, ctypes.c_uint(min_mhz), ctypes.c_uint(max_mhz)
                )
                self._check(rc, f"nvmlDeviceSetGpuLockedClocks({min_mhz},{max_mhz})")
                return f"nvml:locked_clocks={min_mhz}..{max_mhz}MHz"
            except NvmlError as exc:
                self._run_nvidia_smi(["-lgc", f"{min_mhz},{max_mhz}"])
                return f"nvidia-smi:locked_clocks={min_mhz}..{max_mhz}MHz (after {exc})"
        self._run_nvidia_smi(["-lgc", f"{min_mhz},{max_mhz}"])
        return f"nvidia-smi:locked_clocks={min_mhz}..{max_mhz}MHz"

    def reset_locked_clocks(self) -> str:
        if self.available and self._lib is not None and self._handle is not None:
            try:
                rc = self._lib.nvmlDeviceResetGpuLockedClocks(self._handle)
                self._check(rc, "nvmlDeviceResetGpuLockedClocks")
                return "nvml:locked_clocks=reset"
            except NvmlError as exc:
                self._run_nvidia_smi(["-rgc"])
                return f"nvidia-smi:locked_clocks=reset (after {exc})"
        self._run_nvidia_smi(["-rgc"])
        return "nvidia-smi:locked_clocks=reset"

    def set_power_limit_mw(self, limit_mw: int) -> str:
        min_mw, max_mw, _ = self.get_power_bounds_mw()
        clamped_mw = _clamp(limit_mw, min_mw, max_mw)
        if self.available and self._lib is not None and self._handle is not None:
            try:
                rc = self._lib.nvmlDeviceSetPowerManagementLimit(
                    self._handle, ctypes.c_uint(clamped_mw)
                )
                self._check(rc, f"nvmlDeviceSetPowerManagementLimit({clamped_mw})")
                return f"nvml:power_limit={clamped_mw // 1000}W"
            except NvmlError as exc:
                self._run_nvidia_smi(["-pl", str(clamped_mw // 1000)])
                return f"nvidia-smi:power_limit={clamped_mw // 1000}W (after {exc})"
        self._run_nvidia_smi(["-pl", str(clamped_mw // 1000)])
        return f"nvidia-smi:power_limit={clamped_mw // 1000}W"


# ---------------------------------------------------------------------------
# CPU Topology (dynamic CCD0 / CCD1 detection) & amd-pstate-epp control
# ---------------------------------------------------------------------------


def parse_cpu_list(spec: str) -> list[int]:
    cpus: list[int] = []
    for part in spec.strip().split(","):
        part = part.strip()
        if not part:
            continue
        if "-" in part:
            lo_s, hi_s = part.split("-", 1)
            cpus.extend(range(int(lo_s), int(hi_s) + 1))
        else:
            cpus.append(int(part))
    return sorted(set(cpus))


def format_cpu_list(cpus: list[int]) -> str:
    if not cpus:
        return ""
    ordered = sorted(set(cpus))
    ranges: list[str] = []
    start = prev = ordered[0]
    for cpu in ordered[1:]:
        if cpu == prev + 1:
            prev = cpu
        else:
            ranges.append(f"{start}-{prev}" if start != prev else str(start))
            start = prev = cpu
    ranges.append(f"{start}-{prev}" if start != prev else str(start))
    return ",".join(ranges)


def detect_ccd_topology() -> dict[str, Any]:
    """Detect per-CCD logical CPUs dynamically from L3 cache shared_cpu_list."""
    cpu_root = Path("/sys/devices/system/cpu")
    groups_map: dict[tuple[int, ...], list[int]] = {}
    all_cpus: list[int] = []

    if cpu_root.is_dir():
        for entry in cpu_root.iterdir():
            name = entry.name
            if not name.startswith("cpu") or not name[3:].isdigit():
                continue
            cpu_id = int(name[3:])
            if (entry / "cpufreq").is_dir():
                all_cpus.append(cpu_id)
            l3_file = entry / "cache" / "index3" / "shared_cpu_list"
            if l3_file.is_file():
                try:
                    parsed = parse_cpu_list(l3_file.read_text(encoding="utf-8"))
                    if parsed:
                        groups_map[tuple(parsed)] = parsed
                except (OSError, ValueError):
                    pass

    all_cpus.sort()
    groups = sorted(groups_map.values(), key=lambda g: g[0])

    if len(groups) >= 2:
        ccd0 = groups[0]
        ccd1 = sorted(c for grp_cpus in groups[1:] for c in grp_cpus)
        source = "sysfs-l3"
    elif len(groups) == 1:
        ccd0 = groups[0]
        ccd1 = []
        source = "sysfs-l3-single"
    else:
        ccd0 = list(FALLBACK_CCD0)
        ccd1 = list(FALLBACK_CCD1)
        if not all_cpus:
            all_cpus = sorted(ccd0 + ccd1)
        source = "fallback-7900x"

    return {
        "source": source,
        "all_cpus": all_cpus or sorted(set(ccd0 + ccd1)),
        "ccd0": ccd0,
        "ccd1": ccd1,
        "ccd0_list": format_cpu_list(ccd0),
        "ccd1_list": format_cpu_list(ccd1),
    }


def _read_sysfs_text(path: Path) -> str | None:
    try:
        return path.read_text(encoding="utf-8").strip()
    except OSError:
        return None


def _write_sysfs_text(path: Path, value: str) -> None:
    path.write_text(f"{value}\n", encoding="utf-8")


def get_ppd_profile() -> str | None:
    bin_path = shutil.which("powerprofilesctl")
    if not bin_path:
        return None
    try:
        proc = subprocess.run(
            [bin_path, "get"],
            capture_output=True,
            text=True,
            timeout=3.0,
            check=False,
        )
        if proc.returncode == 0:
            val = proc.stdout.strip()
            return val or None
    except (OSError, subprocess.SubprocessError):
        pass
    return None


def set_ppd_profile(
    profile: str,
    dry_run: bool,
    *,
    allow_unavailable: bool = False,
) -> str | None:
    bin_path = shutil.which("powerprofilesctl")
    if not bin_path:
        return None
    cur = get_ppd_profile()
    if cur == profile:
        return f"ppd:already={profile}"
    if cur is None and allow_unavailable:
        return "ppd:skipped(unavailable)"
    if dry_run:
        return f"[dry-run] powerprofilesctl set {profile} (current={cur})"
    try:
        proc = subprocess.run(
            [bin_path, "set", profile],
            capture_output=True,
            text=True,
            timeout=5.0,
            check=False,
        )
        if proc.returncode != 0:
            err = (proc.stderr or proc.stdout).strip()
            if allow_unavailable and (
                "(choose from )" in err
                or "ServiceUnknown" in err
                or "NameHasNoOwner" in err
                or "NoReply" in err
            ):
                return "ppd:skipped(unavailable)"
            raise RuntimeError(f"powerprofilesctl set {profile} failed: {err}")
        return f"ppd:{cur}->{profile}"
    except (OSError, subprocess.SubprocessError) as exc:
        if allow_unavailable:
            return "ppd:skipped(unavailable)"
        raise RuntimeError(f"powerprofilesctl error: {exc}") from exc


def get_cpu_status(topo: dict[str, Any]) -> dict[str, Any]:
    cpu_root = Path("/sys/devices/system/cpu")
    driver = _read_sysfs_text(cpu_root / "cpu0" / "cpufreq" / "scaling_driver")

    def summarize(cpus: list[int]) -> dict[str, Any]:
        govs: set[str] = set()
        epps: set[str] = set()
        min_freqs: set[int] = set()
        cpuinfo_mins: set[int] = set()
        cur_freqs: list[int] = []
        for cid in cpus:
            base = cpu_root / f"cpu{cid}" / "cpufreq"
            g = _read_sysfs_text(base / "scaling_governor")
            e = _read_sysfs_text(base / "energy_performance_preference")
            sf = _read_sysfs_text(base / "scaling_min_freq")
            cm = _read_sysfs_text(base / "cpuinfo_min_freq")
            cf = _read_sysfs_text(base / "scaling_cur_freq")
            if g:
                govs.add(g)
            if e:
                epps.add(e)
            if sf and sf.isdigit():
                min_freqs.add(int(sf))
            if cm and cm.isdigit():
                cpuinfo_mins.add(int(cm))
            if cf and cf.isdigit():
                cur_freqs.append(int(cf))
        return {
            "cpus": format_cpu_list(cpus),
            "count": len(cpus),
            "governors": sorted(govs),
            "epp": sorted(epps),
            "scaling_min_freq_mhz": sorted({round(f / 1000.0, 1) for f in min_freqs}),
            "cpuinfo_min_freq_mhz": sorted({round(f / 1000.0, 1) for f in cpuinfo_mins}),
            "avg_cur_freq_mhz": round((sum(cur_freqs) / len(cur_freqs)) / 1000.0, 1)
            if cur_freqs
            else None,
        }

    return {
        "scaling_driver": driver,
        "ppd_profile": get_ppd_profile(),
        "topology_source": topo["source"],
        "ccd0": summarize(topo["ccd0"]),
        "ccd1": summarize(topo["ccd1"]),
    }


def apply_cpu_group(
    cpus: list[int],
    governor: str,
    epp: str,
    set_min_freq: bool,
    dry_run: bool,
    label: str,
) -> tuple[str, list[str]]:
    """Apply governor -> EPP -> scaling_min_freq (exact order required by amd-pstate-epp)."""
    cpu_root = Path("/sys/devices/system/cpu")
    warnings: list[str] = []
    if not cpus:
        return f"cpu[{label}]:none", warnings

    if dry_run:
        min_note = (
            ", scaling_min_freq=cpuinfo_min_freq"
            if set_min_freq
            else ", scaling_min_freq=lowest_nonlinear_freq"
        )
        return (
            f"[dry-run] cpu[{label}={format_cpu_list(cpus)}]: "
            f"governor={governor}, epp={epp}{min_note}"
        ), warnings

    written = 0
    for cid in cpus:
        base = cpu_root / f"cpu{cid}" / "cpufreq"
        if not base.is_dir():
            continue

        # 1. scaling_governor MUST be written BEFORE EPP on amd-pstate-epp
        gov_path = base / "scaling_governor"
        if gov_path.is_file():
            cur_gov = _read_sysfs_text(gov_path)
            if cur_gov != governor:
                try:
                    _write_sysfs_text(gov_path, governor)
                except OSError as exc:
                    warnings.append(f"cpu{cid} governor={governor}: {exc}")

        # 2. energy_performance_preference
        epp_path = base / "energy_performance_preference"
        if epp_path.is_file():
            cur_epp = _read_sysfs_text(epp_path)
            if cur_epp != epp:
                try:
                    _write_sysfs_text(epp_path, epp)
                except OSError as exc:
                    warnings.append(f"cpu{cid} epp={epp}: {exc}")

        # 3. scaling_min_freq: use cpuinfo_min_freq only when explicitly opted in,
        # otherwise restore amd_pstate_lowest_nonlinear_freq (~3007 MHz on 7900X) so Zen 4
        # stays out of the high-latency sub-nonlinear frequency cliff at 240 Hz + 8K mouse.
        min_dst = base / "scaling_min_freq"
        if set_min_freq:
            target_min = _read_sysfs_text(base / "cpuinfo_min_freq")
        else:
            target_min = _read_sysfs_text(base / "amd_pstate_lowest_nonlinear_freq")
        if target_min:
            cur_min = _read_sysfs_text(min_dst)
            if cur_min != target_min:
                try:
                    _write_sysfs_text(min_dst, target_min)
                except OSError as exc:
                    warnings.append(f"cpu{cid} scaling_min_freq={target_min}: {exc}")

        written += 1

    min_note = ", min_freq=cpuinfo_min" if set_min_freq else ", min_freq=lowest_nonlinear"
    return (
        f"cpu[{label}={format_cpu_list(cpus)} ({written} CPUs)]: "
        f"governor={governor}, epp={epp}{min_note}"
    ), warnings


# ---------------------------------------------------------------------------
# Performance Controller (Desktop / Game / Clean Shutdown Revert)
# ---------------------------------------------------------------------------


class PerfController:
    def __init__(self, cfg: PerfConfig, dry_run: bool = False) -> None:
        self.cfg = cfg
        self.dry_run = dry_run
        self.topo = detect_ccd_topology()
        self.nvml = NvmlClient(gpu_index=cfg.gpu_index)
        self.active_profile: str | None = None
        self.last_transition_at: float | None = None
        self._lock = threading.Lock()

    def close(self) -> None:
        self.nvml.close()

    def _run_gpu_step(
        self,
        dry_desc: str,
        fn: Any,
        actions: list[str],
        warnings: list[str],
    ) -> None:
        if self.dry_run:
            actions.append(f"[dry-run] {dry_desc}")
            return
        try:
            actions.append(fn())
        except Exception as exc:
            warnings.append(f"{dry_desc} failed: {exc}")

    def apply_profile(self, profile: str) -> dict[str, Any]:
        if profile not in VALID_PROFILES:
            raise ValueError(f"unknown profile '{profile}' (expected one of {VALID_PROFILES})")

        with self._lock:
            actions: list[str] = []
            warnings: list[str] = []

            if profile == "desktop":
                dc = self.cfg.desktop
                # GPU: clear V/F offsets, unlock clocks, cap PL at 150 W (zero-RPM quiet)
                self._run_gpu_step(
                    f"nvml:gpc_vf_offset={dc.gpu_gpc_vf_offset_mhz:+d}MHz",
                    lambda: self.nvml.set_gpc_vf_offset(dc.gpu_gpc_vf_offset_mhz),
                    actions,
                    warnings,
                )
                self._run_gpu_step(
                    f"nvml:mem_vf_offset={dc.gpu_mem_vf_offset_mhz:+d}MHz",
                    lambda: self.nvml.set_mem_vf_offset(dc.gpu_mem_vf_offset_mhz),
                    actions,
                    warnings,
                )
                self._run_gpu_step(
                    "nvml:locked_clocks=reset",
                    self.nvml.reset_locked_clocks,
                    actions,
                    warnings,
                )
                self._run_gpu_step(
                    f"nvml:power_limit={dc.gpu_power_limit_w}W",
                    lambda: self.nvml.set_power_limit_mw(dc.gpu_power_limit_w * 1000),
                    actions,
                    warnings,
                )

                # Align PPD FIRST so power-profiles-daemon doesn't overwrite our sysfs EPP
                if dc.ppd_profile:
                    try:
                        note = set_ppd_profile(dc.ppd_profile, dry_run=self.dry_run)
                        if note:
                            actions.append(note)
                    except Exception as exc:
                        warnings.append(str(exc))

                # CPU: all cores powersave + balance_power + min_freq=cpuinfo_min_freq
                act, warns = apply_cpu_group(
                    self.topo["all_cpus"],
                    governor=dc.cpu_governor,
                    epp=dc.cpu_epp,
                    set_min_freq=dc.cpu_set_min_freq,
                    dry_run=self.dry_run,
                    label="all",
                )
                actions.append(act)
                warnings.extend(warns)

            elif profile == "game":
                gc = self.cfg.game
                # GPU: persistence -> Ada undervolt V/F offset -> clock ceiling -> 220 W PL
                if gc.gpu_persistence:
                    self._run_gpu_step(
                        "nvml:persistence=1",
                        lambda: self.nvml.set_persistence_mode(True),
                        actions,
                        warnings,
                    )
                self._run_gpu_step(
                    f"nvml:gpc_vf_offset={gc.gpu_gpc_vf_offset_mhz:+d}MHz",
                    lambda: self.nvml.set_gpc_vf_offset(gc.gpu_gpc_vf_offset_mhz),
                    actions,
                    warnings,
                )
                self._run_gpu_step(
                    f"nvml:mem_vf_offset={gc.gpu_mem_vf_offset_mhz:+d}MHz",
                    lambda: self.nvml.set_mem_vf_offset(gc.gpu_mem_vf_offset_mhz),
                    actions,
                    warnings,
                )
                if gc.gpu_lock_clocks:
                    self._run_gpu_step(
                        f"nvml:locked_clocks={gc.gpu_lock_clock_min_mhz}..{gc.gpu_lock_clock_max_mhz}MHz",
                        lambda: self.nvml.set_locked_clocks(
                            gc.gpu_lock_clock_min_mhz, gc.gpu_lock_clock_max_mhz
                        ),
                        actions,
                        warnings,
                    )
                self._run_gpu_step(
                    f"nvml:power_limit={gc.gpu_power_limit_w}W",
                    lambda: self.nvml.set_power_limit_mw(gc.gpu_power_limit_w * 1000),
                    actions,
                    warnings,
                )

                # Keep PPD in balanced (never performance, which locks out per-CCD EPP)
                if gc.ppd_profile:
                    try:
                        note = set_ppd_profile(gc.ppd_profile, dry_run=self.dry_run)
                        if note:
                            actions.append(note)
                    except Exception as exc:
                        warnings.append(str(exc))

                # CPU: CCD 0 (games) -> performance EPP; CCD 1 (gwm + pipewire) -> balance_performance
                act0, w0 = apply_cpu_group(
                    self.topo["ccd0"],
                    governor=gc.cpu_ccd0_governor,
                    epp=gc.cpu_ccd0_epp,
                    set_min_freq=gc.cpu_set_min_freq,
                    dry_run=self.dry_run,
                    label="ccd0",
                )
                actions.append(act0)
                warnings.extend(w0)

                if self.topo["ccd1"]:
                    act1, w1 = apply_cpu_group(
                        self.topo["ccd1"],
                        governor=gc.cpu_ccd1_governor,
                        epp=gc.cpu_ccd1_epp,
                        set_min_freq=gc.cpu_set_min_freq,
                        dry_run=self.dry_run,
                        label="ccd1",
                    )
                    actions.append(act1)
                    warnings.extend(w1)

            self.active_profile = profile
            self.last_transition_at = time.time()
            log(
                f"applied profile={profile} (dry_run={self.dry_run}): "
                + "; ".join(actions)
                + (f" | warnings={warnings}" if warnings else "")
            )
            return {
                "ok": len(warnings) == 0,
                "profile": profile,
                "dry_run": self.dry_run,
                "actions": actions,
                "warnings": warnings,
            }

    def revert_on_shutdown(self) -> dict[str, Any]:
        """Revert GPU offsets to 0, unlock clocks, restore 285W default PL, restore desktop CPU."""
        with self._lock:
            actions: list[str] = []
            warnings: list[str] = []
            _, _, hw_def_mw = self.nvml.get_power_bounds_mw()
            restore_mw = hw_def_mw if hw_def_mw > 0 else self.cfg.restore_power_limit_w * 1000
            restore_w = restore_mw // 1000

            self._run_gpu_step(
                "nvml:gpc_vf_offset=+0MHz",
                lambda: self.nvml.set_gpc_vf_offset(0),
                actions,
                warnings,
            )
            self._run_gpu_step(
                "nvml:mem_vf_offset=+0MHz",
                lambda: self.nvml.set_mem_vf_offset(0),
                actions,
                warnings,
            )
            self._run_gpu_step(
                "nvml:locked_clocks=reset",
                self.nvml.reset_locked_clocks,
                actions,
                warnings,
            )
            self._run_gpu_step(
                f"nvml:power_limit={restore_w}W (stock default)",
                lambda: self.nvml.set_power_limit_mw(restore_mw),
                actions,
                warnings,
            )

            dc = self.cfg.desktop
            if dc.ppd_profile:
                try:
                    note = set_ppd_profile(
                        dc.ppd_profile,
                        dry_run=self.dry_run,
                        allow_unavailable=True,
                    )
                    if note:
                        actions.append(note)
                except Exception as exc:
                    warnings.append(str(exc))

            act, warns = apply_cpu_group(
                self.topo["all_cpus"],
                governor=dc.cpu_governor,
                epp=dc.cpu_epp,
                set_min_freq=dc.cpu_set_min_freq,
                dry_run=self.dry_run,
                label="all",
            )
            actions.append(act)
            warnings.extend(warns)

            self.active_profile = None
            log(
                f"shutdown revert complete (dry_run={self.dry_run}): "
                + "; ".join(actions)
                + (f" | warnings={warnings}" if warnings else "")
            )
            return {"ok": len(warnings) == 0, "actions": actions, "warnings": warnings}

    def reconcile_if_drifted(self) -> bool:
        """Detect & heal external CPU EPP/min_freq or GPU PL drift (e.g., upower/PPD or suspend/resume).

        Uses 2-4 tiny sysfs/NVML reads when clean; only writes if drift is detected.
        """
        if self.dry_run or self.active_profile is None:
            return False

        profile = self.active_profile
        cpu_root = Path("/sys/devices/system/cpu")
        cpu_drifted: list[str] = []
        gpu_drifted: list[str] = []

        def _check_cpu(cid: int, exp_gov: str, exp_epp: str, check_min: bool, label: str) -> None:
            base = cpu_root / f"cpu{cid}" / "cpufreq"
            if not base.is_dir():
                return
            gov = _read_sysfs_text(base / "scaling_governor")
            epp = _read_sysfs_text(base / "energy_performance_preference")
            if gov and gov != exp_gov:
                cpu_drifted.append(f"{label}:gov={gov}!={exp_gov}")
            if epp and epp != exp_epp:
                cpu_drifted.append(f"{label}:epp={epp}!={exp_epp}")
            if check_min:
                exp_min = _read_sysfs_text(base / "cpuinfo_min_freq")
            else:
                exp_min = _read_sysfs_text(base / "amd_pstate_lowest_nonlinear_freq")
            cur_min = _read_sysfs_text(base / "scaling_min_freq")
            if exp_min and cur_min and cur_min != exp_min:
                cpu_drifted.append(f"{label}:min_freq={cur_min}!={exp_min}")

        if profile == "desktop":
            dc = self.cfg.desktop
            if self.topo["ccd0"]:
                _check_cpu(
                    self.topo["ccd0"][0],
                    dc.cpu_governor,
                    dc.cpu_epp,
                    dc.cpu_set_min_freq,
                    "ccd0",
                )
            if self.topo["ccd1"]:
                _check_cpu(
                    self.topo["ccd1"][0],
                    dc.cpu_governor,
                    dc.cpu_epp,
                    dc.cpu_set_min_freq,
                    "ccd1",
                )
            exp_pl = float(dc.gpu_power_limit_w)
        elif profile == "game":
            gc = self.cfg.game
            if self.topo["ccd0"]:
                _check_cpu(
                    self.topo["ccd0"][0],
                    gc.cpu_ccd0_governor,
                    gc.cpu_ccd0_epp,
                    gc.cpu_set_min_freq,
                    "ccd0",
                )
            if self.topo["ccd1"]:
                _check_cpu(
                    self.topo["ccd1"][0],
                    gc.cpu_ccd1_governor,
                    gc.cpu_ccd1_epp,
                    gc.cpu_set_min_freq,
                    "ccd1",
                )
            exp_pl = float(gc.gpu_power_limit_w)
        else:
            return False

        # Check GPU power limit (catches post-suspend/resume reset back to 285 W)
        if self.nvml.available:
            gpu_st = self.nvml.get_status()
            cur_pl = gpu_st.get("power_limit_w")
            min_mw, max_mw, _ = self.nvml.get_power_bounds_mw()
            clamped_pl = _clamp(int(exp_pl * 1000), min_mw, max_mw) / 1000.0
            if isinstance(cur_pl, (int, float)) and abs(cur_pl - clamped_pl) > 2.0:
                gpu_drifted.append(f"gpu_pl={cur_pl:.1f}W!={clamped_pl:.1f}W")

        if not cpu_drifted and not gpu_drifted:
            return False

        if gpu_drifted:
            log(f"detected hardware drift in profile={profile} ({', '.join(gpu_drifted + cpu_drifted)}); re-applying profile")
            self.apply_profile(profile)
            return True

        # CPU-only drift (e.g. upower/PPD reset): re-apply only CPU groups cleanly
        with self._lock:
            actions: list[str] = []
            warnings: list[str] = []
            if profile == "desktop":
                dc = self.cfg.desktop
                act, warns = apply_cpu_group(
                    self.topo["all_cpus"],
                    governor=dc.cpu_governor,
                    epp=dc.cpu_epp,
                    set_min_freq=dc.cpu_set_min_freq,
                    dry_run=self.dry_run,
                    label="all",
                )
                actions.append(act)
                warnings.extend(warns)
            elif profile == "game":
                gc = self.cfg.game
                act0, w0 = apply_cpu_group(
                    self.topo["ccd0"],
                    governor=gc.cpu_ccd0_governor,
                    epp=gc.cpu_ccd0_epp,
                    set_min_freq=gc.cpu_set_min_freq,
                    dry_run=self.dry_run,
                    label="ccd0",
                )
                actions.append(act0)
                warnings.extend(w0)
                if self.topo["ccd1"]:
                    act1, w1 = apply_cpu_group(
                        self.topo["ccd1"],
                        governor=gc.cpu_ccd1_governor,
                        epp=gc.cpu_ccd1_epp,
                        set_min_freq=gc.cpu_set_min_freq,
                        dry_run=self.dry_run,
                        label="ccd1",
                    )
                    actions.append(act1)
                    warnings.extend(w1)
            log(
                f"healed CPU drift in profile={profile} ({', '.join(cpu_drifted)}): "
                + "; ".join(actions)
                + (f" | warnings={warnings}" if warnings else "")
            )
        return True

    def get_status(self) -> dict[str, Any]:
        return {
            "active_profile": self.active_profile,
            "last_transition_at": self.last_transition_at,
            "config_source": self.cfg.config_source,
            "gpu": self.nvml.get_status(),
            "cpu": get_cpu_status(self.topo),
            "configured_profiles": {
                "desktop": dataclasses.asdict(self.cfg.desktop),
                "game": dataclasses.asdict(self.cfg.game),
            },
        }


# ---------------------------------------------------------------------------
# Unix Socket NDJSON Daemon & Client
# ---------------------------------------------------------------------------


def query_daemon(socket_path: Path, request: dict[str, Any], timeout: float = 2.0) -> dict[str, Any]:
    payload = (json.dumps(request) + "\n").encode("utf-8")
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
        sock.settimeout(timeout)
        sock.connect(str(socket_path))
        sock.sendall(payload)
        chunks: list[bytes] = []
        while True:
            chunk = sock.recv(16384)
            if not chunk:
                break
            chunks.append(chunk)
            if b"\n" in chunk:
                break
    raw = b"".join(chunks).split(b"\n", 1)[0].decode("utf-8", errors="replace").strip()
    if not raw:
        raise RuntimeError("empty response from gwm-perf-helper daemon")
    resp = json.loads(raw)
    if not isinstance(resp, dict):
        raise RuntimeError("invalid non-object JSON response from daemon")
    return resp


class PerfDaemon:
    def __init__(
        self,
        controller: PerfController,
        socket_path: Path,
        group_name: str,
    ) -> None:
        self.controller = controller
        self.socket_path = socket_path
        self.group_name = group_name
        self._stop_event = threading.Event()
        self._server_sock: socket.socket | None = None

    def request_stop(self) -> None:
        self._stop_event.set()
        if self._server_sock is not None:
            try:
                self._server_sock.close()
            except OSError:
                pass

    def _prepare_socket(self) -> socket.socket:
        parent = self.socket_path.parent
        parent.mkdir(parents=True, exist_ok=True)
        try:
            os.chmod(parent, 0o755)
        except OSError:
            pass

        if self.socket_path.exists() or self.socket_path.is_socket():
            self.socket_path.unlink(missing_ok=True)

        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        # Restrict umask while binding so socket is never momentarily world-writable
        old_umask = os.umask(0o117)
        try:
            srv.bind(str(self.socket_path))
        finally:
            os.umask(old_umask)

        if self.group_name:
            try:
                gid = grp.getgrnam(self.group_name).gr_gid
                os.chown(self.socket_path, -1, gid)
            except KeyError:
                log(f"warning: group '{self.group_name}' not found; leaving default socket group")
            except PermissionError:
                log(
                    f"warning: cannot chown {self.socket_path} to group '{self.group_name}' (not root)"
                )

        os.chmod(self.socket_path, 0o660)
        srv.listen(16)
        srv.settimeout(0.5)
        return srv

    def _handle_client(self, conn: socket.socket) -> None:
        with conn:
            conn.settimeout(2.0)
            try:
                chunks: list[bytes] = []
                total = 0
                while total < 8192:
                    chunk = conn.recv(4096)
                    if not chunk:
                        break
                    chunks.append(chunk)
                    total += len(chunk)
                    if b"\n" in chunk:
                        break
                line = b"".join(chunks).split(b"\n", 1)[0].decode("utf-8", errors="replace").strip()
                if not line:
                    return
                req = json.loads(line)
                resp = self._dispatch(req)
            except (OSError, ValueError, json.JSONDecodeError) as exc:
                resp = {"ok": False, "error": str(exc)}

            try:
                conn.sendall((json.dumps(resp) + "\n").encode("utf-8"))
            except OSError:
                pass

    def _dispatch(self, req: Any) -> dict[str, Any]:
        if not isinstance(req, dict):
            return {"ok": False, "error": "request must be a JSON object"}
        op = req.get("op")
        if op == "ping":
            return {"ok": True, "pong": True, "active_profile": self.controller.active_profile}
        if op == "status":
            return {"ok": True, "status": self.controller.get_status()}
        if op == "set":
            profile = req.get("profile")
            if not isinstance(profile, str) or profile not in VALID_PROFILES:
                return {
                    "ok": False,
                    "error": f"invalid profile {profile!r}; expected 'desktop' or 'game'",
                }
            return self.controller.apply_profile(profile)
        return {"ok": False, "error": f"unknown op {op!r}"}

    def run(self) -> int:
        # Apply desktop profile immediately on daemon startup
        self.controller.apply_profile("desktop")

        srv = self._prepare_socket()
        self._server_sock = srv
        log(
            f"listening on {self.socket_path} (mode=0660, group={self.group_name}, "
            f"pid={os.getpid()}, dry_run={self.controller.dry_run})"
        )

        reconcile_interval = 15.0
        last_reconcile = time.monotonic()

        try:
            while not self._stop_event.is_set():
                try:
                    conn, _ = srv.accept()
                except socket.timeout:
                    now = time.monotonic()
                    if (now - last_reconcile) >= reconcile_interval:
                        last_reconcile = now
                        try:
                            self.controller.reconcile_if_drifted()
                        except Exception as exc:
                            log(f"warning: drift reconcile check failed: {exc}")
                    continue
                except OSError:
                    if self._stop_event.is_set():
                        break
                    raise
                self._handle_client(conn)
                last_reconcile = time.monotonic()
        finally:
            try:
                srv.close()
            except OSError:
                pass
            try:
                self.socket_path.unlink(missing_ok=True)
            except OSError:
                pass
            self.controller.revert_on_shutdown()
            self.controller.close()
            log("stopped cleanly")
        return 0


# ---------------------------------------------------------------------------
# CLI formatting & entrypoint
# ---------------------------------------------------------------------------


def print_status_human(status: dict[str, Any]) -> None:
    daemon_info = status.get("daemon") or {}
    gpu = status.get("gpu") or {}
    cpu = status.get("cpu") or {}
    ccd0 = cpu.get("ccd0") or {}
    ccd1 = cpu.get("ccd1") or {}

    print(f"daemon        : {'running' if daemon_info.get('reachable') else 'not running'} ({daemon_info.get('socket')})")
    print(f"profile       : {status.get('active_profile') or 'unknown (direct probe)'}")
    print(f"config        : {status.get('config_source')}")

    if gpu.get("available"):
        print(
            f"gpu           : {gpu.get('name', '?')} (driver {gpu.get('driver_version', '?')}, "
            f"backend={gpu.get('backend')})"
        )
        print(
            f"gpu_power     : {gpu.get('power_draw_w', '?')} W / limit {gpu.get('power_limit_w', '?')} W "
            f"(default {gpu.get('power_default_limit_w', '?')} W, "
            f"range {gpu.get('power_min_limit_w', '?')}-{gpu.get('power_max_limit_w', '?')} W)"
        )
        print(
            f"gpu_clocks    : gr={gpu.get('clock_graphics_mhz', '?')} MHz "
            f"(max {gpu.get('clock_max_graphics_mhz', '?')} MHz), "
            f"mem={gpu.get('clock_mem_mhz', '?')} MHz, "
            f"gpc_vf={gpu.get('gpc_vf_offset_mhz', '?'):+d} MHz, "
            f"mem_vf={gpu.get('mem_vf_offset_mhz', '?'):+d} MHz"
            if isinstance(gpu.get("gpc_vf_offset_mhz"), int)
            and isinstance(gpu.get("mem_vf_offset_mhz"), int)
            else f"gpu_clocks    : gr={gpu.get('clock_graphics_mhz', '?')} MHz, "
            f"mem={gpu.get('clock_mem_mhz', '?')} MHz"
        )
        print(
            f"gpu_thermal   : {gpu.get('temperature_c', '?')}°C, "
            f"fan={gpu.get('fan_speed_pct', '?')}%, "
            f"persistence={'on' if gpu.get('persistence_mode') else 'off'}"
        )
    else:
        print(f"gpu           : unavailable ({gpu.get('error', 'unknown')})")

    print(
        f"cpu_driver    : {cpu.get('scaling_driver') or 'unknown'} | "
        f"ppd={cpu.get('ppd_profile') or 'n/a'} | topology={cpu.get('topology_source')}"
    )
    print(
        f"cpu_ccd0      : [{ccd0.get('cpus')}] gov={','.join(ccd0.get('governors', []))} "
        f"epp={','.join(ccd0.get('epp', []))} "
        f"min={ccd0.get('scaling_min_freq_mhz')} MHz (hw_min={ccd0.get('cpuinfo_min_freq_mhz')} MHz) "
        f"avg={ccd0.get('avg_cur_freq_mhz')} MHz"
    )
    if ccd1.get("count"):
        print(
            f"cpu_ccd1      : [{ccd1.get('cpus')}] gov={','.join(ccd1.get('governors', []))} "
            f"epp={','.join(ccd1.get('epp', []))} "
            f"min={ccd1.get('scaling_min_freq_mhz')} MHz (hw_min={ccd1.get('cpuinfo_min_freq_mhz')} MHz) "
            f"avg={ccd1.get('avg_cur_freq_mhz')} MHz"
        )


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Wayland-native NVIDIA Ada undervolt + dynamic Ryzen per-CCD EPP helper."
    )
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--daemon", action="store_true", help="Run as Unix-socket daemon.")
    mode.add_argument("--status", action="store_true", help="Show live GPU NVML + CPU CCD status.")
    mode.add_argument(
        "--set",
        choices=VALID_PROFILES,
        metavar="{desktop,game}",
        help="Apply a performance profile (directly if root/--dry-run, or via daemon socket).",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Simulate all GPU/CPU/PPD writes without mutating hardware state.",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Emit machine-readable JSON output for --status or --set.",
    )
    parser.add_argument(
        "--socket",
        type=Path,
        default=Path(os.environ.get("GWM_PERF_SOCKET", str(DEFAULT_SOCKET_PATH))),
        help=f"Control Unix socket path (default: {DEFAULT_SOCKET_PATH}).",
    )
    parser.add_argument(
        "--group",
        default=DEFAULT_GROUP,
        help=f"Unix group owning the control socket in --daemon mode (default: {DEFAULT_GROUP}).",
    )
    parser.add_argument(
        "--config",
        type=Path,
        default=DEFAULT_CONFIG_PATH,
        help=f"Optional TOML/JSON overrides file (default: {DEFAULT_CONFIG_PATH}).",
    )
    parser.add_argument(
        "--gpu-index",
        type=int,
        default=None,
        help="Override NVIDIA GPU index (default: 0 or config file).",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    cfg = load_config(args.config)
    if args.gpu_index is not None:
        cfg.gpu_index = max(0, args.gpu_index)

    if args.daemon:
        ctrl = PerfController(cfg, dry_run=args.dry_run)
        daemon = PerfDaemon(ctrl, socket_path=args.socket, group_name=args.group)

        def _on_signal(signum: int, _frame: Any) -> None:
            log(f"received signal {signum}; reverting GPU/CPU state and exiting")
            daemon.request_stop()

        signal.signal(signal.SIGTERM, _on_signal)
        signal.signal(signal.SIGINT, _on_signal)
        return daemon.run()

    if args.status:
        # Prefer daemon status if reachable (and not forcing dry-run), else direct live NVML/sysfs probe
        daemon_reachable = False
        status: dict[str, Any] | None = None
        if args.socket.exists():
            try:
                resp = query_daemon(args.socket, {"op": "status"}, timeout=1.0)
                if resp.get("ok") and isinstance(resp.get("status"), dict):
                    status = resp["status"]
                    daemon_reachable = True
            except Exception:
                daemon_reachable = False

        if status is None:
            ctrl = PerfController(cfg, dry_run=True)
            try:
                status = ctrl.get_status()
            finally:
                ctrl.close()

        status["daemon"] = {"reachable": daemon_reachable, "socket": str(args.socket)}
        if args.json:
            print(json.dumps(status, indent=2))
        else:
            print_status_human(status)
        return 0 if (status.get("gpu") or {}).get("available") else 1

    if args.set:
        # Unprivileged client -> forward to running daemon socket unless --dry-run
        if not args.dry_run and os.geteuid() != 0:
            if args.socket.exists():
                try:
                    resp = query_daemon(
                        args.socket, {"op": "set", "profile": args.set}, timeout=5.0
                    )
                except Exception as exc:
                    print(f"error: failed talking to {args.socket}: {exc}", file=sys.stderr)
                    return 1
                if args.json:
                    print(json.dumps(resp, indent=2))
                else:
                    print(f"profile={args.set} ok={resp.get('ok')}")
                    for act in resp.get("actions", []):
                        print(f"  - {act}")
                    for warn in resp.get("warnings", []):
                        print(f"  ! {warn}", file=sys.stderr)
                return 0 if resp.get("ok") else 1
            print(
                f"error: --set {args.set} requires root or running gwm-perf-helper daemon at {args.socket} "
                "(use --dry-run to preview safely)",
                file=sys.stderr,
            )
            return 1

        ctrl = PerfController(cfg, dry_run=args.dry_run)
        try:
            resp = ctrl.apply_profile(args.set)
        finally:
            ctrl.close()

        if args.json:
            print(json.dumps(resp, indent=2))
        else:
            print(f"profile={args.set} dry_run={args.dry_run} ok={resp.get('ok')}")
            for act in resp.get("actions", []):
                print(f"  - {act}")
            for warn in resp.get("warnings", []):
                print(f"  ! {warn}", file=sys.stderr)
        return 0 if resp.get("ok") else 1

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
