#!/usr/bin/env bash
# GWM — Hyprland + Blood 0.0.19 + Quickshell workstation installer.
# Single idempotent entrypoint for CachyOS/Arch (primary) and Ubuntu 26.04 LTS.

set -euo pipefail

SCRIPT_PATH="$(readlink -f -- "${BASH_SOURCE[0]}")"
REPO_ROOT="$(cd -- "$(dirname -- "${SCRIPT_PATH}")" && pwd)"

DRY_RUN=0
MODE=""
MODE_SET=0
WITH_HEX=1
WITH_1PASSWORD=1
SKIP_PACKAGES=0
SKIP_BLOOD=0
SKIP_OPENCODE=0
SKIP_DEVTOOLS=0

RELEASES_ROOT="${GWM_RELEASES_ROOT:-/usr/local/share/gwm/releases}"
CURRENT_LINK="${GWM_CURRENT_LINK:-/usr/local/share/gwm/current}"
DATA_ROOT="${CURRENT_LINK}"
export GWM_LEDGER_FILE="${GWM_LEDGER_FILE:-/var/lib/gwm/install-ledger.json}"

BS2B_SO=""
DEEPFILTER_SO=""
SOFA_NORMALIZE=0
QUICKSHELL_BIN=""
HEX_BIN=""
DEPLOY_ROOT=""
TARGET_USER=""
TARGET_GROUP=""
TARGET_UID=""
TARGET_GID=""
TARGET_HOME=""
TARGET_SHELL=""
GREETER_USER=""
DISTRO_FAMILY=""
DISTRO_ID=""
DISTRO_VERSION=""
DISTRO_PRETTY=""

# shellcheck source=installer/lib.sh
source "${REPO_ROOT}/installer/lib.sh"
# shellcheck source=installer/packages-arch.sh
source "${REPO_ROOT}/installer/packages-arch.sh"
# shellcheck source=installer/packages-ubuntu.sh
source "${REPO_ROOT}/installer/packages-ubuntu.sh"
# shellcheck source=installer/blood.sh
source "${REPO_ROOT}/installer/blood.sh"
# shellcheck source=installer/assets.sh
source "${REPO_ROOT}/installer/assets.sh"
# shellcheck source=installer/system.sh
source "${REPO_ROOT}/installer/system.sh"
# shellcheck source=installer/audio.sh
source "${REPO_ROOT}/installer/audio.sh"
# shellcheck source=installer/desktop.sh
source "${REPO_ROOT}/installer/desktop.sh"
# shellcheck source=installer/opencode.sh
source "${REPO_ROOT}/installer/opencode.sh"
# shellcheck source=installer/devtools.sh
source "${REPO_ROOT}/installer/devtools.sh"
# shellcheck source=installer/rollback.sh
source "${REPO_ROOT}/installer/rollback.sh"

trap 'release_cleanup' EXIT

