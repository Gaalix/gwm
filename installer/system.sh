#!/usr/bin/env bash
# shellcheck shell=bash
# System tuning & systemd units: sysctl, modules-load, modprobe, NVIDIA VRAM
# profile, udev, zram, RTL8125 EEE-off, kernel cmdline drop-in, groups, NVMe
# ext4 noatime, and system/user unit deployment.

KERNEL_CMDLINE_FALLBACK="amd_pstate=active preempt=full transparent_hugepage=madvise zswap.enabled=0 nvme_core.default_ps_max_latency_us=0 pcie_aspm.policy=performance usbcore.autosuspend=-1 irqaffinity=6-11,18-23"
SYSTEM_INITRAMFS_DIRTY=0

system_service_enable() {
  local unit="$1"
  log "enabling system unit ${unit}"
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] systemctl enable ${unit}"
  elif command -v systemctl >/dev/null 2>&1; then
    if ! systemctl enable "${unit}" >/dev/null 2>&1; then
      warn "systemctl enable ${unit} failed"
    fi
  else
    warn "systemctl not found; cannot enable ${unit}"
  fi
  ledger_add_system_unit "${unit}"
}

system_deploy_dir_files() {
  local src_dir="$1" dst_dir="$2" pattern="$3" mode="${4:-0644}"
  [[ -d "${src_dir}" ]] || return 0
  local f
  while IFS= read -r -d '' f; do
    deploy_file_copy "${f}" "${dst_dir}/$(basename -- "${f}")" "${mode}" "root" "root"
  done < <(find "${src_dir}" -maxdepth 1 -type f -name "${pattern}" -print0 | sort -z)
}

system_deploy_modprobe_files() {
  local src_dir="$1" dst_dir="/etc/modprobe.d"
  [[ -d "${src_dir}" ]] || return 0
  local f base dst
  while IFS= read -r -d '' f; do
    base="$(basename -- "${f}")"
    dst="${dst_dir}/${base}"
    if [[ "${DRY_RUN:-0}" -eq 1 ]] || [[ ! -f "${dst}" ]] || ! cmp -s -- "${f}" "${dst}"; then
      SYSTEM_INITRAMFS_DIRTY=1
    fi
    deploy_file_copy "${f}" "${dst}" 0644 "root" "root"
  done < <(find "${src_dir}" -maxdepth 1 -type f -name '*.conf' -print0 | sort -z)
}

system_deploy_system_files() {
  local root="${DEPLOY_ROOT}/system"
  [[ -d "${root}" ]] || { warn "missing staged system config directory: ${root}"; return 0; }

  system_deploy_dir_files "${root}/sysctl.d"       "/etc/sysctl.d"       '*.conf' 0644
  system_deploy_dir_files "${root}/modules-load.d" "/etc/modules-load.d" '*.conf' 0644
  system_deploy_modprobe_files "${root}/modprobe.d"
  system_deploy_dir_files "${root}/udev"           "/etc/udev/rules.d"   '*.rules' 0644
  system_deploy_dir_files "${root}/nvidia"         "/etc/nvidia/nvidia-application-profiles-rc.d" '*.json' 0644

  if [[ -f "${root}/systemd/zram-generator.conf" ]]; then
    deploy_file_copy "${root}/systemd/zram-generator.conf" "/etc/systemd/zram-generator.conf" 0644 root root
  fi

  # System-wide user manager drop-ins (e.g. DefaultLimitNOFILE).
  if [[ -d "${root}/systemd/user.conf.d" ]]; then
    local uconf ubase
    while IFS= read -r -d '' uconf; do
      ubase="$(basename -- "${uconf}")"
      deploy_file_copy "${uconf}" "/etc/systemd/user.conf.d/${ubase}" 0644 root root
    done < <(find "${root}/systemd/user.conf.d" -maxdepth 1 -type f -name '*.conf' -print0 | sort -z)
  fi

  # System systemd units & drop-ins (recursive, preserving subdirectories).
  if [[ -d "${root}/systemd/system" ]]; then
    local src rel
    while IFS= read -r -d '' src; do
      rel="${src#"${root}/systemd/system/"}"
      deploy_file_copy "${src}" "/etc/systemd/system/${rel}" 0644 root root
    done < <(find "${root}/systemd/system" -type f -print0 | sort -z)
  fi

  # Extra network units (e.g. 99-gwm-rtl8125-no-eee.service).
  if [[ -d "${root}/network" ]]; then
    local nsrc nrel
    while IFS= read -r -d '' nsrc; do
      nrel="$(basename -- "${nsrc}")"
      deploy_file_copy "${nsrc}" "/etc/systemd/system/${nrel}" 0644 root root
    done < <(find "${root}/network" -maxdepth 1 -type f \( -name '*.service' -o -name '*.timer' \) -print0 | sort -z)
  fi

  # Optional grub.d drop-ins shipped in config/system/grub.d.
  if [[ -d "${root}/grub.d" ]]; then
    system_deploy_dir_files "${root}/grub.d" "/etc/default/grub.d" '*.cfg' 0644
  fi
}

