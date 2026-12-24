#!/usr/bin/env bash
# shellcheck shell=bash
# GWM installer shared helpers (sourced by install.sh).
#
# Requires these globals to be set by install.sh before use:
#   REPO_ROOT, DRY_RUN, DISTRO_FAMILY, DISTRO_ID, DISTRO_VERSION,
#   TARGET_USER, TARGET_GROUP, TARGET_UID, TARGET_GID, TARGET_HOME,
#   GREETER_USER, CURRENT_LINK, RELEASES_ROOT, DATA_ROOT,
#   BS2B_SO, DEEPFILTER_SO, SOFA_NORMALIZE, DEPLOY_ROOT,
#   QUICKSHELL_BIN, HEX_BIN, WITH_HEX, WITH_1PASSWORD

# ---------------------------------------------------------------------------
# Logging & command execution
# ---------------------------------------------------------------------------
log()  { printf '[gwm] %s\n' "$*"; }
info() { printf '[gwm] %s\n' "$*"; }
warn() { printf '[gwm] warning: %s\n' "$*" >&2; }
die()  { printf '[gwm] error: %s\n' "$*" >&2; exit 1; }

section() {
  printf '\n[gwm] ── %s ──\n' "$*"
}

# Run a command, or only print it when DRY_RUN=1.
run_cmd() {
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    local out="[dry-run]"
    local a
    for a in "$@"; do out+=" $(printf '%q' "$a")"; done
    log "$out"
    return 0
  fi
  "$@"
}

# Run a command as the target desktop user with a deterministic user env.
# Usage: run_as_user <cmd> [args...]
run_as_user() {
  local uid="${TARGET_UID}" home="${TARGET_HOME}" user="${TARGET_USER}"
  local -a envs=(
    "HOME=${home}"
    "USER=${user}"
    "LOGNAME=${user}"
    "PATH=${home}/.blood/bin:${home}/.local/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
    "XDG_CONFIG_HOME=${home}/.config"
    "XDG_CACHE_HOME=${home}/.cache"
    "XDG_DATA_HOME=${home}/.local/share"
    "XDG_STATE_HOME=${home}/.local/state"
    "XDG_RUNTIME_DIR=/run/user/${uid}"
    "DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/${uid}/bus"
  )
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    local out="[dry-run] runuser -u ${user} -- env"
    local e
    for e in "${envs[@]}"; do out+=" $(printf '%q' "$e")"; done
    local a
    for a in "$@"; do out+=" $(printf '%q' "$a")"; done
    log "$out"
    return 0
  fi
  # Unprivileged invocations (e.g. --status) cannot use runuser even when
  # they already run as the target desktop user.
  if [[ "${EUID}" -ne 0 && "${uid}" == "${EUID}" ]]; then
    env "${envs[@]}" "$@"
    return $?
  fi
  runuser -u "${user}" -- env "${envs[@]}" "$@"
}

# Detect runtime binary paths rendered into systemd units.
detect_runtime_bins() {
  if [[ -x /usr/bin/quickshell ]]; then
    QUICKSHELL_BIN="/usr/bin/quickshell"
  else
    QUICKSHELL_BIN="/usr/local/bin/quickshell"
  fi

  local candidate
  HEX_BIN="/usr/bin/hex"
  for candidate in \
    "/usr/bin/hex" \
    "/usr/local/bin/hex" \
    "${TARGET_HOME}/.local/bin/hex"; do
    if [[ -x "${candidate}" ]]; then
      HEX_BIN="${candidate}"
      break
    fi
  done
  export QUICKSHELL_BIN HEX_BIN
}

# ---------------------------------------------------------------------------
# Version helpers
# ---------------------------------------------------------------------------
# version_ge <actual> <required> -> 0 when actual >= required.
version_ge() {
  local actual="${1#v}" required="${2#v}"
  [[ -n "${actual}" && -n "${required}" ]] || return 1
  [[ "$(printf '%s\n%s\n' "${required}" "${actual}" | sort -V | head -n1)" == "${required}" ]]
}

# Extract the first x.y.z (or x.y) numeric version from a command's output.
extract_version() {
  grep -oE '[0-9]+(\.[0-9]+)+' | head -n1 || true
}

