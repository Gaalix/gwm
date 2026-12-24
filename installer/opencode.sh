#!/usr/bin/env bash
# shellcheck shell=bash
# OpenCode CLI + Kit Langton skills (skills.kitlangton.com) + Blood skill setup.
# Sourced by install.sh. Runs idempotently on both --apply and --sync.

OPENCODE_INSTALL_URL="https://opencode.ai/install"
KIT_SKILLS_MANIFEST_URL="https://skills.kitlangton.com/.well-known/skills.json"

opencode_find_bin() {
  local cand
  for cand in \
    "${TARGET_HOME}/.opencode/bin/opencode" \
    "/usr/local/bin/opencode" \
    "/usr/bin/opencode"; do
    if [[ -x "${cand}" ]]; then
      printf '%s\n' "${cand}"
      return 0
    fi
  done
  if command -v opencode >/dev/null 2>&1; then
    command -v opencode
    return 0
  fi
  return 1
}

opencode_install_cli() {
  local existing=""
  if existing="$(opencode_find_bin)"; then
    log "opencode already installed at ${existing}"
    return 0
  fi

  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] install opencode CLI as ${TARGET_USER} via ${OPENCODE_INSTALL_URL} -> ${TARGET_HOME}/.opencode/bin/opencode"
    return 0
  fi

  log "installing opencode CLI as ${TARGET_USER} from ${OPENCODE_INSTALL_URL}"
  local tmp_script
  tmp_script="$(mktemp /tmp/opencode-install.XXXXXX.sh)"
  if ! curl -fsSL --proto '=https' --tlsv1.2 --retry 3 -- "${OPENCODE_INSTALL_URL}" -o "${tmp_script}"; then
    rm -f -- "${tmp_script}"
    warn "failed to download opencode installer from ${OPENCODE_INSTALL_URL}"
    return 1
  fi
  chmod 0644 -- "${tmp_script}"
  if ! run_as_user bash "${tmp_script}" --no-modify-path; then
    # Fallback without --no-modify-path in case an older/newer script rejects the flag.
    run_as_user bash "${tmp_script}" || warn "opencode installer returned non-zero; install manually later"
  fi
  rm -f -- "${tmp_script}"

  if existing="$(opencode_find_bin)"; then
    log "opencode installed at ${existing}"
  else
    warn "opencode binary not found after install; check ${TARGET_HOME}/.opencode/bin"
  fi
}

# Fetch https://skills.kitlangton.com/.well-known/skills.json and sync every skill
# + reference file into ~/.agents/skills/<slug>/ with SHA-256 verification.
opencode_sync_kit_skills() {
  local skills_dir="${TARGET_HOME}/.agents/skills"
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] fetch ${KIT_SKILLS_MANIFEST_URL} and sync SHA-256-verified skills into ${skills_dir}"
    return 0
  fi

  ensure_dir_user "${TARGET_HOME}/.agents" 0755
  ensure_dir_user "${skills_dir}" 0755

  if ! command -v python3 >/dev/null 2>&1; then
    warn "python3 not found; skipping Kit Langton skills sync"
    return 1
  fi

  log "syncing Kit Langton skills from ${KIT_SKILLS_MANIFEST_URL} -> ${skills_dir}"
  run_as_user python3 - "${KIT_SKILLS_MANIFEST_URL}" "${skills_dir}" <<'PY' || warn "Kit Langton skills sync encountered errors"
import hashlib
import json
import os
import sys
import tempfile
import urllib.request

manifest_url, skills_dir = sys.argv[1], sys.argv[2]

def fetch_bytes(url: str) -> bytes:
    req = urllib.request.Request(url, headers={"User-Agent": "gwm-installer/1.0"})
    with urllib.request.urlopen(req, timeout=20) as resp:
        return resp.read()

def sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()

def sync_file(url: str, dest: str, expected_sha: str) -> str:
    if os.path.isfile(dest) and expected_sha:
        if sha256_file(dest) == expected_sha:
            return "cached"
    data = fetch_bytes(url)
    actual_sha = hashlib.sha256(data).hexdigest()
    if expected_sha and actual_sha != expected_sha:
        raise RuntimeError(f"SHA-256 mismatch for {url}: got {actual_sha}, expected {expected_sha}")
    parent = os.path.dirname(dest)
    os.makedirs(parent, exist_ok=True)
    fd, tmp_path = tempfile.mkstemp(prefix=".skill.", dir=parent)
    try:
        with os.fdopen(fd, "wb") as f:
            f.write(data)
        os.chmod(tmp_path, 0o644)
        os.replace(tmp_path, dest)
    except Exception:
        try:
            os.unlink(tmp_path)
        except OSError:
            pass
        raise
    return "updated"

manifest = json.loads(fetch_bytes(manifest_url).decode("utf-8"))
skills = manifest.get("skills", [])
updated = 0
cached = 0

for sk in skills:
    slug = sk.get("slug") or sk.get("name")
    if not slug or "/" in slug or ".." in slug:
        continue
    url = sk.get("url", "")
    sha = sk.get("sha256", "")
    if url:
        res = sync_file(url, os.path.join(skills_dir, slug, "SKILL.md"), sha)
        updated += (res == "updated")
        cached += (res == "cached")
    for ref in sk.get("files", []):
        name = ref.get("name", "")
        rurl = ref.get("url", "")
        rsha = ref.get("sha256", "")
        if not name or "/" in name or ".." in name or not rurl:
            continue
        res = sync_file(rurl, os.path.join(skills_dir, slug, name), rsha)
        updated += (res == "updated")
        cached += (res == "cached")

