#!/usr/bin/env python3
"""Hybrid automatic MMX 330 PRO Game audio profile watcher for gwm.

Zero-dependency Python 3 daemon that detects active games from two sources:
  1. Explicit PID registry (${XDG_RUNTIME_DIR}/gwm-games/*.pid) written by
     gwm-game-run.sh (with automatic dead/zombie PID pruning).
  2. Background auto-detection via the gwm IPC socket (window app_ids) and
     /proc scan (Steam reaper, gamescope, Wine/Proton game .exe, SteamAppId /
     Heroic / Lutris game environments), explicitly excluding launchers,
     browsers, editors, chat apps, media players (including Ferrite), and shader
     pre-caching.

On idle -> game active:
  - Saves current default PipeWire sink (unless already mmx330_game) in memory
    and ${XDG_RUNTIME_DIR}/gwm-audio-prev-sink.
  - Switches default sink to effect_input.mmx330_game via wpctl.
  - Locks PipeWire clock.force-quantum to 256 via pw-metadata.

On game active -> idle:
  - Waits IDLE_GRACE_SECS (default 4.0s) to avoid flicker across launcher ->
    game handoffs.
  - Restores previous sink (fallback effect_input.mmx330_music) and resets
    clock.force-quantum to 0.
"""

from __future__ import annotations

import argparse
import dataclasses
import errno
import fcntl
import json
import os
import re
import signal
import socket
import subprocess
import sys
import threading
import time
from pathlib import Path
from typing import Any

GAME_SINK = "effect_input.mmx330_game"
FALLBACK_SINK = "effect_input.mmx330_music"
GAME_QUANTUM = 256
IDLE_QUANTUM = 0
DEFAULT_POLL_INTERVAL = 1.5
DEFAULT_GRACE_SECS = 4.0
DEFAULT_PERF_SOCKET = Path("/run/gwm-perf/control.sock")
PERF_SOCKET_TIMEOUT = 0.5

_perf_missing_logged = False

# Window app_ids (lowercased) that must NEVER trigger Game mode.
EXCLUDED_APP_IDS: frozenset[str] = frozenset(
    {
        "steam",
        "steamwebhelper",
        "lutris",
        "net.lutris.lutris",
        "heroic",
        "heroicgameslauncher",
        "com.heroicgameslauncher.hgl",
        "bottles",
        "com.usebottles.bottles",
        "google-chrome",
        "google-chrome-stable",
        "chromium",
        "chromium-browser",
        "firefox",
        "firefox-esr",
        "brave-browser",
        "vivaldi-stable",
        "mpv",
        "vlc",
        "celluloid",
        "ferrite",
        "ghostty",
        "com.mitchellh.ghostty",
        "kitty",
        "alacritty",
        "wezterm",
        "org.wezfurlong.wezterm",
        "foot",
        "code",
        "code-oss",
        "codium",
        "antigravity",
        "discord",
        "vesktop",
        "armcord",
        "webcord",
        "slack",
        "telegram-desktop",
        "org.telegram.desktop",
        "spotify",
        "obs",
        "com.obsproject.studio",
        "dolphin",
        "org.kde.dolphin",
        "org.freedesktop.impl.portal.desktop.kde",
        "xdg-desktop-portal-kde",
        "nautilus",
        "org.gnome.nautilus",
        "quickshell",
        "fuzzel",
        "1password",
    }
)

# Windows/Wine system helpers, overlays, crash handlers, and store clients that
# must NEVER trigger Game mode when seen as .exe processes or XWayland app_ids.
EXCLUDED_EXES: frozenset[str] = frozenset(
    {
        "explorer.exe",
        "services.exe",
        "winedevice.exe",
        "plugplay.exe",
        "svchost.exe",
        "rpcss.exe",
        "tabtip.exe",
        "conhost.exe",
        "start.exe",
        "cmd.exe",
        "winecfg.exe",
        "wineboot.exe",
        "winemenubuilder.exe",
        "rundll32.exe",
        "msiexec.exe",
        "regedit.exe",
        "taskmgr.exe",
        "uninstaller.exe",
        "wineconsole.exe",
        "control.exe",
        "net.exe",
        "sc.exe",
        "schtasks.exe",
        "steam.exe",
        "steamwebhelper.exe",
        "steamerrorreporter.exe",
        "steamservice.exe",
        "gameoverlayui.exe",
        "streaming_client.exe",
        "fossilize_replay.exe",
        "battle.net.exe",
        "agent.exe",
        "epicgameslauncher.exe",
        "epicwebhelper.exe",
        "eadesktop.exe",
        "eaapp.exe",
        "eabackgroundservice.exe",
        "origin.exe",
        "upc.exe",
        "ubisoftconnect.exe",
        "ubisoftgamelauncher.exe",
        "riotclientservices.exe",
        "riotclientux.exe",
        "galaxyclient.exe",
        "crashhandler.exe",
        "crashhandler64.exe",
        "crashreporter.exe",
        "bsglauncher.exe",
        "updater.exe",
        "auto_updater.exe",
    }
)

