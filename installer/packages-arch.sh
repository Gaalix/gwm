#!/usr/bin/env bash
# shellcheck shell=bash
# CachyOS / Arch Linux official package installation + optional AUR
# (ladspa-bs2b). Sourced by install.sh on Arch-family systems.

# Detect a non-stock kernel so NVIDIA can be installed via DKMS.
packages_arch_has_custom_kernel() {
  local p
  for p in linux-cachyos linux-zen linux-lts linux-hardened linux-rt linux-rt-lts; do
    if command -v pacman >/dev/null 2>&1 && pacman -Q -- "${p}" >/dev/null 2>&1; then
      return 0
    fi
  done
  return 1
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
  nvidia-utils
  libva-nvidia-driver
  playerctl
  libnotify
  breeze
  pipewire
  pipewire-pulse
  wireplumber
  lsp-plugins-lv2
  deepfilternet-ladspa
  libmysofa
  libbs2b
  ladspa
  inter-font
  ttf-jetbrains-mono
  noto-fonts-emoji
  breeze-icons
  qt6ct
  gnome-keyring
  cliphist
  wl-clipboard
  grim
  slurp
  ddcutil
  lm_sensors
  zram-generator
  ethtool
  clang
  curl
  git
)

if packages_arch_has_custom_kernel; then
  ARCH_PACKAGES+=(nvidia-open-dkms)
else
  ARCH_PACKAGES+=(nvidia-open)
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

  # Optional tools enabled explicitly by flags.
  if [[ "${WITH_HEX:-0}" -eq 1 ]]; then
    log "--with-hex requested: attempting AUR install 'hex-bin'"
    aur_install "hex-bin" || warn "optional hex-bin package was not installed; gwm-hex.service stays ConditionPathExists-gated"
  fi
  if [[ "${WITH_1PASSWORD:-0}" -eq 1 ]]; then
    log "--with-1password requested: attempting AUR install '1password'"
    aur_install "1password" || warn "optional 1Password package was not installed; gwm-1password.service stays ConditionPathExists-gated"
  fi
}
