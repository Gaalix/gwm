#!/usr/bin/env bash
# Nested Phase 4A development session harness for gwm.
# Launches `gwm --winit` with in-repo configs (never touches ~/.config/)
# and starts Quickshell + cliphist watchers attached to the nested Wayland display.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"

PROFILE="debug"
DO_BUILD=1
SPAWN_QUICKSHELL=1
SPAWN_CLIPHIST=1
STATE_FILE=""
ENABLE_AUTOSTART=0
GWM_CONFIG="${REPO_ROOT}/configs/gwm/config.toml"

usage() {
  cat <<'EOF'
Usage: dev-session.sh [options]

Options:
  --release             Build and run release binaries (default: debug)
  --no-build            Skip `cargo build --workspace`
  --no-quickshell       Do not launch Quickshell
  --no-cliphist         Do not launch cliphist clipboard watchers
  --config <path>       Override gwm config path (default: configs/gwm/config.toml)
  --state-file <path>   Override window memory state file path
  --autostart           Pass --autostart to gwm (skips duplicate harness launches)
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
    --no-quickshell)
      SPAWN_QUICKSHELL=0
      shift
      ;;
    --no-cliphist)
      SPAWN_CLIPHIST=0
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

# Raise soft FD limit so nested gwm, Quickshell, and apps never hit EMFILE.
ulimit -Sn 65536 2>/dev/null || true

export PATH="${BIN_DIR}:${REPO_ROOT}/configs/scripts:${PATH}"
export XDG_CONFIG_DIRS="${REPO_ROOT}/configs/kde:${REPO_ROOT}/configs/gtk:${REPO_ROOT}/configs:${XDG_CONFIG_DIRS:-/etc/xdg}"
export XDG_DATA_DIRS="${REPO_ROOT}/configs/share:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
export XDG_CURRENT_DESKTOP="gwm:GNOME"
export QT_QPA_PLATFORMTHEME="qt6ct"
export QT_QPA_PLATFORM="wayland;xcb"
export XCURSOR_THEME="macOS-White"
export XCURSOR_SIZE="24"
export XCURSOR_PATH="${HOME}/.local/share/icons:${HOME}/.icons:${REPO_ROOT}/configs/share/icons:/usr/share/icons"
export DCONF_PROFILE="${REPO_ROOT}/configs/dconf/profile"
export ELECTRON_OZONE_PLATFORM_HINT="auto"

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
(cd "${REPO_ROOT}" && "${GWM_BIN}" "${GWM_ARGS[@]}") &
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

if [[ "${ENABLE_AUTOSTART}" -eq 0 ]]; then
  if [[ "${SPAWN_QUICKSHELL}" -eq 1 ]]; then
    if command -v quickshell >/dev/null 2>&1; then
      echo "[dev-session] Launching Quickshell (configs/quickshell/shell.qml)..."
      WAYLAND_DISPLAY="${NESTED_WAYLAND_DISPLAY}" \
      GWM_SOCKET="${DISCOVERED_SOCK}" \
      XDG_CURRENT_DESKTOP="gwm:GNOME" \
      XDG_CONFIG_DIRS="${XDG_CONFIG_DIRS}" \
        quickshell -p "${REPO_ROOT}/configs/quickshell/shell.qml" &
      CHILD_PIDS+=("$!")
    else
      echo "[dev-session] Note: 'quickshell' not found in PATH; skipping." >&2
    fi
  fi

  if [[ "${SPAWN_CLIPHIST}" -eq 1 ]]; then
    if command -v wl-paste >/dev/null 2>&1 && command -v cliphist >/dev/null 2>&1; then
      echo "[dev-session] Starting cliphist text & image watchers..."
      WAYLAND_DISPLAY="${NESTED_WAYLAND_DISPLAY}" \
        wl-paste --type text --watch cliphist store &
      CHILD_PIDS+=("$!")
      WAYLAND_DISPLAY="${NESTED_WAYLAND_DISPLAY}" \
        wl-paste --type image --watch cliphist store &
      CHILD_PIDS+=("$!")
    else
      echo "[dev-session] Note: 'wl-paste' or 'cliphist' not found in PATH; skipping." >&2
    fi
  fi
fi

echo "[dev-session] Session active. Close the nested gwm window or press Ctrl+C to exit."
wait "${GWM_PID}"