# Native Linux process names (lowercased basename) excluded from SteamAppId /
# environment-based detection so launchers, runtimes, shells, and shader
# pre-caching never trigger Game mode.
EXCLUDED_ENV_PROCS: frozenset[str] = frozenset(
    {
        "steam",
        "steamwebhelper",
        "steamerrorreporter",
        "gameoverlayui",
        "fossilize_replay",
        "reaper",
        "bwrap",
        "pv-bwrap",
        "pv-adverb",
        "pressure-vessel-wrap",
        "pressure-vessel-adverb",
        "steam-runtime-launcher-service",
        "steam-runtime-launch-client",
        "srt-bwrap",
        "wineserver",
        "wine",
        "wine64",
        "wine-preloader",
        "wine64-preloader",
        "proton",
        "python",
        "python3",
        "sh",
        "bash",
        "dash",
        "zsh",
        "fish",
        "env",
        "gamemoderun",
        "mangohud",
        "xdg-open",
        "xdg-dbus-proxy",
        "dbus-daemon",
        "dbus-broker",
        "lutris",
        "heroic",
        "electron",
        "discord",
        "vesktop",
        "spotify",
        "firefox",
        "chrome",
        "google-chrome",
        "mpv",
        "vlc",
        "ferrite",
        "ghostty",
        "code",
        "antigravity",
        "gwm-audio-watcher",
        "gwm-audio-watcher.py",
    }
)

WINDOWS_EXE_RE = re.compile(r"^[a-zA-Z]:[\\/].*\.exe$", re.IGNORECASE)


@dataclasses.dataclass(frozen=True)
class Detection:
    source: str
    detail: str
    pid: int | None = None

    def to_dict(self) -> dict[str, Any]:
        return dataclasses.asdict(self)


def log(msg: str) -> None:
    ts = time.strftime("%Y-%m-%dT%H:%M:%S")
    print(f"[{ts}] [gwm-audio-watcher] {msg}", file=sys.stderr, flush=True)


def get_runtime_dir() -> Path:
    xdg = os.environ.get("XDG_RUNTIME_DIR")
    if xdg:
        return Path(xdg)
    candidate = Path(f"/run/user/{os.getuid()}")
    if candidate.is_dir():
        return candidate
    return Path("/tmp")


def is_pid_alive_and_not_zombie(pid: int) -> bool:
    if pid <= 0:
        return False
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    except OSError:
        return False

    try:
        stat_text = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8", errors="ignore")
        rparen = stat_text.rfind(")")
        if rparen != -1:
            fields = stat_text[rparen + 2 :].split()
            if fields and fields[0] in ("Z", "X", "x"):
                return False
    except OSError:
        return False
    return True


def read_proc_stat_info(pid: int) -> tuple[str, str, str] | None:
    """Return (state, comm, starttime) from /proc/<pid>/stat, or None if unreadable."""
    try:
        with open(f"/proc/{pid}/stat", "rb") as fp:
            raw = fp.read()
    except OSError:
        return None
    lparen = raw.find(b"(")
    rparen = raw.rfind(b")")
    if lparen == -1 or rparen <= lparen:
        return None
    comm = raw[lparen + 1 : rparen].decode("utf-8", errors="replace")
    fields = raw[rparen + 2 :].split()
    if len(fields) <= 19:
        return None
    state = fields[0].decode("ascii", errors="ignore")
    starttime = fields[19].decode("ascii", errors="ignore")
    return state, comm, starttime


def read_proc_comm(pid: int) -> str:
    try:
        with open(f"/proc/{pid}/comm", "r", encoding="utf-8", errors="ignore") as fp:
            return fp.read().strip()
    except OSError:
        return ""


def read_proc_cmdline(pid: int) -> list[str]:
    try:
        with open(f"/proc/{pid}/cmdline", "rb") as fp:
            raw = fp.read()
    except OSError:
        return []
    if not raw:
        return []
    return [part.decode("utf-8", errors="replace") for part in raw.rstrip(b"\x00").split(b"\x00") if part]


def read_proc_exe(pid: int) -> str:
    try:
        return os.readlink(f"/proc/{pid}/exe")
    except OSError:
        return ""


def read_proc_environ_keys(pid: int, wanted: set[str]) -> dict[str, str]:
    found: dict[str, str] = {}
    try:
        with open(f"/proc/{pid}/environ", "rb") as fp:
            raw = fp.read()
    except OSError:
        return found
    for entry in raw.split(b"\x00"):
        if not entry or b"=" not in entry:
            continue
        key_b, val_b = entry.split(b"=", 1)
        key = key_b.decode("utf-8", errors="ignore")
        if key in wanted:
            found[key] = val_b.decode("utf-8", errors="replace")
            if len(found) == len(wanted):
                break
    return found


def has_live_child(pid: int) -> bool:
    # Fast path via /proc/<pid>/task/*/children
    task_dir = Path(f"/proc/{pid}/task")
    try:
        for tid_entry in task_dir.iterdir():
            children_file = tid_entry / "children"
            try:
                text = children_file.read_text(encoding="utf-8", errors="ignore").strip()
            except OSError:
                continue
            for tok in text.split():
                if tok.isdigit() and is_pid_alive_and_not_zombie(int(tok)):
                    return True
    except OSError:
        return False
    return False


