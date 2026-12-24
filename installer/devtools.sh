#!/usr/bin/env bash
# shellcheck shell=bash
# Dev & browser essentials: nvm + latest LTS Node.js + pnpm, Docker socket +
# group, and Google Chrome on Ubuntu (Arch installs google-chrome via AUR).
# Sourced by install.sh. Opt out with --skip-devtools.

NVM_VERSION="v0.42.0"
NVM_INSTALL_URL="https://raw.githubusercontent.com/nvm-sh/nvm/${NVM_VERSION}/install.sh"
GWM_NODE_LINK_DIR=""

devtools_update_rc_block() {
  local rc_file="$1"
  local marker_begin="# BEGIN GWM NVM"
  local marker_end="# END GWM NVM"

  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] ensure ${marker_begin} block in ${rc_file}"
    return 0
  fi

  if [[ -f "${rc_file}" ]]; then
    backup_file "${rc_file}"
  fi

  local tmp
  tmp="$(mktemp /tmp/gwm-rc.XXXXXX)"
  if [[ -f "${rc_file}" ]]; then
    awk -v b="${marker_begin}" -v e="${marker_end}" '
      $0 == b { skip = 1; next }
      $0 == e { skip = 0; next }
      !skip { print }
    ' "${rc_file}" > "${tmp}"
  fi

  cat >> "${tmp}" <<'EOF'
# BEGIN GWM NVM
export NVM_DIR="${NVM_DIR:-$HOME/.nvm}"
[ -s "$NVM_DIR/nvm.sh" ] && . "$NVM_DIR/nvm.sh"
[ -s "$NVM_DIR/bash_completion" ] && . "$NVM_DIR/bash_completion"
# END GWM NVM
EOF

  chown "${TARGET_USER}:${TARGET_GROUP}" "${tmp}" 2>/dev/null || true
  chmod 0644 "${tmp}"
  mv -Tf -- "${tmp}" "${rc_file}"
}

devtools_install_nvm_node_pnpm() {
  local nvm_dir="${TARGET_HOME}/.nvm"
  local node_link_parent="${TARGET_HOME}/.local/share/gwm-node"
  local node_link="${node_link_parent}/current"

  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] install nvm ${NVM_VERSION} -> ${nvm_dir} (PROFILE=/dev/null)"
    log "[dry-run] nvm install --lts && nvm alias default lts/* && install pnpm"
    log "[dry-run] link ${node_link} -> active LTS node bin directory"
    devtools_update_rc_block "${TARGET_HOME}/.bashrc"
    if [[ -f "${TARGET_HOME}/.zshrc" || "${TARGET_SHELL}" == */zsh ]]; then
      devtools_update_rc_block "${TARGET_HOME}/.zshrc"
    fi
    return 0
  fi

  if [[ ! -s "${nvm_dir}/nvm.sh" ]]; then
    log "installing nvm ${NVM_VERSION} for ${TARGET_USER} -> ${nvm_dir}"
    local tmp_script
    tmp_script="$(mktemp /tmp/gwm-nvm-install.XXXXXX.sh)"
    if ! curl -fsSL --proto '=https' --tlsv1.2 --retry 3 -- "${NVM_INSTALL_URL}" -o "${tmp_script}"; then
      rm -f -- "${tmp_script}"
      warn "failed to download nvm ${NVM_VERSION}; skipping Node.js/pnpm setup"
      return 1
    fi
    chmod 0644 -- "${tmp_script}"
    run_as_user env "NVM_DIR=${nvm_dir}" "PROFILE=/dev/null" bash "${tmp_script}" \
      || warn "nvm installer returned non-zero"
    rm -f -- "${tmp_script}"
  else
    log "nvm already installed at ${nvm_dir}"
  fi

  if [[ ! -s "${nvm_dir}/nvm.sh" ]]; then
    warn "nvm.sh missing at ${nvm_dir}; skipping Node.js LTS & pnpm"
    return 1
  fi

  log "installing latest LTS Node.js and pnpm via nvm for ${TARGET_USER}"
  local node_bin=""
  node_bin="$(run_as_user env "NVM_DIR=${nvm_dir}" bash -c '
    set -euo pipefail
    . "$NVM_DIR/nvm.sh"
    nvm install --lts >/dev/null
    nvm alias default "lts/*" >/dev/null
    nvm use default >/dev/null
    if ! command -v pnpm >/dev/null 2>&1; then
      if command -v corepack >/dev/null 2>&1; then
        corepack enable >/dev/null 2>&1 && corepack prepare pnpm@latest --activate >/dev/null 2>&1 || npm install -g pnpm >/dev/null
      else
        npm install -g pnpm >/dev/null
      fi
    fi
    dirname -- "$(command -v node)"
  ' 2>/dev/null || true)"

  if [[ -n "${node_bin}" && -d "${node_bin}" ]]; then
    ensure_dir_user "${TARGET_HOME}/.local" 0755
    ensure_dir_user "${TARGET_HOME}/.local/share" 0755
    ensure_dir_user "${node_link_parent}" 0755
    rm -rf -- "${node_link}"
    ln -s -- "${node_bin}" "${node_link}"
    chown -h "${TARGET_USER}:${TARGET_GROUP}" "${node_link}" 2>/dev/null || true
    log "linked active LTS Node/pnpm bin: ${node_link} -> ${node_bin}"
  else
    warn "could not resolve active LTS Node bin directory after nvm install"
  fi

  devtools_update_rc_block "${TARGET_HOME}/.bashrc"
  if [[ -f "${TARGET_HOME}/.zshrc" || "${TARGET_SHELL}" == */zsh ]]; then
    devtools_update_rc_block "${TARGET_HOME}/.zshrc"
  fi
}

