#!/usr/bin/env bash
# Safe, reversible cutover & daily-sync script for greetd + tuigreet + gwm (Phase 4B.4).
#
# Full cutover from GDM3 -> greetd + root-NVMe self-contained deploy + Second fstab:
#   ./configs/scripts/cutover-greetd.sh --dry-run --apply
#   sudo ./configs/scripts/cutover-greetd.sh --apply
#
# Fast daily update (binaries + CAP_SYS_NICE + /usr/local/share/gwm/configs only):
#   ./configs/scripts/cutover-greetd.sh --dry-run --sync
#   sudo ./configs/scripts/cutover-greetd.sh --sync
#
# One-command rollback to GDM3 + GNOME:
#   sudo ./configs/scripts/cutover-greetd.sh --rollback

set -euo pipefail

SELF_PATH="$(readlink -f -- "${BASH_SOURCE[0]}" 2>/dev/null || printf '%s' "${BASH_SOURCE[0]}")"
SCRIPT_DIR="$(cd -- "$(dirname -- "${SELF_PATH}")" && pwd)"
if [[ -d "${SCRIPT_DIR}/../../configs" ]]; then
  REPO_ROOT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"
else
  REPO_ROOT="${GWM_REPO_ROOT:-/run/media/gal-borinc/Second/projects/gwm}"
fi
DEPLOY_ROOT="/usr/local/share/gwm"
DEPLOY_CONFIGS="${DEPLOY_ROOT}/configs"
SECOND_MOUNTPOINT="/run/media/gal-borinc/Second"
DEFAULT_DM_FILE="/etc/X11/default-display-manager"

ACTION=""
DRY_RUN=0

usage() {
  cat <<'EOF'
Usage: sudo cutover-greetd.sh [--dry-run] (--apply | --sync | --rollback)

Actions:
  --apply       Full cutover: install release binaries + setcap cap_sys_nice,cap_ipc_lock+ep,
                deploy self-contained configs to /usr/local/share/gwm/configs,
                install /usr/share/wayland-sessions/gwm.desktop and /etc/greetd/config.toml,
                wire pam_gnome_keyring.so in /etc/pam.d/greetd, ensure /etc/fstab auto-mount
                for /run/media/gal-borinc/Second (with nofail), write /usr/sbin/greetd to
                /etc/X11/default-display-manager, disable gdm3, enable greetd.
  --sync        Fast daily-dev update: install latest release gwm/gwmctl/gwm-session/gwm-game-run/
                gwm-terminal/gwm-shell/gwm-audio-sync/gwm-audio-watcher/gwm-perf-helper/
                gwm-xhci-irq-pin/gwm-system-tune, re-apply setcap
                cap_sys_nice,cap_ipc_lock+ep, sync /usr/local/share/gwm/configs, install real
                copies of macOS-White cursor theme to /usr/share/icons and ~/.local/share/icons,
                refresh user PipeWire/WirePlumber audio symlinks, disable legacy mako/waybar
                user units, and ensure /etc/X11/default-display-manager points to greetd
                (does NOT touch /etc/greetd, PAM, or /etc/fstab).
  --rollback    Disable greetd, restore /etc/X11/default-display-manager to gdm3, and
                re-enable gdm3 (one-command return to GNOME/GDM).
  --dry-run     Print every action without modifying the host system.
  -h, --help    Show this help message.

Prerequisites before --apply / --sync:
  1. sudo apt install -y greetd tuigreet   (--apply only)
  2. cargo build --workspace --release
  3. Verify native TTY3 session via ./configs/scripts/tty3-session.sh --release
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --apply)
      ACTION="apply"
      shift
      ;;
    --sync)
      ACTION="sync"
      shift
      ;;
    --rollback)
      ACTION="rollback"
      shift
      ;;
    --dry-run)
      DRY_RUN=1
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

if [[ -z "${ACTION}" ]]; then
  usage >&2
  exit 2
fi

