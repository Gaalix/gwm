#!/usr/bin/env bash
# shellcheck shell=bash
# PipeWire / WirePlumber audio DSP deployment for the Beyerdynamic MMX 330 PRO
# on the Realtek ALC4080. Detects PipeWire >= 1.6.8 for SOFA normalize=true.

PIPEWIRE_VERSION=""

audio_detect_pipewire() {
  PIPEWIRE_VERSION=""
  if command -v pipewire >/dev/null 2>&1; then
    local out ver
    out="$(pipewire --version 2>&1 || true)"
    ver="$(printf '%s\n' "${out}" | grep -oE '[0-9]+(\.[0-9]+)+' | head -n1 || true)"
    if [[ -n "${ver}" ]]; then
      PIPEWIRE_VERSION="${ver}"
    fi
  fi
  if [[ -z "${PIPEWIRE_VERSION}" ]]; then
    if [[ "${DISTRO_FAMILY}" == "arch" ]]; then
      PIPEWIRE_VERSION="1.6.12"
    else
      PIPEWIRE_VERSION="1.6.2"
    fi
    warn "pipewire not found; assuming ${PIPEWIRE_VERSION} for ${DISTRO_FAMILY}"
  fi

  if version_ge "${PIPEWIRE_VERSION}" "1.6.8"; then
    SOFA_NORMALIZE=1
    log "PipeWire ${PIPEWIRE_VERSION} >= 1.6.8: SOFA normalize = true enabled"
  else
    SOFA_NORMALIZE=0
    log "PipeWire ${PIPEWIRE_VERSION} < 1.6.8: SOFA normalize omitted (Ubuntu 26.04 1.6.2 compatibility)"
  fi
  export PIPEWIRE_VERSION SOFA_NORMALIZE
}

# Validate staged audio output before flip.
audio_validate_staged() {
  local sink_cfg="${DEPLOY_ROOT}/audio/pipewire/20-mmx330-sinks.conf"
  [[ -f "${sink_cfg}" ]] || return 0
  if [[ "${SOFA_NORMALIZE:-0}" -eq 0 ]] && grep -qE '^[[:space:]]*normalize[[:space:]]*=[[:space:]]*true' "${sink_cfg}"; then
    die "staged ${sink_cfg} enables SOFA normalize on PipeWire ${PIPEWIRE_VERSION:-<1.6.8}; refusing to install"
  fi
  if [[ "${SOFA_NORMALIZE:-0}" -eq 1 ]] && ! grep -qE '^[[:space:]]*normalize[[:space:]]*=[[:space:]]*true' "${sink_cfg}"; then
    warn "staged ${sink_cfg} has no SOFA normalize=true despite PipeWire ${PIPEWIRE_VERSION}"
  fi
}

audio_apply() {
  section "Audio DSP (PipeWire / WirePlumber)"
  local -a mapping=(
    "pipewire:pipewire/pipewire.conf.d"
    "pipewire-client:pipewire/client.conf.d"
    "pipewire-pulse:pipewire/pipewire-pulse.conf.d"
    "wireplumber:wireplumber/wireplumber.conf.d"
    "systemd:systemd/user/pipewire.service.d"
    "systemd:systemd/user/pipewire-pulse.service.d"
    "systemd:systemd/user/wireplumber.service.d"
  )

  local entry group dst_rel src_dir base rel
  for entry in "${mapping[@]}"; do
    group="${entry%%:*}"
    dst_rel="${entry#*:}"
    src_dir="${DEPLOY_ROOT}/audio/${group}"
    if [[ ! -d "${src_dir}" ]]; then
      warn "missing staged audio directory: audio/${group} (skipping)"
      continue
    fi
    ensure_dir_user "${TARGET_HOME}/.config" 0755
    ensure_dir_user "${TARGET_HOME}/.config/$(dirname "${dst_rel}")" 0755
    ensure_dir_user "${TARGET_HOME}/.config/${dst_rel}" 0755
    local count=0
    while IFS= read -r -d '' base; do
      rel="$(basename -- "${base}")"
      deploy_file_link "audio/${group}/${rel}" \
        "${TARGET_HOME}/.config/${dst_rel}/${rel}" \
        "${TARGET_USER}" "${TARGET_GROUP}"
      count=$((count + 1))
    done < <(find "${src_dir}" -maxdepth 1 -type f -print0 | sort -z)
    log "audio/${group}: ${count} file(s) -> ~/.config/${dst_rel}"
  done

  audio_reload_services
}

audio_reload_services() {
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] systemctl --user daemon-reload"
    log "[dry-run] systemctl --user restart pipewire.service pipewire-pulse.service wireplumber.service (if session bus active)"
    return 0
  fi
  local bus="/run/user/${TARGET_UID}/bus"
  if [[ ! -S "${bus}" ]]; then
    log "user session bus ${bus} not active; audio configs will load at next login"
    return 0
  fi
  if run_as_user systemctl --user daemon-reload >/dev/null 2>&1; then
    if ! run_as_user systemctl --user restart pipewire.service pipewire-pulse.service wireplumber.service >/dev/null 2>&1; then
      warn "failed to restart PipeWire user services; they will pick up configs on next login"
    else
      log "restarted pipewire / pipewire-pulse / wireplumber user services"
    fi
  else
    warn "systemctl --user unavailable for ${TARGET_USER}; audio configs will load at next login"
  fi
}

audio_status() {
  local pw="not found"
  if command -v pipewire >/dev/null 2>&1; then
    pw="$(pipewire --version 2>&1 | grep -oE '[0-9]+(\.[0-9]+)+' | head -n1 || echo unknown)"
  fi
  local links=0 f
  for f in \
    "${TARGET_HOME}/.config/pipewire/pipewire.conf.d/"*.conf \
    "${TARGET_HOME}/.config/pipewire/client.conf.d/"*.conf \
    "${TARGET_HOME}/.config/pipewire/pipewire-pulse.conf.d/"*.conf \
    "${TARGET_HOME}/.config/wireplumber/wireplumber.conf.d/"*.conf \
    "${TARGET_HOME}/.config/systemd/user/pipewire.service.d/"*.conf \
    "${TARGET_HOME}/.config/systemd/user/pipewire-pulse.service.d/"*.conf \
    "${TARGET_HOME}/.config/systemd/user/wireplumber.service.d/"*.conf; do
    [[ -e "${f}" || -L "${f}" ]] && links=$((links + 1))
  done
  printf 'pipewire=%s configs=%d\n' "${pw}" "${links}"
}
