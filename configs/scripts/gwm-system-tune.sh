#!/usr/bin/env bash
# Idempotent workstation system tuning installer for GWM (Pack A).
#
# Installs declarative kernel/sysctl, module-loading, modprobe, udev (USB autosuspend
# + DDC/CI i2c), ZRAM generator, and systemd units (xHCI IRQ affinity + perf helper),
# configures i2c group membership, enables noatime on NVMe ext4 mounts in /etc/fstab,
# masks Intel-only thermald, aligns power-profiles-daemon to balanced, and optionally
# purges kdump-tools to reclaim 1.0 GiB locked crashkernel RAM.
#
# Usage:
#   ./configs/scripts/gwm-system-tune.sh --status
#   ./configs/scripts/gwm-system-tune.sh --dry-run --apply
#   sudo ./configs/scripts/gwm-system-tune.sh --apply
#   sudo ./configs/scripts/gwm-system-tune.sh --apply --purge-kdump
#   sudo ./configs/scripts/gwm-system-tune.sh --rollback

set -euo pipefail

SELF_PATH="$(readlink -f -- "${BASH_SOURCE[0]}" 2>/dev/null || printf '%s' "${BASH_SOURCE[0]}")"
SCRIPT_DIR="$(cd -- "$(dirname -- "${SELF_PATH}")" && pwd)"
if [[ -d "${SCRIPT_DIR}/../../configs/system" ]]; then
  REPO_ROOT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"
else
  REPO_ROOT="${GWM_REPO_ROOT:-/run/media/gal-borinc/Second/projects/gwm}"
fi

SYSTEM_CFG_DIR="${REPO_ROOT}/configs/system"
SCRIPTS_DIR="${REPO_ROOT}/configs/scripts"

TARGET_USER="${SUDO_USER:-gal-borinc}"
if [[ "${TARGET_USER}" == "root" ]] && id -u gal-borinc >/dev/null 2>&1; then
  TARGET_USER="gal-borinc"
fi

NVME_MOUNTS=("/" "/run/media/gal-borinc/Second")
RECOMMENDED_PACKAGES=("ddcutil" "lm-sensors" "systemd-zram-generator")

DRY_RUN=0
DO_APPLY=0
DO_STATUS=0
DO_ROLLBACK=0
DO_PURGE_KDUMP=0

usage() {
  cat <<'EOF'
Usage: gwm-system-tune.sh [--dry-run] (--apply | --status | --rollback | --purge-kdump)

Actions:
  --apply        Idempotently install all configs from configs/system/ to /etc/,
                 install helper scripts to /usr/local/bin/, ensure i2c group & user
                 membership, add noatime to NVMe ext4 mounts in /etc/fstab (with backup),
                 mask Intel-only thermald.service, switch power-profiles-daemon to
                 balanced, reload sysctl/udev/modules/systemd, and enable services.
  --status       Read-only audit of installed configs, live sysctls, modules, USB/PCI
                 power control, i2c permissions, xHCI IRQ pinning, fstab noatime,
                 services, ZRAM, kdump/crashkernel, and recommended apt packages.
  --rollback     Disable GWM tuning systemd services, remove managed /etc/ configs,
                 restore /etc/fstab from latest backup (if present), unmask thermald,
                 and reload sysctl/udev/systemd.
  --purge-kdump  Disable and purge kdump-tools and run update-grub to reclaim 1.0 GiB
                 locked crashkernel RAM (can be combined with --apply or run alone).
  --dry-run      Print every action without modifying the host system.
  -h, --help     Show this help message.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --apply)
      DO_APPLY=1
      shift
      ;;
    --status)
      DO_STATUS=1
      shift
      ;;
    --rollback)
      DO_ROLLBACK=1
      shift
      ;;
    --purge-kdump)
      DO_PURGE_KDUMP=1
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

if [[ "${DO_APPLY}" -eq 0 && "${DO_STATUS}" -eq 0 && "${DO_ROLLBACK}" -eq 0 && "${DO_PURGE_KDUMP}" -eq 0 ]]; then
  usage >&2
  exit 2
fi

