#!/usr/bin/env bash
# shellcheck shell=bash
# Ubuntu 26.04 LTS package installation, Quickshell 0.3.2 source build, and
# SHA256-verified DeepFilterNet v0.5.6 LADSPA plugin. Sourced by install.sh.

UBUNTU_PACKAGES=(
  hyprland
  hypridle
  hyprlock
  hyprpolkitagent
  xdg-desktop-portal
  xdg-desktop-portal-hyprland
  xdg-desktop-portal-kde
  xdg-desktop-portal-gtk
  wlopm
  uwsm
  greetd
  tuigreet
  ghostty
  dolphin
  nvidia-driver-595-open
  nvidia-vaapi-driver
  linux-headers-generic
  playerctl
  libnotify-bin
  kde-style-breeze
  libpam-gnome-keyring
  pipewire
  pipewire-pulse
  wireplumber
  libspa-0.2-modules-extra
  lsp-plugins-lv2
  bs2b-ladspa
  libmysofa1
  gnome-keyring
  qt6ct
  qt6-wayland
  fonts-inter
  fonts-jetbrains-mono
  fonts-noto-color-emoji
  cliphist
  wl-clipboard
  grim
  slurp
  ddcutil
  lm-sensors
  systemd-zram-generator
  ethtool
  clang
  wtype
  curl
  git
  gh
  build-essential
  cmake
  ninja-build
  pkg-config
  ripgrep
  fd-find
  fzf
  jq
  unzip
  zip
  openssh-client
  mpv
  gamescope
  mangohud
)

UBUNTU_QUICKSHELL_BUILD_DEPS=(
  git
  cmake
  ninja-build
  pkg-config
  build-essential
  qt6-base-dev
  qt6-declarative-dev
  qt6-declarative-private-dev
  qt6-wayland-dev
  qt6-wayland-private-dev
  qt6-shadertools-dev
  qt6-svg-dev
  libgl1-mesa-dev
  libgles2-mesa-dev
  libegl1-mesa-dev
  libdrm-dev
  libgbm-dev
  libcli11-dev
  libjemalloc-dev
  libpam0g-dev
  libpolkit-agent-1-dev
  libpulse-dev
  libpipewire-0.3-dev
  wayland-protocols
  libwayland-dev
  libxkbcommon-dev
)

UBUNTU_QUICKSHELL_VERSION="0.3.2"
UBUNTU_QUICKSHELL_REPO="https://github.com/quickshell-mirror/quickshell.git"
UBUNTU_DEEPFILTER_URL="https://github.com/Rikorose/DeepFilterNet/releases/download/v0.5.6/libdeep_filter_ladspa-0.5.6-x86_64-unknown-linux-gnu.so"
UBUNTU_DEEPFILTER_SHA256="2ca3205c2911d389604a826a240e745597d50252b5cab81c8248252b335e2236"
UBUNTU_DEEPFILTER_DEST="/usr/local/lib/ladspa/libdeep_filter_ladspa.so"

packages_ubuntu_status() {
  if ! command -v dpkg-query >/dev/null 2>&1; then
    printf 'dpkg-query not found\n'
    return 0
  fi
  local missing=() p
  for p in "${UBUNTU_PACKAGES[@]}"; do
    if ! dpkg-query -W -f='${Status}' "${p}" 2>/dev/null | grep -q 'install ok installed'; then
      missing+=("${p}")
    fi
  done
  if [[ "${#missing[@]}" -eq 0 ]]; then
    printf 'all %d APT packages installed\n' "${#UBUNTU_PACKAGES[@]}"
  else
    printf '%d/%d missing: %s\n' "${#missing[@]}" "${#UBUNTU_PACKAGES[@]}" "${missing[*]}"
  fi
}

ubuntu_apt_install_best_effort() {
  local -a pkgs=("$@")
  [[ "${#pkgs[@]}" -gt 0 ]] || return 0
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] apt-get install -y --no-install-recommends ${pkgs[*]}"
    return 0
  fi
  if DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends -- "${pkgs[@]}"; then
    return 0
  fi
  warn "bulk apt install failed; retrying each package individually"
  local p failed=0
  for p in "${pkgs[@]}"; do
    if ! DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends -- "${p}"; then
      warn "APT package unavailable: ${p}"
      failed=1
    fi
  done
  return "${failed}"
}

