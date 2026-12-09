#!/usr/bin/env bash
# Standalone Wayland login session launcher for gwm (invoked by greetd/tuigreet).
# Prefers the root-NVMe self-contained deploy (/usr/local/share/gwm/configs) when
# present so login works even if the secondary drive is unmounted, falling back to
# the repo checkout. Scopes all overrides strictly to the gwm session so GNOME stays untouched.

set -euo pipefail

# Raise soft FD limit well above greetd's 1024 default so gwm, Quickshell, and apps never hit EMFILE.
ulimit -Sn 65536 2>/dev/null || true

SELF_PATH="$(readlink -f -- "${BASH_SOURCE[0]}" 2>/dev/null || printf '%s' "${BASH_SOURCE[0]}")"
SELF_DIR="$(cd -- "$(dirname -- "${SELF_PATH}")" && pwd)"

if [[ -n "${GWM_REPO_ROOT:-}" ]]; then
  REPO_ROOT="${GWM_REPO_ROOT}"
elif [[ -f "${SELF_DIR}/../../configs/gwm/config.toml" ]]; then
  REPO_ROOT="$(cd -- "${SELF_DIR}/../.." && pwd)"
else
  REPO_ROOT="/run/media/gal-borinc/Second/projects/gwm"
fi

if [[ -n "${GWM_DATA_ROOT:-}" ]]; then
  DATA_ROOT="${GWM_DATA_ROOT}"
elif [[ -f "/usr/local/share/gwm/configs/gwm/config.toml" ]]; then
  DATA_ROOT="/usr/local/share/gwm"
else
  DATA_ROOT="${REPO_ROOT}"
fi

GWM_CONFIG="${GWM_CONFIG:-${DATA_ROOT}/configs/gwm/config.toml}"

if [[ -x "/usr/local/bin/gwm" ]]; then
  GWM_BIN="/usr/local/bin/gwm"
elif [[ -x "${REPO_ROOT}/target/release/gwm" ]]; then
  GWM_BIN="${REPO_ROOT}/target/release/gwm"
else
  echo "[gwm-session] error: release gwm binary not found in /usr/local/bin/gwm or ${REPO_ROOT}/target/release/gwm" >&2
  exit 1
fi

if [[ ! -f "${GWM_CONFIG}" ]]; then
  echo "[gwm-session] error: config not found at ${GWM_CONFIG}" >&2
  exit 1
fi

STATE_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/gwm"
mkdir -p "${STATE_DIR}"
LOG_FILE="${STATE_DIR}/session.log"

export XDG_CURRENT_DESKTOP="gwm:GNOME"
export XDG_SESSION_TYPE="wayland"
export XDG_SESSION_DESKTOP="gwm"
export FREETYPE_PROPERTIES="${FREETYPE_PROPERTIES:-cff:no-stem-darkening=0 autofitter:no-stem-darkening=0}"
export XDG_CONFIG_DIRS="${DATA_ROOT}/configs/kde:${DATA_ROOT}/configs/gtk:${DATA_ROOT}/configs:${XDG_CONFIG_DIRS:-/etc/xdg}"
export XDG_DATA_DIRS="${DATA_ROOT}/configs/share:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
export QT_QPA_PLATFORMTHEME="qt6ct"
export QT_QPA_PLATFORM="wayland;xcb"
export XCURSOR_THEME="macOS-White"
export XCURSOR_SIZE="24"
export XCURSOR_PATH="${HOME}/.local/share/icons:${HOME}/.icons:${DATA_ROOT}/configs/share/icons:/usr/share/icons"
export DCONF_PROFILE="${DATA_ROOT}/configs/dconf/profile"
export ELECTRON_OZONE_PLATFORM_HINT="auto"
# Raise NVIDIA OpenGL/Vulkan shader disk cache cap from 1 GiB default to 10 GiB
# (prevents shader cache eviction & recompile stutter in heavy Steam/Proton titles).
export __GL_SHADER_DISK_CACHE="${__GL_SHADER_DISK_CACHE:-1}"
export __GL_SHADER_DISK_CACHE_SIZE="${__GL_SHADER_DISK_CACHE_SIZE:-10737418240}"
export __GL_SHADER_DISK_CACHE_SKIP_CLEANUP="${__GL_SHADER_DISK_CACHE_SKIP_CLEANUP:-1}"
export PATH="/usr/local/bin:${DATA_ROOT}/configs/scripts:${REPO_ROOT}/target/release:${PATH}"
export RUST_LOG="${RUST_LOG:-info,gwm=info}"

# Pre-seed systemd/D-Bus activation env synchronously before exec'ing gwm so
# xdg-desktop-portal(-gtk/-kde) inherits DCONF_PROFILE, Qt theme & XDG_CONFIG_DIRS
# with zero race, and stop any stale portal daemons from a prior session so they
# re-activate cleanly. Pass XDG_CURRENT_DESKTOP=gwm (without :GNOME) to systemd/D-Bus
# so xdg-desktop-portal's multi-backend Settings lookup never matches gnome.portal's
# UseIn=gnome, while session apps still inherit gwm:GNOME for Chromium/Electron keyring.
if command -v dbus-update-activation-environment >/dev/null 2>&1; then
  dbus-update-activation-environment --systemd \
    XDG_CURRENT_DESKTOP=gwm XDG_SESSION_TYPE XDG_CONFIG_DIRS XDG_DATA_DIRS \
    QT_QPA_PLATFORMTHEME QT_QPA_PLATFORM XCURSOR_THEME XCURSOR_SIZE XCURSOR_PATH \
    DCONF_PROFILE ELECTRON_OZONE_PLATFORM_HINT \
    __GL_SHADER_DISK_CACHE __GL_SHADER_DISK_CACHE_SIZE __GL_SHADER_DISK_CACHE_SKIP_CLEANUP >/dev/null 2>&1 || true
fi
if command -v systemctl >/dev/null 2>&1; then
  systemctl --user stop xdg-desktop-portal xdg-desktop-portal-gtk xdg-desktop-portal-wlr plasma-xdg-desktop-portal-kde >/dev/null 2>&1 || true
fi

# Rotate prior session log so session.log stays bounded across logins while
# preserving the previous session in session.prev.log.
if [[ -s "${LOG_FILE}" ]]; then
  mv -f "${LOG_FILE}" "${STATE_DIR}/session.prev.log" 2>/dev/null || true
fi

cd "${HOME}"
exec "${GWM_BIN}" --udev --config "${GWM_CONFIG}" --autostart >>"${LOG_FILE}" 2>&1