def extract_exe_basename(arg: str) -> str | None:
    cleaned = arg.strip().strip('"').strip("'")
    if not cleaned.lower().endswith(".exe"):
        return None
    name = re.split(r"[/\\]", cleaned)[-1].lower()
    return name or None


def is_excluded_exe(exe_name: str) -> bool:
    low = exe_name.lower()
    if low in EXCLUDED_EXES:
        return True
    if low.startswith(("crashhandler", "crashreporter", "wine", "steamwebhelper")):
        return True
    return False


# ---------------------------------------------------------------------------
# Source A: Explicit PID registry (${XDG_RUNTIME_DIR}/gwm-games/*.pid)
# ---------------------------------------------------------------------------


def detect_from_registry(games_dir: Path, prune: bool = True) -> list[Detection]:
    detections: list[Detection] = []
    if not games_dir.is_dir():
        return detections

    for pid_file in sorted(games_dir.glob("*.pid")):
        pid: int | None = None
        try:
            content = pid_file.read_text(encoding="utf-8", errors="ignore").strip()
            if content.isdigit():
                pid = int(content)
            elif pid_file.stem.isdigit():
                pid = int(pid_file.stem)
        except OSError:
            continue

        if pid is None or not is_pid_alive_and_not_zombie(pid):
            if prune:
                try:
                    pid_file.unlink(missing_ok=True)
                except OSError:
                    pass
            continue

        comm = read_proc_comm(pid) or "unknown"
        detections.append(Detection(source="registry", detail=f"pid={pid} ({comm})", pid=pid))

    return detections


# ---------------------------------------------------------------------------
# Source B1: Compositor windows via gwm IPC Unix socket
# ---------------------------------------------------------------------------


def discover_gwm_socket(runtime_dir: Path) -> Path | None:
    env_sock = os.environ.get("GWM_SOCKET")
    if env_sock:
        p = Path(env_sock)
        return p if p.exists() else None

    sock_dir = runtime_dir / "gwm"
    if not sock_dir.is_dir():
        return None

    wayland_display = os.environ.get("WAYLAND_DISPLAY")
    if wayland_display:
        candidate = sock_dir / f"{wayland_display}.sock"
        if candidate.exists():
            return candidate

    socks = sorted(sock_dir.glob("*.sock"))
    if len(socks) == 1:
        return socks[0]
    return None


def query_gwm_windows(runtime_dir: Path) -> list[dict[str, Any]]:
    sock_path = discover_gwm_socket(runtime_dir)
    if sock_path is None:
        return []

    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
            sock.settimeout(0.5)
            sock.connect(str(sock_path))
            sock.sendall(b'{"op":"get_windows"}\n')
            chunks: list[bytes] = []
            while True:
                chunk = sock.recv(8192)
                if not chunk:
                    break
                chunks.append(chunk)
                if b"\n" in chunk:
                    break
            raw = b"".join(chunks).split(b"\n", 1)[0].decode("utf-8", errors="replace").strip()
            if not raw:
                return []
            payload = json.loads(raw)
            if payload.get("status") == "windows" and isinstance(payload.get("windows"), list):
                return payload["windows"]
    except (OSError, ValueError, json.JSONDecodeError):
        return []
    return []


def is_game_app_id(app_id: str) -> bool:
    low = app_id.strip().lower()
    if not low or low in EXCLUDED_APP_IDS:
        return False
    if low.startswith("steam_app_"):
        suffix = low[len("steam_app_") :]
        return suffix != "0" and bool(suffix)
    if low == "gamescope" or low.startswith("gamescope-"):
        return True
    if low.startswith(("lutris-", "lutris_")):
        return True
    if low.endswith(".exe"):
        exe_name = extract_exe_basename(low)
        return exe_name is not None and not is_excluded_exe(exe_name)
    return False


def detect_from_gwm_windows(runtime_dir: Path) -> list[Detection]:
    detections: list[Detection] = []
    for win in query_gwm_windows(runtime_dir):
        app_id = win.get("app_id")
        if not isinstance(app_id, str):
            continue
        if is_game_app_id(app_id):
            title = win.get("title") or ""
            detail = f"app_id={app_id}" + (f" ({title[:48]})" if title else "")
            detections.append(Detection(source="gwm-window", detail=detail))
    return detections


# ---------------------------------------------------------------------------
# Source B2: /proc process scan (user-owned processes only)
# ---------------------------------------------------------------------------


# Negative-match cache for /proc scanning: maps
# pid -> (st_ino, st_ctime_ns, exe_link, stat_sig).
# For normal user processes with a readable /proc/<pid>/exe symlink, a cache hit
# requires only entry.stat() + os.readlink(exe) — avoiding /proc/<pid>/stat,
# /proc/<pid>/cmdline, and /proc/<pid>/environ (mmap_lock / access_process_vm)
# while invalidating immediately on PID reuse (st_ino/st_ctime_ns) or execve()
# (exe_link). When exe_link is empty, stat_sig ("starttime:comm") is checked too.
ProcNegCache = dict[int, tuple[int, int, str, str]]


