#!/usr/bin/env bash
# Native TTY3 DRM/KMS bring-up harness for gwm.
# Launches `gwm --udev --config "$REPO_ROOT/configs/gwm/config.toml"` with a
# strictly isolated child environment so running gwm on TTY3 never mutates the
# global systemd/D-Bus user environment (keeping GNOME on TTY2 untouched).

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"

PROFILE="${PROFILE:-debug}"
DO_BUILD=1
GWM_CONFIG="${REPO_ROOT}/configs/gwm/config.toml"
STATE_FILE=""

usage() {
  cat <<'EOF'
Usage: tty3-session.sh [options]

Options:
  --release             Build and run release binaries (overrides PROFILE)
  --debug               Build and run debug binaries (overrides PROFILE)
  --no-build            Skip `cargo build --workspace`
  --config <path>       Override gwm config path (default: configs/gwm/config.toml)
  --state-file <path>   Override window memory state file path
  -h, --help            Show this help message

Environment:
  PROFILE               Cargo build profile: debug (default) or release
  RUST_LOG              Tracing filter (default: info,gwm=debug)
  XDG_STATE_HOME        State directory base (log: $XDG_STATE_HOME/gwm/tty3.log)
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --release)
      PROFILE="release"
      shift
      ;;
    --debug)
      PROFILE="debug"
      shift
      ;;
    --no-build)
      DO_BUILD=0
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

case "${PROFILE}" in
  debug|release) ;;
  *)
    echo "error: invalid PROFILE='${PROFILE}' (expected 'debug' or 'release')" >&2
    exit 2
    ;;
esac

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

if [[ ! -x "${GWM_BIN}" ]]; then
  echo "error: gwm binary not found at ${GWM_BIN} (run without --no-build)" >&2
  exit 1
fi

STATE_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/gwm"
mkdir -p "${STATE_DIR}"
LOG_FILE="${STATE_DIR}/tty3.log"

GWM_ARGS=(--udev --config "${GWM_CONFIG}")
if [[ -n "${STATE_FILE}" ]]; then
  GWM_ARGS+=(--state-file "${STATE_FILE}")
fi

RUST_LOG_VALUE="${RUST_LOG:-info,gwm=debug}"
CHILD_PATH="${BIN_DIR}:${REPO_ROOT}/configs/scripts:${PATH}"
CHILD_XDG_CONFIG_DIRS="${REPO_ROOT}/configs/kde:${REPO_ROOT}/configs/gtk:${REPO_ROOT}/configs:${XDG_CONFIG_DIRS:-/etc/xdg}"
CHILD_XDG_DATA_DIRS="${REPO_ROOT}/configs/share:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
CHILD_XCURSOR_PATH="${HOME}/.local/share/icons:${HOME}/.icons:${REPO_ROOT}/configs/share/icons:/usr/share/icons"

{
  echo "========================================================================"
  echo "[tty3-session] Starting gwm at $(date -Iseconds)"
  echo "[tty3-session] Binary : ${GWM_BIN} ${GWM_ARGS[*]}"
  echo "[tty3-session] Log    : ${LOG_FILE}"
  echo "[tty3-session] Filter : RUST_LOG=${RUST_LOG_VALUE}"
  echo "[tty3-session] Portals: XDG_CONFIG_DIRS=${CHILD_XDG_CONFIG_DIRS}"
  echo "[tty3-session] Shell  : Quickshell (launched first via config.toml autostart)"
  echo "[tty3-session] Escape : Ctrl+Alt+F2 (TTY2) | Super+Shift+Q (quit gwm)"
  echo "========================================================================"
} | tee "${LOG_FILE}"

# Raise soft FD limit so gwm, Quickshell, and session apps never hit EMFILE.
ulimit -Sn 65536 2>/dev/null || true

# Strictly scope session environment variables to the gwm child process only.
# Never invoke `systemctl --user import-environment` or `dbus-update-activation-environment`.
cd "${REPO_ROOT}"
env \
  -u WAYLAND_DISPLAY \
  -u DISPLAY \
  -u GWM_SOCKET \
  PATH="${CHILD_PATH}" \
  XDG_CONFIG_DIRS="${CHILD_XDG_CONFIG_DIRS}" \
  XDG_DATA_DIRS="${CHILD_XDG_DATA_DIRS}" \
  XDG_CURRENT_DESKTOP="gwm:GNOME" \
  XDG_SESSION_TYPE="wayland" \
  QT_QPA_PLATFORMTHEME="qt6ct" \
  QT_QPA_PLATFORM="wayland;xcb" \
  XCURSOR_THEME="macOS-White" \
  XCURSOR_SIZE="24" \
  XCURSOR_PATH="${CHILD_XCURSOR_PATH}" \
  DCONF_PROFILE="${REPO_ROOT}/configs/dconf/profile" \
  ELECTRON_OZONE_PLATFORM_HINT="auto" \
  RUST_LOG="${RUST_LOG_VALUE}" \
  "${GWM_BIN}" "${GWM_ARGS[@]}" 2>&1 | tee -a "${LOG_FILE}"
