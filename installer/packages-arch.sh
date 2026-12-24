#!/usr/bin/env bash
# shellcheck shell=bash
# CachyOS / Arch Linux official package installation + optional AUR
# (ladspa-bs2b). Sourced by install.sh on Arch-family systems.

# Check whether an NVIDIA open-kernel module package is already installed
# (e.g. CachyOS's prebuilt linux-cachyos-nvidia-open, which conflicts with
# nvidia-open-dkms if installed on top of it).
packages_arch_has_nvidia_kernel_pkg() {
  command -v pacman >/dev/null 2>&1 || return 1
  pacman -Qq 2>/dev/null | grep -Eq '^(nvidia-open|nvidia-open-dkms|nvidia-open-lts|linux-.*-nvidia-open)$'
}

# Detect a non-stock kernel so NVIDIA can be installed via DKMS + headers.
packages_arch_has_custom_kernel() {
  local p
  for p in linux-cachyos linux-zen linux-lts linux-hardened linux-rt linux-rt-lts; do
    if command -v pacman >/dev/null 2>&1 && pacman -Q -- "${p}" >/dev/null 2>&1; then
      return 0
    fi
  done
  return 1
}

# Check whether Arch's [multilib] repository is enabled (needed for 32-bit
# Steam/Proton Vulkan/OpenGL libraries).
packages_arch_has_multilib() {
  if command -v pacman-conf >/dev/null 2>&1; then
    pacman-conf --repo-list 2>/dev/null | grep -qx 'multilib' && return 0
  fi
  if [[ -f /etc/pacman.conf ]]; then
    grep -Eq '^[[:space:]]*\[multilib\][[:space:]]*$' /etc/pacman.conf && return 0
  fi
  return 1
}

# Enable [multilib] in /etc/pacman.conf if it is commented out (required for
# Steam, lib32-nvidia-utils, lib32-vulkan-icd-loader, and lib32-mangohud).
packages_arch_ensure_multilib() {
  if packages_arch_has_multilib; then
    ARCH_MULTILIB_ENABLED=1
    return 0
  fi
  [[ -f /etc/pacman.conf ]] || return 1
  if ! grep -Eq '^[[:space:]]*#[[:space:]]*\[multilib\][[:space:]]*$' /etc/pacman.conf; then
    warn "[multilib] stanza not found in /etc/pacman.conf; enable it manually for Steam/32-bit Proton"
    return 1
  fi
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] enable [multilib] in /etc/pacman.conf"
    ARCH_MULTILIB_ENABLED=1
    return 0
  fi
  log "enabling [multilib] repository in /etc/pacman.conf (for Steam & 32-bit NVIDIA Vulkan)"
  backup_file /etc/pacman.conf
  local tmp
  tmp="$(mktemp /etc/pacman.conf.gwm.XXXXXX)"
  awk '
    /^[[:space:]]*#[[:space:]]*\[multilib\][[:space:]]*$/ {
      print "[multilib]"
      in_ml = 1
      next
    }
    in_ml && /^[[:space:]]*#[[:space:]]*Include[[:space:]]*=/ {
      sub(/^[[:space:]]*#[[:space:]]*/, "")
      print
      in_ml = 0
      next
    }
    { in_ml = 0; print }
  ' /etc/pacman.conf > "${tmp}"
  chmod 0644 -- "${tmp}"
  chown root:root -- "${tmp}" 2>/dev/null || true
  mv -Tf -- "${tmp}" /etc/pacman.conf
  ARCH_MULTILIB_ENABLED=1
  return 0
}

ARCH_PACKAGES=(
  hyprland
  quickshell
  uwsm
  hypridle
  hyprlock
  hyprpolkitagent
  xdg-desktop-portal-hyprland
  xdg-desktop-portal-kde
  xdg-desktop-portal-gtk
  wlopm
  greetd
  greetd-tuigreet
  ghostty
  dolphin
  kio-extras
  ffmpegthumbs
  qt6-imageformats
  qt6-wayland
  udisks2
  nvidia-utils
  vulkan-icd-loader
  libva-nvidia-driver
  playerctl
  libnotify
  breeze
  pipewire
  pipewire-alsa
  pipewire-pulse
  wireplumber
  lsp-plugins-lv2
  deepfilternet-ladspa
  libmysofa
  libbs2b
  ladspa
  networkmanager
  bluez
  bluez-utils
  inter-font
  ttf-jetbrains-mono
  ttf-liberation
  noto-fonts-emoji
  breeze-icons
  qt6ct
  gnome-keyring
  xdg-utils
  xdg-user-dirs
  python
  cliphist
  wl-clipboard
  wtype
  grim
  slurp
  ddcutil
  lm_sensors
  zram-generator
  ethtool
  clang
  curl
  git
  github-cli
  aws-cli-v2
  base-devel
  cmake
  ninja
  meson
  pkgconf
  qt6-tools
  ripgrep
  fd
  fzf
  jq
  unzip
  zip
  openssh
  docker
  docker-compose
  docker-buildx
  openrazer-driver-dkms
  openrazer-daemon
  python-openrazer
  mpv
  gamescope
  mangohud
)