run_cmd() {
  if [[ "${DRY_RUN}" -eq 1 ]]; then
    printf '[dry-run] %s\n' "$*"
  else
    "$@"
  fi
}

require_root() {
  if [[ "${DRY_RUN}" -eq 0 && "${EUID}" -ne 0 ]]; then
    echo "error: must run as root (use sudo)" >&2
    exit 1
  fi
}

detect_greeter_user() {
  if id -u _greetd >/dev/null 2>&1; then
    printf '%s\n' "_greetd"
  elif id -u _greeter >/dev/null 2>&1; then
    printf '%s\n' "_greeter"
  elif id -u greeter >/dev/null 2>&1; then
    printf '%s\n' "greeter"
  else
    printf '%s\n' "_greetd"
  fi
}

deploy_binaries_and_configs() {
  local tag="$1"
  local gwm_bin="${REPO_ROOT}/target/release/gwm"
  local gwmctl_bin="${REPO_ROOT}/target/release/gwmctl"
  local session_src="${REPO_ROOT}/configs/greetd/gwm-session.sh"
  local game_run_src="${REPO_ROOT}/configs/scripts/gwm-game-run.sh"
  local terminal_src="${REPO_ROOT}/configs/scripts/gwm-terminal.sh"
  local shell_src="${REPO_ROOT}/configs/scripts/gwm-shell.sh"
  local audio_sync_src="${REPO_ROOT}/configs/scripts/gwm-audio-sync.sh"
  local audio_watcher_src="${REPO_ROOT}/configs/scripts/gwm-audio-watcher.py"
  local perf_helper_src="${REPO_ROOT}/configs/scripts/gwm-perf-helper.py"
  local xhci_irq_pin_src="${REPO_ROOT}/configs/scripts/gwm-xhci-irq-pin.sh"
  local system_tune_src="${REPO_ROOT}/configs/scripts/gwm-system-tune.sh"

  local missing=0
  if ! command -v setcap >/dev/null 2>&1; then
    echo "error: required tool 'setcap' not found in PATH (install via: sudo apt install -y libcap2-bin)" >&2
    missing=1
  fi

  for file in \
    "${gwm_bin}" "${gwmctl_bin}" "${session_src}" "${game_run_src}" "${terminal_src}" \
    "${shell_src}" "${audio_sync_src}" "${audio_watcher_src}" "${perf_helper_src}" \
    "${xhci_irq_pin_src}" "${system_tune_src}"; do
    if [[ ! -f "${file}" ]]; then
      echo "error: required file not found: ${file}" >&2
      missing=1
    fi
  done

  if [[ "${missing}" -ne 0 ]]; then
    exit 1
  fi

  echo "[${tag}] Installing release binaries to /usr/local/bin..."
  run_cmd install -Dm755 "${gwm_bin}" /usr/local/bin/gwm
  run_cmd install -Dm755 "${gwmctl_bin}" /usr/local/bin/gwmctl
  run_cmd install -Dm755 "${session_src}" /usr/local/bin/gwm-session
  run_cmd install -Dm755 "${game_run_src}" /usr/local/bin/gwm-game-run
  run_cmd install -Dm755 "${terminal_src}" /usr/local/bin/gwm-terminal
  run_cmd install -Dm755 "${shell_src}" /usr/local/bin/gwm-shell
  run_cmd install -Dm755 "${audio_sync_src}" /usr/local/bin/gwm-audio-sync
  run_cmd install -Dm755 "${audio_watcher_src}" /usr/local/bin/gwm-audio-watcher
  run_cmd install -Dm755 "${perf_helper_src}" /usr/local/bin/gwm-perf-helper
  run_cmd install -Dm755 "${xhci_irq_pin_src}" /usr/local/bin/gwm-xhci-irq-pin
  run_cmd install -Dm755 "${system_tune_src}" /usr/local/bin/gwm-system-tune

  echo "[${tag}] Granting CAP_SYS_NICE + CAP_IPC_LOCK to /usr/local/bin/gwm (for SCHED_RR RT priority + mlockall)..."
  run_cmd setcap cap_sys_nice,cap_ipc_lock+ep /usr/local/bin/gwm

  echo "[${tag}] Deploying self-contained configs to ${DEPLOY_CONFIGS} (root NVMe)..."
  run_cmd install -d "${DEPLOY_CONFIGS}"
  if command -v rsync >/dev/null 2>&1; then
    run_cmd rsync -a --delete "${REPO_ROOT}/configs/" "${DEPLOY_CONFIGS}/"
  else
    run_cmd rm -rf "${DEPLOY_CONFIGS}"
    run_cmd cp -a "${REPO_ROOT}/configs" "${DEPLOY_CONFIGS}"
  fi
  run_cmd chmod -R a+rX "${DEPLOY_CONFIGS}"

  local rewrite_targets=(
    "${DEPLOY_CONFIGS}/gwm/config.toml"
    "${DEPLOY_CONFIGS}/ghostty/config"
    "${DEPLOY_CONFIGS}/qt6ct/qt6ct.conf"
    "${DEPLOY_CONFIGS}/share/applications/com.mitchellh.ghostty.desktop"
    "${DEPLOY_CONFIGS}/share/kio/servicemenus/open-in-ghostty.desktop"
    "${DEPLOY_CONFIGS}/dconf/profile"
  )

  if command -v dconf >/dev/null 2>&1 && [[ -d "${REPO_ROOT}/configs/dconf/gwm.d" ]]; then
    echo "[${tag}] Compiling gwm-scoped dconf override database -> ${DEPLOY_CONFIGS}/dconf/gwm.db..."
    run_cmd dconf compile "${DEPLOY_CONFIGS}/dconf/gwm.db" "${DEPLOY_CONFIGS}/dconf/gwm.d"
    run_cmd chmod 644 "${DEPLOY_CONFIGS}/dconf/gwm.db"
  fi

  if command -v gtk-update-icon-cache >/dev/null 2>&1 && [[ -d "${REPO_ROOT}/configs/share/icons/Obsidian" ]]; then
    echo "[${tag}] Updating Obsidian icon cache -> ${DEPLOY_CONFIGS}/share/icons/Obsidian..."
    run_cmd gtk-update-icon-cache -f -t "${DEPLOY_CONFIGS}/share/icons/Obsidian"
  fi

  echo "[${tag}] Rewriting hardcoded repo paths -> ${DEPLOY_CONFIGS} inside deployed copies..."
  local deployed_file
  for deployed_file in "${rewrite_targets[@]}"; do
    if [[ "${DRY_RUN}" -eq 1 ]]; then
      echo "[dry-run] sed -i 's|${REPO_ROOT}/configs|${DEPLOY_CONFIGS}|g' ${deployed_file}"
    elif [[ -f "${deployed_file}" ]]; then
      sed -i "s|${REPO_ROOT}/configs|${DEPLOY_CONFIGS}|g" "${deployed_file}"
    else
      echo "[${tag}] warning: deployed file not found for path rewrite: ${deployed_file}" >&2
    fi
  done

  sync_cursor_theme "${tag}"
  sync_user_audio_configs "${tag}" "${audio_sync_src}"
  disable_legacy_user_units "${tag}"
}

