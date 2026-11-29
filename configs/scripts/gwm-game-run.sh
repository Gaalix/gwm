#!/usr/bin/env bash
# Steam / Lutris game launcher wrapper for dual-CCD AMD Ryzen CPUs (e.g. Ryzen 9 7900X).
# Pins games to CCD 0 so CCD 1 remains isolated for the gwm compositor (SCHED_RR).
#
# Steam Launch Options example:
#   /run/media/gal-borinc/Second/projects/gwm/configs/scripts/gwm-game-run.sh %command%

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

if command -v taskset >/dev/null 2>&1; then
  exec taskset -c "${CCD0_CPUS}" "$@"
else
  echo "[gwm-game-run] warning: 'taskset' not found in PATH; running unpinned" >&2
  exec "$@"
fi