# Matching kernel headers are required by openrazer-driver-dkms (and nvidia-open-dkms).
for _k in linux linux-cachyos linux-zen linux-lts linux-hardened linux-rt linux-rt-lts; do
  if command -v pacman >/dev/null 2>&1 && pacman -Q -- "${_k}" >/dev/null 2>&1; then
    ARCH_PACKAGES+=("${_k}-headers")
  fi
done
unset _k

if ! packages_arch_has_nvidia_kernel_pkg; then
  if packages_arch_has_custom_kernel; then
    ARCH_PACKAGES+=(nvidia-open-dkms)
  else
    ARCH_PACKAGES+=(nvidia-open)
  fi
fi

ARCH_MULTILIB_ENABLED=0
if packages_arch_has_multilib; then
  ARCH_MULTILIB_ENABLED=1
  ARCH_PACKAGES+=(lib32-nvidia-utils lib32-vulkan-icd-loader lib32-pipewire steam lib32-mangohud)
fi

packages_arch_missing() {
  local p
  for p in "${ARCH_PACKAGES[@]}"; do
    if ! pacman -Q -- "${p}" >/dev/null 2>&1; then
      printf '%s\n' "${p}"
    fi
  done
}

packages_arch_status() {
  if ! command -v pacman >/dev/null 2>&1; then
    printf 'pacman not found\n'
    return 0
  fi
  local missing
  missing="$(packages_arch_missing)"
  if [[ -z "${missing}" ]]; then
    printf 'all %d official packages installed\n' "${#ARCH_PACKAGES[@]}"
  else
    printf '%d/%d missing: %s\n' \
      "$(printf '%s\n' "${missing}" | wc -l | tr -d ' ')" \
      "${#ARCH_PACKAGES[@]}" \
      "$(printf '%s' "${missing}" | tr '\n' ' ')"
  fi
}

# Clone and build a single AUR package as TARGET_USER, then install the
# resulting package as root. Avoids requiring an interactive sudo prompt.
aur_build_makepkg() {
  local pkg="$1"
  if ! command -v git >/dev/null 2>&1 || ! command -v makepkg >/dev/null 2>&1; then
    warn "cannot build AUR package '${pkg}': git/makepkg (base-devel) not installed"
    return 1
  fi
  local aur_dir="${TARGET_HOME}/.cache/gwm/aur/${pkg}"
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] build AUR ${pkg} as ${TARGET_USER} under ${aur_dir}"
    log "[dry-run] pacman -U --noconfirm ${aur_dir}/*.pkg.tar.*"
    return 0
  fi
  install -d -m 0755 -o "${TARGET_USER}" -g "${TARGET_GROUP}" \
    "${TARGET_HOME}/.cache" "${TARGET_HOME}/.cache/gwm" "${TARGET_HOME}/.cache/gwm/aur"
  rm -rf -- "${aur_dir}"
  if ! run_as_user git clone --depth 1 -- "https://aur.archlinux.org/${pkg}.git" "${aur_dir}"; then
    warn "failed to clone AUR package ${pkg}"
    return 1
  fi
  if ! run_as_user bash -c 'cd "$1" && makepkg --noconfirm --nodeps --cleanbuild' _ "${aur_dir}"; then
    warn "makepkg failed for ${pkg}"
    return 1
  fi
  local built=()
  mapfile -t built < <(find "${aur_dir}" -maxdepth 1 -type f -name '*.pkg.tar.*' | sort)
  if [[ "${#built[@]}" -eq 0 ]]; then
    warn "no package artifact produced for ${pkg}"
    return 1
  fi
  run_cmd pacman -U --noconfirm -- "${built[@]}" || return 1
  return 0
}

aur_install() {
  local pkg="$1"
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] AUR install ${pkg} via helper (paru/yay/pikaur) or makepkg fallback"
    return 0
  fi
  local helper=""
  for candidate in paru yay pikaur trizen; do
    if command -v "${candidate}" >/dev/null 2>&1; then
      helper="${candidate}"
      break
    fi
  done
  if [[ -n "${helper}" ]]; then
    log "installing AUR package '${pkg}' via ${helper} as ${TARGET_USER}"
    if run_as_user "${helper}" -S --needed --noconfirm -- "${pkg}"; then
      return 0
    fi
    warn "${helper} failed for ${pkg}; trying makepkg fallback"
  fi
  aur_build_makepkg "${pkg}"
}