def detect_from_proc(neg_cache: ProcNegCache | None = None) -> list[Detection]:
    detections: list[Detection] = []
    my_uid = os.getuid()
    my_pid = os.getpid()
    seen_pids: set[int] = set()

    try:
        proc_iter = os.scandir("/proc")
    except OSError:
        return detections

    with proc_iter as entries:
        for entry in entries:
            if not entry.name.isdigit():
                continue
            pid = int(entry.name)
            if pid == my_pid:
                continue

            try:
                st = entry.stat()
            except OSError:
                continue
            if st.st_uid != my_uid:
                continue

            if neg_cache is not None:
                seen_pids.add(pid)

            exe_link = read_proc_exe(pid)
            if exe_link:
                cache_key: tuple[int, int, str, str] = (st.st_ino, st.st_ctime_ns, exe_link, "")
                if neg_cache is not None and neg_cache.get(pid) == cache_key:
                    continue
            else:
                stat_info = read_proc_stat_info(pid)
                if stat_info is None:
                    continue
                state, comm, starttime = stat_info
                if state in ("Z", "X", "x"):
                    if neg_cache is not None:
                        neg_cache.pop(pid, None)
                    continue
                cache_key = (st.st_ino, st.st_ctime_ns, "", f"{starttime}:{comm}")
                if neg_cache is not None and neg_cache.get(pid) == cache_key:
                    continue

            if neg_cache is not None:
                neg_cache.pop(pid, None)

            cmdline = read_proc_cmdline(pid)
            if not cmdline:
                continue

            arg0 = cmdline[0]
            base0 = os.path.basename(arg0).lower()

            # Skip zombies quickly if a match is found below. Never negative-cache
            # gamescope, Steam reaper, or Wine/Proton processes because their child
            # processes or argv state can transition dynamically.
            # 1. gamescope
            if base0 == "gamescope":
                if is_pid_alive_and_not_zombie(pid):
                    detections.append(Detection(source="proc-gamescope", detail=f"pid={pid} gamescope", pid=pid))
                continue

            # 2. Steam reaper: `reaper SteamLaunch AppId=<id> -- ...`
            if base0 == "reaper" and "SteamLaunch" in cmdline:
                app_id_arg = next((a for a in cmdline if a.startswith("AppId=")), None)
                if app_id_arg and app_id_arg != "AppId=0" and has_live_child(pid):
                    detections.append(
                        Detection(source="proc-steam-reaper", detail=f"pid={pid} {app_id_arg}", pid=pid)
                    )
                continue

            # 3. Wine / Proton game .exe
            exe_base = os.path.basename(exe_link).lower() if exe_link else ""
            is_wine_proc = (
                base0 in ("wine", "wine64", "wine-preloader", "wine64-preloader")
                or exe_base in ("wine", "wine64", "wine-preloader", "wine64-preloader")
                or bool(WINDOWS_EXE_RE.match(arg0))
            )
            if is_wine_proc:
                # Check argv[0] first (Proton often sets argv[0] to C:\...\Game.exe),
                # then scan remaining args for the launched .exe.
                matched_exe: str | None = None
                for arg in cmdline:
                    cand = extract_exe_basename(arg)
                    if cand is not None:
                        matched_exe = cand
                        break
                if matched_exe and not is_excluded_exe(matched_exe) and is_pid_alive_and_not_zombie(pid):
                    detections.append(
                        Detection(source="proc-wine", detail=f"pid={pid} {matched_exe}", pid=pid)
                    )
                continue

            # 4. Native / Heroic / Lutris game environment markers
            if (
                base0 in EXCLUDED_ENV_PROCS
                or exe_base in EXCLUDED_ENV_PROCS
                or base0.startswith(("pressure-vessel", "steam-runtime", "srt-", "xdg-", "gvfs"))
            ):
                if neg_cache is not None and base0 != "reaper" and exe_base != "reaper":
                    neg_cache[pid] = cache_key
                continue

            env_vars = read_proc_environ_keys(pid, {"SteamAppId", "HEROIC_APP_NAME", "LUTRIS_GAME_UUID"})
            steam_app_id = env_vars.get("SteamAppId", "").strip()
            if steam_app_id.isdigit() and steam_app_id != "0":
                if is_pid_alive_and_not_zombie(pid):
                    detections.append(
                        Detection(
                            source="proc-steam-env",
                            detail=f"pid={pid} {base0} SteamAppId={steam_app_id}",
                            pid=pid,
                        )
                    )
                continue

            heroic_app = env_vars.get("HEROIC_APP_NAME", "").strip()
            if heroic_app and is_pid_alive_and_not_zombie(pid):
                detections.append(
                    Detection(
                        source="proc-heroic-env",
                        detail=f"pid={pid} {base0} HEROIC_APP_NAME={heroic_app}",
                        pid=pid,
                    )
                )
                continue

            lutris_uuid = env_vars.get("LUTRIS_GAME_UUID", "").strip()
            if lutris_uuid and is_pid_alive_and_not_zombie(pid):
                detections.append(
                    Detection(
                        source="proc-lutris-env",
                        detail=f"pid={pid} {base0} LUTRIS_GAME_UUID={lutris_uuid[:12]}",
                        pid=pid,
                    )
                )
                continue

            if neg_cache is not None:
                neg_cache[pid] = cache_key

    if neg_cache is not None:
        stale_pids = [p for p in neg_cache if p not in seen_pids]
        for p in stale_pids:
            del neg_cache[p]

    return detections