devtools_install_chrome_ubuntu() {
  [[ "${DISTRO_FAMILY:-}" == "ubuntu" ]] || return 0
  if command -v google-chrome-stable >/dev/null 2>&1 || command -v google-chrome >/dev/null 2>&1; then
    log "Google Chrome already installed"
    return 0
  fi
  local deb_url="https://dl.google.com/linux/direct/google-chrome-stable_current_amd64.deb"
  local deb_cache="/var/cache/gwm/google-chrome-stable_current_amd64.deb"
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] download ${deb_url} -> ${deb_cache} and install via apt-get"
    return 0
  fi
  install -d -m 0755 /var/cache/gwm
  log "downloading Google Chrome (.deb) for Ubuntu"
  if ! curl -fsSL --proto '=https' --tlsv1.2 --retry 3 -- "${deb_url}" -o "${deb_cache}"; then
    warn "failed to download Google Chrome .deb; install manually later"
    return 0
  fi
  DEBIAN_FRONTEND=noninteractive apt-get install -y "${deb_cache}" \
    || warn "apt-get install Google Chrome .deb failed"
}

devtools_install_awscli_ubuntu() {
  [[ "${DISTRO_FAMILY:-}" == "ubuntu" ]] || return 0
  if command -v aws >/dev/null 2>&1 && aws --version 2>&1 | grep -q '^aws-cli/2\.'; then
    log "AWS CLI v2 already installed"
    return 0
  fi
  local zip_url="https://awscli.amazonaws.com/awscli-exe-linux-x86_64.zip"
  local zip_cache="/var/cache/gwm/awscli-exe-linux-x86_64.zip"
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] download ${zip_url} -> ${zip_cache} and install AWS CLI v2 to /usr/local/bin/aws"
    return 0
  fi
  if ! command -v unzip >/dev/null 2>&1; then
    warn "unzip not found; skipping AWS CLI v2 install on Ubuntu"
    return 0
  fi
  install -d -m 0755 /var/cache/gwm
  log "downloading AWS CLI v2 for Ubuntu"
  if ! curl -fsSL --proto '=https' --tlsv1.2 --retry 3 -- "${zip_url}" -o "${zip_cache}"; then
    warn "failed to download AWS CLI v2; install manually later"
    return 0
  fi
  local tmp
  tmp="$(mktemp -d /tmp/gwm-awscli.XXXXXX)"
  if ! unzip -q "${zip_cache}" -d "${tmp}"; then
    rm -rf -- "${tmp}"
    warn "failed to extract ${zip_cache}"
    return 0
  fi
  "${tmp}/aws/install" --update --install-dir /usr/local/aws-cli --bin-dir /usr/local/bin \
    || warn "AWS CLI v2 installer failed"
  rm -rf -- "${tmp}"
}