packages_arch_install() {
  command -v pacman >/dev/null 2>&1 || die "pacman not found; this installer module is for Arch/CachyOS"

  if [[ "${ARCH_MULTILIB_ENABLED:-0}" -ne 1 ]]; then
    if packages_arch_ensure_multilib; then
      ARCH_PACKAGES+=(lib32-nvidia-utils lib32-vulkan-icd-loader lib32-pipewire steam lib32-mangohud)
    fi
  fi

  local missing=()
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] pacman -Syu --needed --noconfirm ${ARCH_PACKAGES[*]}"
  else
    mapfile -t missing < <(packages_arch_missing)
    if [[ "${#missing[@]}" -gt 0 ]]; then
      log "installing ${#missing[@]} missing official package(s)"
      run_cmd pacman -Syu --needed --noconfirm -- "${missing[@]}"
    else
      log "all ${#ARCH_PACKAGES[@]} official packages already installed"
    fi
  fi

  if [[ "${ARCH_MULTILIB_ENABLED:-0}" -ne 1 ]]; then
    warn "[multilib] repo is disabled in /etc/pacman.conf; enable [multilib] and install lib32-nvidia-utils + lib32-vulkan-icd-loader for Steam/32-bit Proton"
  fi

  # Optional AUR BS2B LADSPA plugin (provides /usr/lib/ladspa/bs2b.so).
  if [[ -f /usr/lib/ladspa/bs2b.so ]]; then
    log "BS2B LADSPA plugin already present at /usr/lib/ladspa/bs2b.so"
  elif command -v pacman >/dev/null 2>&1 && pacman -Q -- ladspa-bs2b >/dev/null 2>&1; then
    log "AUR package ladspa-bs2b already installed"
  else
    log "installing ladspa-bs2b from the AUR (provides /usr/lib/ladspa/bs2b.so)"
    if ! aur_install "ladspa-bs2b"; then
      warn "ladspa-bs2b could not be installed automatically; install it from the AUR before running --sync"
    fi
  fi

  # First-class Hex voice dictation (AUR hex-bin); opt out with --skip-hex.
  if [[ "${WITH_HEX:-1}" -eq 1 ]]; then
    if command -v pacman >/dev/null 2>&1 && pacman -Q -- hex-bin >/dev/null 2>&1; then
      log "AUR package hex-bin already installed"
    else
      log "installing hex-bin from the AUR (Anomaly Hex voice dictation)"
      aur_install "hex-bin" || warn "hex-bin could not be installed automatically; gwm-hex.service stays ConditionPathExists-gated"
    fi
  else
    log "--skip-hex: skipping AUR hex-bin installation"
  fi

  # OpenCode Desktop client (AUR opencode-desktop-bin); opt out with --skip-opencode.
  if [[ "${SKIP_OPENCODE:-0}" -ne 1 ]]; then
    if command -v pacman >/dev/null 2>&1 && (pacman -Q -- opencode-desktop-bin >/dev/null 2>&1 || pacman -Q -- opencode-desktop >/dev/null 2>&1); then
      log "AUR package opencode-desktop already installed"
    else
      log "installing opencode-desktop-bin from the AUR (OpenCode Desktop)"
      aur_install "opencode-desktop-bin" || warn "opencode-desktop-bin could not be installed automatically; install it from the AUR later"
    fi
  else
    log "--skip-opencode: skipping AUR opencode-desktop-bin installation"
  fi

  # Google Chrome (AUR google-chrome); opt out with --skip-devtools.
  if [[ "${SKIP_DEVTOOLS:-0}" -ne 1 ]]; then
    if command -v pacman >/dev/null 2>&1 && pacman -Q -- google-chrome >/dev/null 2>&1; then
      log "AUR package google-chrome already installed"
    else
      log "installing google-chrome from the AUR"
      aur_install "google-chrome" || warn "google-chrome could not be installed automatically; install it from the AUR later"
    fi
  else
    log "--skip-devtools: skipping AUR google-chrome installation"
  fi
  # Razer Viper V3 Pro native Qt6 GUI (AUR libopenrazer + razergenie).
  if command -v pacman >/dev/null 2>&1 && pacman -Q -- razergenie >/dev/null 2>&1; then
    log "AUR package razergenie already installed"
  else
    log "installing libopenrazer + razergenie from the AUR (Razer Viper V3 Pro DPI/8K polling/battery GUI)"
    aur_install "libopenrazer" || warn "libopenrazer could not be installed automatically"
    aur_install "razergenie" || warn "razergenie could not be installed automatically; openrazer-daemon still works via CLI/Python"
  fi

  # 1Password desktop app (AUR 1password); opt out with --skip-1password.
  if [[ "${WITH_1PASSWORD:-1}" -eq 1 ]]; then
    if [[ -x /opt/1Password/1password ]] || (command -v pacman >/dev/null 2>&1 && pacman -Q -- 1password >/dev/null 2>&1); then
      log "1Password already installed"
    else
      log "importing 1Password PGP signing key and installing AUR '1password'"
      if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
        log "[dry-run] curl -fsSL https://downloads.1password.com/linux/keys/1password.asc | gpg --import (as ${TARGET_USER})"
      else
        run_as_user bash -c 'curl -fsSL https://downloads.1password.com/linux/keys/1password.asc | gpg --import >/dev/null 2>&1' \
          || warn "could not import 1Password PGP key; AUR signature check may prompt or fail"
      fi
      aur_install "1password" || warn "1Password could not be installed automatically; gwm-1password.service stays ConditionPathExists-gated"
    fi
  else
    log "--skip-1password: skipping AUR 1password installation"
  fi
}
