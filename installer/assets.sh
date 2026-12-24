#!/usr/bin/env bash
# shellcheck shell=bash
# External assets: macOS-White cursor theme, MIT KEMAR SOFA verification, and
# LADSPA plugin path resolution (BS2B_SO / DEEPFILTER_SO).

APPLE_CURSOR_VERSION="2.0.1"
APPLE_CURSOR_URL="https://github.com/ful1e5/apple_cursor/releases/download/v${APPLE_CURSOR_VERSION}/macOS-White.tar.xz"
APPLE_CURSOR_SHA256="3d2f731ade1828d73b19681db9afc62e6f8d059185e870edda64f8bedb783856"
APPLE_CURSOR_DIR="/usr/share/icons/macOS-White"
SOFA_FILE="/usr/share/libmysofa/MIT_KEMAR_normal_pinna.sofa"

# Resolve LADSPA paths for the current distro and export BS2B_SO / DEEPFILTER_SO.
# Usage: assets_resolve_so_paths [strict]   (strict=0 warns instead of dying)
assets_resolve_so_paths() {
  local strict="${1:-1}"
  local -a bs2b_candidates deep_candidates
  if [[ "${DISTRO_FAMILY}" == "arch" ]]; then
    bs2b_candidates=(
      "/usr/lib/ladspa/bs2b.so"
      "/usr/lib/x86_64-linux-gnu/ladspa/bs2b.so"
      "/usr/local/lib/ladspa/bs2b.so"
    )
    deep_candidates=(
      "/usr/lib/ladspa/libdeep_filter_ladspa.so"
      "/usr/local/lib/ladspa/libdeep_filter_ladspa.so"
      "/usr/lib/x86_64-linux-gnu/ladspa/libdeep_filter_ladspa.so"
    )
    : "${BS2B_SO:=/usr/lib/ladspa/bs2b.so}"
    : "${DEEPFILTER_SO:=/usr/lib/ladspa/libdeep_filter_ladspa.so}"
  else
    bs2b_candidates=(
      "/usr/lib/x86_64-linux-gnu/ladspa/bs2b.so"
      "/usr/lib/ladspa/bs2b.so"
      "/usr/local/lib/ladspa/bs2b.so"
    )
    deep_candidates=(
      "/usr/local/lib/ladspa/libdeep_filter_ladspa.so"
      "/usr/lib/ladspa/libdeep_filter_ladspa.so"
      "/usr/lib/x86_64-linux-gnu/ladspa/libdeep_filter_ladspa.so"
    )
    : "${BS2B_SO:=/usr/lib/x86_64-linux-gnu/ladspa/bs2b.so}"
    : "${DEEPFILTER_SO:=/usr/local/lib/ladspa/libdeep_filter_ladspa.so}"
  fi

  local found=""
  local candidate
  for candidate in "${bs2b_candidates[@]}"; do
    if [[ -f "${candidate}" ]]; then
      found="${candidate}"
      break
    fi
  done
  if [[ -n "${found}" ]]; then
    BS2B_SO="${found}"
  elif [[ "${strict}" -eq 1 && "${DRY_RUN:-0}" -ne 1 ]]; then
    die "BS2B LADSPA plugin not found (looked for: ${bs2b_candidates[*]}). Install ladspa-bs2b (Arch AUR) or bs2b-ladspa (Ubuntu APT)."
  else
    warn "BS2B LADSPA plugin not found; defaulting to ${BS2B_SO}"
  fi

  found=""
  for candidate in "${deep_candidates[@]}"; do
    if [[ -f "${candidate}" ]]; then
      found="${candidate}"
      break
    fi
  done
  if [[ -n "${found}" ]]; then
    DEEPFILTER_SO="${found}"
  elif [[ "${strict}" -eq 1 && "${DRY_RUN:-0}" -ne 1 ]]; then
    die "DeepFilterNet LADSPA plugin not found (looked for: ${deep_candidates[*]}). Install deepfilternet-ladspa (Arch) or let the Ubuntu module install /usr/local/lib/ladspa/libdeep_filter_ladspa.so."
  else
    warn "DeepFilterNet LADSPA plugin not found; defaulting to ${DEEPFILTER_SO}"
  fi

  export BS2B_SO DEEPFILTER_SO
  log "BS2B LADSPA      : ${BS2B_SO}"
  log "DeepFilter LADSPA: ${DEEPFILTER_SO}"
}