# ---------------------------------------------------------------------------
# JSON / filesystem
# ---------------------------------------------------------------------------
json_escape() {
  local s="${1-}"
  s="${s//\\/\\\\}"
  s="${s//\"/\\\"}"
  s="${s//$'\t'/\\t}"
  s="${s//$'\n'/\\n}"
  printf '%s' "${s}"
}

json_unescape() {
  local s="${1-}"
  s="${s//\\\"/\"}"
  s="${s//\\\\/\\}"
  printf '%s' "${s}"
}

ensure_dir() {
  local dir="$1" mode="${2:-0755}" owner="${3:-}" group="${4:-}"
  if [[ ! -d "${dir}" ]]; then
    run_cmd install -d -m "${mode}" "${dir}"
    if [[ -n "${owner}" && "${DRY_RUN:-0}" -ne 1 ]]; then
      chown "${owner}${group:+:${group}}" "${dir}"
    fi
  elif [[ -n "${owner}" && "${DRY_RUN:-0}" -ne 1 ]]; then
    # Keep an existing directory's owner unless it's clearly unowned by us.
    local cur_owner
    cur_owner="$(stat -c '%U' "${dir}" 2>/dev/null || true)"
    if [[ -n "${cur_owner}" && "${cur_owner}" != "${owner}" && "${dir}" == "${TARGET_HOME}"/* ]]; then
      chown "${owner}${group:+:${group}}" "${dir}" 2>/dev/null || true
    fi
  fi
}

ensure_dir_user() {
  ensure_dir "$1" "${2:-0755}" "${TARGET_USER}" "${TARGET_GROUP}"
}

# Remove a symlink only if it points into a GWM-managed release tree.
remove_managed_symlink() {
  local path="$1"
  [[ -L "${path}" ]] || return 0
  local target
  target="$(readlink -- "${path}" 2>/dev/null || true)"
  case "${target}" in
    "${CURRENT_LINK}"*|"${RELEASES_ROOT}"*|/usr/local/share/gwm/*)
      run_cmd rm -f -- "${path}"
      ;;
  esac
}

# ---------------------------------------------------------------------------
# Template rendering & hardcoded-path guard
# ---------------------------------------------------------------------------
assert_no_hardcoded_paths() {
  local file="$1"
  # Split forbidden literals so the guard itself never embeds a hardcoded
  # personal username or removable-media mount path.
  local forbidden_user="gal-""borinc"
  local forbidden_media="/run/""media/"
  local hit
  if hit="$(grep -nE "${forbidden_user}|${forbidden_media}" "${file}" 2>/dev/null | head -n5)" && [[ -n "${hit}" ]]; then
    die "hardcoded personal path in ${file}:
${hit}"
  fi
  if hit="$(grep -nE '@(DATA_ROOT|HOME|USER|GROUP|GREETER_USER|BS2B_SO|DEEPFILTER_SO|SOFA_NORMALIZE|QUICKSHELL_BIN|HEX_BIN)@' "${file}" 2>/dev/null | head -n5)" && [[ -n "${hit}" ]]; then
    die "unrendered template token in ${file}:
${hit}"
  fi
}

# render_template <src> <dst> [mode]
# Renders all GWM tokens and always writes dst (release staging uses this even
# during --dry-run, into a throwaway staging directory).
render_template() {
  local src="$1" dst="$2" mode="${3:-0644}"
  if [[ ! -f "${src}" ]]; then
    warn "missing template: ${src}"
    return 0
  fi
  local tmp
  tmp="$(mktemp "${TMPDIR:-/tmp}/gwm-render.XXXXXX")"
  if ! GWM_DATA_ROOT="${DATA_ROOT}" \
       GWM_HOME="${TARGET_HOME}" \
       GWM_USER="${TARGET_USER}" \
       GWM_GROUP="${TARGET_GROUP}" \
       GWM_GREETER_USER="${GREETER_USER}" \
       GWM_BS2B_SO="${BS2B_SO}" \
       GWM_DEEPFILTER_SO="${DEEPFILTER_SO}" \
       GWM_SOFA_NORMALIZE="${SOFA_NORMALIZE}" \
       GWM_QUICKSHELL_BIN="${QUICKSHELL_BIN:-/usr/local/bin/quickshell}" \
       GWM_HEX_BIN="${HEX_BIN:-/usr/bin/hex}" \
       awk '
         function repl(s, from, to,    i, out) {
           if (from == "") return s
           out = ""
           while ((i = index(s, from)) > 0) {
             out = out substr(s, 1, i - 1) to
             s = substr(s, i + length(from))
           }
           return out s
         }
         {
           line = $0
           # @SOFA_NORMALIZE@ is either an indented line on its own (current
           # config) or inline after "normalize =". Emit a valid line only
           # when PipeWire >= 1.6.8; omit it completely on older PipeWire.
           if (line ~ /^[[:space:]]*(normalize[[:space:]]*=[[:space:]]*)?@SOFA_NORMALIZE@[[:space:]]*$/) {
             if (ENVIRON["GWM_SOFA_NORMALIZE"] == "1") {
               match(line, /^[[:space:]]*/)
               indent = substr(line, 1, RLENGTH)
               print indent "normalize = true"
             }
             next
           }
           line = repl(line, "@DATA_ROOT@", ENVIRON["GWM_DATA_ROOT"])
           line = repl(line, "@HOME@", ENVIRON["GWM_HOME"])
           line = repl(line, "@USER@", ENVIRON["GWM_USER"])
           line = repl(line, "@GROUP@", ENVIRON["GWM_GROUP"])
           line = repl(line, "@GREETER_USER@", ENVIRON["GWM_GREETER_USER"])
           line = repl(line, "@BS2B_SO@", ENVIRON["GWM_BS2B_SO"])
           line = repl(line, "@DEEPFILTER_SO@", ENVIRON["GWM_DEEPFILTER_SO"])
           line = repl(line, "@QUICKSHELL_BIN@", ENVIRON["GWM_QUICKSHELL_BIN"])
           line = repl(line, "@HEX_BIN@", ENVIRON["GWM_HEX_BIN"])
           if (ENVIRON["GWM_SOFA_NORMALIZE"] == "1") {
             line = repl(line, "@SOFA_NORMALIZE@", "normalize = true")
           } else {
             line = repl(line, "@SOFA_NORMALIZE@", "")
           }
           print line
         }
       ' "${src}" > "${tmp}"; then
    rm -f -- "${tmp}"
    die "template render failed: ${src}"
  fi
  assert_no_hardcoded_paths "${tmp}"
  mkdir -p -- "$(dirname "${dst}")"
  chmod "${mode}" "${tmp}"
  mv -f -- "${tmp}" "${dst}"
}