def detect_active_games(
    runtime_dir: Path,
    prune: bool = True,
    proc_neg_cache: ProcNegCache | None = None,
) -> list[Detection]:
    games_dir = runtime_dir / "gwm-games"
    detections: list[Detection] = []
    detections.extend(detect_from_registry(games_dir, prune=prune))
    detections.extend(detect_from_gwm_windows(runtime_dir))
    detections.extend(detect_from_proc(neg_cache=proc_neg_cache))
    return detections


# ---------------------------------------------------------------------------
# PipeWire control helpers (only called on state transitions or --status)
# ---------------------------------------------------------------------------


def pw_dump_objects() -> list[dict[str, Any]]:
    try:
        proc = subprocess.run(
            ["pw-dump"],
            capture_output=True,
            text=True,
            timeout=5.0,
            check=False,
        )
        if proc.returncode != 0 or not proc.stdout.strip():
            return []
        data = json.loads(proc.stdout)
        return data if isinstance(data, list) else []
    except (OSError, subprocess.SubprocessError, json.JSONDecodeError):
        return []


def find_sink_id(node_name: str, objs: list[dict[str, Any]] | None = None) -> int | None:
    if objs is None:
        objs = pw_dump_objects()
    for obj in objs:
        if obj.get("type") != "PipeWire:Interface:Node":
            continue
        props = (obj.get("info") or {}).get("props") or {}
        if props.get("node.name") == node_name:
            obj_id = obj.get("id")
            if isinstance(obj_id, int):
                return obj_id
    return None


def get_default_sink_name(objs: list[dict[str, Any]] | None = None) -> str | None:
    # Fast & authoritative via wpctl inspect @DEFAULT_AUDIO_SINK@
    try:
        proc = subprocess.run(
            ["wpctl", "inspect", "@DEFAULT_AUDIO_SINK@"],
            capture_output=True,
            text=True,
            timeout=3.0,
            check=False,
        )
        if proc.returncode == 0:
            for line in proc.stdout.splitlines():
                m = re.search(r'node\.name\s*=\s*"([^"]+)"', line)
                if m:
                    return m.group(1)
    except (OSError, subprocess.SubprocessError):
        pass

    # Fallback via pw-dump default metadata
    if objs is None:
        objs = pw_dump_objects()
    for obj in objs:
        if obj.get("type") != "PipeWire:Interface:Metadata":
            continue
        props = obj.get("props") or {}
        if props.get("metadata.name") != "default":
            continue
        for item in obj.get("metadata") or []:
            if item.get("key") in ("default.audio.sink", "default.configured.audio.sink"):
                val = item.get("value")
                if isinstance(val, dict) and isinstance(val.get("name"), str):
                    return val["name"]
    return None


def get_force_quantum() -> str | None:
    try:
        proc = subprocess.run(
            ["pw-metadata", "-n", "settings", "0", "clock.force-quantum"],
            capture_output=True,
            text=True,
            timeout=3.0,
            check=False,
        )
        if proc.returncode == 0:
            for line in proc.stdout.splitlines():
                m = re.search(r"value:'([^']*)'", line)
                if m:
                    return m.group(1)
    except (OSError, subprocess.SubprocessError):
        pass
    return None


def set_default_sink(node_id: int, dry_run: bool = False) -> bool:
    cmd = ["wpctl", "set-default", str(node_id)]
    if dry_run:
        log(f"[dry-run] {' '.join(cmd)}")
        return True
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=3.0, check=False)
        if proc.returncode != 0:
            log(f"warning: wpctl set-default {node_id} failed: {proc.stderr.strip()}")
            return False
        return True
    except (OSError, subprocess.SubprocessError) as exc:
        log(f"warning: wpctl set-default {node_id} error: {exc}")
        return False


def set_force_quantum(quantum: int, dry_run: bool = False) -> bool:
    cmd = ["pw-metadata", "-n", "settings", "0", "clock.force-quantum", str(quantum)]
    if dry_run:
        log(f"[dry-run] {' '.join(cmd)}")
        return True
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=3.0, check=False)
        if proc.returncode != 0:
            log(f"warning: pw-metadata force-quantum={quantum} failed: {proc.stderr.strip()}")
            return False
        return True
    except (OSError, subprocess.SubprocessError) as exc:
        log(f"warning: pw-metadata force-quantum={quantum} error: {exc}")
        return False


def get_perf_helper_socket() -> Path:
    env_sock = os.environ.get("GWM_PERF_SOCKET")
    return Path(env_sock) if env_sock else DEFAULT_PERF_SOCKET


