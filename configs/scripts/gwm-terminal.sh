#!/usr/bin/env bash
# gwm Obsidian Ghostty terminal wrapper (installed to /usr/local/bin/gwm-terminal).
# Resolves the gwm-scoped Ghostty config (preferring root-NVMe /usr/local/share/gwm/configs)
# and translates bare directory paths / --workdir / -d / -e cleanly so Dolphin's
# "Open Terminal Here" (Shift+F4), service menus, and Super+Return never hit
# Ghostty's `cli:1:/path: invalid field` error.

set -euo pipefail

SELF_PATH="$(readlink -f -- "${BASH_SOURCE[0]}" 2>/dev/null || printf '%s' "${BASH_SOURCE[0]}")"
SELF_DIR="$(cd -- "$(dirname -- "${SELF_PATH}")" && pwd)"

if [[ -d "${SELF_DIR}/../../configs" ]]; then
  REPO_ROOT="$(cd -- "${SELF_DIR}/../.." && pwd)"
else
  REPO_ROOT="${GWM_REPO_ROOT:-/run/media/gal-borinc/Second/projects/gwm}"
fi

if [[ -n "${GWM_DATA_ROOT:-}" && -f "${GWM_DATA_ROOT}/configs/ghostty/config" ]]; then
  GHOSTTY_CFG="${GWM_DATA_ROOT}/configs/ghostty/config"
elif [[ -f "/usr/local/share/gwm/configs/ghostty/config" ]]; then
  GHOSTTY_CFG="/usr/local/share/gwm/configs/ghostty/config"
elif [[ -f "${REPO_ROOT}/configs/ghostty/config" ]]; then
  GHOSTTY_CFG="${REPO_ROOT}/configs/ghostty/config"
else
  GHOSTTY_CFG=""
fi

ACTION_ARGS=()
ARGS=()
if [[ -n "${GHOSTTY_CFG}" ]]; then
  ARGS+=(--config-file="${GHOSTTY_CFG}")
fi

HAS_WORKDIR=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    +*)
      ACTION_ARGS+=("$1")
      shift
      ;;
    --working-directory=*)
      ARGS+=("$1")
      HAS_WORKDIR=1
      shift
      ;;
    --working-directory|--workdir|-d)
      if [[ $# -ge 2 ]]; then
        ARGS+=(--working-directory="$2")
        HAS_WORKDIR=1
        shift 2
      else
        shift
      fi
      ;;
    --workdir=*)
      ARGS+=(--working-directory="${1#--workdir=}")
      HAS_WORKDIR=1
      shift
      ;;
    -e)
      shift
      ARGS+=(-e "$@")
      break
      ;;
    --)
      shift
      if [[ $# -gt 0 ]]; then
        ARGS+=(-e "$@")
      fi
      break
      ;;
    -*)
      ARGS+=("$1")
      shift
      ;;
    *)
      if [[ -d "$1" ]]; then
        ARGS+=(--working-directory="$1")
        HAS_WORKDIR=1
        shift
      else
        ARGS+=(-e "$@")
        break
      fi
      ;;
  esac
done

if [[ "${HAS_WORKDIR}" -eq 1 ]]; then
  ARGS+=(--gtk-single-instance=false)
fi

exec /usr/bin/ghostty "${ACTION_ARGS[@]}" "${ARGS[@]}"