# Dry-run-aware variant: validates the render but leaves the real dst alone.
template_render() {
  local src="$1" dst="$2" mode="${3:-0644}"
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    local tmp
    tmp="$(mktemp "${TMPDIR:-/tmp}/gwm-render-check.XXXXXX")"
    render_template "${src}" "${tmp}" "${mode}"
    rm -f -- "${tmp}"
    log "[dry-run] render ${src} -> ${dst}"
    return 0
  fi
  render_template "${src}" "${dst}" "${mode}"
}

# ---------------------------------------------------------------------------
# Ledger & backups (/var/lib/gwm/install-ledger.json)
# ---------------------------------------------------------------------------
LEDGER_FILE="${GWM_LEDGER_FILE:-/var/lib/gwm/install-ledger.json}"
LEDGER_DIR="$(dirname "${LEDGER_FILE}")"
BACKUP_DIR="${GWM_BACKUP_DIR:-/var/lib/gwm/backups}"

declare -a LEDGER_FILES=()
declare -a LEDGER_CREATED_PATHS=()
declare -a LEDGER_SYSTEM_UNITS=()
declare -a LEDGER_USER_UNITS=()
declare -a LEDGER_ADDED_GROUPS=()
declare -a LEDGER_RELEASES=()
declare -A LEDGER_SCALAR=()

ledger_scalar_has() {
  [[ -n "${LEDGER_SCALAR[$1]+x}" ]]
}

ledger_set_scalar() {
  LEDGER_SCALAR["$1"]="$2"
}

ledger_set_once() {
  local key="$1" value="$2"
  if ! ledger_scalar_has "${key}"; then
    LEDGER_SCALAR["${key}"]="${value}"
  fi
}

ledger_scalar_get() {
  local key="$1" default="${2-}"
  if ledger_scalar_has "${key}"; then
    printf '%s' "${LEDGER_SCALAR[${key}]}"
  else
    printf '%s' "${default}"
  fi
}