if [[ "${DO_ROLLBACK}" -eq 1 && ( "${DO_APPLY}" -eq 1 || "${DO_PURGE_KDUMP}" -eq 1 ) ]]; then
  echo "error: --rollback cannot be combined with --apply or --purge-kdump" >&2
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
    echo "error: must run as root (use sudo, or pass --dry-run)" >&2
    exit 1
  fi
}

pkg_installed() {
  local pkg="$1"
  dpkg-query -W -f='${Status}' "${pkg}" 2>/dev/null | grep -qx 'install ok installed'
}

# Build declarative mapping list "<src>|<dst>|<mode>" from configs/system/
collect_system_mappings() {
  local f base
  shopt -s nullglob

  for f in "${SYSTEM_CFG_DIR}/sysctl.d"/*.conf; do
    base="$(basename -- "${f}")"
    printf '%s|/etc/sysctl.d/%s|0644\n' "${f}" "${base}"
  done

  for f in "${SYSTEM_CFG_DIR}/modules-load.d"/*.conf; do
    base="$(basename -- "${f}")"
    printf '%s|/etc/modules-load.d/%s|0644\n' "${f}" "${base}"
  done

  for f in "${SYSTEM_CFG_DIR}/modprobe.d"/*.conf; do
    base="$(basename -- "${f}")"
    printf '%s|/etc/modprobe.d/%s|0644\n' "${f}" "${base}"
  done

  for f in "${SYSTEM_CFG_DIR}/udev"/*.rules; do
    base="$(basename -- "${f}")"
    printf '%s|/etc/udev/rules.d/%s|0644\n' "${f}" "${base}"
  done

  if [[ -f "${SYSTEM_CFG_DIR}/systemd/zram-generator.conf" ]]; then
    printf '%s|/etc/systemd/zram-generator.conf|0644\n' "${SYSTEM_CFG_DIR}/systemd/zram-generator.conf"
  fi

  for f in "${SYSTEM_CFG_DIR}/systemd"/*.service; do
    base="$(basename -- "${f}")"
    printf '%s|/etc/systemd/system/%s|0644\n' "${f}" "${base}"
  done

  shopt -u nullglob
}

collect_script_mappings() {
  if [[ -f "${SCRIPTS_DIR}/gwm-xhci-irq-pin.sh" ]]; then
    printf '%s|/usr/local/bin/gwm-xhci-irq-pin|0755\n' "${SCRIPTS_DIR}/gwm-xhci-irq-pin.sh"
  fi
  if [[ -f "${SCRIPTS_DIR}/gwm-system-tune.sh" ]]; then
    printf '%s|/usr/local/bin/gwm-system-tune|0755\n' "${SCRIPTS_DIR}/gwm-system-tune.sh"
  fi
  if [[ -f "${SCRIPTS_DIR}/gwm-perf-helper.py" ]]; then
    printf '%s|/usr/local/bin/gwm-perf-helper|0755\n' "${SCRIPTS_DIR}/gwm-perf-helper.py"
  fi
}

install_file_idempotent() {
  local src="$1"
  local dst="$2"
  local mode="$3"

  if [[ ! -f "${src}" ]]; then
    echo "warn: source file missing: ${src}" >&2
    return 1
  fi

  if [[ -f "${dst}" ]] && cmp -s "${src}" "${dst}"; then
    if [[ "${DRY_RUN}" -eq 1 ]]; then
      printf '[dry-run] unchanged: %s\n' "${dst}"
    else
      printf '[ok] unchanged: %s\n' "${dst}"
    fi
    return 0
  fi

  if [[ "${DRY_RUN}" -eq 1 ]]; then
    printf '[dry-run] install -D -m %s %s %s\n' "${mode}" "${src}" "${dst}"
  else
    install -D -m "${mode}" "${src}" "${dst}"
    printf '[installed] %s -> %s\n' "${src}" "${dst}"
  fi
}

transform_fstab_noatime() {
  local src_fstab="$1"
  awk '
    /^[[:space:]]*#/ || /^[[:space:]]*$/ { print; next }
    {
      if (($2 == "/" || $2 == "/run/media/gal-borinc/Second") && $3 == "ext4") {
        n = split($4, opts, ",")
        has_noatime = 0
        replaced_relatime = 0
        out = ""
        for (i = 1; i <= n; i++) {
          if (opts[i] == "noatime") {
            has_noatime = 1
          } else if (opts[i] == "relatime") {
            opts[i] = "noatime"
            has_noatime = 1
            replaced_relatime = 1
          }
          out = (i == 1 ? opts[i] : out "," opts[i])
        }
        if (!has_noatime) {
          out = out ",noatime"
        }
        $4 = out
      }
      print
    }
  ' "${src_fstab}"
}

ensure_fstab_noatime() {
  local fstab="/etc/fstab"
  local tmp_fstab
  tmp_fstab="$(mktemp)"

  transform_fstab_noatime "${fstab}" > "${tmp_fstab}"

  if cmp -s "${fstab}" "${tmp_fstab}"; then
    rm -f "${tmp_fstab}"
    echo "[ok] /etc/fstab already has noatime on NVMe ext4 mounts"
    return 0
  fi

  local backup_path="/etc/fstab.gwm-tune.bak.$(date +%Y%m%d-%H%M%S)"
  if [[ "${DRY_RUN}" -eq 1 ]]; then
    echo "[dry-run] cp -a ${fstab} ${backup_path}"
    echo "[dry-run] update ${fstab} (diff):"
    diff -u "${fstab}" "${tmp_fstab}" || true
    for mp in "${NVME_MOUNTS[@]}"; do
      if mountpoint -q "${mp}" 2>/dev/null; then
        echo "[dry-run] mount -o remount,noatime ${mp}"
      fi
    done
    rm -f "${tmp_fstab}"
    return 0
  fi

  cp -a "${fstab}" "${backup_path}"
  install -m 0644 "${tmp_fstab}" "${fstab}"
  rm -f "${tmp_fstab}"
  echo "[updated] ${fstab} (backup saved to ${backup_path})"

  local mp
  for mp in "${NVME_MOUNTS[@]}"; do
    if mountpoint -q "${mp}" 2>/dev/null; then
      mount -o remount,noatime "${mp}"
      echo "[remounted] ${mp} with noatime"
    fi
  done
}

ensure_i2c_group() {
  local changed_user=0
  if getent group i2c >/dev/null 2>&1; then
    echo "[ok] group 'i2c' already exists"
  else
    run_cmd groupadd --system i2c
  fi

  if ! id -u "${TARGET_USER}" >/dev/null 2>&1; then
    echo "warn: target user '${TARGET_USER}' not found — skipping i2c group assignment" >&2
    return 0
  fi

  if id -nG "${TARGET_USER}" | tr ' ' '\n' | grep -qx 'i2c'; then
    echo "[ok] user '${TARGET_USER}' is already in group 'i2c'"
  else
    run_cmd usermod -aG i2c "${TARGET_USER}"
    changed_user=1
  fi

  if [[ "${changed_user}" -eq 1 ]]; then
    echo "[note] '${TARGET_USER}' added to group 'i2c' — re-login required for user sessions (Quickshell/ddcutil) to pick up the new group."
  fi
}

mask_thermald() {
  if ! systemctl list-unit-files thermald.service 2>/dev/null | grep -q '^thermald\.service'; then
    echo "[ok] thermald.service not installed"
    return 0
  fi

  local state
  state="$(systemctl is-enabled thermald.service 2>/dev/null || true)"
  if [[ "${state}" == "masked" ]]; then
    echo "[ok] thermald.service already masked"
    return 0
  fi

  if [[ "${DRY_RUN}" -eq 1 ]]; then
    echo "[dry-run] systemctl disable --now thermald.service"
    echo "[dry-run] systemctl mask thermald.service"
  else
    systemctl disable --now thermald.service 2>/dev/null || true
    systemctl mask thermald.service
    echo "[masked] thermald.service (Intel-only daemon disabled on AMD workstation)"
  fi
}

set_balanced_power_profile() {
  if ! command -v powerprofilesctl >/dev/null 2>&1; then
    echo "[skip] powerprofilesctl not found"
    return 0
  fi

  local cur
  cur="$(powerprofilesctl get 2>/dev/null || printf 'unknown')"
  if [[ "${cur}" == "balanced" ]]; then
    echo "[ok] power-profiles-daemon already set to 'balanced'"
  else
    run_cmd powerprofilesctl set balanced
  fi
}

check_recommended_packages() {
  local missing=()
  local pkg
  echo ""
  echo "=== Recommended APT Packages ==="
  for pkg in "${RECOMMENDED_PACKAGES[@]}"; do
    if pkg_installed "${pkg}"; then
      printf '  [installed] %s\n' "${pkg}"
    else
      printf '  [missing]   %s\n' "${pkg}"
      missing+=("${pkg}")
    fi
  done

  if [[ "${#missing[@]}" -gt 0 ]]; then
    echo ""
    echo "  Install missing packages with:"
    echo "    sudo apt update && sudo apt install -y ${missing[*]}"
  fi
}

kdump_present() {
  pkg_installed kdump-tools || [[ -f /etc/default/grub.d/kdump-tools.cfg ]]
}

print_kdump_hint() {
  if kdump_present || grep -q 'crashkernel=' /proc/cmdline 2>/dev/null; then
    echo ""
    echo "=== Crashkernel / kdump-tools Notice ==="
    if kdump_present; then
      echo "  kdump-tools is still installed, reserving 1.0 GiB RAM via crashkernel= in GRUB."
      echo "  To reclaim 1.0 GiB RAM on next boot, run:"
      echo "    sudo ${SCRIPTS_DIR}/gwm-system-tune.sh --purge-kdump"
      echo "  (Equivalent: sudo apt purge -y kdump-tools && sudo update-grub)"
    else
      echo "  kdump-tools is already purged, but current boot still has crashkernel= in /proc/cmdline (reboot to reclaim 1.0 GiB RAM)."
    fi
  fi
}

do_purge_kdump() {
  require_root
  echo "=== Purging kdump-tools & Reclaiming Crashkernel RAM ==="
  if ! kdump_present; then
    echo "[ok] kdump-tools is already removed and /etc/default/grub.d/kdump-tools.cfg is absent."
    return 0
  fi

  if systemctl list-unit-files kdump-tools.service 2>/dev/null | grep -q '^kdump-tools\.service'; then
    if [[ "${DRY_RUN}" -eq 1 ]]; then
      echo "[dry-run] systemctl disable --now kdump-tools.service"
    else
      systemctl disable --now kdump-tools.service 2>/dev/null || true
    fi
  fi

  if pkg_installed kdump-tools; then
    run_cmd env DEBIAN_FRONTEND=noninteractive apt-get purge -y kdump-tools
  fi

  if [[ -f /etc/default/grub.d/kdump-tools.cfg ]]; then
    run_cmd rm -f /etc/default/grub.d/kdump-tools.cfg
  fi

  run_cmd update-grub
  echo "[done] kdump-tools purged and GRUB regenerated. Reboot to reclaim 1.0 GiB RAM."
}

do_apply() {
  require_root
  echo "=== GWM Workstation System Tuning (--apply) ==="
  echo "Repo root:   ${REPO_ROOT}"
  echo "Target user: ${TARGET_USER}"
  echo ""

  echo "--- 1. Declarative /etc/ configs ---"
  local entry src dst mode
  local has_perf_service=0
  while IFS='|' read -r src dst mode; do
    [[ -n "${src}" ]] || continue
    install_file_idempotent "${src}" "${dst}" "${mode}"
    if [[ "${dst}" == "/etc/systemd/system/gwm-perf-helper.service" ]]; then
      has_perf_service=1
    fi
  done < <(collect_system_mappings)

  echo ""
  echo "--- 2. Helper executables in /usr/local/bin/ ---"
  while IFS='|' read -r src dst mode; do
    [[ -n "${src}" ]] || continue
    install_file_idempotent "${src}" "${dst}" "${mode}"
  done < <(collect_script_mappings)

  echo ""
  echo "--- 3. I2C group & user membership ---"
  ensure_i2c_group

  echo ""
  echo "--- 4. NVMe ext4 noatime in /etc/fstab ---"
  ensure_fstab_noatime

  echo ""
  echo "--- 5. Mask Intel-only thermald & set balanced power profile ---"
  mask_thermald
  set_balanced_power_profile

  echo ""
  echo "--- 6. Load kernel modules & reload sysctl / udev / systemd ---"
  run_cmd modprobe tcp_bbr
  run_cmd modprobe ntsync
  run_cmd modprobe nct6683
  run_cmd sysctl --system
  run_cmd udevadm control --reload-rules
  run_cmd udevadm trigger --action=change --subsystem-match=usb --subsystem-match=pci --subsystem-match=i2c-dev
  run_cmd systemctl daemon-reload
  run_cmd systemctl enable --now gwm-xhci-irq-affinity.service

  if [[ "${has_perf_service}" -eq 1 || -f /etc/systemd/system/gwm-perf-helper.service ]]; then
    if [[ "${DRY_RUN}" -eq 1 || -x /usr/local/bin/gwm-perf-helper ]]; then
      run_cmd systemctl enable --now gwm-perf-helper.service
    else
      echo "[skip] gwm-perf-helper.service installed, but /usr/local/bin/gwm-perf-helper is not present yet."
    fi
  else
    echo "[note] configs/system/systemd/gwm-perf-helper.service not present yet (owned by perf-daemon); re-run --apply once present to enable it."
  fi

  if pkg_installed systemd-zram-generator || [[ -x /usr/lib/systemd/system-generators/systemd-zram-generator ]]; then
    run_cmd systemctl daemon-reload
    run_cmd systemctl start systemd-zram-setup@zram0.service
  else
    echo "[note] /etc/systemd/zram-generator.conf staged; install systemd-zram-generator and re-run --apply (or reboot) to activate zram0."
  fi

  if [[ "${DO_PURGE_KDUMP}" -eq 1 ]]; then
    echo ""
    do_purge_kdump
  else
    print_kdump_hint
  fi

  check_recommended_packages
}

do_rollback() {
  require_root
  echo "=== GWM Workstation System Tuning (--rollback) ==="

  local svc
  for svc in gwm-xhci-irq-affinity.service gwm-perf-helper.service; do
    if systemctl list-unit-files "${svc}" 2>/dev/null | grep -q "^${svc}"; then
      if [[ "${DRY_RUN}" -eq 1 ]]; then
        echo "[dry-run] systemctl disable --now ${svc}"
      else
        systemctl disable --now "${svc}" 2>/dev/null || true
      fi
    fi
  done

  if systemctl is-active --quiet systemd-zram-setup@zram0.service 2>/dev/null; then
    run_cmd systemctl stop systemd-zram-setup@zram0.service
  fi

  local entry src dst mode
  while IFS='|' read -r src dst mode; do
    [[ -n "${dst}" ]] || continue
    if [[ -e "${dst}" ]]; then
      run_cmd rm -f "${dst}"
    fi
  done < <(collect_system_mappings)

  if [[ -e /etc/systemd/system/gwm-perf-helper.service ]]; then
    run_cmd rm -f /etc/systemd/system/gwm-perf-helper.service
  fi

  # Restore latest /etc/fstab backup if present
  local latest_bak=""
  shopt -s nullglob
  local baks=(/etc/fstab.gwm-tune.bak.*)
  shopt -u nullglob
  if [[ "${#baks[@]}" -gt 0 ]]; then
    latest_bak="$(printf '%s\n' "${baks[@]}" | sort | tail -n 1)"
    echo "Restoring /etc/fstab from ${latest_bak}"
    run_cmd cp -a "${latest_bak}" /etc/fstab
    local mp
    for mp in "${NVME_MOUNTS[@]}"; do
      if mountpoint -q "${mp}" 2>/dev/null; then
        run_cmd mount -o remount "${mp}"
      fi
    done
  else
    echo "[note] No /etc/fstab.gwm-tune.bak.* backup found — leaving /etc/fstab untouched."
  fi

  if systemctl is-enabled thermald.service 2>/dev/null | grep -qx 'masked'; then
    run_cmd systemctl unmask thermald.service
  fi

  run_cmd sysctl --system
  run_cmd udevadm control --reload-rules
  run_cmd udevadm trigger --action=change --subsystem-match=usb --subsystem-match=pci --subsystem-match=i2c-dev
  run_cmd systemctl daemon-reload

  echo ""
  echo "[done] Rollback complete. Note: '${TARGET_USER}' group membership in 'i2c' and any previously purged kdump-tools are not reverted automatically."
}

do_status() {
  echo "=== GWM Workstation System Tuning Status ==="
  echo "Repo root:   ${REPO_ROOT}"
  echo "Target user: ${TARGET_USER}"

  echo ""
  echo "=== 1. Declarative Config Files ==="
  local entry src dst mode state
  while IFS='|' read -r src dst mode; do
    [[ -n "${src}" ]] || continue
    if [[ ! -f "${dst}" ]]; then
      state="MISSING"
    elif cmp -s "${src}" "${dst}"; then
      state="SYNCED"
    else
      state="DRIFTED"
    fi
    printf '  %-10s %s\n' "[${state}]" "${dst}"
  done < <(collect_system_mappings)

  if [[ ! -f "${SYSTEM_CFG_DIR}/systemd/gwm-perf-helper.service" ]]; then
    printf '  %-10s %s\n' "[PENDING]" "/etc/systemd/system/gwm-perf-helper.service (awaiting perf-daemon)"
  fi

  echo ""
  echo "=== 2. Sysctl Parameters (live vs target) ==="
  local sysctl_pairs=(
    "vm.dirty_background_bytes=67108864"
    "vm.dirty_bytes=268435456"
    "vm.page-cluster=0"
    "vm.swappiness=15"
    "kernel.split_lock_mitigate=0"
    "net.core.default_qdisc=fq"
    "net.ipv4.tcp_congestion_control=bbr"
    "net.ipv4.tcp_slow_start_after_idle=0"
    "net.ipv4.tcp_mtu_probing=1"
    "net.ipv4.tcp_fastopen=3"
    "fs.inotify.max_user_watches=524288"
    "fs.inotify.max_user_instances=1024"
  )
  local pair key target cur mark
  for pair in "${sysctl_pairs[@]}"; do
    key="${pair%%=*}"
    target="${pair#*=}"
    cur="$(sysctl -n "${key}" 2>/dev/null || printf 'unavailable')"
    if [[ "${cur}" == "${target}" ]]; then
      mark="OK"
    else
      mark="DIFF"
    fi
    printf '  [%-4s] %-36s current=%-12s target=%s\n' "${mark}" "${key}" "${cur}" "${target}"
  done

  echo ""
  echo "=== 3. Kernel Modules ==="
  local mod
  for mod in ntsync nct6683 tcp_bbr; do
    if grep -q "^${mod} " /proc/modules 2>/dev/null; then
      printf '  [LOADED] %s\n' "${mod}"
    else
      printf '  [UNLOAD] %s\n' "${mod}"
    fi
  done
  if [[ -c /dev/ntsync ]]; then
    echo "  [OK]     /dev/ntsync present"
  else
    echo "  [ABSENT] /dev/ntsync"
  fi

  echo ""
  echo "=== 4. USB & PCI xHCI Power Control (target: on) ==="
  local d vid pid ctrl
  for d in /sys/bus/usb/devices/*; do
    [[ -f "${d}/idVendor" && -f "${d}/idProduct" ]] || continue
    vid="$(cat "${d}/idVendor")"
    pid="$(cat "${d}/idProduct")"
    case "${vid}:${pid}" in
      3434:d028|3434:1210|0db0:422d)
        ctrl="$(cat "${d}/power/control" 2>/dev/null || printf 'n/a')"
        printf '  USB %-10s (%s) power/control=%s\n' "${vid}:${pid}" "$(basename -- "${d}")" "${ctrl}"
        ;;
    esac
  done
  local bdf
  for bdf in 0000:0d:00.0 0000:10:00.3 0000:10:00.4 0000:11:00.0; do
    if [[ -d "/sys/bus/pci/devices/${bdf}" ]]; then
      ctrl="$(cat "/sys/bus/pci/devices/${bdf}/power/control" 2>/dev/null || printf 'n/a')"
      printf '  PCI %-12s power/control=%s\n' "${bdf}" "${ctrl}"
    fi
  done

  echo ""
  echo "=== 5. DDC/CI I2C Group & Permissions ==="
  if getent group i2c >/dev/null 2>&1; then
    echo "  group i2c: present"
  else
    echo "  group i2c: missing"
  fi
  if id -u "${TARGET_USER}" >/dev/null 2>&1 && id -nG "${TARGET_USER}" | tr ' ' '\n' | grep -qx 'i2c'; then
    echo "  user ${TARGET_USER}: in group i2c"
  else
    echo "  user ${TARGET_USER}: NOT in group i2c"
  fi
  if [[ -e /dev/i2c-0 ]]; then
    printf '  sample node: %s\n' "$(stat -c '%A %U:%G %n' /dev/i2c-0)"
  fi

  echo ""
  echo "=== 6. xHCI MSI IRQ Affinity ==="
  if [[ -x "${SCRIPTS_DIR}/gwm-xhci-irq-pin.sh" ]]; then
    "${SCRIPTS_DIR}/gwm-xhci-irq-pin.sh" --status | sed 's/^/  /'
  else
    echo "  (gwm-xhci-irq-pin.sh not executable)"
  fi

  echo ""
  echo "=== 7. NVMe ext4 noatime (/etc/fstab & live mounts) ==="
  local mp fstab_opts live_opts
  for mp in "${NVME_MOUNTS[@]}"; do
    fstab_opts="$(awk -v m="${mp}" '!/^[[:space:]]*#/ && $2 == m { print $4; exit }' /etc/fstab 2>/dev/null || printf 'not-found')"
    live_opts="$(findmnt -n -o OPTIONS --target "${mp}" 2>/dev/null || printf 'unmounted')"
    printf '  %-30s fstab=[%s] live_noatime=%s\n' \
      "${mp}" "${fstab_opts}" "$(grep -qw noatime <<< "${live_opts//,/ }" && printf 'yes' || printf 'no')"
  done

  echo ""
  echo "=== 8. Services, Power Profile & ZRAM ==="
  local unit_en unit_act
  unit_en="$(systemctl is-enabled thermald.service 2>/dev/null || true)"
  printf '  thermald.service:               %s\n' "${unit_en:-not-installed}"
  unit_en="$(systemctl is-enabled gwm-xhci-irq-affinity.service 2>/dev/null || true)"
  unit_act="$(systemctl is-active gwm-xhci-irq-affinity.service 2>/dev/null || true)"
  printf '  gwm-xhci-irq-affinity.service:  %s / %s\n' "${unit_en:-not-installed}" "${unit_act:-inactive}"
  unit_en="$(systemctl is-enabled gwm-perf-helper.service 2>/dev/null || true)"
  unit_act="$(systemctl is-active gwm-perf-helper.service 2>/dev/null || true)"
  printf '  gwm-perf-helper.service:        %s / %s\n' "${unit_en:-not-installed}" "${unit_act:-inactive}"
  if command -v powerprofilesctl >/dev/null 2>&1; then
    printf '  power-profiles-daemon:          %s\n' "$(powerprofilesctl get 2>/dev/null || printf 'unknown')"
  else
    echo "  power-profiles-daemon:          not installed"
  fi
  if [[ -b /dev/zram0 ]]; then
    echo "  zram0:                          active"
  else
    echo "  zram0:                          inactive"
  fi

  print_kdump_hint
  check_recommended_packages
}

if [[ "${DO_STATUS}" -eq 1 ]]; then
  do_status
  exit 0
fi

if [[ "${DO_ROLLBACK}" -eq 1 ]]; then
  do_rollback
  exit 0
fi

if [[ "${DO_APPLY}" -eq 1 ]]; then
  do_apply
  exit 0
fi

if [[ "${DO_PURGE_KDUMP}" -eq 1 ]]; then
  do_purge_kdump
  exit 0
fi
