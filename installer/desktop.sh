#!/usr/bin/env bash
# shellcheck shell=bash
# Desktop deployment: Hyprland (Lua >=0.57.0 or Hyprlang legacy), uwsm env,
# portals, fontconfig, GTK/Qt6/KDE/Ghostty/Obsidian theming, Quickshell release,
# user systemd units, and greetd + PAM gnome-keyring integration.

HYPR_VERSION=""
HYPR_PROFILE=""

desktop_detect_hyprland() {
  HYPR_VERSION=""
  HYPR_PROFILE=""
  local bin=""
  if command -v Hyprland >/dev/null 2>&1; then
    bin="Hyprland"
  elif command -v hyprland >/dev/null 2>&1; then
    bin="hyprland"
  fi
  if [[ -n "${bin}" ]]; then
    local out ver
    out="$("${bin}" --version 2>&1 || true)"
    ver="$(printf '%s\n' "${out}" | grep -oE '[0-9]+(\.[0-9]+)+' | head -n1 || true)"
    HYPR_VERSION="${ver}"
  fi
  if [[ -z "${HYPR_VERSION}" ]]; then
    if [[ "${DISTRO_FAMILY}" == "arch" ]]; then
      HYPR_VERSION="0.57.2"
    else
      HYPR_VERSION="0.53.3"
    fi
    warn "Hyprland binary not detected; assuming ${HYPR_VERSION} for ${DISTRO_FAMILY}"
  fi

  if version_ge "${HYPR_VERSION}" "0.57.0"; then
    HYPR_PROFILE="lua"
  else
    HYPR_PROFILE="legacy"
  fi
  export HYPR_VERSION HYPR_PROFILE
  log "Hyprland ${HYPR_VERSION}: using ${HYPR_PROFILE} config profile"
}

desktop_deploy_hypr() {
  ensure_dir_user "${TARGET_HOME}/.config/hypr"
  if [[ "${HYPR_PROFILE}" == "lua" ]]; then
    deploy_file_link "hypr/lua/hyprland.lua" "${TARGET_HOME}/.config/hypr/hyprland.lua" "${TARGET_USER}" "${TARGET_GROUP}"
    remove_managed_symlink "${TARGET_HOME}/.config/hypr/hyprland.conf"
  else
    deploy_file_link "hypr/legacy/hyprland.conf" "${TARGET_HOME}/.config/hypr/hyprland.conf" "${TARGET_USER}" "${TARGET_GROUP}"
    remove_managed_symlink "${TARGET_HOME}/.config/hypr/hyprland.lua"
  fi
  deploy_file_link "hypr/hyprlock.conf" "${TARGET_HOME}/.config/hypr/hyprlock.conf" "${TARGET_USER}" "${TARGET_GROUP}"
  deploy_file_link "hypr/hypridle.conf" "${TARGET_HOME}/.config/hypr/hypridle.conf" "${TARGET_USER}" "${TARGET_GROUP}"
}

desktop_deploy_environment() {
  ensure_dir_user "${TARGET_HOME}/.config/uwsm"
  deploy_file_link "uwsm/env" "${TARGET_HOME}/.config/uwsm/env" "${TARGET_USER}" "${TARGET_GROUP}"
  deploy_file_link "uwsm/env-hyprland" "${TARGET_HOME}/.config/uwsm/env-hyprland" "${TARGET_USER}" "${TARGET_GROUP}"

  # Chromium/Electron password-store=gnome-libsecret under Hyprland.
  local flags_name
  for flags_name in chromium-flags.conf chrome-flags.conf brave-flags.conf electron-flags.conf; do
    deploy_file_link "uwsm/chromium-flags.conf" "${TARGET_HOME}/.config/${flags_name}" "${TARGET_USER}" "${TARGET_GROUP}"
  done

  ensure_dir_user "${TARGET_HOME}/.config/xdg-desktop-portal"
  deploy_file_link "xdg-desktop-portal/hyprland-portals.conf" \
    "${TARGET_HOME}/.config/xdg-desktop-portal/hyprland-portals.conf" \
    "${TARGET_USER}" "${TARGET_GROUP}"

  # Twitch 2K playlist-only local wireproxy config + Firefox PAC file.
  ensure_dir_user "${TARGET_HOME}/.config/wireproxy"
  deploy_file_link "wireproxy/wireproxy.conf" "${TARGET_HOME}/.config/wireproxy/wireproxy.conf" "${TARGET_USER}" "${TARGET_GROUP}"
  deploy_file_link "wireproxy/twitch-2k.pac" "${TARGET_HOME}/.config/wireproxy/twitch-2k.pac" "${TARGET_USER}" "${TARGET_GROUP}"
}

