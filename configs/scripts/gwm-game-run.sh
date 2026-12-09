#!/usr/bin/env bash
# Steam / Lutris game launcher wrapper for dual-CCD AMD Ryzen CPUs (e.g. Ryzen 9 7900X).
# Pins games to CCD 0 so CCD 1 remains isolated for the gwm compositor (SCHED_RR),
# registers the game PID for gwm-audio-watcher, and routes audio to the MMX 330 PRO
# Game profile when available.
#
# Steam Launch Options examples:
#   gwm-game-run %command%
#   PROTON_ENABLE_WAYLAND=1 PROTON_ENABLE_HDR=1 gwm-game-run %command%   (native Wayland HDR10)
#
# Note: Do NOT combine with `gamemoderun` — gwm-audio-watcher + gwm-perf-helper
# automatically apply per-CCD Ryzen EPP, RTX 4070 Ti SUPER Ada undervolt, and
# PipeWire 256-sample low-latency quantum without gamemoded clobbering CCD 1.

set -euo pipefail

detect_ccd0_cpus() {
  if [[ -n "${GWM_GAME_CPUS:-}" ]]; then
    printf '%s\n' "${GWM_GAME_CPUS}"
    return 0
  fi

  local list_file
  for list_file in /sys/devices/system/cpu/cpu0/cache/index3/shared_cpu_list \
                   /sys/devices/system/cpu/cpu*/cache/index3/shared_cpu_list; do
    if [[ -r "${list_file}" ]]; then
      local cpus
      cpus="$(tr -d '[:space:]' < "${list_file}")"
      if [[ -n "${cpus}" ]]; then
        printf '%s\n' "${cpus}"
        return 0
      fi
    fi
  done

  # Ryzen 9 7900X CCD 0 fallback (physical cores 0-5 + SMT siblings 12-17).
  printf '%s\n' "0-5,12-17"
}

usage() {
  cat <<'EOF'
Usage: gwm-game-run.sh [--print-cpus] <command> [args...]

Pins <command> to CCD 0 logical CPUs via taskset so CCD 1 stays reserved for gwm.

Options:
  --print-cpus    Print detected CCD 0 CPU list and exit
  -h, --help      Show this help message

Environment:
  GWM_GAME_CPUS   Override target CPU list (e.g. "0-5,12-17")
EOF
}

if [[ $# -eq 0 ]]; then
  usage >&2
  exit 2
fi

case "${1}" in
  -h|--help)
    usage
    exit 0
    ;;
  --print-cpus)
    detect_ccd0_cpus
    exit 0
    ;;
  --)
    shift
    ;;
esac

if [[ $# -eq 0 ]]; then
  usage >&2
  exit 2
fi

CCD0_CPUS="$(detect_ccd0_cpus)"

# Register our PID so gwm-audio-watcher immediately enters Game profile.
# Because we exec taskset (which execs the game), the exact PID $$ is preserved
# for the game's lifetime and auto-pruned by the watcher when it exits.
# The EXIT trap only fires if exec fails before replacing this process.
GAMES_DIR="${XDG_RUNTIME_DIR:-/tmp}/gwm-games"
PID_FILE=""
if mkdir -p "${GAMES_DIR}" 2>/dev/null; then
  PID_FILE="${GAMES_DIR}/$$.pid"
  printf '%s\n' "$$" > "${PID_FILE}" 2>/dev/null || PID_FILE=""
  if [[ -n "${PID_FILE}" ]]; then
    trap 'rm -f "${PID_FILE}"' EXIT
  fi
fi

# Hint PipeWire directly to the MMX 330 PRO Game sink when present (never break
# audio if PipeWire or the virtual sink is unavailable).
# Note: avoid `grep -q` under `set -o pipefail` so `pw-dump` never dies with SIGPIPE.
GAME_AUDIO_NODE="effect_input.mmx330_game"
if [[ -z "${PIPEWIRE_NODE:-}" ]] && command -v pw-dump >/dev/null 2>&1; then
  if pw-dump Node 2>/dev/null | grep -F "\"node.name\": \"${GAME_AUDIO_NODE}\"" >/dev/null; then
    export PIPEWIRE_NODE="${GAME_AUDIO_NODE}"
  fi
fi

# Enable kernel-native /dev/ntsync for Proton 10+ / GE-Proton when available
# (lower Wine/Proton sync overhead and tighter 1% lows than fsync/esync).
if [[ -r /dev/ntsync && -w /dev/ntsync ]]; then
  export PROTON_ENABLE_NTSYNC="${PROTON_ENABLE_NTSYNC:-1}"
fi

# Raise NVIDIA shader disk cache cap from 1 GiB default to 10 GiB to prevent
# shader eviction & recompile stutter in heavy DX12/Vulkan games.
export __GL_SHADER_DISK_CACHE="${__GL_SHADER_DISK_CACHE:-1}"
export __GL_SHADER_DISK_CACHE_SIZE="${__GL_SHADER_DISK_CACHE_SIZE:-10737418240}"
export __GL_SHADER_DISK_CACHE_SKIP_CLEANUP="${__GL_SHADER_DISK_CACHE_SKIP_CLEANUP:-1}"

# Keep fullscreen SDL games open on DP-1 when interacting with secondary HDMI-A-1.
export SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS="${SDL_VIDEO_MINIMIZE_ON_FOCUS_LOSS:-0}"

if command -v taskset >/dev/null 2>&1; then
  exec taskset -c "${CCD0_CPUS}" "$@"
else
  echo "[gwm-game-run] warning: 'taskset' not found in PATH; running unpinned" >&2
  exec "$@"
fi