sync_cursor_theme() {
  local tag="$1"
  local cursor_src="${REPO_ROOT}/configs/share/icons/macOS-White"

  if [[ ! -d "${cursor_src}" ]]; then
    echo "[${tag}] warning: ${cursor_src} not found; skipping macOS-White cursor install." >&2
    return 0
  fi

  # Install a real copy (never a symlink to /usr/local/share/gwm) to /usr/share/icons
  # so sandboxed runtimes (SteamRT3 pressure-vessel, Flatpaks) can always resolve it.
  echo "[${tag}] Installing real copy of macOS-White cursor theme -> /usr/share/icons/macOS-White..."
  run_cmd install -d /usr/share/icons/macOS-White
  if command -v rsync >/dev/null 2>&1; then
    run_cmd rsync -a --delete "${cursor_src}/" /usr/share/icons/macOS-White/
  else
    run_cmd rm -rf /usr/share/icons/macOS-White
    run_cmd cp -a "${cursor_src}" /usr/share/icons/macOS-White
  fi
  run_cmd chmod -R a+rX /usr/share/icons/macOS-White

  local target_user=""
  if [[ "${EUID}" -eq 0 ]]; then
    if [[ -n "${SUDO_USER:-}" && "${SUDO_USER}" != "root" ]]; then
      target_user="${SUDO_USER}"
    else
      echo "[${tag}] note: running as root without SUDO_USER; skipping per-user ~/.local/share/icons/macOS-White copy."
      return 0
    fi
  else
    target_user="$(id -un)"
  fi

  local target_home target_group
  target_home="$(getent passwd "${target_user}" | cut -d: -f6)"
  target_group="$(id -gn "${target_user}" 2>/dev/null || printf '%s' "${target_user}")"
  if [[ -z "${target_home}" ]]; then
    return 0
  fi

  local user_cursor_dst="${target_home}/.local/share/icons/macOS-White"
  local user_default_xdg="${target_home}/.local/share/icons/default/index.theme"
  local user_default_legacy="${target_home}/.icons/default/index.theme"

  echo "[${tag}] Installing real copy of macOS-White cursor theme + default inheritance for '${target_user}'..."
  if [[ "${DRY_RUN}" -eq 1 ]]; then
    echo "[dry-run] sync real copy ${cursor_src}/ -> ${user_cursor_dst}/ (owner ${target_user}:${target_group})"
    echo "[dry-run] write Inherits=macOS-White -> ${user_default_xdg} and ${user_default_legacy}"
    return 0
  fi

  install -d -o "${target_user}" -g "${target_group}" \
    "${target_home}/.local/share/icons" \
    "${target_home}/.local/share/icons/default" \
    "${target_home}/.icons/default"
  if command -v rsync >/dev/null 2>&1; then
    rsync -a --delete "${cursor_src}/" "${user_cursor_dst}/"
  else
    rm -rf "${user_cursor_dst}"
    cp -a "${cursor_src}" "${user_cursor_dst}"
  fi
  chown -R "${target_user}:${target_group}" "${user_cursor_dst}"
  chmod -R a+rX "${user_cursor_dst}"

  local theme_file
  for theme_file in "${user_default_xdg}" "${user_default_legacy}"; do
    cat <<'EOF' > "${theme_file}"
[Icon Theme]
Name=Default
Comment=Default Cursor Theme
Inherits=macOS-White
EOF
    chown "${target_user}:${target_group}" "${theme_file}"
    chmod 644 "${theme_file}"
  done
}