ubuntu_quickshell_detected_version() {
  local bin=""
  if command -v quickshell >/dev/null 2>&1; then
    bin="quickshell"
  elif command -v qs >/dev/null 2>&1; then
    bin="qs"
  fi
  [[ -n "${bin}" ]] || return 1
  "${bin}" --version 2>&1 | extract_version
}

ubuntu_install_quickshell() {
  local current=""
  current="$(ubuntu_quickshell_detected_version || true)"
  if [[ "${current}" == "${UBUNTU_QUICKSHELL_VERSION}" ]]; then
    log "Quickshell ${current} already installed"
    return 0
  fi

  log "building Quickshell ${UBUNTU_QUICKSHELL_VERSION} from source"
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] apt-get install -y ${UBUNTU_QUICKSHELL_BUILD_DEPS[*]}"
    log "[dry-run] clone ${UBUNTU_QUICKSHELL_REPO} tag v${UBUNTU_QUICKSHELL_VERSION} (or QUICKSHELL_SOURCE_DIR)"
    log "[dry-run] cmake -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr/local -DBUILD_TESTING=OFF -DCRASH_HANDLER=OFF && cmake --build && cmake --install"
    return 0
  fi

  ubuntu_apt_install_best_effort "${UBUNTU_QUICKSHELL_BUILD_DEPS[@]}" \
    || warn "some Quickshell build dependencies were unavailable; build may fail"

  local src_dir="${QUICKSHELL_SOURCE_DIR:-/var/cache/gwm/src/quickshell}"
  local build_dir="/var/cache/gwm/build/quickshell"
  if [[ -n "${QUICKSHELL_SOURCE_DIR:-}" ]]; then
    [[ -d "${src_dir}" ]] || die "QUICKSHELL_SOURCE_DIR does not exist: ${src_dir}"
  else
    rm -rf -- "${src_dir}"
    mkdir -p -- "$(dirname "${src_dir}")"
    if command -v git >/dev/null 2>&1; then
      if ! git clone --depth 1 --branch "v${UBUNTU_QUICKSHELL_VERSION}" -- "${UBUNTU_QUICKSHELL_REPO}" "${src_dir}"; then
        # Fallback to release tarball if git clone is blocked/unavailable.
        local tarball="/var/cache/gwm/src/quickshell-v${UBUNTU_QUICKSHELL_VERSION}.tar.gz"
        fetch_file "https://github.com/quickshell-mirror/quickshell/archive/refs/tags/v${UBUNTU_QUICKSHELL_VERSION}.tar.gz" "${tarball}" \
          || die "failed to fetch Quickshell v${UBUNTU_QUICKSHELL_VERSION} source"
        mkdir -p -- "${src_dir}"
        tar -xzf "${tarball}" -C "${src_dir}" --strip-components=1 \
          || die "failed to extract Quickshell source"
      fi
    else
      local tarball="/var/cache/gwm/src/quickshell-v${UBUNTU_QUICKSHELL_VERSION}.tar.gz"
      fetch_file "https://github.com/quickshell-mirror/quickshell/archive/refs/tags/v${UBUNTU_QUICKSHELL_VERSION}.tar.gz" "${tarball}" \
        || die "failed to fetch Quickshell v${UBUNTU_QUICKSHELL_VERSION} source"
      mkdir -p -- "${src_dir}"
      tar -xzf "${tarball}" -C "${src_dir}" --strip-components=1 \
        || die "failed to extract Quickshell source"
    fi
  fi

  rm -rf -- "${build_dir}"
  mkdir -p -- "${build_dir}"
  (
    cd -- "${src_dir}" || exit 1
    cmake -S . -B "${build_dir}" -G Ninja \
      -DCMAKE_BUILD_TYPE=Release \
      -DCMAKE_INSTALL_PREFIX=/usr/local \
      -DBUILD_TESTING=OFF \
      -DCRASH_HANDLER=OFF
    cmake --build "${build_dir}" --parallel "$(nproc 2>/dev/null || echo 4)"
    cmake --install "${build_dir}"
  ) || die "Quickshell ${UBUNTU_QUICKSHELL_VERSION} build/install failed"

  # Quickshell also exposes the short 'qs' command used by Hyprland keybinds.
  if [[ -x /usr/local/bin/quickshell && ! -e /usr/local/bin/qs ]]; then
    backup_file /usr/local/bin/qs
    ln -s -- /usr/local/bin/quickshell /usr/local/bin/qs
  fi

  current="$(ubuntu_quickshell_detected_version || true)"
  if [[ "${current}" != "${UBUNTU_QUICKSHELL_VERSION}" ]]; then
    die "Quickshell version check failed (expected ${UBUNTU_QUICKSHELL_VERSION}, got '${current:-none}')"
  fi
  log "Quickshell ${current} installed to /usr/local"
}