# Per-user unit files are symlinked through /usr/local/share/gwm/current so
# --sync flips all of them atomically.
system_deploy_user_units() {
  local src_root="${DEPLOY_ROOT}/system/systemd/user"
  [[ -d "${src_root}" ]] || return 0
  ensure_dir_user "${TARGET_HOME}/.config"
  ensure_dir_user "${TARGET_HOME}/.config/systemd"
  ensure_dir_user "${TARGET_HOME}/.config/systemd/user"

  local d rel
  # Ensure source directory hierarchy exists with user ownership.
  while IFS= read -r -d '' d; do
    rel="${d#"${src_root}/"}"
    ensure_dir_user "${TARGET_HOME}/.config/systemd/user/${rel}"
  done < <(find "${src_root}" -mindepth 1 -type d -print0 | sort -z)

  local src f relf
  while IFS= read -r -d '' src; do
    relf="${src#"${src_root}/"}"
    deploy_file_link "system/systemd/user/${relf}" \
      "${TARGET_HOME}/.config/systemd/user/${relf}" \
      "${TARGET_USER}" "${TARGET_GROUP}"
  done < <(find "${src_root}" -type f -print0 | sort -z)

  if [[ "${DRY_RUN:-0}" -ne 1 ]]; then
    # Keep the nested directories we just created owned by the desktop user.
    while IFS= read -r -d '' d; do
      chown "${TARGET_USER}:${TARGET_GROUP}" "${d}" 2>/dev/null || true
    done < <(find "${TARGET_HOME}/.config/systemd/user" -mindepth 1 -type d -print0)
  fi
}

system_kernel_cmdline_flags() {
  local flags_file="${DEPLOY_ROOT}/system/kernel/cmdline-flags.txt"
  local flags=""
  if [[ -f "${flags_file}" ]]; then
    flags="$(tr '\n' ' ' < "${flags_file}" | sed -e 's/#.*//' -e 's/[[:space:]]\+/ /g' -e 's/^ //' -e 's/ $//')"
  fi
  if [[ -z "${flags}" ]]; then
    flags="${KERNEL_CMDLINE_FALLBACK}"
  fi
  printf '%s' "${flags}"
}

system_configure_grub_cmdline() {
  local flags="$1"
  local grub_like=0
  if [[ -f /etc/default/grub || -f /boot/grub/grub.cfg ]]; then
    grub_like=1
  elif [[ ! -f /etc/default/limine && ! -f /boot/limine.conf ]] \
    && { command -v update-grub >/dev/null 2>&1 || command -v grub-mkconfig >/dev/null 2>&1; }; then
    grub_like=1
  fi
  [[ "${grub_like}" -eq 1 ]] || return 1

  local dropin="/etc/default/grub.d/99-gwm-kernel.cfg"
  log "writing GRUB kernel cmdline drop-in: ${dropin}"
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] write ${dropin} with GRUB_CMDLINE_LINUX_DEFAULT += ${flags}"
  else
    mkdir -p -- /etc/default/grub.d
    {
      printf '# Managed by GWM installer — Ryzen 7900X + zram kernel flags\n'
      printf 'GRUB_CMDLINE_LINUX_DEFAULT="$GRUB_CMDLINE_LINUX_DEFAULT %s"\n' "${flags}"
    } | write_stdin_file "${dropin}" 0644 root root
  fi

  # Some distros (notably Arch) do not source /etc/default/grub.d/*.cfg in
  # /etc/default/grub; append an idempotent source loop when it is missing.
  if [[ -f /etc/default/grub ]] && ! grep -q '/etc/default/grub.d' /etc/default/grub 2>/dev/null; then
    if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
      log "[dry-run] append /etc/default/grub.d source loop to /etc/default/grub"
    else
      backup_file /etc/default/grub
      local tmp
      tmp="$(mktemp "${TMPDIR:-/tmp}/gwm-grub.XXXXXX")"
      cp -- /etc/default/grub "${tmp}"
      cat >> "${tmp}" <<'EOF'

