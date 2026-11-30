#!/usr/bin/env bash
# Auto-restarting Quickshell supervisor for gwm sessions.
# Installed to /usr/local/bin/gwm-shell and invoked by gwm autostart via
# configs/scripts/gwm-shell.sh. Raises RLIMIT_NOFILE, forwards signals cleanly
# on logout, and restarts Quickshell with backoff if it exits while GWM_SOCKET
# is still alive.

set -euo pipefail

ulimit -Sn 65536 2>/dev/null || true

SELF_PATH="$(readlink -f -- "${BASH_SOURCE[0]}" 2>/dev/null || printf '%s' "${BASH_SOURCE[0]}")"
SELF_DIR="$(cd -- "$(dirname -- "${SELF_PATH}")" && pwd)"

if [[ -d "${SELF_DIR}/../../configs" ]]; then
  REPO_ROOT="$(cd -- "${SELF_DIR}/../.." && pwd)"
else
  REPO_ROOT="${GWM_REPO_ROOT:-/run/media/gal-borinc/Second/projects/gwm}"
fi

if [[ $# -ge 1 && -n "${1}" ]]; then
  SHELL_QML="$1"
elif [[ -f "${SELF_DIR}/../quickshell/shell.qml" ]]; then
  SHELL_QML="$(cd -- "${SELF_DIR}/.." && pwd)/quickshell/shell.qml"
elif [[ -f "/usr/local/share/gwm/configs/quickshell/shell.qml" ]]; then
  SHELL_QML="/usr/local/share/gwm/configs/quickshell/shell.qml"
else
  SHELL_QML="${REPO_ROOT}/configs/quickshell/shell.qml"
fi

if [[ ! -f "${SHELL_QML}" ]]; then
  echo "[gwm-shell] error: shell.qml not found at ${SHELL_QML}" >&2
  exit 1
fi

STATE_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/gwm"
mkdir -p "${STATE_DIR}"
LOG_FILE="${STATE_DIR}/quickshell-supervisor.log"

log_msg() {
  printf '[%s] [gwm-shell] %s\n' "$(date -Iseconds)" "$*" >>"${LOG_FILE}"
}

STOPPING=0
QS_PID=""
SLEEP_PID=""

cleanup() {
  STOPPING=1
  if [[ -n "${SLEEP_PID}" ]] && kill -0 "${SLEEP_PID}" 2>/dev/null; then
    kill "${SLEEP_PID}" 2>/dev/null || true
  fi
  if [[ -n "${QS_PID}" ]] && kill -0 "${QS_PID}" 2>/dev/null; then
    kill -TERM "${QS_PID}" 2>/dev/null || true
    wait "${QS_PID}" 2>/dev/null || true
  fi
  exit 0
}
trap cleanup TERM INT HUP

BACKOFF=1
log_msg "starting supervisor (shell=${SHELL_QML}, nofile=$(ulimit -Sn), socket=${GWM_SOCKET:-unset})"

while true; do
  if [[ -n "${GWM_SOCKET:-}" && ! -S "${GWM_SOCKET}" ]]; then
    log_msg "GWM_SOCKET (${GWM_SOCKET}) no longer exists; stopping supervisor"
    break
  fi

  # Ensure any D-Bus-activated fallback notification daemon (e.g. mako) is cleared
  # before Quickshell starts so Quickshell cleanly claims org.freedesktop.Notifications.
  pkill -x mako 2>/dev/null || true

  start_ts="$(date +%s)"
  rc=0
  quickshell -p "${SHELL_QML}" &
  QS_PID=$!
  wait "${QS_PID}" || rc=$?
  QS_PID=""

  if [[ "${STOPPING}" -eq 1 ]]; then
    break
  fi

  # When invoked manually without a live GWM_SOCKET, run once without looping.
  if [[ -z "${GWM_SOCKET:-}" ]]; then
    exit "${rc}"
  fi

  if [[ ! -S "${GWM_SOCKET}" ]]; then
    log_msg "quickshell exited (rc=${rc}) after compositor shutdown; exiting"
    break
  fi

  elapsed="$(( $(date +%s) - start_ts ))"
  if [[ "${elapsed}" -ge 30 ]]; then
    BACKOFF=1
  fi

  log_msg "quickshell exited unexpectedly (rc=${rc}, uptime=${elapsed}s); restarting in ${BACKOFF}s"

  sleep "${BACKOFF}" &
  SLEEP_PID=$!
  wait "${SLEEP_PID}" 2>/dev/null || true
  SLEEP_PID=""

  if [[ "${STOPPING}" -eq 1 ]]; then
    break
  fi

  case "${BACKOFF}" in
    1) BACKOFF=2 ;;
    2) BACKOFF=5 ;;
    *) BACKOFF=5 ;;
  esac
done