disable_legacy_user_units() {
  local tag="$1"
  local legacy_units=(mako.service waybar.service)

  local target_user=""
  if [[ "${EUID}" -eq 0 ]]; then
    if [[ -n "${SUDO_USER:-}" && "${SUDO_USER}" != "root" ]]; then
      target_user="${SUDO_USER}"
    else
      echo "[${tag}] note: running as root without SUDO_USER; run 'systemctl --user disable --now ${legacy_units[*]}' as your desktop user."
      return 0
    fi
  else
    target_user="$(id -un)"
  fi

  local target_home target_uid
  target_home="$(getent passwd "${target_user}" | cut -d: -f6)"
  target_uid="$(id -u "${target_user}")"
  if [[ -z "${target_home}" || -z "${target_uid}" ]]; then
    return 0
  fi

  local user_bus="/run/user/${target_uid}/bus"
  echo "[${tag}] Disabling & masking legacy user units replaced by Quickshell (${legacy_units[*]}) for '${target_user}'..."
  if [[ "${DRY_RUN}" -eq 1 ]]; then
    echo "[dry-run] runuser -u ${target_user} -- env XDG_RUNTIME_DIR=/run/user/${target_uid} DBUS_SESSION_BUS_ADDRESS=unix:path=${user_bus} systemctl --user disable --now ${legacy_units[*]}"
    echo "[dry-run] runuser -u ${target_user} -- env XDG_RUNTIME_DIR=/run/user/${target_uid} DBUS_SESSION_BUS_ADDRESS=unix:path=${user_bus} systemctl --user mask --now ${legacy_units[*]}"
    echo "[dry-run] runuser -u ${target_user} -- env XDG_RUNTIME_DIR=/run/user/${target_uid} DBUS_SESSION_BUS_ADDRESS=unix:path=${user_bus} systemctl --user reset-failed ${legacy_units[*]}"
    return 0
  fi

  if [[ ! -S "${user_bus}" ]]; then
    echo "[${tag}] note: user D-Bus (${user_bus}) not active; skipping live mask of ${legacy_units[*]}."
    return 0
  fi

  local runuser_bin=""
  if command -v runuser >/dev/null 2>&1; then
    runuser_bin="$(command -v runuser)"
  elif [[ -x /usr/sbin/runuser ]]; then
    runuser_bin="/usr/sbin/runuser"
  fi

  if [[ -n "${runuser_bin}" ]]; then
    "${runuser_bin}" -u "${target_user}" -- env \
      HOME="${target_home}" \
      XDG_RUNTIME_DIR="/run/user/${target_uid}" \
      DBUS_SESSION_BUS_ADDRESS="unix:path=${user_bus}" \
      systemctl --user disable --now "${legacy_units[@]}" >/dev/null 2>&1 || true
    "${runuser_bin}" -u "${target_user}" -- env \
      HOME="${target_home}" \
      XDG_RUNTIME_DIR="/run/user/${target_uid}" \
      DBUS_SESSION_BUS_ADDRESS="unix:path=${user_bus}" \
      systemctl --user mask --now "${legacy_units[@]}" >/dev/null 2>&1 || true
    "${runuser_bin}" -u "${target_user}" -- env \
      HOME="${target_home}" \
      XDG_RUNTIME_DIR="/run/user/${target_uid}" \
      DBUS_SESSION_BUS_ADDRESS="unix:path=${user_bus}" \
      systemctl --user reset-failed "${legacy_units[@]}" >/dev/null 2>&1 || true
  else
    su -s /bin/bash "${target_user}" -c \
      "HOME='${target_home}' XDG_RUNTIME_DIR='/run/user/${target_uid}' DBUS_SESSION_BUS_ADDRESS='unix:path=${user_bus}' systemctl --user disable --now ${legacy_units[*]} >/dev/null 2>&1 || true; HOME='${target_home}' XDG_RUNTIME_DIR='/run/user/${target_uid}' DBUS_SESSION_BUS_ADDRESS='unix:path=${user_bus}' systemctl --user mask --now ${legacy_units[*]} >/dev/null 2>&1 || true; HOME='${target_home}' XDG_RUNTIME_DIR='/run/user/${target_uid}' DBUS_SESSION_BUS_ADDRESS='unix:path=${user_bus}' systemctl --user reset-failed ${legacy_units[*]} >/dev/null 2>&1 || true"
  fi
}