ubuntu_install_deepfilter() {
  local dest="${UBUNTU_DEEPFILTER_DEST}"
  if [[ -f "${dest}" ]]; then
    local have
    have="$(sha256sum "${dest}" | awk '{print $1}')"
    if [[ "${have}" == "${UBUNTU_DEEPFILTER_SHA256}" ]]; then
      log "DeepFilterNet v0.5.6 LADSPA plugin already verified at ${dest}"
      return 0
    fi
    warn "existing ${dest} checksum mismatch; replacing"
  fi

  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] download ${UBUNTU_DEEPFILTER_URL}"
    log "[dry-run] verify sha256 ${UBUNTU_DEEPFILTER_SHA256}"
    log "[dry-run] install -Dm755 to ${dest}"
    return 0
  fi

  local cache_dir="/var/cache/gwm"
  local archive="${DEEPFILTER_SO_ARCHIVE:-${cache_dir}/libdeep_filter_ladspa-0.5.6-x86_64-unknown-linux-gnu.so}"
  mkdir -p -- "${cache_dir}"
  if [[ ! -f "${archive}" ]]; then
    log "downloading DeepFilterNet v0.5.6 LADSPA plugin"
    fetch_file "${UBUNTU_DEEPFILTER_URL}" "${archive}" || die "failed to download DeepFilterNet LADSPA plugin"
  fi
  local actual
  actual="$(sha256sum "${archive}" | awk '{print $1}')"
  if [[ "${actual}" != "${UBUNTU_DEEPFILTER_SHA256}" ]]; then
    # Drop a corrupt cached download, then retry once from upstream.
    if [[ -z "${DEEPFILTER_SO_ARCHIVE:-}" && "${archive}" == "${cache_dir}/"* ]]; then
      warn "cached DeepFilterNet plugin hash mismatch; re-downloading"
      rm -f -- "${archive}"
      fetch_file "${UBUNTU_DEEPFILTER_URL}" "${archive}" || die "failed to download DeepFilterNet LADSPA plugin"
      actual="$(sha256sum "${archive}" | awk '{print $1}')"
    fi
    [[ "${actual}" == "${UBUNTU_DEEPFILTER_SHA256}" ]] || die "DeepFilterNet SHA256 mismatch: expected ${UBUNTU_DEEPFILTER_SHA256}, got ${actual}"
  fi
  install -d -m 0755 -- "$(dirname "${dest}")"
  backup_file "${dest}"
  install -m 0755 -o root -g root -- "${archive}" "${dest}"
  log "installed verified DeepFilterNet plugin -> ${dest}"
}

packages_ubuntu_install() {
  command -v apt-get >/dev/null 2>&1 || die "apt-get not found; this installer module is for Ubuntu"

  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] apt-get update"
    log "[dry-run] apt-get install -y --no-install-recommends ${UBUNTU_PACKAGES[*]}"
  else
    log "updating APT package index and installing desktop/DSP packages"
    run_cmd env DEBIAN_FRONTEND=noninteractive apt-get update
    ubuntu_apt_install_best_effort "${UBUNTU_PACKAGES[@]}" \
      || warn "some APT packages failed; continuing"
  fi

  ubuntu_install_quickshell
  ubuntu_install_deepfilter

  if [[ "${WITH_HEX:-0}" -eq 1 ]]; then
    log "--with-hex requested: install the 'hex-bin' dictation tool manually (or provide /usr/bin/hex); gwm-hex.service is ConditionPathExists-gated"
  fi
  if [[ "${WITH_1PASSWORD:-0}" -eq 1 ]]; then
    log "--with-1password requested: install 1Password to /opt/1Password (or provide /opt/1Password/1password); gwm-1password.service is ConditionPathExists-gated"
  fi
}
