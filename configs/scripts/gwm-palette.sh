#!/usr/bin/env bash
# Fuzzel --dmenu window switcher and quick-action command palette for gwm.
# Uses `gwmctl --json` and explicit in-repo Fuzzel config (never touches ~/.config/).

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"
FUZZEL_CONFIG="${REPO_ROOT}/configs/fuzzel/fuzzel.ini"

# Resolve gwmctl from PATH or local cargo build outputs.
if command -v gwmctl >/dev/null 2>&1; then
  GWMCTL="gwmctl"
elif [[ -x "${REPO_ROOT}/target/debug/gwmctl" ]]; then
  GWMCTL="${REPO_ROOT}/target/debug/gwmctl"
elif [[ -x "${REPO_ROOT}/target/release/gwmctl" ]]; then
  GWMCTL="${REPO_ROOT}/target/release/gwmctl"
else
  echo "error: gwmctl binary not found in PATH or target/{debug,release}" >&2
  exit 1
fi

if ! command -v fuzzel >/dev/null 2>&1; then
  echo "error: fuzzel not found in PATH" >&2
  exit 1
fi

WINDOWS_JSON="$("${GWMCTL}" --json windows)"

build_entries() {
  if command -v jq >/dev/null 2>&1; then
    printf '%s\n' "${WINDOWS_JSON}" | jq -r '
      .windows[]? |
      (if .focused then "*" else " " end) as $mark |
      (.title // .app_id // "window") as $label |
      (.app_id // "-") as $app |
      "win:\(.id)\t\($mark) [\(.output_connector)] \($label) — \($app)"
    '
  elif command -v python3 >/dev/null 2>&1; then
    python3 -c '
import json, sys
data = json.load(sys.stdin)
for w in data.get("windows", []):
    mark = "*" if w.get("focused") else " "
    label = (w.get("title") or w.get("app_id") or "window").replace("\t", " ").replace("\n", " ")
    app = (w.get("app_id") or "-").replace("\t", " ").replace("\n", " ")
    print(f"win:{w[\"id\"]}\t{mark} [{w.get(\"output_connector\", \"?\")}] {label} — {app}")
' <<< "${WINDOWS_JSON}"
  else
    echo "error: neither jq nor python3 is installed to parse gwmctl JSON" >&2
    exit 1
  fi

  cat <<'EOF'
act:swap-outputs	Action: Swap Outputs (DP-1 <-> HDMI-A-1)
act:move-other	Action: Move Focused Window to Other Monitor
act:move-primary	Action: Move Focused Window to DP-1 (Primary)
act:move-secondary	Action: Move Focused Window to HDMI-A-1 (Secondary)
act:maximize	Action: Toggle Maximize
act:fullscreen	Action: Toggle Fullscreen
act:snap-dev-left	Action: Snap 65/35 Dev Split Left
act:snap-dev-right	Action: Snap 65/35 Dev Split Right
act:snap-half-left	Action: Snap 50/50 Split Left
act:snap-half-right	Action: Snap 50/50 Split Right
act:close	Action: Close Focused Window
act:reload	Action: Reload Config (config.toml)
EOF
}

MENU_DATA="$(build_entries)"
if [[ -z "${MENU_DATA}" ]]; then
  exit 0
fi

# Present only the human-readable labels to Fuzzel and map the chosen line back to its key.
DISPLAY_LINES="$(printf '%s\n' "${MENU_DATA}" | cut -f2-)"

FUZZEL_ARGS=(--dmenu --index --prompt "Window / Action > ")
if [[ -f "${FUZZEL_CONFIG}" ]]; then
  FUZZEL_ARGS+=(--config "${FUZZEL_CONFIG}")
fi

SELECTED_INDEX="$(printf '%s\n' "${DISPLAY_LINES}" | fuzzel "${FUZZEL_ARGS[@]}" || true)"
if [[ -z "${SELECTED_INDEX}" ]]; then
  exit 0
fi

LINE_NUM=$((SELECTED_INDEX + 1))
SELECTED_KEY="$(printf '%s\n' "${MENU_DATA}" | sed -n "${LINE_NUM}p" | cut -f1)"

case "${SELECTED_KEY}" in
  win:*)
    "${GWMCTL}" focus "${SELECTED_KEY#win:}"
    ;;
  act:swap-outputs)
    "${GWMCTL}" swap-outputs
    ;;
  act:move-other)
    "${GWMCTL}" move-output other
    ;;
  act:move-primary)
    "${GWMCTL}" move-output primary
    ;;
  act:move-secondary)
    "${GWMCTL}" move-output secondary
    ;;
  act:maximize)
    "${GWMCTL}" maximize
    ;;
  act:fullscreen)
    "${GWMCTL}" fullscreen
    ;;
  act:snap-dev-left)
    "${GWMCTL}" snap dev-split-left
    ;;
  act:snap-dev-right)
    "${GWMCTL}" snap dev-split-right
    ;;
  act:snap-half-left)
    "${GWMCTL}" snap half-left
    ;;
  act:snap-half-right)
    "${GWMCTL}" snap half-right
    ;;
  act:close)
    "${GWMCTL}" close
    ;;
  act:reload)
    "${GWMCTL}" reload
    ;;
  *)
    exit 0
    ;;
esac