def notify_perf_helper(profile: str, dry_run: bool = False) -> bool:
    """Notify gwm-perf-helper daemon over its Unix NDJSON socket (non-blocking, best-effort)."""
    global _perf_missing_logged
    sock_path = get_perf_helper_socket()
    if dry_run:
        log(f"[dry-run] notify perf-helper ({sock_path}): profile={profile}")
        return True

    if not sock_path.exists():
        if not _perf_missing_logged:
            log(f"debug: perf-helper socket {sock_path} not present; skipping profile={profile}")
            _perf_missing_logged = True
        return False

    try:
        payload = (json.dumps({"op": "set", "profile": profile}) + "\n").encode("utf-8")
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
            sock.settimeout(PERF_SOCKET_TIMEOUT)
            sock.connect(str(sock_path))
            sock.sendall(payload)
            chunks: list[bytes] = []
            while True:
                chunk = sock.recv(4096)
                if not chunk:
                    break
                chunks.append(chunk)
                if b"\n" in chunk:
                    break
        _perf_missing_logged = False
        raw = b"".join(chunks).split(b"\n", 1)[0].decode("utf-8", errors="replace").strip()
        if raw:
            resp = json.loads(raw)
            if isinstance(resp, dict) and not resp.get("ok", True):
                log(f"warning: perf-helper rejected profile={profile}: {resp.get('error') or resp.get('warnings')}")
                return False
        return True
    except (OSError, ValueError, json.JSONDecodeError) as exc:
        log(f"debug: perf-helper notify ({profile}) skipped: {exc}")
        return False


# ---------------------------------------------------------------------------
# State Machine
# ---------------------------------------------------------------------------