sync_user_audio_configs() {
  local tag="$1"
  local audio_sync_src="$2"

  if [[ ! -d "${REPO_ROOT}/configs/audio" ]]; then
    echo "[${tag}] warning: ${REPO_ROOT}/configs/audio not found; skipping user audio config sync." >&2
    return 0
  fi

  local target_user=""
  if [[ "${EUID}" -eq 0 ]]; then
    if [[ -n "${SUDO_USER:-}" && "${SUDO_USER}" != "root" ]]; then
      target_user="${SUDO_USER}"
    else
      echo "[${tag}] warning: running as root without SUDO_USER; skipping per-user ~/.config audio sync (run gwm-audio-sync as your user)." >&2
      return 0
    fi
  else
    target_user="$(id -un)"
  fi

  local target_home target_uid
  target_home="$(getent passwd "${target_user}" | cut -d: -f6)"
  target_uid="$(id -u "${target_user}")"
  if [[ -z "${target_home}" || -z "${target_uid}" ]]; then
    echo "[${tag}] warning: could not resolve home/uid for user '${target_user}'; skipping audio sync." >&2
    return 0
  fi

  echo "[${tag}] Syncing MMX 330 PRO audio configs for user '${target_user}' (${target_home}/.config)..."
  if [[ "${DRY_RUN}" -eq 1 ]]; then
    echo "[dry-run] runuser -u ${target_user} -- env HOME=${target_home} XDG_CONFIG_HOME=${target_home}/.config XDG_RUNTIME_DIR=/run/user/${target_uid} DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/${target_uid}/bus /usr/local/bin/gwm-audio-sync --source-dir ${DEPLOY_CONFIGS}/audio"
    HOME="${target_home}" XDG_CONFIG_HOME="${target_home}/.config" \
      bash "${audio_sync_src}" --dry-run --source-dir "${REPO_ROOT}/configs/audio"
    return 0
  fi

  local runuser_bin=""
  if command -v runuser >/dev/null 2>&1; then
    runuser_bin="$(command -v runuser)"
  elif [[ -x /usr/sbin/runuser ]]; then
    runuser_bin="/usr/sbin/runuser"
  fi

  if [[ -n "${runuser_bin}" ]]; then
    "${runuser_bin}" -u "${target_user}" -- env \
      HOME="${target_home}" \
      XDG_CONFIG_HOME="${target_home}/.config" \
      XDG_RUNTIME_DIR="/run/user/${target_uid}" \
      DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/${target_uid}/bus" \
      /usr/local/bin/gwm-audio-sync --source-dir "${DEPLOY_CONFIGS}/audio"
  else
    su -s /bin/bash "${target_user}" -c \
      "HOME='${target_home}' XDG_CONFIG_HOME='${target_home}/.config' XDG_RUNTIME_DIR='/run/user/${target_uid}' DBUS_SESSION_BUS_ADDRESS='unix:path=/run/user/${target_uid}/bus' /usr/local/bin/gwm-audio-sync --source-dir '${DEPLOY_CONFIGS}/audio'"
  fi
}