usage() {
  cat <<'EOF'
GWM installer — Hyprland + Blood 0.0.19 + Quickshell on CachyOS/Arch & Ubuntu 26.04

Usage:
  sudo ./install.sh --apply      [options]   Fresh-system install (idempotent)
  sudo ./install.sh --sync       [options]   Rebuild Blood + flip config release + reload
         ./install.sh --status                 Inspect current install without changes
  sudo ./install.sh --rollback   [--dry-run] Restore pre-install state from ledger

Options:
  --apply             Install/update everything: packages, Blood binaries, assets,
                      config release, system tuning, audio, desktop, greetd/PAM.
  --sync              Fast sync: rebuild Blood binaries (unless --skip-blood), stage
                      and atomically flip /usr/local/share/gwm/current, refresh audio
                      + desktop user configs/units, reload session; no package,
                      greetd/PAM, or kernel/system tuning changes.
  --status            Show distro, user, config release, ledger, packages, binaries,
                      audio/Hyprland versions, assets, units, and gwmctl doctor.
  --rollback          Read /var/lib/gwm/install-ledger.json, disable greetd/gwm units,
                      remove the PAM marker block, restore prior display manager and
                      all backed-up files, restore the previous config release.
  --dry-run           Validate/print planned actions without modifying the system.
                      Can be combined with --apply (default when alone), --sync, --rollback.
  --with-hex          Install Hex voice dictation (AUR hex-bin on Arch) and enable
                      gwm-hex.service (ON by default; disable with --skip-hex).
  --skip-hex          Skip installing AUR hex-bin.
  --with-1password    Install 1Password and enable gwm-1password.service (--silent
                      minimized to tray on startup; ON by default, disable with
                      --skip-1password).
  --skip-1password    Skip installing 1Password.
  --skip-packages     Skip distro package installation.
  --skip-blood        Skip Blood bootstrap/build/binary install.
  --skip-opencode     Skip OpenCode CLI + Kit Langton skills + Blood skill setup.
  --skip-devtools     Skip Chrome, nvm + latest LTS Node.js + pnpm, and Docker setup.
  --help, -h          Show this help.

Environment:
  BLOOD_ARCHIVE=/path/to/blood-0.0.19.tar.gz
                      Offline Blood bootstrap; requires BLOOD_ARCHIVE_SHA256 or a
                      <archive>.sha256 sidecar file.
  QUICKSHELL_SOURCE_DIR=/path
                      Local Quickshell v0.3.2 source checkout for Ubuntu builds.
  APPLE_CURSOR_ARCHIVE=/path
                      Local macOS-White.tar.xz (v2.0.1, SHA256 still verified).
  GWM_LEDGER_FILE=... Override install ledger path (default /var/lib/gwm/install-ledger.json).

Paths:
  Config releases   /usr/local/share/gwm/releases/<timestamp>-<gitsha>
  Active release    /usr/local/share/gwm/current -> latest release
  Install ledger    /var/lib/gwm/install-ledger.json
  File backups      /var/lib/gwm/backups/
  Binaries          /usr/local/bin/{gwmd,gwmctl,gwm-perfd,gwm-game}
  Cursor theme      /usr/share/icons/macOS-White
  SOFA HRTF         /usr/share/libmysofa/MIT_KEMAR_normal_pinna.sofa

Examples:
  ./install.sh --status
  ./install.sh --dry-run --skip-packages
  sudo ./install.sh --apply
  sudo ./install.sh --sync
  sudo ./install.sh --rollback --dry-run
  sudo ./install.sh --rollback

Notes:
  - System tuning requires a reboot (kernel cmdline: amd_pstate=active preempt=full
    transparent_hugepage=madvise zswap.enabled=0 nvme_core.default_ps_max_latency_us=0
    pcie_aspm.policy=performance usbcore.autosuspend=-1 irqaffinity=6-11,18-23).
  - After install, log in through greetd/tuigreet -> uwsm -> Hyprland; logout with
    `uwsm stop` (or the Power Menu), never `hyprctl dispatch exit`.
  - Existing user files are backed up once into /var/lib/gwm/backups and recorded
    in /var/lib/gwm/install-ledger.json; --rollback restores them.
EOF
}

parse_args() {
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --apply)
        if [[ "${MODE_SET}" -eq 1 && "${MODE}" != "apply" ]]; then die "conflicting mode flags: --${MODE} and --apply"; fi
        MODE="apply"; MODE_SET=1; shift ;;
      --sync)
        if [[ "${MODE_SET}" -eq 1 && "${MODE}" != "sync" ]]; then die "conflicting mode flags: --${MODE} and --sync"; fi
        MODE="sync"; MODE_SET=1; shift ;;
      --status)
        if [[ "${MODE_SET}" -eq 1 && "${MODE}" != "status" ]]; then die "conflicting mode flags: --${MODE} and --status"; fi
        MODE="status"; MODE_SET=1; shift ;;
      --rollback)
        if [[ "${MODE_SET}" -eq 1 && "${MODE}" != "rollback" ]]; then die "conflicting mode flags: --${MODE} and --rollback"; fi
        MODE="rollback"; MODE_SET=1; shift ;;
      --dry-run) DRY_RUN=1; shift ;;
      --with-hex) WITH_HEX=1; shift ;;
      --skip-hex) WITH_HEX=0; shift ;;
      --with-1password) WITH_1PASSWORD=1; shift ;;
      --skip-1password) WITH_1PASSWORD=0; shift ;;
      --skip-packages) SKIP_PACKAGES=1; shift ;;
      --skip-blood) SKIP_BLOOD=1; shift ;;
      --skip-opencode) SKIP_OPENCODE=1; shift ;;
      --skip-devtools) SKIP_DEVTOOLS=1; shift ;;
      --help|-h) usage; exit 0 ;;
      *) usage >&2; die "unknown option: $1" ;;
    esac
  done
  if [[ -z "${MODE}" ]]; then
    if [[ "${DRY_RUN}" -eq 1 ]]; then
      MODE="apply"
    else
      MODE="status"
    fi
  fi
}