assets_verify_sofa() {
  local strict="${1:-1}"
  if [[ -f "${SOFA_FILE}" ]]; then
    local size
    size="$(stat -c '%s' "${SOFA_FILE}" 2>/dev/null || echo 0)"
    if [[ "${size}" -lt 10000 ]]; then
      if [[ "${strict}" -eq 1 && "${DRY_RUN:-0}" -ne 1 ]]; then
        die "SOFA file looks truncated (${size} bytes): ${SOFA_FILE}"
      fi
      warn "SOFA file looks suspiciously small (${size} bytes): ${SOFA_FILE}"
    else
      log "SOFA HRTF verified: ${SOFA_FILE} (${size} bytes)"
    fi
  elif [[ "${strict}" -eq 1 && "${DRY_RUN:-0}" -ne 1 ]]; then
    die "MIT KEMAR SOFA file missing: ${SOFA_FILE}. Install libmysofa (Arch) or libmysofa1 (Ubuntu)."
  else
    warn "MIT KEMAR SOFA file missing: ${SOFA_FILE}"
  fi
}

assets_ensure_cursor_alias() {
  local cursor_dir="${APPLE_CURSOR_DIR}/cursors"
  [[ -d "${cursor_dir}" ]] || return 0
  if [[ -e "${cursor_dir}/all-scroll" || -L "${cursor_dir}/all-scroll" ]]; then
    if [[ ! -L "${cursor_dir}/all-resize" || "$(readlink -- "${cursor_dir}/all-resize" 2>/dev/null || true)" != "all-scroll" ]]; then
      run_cmd ln -sfn all-scroll "${cursor_dir}/all-resize"
    fi
  else
    warn "expected cursor '${cursor_dir}/all-scroll' is missing; cannot create all-resize symlink"
  fi
}