# BEGIN GWM GRUB.D DROP-IN SOURCE
for _gwm_cfg in /etc/default/grub.d/*.cfg; do [ -r "$_gwm_cfg" ] && . "$_gwm_cfg"; done
# END GWM GRUB.D DROP-IN SOURCE
EOF
      install -m 0644 -o root -g root -- "${tmp}" /etc/default/grub
      rm -f -- "${tmp}"
    fi
  fi

  if command -v update-grub >/dev/null 2>&1; then
    run_cmd update-grub || warn "update-grub failed; regenerate your GRUB config manually"
  elif command -v grub-mkconfig >/dev/null 2>&1; then
    run_cmd grub-mkconfig -o /boot/grub/grub.cfg || warn "grub-mkconfig failed; regenerate your GRUB config manually"
  fi
  return 0
}

system_configure_limine_cmdline() {
  local flags="$1"
  local limine_like=0
  if [[ -f /etc/default/limine || -f /boot/limine.conf ]] \
    || command -v limine-update >/dev/null 2>&1 \
    || command -v limine-mkinitcpio >/dev/null 2>&1; then
    limine_like=1
  fi
  [[ "${limine_like}" -eq 1 ]] || return 1

  local limine_default="/etc/default/limine"
  local begin="# BEGIN GWM LIMINE KERNEL FLAGS"
  local end="# END GWM LIMINE KERNEL FLAGS"
  if [[ -f "${limine_default}" ]]; then
    log "updating Limine kernel cmdline block in ${limine_default}"
    if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
      log "[dry-run] update ${limine_default} with KERNEL_CMDLINE += ${flags}"
    else
      backup_file "${limine_default}"
      local tmp
      tmp="$(mktemp "/etc/default/.gwm-limine.XXXXXX")" || die "cannot create temporary Limine config in /etc/default"
      if ! awk -v b="${begin}" -v e="${end}" '
        $0 == b { skip = 1; next }
        $0 == e { skip = 0; next }
        !skip { print }
      ' "${limine_default}" > "${tmp}"; then
        rm -f -- "${tmp}"
        die "failed to parse ${limine_default}"
      fi
      {
        printf '\n%s\n' "${begin}"
        printf 'for _gwm_limine_key in "${!KERNEL_CMDLINE[@]}"; do\n'
        printf '  for _gwm_limine_token in %s; do\n' "${flags}"
        printf '    case " ${KERNEL_CMDLINE[$_gwm_limine_key]} " in\n'
        printf '      *" ${_gwm_limine_token} "*) ;;\n'
        printf '      *) KERNEL_CMDLINE[$_gwm_limine_key]+=" ${_gwm_limine_token}" ;;\n'
        printf '    esac\n'
        printf '  done\n'
        printf 'done\n'
        printf 'unset _gwm_limine_key _gwm_limine_token\n'
        printf '%s\n' "${end}"
      } >> "${tmp}"
      chmod 0644 -- "${tmp}"
      chown root:root -- "${tmp}"
      if ! mv -Tf -- "${tmp}" "${limine_default}"; then
        rm -f -- "${tmp}"
        die "failed to update ${limine_default}"
      fi
    fi
  else
    warn "Limine detected without /etc/default/limine; add these flags to /boot/limine.conf manually:"
    printf '    %s\n' "${flags}"
  fi

  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] regenerate Limine config (limine-update or limine-mkinitcpio)"
  elif command -v limine-update >/dev/null 2>&1; then
    run_cmd limine-update || warn "limine-update failed; regenerate Limine config manually"
  elif command -v limine-mkinitcpio >/dev/null 2>&1; then
    run_cmd limine-mkinitcpio || warn "limine-mkinitcpio failed; regenerate Limine config manually"
  else
    warn "Limine detected but neither limine-update nor limine-mkinitcpio is installed; regenerate Limine config manually"
  fi
  return 0
}

system_configure_systemd_boot_cmdline() {
  local flags="$1"
  local detected=0
  if [[ -f /etc/kernel/cmdline || -d /boot/loader/entries ]]; then
    detected=1
  elif command -v bootctl >/dev/null 2>&1 \
    && [[ -d /boot/loader || -d /efi/loader || -d /boot/EFI/systemd ]]; then
    detected=1
  fi
  [[ "${detected}" -eq 1 ]] || return 1

  local cmdline_file="/etc/kernel/cmdline"
  local current="" merged="" token
  if [[ -f "${cmdline_file}" ]]; then
    current="$(tr '\n' ' ' < "${cmdline_file}" | sed -e 's/[[:space:]]\+/ /g' -e 's/^ //' -e 's/ $//')"
  fi
  merged="${current}"
  for token in ${flags}; do
    case " ${merged} " in
      *" ${token} "*) ;;
      *) merged="${merged:+${merged} }${token}" ;;
    esac
  done
  if [[ -f "${cmdline_file}" && "${merged}" == "${current}" ]]; then
    log "systemd-boot ${cmdline_file} already contains GWM kernel flags"
  else
    log "writing systemd-boot kernel cmdline: ${cmdline_file}"
    if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
      log "[dry-run] write ${cmdline_file}: ${merged}"
    else
      printf '%s\n' "${merged}" | write_stdin_file "${cmdline_file}" 0644 root root
    fi
  fi
  return 0
}

system_configure_kernel_cmdline() {
  local flags
  flags="$(system_kernel_cmdline_flags)"
  local configured=0
  if system_configure_grub_cmdline "${flags}"; then configured=1; fi
  if system_configure_limine_cmdline "${flags}"; then configured=1; fi
  if system_configure_systemd_boot_cmdline "${flags}"; then configured=1; fi
  if [[ "${configured}" -eq 0 ]]; then
    warn "No GRUB, Limine, or systemd-boot configuration detected; add these kernel flags manually to your bootloader:"
    printf '    %s\n' "${flags}"
  fi
}

system_configure_groups() {
  local grp desc
  for grp in i2c plugdev; do
    desc="DDC/CI brightness"
    [[ "${grp}" == "plugdev" ]] && desc="OpenRazer (Razer Viper V3 Pro)"
    if ! getent group "${grp}" >/dev/null 2>&1; then
      log "creating ${grp} group"
      run_cmd groupadd --system "${grp}"
    fi
    if id -nG "${TARGET_USER}" 2>/dev/null | tr ' ' '\n' | grep -qx "${grp}"; then
      log "user ${TARGET_USER} is already in group ${grp}"
    else
      log "adding ${TARGET_USER} to group ${grp} (${desc})"
      run_cmd usermod -aG "${grp}" "${TARGET_USER}"
      ledger_add_group "${TARGET_USER}:${grp}"
    fi
  done
}

system_device_is_nvme() {
  local src="$1" real dev parent depth=0
  [[ "${src}" == *nvme* ]] && return 0
  if [[ -e "${src}" ]]; then
    real="$(readlink -f -- "${src}" 2>/dev/null || printf '%s' "${src}")"
    [[ "${real}" == *nvme* ]] && return 0
  fi
  command -v lsblk >/dev/null 2>&1 || return 1
  dev="${src}"
  while (( depth < 8 )); do
    if lsblk -rno NAME -- "${dev}" 2>/dev/null | grep -qE '(^|/)nvme[0-9]+n[0-9]+'; then
      return 0
    fi
    parent="$(lsblk -no PKNAME -- "${dev}" 2>/dev/null | head -n1 | tr -d '[:space:]')"
    [[ -n "${parent}" ]] || break
    [[ "${parent}" == *nvme* ]] && return 0
    if [[ "${parent}" == /* ]]; then
      dev="${parent}"
    else
      dev="/dev/${parent}"
    fi
    depth=$((depth + 1))
  done
  return 1
}

# Add noatime to NVMe ext4 mounts dynamically via findmnt; edits fstab and
# remounts only mounts that lack noatime.
system_configure_noatime() {
  if ! command -v findmnt >/dev/null 2>&1; then
    warn "findmnt not found; skipping NVMe ext4 noatime tuning"
    return 0
  fi
  [[ -f /etc/fstab ]] || { warn "/etc/fstab not found; skipping noatime tuning"; return 0; }

  local work tmp2 changed=0
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    work="$(mktemp "${TMPDIR:-/tmp}/gwm-fstab.XXXXXX")"
  else
    work="$(mktemp "/etc/.gwm-fstab.XXXXXX")" || die "cannot create temporary fstab in /etc"
  fi
  cp -- /etc/fstab "${work}"
  local -a remount_targets=()
  local src tgt fstype uuid partuuid current_opts spec specs_pat

  while read -r src tgt fstype uuid partuuid; do
    [[ "${fstype}" == "ext4" ]] || continue
    system_device_is_nvme "${src}" || continue
    [[ -n "${tgt}" ]] || continue
    [[ "${uuid}" == "-" ]] && uuid=""
    [[ "${partuuid}" == "-" ]] && partuuid=""

    # Build awk match conditions for this mount.
    tmp2="$(mktemp "${TMPDIR:-/tmp}/gwm-fstab2.XXXXXX")"
    awk -v OFS=$'\t' -v src="${src}" -v uuid="${uuid}" -v partuuid="${partuuid}" '
      function add_noatime(opts,    n, a, i, out, found) {
        n = split(opts, a, ",")
        found = 0
        for (i = 1; i <= n; i++) if (a[i] == "noatime") found = 1
        if (found) return opts
        if (opts == "") return "noatime"
        return opts ",noatime"
      }
      /^[[:space:]]*#/ || /^[[:space:]]*$/ { print; next }
      NF < 4 { print; next }
      {
        if (($1 == src || (uuid != "" && $1 == "UUID=" uuid) || (partuuid != "" && $1 == "PARTUUID=" partuuid)) && $3 == "ext4") {
          $4 = add_noatime($4)
        }
        print
      }
    ' "${work}" > "${tmp2}" || { rm -f -- "${tmp2}"; continue; }
    if ! cmp -s "${work}" "${tmp2}"; then
      changed=1
      mv -f -- "${tmp2}" "${work}"
    else
      rm -f -- "${tmp2}"
    fi

    current_opts="$(findmnt -rn -o OPTIONS --target "${tgt}" 2>/dev/null | head -n1 || true)"
    if [[ ",${current_opts}," != *,noatime,* ]]; then
      remount_targets+=("${tgt}")
    fi
  done < <(findmnt -rn -t ext4 -o SOURCE,TARGET,FSTYPE,UUID,PARTUUID 2>/dev/null || true)

  if [[ "${changed}" -eq 1 ]]; then
    log "updating /etc/fstab: adding noatime to NVMe ext4 mounts"
    if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
      log "[dry-run] atomically replace /etc/fstab with ${work}"
    else
      backup_file /etc/fstab
      chmod 0644 -- "${work}"
      chown root:root -- "${work}" 2>/dev/null || true
      if ! mv -Tf -- "${work}" /etc/fstab; then
        rm -f -- "${work}"
        die "failed to atomically update /etc/fstab"
      fi
    fi
  else
    log "no NVMe ext4 fstab changes needed for noatime"
  fi
  rm -f -- "${work}"

  local t
  for t in "${remount_targets[@]}"; do
    log "remounting ${t} with noatime"
    if ! run_cmd mount -o remount,noatime "${t}"; then
      warn "failed to remount ${t} with noatime; it will apply on next boot"
    fi
  done
}

system_reload_daemons() {
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] systemctl daemon-reload"
    log "[dry-run] sysctl --system"
    log "[dry-run] udevadm control --reload-rules && udevadm trigger"
    return 0
  fi
  if command -v systemctl >/dev/null 2>&1 && [[ -d /run/systemd/system ]]; then
    systemctl daemon-reload || warn "systemctl daemon-reload failed"
  fi
  if command -v sysctl >/dev/null 2>&1; then
    sysctl --system >/dev/null 2>&1 || warn "sysctl --system reported errors"
  fi
  if command -v udevadm >/dev/null 2>&1; then
    udevadm control --reload-rules 2>/dev/null || true
    udevadm trigger 2>/dev/null || true
  fi
}

system_rebuild_initramfs() {
  if [[ "${SYSTEM_INITRAMFS_DIRTY:-0}" -ne 1 ]]; then
    log "modprobe.d unchanged; skipping initramfs rebuild"
    return 0
  fi
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] rebuild initramfs after modprobe.d changes (mkinitcpio -P / limine-mkinitcpio / update-initramfs -u -k all)"
    return 0
  fi
  log "modprobe.d changed; rebuilding initramfs"
  if [[ -f /etc/default/limine || -f /boot/limine.conf ]] && command -v limine-mkinitcpio >/dev/null 2>&1; then
    run_cmd limine-mkinitcpio || warn "limine-mkinitcpio failed; rebuild initramfs manually"
  elif command -v mkinitcpio >/dev/null 2>&1; then
    run_cmd mkinitcpio -P || warn "mkinitcpio -P failed; rebuild initramfs manually"
  elif command -v limine-mkinitcpio >/dev/null 2>&1; then
    run_cmd limine-mkinitcpio || warn "limine-mkinitcpio failed; rebuild initramfs manually"
  elif command -v update-initramfs >/dev/null 2>&1; then
    run_cmd update-initramfs -u -k all || warn "update-initramfs -u -k all failed; rebuild initramfs manually"
  else
    warn "no initramfs generator found (mkinitcpio/limine-mkinitcpio/update-initramfs); rebuild manually"
  fi
}

system_disable_irqbalance() {
  local present=0 cand
  if command -v systemctl >/dev/null 2>&1; then
    if systemctl list-unit-files irqbalance.service 2>/dev/null | grep -q '^irqbalance\.service'; then
      present=1
    fi
  fi
  if [[ "${present}" -eq 0 ]]; then
    for cand in /etc/systemd/system/irqbalance.service /usr/lib/systemd/system/irqbalance.service /lib/systemd/system/irqbalance.service; do
      if [[ -e "${cand}" || -L "${cand}" ]]; then
        present=1
        break
      fi
    done
  fi
  [[ "${present}" -eq 1 ]] || return 0

  log "disabling and masking irqbalance.service (it conflicts with GWM xHCI IRQ pinning)"
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] systemctl disable --now irqbalance.service && systemctl mask irqbalance.service"
    ledger_add_system_unit "irqbalance.service"
    return 0
  fi
  local mask_link="/etc/systemd/system/irqbalance.service"
  backup_file "${mask_link}"
  if command -v systemctl >/dev/null 2>&1; then
    systemctl disable --now irqbalance.service >/dev/null 2>&1 \
      || systemctl disable irqbalance.service >/dev/null 2>&1 || true
    if ! systemctl mask irqbalance.service >/dev/null 2>&1; then
      install -d -m 0755 /etc/systemd/system
      ln -sfn /dev/null "${mask_link}" || warn "failed to mask irqbalance.service"
    fi
  else
    install -d -m 0755 /etc/systemd/system
    ln -sfn /dev/null "${mask_link}" || warn "failed to mask irqbalance.service"
  fi
  ledger_add_system_unit "irqbalance.service"
}

system_enable_fstrim_timer() {
  local present=0 cand
  for cand in /etc/systemd/system/fstrim.timer /usr/lib/systemd/system/fstrim.timer /lib/systemd/system/fstrim.timer; do
    if [[ -f "${cand}" ]]; then
      present=1
      break
    fi
  done
  if [[ "${present}" -eq 1 ]]; then
    system_service_enable fstrim.timer
  else
    warn "fstrim.timer unit not found; skipping periodic TRIM enable"
  fi
}

system_enable_optional_unit() {
  local unit="$1" present=0 cand
  for cand in "/etc/systemd/system/${unit}" "/usr/lib/systemd/system/${unit}" "/lib/systemd/system/${unit}"; do
    if [[ -f "${cand}" ]]; then
      present=1
      break
    fi
  done
  if [[ "${present}" -eq 1 ]]; then
    system_service_enable "${unit}"
  fi
}

system_enable_nvidia_persistenced() {
  system_enable_optional_unit nvidia-persistenced.service
}

system_apply() {
  section "System tuning & systemd units"
  SYSTEM_INITRAMFS_DIRTY=0
  system_deploy_system_files
  system_deploy_user_units
  system_configure_kernel_cmdline
  system_rebuild_initramfs
  system_configure_groups
  system_configure_noatime
  system_reload_daemons

  system_enable_nvidia_persistenced
  system_enable_optional_unit NetworkManager.service
  system_enable_optional_unit bluetooth.service
  system_service_enable gwm-perfd.service
  system_service_enable gwm-xhci-irq-pin.service
  system_disable_irqbalance
  system_enable_fstrim_timer
  if [[ -f "${DEPLOY_ROOT}/system/network/99-gwm-rtl8125-no-eee.service" || -f /etc/systemd/system/99-gwm-rtl8125-no-eee.service ]]; then
    system_service_enable 99-gwm-rtl8125-no-eee.service
  fi

  if [[ "${DRY_RUN:-0}" -ne 1 && -d /run/systemd/system ]]; then
    # Best-effort live activation; boot-time enable above is the durable part.
    [[ -x /usr/local/bin/gwm-perfd ]] && (systemctl restart gwm-perfd.service >/dev/null 2>&1 || true)
    [[ -x /usr/local/bin/gwm-perfd ]] && (systemctl start gwm-xhci-irq-pin.service >/dev/null 2>&1 || true)
    systemctl start 99-gwm-rtl8125-no-eee.service >/dev/null 2>&1 || true
  fi
}
