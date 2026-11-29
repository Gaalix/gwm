#!/usr/bin/env bash
# Capture a region or output screenshot under gwm (wlr-screencopy + grim/slurp),
# copy PNG to the Wayland clipboard, save to ~/Pictures/Screenshots/, and send
# a desktop notification with image preview and Open action.

set -euo pipefail

MODE="${1:-region}"
OUTPUT_ARG="${2:-}"

SAVE_DIR="${XDG_PICTURES_DIR:-$HOME/Pictures}/Screenshots"
mkdir -p "${SAVE_DIR}"
TIMESTAMP="$(date +%Y-%m-%d_%H-%M-%S)"
FILE="${SAVE_DIR}/${TIMESTAMP}.png"

if ! command -v grim >/dev/null 2>&1; then
  echo "error: 'grim' not found in PATH" >&2
  exit 1
fi

case "${MODE}" in
  region)
    if ! command -v slurp >/dev/null 2>&1; then
      echo "error: 'slurp' not found in PATH" >&2
      exit 1
    fi
    # Exit cleanly if the user cancels selection with Esc.
    if ! GEOM="$(slurp -b '#00000088' -c '#5E9EFF' -s '#5E9EFF22' -w 2)"; then
      exit 0
    fi
    if [[ -z "${GEOM}" ]]; then
      exit 0
    fi
    grim -g "${GEOM}" "${FILE}"
    LABEL="Region screenshot"
    ;;
  output)
    TARGET_OUTPUT="${OUTPUT_ARG}"
    if [[ -z "${TARGET_OUTPUT}" ]] && command -v gwmctl >/dev/null 2>&1 && [[ -n "${GWM_SOCKET:-}" ]]; then
      if command -v python3 >/dev/null 2>&1; then
        TARGET_OUTPUT="$(gwmctl windows --json 2>/dev/null | python3 -c '
import json, sys
try:
    data = json.load(sys.stdin)
    wins = data.get("windows", []) if isinstance(data, dict) else data
    for w in wins:
        if isinstance(w, dict) and w.get("focused") and w.get("output_connector"):
            print(w["output_connector"])
            break
except Exception:
    pass
' 2>/dev/null || true)"
      fi
    fi
    if [[ -n "${TARGET_OUTPUT}" ]]; then
      grim -o "${TARGET_OUTPUT}" "${FILE}"
      LABEL="Screenshot (${TARGET_OUTPUT})"
    else
      grim "${FILE}"
      LABEL="Full screenshot"
    fi
    ;;
  *)
    echo "Usage: $(basename -- "$0") [region|output [connector]]" >&2
    exit 2
    ;;
esac

if [[ ! -s "${FILE}" ]]; then
  rm -f "${FILE}"
  exit 1
fi

if command -v wl-copy >/dev/null 2>&1; then
  wl-copy -t image/png < "${FILE}"
fi

if command -v notify-send >/dev/null 2>&1; then
  BASENAME="$(basename -- "${FILE}")"
  (
    ACTION="$(notify-send \
      -a "Screenshot" \
      -i "${FILE}" \
      -A "open=Open" \
      "${LABEL}" \
      "Copied to clipboard · ${BASENAME}" 2>/dev/null || true)"
    if [[ "${ACTION}" == "open" ]] && command -v xdg-open >/dev/null 2>&1; then
      xdg-open "${FILE}" >/dev/null 2>&1 &
    fi
  ) >/dev/null 2>&1 &
fi

printf '%s\n' "${FILE}"
