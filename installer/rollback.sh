#!/usr/bin/env bash
# shellcheck shell=bash
# Clean rollback driven exclusively by /var/lib/gwm/install-ledger.json.
# Never hardcodes a display manager: restores whatever was recorded before GWM.

ROLLBACK_PAM_FILE="/etc/pam.d/greetd"
ROLLBACK_PAM_BEGIN="# BEGIN GWM GNOME-KEYRING"
ROLLBACK_PAM_END="# END GWM GNOME-KEYRING"
ROLLBACK_BOOTLOADER_CHANGED=0

rollback_mark_bootloader_path() {
  local path="$1"
  case "${path}" in
    /etc/default/grub|/etc/default/grub.d/*|/etc/default/limine|/boot/limine*|/boot/grub/*|/boot/loader/*|/etc/kernel/cmdline)
      ROLLBACK_BOOTLOADER_CHANGED=1
      ;;
  esac
}

rollback_strip_pam_block() {
  local file="$1"
  awk -v b="${ROLLBACK_PAM_BEGIN}" -v e="${ROLLBACK_PAM_END}" '
    $0 == b { skip = 1; next }
    $0 == e { skip = 0; next }
    !skip { print }
  ' "${file}"
}

rollback_disable_system_unit() {
  local unit="$1"
  [[ -n "${unit}" ]] || return 0
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] systemctl disable --now ${unit}"
    return 0
  fi
  if ! command -v systemctl >/dev/null 2>&1; then return 0; fi
  if [[ -d /run/systemd/system ]]; then
    systemctl disable --now "${unit}" >/dev/null 2>&1 || systemctl disable "${unit}" >/dev/null 2>&1 || true
  else
    systemctl disable "${unit}" >/dev/null 2>&1 || true
  fi
}

rollback_disable_user_unit() {
  local unit="$1"
  [[ -n "${unit}" ]] || return 0
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] systemctl --user disable --now ${unit} (${TARGET_USER})"
    log "[dry-run] remove ${TARGET_HOME}/.config/systemd/user/*.wants/${unit}"
    return 0
  fi
  if [[ -S "/run/user/${TARGET_UID}/bus" ]]; then
    run_as_user systemctl --user disable --now "${unit}" >/dev/null 2>&1 || true
  fi
  local f
  while IFS= read -r -d '' f; do
    rm -f -- "${f}"
  done < <(find "${TARGET_HOME}/.config/systemd/user" -maxdepth 2 -type l -name "${unit}" -path '*/.wants/*' -print0 2>/dev/null || true)
}

rollback_restore_files() {
  local rec path existed backup mode
  if [[ "${#LEDGER_FILES[@]}" -eq 0 ]]; then
    log "ledger has no backed-up files"
    return 0
  fi
  for rec in "${LEDGER_FILES[@]}"; do
    IFS=$'\t' read -r path existed backup mode <<< "${rec}"
    [[ -n "${path}" ]] || continue
    if [[ "${existed}" == "1" ]]; then
      if [[ ! -e "${backup}" && ! -L "${backup}" ]]; then
        warn "backup missing for ${path}: ${backup} (skipping restore)"
        continue
      fi
      rollback_mark_bootloader_path "${path}"
      if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
        log "[dry-run] restore ${backup} -> ${path}"
      else
        local parent base tmp old
        parent="$(dirname -- "${path}")"
        base="$(basename -- "${path}")"
        mkdir -p -- "${parent}"
        tmp="${parent}/.${base}.gwm-rb-new.$$"
        rm -rf -- "${tmp}"
        if cp -a -- "${backup}" "${tmp}"; then
          if [[ -d "${path}" && ! -L "${path}" ]]; then
            # rename(2) cannot atomically replace a non-empty directory; move
            # the old tree aside first and restore it if the swap fails.
            old="${parent}/.${base}.gwm-rb-old.$$"
            rm -rf -- "${old}"
            if mv -Tf -- "${path}" "${old}" && mv -Tf -- "${tmp}" "${path}"; then
              rm -rf -- "${old}"
              log "restored ${path}"
            else
              if [[ -e "${old}" && ! -e "${path}" ]]; then
                mv -Tf -- "${old}" "${path}" || true
              fi
              rm -rf -- "${tmp}"
              warn "failed to restore ${path} from ${backup}"
            fi
          elif mv -Tf -- "${tmp}" "${path}"; then
            log "restored ${path}"
          else
            rm -rf -- "${tmp}"
            warn "failed to restore ${path} from ${backup}"
          fi
        else
          rm -rf -- "${tmp}"
          warn "failed to restore ${path} from ${backup}"
        fi
      fi
    else
      rollback_mark_bootloader_path "${path}"
      if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
        log "[dry-run] remove created path ${path}"
      elif [[ -e "${path}" || -L "${path}" ]]; then
        rm -rf -- "${path}"
        log "removed created ${path}"
      fi
    fi
  done
}

rollback_remove_created_paths() {
  local path
  for path in "${LEDGER_CREATED_PATHS[@]}"; do
    [[ -n "${path}" ]] || continue
    rollback_mark_bootloader_path "${path}"
    if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
      log "[dry-run] remove created path ${path}"
    elif [[ -e "${path}" || -L "${path}" ]]; then
      rm -rf -- "${path}"
    fi
  done
}

rollback_remove_groups() {
  local ug user group
  for ug in "${LEDGER_ADDED_GROUPS[@]}"; do
    user="${ug%%:*}"
    group="${ug#*:}"
    [[ -n "${user}" && -n "${group}" && "${user}" != "${ug}" ]] || continue
    if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
      log "[dry-run] remove ${user} from group ${group}"
    elif command -v gpasswd >/dev/null 2>&1; then
      gpasswd -d "${user}" "${group}" >/dev/null 2>&1 || true
    fi
  done
}

rollback_restore_current_release() {
  local prev preexisting rel_root_preexisting
  prev="$(ledger_scalar_get previous_current "")"
  preexisting="$(ledger_scalar_get current_preexisted "unknown")"
  rel_root_preexisting="$(ledger_scalar_get releases_root_preexisted "unknown")"

  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    if [[ "${preexisting}" == "1" && -n "${prev}" ]]; then
      log "[dry-run] restore ${CURRENT_LINK} -> ${prev}"
    elif [[ "${preexisting}" == "0" ]]; then
      log "[dry-run] remove ${CURRENT_LINK}"
    elif [[ "${preexisting}" == "unknown" ]]; then
      log "[dry-run] keep ${CURRENT_LINK} (current_preexisted not recorded)"
    fi
    if [[ "${rel_root_preexisting}" == "0" ]]; then
      log "[dry-run] remove ${RELEASES_ROOT}"
    elif [[ "${rel_root_preexisting}" == "unknown" ]]; then
      log "[dry-run] keep ${RELEASES_ROOT} (releases_root_preexisted not recorded)"
    fi
    return 0
  fi

  if [[ "${preexisting}" == "1" && -n "${prev}" ]]; then
    mkdir -p -- "$(dirname "${CURRENT_LINK}")"
    ln -sfn -- "${prev}" "${CURRENT_LINK}"
    log "restored ${CURRENT_LINK} -> ${prev}"
  elif [[ "${preexisting}" == "0" ]]; then
    if [[ -L "${CURRENT_LINK}" || -e "${CURRENT_LINK}" ]]; then
      rm -rf -- "${CURRENT_LINK}"
      log "removed ${CURRENT_LINK}"
    fi
  elif [[ "${preexisting}" == "unknown" ]]; then
    warn "current_preexisted not recorded; leaving ${CURRENT_LINK} untouched"
  fi

  if [[ "${rel_root_preexisting}" == "0" ]]; then
    if [[ -d "${RELEASES_ROOT}" ]]; then
      rm -rf -- "${RELEASES_ROOT}"
      rmdir -- "$(dirname "${RELEASES_ROOT}")" 2>/dev/null || true
      log "removed release tree ${RELEASES_ROOT}"
    fi
  elif [[ "${rel_root_preexisting}" == "unknown" ]]; then
    warn "releases_root_preexisted not recorded; leaving ${RELEASES_ROOT} untouched"
  fi
}

rollback_restore_display_manager() {
  local dm_link="/etc/systemd/system/display-manager.service"
  local prev_dm prev_link preexisting
  prev_dm="$(ledger_scalar_get previous_dm "")"
  prev_link="$(ledger_scalar_get previous_dm_link "")"
  preexisting="$(ledger_scalar_get display_manager_preexisted "unknown")"

  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    if [[ -n "${prev_link}" ]]; then
      log "[dry-run] restore prior display-manager.service -> ${prev_link} (unit ${prev_dm:-unknown})"
      [[ -n "${prev_dm}" ]] && log "[dry-run] systemctl enable ${prev_dm}"
    elif [[ "${preexisting}" == "0" ]]; then
      log "[dry-run] remove ${dm_link} (no prior display manager existed)"
    elif [[ "${preexisting}" == "unknown" ]]; then
      log "[dry-run] keep ${dm_link} (display_manager_preexisted not recorded)"
    else
      log "[dry-run] restore prior display-manager.service from backup (if any)"
    fi
    return 0
  fi

  if [[ -n "${prev_link}" ]]; then
    install -d -m 0755 /etc/systemd/system
    ln -sfn -- "${prev_link}" "${dm_link}"
    log "restored display-manager.service -> ${prev_link}"
    if [[ -n "${prev_dm}" ]] && command -v systemctl >/dev/null 2>&1; then
      systemctl enable "${prev_dm}" >/dev/null 2>&1 || warn "could not enable prior display manager ${prev_dm}"
    fi
  elif [[ "${preexisting}" == "0" ]]; then
    if [[ -L "${dm_link}" || -e "${dm_link}" ]]; then
      rm -f -- "${dm_link}"
      log "removed ${dm_link} (no prior display manager)"
    fi
  elif [[ "${preexisting}" == "unknown" ]]; then
    warn "display_manager_preexisted not recorded; leaving ${dm_link} untouched"
  else
    log "prior display-manager.service was backed up and restored from ledger files"
  fi
}

rollback_restore_irqbalance() {
  local key v state="" active=""
  for key in irqbalance_was_active irqbalance_was_enabled irqbalance_enabled_before; do
    v="$(ledger_scalar_get "${key}" "")"
    if [[ -n "${v}" ]]; then
      state="${v}"
      break
    fi
  done
  if [[ -z "${state}" ]]; then
    v="$(ledger_scalar_get irqbalance_preexisted "")"
    [[ "${v}" == "1" ]] && state="1"
  fi
  if [[ -z "${state}" ]]; then
    v="$(ledger_scalar_get irqbalance_disabled "")"
    [[ "${v}" == "1" ]] && state="1"
  fi
  if [[ -z "${state}" ]]; then
    v="$(ledger_scalar_get irqbalance_masked "")"
    [[ "${v}" == "1" ]] && state="1"
  fi
  [[ "${state}" == "1" ]] || return 0

  for key in irqbalance_was_active irqbalance_active_before; do
    v="$(ledger_scalar_get "${key}" "")"
    if [[ -n "${v}" ]]; then
      active="${v}"
      break
    fi
  done

  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] systemctl unmask irqbalance.service && systemctl enable irqbalance.service"
    [[ "${active}" == "1" ]] && log "[dry-run] systemctl start irqbalance.service"
    return 0
  fi
  if command -v systemctl >/dev/null 2>&1; then
    systemctl unmask irqbalance.service >/dev/null 2>&1 || true
    systemctl enable irqbalance.service >/dev/null 2>&1 || warn "could not re-enable irqbalance.service"
    if [[ "${active}" == "1" && -d /run/systemd/system ]]; then
      systemctl start irqbalance.service >/dev/null 2>&1 || warn "could not start irqbalance.service"
    fi
  fi
}

rollback_regenerate_bootloaders() {
  if [[ "${ROLLBACK_BOOTLOADER_CHANGED}" -ne 1 ]]; then
    return 0
  fi
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] regenerate bootloader config (GRUB/Limine/systemd-boot) after restoring bootloader files"
    return 0
  fi
  local did=0 cand kver kimg initrd
  if [[ -f /etc/default/grub || -d /etc/default/grub.d || -d /boot/grub ]]; then
    if command -v update-grub >/dev/null 2>&1; then
      update-grub >/dev/null 2>&1 || warn "update-grub failed during rollback"
      did=1
    elif command -v grub-mkconfig >/dev/null 2>&1; then
      grub-mkconfig -o /boot/grub/grub.cfg >/dev/null 2>&1 || warn "grub-mkconfig failed during rollback"
      did=1
    fi
  fi
  if [[ -f /etc/default/limine || -f /boot/limine.conf || -d /boot/limine ]]; then
    if command -v limine-update >/dev/null 2>&1; then
      limine-update >/dev/null 2>&1 || warn "limine-update failed during rollback"
      did=1
    elif command -v limine-mkinitcpio >/dev/null 2>&1; then
      limine-mkinitcpio >/dev/null 2>&1 || warn "limine-mkinitcpio failed during rollback"
      did=1
    fi
  fi
  if [[ -d /boot/loader/entries || -f /boot/loader/loader.conf || -f /etc/kernel/cmdline ]]; then
    if command -v sdboot-manage >/dev/null 2>&1; then
      sdboot-manage gen >/dev/null 2>&1 || warn "sdboot-manage gen failed during rollback"
      did=1
    elif command -v kernel-install >/dev/null 2>&1; then
      kver="$(uname -r)"
      kimg=""
      for cand in "/boot/vmlinuz-${kver}" "/boot/vmlinuz-linux" "/boot/vmlinuz"; do
        if [[ -f "${cand}" ]]; then kimg="${cand}"; break; fi
      done
      initrd=""
      for cand in "/boot/initrd.img-${kver}" "/boot/initramfs-${kver}.img" "/boot/initramfs-linux.img" "/boot/initrd.img-linux"; do
        if [[ -f "${cand}" ]]; then initrd="${cand}"; break; fi
      done
      if [[ -n "${kimg}" ]]; then
        if [[ -n "${initrd}" ]]; then
          kernel-install add "${kver}" "${kimg}" "${initrd}" >/dev/null 2>&1 || warn "kernel-install failed during rollback"
        else
          kernel-install add "${kver}" "${kimg}" >/dev/null 2>&1 || warn "kernel-install failed during rollback"
        fi
        did=1
      else
        warn "no kernel image found for systemd-boot regeneration after rollback"
      fi
    fi
  fi
  if [[ "${did}" -eq 1 ]]; then
    log "regenerated bootloader configuration"
  fi
}

rollback_apply() {
  if [[ ! -f "${LEDGER_FILE}" ]]; then
    die "no install ledger found at ${LEDGER_FILE}; nothing to roll back"
  fi
  ledger_load
  # Target identity comes from the ledger so rollback also works after reboot
  # or when invoked without SUDO_USER.
  local luser lhome
  luser="$(ledger_scalar_get target_user "${TARGET_USER}")"
  lhome="$(ledger_scalar_get target_home "${TARGET_HOME}")"
  if [[ -n "${luser}" ]]; then
    TARGET_USER="${luser}"
    TARGET_HOME="${lhome:-${TARGET_HOME}}"
    TARGET_UID="$(getent passwd "${TARGET_USER}" | cut -d: -f3 2>/dev/null || echo "${TARGET_UID}")"
    TARGET_GID="$(getent passwd "${TARGET_USER}" | cut -d: -f4 2>/dev/null || echo "${TARGET_GID}")"
    TARGET_GROUP="$(getent group "${TARGET_GID}" | cut -d: -f1 2>/dev/null || echo "${TARGET_GROUP}")"
  fi

  section "Rollback (${LEDGER_FILE})"
  log "target user: ${TARGET_USER} (${TARGET_UID}), home ${TARGET_HOME}"

  # 1. Disable gwm + greetd system services.
  local -a sys_units=()
  local unit
  for unit in "${LEDGER_SYSTEM_UNITS[@]}"; do sys_units+=("${unit}"); done
  for unit in greetd.service gwm-perfd.service gwm-xhci-irq-pin.service 99-gwm-rtl8125-no-eee.service; do
    sys_units+=("${unit}")
  done
  local -A seen=()
  for unit in "${sys_units[@]}"; do
    [[ -n "${unit}" ]] || continue
    [[ -n "${seen[$unit]:-}" ]] && continue
    seen[$unit]=1
    rollback_disable_system_unit "${unit}"
  done

  # 2. Disable user units (ledger + gwm-* fallback).
  local -a user_units=()
  for unit in "${LEDGER_USER_UNITS[@]}"; do user_units+=("${unit}"); done
  for unit in gwm-quickshell.service gwmd.service gwm-cliphist-text.service gwm-cliphist-image.service gwm-hypridle.service; do
    user_units+=("${unit}")
  done
  seen=()
  for unit in "${user_units[@]}"; do
    [[ -n "${unit}" ]] || continue
    [[ -n "${seen[$unit]:-}" ]] && continue
    seen[$unit]=1
    rollback_disable_user_unit "${unit}"
  done

  # 3. Remove the marker-managed gnome-keyring PAM block.
  if [[ -f "${ROLLBACK_PAM_FILE}" ]]; then
    if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
      log "[dry-run] remove GWM GNOME-KEYRING block from ${ROLLBACK_PAM_FILE}"
    else
      local tmp mode
      tmp="$(mktemp "${TMPDIR:-/tmp}/gwm-pam-rb.XXXXXX")"
      mode="$(stat -c '%a' "${ROLLBACK_PAM_FILE}" 2>/dev/null || echo 0644)"
      rollback_strip_pam_block "${ROLLBACK_PAM_FILE}" > "${tmp}"
      install -m "${mode}" -o root -g root -- "${tmp}" "${ROLLBACK_PAM_FILE}"
      rm -f -- "${tmp}"
      log "removed GWM PAM marker block"
    fi
  fi

  # 4. Disable greetd was already done; restore prior DM & files.
  rollback_restore_display_manager
  rollback_restore_files
  rollback_remove_created_paths
  rollback_remove_groups
  rollback_restore_irqbalance
  rollback_restore_current_release
  rollback_regenerate_bootloaders

  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] systemctl daemon-reload; udevadm control --reload-rules; sysctl --system"
  else
    if command -v systemctl >/dev/null 2>&1 && [[ -d /run/systemd/system ]]; then
      systemctl daemon-reload >/dev/null 2>&1 || true
    fi
    if command -v udevadm >/dev/null 2>&1; then
      udevadm control --reload-rules >/dev/null 2>&1 || true
    fi
    if command -v sysctl >/dev/null 2>&1; then
      sysctl --system >/dev/null 2>&1 || true
    fi
  fi

  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] archive completed ledger -> $(dirname -- "${LEDGER_FILE}")/install-ledger.rolled-back-$(date -u +%Y%m%dT%H%M%SZ).json"
  else
    local rb_ts rb_archive
    rb_ts="$(date -u +%Y%m%dT%H%M%SZ)"
    rb_archive="$(dirname -- "${LEDGER_FILE}")/install-ledger.rolled-back-${rb_ts}.json"
    if mv -f -- "${LEDGER_FILE}" "${rb_archive}"; then
      log "archived completed ledger -> ${rb_archive}"
    else
      warn "could not archive completed ledger to ${rb_archive}"
    fi
  fi

  log "rollback complete"
  if [[ "${DRY_RUN:-0}" -ne 1 ]]; then
    local dm_link="/etc/systemd/system/display-manager.service"
    if [[ -L "${dm_link}" ]]; then
      print_kv "display-manager" "$(readlink -- "${dm_link}")"
    else
      print_kv "display-manager" "(none)"
    fi
    if command -v systemctl >/dev/null 2>&1; then
      print_kv "greetd.service" "$(systemctl is-enabled greetd.service 2>/dev/null || echo not-found)"
      print_kv "gwm-perfd.service" "$(systemctl is-enabled gwm-perfd.service 2>/dev/null || echo not-found)"
    fi
  fi
}