assets_install_cursor() {
  if [[ -f "${APPLE_CURSOR_DIR}/index.theme" && -e "${APPLE_CURSOR_DIR}/cursors/all-scroll" ]]; then
    log "macOS-White cursor theme already installed at ${APPLE_CURSOR_DIR}"
    assets_ensure_cursor_alias
    return 0
  fi

  local cache_dir="/var/cache/gwm"
  local archive=""
  local local_theme_dir="${REPO_ROOT}/config/share/icons/macOS-White"
  if [[ -f "${local_theme_dir}/index.theme" && -e "${local_theme_dir}/cursors/all-scroll" ]]; then
    if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
      log "[dry-run] install cursor theme from repo ${local_theme_dir} -> ${APPLE_CURSOR_DIR}"
      return 0
    fi
    backup_file "${APPLE_CURSOR_DIR}"
    install -d -m 0755 /usr/share/icons
    rm -rf -- "${APPLE_CURSOR_DIR}"
    cp -a -- "${local_theme_dir}" "${APPLE_CURSOR_DIR}"
    chown -R root:root "${APPLE_CURSOR_DIR}"
    chmod -R a+rX "${APPLE_CURSOR_DIR}"
    assets_ensure_cursor_alias
    log "installed cursor theme from repo -> ${APPLE_CURSOR_DIR}"
    return 0
  fi
  if [[ -n "${APPLE_CURSOR_ARCHIVE:-}" ]]; then
    archive="${APPLE_CURSOR_ARCHIVE}"
    [[ -f "${archive}" ]] || die "APPLE_CURSOR_ARCHIVE not found: ${archive}"
  elif [[ -f "${cache_dir}/macOS-White-${APPLE_CURSOR_VERSION}.tar.xz" ]]; then
    archive="${cache_dir}/macOS-White-${APPLE_CURSOR_VERSION}.tar.xz"
  elif [[ -f "${cache_dir}/macOS-White.tar.xz" ]]; then
    archive="${cache_dir}/macOS-White.tar.xz"
  elif [[ -f "${REPO_ROOT}/config/share/icons/macOS-White-${APPLE_CURSOR_VERSION}.tar.xz" ]]; then
    archive="${REPO_ROOT}/config/share/icons/macOS-White-${APPLE_CURSOR_VERSION}.tar.xz"
  fi

  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    if [[ -n "${archive}" ]]; then
      local dry_sha
      dry_sha="$(sha256sum "${archive}" 2>/dev/null | awk '{print $1}')"
      [[ "${dry_sha}" == "${APPLE_CURSOR_SHA256}" ]] || warn "cached cursor archive checksum mismatch"
      log "[dry-run] extract ${archive} -> ${APPLE_CURSOR_DIR}"
    else
      log "[dry-run] download ${APPLE_CURSOR_URL} (sha256 ${APPLE_CURSOR_SHA256}) -> ${cache_dir}/macOS-White-${APPLE_CURSOR_VERSION}.tar.xz"
      log "[dry-run] install cursor theme -> ${APPLE_CURSOR_DIR} + all-resize -> all-scroll symlink"
    fi
    return 0
  fi

  if [[ -z "${archive}" ]]; then
    mkdir -p -- "${cache_dir}"
    archive="${cache_dir}/macOS-White-${APPLE_CURSOR_VERSION}.tar.xz"
    log "downloading macOS-White cursor theme v${APPLE_CURSOR_VERSION}"
    fetch_file "${APPLE_CURSOR_URL}" "${archive}" || die "failed to download macOS-White cursor theme"
  fi

  local actual
  actual="$(sha256sum "${archive}" | awk '{print $1}')"
  if [[ "${actual}" != "${APPLE_CURSOR_SHA256}" ]]; then
    # Drop a corrupt cached download, then retry once from upstream.
    if [[ -z "${APPLE_CURSOR_ARCHIVE:-}" && "${archive}" == "${cache_dir}/"* ]]; then
      warn "cached cursor archive hash mismatch; re-downloading"
      rm -f -- "${archive}"
      fetch_file "${APPLE_CURSOR_URL}" "${archive}" || die "failed to download macOS-White cursor theme"
      actual="$(sha256sum "${archive}" | awk '{print $1}')"
    fi
    [[ "${actual}" == "${APPLE_CURSOR_SHA256}" ]] || die "macOS-White cursor archive SHA256 mismatch: expected ${APPLE_CURSOR_SHA256}, got ${actual}"
  fi

  local tmp
  tmp="$(mktemp -d "${TMPDIR:-/tmp}/gwm-cursor.XXXXXX")"
  if ! tar -xf "${archive}" -C "${tmp}"; then
    rm -rf -- "${tmp}"
    die "failed to extract ${archive}"
  fi
  local src_dir
  src_dir="$(find "${tmp}" -maxdepth 2 -type d -name macOS-White | head -n1 || true)"
  if [[ -z "${src_dir}" ]]; then
    if [[ -f "${tmp}/index.theme" ]]; then
      src_dir="${tmp}"
    else
      rm -rf -- "${tmp}"
      die "macOS-White directory not found in ${archive}"
    fi
  fi

  backup_file "${APPLE_CURSOR_DIR}"
  install -d -m 0755 /usr/share/icons
  rm -rf -- "${APPLE_CURSOR_DIR}"
  cp -a -- "${src_dir}" "${APPLE_CURSOR_DIR}"
  rm -rf -- "${tmp}"
  chown -R root:root "${APPLE_CURSOR_DIR}"
  chmod -R a+rX "${APPLE_CURSOR_DIR}"
  assets_ensure_cursor_alias
  log "installed cursor theme -> ${APPLE_CURSOR_DIR}"
}

WIREPROXY_VERSION="1.1.3"
WIREPROXY_URL="https://github.com/windtf/wireproxy/releases/download/v${WIREPROXY_VERSION}/wireproxy_linux_amd64.tar.gz"
WIREPROXY_SHA256="e88c1d090740373fc606c1bafd81d9a5eadc642cce5667616e20e9d7a444f51c"
WIREPROXY_BIN="/usr/local/bin/wireproxy"

