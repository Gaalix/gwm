#!/usr/bin/env bash
# shellcheck shell=bash
# Bootstrap Blood 0.0.19 as the target user, build the four GWM binaries into
# the user's cache, and install them to /usr/local/bin (0755).

BLOOD_VERSION="0.0.19"
BLOOD_INSTALLER_URL="https://raw.githubusercontent.com/anomalyco/blood/v${BLOOD_VERSION}/tools/install/install.sh"
BLOOD_BUILD_PACKAGES=(
  "gwmd:tools/gwmd"
  "gwmctl:tools/gwmctl"
  "gwm-perfd:tools/gwm-perfd"
  "gwm-game:tools/gwm-game"
)

blood_verify_bin() {
  local bin="$1"
  [[ -x "${bin}" ]] || return 1
  local out
  out="$(run_as_user "${bin}" --version 2>&1 | head -n1 || true)"
  [[ "${out}" == *"blood ${BLOOD_VERSION}"* ]]
}

blood_detect_bin() {
  local candidate
  for candidate in \
    "${TARGET_HOME}/.blood/bin/blood" \
    "${TARGET_HOME}/.local/bin/blood" \
    "/usr/local/bin/blood"; do
    if [[ -x "${candidate}" ]] && blood_verify_bin "${candidate}"; then
      printf '%s' "${candidate}"
      return 0
    fi
  done
  local from_path
  from_path="$(run_as_user bash -c 'command -v blood 2>/dev/null || true' 2>/dev/null | head -n1 || true)"
  if [[ -n "${from_path}" && -x "${from_path}" ]] && blood_verify_bin "${from_path}"; then
    printf '%s' "${from_path}"
    return 0
  fi
  return 1
}

blood_install_from_archive() {
  local archive="$1"
  [[ -f "${archive}" ]] || die "BLOOD_ARCHIVE not found: ${archive}"

  local expected="${BLOOD_ARCHIVE_SHA256:-}"
  if [[ -z "${expected}" && -f "${archive}.sha256" ]]; then
    expected="$(awk '{print $1}' "${archive}.sha256" | head -n1)"
  fi
  if [[ -z "${expected}" ]]; then
    die "BLOOD_ARCHIVE requires SHA256 verification: set BLOOD_ARCHIVE_SHA256 or provide ${archive}.sha256"
  fi
  local actual
  actual="$(sha256sum "${archive}" | awk '{print $1}')"
  [[ "${actual}" == "${expected}" ]] || die "BLOOD_ARCHIVE SHA256 mismatch: expected ${expected}, got ${actual}"

  local tmp toolchain_dir extract_root
  tmp="$(mktemp -d "${TMPDIR:-/tmp}/gwm-blood.XXXXXX")"
  toolchain_dir="${TARGET_HOME}/.blood/toolchains/v${BLOOD_VERSION}"
  local magic
  magic="$(head -c 4 "${archive}" | od -An -tx1 | tr -d ' \n')"
  if [[ "${magic}" == "7f454c46" ]]; then
    extract_root="${tmp}"
    cp -- "${archive}" "${extract_root}/blood"
    chmod 0755 "${extract_root}/blood"
  else
    case "${archive}" in
      *.zip) unzip -q -- "${archive}" -d "${tmp}" || die "failed to unzip BLOOD_ARCHIVE" ;;
      *) tar -xf "${archive}" -C "${tmp}" || die "failed to extract BLOOD_ARCHIVE" ;;
    esac
    extract_root="${tmp}"
    local -a top_entries=()
    local entry
    while IFS= read -r -d '' entry; do
      top_entries+=("${entry}")
    done < <(find "${tmp}" -mindepth 1 -maxdepth 1 -print0)
    if [[ "${#top_entries[@]}" -eq 1 && -d "${top_entries[0]}" && ! -L "${top_entries[0]}" ]]; then
      extract_root="${top_entries[0]}"
    fi
    [[ -f "${extract_root}/blood" ]] || die "no 'blood' executable found inside BLOOD_ARCHIVE"
    chmod 0755 "${extract_root}/blood"
    if [[ -f "${extract_root}/blood-dev" ]]; then
      chmod 0755 "${extract_root}/blood-dev"
    fi
  fi

  install -d -m 0755 -o "${TARGET_USER}" -g "${TARGET_GROUP}" \
    "${TARGET_HOME}/.blood" "${TARGET_HOME}/.blood/bin" "${TARGET_HOME}/.blood/toolchains"
  rm -rf -- "${toolchain_dir}"
  install -d -m 0755 -o "${TARGET_USER}" -g "${TARGET_GROUP}" "${toolchain_dir}"
  cp -a -- "${extract_root}/." "${toolchain_dir}/" || die "failed to install Blood toolchain into ${toolchain_dir}"
  chown -R "${TARGET_USER}:${TARGET_GROUP}" "${toolchain_dir}"

  local b
  for b in blood blood-dev; do
    if [[ -e "${toolchain_dir}/${b}" ]]; then
      chmod 0755 "${toolchain_dir}/${b}"
      ln -sfn -- "../toolchains/v${BLOOD_VERSION}/${b}" "${TARGET_HOME}/.blood/bin/${b}"
      chown -h "${TARGET_USER}:${TARGET_GROUP}" "${TARGET_HOME}/.blood/bin/${b}"
    fi
  done
  [[ -e "${TARGET_HOME}/.blood/bin/blood" ]] || die "Blood archive did not provide a blood binary"
  ln -sfn -- "toolchains/v${BLOOD_VERSION}" "${TARGET_HOME}/.blood/default"
  chown -h "${TARGET_USER}:${TARGET_GROUP}" "${TARGET_HOME}/.blood/default"
  rm -rf -- "${tmp}"
  BLOOD_BIN="${TARGET_HOME}/.blood/bin/blood"
  if ! blood_verify_bin "${BLOOD_BIN}"; then
    die "installed Blood from archive is not ${BLOOD_VERSION} (got: $(run_as_user "${BLOOD_BIN}" --version 2>&1 | head -n1 || true))"
  fi
  log "Blood ${BLOOD_VERSION} installed from archive -> ${BLOOD_BIN}"
}