desktop_deploy_tree_files() {
  local src_rel="$1" dst_rel="$2"
  local src_dir="${DEPLOY_ROOT}/${src_rel}"
  [[ -d "${src_dir}" ]] || return 0
  ensure_dir_user "${TARGET_HOME}/${dst_rel}"
  local f base
  while IFS= read -r -d '' f; do
    base="$(basename -- "${f}")"
    deploy_file_link "${src_rel}/${base}" "${TARGET_HOME}/${dst_rel}/${base}" "${TARGET_USER}" "${TARGET_GROUP}"
  done < <(find "${src_dir}" -maxdepth 1 -type f -print0 | sort -z)
}

desktop_deploy_appearance() {
  # Ghostty
  ensure_dir_user "${TARGET_HOME}/.config/ghostty"
  deploy_file_link "ghostty/config" "${TARGET_HOME}/.config/ghostty/config" "${TARGET_USER}" "${TARGET_GROUP}"
  deploy_file_link "ghostty/gtk.css" "${TARGET_HOME}/.config/ghostty/gtk.css" "${TARGET_USER}" "${TARGET_GROUP}"

  # GTK3 / GTK4
  desktop_deploy_tree_files "gtk/gtk-3.0" ".config/gtk-3.0"
  desktop_deploy_tree_files "gtk/gtk-4.0" ".config/gtk-4.0"

  # Qt6ct
  ensure_dir_user "${TARGET_HOME}/.config/qt6ct"
  ensure_dir_user "${TARGET_HOME}/.config/qt6ct/colors"
  deploy_file_link "qt6ct/qt6ct.conf" "${TARGET_HOME}/.config/qt6ct/qt6ct.conf" "${TARGET_USER}" "${TARGET_GROUP}"
  deploy_file_link "qt6ct/colors/obsidian.conf" "${TARGET_HOME}/.config/qt6ct/colors/obsidian.conf" "${TARGET_USER}" "${TARGET_GROUP}"

  # KDE
  deploy_file_link "kde/kdeglobals" "${TARGET_HOME}/.config/kdeglobals" "${TARGET_USER}" "${TARGET_GROUP}"
  deploy_file_link "kde/dolphinrc" "${TARGET_HOME}/.config/dolphinrc" "${TARGET_USER}" "${TARGET_GROUP}"

  # Obsidian theme & icons
  ensure_dir_user "${TARGET_HOME}/.local/share/themes"
  ensure_dir_user "${TARGET_HOME}/.local/share/icons"
  deploy_dir_link "share/themes/Obsidian" "${TARGET_HOME}/.local/share/themes/Obsidian" "${TARGET_USER}" "${TARGET_GROUP}"
  deploy_dir_link "share/icons/Obsidian" "${TARGET_HOME}/.local/share/icons/Obsidian" "${TARGET_USER}" "${TARGET_GROUP}"

  # Desktop entries, color scheme, KIO service menus
  desktop_deploy_tree_files "share/applications" ".local/share/applications"
  desktop_deploy_tree_files "share/color-schemes" ".local/share/color-schemes"
  desktop_deploy_tree_files "share/kio/servicemenus" ".local/share/kio/servicemenus"

  # Quickshell (launched by service: quickshell -p @DATA_ROOT@/quickshell/shell.qml;
  # `-c gwm` resolves ~/.config/quickshell/gwm/shell.qml).
  ensure_dir_user "${TARGET_HOME}/.config/quickshell"
  deploy_dir_link "quickshell" "${TARGET_HOME}/.config/quickshell/gwm" "${TARGET_USER}" "${TARGET_GROUP}"
  remove_managed_symlink "${TARGET_HOME}/.config/quickshell/shell.qml"

  # System fontconfig override (WOLED RWBG).
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] install -d -m 0755 /etc/fonts/conf.d"
  else
    install -d -m 0755 /etc/fonts/conf.d
  fi
  deploy_file_link "fontconfig/99-gwm-oled.conf" "/etc/fonts/conf.d/99-gwm-oled.conf" root root

  if command -v fc-cache >/dev/null 2>&1; then
    run_cmd fc-cache -f || warn "fc-cache failed"
  fi
  if command -v gtk-update-icon-cache >/dev/null 2>&1 && [[ "${DRY_RUN:-0}" -ne 1 ]]; then
    gtk-update-icon-cache -f -t "${TARGET_HOME}/.local/share/icons/Obsidian" >/dev/null 2>&1 || true
  fi
}

