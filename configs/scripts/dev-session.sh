#!/usr/bin/env bash
# Nested Phase 2 development session harness for gwm.
# Launches `gwm --winit` with in-repo configs (never touches ~/.config/)
# and optionally starts Waybar and Mako attached to the nested Wayland display.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"

PROFILE="debug"
DO_BUILD=1
SPAWN_WAYBAR=1
SPAWN_MAKO=1
STATE_FILE=""
ENABLE_AUTOSTART=0
GWM_CONFIG="${REPO_ROOT}/configs/gwm/config.toml"

usage() {
  cat <<'EOF'
Usage: dev-session.sh [options]

Options:
  --release             Build and run release binaries (default: debug)
  --no-build            Skip `cargo build --workspace`
  --no-waybar           Do not launch Waybar
  --no-mako             Do not launch Mako
  --config <path>       Override gwm config path (default: configs/gwm/config.toml)
  --state-file <path>   Override window memory state file path
  --autostart           Pass --autostart to gwm
  -h, --help            Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --release)
      PROFILE="release"
      shift
      ;;
    --no-build)
      DO_BUILD=0
      shift
      ;;
    --no-waybar)
      SPAWN_WAYBAR=0
      shift
      ;;
    --no-mako)
      SPAWN_MAKO=0
      shift
      ;;
    --config)
      [[ $# -ge 2 ]] || { echo "error: --config requires a path" >&2; exit 2; }
      GWM_CONFIG="$2"
      shift 2
      ;;
    --state-file)
      [[ $# -ge 2 ]] || { echo "error: --state-file requires a path" >&2; exit 2; }
      STATE_FILE="$2"
      shift 2
      ;;
    --autostart)
      ENABLE_AUTOSTART=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ ! -f "${GWM_CONFIG}" ]]; then
  echo "error: gwm config not found at ${GWM_CONFIG}" >&2
  exit 1
fi

if [[ "${DO_BUILD}" -eq 1 ]]; then
  if [[ "${PROFILE}" == "release" ]]; then
    (cd "${REPO_ROOT}" && cargo build --workspace --release)
  else
    (cd "${REPO_ROOT}" && cargo build --workspace)
  fi
fi

BIN_DIR="${REPO_ROOT}/target/${PROFILE}"
GWM_BIN="${BIN_DIR}/gwm"
GWMCTL_BIN="${BIN_DIR}/gwmctl"

if [[ ! -x "${GWM_BIN}" ]]; then
  echo "error: gwm binary not found at ${GWM_BIN} (run without --no-build)" >&2
  exit 1
fi

if [[ ! -x "${GWMCTL_BIN}" ]]; then
  echo "error: gwmctl binary not found at ${GWMCTL_BIN} (run without --no-build)" >&2
  exit 1
fi

export PATH="${BIN_DIR}:${REPO_ROOT}/configs/scripts:${PATH}"

RUNTIME_BASE="${XDG_RUNTIME_DIR:-/tmp}"
SOCK_DIR="${RUNTIME_BASE}/gwm"
mkdir -p "${SOCK_DIR}"

# Snapshot pre-existing sockets so we reliably identify the newly created nested instance.
declare -A EXISTING_SOCKS=()
shopt -s nullglob
for sock in "${SOCK_DIR}"/*.sock; do
  EXISTING_SOCKS["${sock}"]=1
done
shopt -u nullglob

CHILD_PIDS=()
GWM_PID=""

cleanup() {
  local pid
  for pid in "${CHILD_PIDS[@]}"; do
    if kill -0 "${pid}" 2>/dev/null; then
      kill "${pid}" 2>/dev/null || true
    fi
  done
  if [[ -n "${GWM_PID}" ]] && kill -0 "${GWM_PID}" 2>/dev/null; then
    kill "${GWM_PID}" 2>/dev/null || true
    wait "${GWM_PID}" 2>/dev/null || true
  fi
  for pid in "${CHILD_PIDS[@]}"; do
    wait "${pid}" 2>/dev/null || true
  done
}
trap cleanup EXIT INT TERM

GWM_ARGS=(--winit --config "${GWM_CONFIG}")
if [[ -n "${STATE_FILE}" ]]; then
  GWM_ARGS+=(--state-file "${STATE_FILE}")
fi
if [[ "${ENABLE_AUTOSTART}" -eq 1 ]]; then
  GWM_ARGS+=(--autostart)
fi

echo "[dev-session] Starting gwm (${GWM_BIN} ${GWM_ARGS[*]})..."
"${GWM_BIN}" "${GWM_ARGS[@]}" &
GWM_PID=$!

# Wait for gwm to bind its IPC socket so we know its exact WAYLAND_DISPLAY and GWM_SOCKET.
DISCOVERED_SOCK=""
for _ in $(seq 1 50); do
  if ! kill -0 "${GWM_PID}" 2>/dev/null; then
    echo "error: gwm exited prematurely before binding IPC socket" >&2
    wait "${GWM_PID}" || true
    exit 1
  fi
  shopt -s nullglob
  for sock in "${SOCK_DIR}"/*.sock; do
    if [[ -z "${EXISTING_SOCKS["${sock}"]:-}" ]] && [[ -S "${sock}" ]]; then
      DISCOVERED_SOCK="${sock}"
      break
    fi
  done
  shopt -u nullglob
  if [[ -n "${DISCOVERED_SOCK}" ]]; then
    break
  fi
  sleep 0.2
done

if [[ -z "${DISCOVERED_SOCK}" ]]; then
  echo "warning: timed out waiting for gwm IPC socket in ${SOCK_DIR}; skipping shell clients" >&2
  wait "${GWM_PID}"
  exit $?
fi

NESTED_WAYLAND_DISPLAY="$(basename -- "${DISCOVERED_SOCK}" .sock)"
export WAYLAND_DISPLAY="${NESTED_WAYLAND_DISPLAY}"
export GWM_SOCKET="${DISCOVERED_SOCK}"

echo "[dev-session] Connected: WAYLAND_DISPLAY=${WAYLAND_DISPLAY} GWM_SOCKET=${GWM_SOCKET}"

if [[ "${SPAWN_WAYBAR}" -eq 1 ]]; then
  if command -v waybar >/dev/null 2>&1; then
    echo "[dev-session] Launching Waybar on HDMI-A-1..."
    WAYLAND_DISPLAY="${NESTED_WAYLAND_DISPLAY}" GWM_SOCKET="${DISCOVERED_SOCK}" \
      waybar \
        -c "${REPO_ROOT}/configs/waybar/config.jsonc" \
        -s "${REPO_ROOT}/configs/waybar/style.css" &
    CHILD_PIDS+=("$!")
  else
    echo "[dev-session] Note: 'waybar' not found in PATH; skipping." >&2
  fi
fi

if [[ "${SPAWN_MAKO}" -eq 1 ]]; then
  if command -v mako >/dev/null 2>&1; then
    echo "[dev-session] Launching Mako on HDMI-A-1..."
    WAYLAND_DISPLAY="${NESTED_WAYLAND_DISPLAY}" GWM_SOCKET="${DISCOVERED_SOCK}" \
      mako -c "${REPO_ROOT}/configs/mako/config" &
    CHILD_PIDS+=("$!")
  else
    echo "[dev-session] Note: 'mako' not found in PATH; skipping." >&2
  fi
fi

echo "[dev-session] Session active. Close the nested gwm window or press Ctrl+C to exit."
wait "${GWM_PID}"