blood_install_official() {
  log "downloading official Blood ${BLOOD_VERSION} installer"
  local script="/var/cache/gwm/blood-install-${BLOOD_VERSION}.sh"
  mkdir -p -- /var/cache/gwm
  fetch_file "${BLOOD_INSTALLER_URL}" "${script}" || die "failed to download Blood installer (${BLOOD_INSTALLER_URL})"
  chmod 0644 "${script}"
  if ! run_as_user bash "${script}" --version "${BLOOD_VERSION}" --root "${TARGET_HOME}/.blood"; then
    die "Blood ${BLOOD_VERSION} bootstrap failed"
  fi
  BLOOD_BIN="${TARGET_HOME}/.blood/bin/blood"
  if ! blood_verify_bin "${BLOOD_BIN}"; then
    die "Blood bootstrap did not produce blood ${BLOOD_VERSION} at ${BLOOD_BIN}"
  fi
  log "Blood ${BLOOD_VERSION} installed -> ${BLOOD_BIN}"
}

blood_ensure() {
  BLOOD_BIN=""
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    BLOOD_BIN="${TARGET_HOME}/.blood/bin/blood"
    log "[dry-run] ensure Blood ${BLOOD_VERSION} (existing >=? archive=\${BLOOD_ARCHIVE:-unset} official installer fallback)"
    return 0
  fi

  if BLOOD_BIN="$(blood_detect_bin)"; then
    log "Blood ${BLOOD_VERSION} already available at ${BLOOD_BIN}"
    return 0
  fi

  if [[ -n "${BLOOD_ARCHIVE:-}" ]]; then
    blood_install_from_archive "${BLOOD_ARCHIVE}"
  else
    blood_install_official
  fi
}

blood_build_and_install() {
  local build_dir="${TARGET_HOME}/.cache/gwm/blood"
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] build Blood workspace as ${TARGET_USER} into ${build_dir}"
    local entry name pkg out
    for entry in "${BLOOD_BUILD_PACKAGES[@]}"; do
      name="${entry%%:*}"
      pkg="${entry#*:}"
      out="${build_dir}/${name}"
      log "[dry-run] ${BLOOD_BIN:-blood} --db ${build_dir}/db build ${pkg} --release --opt 3 --lto thin -o ${out}"
      log "[dry-run] install -m 0755 ${out} /usr/local/bin/${name}"
    done
    return 0
  fi

  [[ -x "${BLOOD_BIN}" ]] || die "Blood binary not available for build"
  [[ -d "${REPO_ROOT}/blood" ]] || die "missing Blood workspace: ${REPO_ROOT}/blood"

  install -d -m 0755 -o "${TARGET_USER}" -g "${TARGET_GROUP}" \
    "${TARGET_HOME}/.cache" \
    "${TARGET_HOME}/.cache/gwm" \
    "${TARGET_HOME}/.cache/gwm/blood" \
    "${TARGET_HOME}/.cache/gwm/blood/db"

  local entry name pkg out built
  local -a built_bins=()
  for entry in "${BLOOD_BUILD_PACKAGES[@]}"; do
    name="${entry%%:*}"
    pkg="${entry#*:}"
    out="${build_dir}/${name}"
    log "building ${name} (${pkg}) with Blood ${BLOOD_VERSION}"
    if ! run_as_user bash -c '
      set -euo pipefail
      cd -- "$1/blood"
      "$2" --db "$3/db" build "$4" --release --opt 3 --lto thin -o "$5"
    ' _ "${REPO_ROOT}" "${BLOOD_BIN}" "${build_dir}" "${pkg}" "${out}"; then
      die "Blood build failed for ${name}"
    fi
    [[ -x "${out}" ]] || die "Blood build did not produce executable ${out}"
    built_bins+=("${name}:${out}")
  done

  for entry in "${built_bins[@]}"; do
    name="${entry%%:*}"
    built="${entry#*:}"
    deploy_file_copy "${built}" "/usr/local/bin/${name}" "0755" "root" "root"
    log "installed /usr/local/bin/${name}"
  done
}

blood_install() {
  blood_ensure
  blood_build_and_install
}

blood_status() {
  local ver="not installed"
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    ver="(dry-run detection skipped)"
  else
    local bin
    if bin="$(blood_detect_bin 2>/dev/null)"; then
      ver="$(run_as_user "${bin}" --version 2>&1 | head -n1 || true) (${bin})"
    fi
  fi
  printf '%s\n' "${ver}"
}