assets_install_wireproxy() {
  if [[ -x "${WIREPROXY_BIN}" ]]; then
    log "wireproxy already installed at ${WIREPROXY_BIN}"
    return 0
  fi
  local cache="/var/cache/gwm/wireproxy-${WIREPROXY_VERSION}-linux-amd64.tar.gz"
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] download ${WIREPROXY_URL} (sha256 ${WIREPROXY_SHA256}) -> ${cache}"
    log "[dry-run] install wireproxy binary -> ${WIREPROXY_BIN}"
    return 0
  fi
  install -d -m 0755 /var/cache/gwm
  if [[ -f "${cache}" ]]; then
    local got
    got="$(sha256sum -- "${cache}" | awk '{print $1}')"
    if [[ "${got}" != "${WIREPROXY_SHA256}" ]]; then
      warn "cached wireproxy archive checksum mismatch; deleting and re-downloading"
      rm -f -- "${cache}"
    fi
  fi
  if [[ ! -f "${cache}" ]]; then
    if ! fetch_file "${WIREPROXY_URL}" "${cache}" "${WIREPROXY_SHA256}"; then
      warn "failed to download wireproxy ${WIREPROXY_VERSION}; Twitch 2K local SOCKS5 proxy will stay dormant"
      return 0
    fi
  fi
  local tmp
  tmp="$(mktemp -d /tmp/gwm-wireproxy.XXXXXX)"
  if ! tar -xzf "${cache}" -C "${tmp}"; then
    rm -rf -- "${tmp}"
    warn "failed to extract ${cache}"
    return 0
  fi
  if [[ ! -f "${tmp}/wireproxy" ]]; then
    rm -rf -- "${tmp}"
    warn "wireproxy binary not found in ${cache}"
    return 0
  fi
  backup_file "${WIREPROXY_BIN}"
  install -Dm0755 -o root -g root -- "${tmp}/wireproxy" "${WIREPROXY_BIN}"
  rm -rf -- "${tmp}"
  log "installed wireproxy ${WIREPROXY_VERSION} -> ${WIREPROXY_BIN}"
}

assets_install() {
  assets_resolve_so_paths 1
  assets_verify_sofa 1
  assets_install_cursor
  assets_install_wireproxy
  if [[ "${WITH_HEX:-0}" -eq 1 ]]; then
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
      if [[ -z "${hex_bin}" ]] && command -v hex >/dev/null 2>&1; then
        hex_bin="$(command -v hex)"
      fi
    fi
    if [[ -n "${hex_bin}" ]]; then
      log "hex dictation tool detected at ${hex_bin}"
    else
      warn "hex is not installed yet; gwm-hex.service remains ConditionPathExists-gated"
    fi
  fi
  if [[ "${WITH_1PASSWORD:-0}" -eq 1 ]]; then
    if [[ -x /opt/1Password/1password ]]; then
      log "optional 1Password detected"
    else
      warn "--with-1password requested but /opt/1Password/1password is missing; gwm-1password.service remains ConditionPathExists-gated"
    fi
  fi
}

assets_status() {
  local bs2b_found="missing" deep_found="missing" sofa_found="missing"
  local candidates c
  candidates=(
    /usr/lib/x86_64-linux-gnu/ladspa/bs2b.so
    /usr/lib/ladspa/bs2b.so
    /usr/local/lib/ladspa/bs2b.so
  )
  for c in "${candidates[@]}"; do
    if [[ -f "${c}" ]]; then bs2b_found="${c}"; break; fi
  done
  candidates=(
    /usr/local/lib/ladspa/libdeep_filter_ladspa.so
    /usr/lib/ladspa/libdeep_filter_ladspa.so
    /usr/lib/x86_64-linux-gnu/ladspa/libdeep_filter_ladspa.so
  )
  for c in "${candidates[@]}"; do
    if [[ -f "${c}" ]]; then deep_found="${c}"; break; fi
  done
  if [[ -f "${SOFA_FILE}" ]]; then sofa_found="${SOFA_FILE}"; fi
  printf 'bs2b=%s deepfilter=%s sofa=%s cursor=%s wireproxy=%s\n' \
    "${bs2b_found}" "${deep_found}" "${sofa_found}" \
    "$([[ -f "${APPLE_CURSOR_DIR}/index.theme" ]] && echo present || echo missing)" \
    "$([[ -x "${WIREPROXY_BIN}" ]] && echo present || echo missing)"
}