print(f"[gwm] kitlangton skills synced: {len(skills)} skills ({updated} file(s) downloaded, {cached} up-to-date)")
PY
}

# Link Blood's bundled skill directory into ~/.agents/skills/blood if present.
opencode_link_blood_skill() {
  local skills_dir="${TARGET_HOME}/.agents/skills"
  local blood_skill="" cand
  for cand in \
    "${TARGET_HOME}/.blood/default/share/skill" \
    "${TARGET_HOME}/.blood/toolchains/v${BLOOD_VERSION}/share/skill" \
    "${TARGET_HOME}/.local/blood/share/skill"; do
    if [[ -f "${cand}/SKILL.md" ]]; then
      blood_skill="${cand}"
      break
    fi
  done

  if [[ -z "${blood_skill}" ]]; then
    if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
      log "[dry-run] link ${skills_dir}/blood -> ${TARGET_HOME}/.blood/default/share/skill (when Blood toolchain is installed)"
    else
      log "Blood bundled skill not found; skipping ~/.agents/skills/blood link"
    fi
    return 0
  fi

  ensure_dir_user "${TARGET_HOME}/.agents" 0755
  ensure_dir_user "${skills_dir}" 0755
  local dst="${skills_dir}/blood"
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] link dir ${dst} -> ${blood_skill}"
    return 0
  fi
  backup_file "${dst}"
  if [[ -d "${dst}" && ! -L "${dst}" ]]; then
    rm -rf -- "${dst}"
  else
    rm -f -- "${dst}"
  fi
  ln -s -- "${blood_skill}" "${dst}"
  chown -h "${TARGET_USER}:${TARGET_GROUP}" "${dst}" 2>/dev/null || true
}

# Deploy ~/.config/opencode/AGENTS.md and ensure experimental.codemode_agents=true
# inside ~/.config/opencode/opencode.json without clobbering user MCP/provider keys.
opencode_deploy_config() {
  local cfg_dir="${TARGET_HOME}/.config/opencode"
  ensure_dir_user "${TARGET_HOME}/.config" 0755
  ensure_dir_user "${cfg_dir}" 0755

  deploy_file_link "opencode/AGENTS.md" "${cfg_dir}/AGENTS.md" "${TARGET_USER}" "${TARGET_GROUP}"

  local target_json="${cfg_dir}/opencode.json"
  if [[ "${DRY_RUN:-0}" -eq 1 ]]; then
    log "[dry-run] ensure experimental.codemode_agents=true in ${target_json}"
    return 0
  fi

  if [[ -f "${target_json}" ]]; then
    backup_file "${target_json}"
  fi

  if command -v python3 >/dev/null 2>&1; then
    run_as_user python3 - "${target_json}" <<'PY'
import json
import os
import sys
import tempfile

path = sys.argv[1]
data = {}
if os.path.isfile(path):
    try:
        with open(path, "r", encoding="utf-8") as f:
            loaded = json.load(f)
            if isinstance(loaded, dict):
                data = loaded
    except Exception:
        data = {}

exp = data.get("experimental")
if not isinstance(exp, dict):
    exp = {}
exp["codemode_agents"] = True
data["experimental"] = exp

parent = os.path.dirname(path)
os.makedirs(parent, exist_ok=True)
fd, tmp = tempfile.mkstemp(prefix=".opencode.", dir=parent)
try:
    with os.fdopen(fd, "w", encoding="utf-8") as f:
        json.dump(data, f, indent=2)
        f.write("\n")
    os.chmod(tmp, 0o644)
    os.replace(tmp, path)
except Exception:
    try:
        os.unlink(tmp)
    except OSError:
        pass
    raise
PY
  else
    deploy_file_copy "${DEPLOY_ROOT}/opencode/opencode.json" "${target_json}" 0644 "${TARGET_USER}" "${TARGET_GROUP}"
  fi
}

opencode_status() {
  local bin="missing" ver="" desktop="missing" skills_count=0 agents_state="missing"
  if bin="$(opencode_find_bin)"; then
    ver="$("${bin}" --version 2>/dev/null | head -n1 || echo installed)"
  fi
  if command -v opencode-desktop >/dev/null 2>&1 || [[ -f /usr/share/applications/opencode-desktop.desktop || -f /usr/share/applications/OpenCode.desktop ]]; then
    desktop="installed"
  elif command -v pacman >/dev/null 2>&1 && (pacman -Q -- opencode-desktop-bin >/dev/null 2>&1 || pacman -Q -- opencode-desktop >/dev/null 2>&1); then
    desktop="installed"
  fi
  if [[ -d "${TARGET_HOME}/.agents/skills" ]]; then
    local sk
    for sk in swarm api-design simplify first-principles decisions catch-up pr-brief effect blood; do
      if [[ -f "${TARGET_HOME}/.agents/skills/${sk}/SKILL.md" ]]; then
        skills_count=$((skills_count + 1))
      fi
    done
  fi
  if [[ -f "${TARGET_HOME}/.config/opencode/AGENTS.md" ]]; then
    agents_state="ok"
  fi
  printf 'cli=%s (%s); desktop=%s; skills=%d/9; AGENTS.md=%s\n' "${bin}" "${ver:-none}" "${desktop}" "${skills_count}" "${agents_state}"
}

opencode_apply() {
  if [[ "${SKIP_OPENCODE:-0}" -eq 1 ]]; then
    log "--skip-opencode: skipping OpenCode CLI and skills setup"
    return 0
  fi
  section "OpenCode & Agent Skills (skills.kitlangton.com + Blood)"
  opencode_install_cli || true
  opencode_sync_kit_skills || true
  opencode_link_blood_skill
  opencode_deploy_config
}