detect_distro() {
  [[ -r /etc/os-release ]] || die "/etc/os-release not found; unsupported distro"
  # shellcheck disable=SC1091
  . /etc/os-release
  DISTRO_ID="${ID:-unknown}"
  DISTRO_VERSION="${VERSION_ID:-unknown}"
  DISTRO_PRETTY="${PRETTY_NAME:-${DISTRO_ID} ${DISTRO_VERSION}}"
  local like="${ID_LIKE:-}"
  if [[ "${DISTRO_ID}" == "arch" || "${DISTRO_ID}" == "cachyos" || " ${like} " == *" arch "* ]]; then
    DISTRO_FAMILY="arch"
    GREETER_USER="greeter"
  elif [[ "${DISTRO_ID}" == "ubuntu" || " ${like} " == *" ubuntu "* || " ${like} " == *" debian "* ]]; then
    DISTRO_FAMILY="ubuntu"
    GREETER_USER="_greetd"
    if [[ "${DISTRO_VERSION}" != 26.04* ]]; then
      warn "Ubuntu ${DISTRO_VERSION} detected; this repo targets Ubuntu 26.04 LTS"
    fi
  else
    die "unsupported distro '${DISTRO_PRETTY}'. Supported: CachyOS/Arch Linux (primary), Ubuntu 26.04 LTS (secondary)."
  fi
  export DISTRO_FAMILY DISTRO_ID DISTRO_VERSION GREETER_USER
}

resolve_target_user() {
  local candidate="${SUDO_USER:-$(id -un)}"
  if [[ -z "${candidate}" || "${candidate}" == "root" ]]; then
    # Running directly as root (no sudo): choose the first regular login user.
    local line name pw uid gid gecos home shell
    while IFS= read -r line; do
      IFS=: read -r name pw uid gid gecos home shell <<< "${line}"
      if [[ "${uid}" =~ ^[0-9]+$ && "${uid}" -ge 1000 && "${uid}" -lt 60000 \
            && "${shell}" != */nologin && "${shell}" != */false \
            && -n "${home}" && "${home}" != "/" ]]; then
        candidate="${name}"
        break
      fi
    done < <(getent passwd | sort -t: -k3,3n)
  fi
  [[ -n "${candidate}" && "${candidate}" != "root" ]] || die "could not determine a non-root desktop user (set SUDO_USER or run via sudo from your user)"

  local entry
  entry="$(getent passwd "${candidate}" || true)"
  [[ -n "${entry}" ]] || die "target user '${candidate}' not found via getent passwd"

  local pw gecos
  IFS=: read -r TARGET_USER pw TARGET_UID TARGET_GID gecos TARGET_HOME TARGET_SHELL <<< "${entry}"
  [[ -n "${TARGET_UID}" && -n "${TARGET_GID}" && -n "${TARGET_HOME}" ]] || die "incomplete passwd entry for ${TARGET_USER}"
  TARGET_GROUP="$(getent group "${TARGET_GID}" | cut -d: -f1 || true)"
  [[ -n "${TARGET_GROUP}" ]] || TARGET_GROUP="${TARGET_USER}"
  export TARGET_USER TARGET_GROUP TARGET_UID TARGET_GID TARGET_HOME TARGET_SHELL
}

preflight() {
  section "Preflight"
  [[ -d "${REPO_ROOT}/config" ]] || die "missing ${REPO_ROOT}/config"
  [[ -d "${REPO_ROOT}/blood" ]] || die "missing ${REPO_ROOT}/blood"
  if [[ "${DRY_RUN}" -ne 1 && ! -d "${TARGET_HOME}" ]]; then
    die "target home does not exist: ${TARGET_HOME}"
  fi
  print_kv "repo root" "${REPO_ROOT}"
  print_kv "distro" "${DISTRO_PRETTY} (${DISTRO_FAMILY})"
  print_kv "target user" "${TARGET_USER} (${TARGET_UID}:${TARGET_GROUP})"
  print_kv "target home" "${TARGET_HOME}"
  print_kv "greeter user" "${GREETER_USER}"
  print_kv "release root" "${RELEASES_ROOT}"
  print_kv "ledger" "${LEDGER_FILE}"
  print_kv "dry run" "$([[ "${DRY_RUN}" -eq 1 ]] && echo yes || echo no)"
}