configure_second_drive_fstab() {
  echo "[cutover] Checking /etc/fstab auto-mount for ${SECOND_MOUNTPOINT}..."
  if ! command -v findmnt >/dev/null 2>&1; then
    echo "[cutover] warning: 'findmnt' not found; skipping /etc/fstab check for ${SECOND_MOUNTPOINT}." >&2
    return
  fi

  local dev fstype uuid
  dev="$(findmnt -no SOURCE "${SECOND_MOUNTPOINT}" 2>/dev/null || true)"
  fstype="$(findmnt -no FSTYPE "${SECOND_MOUNTPOINT}" 2>/dev/null || true)"

  if [[ -z "${dev}" || -z "${fstype}" ]]; then
    echo "[cutover] warning: ${SECOND_MOUNTPOINT} is not currently mounted; skipping /etc/fstab auto-mount." >&2
    return
  fi

  uuid="$(blkid -s UUID -o value "${dev}" 2>/dev/null || true)"
  if [[ -z "${uuid}" ]] && command -v lsblk >/dev/null 2>&1; then
    uuid="$(lsblk -no UUID "${dev}" 2>/dev/null | head -n 1 || true)"
  fi

  if [[ -z "${uuid}" ]]; then
    echo "[cutover] warning: could not determine UUID for ${dev} (${SECOND_MOUNTPOINT}); skipping /etc/fstab auto-mount." >&2
    return
  fi

  if [[ -f /etc/fstab ]] && grep -qE "^[[:space:]]*[^#].*(${uuid}|${SECOND_MOUNTPOINT}([[:space:]]|$))" /etc/fstab; then
    echo "[cutover] /etc/fstab already contains an entry for ${SECOND_MOUNTPOINT} (UUID=${uuid}); skipping."
    return
  fi

  local fstab_line="UUID=${uuid} ${SECOND_MOUNTPOINT} ${fstype} defaults,nofail,x-systemd.device-timeout=5s 0 2"
  local fstab_backup="/etc/fstab.bak.$(date +%Y%m%d_%H%M%S)"
  echo "[cutover] Adding ${SECOND_MOUNTPOINT} (${dev}, ${fstype}, UUID=${uuid}) to /etc/fstab (backup: ${fstab_backup})..."
  run_cmd cp -a /etc/fstab "${fstab_backup}"
  run_cmd mkdir -p "${SECOND_MOUNTPOINT}"
  if [[ "${DRY_RUN}" -eq 1 ]]; then
    echo "[dry-run] append to /etc/fstab: ${fstab_line}"
  else
    printf '%s\n' "${fstab_line}" >> /etc/fstab
  fi
}