ledger_load() {
  LEDGER_FILES=()
  LEDGER_CREATED_PATHS=()
  LEDGER_SYSTEM_UNITS=()
  LEDGER_USER_UNITS=()
  LEDGER_ADDED_GROUPS=()
  LEDGER_RELEASES=()
  LEDGER_SCALAR=()
  [[ -f "${LEDGER_FILE}" ]] || return 0

  if ! grep -q '"schema"' "${LEDGER_FILE}" 2>/dev/null; then
    die "refusing to use malformed ledger: ${LEDGER_FILE}"
  fi

  local key value
  local parsed_scalars
  parsed_scalars="$(awk '
    /^[[:space:]]*"[A-Za-z0-9_]+"[[:space:]]*:[[:space:]]*"/ {
      line = $0
      sub(/^[[:space:]]*"/, "", line)
      key = line
      sub(/".*/, "", key)
      line = $0
      sub(/^[^:]*:[[:space:]]*"/, "", line)
      sub(/",?[[:space:]]*$/, "", line)
      printf "%s\t%s\n", key, line
    }
  ' "${LEDGER_FILE}")"
  while IFS=$'\t' read -r key value; do
    [[ -n "${key}" ]] || continue
    LEDGER_SCALAR["${key}"]="$(json_unescape "${value}")"
  done <<< "${parsed_scalars}"

  local type a b c d
  # Arrays are emitted one object per line; parse with quote-field splitting.
  local parsed
  parsed="$(awk '
    /"existed"[[:space:]]*:/ && /"path"[[:space:]]*:/ {
      n = split($0, f, "\"")
      printf "F\t%s\t%s\t%s\t%s\n", f[4], f[8], f[12], f[16]
      next
    }
    /"created_path"[[:space:]]*:/ {
      n = split($0, f, "\"")
      printf "C\t%s\n", f[4]
      next
    }
    /"system_unit"[[:space:]]*:/ {
      n = split($0, f, "\"")
      printf "S\t%s\n", f[4]
      next
    }
    /"user_unit"[[:space:]]*:/ {
      n = split($0, f, "\"")
      printf "U\t%s\n", f[4]
      next
    }
    /"added_group"[[:space:]]*:/ {
      n = split($0, f, "\"")
      printf "G\t%s\n", f[4]
      next
    }
    /"release_path"[[:space:]]*:/ {
      n = split($0, f, "\"")
      printf "R\t%s\t%s\n", f[4], f[8]
      next
    }
  ' "${LEDGER_FILE}")"

  while IFS=$'\t' read -r type a b c d; do
    case "${type}" in
      F) LEDGER_FILES+=("${a}"$'\t'"${b}"$'\t'"${c}"$'\t'"${d}") ;;
      C) LEDGER_CREATED_PATHS+=("${a}") ;;
      S) LEDGER_SYSTEM_UNITS+=("${a}") ;;
      U) LEDGER_USER_UNITS+=("${a}") ;;
      G) LEDGER_ADDED_GROUPS+=("${a}") ;;
      R) LEDGER_RELEASES+=("${a}"$'\t'"${b}") ;;
      *) ;;
    esac
  done <<< "${parsed}"
}

ledger_init() {
  if [[ -f "${LEDGER_FILE}" ]]; then
    ledger_load
  else
    LEDGER_SCALAR[schema]="1"
    LEDGER_SCALAR[created_at]="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  fi
  ledger_set_scalar updated_at "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  ledger_set_scalar repo_root "${REPO_ROOT}"
  ledger_set_scalar distro_family "${DISTRO_FAMILY}"
  ledger_set_scalar distro_id "${DISTRO_ID}"
  ledger_set_scalar distro_version "${DISTRO_VERSION}"
  ledger_set_scalar target_user "${TARGET_USER}"
  ledger_set_scalar target_group "${TARGET_GROUP}"
  ledger_set_scalar target_home "${TARGET_HOME}"
}

ledger_array_contains() {
  local needle="$1"; shift
  local item
  for item in "$@"; do
    [[ "${item}" == "${needle}" ]] && return 0
  done
  return 1
}