devtools_install_1password_ubuntu() {
  [[ "${DISTRO_FAMILY:-}" == "ubuntu" ]] || return 0
  [[ "${WITH_1PASSWORD:-1}" -eq 1 ]] || return 0
  if [[ -x /opt/1Password/1password ]]; then
    log "1Password already installed"
    return 0
  fi
  local deb_url="https://downloads.1password.com/linux/debian/amd64/stable/1password-latest.deb"
  local deb_cache="/var/cache/gwm/1password-latest.deb"
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] download ${deb_url} -> ${deb_cache} and install via apt-get"
    return 0
  fi
  install -d -m 0755 /var/cache/gwm
  log "downloading 1Password (.deb) for Ubuntu"
  if ! curl -fsSL --proto '=https' --tlsv1.2 --retry 3 -- "${deb_url}" -o "${deb_cache}"; then
    warn "failed to download 1Password .deb; install manually later"
    return 0
  fi
  DEBIAN_FRONTEND=noninteractive apt-get install -y "${deb_cache}" \
    || warn "apt-get install 1Password .deb failed"
}

devtools_configure_docker() {
  local has_socket=0 cand
  for cand in /etc/systemd/system/docker.socket /usr/lib/systemd/system/docker.socket /lib/systemd/system/docker.socket; do
    if [[ -f "${cand}" ]]; then
      has_socket=1
      break
    fi
  done
  if [[ "${has_socket}" -eq 1 ]]; then
    # Socket-activate dockerd on demand so boot stays fast and idle RAM stays low.
    system_service_enable docker.socket
  fi
  if getent group docker >/dev/null 2>&1; then
    if id -nG "${TARGET_USER}" 2>/dev/null | tr ' ' '\n' | grep -qx 'docker'; then
      log "user ${TARGET_USER} is already in group docker"
    else
      log "adding ${TARGET_USER} to group docker"
      run_cmd usermod -aG docker "${TARGET_USER}"
      ledger_add_group "${TARGET_USER}:docker"
    fi
  fi
}

devtools_status() {
  local chrome="missing" gh="missing" aws="missing" node="missing" pnpm="missing" steam="missing"
  if command -v google-chrome-stable >/dev/null 2>&1 || command -v google-chrome >/dev/null 2>&1; then
    chrome="ok"
  fi
  if command -v gh >/dev/null 2>&1; then
    gh="$(gh --version 2>/dev/null | head -n1 | awk '{print $3}' || echo ok)"
  fi
  if command -v aws >/dev/null 2>&1; then
    aws="$(aws --version 2>&1 | head -n1 | awk '{print $1}' | sed 's|^aws-cli/||' || echo ok)"
  fi
  local node_bin="${TARGET_HOME}/.local/share/gwm-node/current/node"
  local pnpm_bin="${TARGET_HOME}/.local/share/gwm-node/current/pnpm"
  if [[ -x "${node_bin}" ]]; then
    node="$("${node_bin}" --version 2>/dev/null || echo ok)"
  elif command -v node >/dev/null 2>&1; then
    node="$(node --version 2>/dev/null || echo ok)"
  fi
  if [[ -x "${pnpm_bin}" ]]; then
    pnpm="$("${pnpm_bin}" --version 2>/dev/null || echo ok)"
  elif command -v pnpm >/dev/null 2>&1; then
    pnpm="$(pnpm --version 2>/dev/null || echo ok)"
  fi
  if command -v steam >/dev/null 2>&1; then
    steam="ok"
  fi
  printf 'chrome=%s gh=%s aws=%s node=%s pnpm=%s steam=%s\n' "${chrome}" "${gh}" "${aws}" "${node}" "${pnpm}" "${steam}"
}

devtools_apply() {
  if [[ "${SKIP_DEVTOOLS:-0}" -eq 1 ]]; then
    log "--skip-devtools: skipping nvm/Node LTS/pnpm, Chrome, AWS CLI, and Docker setup"
    return 0
  fi
  section "Dev Tools, Browser & Node LTS (nvm + pnpm + Chrome + AWS CLI + 1Password + Docker)"
  devtools_install_chrome_ubuntu
  devtools_install_awscli_ubuntu
  devtools_install_1password_ubuntu
  devtools_install_nvm_node_pnpm || true
  devtools_configure_docker
}