show_status() {
  section "GWM status"
  print_kv "repo root" "${REPO_ROOT}"
  print_kv "distro" "${DISTRO_PRETTY} (${DISTRO_FAMILY}, version ${DISTRO_VERSION})"
  print_kv "target user" "${TARGET_USER} (uid ${TARGET_UID}, group ${TARGET_GROUP})"
  print_kv "target home" "${TARGET_HOME}"
  print_kv "greeter user" "${GREETER_USER}"

  if [[ -L "${CURRENT_LINK}" ]]; then
    print_kv "current release" "$(readlink -- "${CURRENT_LINK}") -> $(readlink -f -- "${CURRENT_LINK}" 2>/dev/null || echo missing)"
  elif [[ -e "${CURRENT_LINK}" ]]; then
    print_kv "current release" "present (not a symlink): ${CURRENT_LINK}"
  else
    print_kv "current release" "(not installed)"
  fi

  if [[ -f "${LEDGER_FILE}" ]]; then
    if [[ -r "${LEDGER_FILE}" ]]; then
      ledger_load
      print_kv "ledger" "${LEDGER_FILE}"
      print_kv "ledger files" "${#LEDGER_FILES[@]} tracked"
      print_kv "ledger releases" "${#LEDGER_RELEASES[@]} recorded"
      print_kv "prior DM" "$(ledger_scalar_get previous_dm "(none)")"
    else
      print_kv "ledger" "${LEDGER_FILE} (not readable without root)"
    fi
  else
    print_kv "ledger" "(none)"
  fi

  if [[ "${DISTRO_FAMILY}" == "arch" ]] && declare -F packages_arch_status >/dev/null 2>&1; then
    print_kv "packages" "$(packages_arch_status)"
  elif [[ "${DISTRO_FAMILY}" == "ubuntu" ]] && declare -F packages_ubuntu_status >/dev/null 2>&1; then
    print_kv "packages" "$(packages_ubuntu_status)"
  fi

  print_kv "blood" "$(blood_status 2>/dev/null || echo unknown)"
  local b missing_bins=()
  for b in gwmd gwmctl gwm-perfd gwm-game; do
    [[ -x "/usr/local/bin/${b}" ]] || missing_bins+=("${b}")
  done
  if [[ "${#missing_bins[@]}" -eq 0 ]]; then
    print_kv "binaries" "/usr/local/bin/{gwmd,gwmctl,gwm-perfd,gwm-game} present"
  else
    print_kv "binaries" "missing: ${missing_bins[*]}"
  fi

  local pwver="not found" hyver="not found" qsver="not found"
  if command -v pipewire >/dev/null 2>&1; then
    pwver="$(pipewire --version 2>&1 | grep -oE '[0-9]+(\.[0-9]+)+' | head -n1 || echo unknown)"
  fi
  if command -v Hyprland >/dev/null 2>&1; then
    hyver="$(Hyprland --version 2>&1 | grep -oE '[0-9]+(\.[0-9]+)+' | head -n1 || echo unknown)"
  elif command -v hyprland >/dev/null 2>&1; then
    hyver="$(hyprland --version 2>&1 | grep -oE '[0-9]+(\.[0-9]+)+' | head -n1 || echo unknown)"
  fi
  if command -v quickshell >/dev/null 2>&1; then
    qsver="$(quickshell --version 2>&1 | grep -oE '[0-9]+(\.[0-9]+)+' | head -n1 || echo unknown)"
  elif command -v qs >/dev/null 2>&1; then
    qsver="$(qs --version 2>&1 | grep -oE '[0-9]+(\.[0-9]+)+' | head -n1 || echo unknown)"
  fi
  print_kv "pipewire" "${pwver}"
  print_kv "Hyprland" "${hyver}"
  print_kv "Quickshell" "${qsver}"
  print_kv "opencode" "$(opencode_status 2>/dev/null || echo unknown)"
  print_kv "devtools" "$(devtools_status 2>/dev/null || echo unknown)"
  print_kv "assets" "$(assets_status)"

  local units_out="" u
  if command -v systemctl >/dev/null 2>&1; then
    for u in greetd.service gwm-perfd.service gwm-xhci-irq-pin.service 99-gwm-rtl8125-no-eee.service; do
      if systemctl list-unit-files "${u}" >/dev/null 2>&1; then
        units_out+="${u}=$(systemctl is-enabled "${u}" 2>/dev/null || echo unknown) "
      fi
    done
  fi
  print_kv "system units" "${units_out:-unavailable}"

  if [[ -x /usr/local/bin/gwmctl && "${DRY_RUN}" -ne 1 ]]; then
    local doctor_out doctor_rc=0
    doctor_out="$(run_as_user timeout 20s /usr/local/bin/gwmctl doctor --strict 2>&1)" || doctor_rc=$?
    if [[ "${doctor_rc}" -eq 0 ]]; then
      print_kv "gwmctl doctor" "pass (--strict)"
    else
      print_kv "gwmctl doctor" "reported issues (exit ${doctor_rc})"
      printf '%s\n' "${doctor_out}" | sed 's/^/    /' | head -n 20
    fi
  fi
}