set_default_display_manager() {
  local tag="$1"
  local dm_path="$2"
  local current=""
  if [[ -f "${DEFAULT_DM_FILE}" ]]; then
    current="$(cat "${DEFAULT_DM_FILE}" 2>/dev/null || true)"
  fi
  if [[ "${current}" == "${dm_path}" ]]; then
    echo "[${tag}] ${DEFAULT_DM_FILE} already set to ${dm_path} (skipping)."
    return 0
  fi

  echo "[${tag}] Setting ${DEFAULT_DM_FILE} -> ${dm_path} (prevents apt upgrades from hijacking display-manager.service)..."
  if [[ "${DRY_RUN}" -eq 1 ]]; then
    echo "[dry-run] write '${dm_path}' -> ${DEFAULT_DM_FILE}"
  else
    install -d "$(dirname -- "${DEFAULT_DM_FILE}")"
    printf '%s\n' "${dm_path}" > "${DEFAULT_DM_FILE}"
    chmod 644 "${DEFAULT_DM_FILE}"
  fi
}

do_sync() {
  require_root
  deploy_binaries_and_configs "sync"
  if command -v greetd >/dev/null 2>&1; then
    local greetd_bin
    greetd_bin="$(command -v greetd)"
    set_default_display_manager "sync" "${greetd_bin}"
  fi
  echo ""
  echo "[sync] Done! Latest release binaries and self-contained configs synced to /usr/local/bin and ${DEPLOY_CONFIGS}."
}