class AudioWatcher:
    def __init__(
        self,
        runtime_dir: Path,
        poll_interval: float = DEFAULT_POLL_INTERVAL,
        grace_secs: float = DEFAULT_GRACE_SECS,
        dry_run: bool = False,
    ) -> None:
        self.runtime_dir = runtime_dir
        self.prev_sink_file = runtime_dir / "gwm-audio-prev-sink"
        self.state_file = runtime_dir / "gwm-audio-watcher-state.json"
        self.poll_interval = poll_interval
        self.grace_secs = grace_secs
        self.dry_run = dry_run

        self.in_game_mode = False
        self.prev_sink: str | None = None
        self.idle_since: float | None = None
        self.last_detections: list[Detection] = []
        self._proc_neg_cache: ProcNegCache = {}
        self._stop_event = threading.Event()

        # Recover cleanly if a prior watcher crashed while in game mode.
        saved = self._read_prev_sink_file()
        if saved:
            cur = get_default_sink_name()
            if cur == GAME_SINK:
                self.in_game_mode = True
                self.prev_sink = saved
                log(f"recovered active game mode state from prior run (prev_sink={saved})")
            elif not self.dry_run:
                self._clear_prev_sink_file()

    def request_stop(self) -> None:
        self._stop_event.set()

    def _read_prev_sink_file(self) -> str | None:
        try:
            text = self.prev_sink_file.read_text(encoding="utf-8").strip()
            if text and text != GAME_SINK:
                return text
        except OSError:
            pass
        return None

    def _write_prev_sink_file(self, sink_name: str) -> None:
        if self.dry_run:
            return
        try:
            tmp = self.prev_sink_file.with_suffix(".tmp")
            tmp.write_text(f"{sink_name}\n", encoding="utf-8")
            tmp.replace(self.prev_sink_file)
        except OSError as exc:
            log(f"warning: failed writing {self.prev_sink_file}: {exc}")

    def _clear_prev_sink_file(self) -> None:
        if self.dry_run:
            return
        try:
            self.prev_sink_file.unlink(missing_ok=True)
        except OSError:
            pass

    def _write_state_file(self) -> None:
        if self.dry_run:
            return
        payload = {
            "pid": os.getpid(),
            "in_game_mode": self.in_game_mode,
            "prev_sink": self.prev_sink,
            "idle_countdown_active": self.idle_since is not None,
            "detections": [d.to_dict() for d in self.last_detections],
            "updated_at": time.time(),
        }
        try:
            tmp = self.state_file.with_suffix(".tmp")
            tmp.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
            tmp.replace(self.state_file)
        except OSError:
            pass

    def enter_game_mode(self, detections: list[Detection]) -> bool:
        objs = pw_dump_objects()
        game_sink_id = find_sink_id(GAME_SINK, objs)
        sink_note = "sink=unavailable (kept current)"

        if game_sink_id is not None:
            cur_sink = get_default_sink_name(objs)
            if cur_sink and cur_sink != GAME_SINK:
                self.prev_sink = cur_sink
                self._write_prev_sink_file(cur_sink)
            elif not self.prev_sink:
                self.prev_sink = self._read_prev_sink_file() or FALLBACK_SINK
                self._write_prev_sink_file(self.prev_sink)

            if set_default_sink(game_sink_id, dry_run=self.dry_run):
                sink_note = f"switched sink {self.prev_sink} -> {GAME_SINK} (id={game_sink_id})"
            else:
                sink_note = f"sink switch to {GAME_SINK} (id={game_sink_id}) failed"
        else:
            log(f"note: target sink '{GAME_SINK}' not found in PipeWire; still applying low-latency quantum + perf=game")

        ok_q = set_force_quantum(GAME_QUANTUM, dry_run=self.dry_run)
        ok_perf = notify_perf_helper("game", dry_run=self.dry_run)
        self.in_game_mode = True
        self.idle_since = None
        summary = ", ".join(f"{d.source}:{d.detail}" for d in detections[:3])
        log(
            f"game active [{summary}]: {sink_note}, "
            f"force-quantum={GAME_QUANTUM} (ok={ok_q}), "
            f"perf=game (ok={ok_perf})"
        )
        return True

    def exit_game_mode(self, reason: str = "game ended") -> None:
        target = self.prev_sink or self._read_prev_sink_file() or FALLBACK_SINK
        if not target or target == GAME_SINK:
            target = FALLBACK_SINK

        objs = pw_dump_objects()
        restore_id = find_sink_id(target, objs)
        actual_target = target
        if restore_id is None and target != FALLBACK_SINK:
            restore_id = find_sink_id(FALLBACK_SINK, objs)
            actual_target = FALLBACK_SINK

        if restore_id is not None:
            set_default_sink(restore_id, dry_run=self.dry_run)
        else:
            log(f"warning: neither '{target}' nor '{FALLBACK_SINK}' found in PipeWire during restore")

        set_force_quantum(IDLE_QUANTUM, dry_run=self.dry_run)
        ok_perf = notify_perf_helper("desktop", dry_run=self.dry_run)
        self.in_game_mode = False
        self.idle_since = None
        self.prev_sink = None
        self._clear_prev_sink_file()
        log(
            f"{reason}: restored sink -> {actual_target}, force-quantum={IDLE_QUANTUM}, "
            f"perf=desktop (ok={ok_perf})"
        )

    def step(self, now: float | None = None, immediate_restore: bool = False) -> list[Detection]:
        if now is None:
            now = time.monotonic()

        detections = detect_active_games(
            self.runtime_dir,
            prune=not self.dry_run,
            proc_neg_cache=self._proc_neg_cache,
        )
        self.last_detections = detections

        if detections:
            self.idle_since = None
            if not self.in_game_mode:
                self.enter_game_mode(detections)
        elif self.in_game_mode:
            if immediate_restore:
                self.exit_game_mode(reason="idle (--once)")
            elif self.idle_since is None:
                self.idle_since = now
            elif (now - self.idle_since) >= self.grace_secs:
                self.exit_game_mode(reason=f"game ended (grace {self.grace_secs:.1f}s elapsed)")

        self._write_state_file()
        return detections

    def run_forever(self) -> None:
        initial_gwm_sock = os.environ.get("GWM_SOCKET")
        follow_gwm_sock = bool(initial_gwm_sock and Path(initial_gwm_sock).exists())

        log(
            f"started (pid={os.getpid()}, poll={self.poll_interval}s, "
            f"grace={self.grace_secs}s, dry_run={self.dry_run})"
        )
        try:
            while not self._stop_event.is_set():
                if follow_gwm_sock and initial_gwm_sock and not Path(initial_gwm_sock).exists():
                    log(f"GWM_SOCKET ({initial_gwm_sock}) disappeared; shutting down")
                    break
                self.step()
                self._stop_event.wait(self.poll_interval)
        finally:
            if self.in_game_mode:
                self.exit_game_mode(reason="watcher stopping")
            self._write_state_file()
            log("stopped cleanly")