ledger_record_file() {
  local path="$1" existed="$2" backup="${3:-}" mode="${4:-}"
  local rec existing
  for rec in "${LEDGER_FILES[@]}"; do
    existing="${rec%%$'\t'*}"
    [[ "${existing}" == "${path}" ]] && return 0
  done
  LEDGER_FILES+=("${path}"$'\t'"${existed}"$'\t'"${backup}"$'\t'"${mode}")
  ledger_flush
}

ledger_add_created_path() {
  local path="$1"
  if ! ledger_array_contains "${path}" "${LEDGER_CREATED_PATHS[@]}"; then
    LEDGER_CREATED_PATHS+=("${path}")
    ledger_flush
  fi
}

ledger_add_system_unit() {
  local unit="$1"
  if ! ledger_array_contains "${unit}" "${LEDGER_SYSTEM_UNITS[@]}"; then
    LEDGER_SYSTEM_UNITS+=("${unit}")
    ledger_flush
  fi
}

ledger_add_user_unit() {
  local unit="$1"
  if ! ledger_array_contains "${unit}" "${LEDGER_USER_UNITS[@]}"; then
    LEDGER_USER_UNITS+=("${unit}")
    ledger_flush
  fi
}

ledger_add_group() {
  local ug="$1"
  if ! ledger_array_contains "${ug}" "${LEDGER_ADDED_GROUPS[@]}"; then
    LEDGER_ADDED_GROUPS+=("${ug}")
    ledger_flush
  fi
}

ledger_add_release() {
  local release="$1" path="$2"
  local rec
  for rec in "${LEDGER_RELEASES[@]}"; do
    [[ "${rec%%$'\t'*}" == "${release}" ]] && return 0
  done
  LEDGER_RELEASES+=("${release}"$'\t'"${path}")
  ledger_flush
}

ledger_emit_array() {
  local indent="$1"
  shift
  local -a items=("$@")
  local count="${#items[@]}"
  if [[ "${count}" -eq 0 ]]; then
    printf '%s[]' "${indent}"
    return 0
  fi
  printf '[\n'
  local i item
  for ((i = 0; i < count; i++)); do
    item="${items[$i]}"
    printf '%s  %s' "${indent}" "${item}"
    if (( i + 1 < count )); then printf ','; fi
    printf '\n'
  done
  printf '%s]' "${indent}"
}

ledger_flush() {
  [[ "${DRY_RUN:-0}" -eq 1 ]] && return 0
  mkdir -p -- "${LEDGER_DIR}" || die "cannot create ${LEDGER_DIR}"
  local updated tmp
  updated="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  LEDGER_SCALAR[updated_at]="${updated}"
  if ! ledger_scalar_has created_at; then
    LEDGER_SCALAR[created_at]="${updated}"
  fi
  tmp="${LEDGER_FILE}.tmp.$$"
  {
    printf '{\n'
    printf '  "schema": "1",\n'
    local key val
    local -a scalar_keys=(
      created_at updated_at repo_root distro_family distro_id distro_version
      target_user target_group target_home release previous_current
      current_preexisted releases_root_preexisted previous_dm previous_dm_link
      display_manager_preexisted greetd_enabled_before
    )
    local -A scalar_emitted=()
    scalar_emitted["schema"]=1
    for key in "${scalar_keys[@]}"; do
      scalar_emitted["${key}"]=1
      val="$(ledger_scalar_get "${key}" "")"
      printf '  "%s": "%s",\n' "${key}" "$(json_escape "${val}")"
    done
    local -a extra_scalar_keys=()
    local _k
    while IFS= read -r _k; do
      [[ -n "${_k}" ]] || continue
      [[ -n "${scalar_emitted[${_k}]:-}" ]] && continue
      [[ "${_k}" =~ ^[A-Za-z0-9_]+$ ]] || continue
      extra_scalar_keys+=("${_k}")
    done < <(printf '%s\n' "${!LEDGER_SCALAR[@]}" | sort)
    for key in "${extra_scalar_keys[@]}"; do
      val="$(ledger_scalar_get "${key}" "")"
      printf '  "%s": "%s",\n' "${key}" "$(json_escape "${val}")"
    done
    printf '  "files": '
    local -a file_items=()
    local rec p e b m item
    for rec in "${LEDGER_FILES[@]}"; do
      IFS=$'\t' read -r p e b m <<< "${rec}"
      file_items+=("{\"path\": \"$(json_escape "${p}")\", \"existed\": \"${e}\", \"backup\": \"$(json_escape "${b}")\", \"mode\": \"${m}\"}")
    done
    ledger_emit_array '  ' "${file_items[@]}"; printf ',\n'

    printf '  "created_paths": '
    local -a cp_items=()
    for p in "${LEDGER_CREATED_PATHS[@]}"; do
      cp_items+=("{\"created_path\": \"$(json_escape "${p}")\"}")
    done
    ledger_emit_array '  ' "${cp_items[@]}"; printf ',\n'

    printf '  "enabled_system_units": '
    local -a su_items=()
    for p in "${LEDGER_SYSTEM_UNITS[@]}"; do
      su_items+=("{\"system_unit\": \"$(json_escape "${p}")\"}")
    done
    ledger_emit_array '  ' "${su_items[@]}"; printf ',\n'

    printf '  "enabled_user_units": '
    local -a uu_items=()
    for p in "${LEDGER_USER_UNITS[@]}"; do
      uu_items+=("{\"user_unit\": \"$(json_escape "${p}")\"}")
    done
    ledger_emit_array '  ' "${uu_items[@]}"; printf ',\n'

    printf '  "added_groups": '
    local -a ag_items=()
    for p in "${LEDGER_ADDED_GROUPS[@]}"; do
      ag_items+=("{\"added_group\": \"$(json_escape "${p}")\"}")
    done
    ledger_emit_array '  ' "${ag_items[@]}"; printf ',\n'

    printf '  "releases": '
    local -a rel_items=()
    local rname rpath
    for rec in "${LEDGER_RELEASES[@]}"; do
      IFS=$'\t' read -r rname rpath <<< "${rec}"
      rel_items+=("{\"release\": \"$(json_escape "${rname}")\", \"release_path\": \"$(json_escape "${rpath}")\"}")
    done
    ledger_emit_array '  ' "${rel_items[@]}"; printf '\n'
    printf '}\n'
  } > "${tmp}"
  mv -f -- "${tmp}" "${LEDGER_FILE}"
}

