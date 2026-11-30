#!/usr/bin/env bash
# Deploy/sync Beyerdynamic MMX 330 PRO PipeWire, WirePlumber, and systemd audio
# configs into ~/.config/, mute unused Realtek ALC4080 ALSA capture inputs, and
# restart user audio services with verified defaults.
#
# Usage:
#   gwm-audio-sync.sh [--dry-run] [--no-restart] [--source-dir <dir>]

set -euo pipefail

SELF_PATH="$(readlink -f -- "${BASH_SOURCE[0]}" 2>/dev/null || printf '%s' "${BASH_SOURCE[0]}")"
SELF_DIR="$(cd -- "$(dirname -- "${SELF_PATH}")" && pwd)"

if [[ -d "${SELF_DIR}/../../configs" ]]; then
  REPO_ROOT="$(cd -- "${SELF_DIR}/../.." && pwd)"
else
  REPO_ROOT="${GWM_REPO_ROOT:-/run/media/gal-borinc/Second/projects/gwm}"
fi

DEFAULT_SINK="effect_input.mmx330_music"
DEFAULT_SOURCE="effect_output.mmx330_studio_mic"
ALC4080_USB_VENDOR="0db0"
ALC4080_USB_PRODUCT="422d"

DRY_RUN=0
NO_RESTART=0
SOURCE_DIR=""