# ---------------------------------------------------------------------------
# User systemd units
# ---------------------------------------------------------------------------
user_bus_active() {
  [[ -S "/run/user/${TARGET_UID}/bus" ]]
}

desktop_enable_user_unit() {
  local unit="$1"
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] systemctl --user enable ${unit}"
    ledger_add_user_unit "${unit}"
    return 0
  fi

  if user_bus_active; then
    if run_as_user systemctl --user daemon-reload >/dev/null 2>&1 \
      && run_as_user systemctl --user enable "${unit}" >/dev/null 2>&1; then
      ledger_add_user_unit "${unit}"
      return 0
    fi
    warn "systemctl --user enable ${unit} failed; trying offline wants symlink"
  fi

  # Offline fallback: create <WantedBy>.wants/<unit> symlinks in ~/.config/systemd/user.
  local unit_path=""
  local p
  for p in \
    "${TARGET_HOME}/.config/systemd/user/${unit}" \
    "/etc/systemd/user/${unit}" \
    "/usr/lib/systemd/user/${unit}" \
    "/usr/local/lib/systemd/user/${unit}"; do
    if [[ -e "${p}" ]]; then unit_path="${p}"; break; fi
  done
  if [[ -z "${unit_path}" ]]; then
    warn "user unit file not found for ${unit}; skipping enable"
    return 0
  fi

  local -a targets=()
  mapfile -t targets < <(awk '
    /^\[/ { section = $0 }
    section ~ /^\[Install\]/ && /^[[:space:]]*WantedBy[[:space:]]*=/ {
      line = $0
      sub(/^[^=]*=[[:space:]]*/, "", line)
      n = split(line, a, /[[:space:]]+/)
      for (i = 1; i <= n; i++) if (a[i] != "") print a[i]
    }
  ' "${unit_path}")
  if [[ "${#targets[@]}" -eq 0 ]]; then
    targets=("graphical-session.target")
  fi
  local target wants
  for target in "${targets[@]}"; do
    wants="${TARGET_HOME}/.config/systemd/user/${target}.wants"
    ensure_dir_user "${wants}"
    rm -f -- "${wants}/${unit}"
    ln -s -- "${unit_path}" "${wants}/${unit}"
    chown -h "${TARGET_USER}:${TARGET_GROUP}" "${wants}/${unit}" 2>/dev/null || true
  done
  log "enabled user unit ${unit} (offline wants symlink)"
  ledger_add_user_unit "${unit}"
}

desktop_enable_user_units() {
  ensure_dir_user "${TARGET_HOME}/.config/systemd"
  ensure_dir_user "${TARGET_HOME}/.config/systemd/user"

  local -a units=(
    gwm-quickshell.service
    gwmd.service
    gwm-cliphist-text.service
    gwm-cliphist-image.service
    gwm-hypridle.service
    gwm-wireproxy.service
  )
  local hex_bin=""
  local hb
  if [[ -n "${HEX_BIN:-}" && -x "${HEX_BIN}" ]]; then
    hex_bin="${HEX_BIN}"
  else
    for hb in /usr/bin/hex /usr/local/bin/hex "${TARGET_HOME}/.local/bin/hex"; do
      if [[ -x "${hb}" ]]; then
        hex_bin="${hb}"
        break
      fi
    done
  fi
  if [[ "${WITH_HEX:-0}" -eq 1 || -n "${hex_bin}" ]]; then
    units+=(gwm-hex.service)
  fi
  if [[ "${WITH_1PASSWORD:-0}" -eq 1 || -x /opt/1Password/1password ]]; then
    units+=(gwm-1password.service)
  fi
  if [[ -e /usr/lib/systemd/user/hyprpolkitagent.service || -e /etc/systemd/user/hyprpolkitagent.service ]]; then
    units+=(hyprpolkitagent.service)
  fi
  if [[ -e /usr/lib/systemd/user/openrazer-daemon.service || -e /etc/systemd/user/openrazer-daemon.service ]]; then
    units+=(openrazer-daemon.service)
  fi

  local unit
  for unit in "${units[@]}"; do
    desktop_enable_user_unit "${unit}"
  done
}

desktop_reload_session() {
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] systemctl --user daemon-reload"
    log "[dry-run] systemctl --user try-restart gwm-quickshell.service gwmd.service gwm-hypridle.service gwm-cliphist-text.service gwm-cliphist-image.service (if session active)"
    log "[dry-run] hyprctl reload (if Hyprland socket active)"
    return 0
  fi
  if user_bus_active; then
    run_as_user systemctl --user daemon-reload >/dev/null 2>&1 || true
    run_as_user systemctl --user try-restart gwm-quickshell.service gwmd.service gwm-hypridle.service gwm-cliphist-text.service gwm-cliphist-image.service >/dev/null 2>&1 || true
  fi
  local sig_dir sig
  if command -v hyprctl >/dev/null 2>&1; then
    for sig_dir in "/run/user/${TARGET_UID}/hypr"/*; do
      [[ -d "${sig_dir}" ]] || continue
      sig="$(basename -- "${sig_dir}")"
      if [[ -S "${sig_dir}/.socket.sock" ]]; then
        run_as_user env "HYPRLAND_INSTANCE_SIGNATURE=${sig}" hyprctl reload >/dev/null 2>&1 || true
        break
      fi
    done
  fi
}

desktop_apply_user() {
  section "Desktop configs (Hyprland / uwsm / theming / Quickshell)"
  desktop_deploy_hypr
  desktop_deploy_environment
  desktop_deploy_appearance
  desktop_enable_user_units
  desktop_reload_session
}

# ---------------------------------------------------------------------------
# greetd, PAM marker block, display-manager switch
# ---------------------------------------------------------------------------
PAM_FILE="/etc/pam.d/greetd"
PAM_BEGIN="# BEGIN GWM GNOME-KEYRING"
PAM_END="# END GWM GNOME-KEYRING"

pam_strip_block() {
  local file="$1"
  awk -v b="${PAM_BEGIN}" -v e="${PAM_END}" '
    $0 == b { skip = 1; next }
    $0 == e { skip = 0; next }
    !skip { print }
  ' "${file}"
}

pam_has_auth_base() {
  local file="$1"
  awk '
    /^[[:space:]]*#/ || /^[[:space:]]*$/ { next }
    {
      if ($1 == "@include") { ok = 1; next }
      t = $1
      sub(/^-/, "", t)
      if (t == "auth" && ($2 == "required" || $2 == "requisite" || $2 == "include" || $2 == "substack")) {
        ok = 1
      }
    }
    END { exit(ok ? 0 : 1) }
  ' "${file}"
}

desktop_configure_pam() {
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] ensure marker-managed gnome-keyring block in ${PAM_FILE} (seed from ${PAM_FILE} or /usr/lib/pam.d/greetd; verify auth base; pam_gnome_keyring.so auth+session)"
    return 0
  fi
  local seed=""
  if [[ -f "${PAM_FILE}" ]]; then
    seed="${PAM_FILE}"
  elif [[ -f /usr/lib/pam.d/greetd ]]; then
    seed="/usr/lib/pam.d/greetd"
  else
    die "cannot configure PAM for greetd: neither ${PAM_FILE} nor /usr/lib/pam.d/greetd exists"
  fi
  install -d -m 0755 /etc/pam.d
  local tmp
  tmp="$(mktemp "/etc/pam.d/.gwm-pam.XXXXXX")" || die "cannot create temporary PAM file in /etc/pam.d"
  if ! pam_strip_block "${seed}" > "${tmp}"; then
    rm -f -- "${tmp}"
    die "failed to read PAM seed ${seed}"
  fi
  if ! pam_has_auth_base "${tmp}"; then
    rm -f -- "${tmp}"
    die "refusing to install ${PAM_FILE}: no required/requisite/include/@include auth base found in ${seed}"
  fi
  local add_auth=1 add_session=1
  if grep -qE '^[[:space:]]*-?auth[[:space:]].*pam_gnome_keyring\.so' "${tmp}"; then
    add_auth=0
  fi
  if grep -qE '^[[:space:]]*-?session[[:space:]].*pam_gnome_keyring\.so' "${tmp}"; then
    add_session=0
  fi
  if [[ "${add_auth}" -eq 1 || "${add_session}" -eq 1 ]]; then
    {
      printf '%s\n' "${PAM_BEGIN}"
      if [[ "${add_auth}" -eq 1 ]]; then
        printf '%s\n' "-auth       optional     pam_gnome_keyring.so"
      fi
      if [[ "${add_session}" -eq 1 ]]; then
        printf '%s\n' "-session    optional     pam_gnome_keyring.so auto_start"
      fi
      printf '%s\n' "${PAM_END}"
    } >> "${tmp}"
  fi
  chmod 0644 -- "${tmp}"
  chown root:root -- "${tmp}"
  backup_file "${PAM_FILE}"
  if ! mv -Tf -- "${tmp}" "${PAM_FILE}"; then
    rm -f -- "${tmp}"
    die "failed to atomically install ${PAM_FILE}"
  fi
  log "installed marker-managed gnome-keyring PAM config in ${PAM_FILE}"
}

desktop_configure_greeter_user() {
  if getent passwd "${GREETER_USER}" >/dev/null 2>&1; then
    log "greeter user '${GREETER_USER}' exists"
    return 0
  fi
  log "creating greeter user '${GREETER_USER}'"
  run_cmd install -d -m 0755 /var/lib/greetd
  if command -v useradd >/dev/null 2>&1; then
    run_cmd useradd --system --home-dir /var/lib/greetd --no-create-home --shell /usr/sbin/nologin "${GREETER_USER}" \
      || warn "failed to create greeter user '${GREETER_USER}'"
  else
    warn "useradd not found; cannot create greeter user '${GREETER_USER}'"
  fi
}

desktop_configure_display_manager() {
  local dm_link="/etc/systemd/system/display-manager.service"
  local preexisting=0 prev_link="" prev_dm=""
  if [[ -L "${dm_link}" ]]; then
    preexisting=1
    prev_link="$(readlink -- "${dm_link}" 2>/dev/null || true)"
    prev_dm="$(basename -- "${prev_link}")"
  elif [[ -e "${dm_link}" ]]; then
    preexisting=1
  fi
  ledger_set_once display_manager_preexisted "${preexisting}"
  ledger_flush
  ledger_set_once previous_dm_link "${prev_link}"
  ledger_set_once previous_dm "${prev_dm}"

  local greetd_enabled="0"
  if command -v systemctl >/dev/null 2>&1 && systemctl is-enabled greetd.service >/dev/null 2>&1; then
    greetd_enabled="1"
  fi
  ledger_set_once greetd_enabled_before "${greetd_enabled}"
  ledger_flush

  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    if [[ -n "${prev_dm}" && "${prev_dm}" != "greetd.service" ]]; then
      log "[dry-run] systemctl disable ${prev_dm} (recorded prior DM from ${dm_link})"
    fi
    log "[dry-run] systemctl enable greetd.service and point ${dm_link} -> greetd.service"
    ledger_add_system_unit "greetd.service"
    return 0
  fi

  # Back up display-manager.service BEFORE `systemctl disable` can remove the
  # alias symlink, so rollback restores the exact prior DM.
  backup_file "${dm_link}"

  if [[ -n "${prev_dm}" && "${prev_dm}" != "greetd.service" ]]; then
    log "disabling prior display manager: ${prev_dm}"
    systemctl disable "${prev_dm}" >/dev/null 2>&1 || warn "could not disable prior DM unit ${prev_dm}"
  fi

  systemctl enable greetd.service >/dev/null 2>&1 || warn "systemctl enable greetd.service failed"
  ledger_add_system_unit "greetd.service"

  local fragment=""
  if command -v systemctl >/dev/null 2>&1; then
    fragment="$(systemctl show -p FragmentPath --value greetd.service 2>/dev/null || true)"
  fi
  if [[ -z "${fragment}" ]]; then
    local cand
    for cand in /usr/lib/systemd/system/greetd.service /etc/systemd/system/greetd.service /usr/local/lib/systemd/system/greetd.service; do
      if [[ -f "${cand}" ]]; then fragment="${cand}"; break; fi
    done
  fi

  if [[ -n "${fragment}" ]]; then
    install -d -m 0755 /etc/systemd/system
    rm -f -- "${dm_link}"
    ln -s -- "${fragment}" "${dm_link}"
    log "display-manager.service -> ${fragment}"
  else
    warn "greetd.service unit file not found (is greetd installed?); display-manager.service not switched"
  fi

  if [[ -d /run/systemd/system ]]; then
    systemctl daemon-reload >/dev/null 2>&1 || true
  fi
}

desktop_configure_greetd() {
  section "greetd + tuigreet"
  desktop_configure_greeter_user
  deploy_file_copy "${DEPLOY_ROOT}/greetd/config.toml" "/etc/greetd/config.toml" 0644 root root
  desktop_configure_pam
  desktop_configure_display_manager
}

desktop_apply() {
  desktop_apply_user
  desktop_configure_greetd
}