# backup_file <path>: copy the pre-install file/symlink/dir once, record in ledger.
backup_file() {
  local path="$1"
  [[ "${path}" == /* ]] || die "backup_file requires an absolute path: ${path}"
  local rec existing
  for rec in "${LEDGER_FILES[@]}"; do
    existing="${rec%%$'\t'*}"
    [[ "${existing}" == "${path}" ]] && return 0
  done

  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    if [[ -e "${path}" || -L "${path}" ]]; then
      log "[dry-run] backup ${path} -> ${BACKUP_DIR}/files/<hash>"
    else
      log "[dry-run] record ${path} (did not exist)"
    fi
    return 0
  fi

  local existed=0 backup="" mode=""
  if [[ -e "${path}" || -L "${path}" ]]; then
    existed=1
    mode="$(stat -c '%a' "${path}" 2>/dev/null || echo 0644)"
    local hash base
    hash="$(printf '%s' "${path}" | sha256sum | cut -c1-16)"
    base="$(basename -- "${path}")"
    backup="${BACKUP_DIR}/files/${hash}_${base}"
    mkdir -p -- "$(dirname "${backup}")" || die "cannot create backup dir for ${path}"
    cp -a -- "${path}" "${backup}" || die "failed to back up ${path}"
  fi
  ledger_record_file "${path}" "${existed}" "${backup}" "${mode}"
}

# ---------------------------------------------------------------------------
# Deployment helpers
# ---------------------------------------------------------------------------
# deploy_file_link <src_rel_under_DEPLOY_ROOT> <dst_abs> [owner] [group]
# Makes dst a symlink through /usr/local/share/gwm/current so --sync flips
# update live user configs atomically.
deploy_file_link() {
  local src_rel="$1" dst="$2" owner="${3:-}" group="${4:-}"
  local src="${DEPLOY_ROOT}/${src_rel}"
  if [[ ! -e "${src}" ]]; then
    warn "missing staged config: ${src_rel} (skipping ${dst})"
    return 0
  fi
  local target="${CURRENT_LINK}/${src_rel}"
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] link ${dst} -> ${target}"
    return 0
  fi
  backup_file "${dst}"
  mkdir -p -- "$(dirname "${dst}")"
  if [[ -d "${dst}" && ! -L "${dst}" ]]; then
    rm -rf -- "${dst}"
  else
    rm -f -- "${dst}"
  fi
  ln -s -- "${target}" "${dst}"
  if [[ -n "${owner}" ]]; then
    chown -h "${owner}${group:+:${group}}" "${dst}"
    chown "${owner}${group:+:${group}}" "$(dirname "${dst}")" 2>/dev/null || true
  fi
}

# deploy_dir_link <src_rel_dir> <dst_abs> [owner] [group]
deploy_dir_link() {
  local src_rel="$1" dst="$2" owner="${3:-}" group="${4:-}"
  local src="${DEPLOY_ROOT}/${src_rel}"
  if [[ ! -d "${src}" ]]; then
    warn "missing staged config dir: ${src_rel} (skipping ${dst})"
    return 0
  fi
  local target="${CURRENT_LINK}/${src_rel}"
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] link dir ${dst} -> ${target}"
    return 0
  fi
  backup_file "${dst}"
  mkdir -p -- "$(dirname "${dst}")"
  rm -rf -- "${dst}"
  ln -s -- "${target}" "${dst}"
  if [[ -n "${owner}" ]]; then
    chown -h "${owner}${group:+:${group}}" "${dst}"
    chown "${owner}${group:+:${group}}" "$(dirname "${dst}")" 2>/dev/null || true
  fi
}

# deploy_file_copy <src_abs> <dst_abs> [mode] [owner] [group]
deploy_file_copy() {
  local src="$1" dst="$2" mode="${3:-0644}" owner="${4:-root}" group="${5:-root}"
  if [[ ! -f "${src}" ]]; then
    warn "missing source file ${src} (skipping ${dst})"
    return 0
  fi
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] install -Dm${mode} ${src} ${dst}"
    return 0
  fi
  backup_file "${dst}"
  install -d -m 0755 -- "$(dirname "${dst}")"
  install -m "${mode}" -o "${owner}" -g "${group}" -- "${src}" "${dst}"
}

# write_stdin_file <dst_abs> <mode> [owner] [group]  (content on stdin)
write_stdin_file() {
  local dst="$1" mode="${2:-0644}" owner="${3:-root}" group="${4:-root}"
  local tmp
  tmp="$(mktemp "${TMPDIR:-/tmp}/gwm-write.XXXXXX")"
  cat > "${tmp}"
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] write ${dst} (${mode})"
    rm -f -- "${tmp}"
    return 0
  fi
  backup_file "${dst}"
  install -d -m 0755 -- "$(dirname "${dst}")"
  install -m "${mode}" -o "${owner}" -g "${group}" -- "${tmp}" "${dst}"
  rm -f -- "${tmp}"
}

# ---------------------------------------------------------------------------
# Release staging (config release under /usr/local/share/gwm/releases/<ts>-<sha>)
# ---------------------------------------------------------------------------
RELEASE_ID=""
RELEASE_DIR=""
RELEASE_WORK_DIR=""
DEPLOY_ROOT=""
DEPLOY_ROOT_CLEANUP=0

release_begin() {
  local git_sha ts
  git_sha="$(git -C "${REPO_ROOT}" rev-parse --short HEAD 2>/dev/null || printf 'nogit')"
  ts="$(date -u +%Y%m%dT%H%M%SZ)"
  RELEASE_ID="${ts}-${git_sha}"
  RELEASE_DIR="${RELEASES_ROOT}/${RELEASE_ID}"

  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    RELEASE_WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/gwm-release.XXXXXX")"
    DEPLOY_ROOT_CLEANUP=1
    DEPLOY_ROOT="${RELEASE_WORK_DIR}"
    log "[dry-run] would stage config release ${RELEASE_DIR}"
    return 0
  fi

  ledger_set_once previous_current ""
  if [[ -L "${CURRENT_LINK}" ]]; then
    ledger_set_once current_preexisted "1"
    ledger_set_once previous_current "$(readlink -- "${CURRENT_LINK}" 2>/dev/null || true)"
  elif [[ -e "${CURRENT_LINK}" ]]; then
    ledger_set_once current_preexisted "1"
    backup_file "${CURRENT_LINK}"
  else
    ledger_set_once current_preexisted "0"
  fi
  ledger_flush
  if [[ -d "${RELEASES_ROOT}" ]]; then
    ledger_set_once releases_root_preexisted "1"
  else
    ledger_set_once releases_root_preexisted "0"
  fi
  ledger_flush

  if [[ -e "${RELEASE_DIR}" ]]; then
    die "release directory already exists: ${RELEASE_DIR}"
  fi
  mkdir -p -- "${RELEASE_DIR}" || die "cannot create ${RELEASE_DIR}"
  DEPLOY_ROOT="${RELEASE_DIR}"
  log "staging config release ${RELEASE_ID}"
}

release_stage_config() {
  local src_root="${REPO_ROOT}/config"
  [[ -d "${src_root}" ]] || die "missing config directory: ${src_root}"
  local src rel mode
  while IFS= read -r -d '' src; do
    rel="${src#"${src_root}/"}"
    if [[ -L "${src}" ]]; then
      mkdir -p -- "$(dirname "${DEPLOY_ROOT}/${rel}")"
      ln -s -- "$(readlink -- "${src}")" "${DEPLOY_ROOT}/${rel}"
      continue
    fi
    if [[ -x "${src}" ]]; then mode="0755"; else mode="0644"; fi
    render_template "${src}" "${DEPLOY_ROOT}/${rel}" "${mode}"
  done < <(find "${src_root}" \( -type f -o -type l \) -print0 | sort -z)

  # Release metadata for diagnostics/status.
  if [[ "${DRY_RUN:-0}" -ne 1 ]]; then
    cat > "${DEPLOY_ROOT}/.gwm-release.json" <<EOF
{
  "release": "$(json_escape "${RELEASE_ID}")",
  "git_sha": "$(json_escape "$(git -C "${REPO_ROOT}" rev-parse --short HEAD 2>/dev/null || echo nogit)")",
  "created_at": "$(date -u +%Y-%m-%dT%H:%M:%SZ)",
  "data_root": "$(json_escape "${DATA_ROOT}")",
  "sofa_normalize": "${SOFA_NORMALIZE}",
  "bs2b_so": "$(json_escape "${BS2B_SO}")",
  "deepfilter_so": "$(json_escape "${DEEPFILTER_SO}")"
}
EOF
  fi
  log "rendered config tree into ${DEPLOY_ROOT} (hardcoded-path guard passed)"
}

release_commit() {
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] atomically point ${CURRENT_LINK} -> ${RELEASE_DIR}"
    log "[dry-run] record release ${RELEASE_ID} in ${LEDGER_FILE}"
    return 0
  fi
  ln -s -- "${RELEASE_DIR}" "${CURRENT_LINK}.tmp.$$" || die "cannot create current symlink"
  mv -Tf -- "${CURRENT_LINK}.tmp.$$" "${CURRENT_LINK}" || die "cannot flip ${CURRENT_LINK}"
  ledger_set_scalar release "${RELEASE_ID}"
  ledger_add_release "${RELEASE_ID}" "${RELEASE_DIR}"
  ledger_flush
  log "current config release -> ${RELEASE_ID} (${CURRENT_LINK})"
}

release_cleanup() {
  if [[ "${DEPLOY_ROOT_CLEANUP}" -eq 1 && -n "${RELEASE_WORK_DIR}" && -d "${RELEASE_WORK_DIR}" ]]; then
    rm -rf -- "${RELEASE_WORK_DIR}"
  fi
}

# ---------------------------------------------------------------------------
# Guard against accidental writes outside known prefixes during dry-run
# ---------------------------------------------------------------------------
is_dry_run() { [[ "${DRY_RUN:-0}" -eq 1 ]]; }

# ---------------------------------------------------------------------------
# Download helper (curl or wget)
# ---------------------------------------------------------------------------
fetch_file() {
  local url="$1" dst="$2"
  mkdir -p -- "$(dirname "${dst}")" || return 1
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL --retry 3 --retry-delay 2 -o "${dst}" -- "${url}"
  elif command -v wget >/dev/null 2>&1; then
    wget -q -O "${dst}" -- "${url}"
  else
    warn "neither curl nor wget is installed; cannot download ${url}"
    return 1
  fi
}

# ---------------------------------------------------------------------------
# Status helpers
# ---------------------------------------------------------------------------
print_kv() {
  printf '  %-24s %s\n' "$1:" "$2"
}