apply_mode() {
  preflight

  if [[ "${SKIP_PACKAGES}" -eq 1 ]]; then
    log "--skip-packages: skipping distro packages"
  elif [[ "${DISTRO_FAMILY}" == "arch" ]]; then
    section "Packages (CachyOS / Arch)"
    packages_arch_install
  else
    section "Packages (Ubuntu 26.04 LTS)"
    packages_ubuntu_install
  fi

  if [[ "${SKIP_BLOOD}" -eq 1 ]]; then
    log "--skip-blood: skipping Blood toolchain"
  else
    section "Blood ${BLOOD_VERSION} toolchain"
    blood_install
  fi

  section "Assets & LADSPA/SOFA verification"
  assets_install

  section "Version detection"
  audio_detect_pipewire
  desktop_detect_hyprland
  detect_runtime_bins

  section "Config release staging"
  release_begin
  release_stage_config
  audio_validate_staged
  release_commit

  system_apply
  audio_apply
  desktop_apply
  opencode_apply
  devtools_apply

  ledger_flush
  print_kv "release" "${RELEASE_ID:-none}"
  if [[ "${DRY_RUN}" -eq 1 ]]; then
    log "dry-run complete; no system changes were made"
  else
    log "apply complete. Reboot to apply kernel cmdline/modsets, then log in via greetd -> uwsm -> Hyprland."
  fi
}

sync_mode() {
  preflight
  [[ -d "${REPO_ROOT}/config" ]] || die "missing config tree"

  if [[ "${SKIP_BLOOD}" -eq 1 ]]; then
    log "--skip-blood: skipping Blood rebuild"
  else
    section "Blood ${BLOOD_VERSION} rebuild"
    blood_install
  fi

  section "Assets & LADSPA/SOFA verification"
  assets_resolve_so_paths 1
  assets_verify_sofa 1
  assets_install_cursor

  section "Version detection"
  audio_detect_pipewire
  desktop_detect_hyprland
  detect_runtime_bins

  section "Config release flip"
  release_begin
  release_stage_config
  audio_validate_staged
  release_commit

  section "Refresh user units/configs"
  system_deploy_user_units
  audio_apply
  desktop_apply_user
  opencode_apply

  ledger_flush
  print_kv "release" "${RELEASE_ID:-none}"
  if [[ "${DRY_RUN}" -eq 1 ]]; then
    log "dry-run complete; no system changes were made"
  else
    log "sync complete (packages, greetd, PAM, and kernel/system tuning untouched)."
  fi
}

main() {
  parse_args "$@"
  detect_distro
  resolve_target_user

  if [[ "${MODE}" != "status" && "${DRY_RUN}" -ne 1 && "${EUID}" -ne 0 ]]; then
    die "${MODE} requires root (use: sudo ./install.sh --${MODE})"
  fi

  case "${MODE}" in
    status)
      show_status
      ;;
    rollback)
      ledger_init
      rollback_apply
      ;;
    apply)
      ledger_init
      apply_mode
      ;;
    sync)
      ledger_init
      sync_mode
      ;;
    *)
      die "unknown mode: ${MODE}"
      ;;
  esac
}

main "$@"