do_apply() {
  require_root

  local greetd_cfg_src="${REPO_ROOT}/configs/greetd/config.toml"
  local missing=0
  for bin in greetd tuigreet systemctl; do
    if ! command -v "${bin}" >/dev/null 2>&1; then
      echo "error: required tool '${bin}' not found in PATH (install via: sudo apt install -y greetd tuigreet)" >&2
      missing=1
    fi
  done
  if [[ ! -f "${greetd_cfg_src}" ]]; then
    echo "error: required file not found: ${greetd_cfg_src}" >&2
    missing=1
  fi
  if [[ "${missing}" -ne 0 ]]; then
    exit 1
  fi

  deploy_binaries_and_configs "cutover"

  local greeter_user
  greeter_user="$(detect_greeter_user)"

  echo "[cutover] Installing /usr/share/wayland-sessions/gwm.desktop..."
  if [[ "${DRY_RUN}" -eq 1 ]]; then
    echo "[dry-run] write /usr/share/wayland-sessions/gwm.desktop (Exec=/usr/local/bin/gwm-session, DesktopNames=gwm;GNOME)"
  else
    install -d /usr/share/wayland-sessions
    cat <<'EOF' > /usr/share/wayland-sessions/gwm.desktop
[Desktop Entry]
Name=gwm
Comment=Asymmetric Dual-Monitor Wayland Compositor (OLED + IPS)
Exec=/usr/local/bin/gwm-session
Type=Application
DesktopNames=gwm;GNOME
EOF
    chmod 644 /usr/share/wayland-sessions/gwm.desktop
  fi

  echo "[cutover] Installing /etc/greetd/config.toml (greeter user: ${greeter_user})..."
  if [[ -f /etc/greetd/config.toml ]]; then
    local backup="/etc/greetd/config.toml.bak.$(date +%Y%m%d_%H%M%S)"
    echo "[cutover] Backing up existing /etc/greetd/config.toml -> ${backup}"
    run_cmd cp -a /etc/greetd/config.toml "${backup}"
  fi
  if [[ "${DRY_RUN}" -eq 1 ]]; then
    echo "[dry-run] install ${greetd_cfg_src} -> /etc/greetd/config.toml (user = \"${greeter_user}\")"
  else
    install -d /etc/greetd
    sed "s/^user = \".*\"/user = \"${greeter_user}\"/" "${greetd_cfg_src}" > /etc/greetd/config.toml
    chmod 644 /etc/greetd/config.toml
  fi

  if [[ -f /etc/pam.d/greetd ]]; then
    local need_auth=0
    local need_session=0
    grep -qE '^[[:space:]]*auth[[:space:]].*pam_gnome_keyring\.so' /etc/pam.d/greetd || need_auth=1
    grep -qE '^[[:space:]]*session[[:space:]].*pam_gnome_keyring\.so' /etc/pam.d/greetd || need_session=1

    if [[ "${need_auth}" -eq 1 || "${need_session}" -eq 1 ]]; then
      local pam_backup="/etc/pam.d/greetd.bak.$(date +%Y%m%d_%H%M%S)"
      echo "[cutover] Configuring pam_gnome_keyring.so in /etc/pam.d/greetd (backup: ${pam_backup})..."
      run_cmd cp -a /etc/pam.d/greetd "${pam_backup}"
      if [[ "${DRY_RUN}" -eq 1 ]]; then
        [[ "${need_auth}" -eq 1 ]] && echo "[dry-run] append 'auth optional pam_gnome_keyring.so' to /etc/pam.d/greetd"
        [[ "${need_session}" -eq 1 ]] && echo "[dry-run] append 'session optional pam_gnome_keyring.so auto_start' to /etc/pam.d/greetd"
      else
        {
          [[ "${need_auth}" -eq 1 ]] && echo "auth optional pam_gnome_keyring.so"
          [[ "${need_session}" -eq 1 ]] && echo "session optional pam_gnome_keyring.so auto_start"
        } >> /etc/pam.d/greetd
      fi
    else
      echo "[cutover] /etc/pam.d/greetd already includes pam_gnome_keyring.so (skipping)."
    fi
  else
    echo "[cutover] warning: /etc/pam.d/greetd not found; skipping pam_gnome_keyring.so wiring."
  fi

  configure_second_drive_fstab

  local greetd_bin
  greetd_bin="$(command -v greetd)"
  set_default_display_manager "cutover" "${greetd_bin}"

  echo "[cutover] Switching display manager: disabling gdm3, enabling greetd..."
  run_cmd systemctl disable gdm3
  run_cmd systemctl enable --force greetd

  echo ""
  echo "[cutover] Done! Reboot to enter tuigreet (default: gwm, fallback: Ubuntu/GNOME)."
  echo "[cutover] Sync future updates anytime with: sudo ${SCRIPT_DIR}/cutover-greetd.sh --sync"
  echo "[cutover] Rollback anytime with: sudo ${SCRIPT_DIR}/cutover-greetd.sh --rollback"
}

do_rollback() {
  require_root
  local gdm_bin
  gdm_bin="$(command -v gdm3 2>/dev/null || printf '%s' /usr/sbin/gdm3)"
  set_default_display_manager "rollback" "${gdm_bin}"
  echo "[rollback] Disabling greetd and re-enabling gdm3..."
  run_cmd systemctl disable greetd || true
  run_cmd systemctl enable --force gdm3
  echo "[rollback] Done! Reboot (or run 'sudo systemctl start gdm3') to return to GDM3/GNOME."
}

case "${ACTION}" in
  apply)
    do_apply
    ;;
  sync)
    do_sync
    ;;
  rollback)
    do_rollback
    ;;
esac