usage() {
  cat <<'EOF'
Usage: gwm-audio-sync.sh [--dry-run] [--no-restart] [--source-dir <dir>]

Idempotently symlinks MMX 330 PRO PipeWire/WirePlumber/systemd configs into
~/.config/, mutes unused Realtek ALC4080 ALSA capture inputs (Analog In, Line),
restarts PipeWire + WirePlumber user services, and verifies default sink/source.

Options:
  --dry-run           Print planned actions without modifying files or services
  --no-restart        Update symlinks and ALSA mixer only; skip systemd restarts
  --source-dir <dir>  Override audio configs source directory
  -h, --help          Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --no-restart)
      NO_RESTART=1
      shift
      ;;
    --source-dir)
      if [[ $# -lt 2 || -z "$2" ]]; then
        echo "[gwm-audio-sync] error: --source-dir requires a directory argument" >&2
        exit 2
      fi
      SOURCE_DIR="$2"
      shift 2
      ;;
    --source-dir=*)
      SOURCE_DIR="${1#*=}"
      if [[ -z "${SOURCE_DIR}" ]]; then
        echo "[gwm-audio-sync] error: --source-dir requires a non-empty value" >&2
        exit 2
      fi
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "[gwm-audio-sync] error: unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

run_cmd() {
  if [[ "${DRY_RUN}" -eq 1 ]]; then
    printf '[dry-run] %s\n' "$*"
  else
    "$@"
  fi
}

resolve_source_dir() {
  if [[ -n "${SOURCE_DIR}" ]]; then
    readlink -f -- "${SOURCE_DIR}" 2>/dev/null || printf '%s' "${SOURCE_DIR}"
    return 0
  fi

  local candidate
  for candidate in \
    "${SELF_DIR}/../audio" \
    "/usr/local/share/gwm/configs/audio" \
    "${REPO_ROOT}/configs/audio"; do
    if [[ -d "${candidate}" ]]; then
      readlink -f -- "${candidate}" 2>/dev/null || printf '%s' "${candidate}"
      return 0
    fi
  done

  return 1
}

detect_alc4080_card() {
  local card_path card_num vid pid
  for card_path in /sys/class/sound/card[0-9]*; do
    [[ -e "${card_path}" ]] || continue
    if [[ -r "${card_path}/device/../idVendor" && -r "${card_path}/device/../idProduct" ]]; then
      vid="$(tr -d '[:space:]' < "${card_path}/device/../idVendor" | tr '[:upper:]' '[:lower:]')"
      pid="$(tr -d '[:space:]' < "${card_path}/device/../idProduct" | tr '[:upper:]' '[:lower:]')"
      if [[ "${vid}" == "${ALC4080_USB_VENDOR}" && "${pid}" == "${ALC4080_USB_PRODUCT}" ]]; then
        card_num="${card_path##*card}"
        printf '%s\n' "${card_num}"
        return 0
      fi
    fi
  done

  # Fallback: match ALSA card ID "Audio" (USB-Audio) from /proc/asound/cards
  if [[ -r /proc/asound/cards ]]; then
    local fallback
    fallback="$(awk '/^[[:space:]]*[0-9]+[[:space:]]+\[Audio[[:space:]]*\]:[[:space:]]*USB-Audio/ { print $1; exit }' /proc/asound/cards)"
    if [[ -n "${fallback}" ]]; then
      printf '%s\n' "${fallback}"
      return 0
    fi
  fi

  return 1
}

find_pw_node_id() {
  local target_name="$1"
  command -v pw-dump >/dev/null 2>&1 || return 1
  command -v python3 >/dev/null 2>&1 || return 1

  pw-dump Node 2>/dev/null | python3 -c '
import json, sys
target = sys.argv[1]
try:
    objs = json.load(sys.stdin)
except Exception:
    sys.exit(1)
for obj in objs:
    props = (obj.get("info") or {}).get("props") or {}
    if props.get("node.name") == target:
        print(obj["id"])
        sys.exit(0)
sys.exit(1)
' "${target_name}"
}

get_wpctl_default_node_name() {
  local alias_name="$1"
  wpctl inspect "${alias_name}" 2>/dev/null | awk -F'"' '/node\.name[[:space:]]*=/ { print $2; exit }'
}

sync_config_group() {
  local src_subdir="$1"
  local dst_dir="$2"
  local count=0
  local src_file base

  if [[ ! -d "${src_subdir}" ]]; then
    echo "[gwm-audio-sync] warning: missing source directory ${src_subdir} (skipping)" >&2
    return 0
  fi

  run_cmd mkdir -p "${dst_dir}"

  # Clean up broken symlinks in dst_dir that previously pointed into configs/audio/
  if [[ -d "${dst_dir}" ]]; then
    local existing target
    for existing in "${dst_dir}"/*.conf; do
      [[ -L "${existing}" && ! -e "${existing}" ]] || continue
      target="$(readlink -- "${existing}" 2>/dev/null || true)"
      if [[ "${target}" == *"/configs/audio/"* ]]; then
        echo "[gwm-audio-sync] Removing stale broken symlink: ${existing} -> ${target}"
        run_cmd rm -f "${existing}"
      fi
    done
  fi

  for src_file in "${src_subdir}"/*.conf; do
    [[ -f "${src_file}" ]] || continue
    base="$(basename -- "${src_file}")"
    run_cmd ln -sfn "${src_file}" "${dst_dir}/${base}"
    count=$((count + 1))
  done

  if [[ "${count}" -eq 0 ]]; then
    echo "[gwm-audio-sync] warning: no *.conf files found in ${src_subdir}" >&2
  fi
}

mute_unused_alc4080_captures() {
  if ! command -v amixer >/dev/null 2>&1; then
    echo "[gwm-audio-sync] warning: 'amixer' not found; skipping ALSA capture mute" >&2
    return 0
  fi

  local card_num
  if ! card_num="$(detect_alc4080_card)"; then
    echo "[gwm-audio-sync] warning: Realtek ALC4080 (${ALC4080_USB_VENDOR}:${ALC4080_USB_PRODUCT}) not found; skipping ALSA capture mute" >&2
    return 0
  fi

  echo "[gwm-audio-sync] Tuning ALC4080 (card ${card_num}) capture mixer (mute unused, Mic preamp 100% / +12 dB)..."
  local ctrl
  for ctrl in "Analog In" "Line"; do
    if amixer -c "${card_num}" sget "${ctrl}" >/dev/null 2>&1; then
      run_cmd amixer -c "${card_num}" -q sset "${ctrl}" nocap 0%
    else
      echo "[gwm-audio-sync] warning: ALSA control '${ctrl}' not present on card ${card_num}" >&2
    fi
  done
  if amixer -c "${card_num}" sget "Mic" >/dev/null 2>&1; then
    run_cmd amixer -c "${card_num}" -q sset "Mic" cap 100%
  fi
}

restart_and_verify_audio() {
  if [[ "${NO_RESTART}" -eq 1 ]]; then
    echo "[gwm-audio-sync] Skipping PipeWire/WirePlumber restart (--no-restart)."
    return 0
  fi

  if [[ "${DRY_RUN}" -eq 1 ]]; then
    run_cmd systemctl --user daemon-reload
    run_cmd systemctl --user restart pipewire.service pipewire-pulse.service wireplumber.service
    echo "[dry-run] Wait for ${DEFAULT_SINK} and ${DEFAULT_SOURCE} and verify via wpctl set-default"
    return 0
  fi

  if ! command -v systemctl >/dev/null 2>&1; then
    echo "[gwm-audio-sync] warning: 'systemctl' not found; skipping service restart" >&2
    return 0
  fi

  if ! systemctl --user show-environment >/dev/null 2>&1; then
    echo "[gwm-audio-sync] warning: systemd --user bus unavailable; symlinks updated, skipping live restart" >&2
    return 0
  fi

  echo "[gwm-audio-sync] Reloading user systemd units and restarting PipeWire stack..."
  systemctl --user daemon-reload
  systemctl --user restart pipewire.service pipewire-pulse.service wireplumber.service

  if ! command -v wpctl >/dev/null 2>&1; then
    echo "[gwm-audio-sync] warning: 'wpctl' not found; skipping default sink/source check" >&2
    return 0
  fi

  local sink_id="" source_id="" cur_sink="" cur_source="" attempt
  for attempt in $(seq 1 25); do
    [[ -n "${sink_id}" ]] || sink_id="$(find_pw_node_id "${DEFAULT_SINK}" || true)"
    [[ -n "${source_id}" ]] || source_id="$(find_pw_node_id "${DEFAULT_SOURCE}" || true)"
    cur_sink="$(get_wpctl_default_node_name @DEFAULT_AUDIO_SINK@ || true)"
    cur_source="$(get_wpctl_default_node_name @DEFAULT_AUDIO_SOURCE@ || true)"
    if [[ -n "${sink_id}" && -n "${source_id}" && -n "${cur_sink}" && -n "${cur_source}" ]]; then
      break
    fi
    sleep 0.4
  done

  if [[ -n "${sink_id}" ]]; then
    if [[ "${cur_sink}" != "${DEFAULT_SINK}" ]]; then
      wpctl set-default "${sink_id}" || true
      for attempt in $(seq 1 10); do
        cur_sink="$(get_wpctl_default_node_name @DEFAULT_AUDIO_SINK@ || true)"
        [[ "${cur_sink}" == "${DEFAULT_SINK}" ]] && break
        sleep 0.25
      done
    fi
    echo "[gwm-audio-sync] Default sink  : ${cur_sink:-unknown} (id=${sink_id})"
  else
    echo "[gwm-audio-sync] warning: virtual sink '${DEFAULT_SINK}' did not appear after restart" >&2
  fi

  if [[ -n "${source_id}" ]]; then
    if [[ "${cur_source}" != "${DEFAULT_SOURCE}" ]]; then
      wpctl set-default "${source_id}" || true
      for attempt in $(seq 1 10); do
        cur_source="$(get_wpctl_default_node_name @DEFAULT_AUDIO_SOURCE@ || true)"
        [[ "${cur_source}" == "${DEFAULT_SOURCE}" ]] && break
        sleep 0.25
      done
    fi
    echo "[gwm-audio-sync] Default source: ${cur_source:-unknown} (id=${source_id})"
  else
    echo "[gwm-audio-sync] warning: virtual source '${DEFAULT_SOURCE}' did not appear after restart" >&2
  fi

  local hw_mic_id=""
  hw_mic_id="$(find_pw_node_id "alsa_input.usb-Generic_USB_Audio-00.HiFi__Mic__source" || true)"
  if [[ -n "${hw_mic_id}" ]]; then
    wpctl set-volume "${hw_mic_id}" 1.0 || true
  fi
}

main() {
  shopt -s nullglob

  local resolved_src
  if ! resolved_src="$(resolve_source_dir)"; then
    echo "[gwm-audio-sync] error: could not locate configs/audio directory (pass --source-dir <dir>)" >&2
    exit 1
  fi

  if [[ ! -d "${resolved_src}" ]]; then
    echo "[gwm-audio-sync] error: audio source directory does not exist: ${resolved_src}" >&2
    exit 1
  fi

  local cfg_home="${XDG_CONFIG_HOME:-${HOME}/.config}"
  echo "[gwm-audio-sync] Syncing audio configs: ${resolved_src} -> ${cfg_home}"

  sync_config_group "${resolved_src}/pipewire"        "${cfg_home}/pipewire/pipewire.conf.d"
  sync_config_group "${resolved_src}/pipewire-client" "${cfg_home}/pipewire/client.conf.d"
  sync_config_group "${resolved_src}/pipewire-pulse"  "${cfg_home}/pipewire/pipewire-pulse.conf.d"
  sync_config_group "${resolved_src}/wireplumber"     "${cfg_home}/wireplumber/wireplumber.conf.d"
  sync_config_group "${resolved_src}/systemd"         "${cfg_home}/systemd/user/pipewire.service.d"

  mute_unused_alc4080_captures
  restart_and_verify_audio

  echo "[gwm-audio-sync] Done."
}

main