def acquire_single_instance_lock(lock_path: Path) -> Any | None:
    lock_path.parent.mkdir(parents=True, exist_ok=True)
    fp = lock_path.open("a+", encoding="utf-8")
    try:
        fcntl.flock(fp.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError as exc:
        fp.close()
        if exc.errno in (errno.EACCES, errno.EAGAIN):
            return None
        raise
    fp.seek(0)
    fp.truncate()
    fp.write(f"{os.getpid()}\n")
    fp.flush()
    return fp


def check_daemon_lock_pid(lock_path: Path) -> int | None:
    if not lock_path.exists():
        return None
    try:
        fp = lock_path.open("r", encoding="utf-8")
    except OSError:
        return None
    try:
        try:
            fcntl.flock(fp.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            # Lock succeeded -> no daemon holds it
            fcntl.flock(fp.fileno(), fcntl.LOCK_UN)
            return None
        except OSError as exc:
            if exc.errno in (errno.EACCES, errno.EAGAIN):
                fp.seek(0)
                text = fp.read().strip()
                return int(text) if text.isdigit() else -1
            return None
    finally:
        fp.close()


def cmd_test_detect(runtime_dir: Path, as_json: bool) -> int:
    games_dir = runtime_dir / "gwm-games"
    reg = detect_from_registry(games_dir, prune=False)
    wins = detect_from_gwm_windows(runtime_dir)
    procs = detect_from_proc()
    all_det = reg + wins + procs
    gwm_sock = discover_gwm_socket(runtime_dir)

    payload = {
        "game_active": bool(all_det),
        "gwm_socket": str(gwm_sock) if gwm_sock else None,
        "registry_dir": str(games_dir),
        "detections": [d.to_dict() for d in all_det],
        "counts": {
            "registry": len(reg),
            "gwm_window": len(wins),
            "proc": len(procs),
        },
    }
    if as_json:
        print(json.dumps(payload, indent=2))
    else:
        print(f"game_active : {payload['game_active']}")
        print(f"gwm_socket  : {payload['gwm_socket'] or 'not found'}")
        print(f"registry    : {len(reg)} | gwm-window: {len(wins)} | proc: {len(procs)}")
        for d in all_det:
            print(f"  - [{d.source}] {d.detail}")
    return 0


def cmd_status(runtime_dir: Path, as_json: bool) -> int:
    lock_path = runtime_dir / "gwm-audio-watcher.lock"
    prev_sink_file = runtime_dir / "gwm-audio-prev-sink"
    daemon_pid = check_daemon_lock_pid(lock_path)
    detections = detect_active_games(runtime_dir, prune=False)
    cur_sink = get_default_sink_name()
    force_quantum = get_force_quantum()
    prev_sink = None
    try:
        val = prev_sink_file.read_text(encoding="utf-8").strip()
        prev_sink = val or None
    except OSError:
        pass

    payload = {
        "daemon_running": daemon_pid is not None,
        "daemon_pid": daemon_pid,
        "default_sink": cur_sink,
        "game_mode_sink_active": cur_sink == GAME_SINK,
        "saved_prev_sink": prev_sink,
        "force_quantum": force_quantum,
        "detected_games": [d.to_dict() for d in detections],
    }
    if as_json:
        print(json.dumps(payload, indent=2))
    else:
        state = f"running (pid={daemon_pid})" if daemon_pid is not None else "stopped"
        print(f"daemon        : {state}")
        print(f"default_sink  : {cur_sink or 'unknown'}")
        print(f"saved_prev    : {prev_sink or '-'}")
        print(f"force_quantum : {force_quantum if force_quantum is not None else 'unknown'}")
        print(f"detected_games: {len(detections)}")
        for d in detections:
            print(f"  - [{d.source}] {d.detail}")
    return 0


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Hybrid automatic MMX 330 PRO Game audio profile switcher for gwm."
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--status",
        action="store_true",
        help="Show daemon status, current PipeWire sink/quantum, and detected games.",
    )
    mode.add_argument(
        "--test-detect",
        action="store_true",
        help="Run hybrid game detection once and print results without changing PipeWire.",
    )
    mode.add_argument(
        "--once",
        action="store_true",
        help="Run one detection + PipeWire reconciliation step and exit.",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Log wpctl/pw-metadata actions without modifying PipeWire state.",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Emit machine-readable JSON output for --status or --test-detect.",
    )
    parser.add_argument(
        "--poll-interval",
        type=float,
        default=DEFAULT_POLL_INTERVAL,
        help=f"Polling interval in seconds (default: {DEFAULT_POLL_INTERVAL}).",
    )
    parser.add_argument(
        "--grace-secs",
        type=float,
        default=DEFAULT_GRACE_SECS,
        help=f"Grace period in seconds before restoring sink after game exit (default: {DEFAULT_GRACE_SECS}).",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    runtime_dir = get_runtime_dir()

    if args.test_detect:
        return cmd_test_detect(runtime_dir, as_json=args.json)

    if args.status:
        return cmd_status(runtime_dir, as_json=args.json)

    if args.once:
        watcher = AudioWatcher(
            runtime_dir=runtime_dir,
            poll_interval=args.poll_interval,
            grace_secs=args.grace_secs,
            dry_run=args.dry_run,
        )
        detections = watcher.step(immediate_restore=True)
        if args.json:
            print(
                json.dumps(
                    {
                        "in_game_mode": watcher.in_game_mode,
                        "prev_sink": watcher.prev_sink,
                        "detections": [d.to_dict() for d in detections],
                    },
                    indent=2,
                )
            )
        return 0

    lock_path = runtime_dir / "gwm-audio-watcher.lock"
    lock_fp = acquire_single_instance_lock(lock_path)
    if lock_fp is None:
        existing_pid = check_daemon_lock_pid(lock_path)
        log(f"another instance is already running (pid={existing_pid}); exiting")
        return 0

    watcher = AudioWatcher(
        runtime_dir=runtime_dir,
        poll_interval=max(0.2, args.poll_interval),
        grace_secs=max(0.0, args.grace_secs),
        dry_run=args.dry_run,
    )

    def _handle_signal(signum: int, _frame: Any) -> None:
        log(f"received signal {signum}; shutting down")
        watcher.request_stop()

    signal.signal(signal.SIGTERM, _handle_signal)
    signal.signal(signal.SIGINT, _handle_signal)
    signal.signal(signal.SIGHUP, _handle_signal)

    try:
        watcher.run_forever()
    finally:
        try:
            fcntl.flock(lock_fp.fileno(), fcntl.LOCK_UN)
            lock_fp.close()
        except OSError:
            pass
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
