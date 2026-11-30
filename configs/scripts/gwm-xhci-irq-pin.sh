#!/usr/bin/env bash
# Pin AMD B650 & Ryzen 9 7900X xHCI USB controller MSI IRQs to dedicated CCD 1 CPUs.
#
# Resolves /sys/bus/pci/devices/<bdf>/msi_irqs/* dynamically at boot so IRQ renumbering
# across kernel/BIOS updates never breaks affinity. Keeps all USB/8K HID/ALC4080 audio
# interrupt traffic on CCD 1 (L3-local to gwm & PipeWire) with zero CCD 0 game intrusion.
#
# Usage:
#   gwm-xhci-irq-pin.sh [--dry-run] [--status]

set -euo pipefail

DRY_RUN=0
SHOW_STATUS=0

# Format: "<pci_bdf>|<target_cpu>|<description>"
CONTROLLERS=(
  "0000:0d:00.0|18|B650 chipset / ALC4080 audio"
  "0000:10:00.3|19|CPU xHCI #0 / Keychron Q1 Ultra 8K"
  "0000:10:00.4|20|CPU xHCI #1 / Keychron Ultra-Link 8K"
  "0000:11:00.0|21|CPU USB 2.0"
)

usage() {
  cat <<'EOF'
Usage: gwm-xhci-irq-pin.sh [--dry-run] [--status] [-h|--help]

Pins AMD/B650 xHCI PCIe USB controller MSI IRQs to dedicated CCD 1 logical CPUs:
  0000:0d:00.0 -> CPU 18  (B650 chipset / ALC4080 audio)
  0000:10:00.3 -> CPU 19  (CPU xHCI #0 / Keychron Q1 Ultra 8K)
  0000:10:00.4 -> CPU 20  (CPU xHCI #1 / Keychron Ultra-Link 8K)
  0000:11:00.0 -> CPU 21  (CPU USB 2.0)

Options:
  --dry-run   Print planned /proc/irq/<n>/smp_affinity_list writes without modifying anything.
  --status    Show discovered MSI IRQs and current vs target smp_affinity_list.
  -h, --help  Show this help message.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --status)
      SHOW_STATUS=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

discover_pci_irqs() {
  local bdf="$1"
  local msi_dir="/sys/bus/pci/devices/${bdf}/msi_irqs"
  local legacy_irq_file="/sys/bus/pci/devices/${bdf}/irq"
  local irqs=()

  if [[ -d "${msi_dir}" ]]; then
    local entry base
    for entry in "${msi_dir}"/*; do
      [[ -e "${entry}" ]] || continue
      base="$(basename -- "${entry}")"
      # xHCI allocates multiple MSI-X vector slots, but only requested interrupters
      # appear under /proc/irq/<n>/smp_affinity_list; skip unallocated slots cleanly.
      if [[ "${base}" =~ ^[0-9]+$ && -e "/proc/irq/${base}/smp_affinity_list" ]]; then
        irqs+=("${base}")
      fi
    done
  elif [[ -r "${legacy_irq_file}" ]]; then
    local legacy_irq
    legacy_irq="$(tr -d '[:space:]' < "${legacy_irq_file}")"
    if [[ "${legacy_irq}" =~ ^[0-9]+$ && "${legacy_irq}" -gt 0 && -e "/proc/irq/${legacy_irq}/smp_affinity_list" ]]; then
      irqs+=("${legacy_irq}")
    fi
  fi

  if [[ "${#irqs[@]}" -gt 0 ]]; then
    printf '%s\n' "${irqs[@]}" | sort -n
  fi
}

format_irq_list() {
  local -a irqs=("$@")
  local IFS=","
  printf '%s' "${irqs[*]}"
}

print_status() {
  printf '%-14s %-6s %-26s %-14s %-10s %s\n' \
    "PCI BDF" "TARGET" "MSI IRQS" "CURRENT" "STATE" "CONTROLLER"
  printf '%-14s %-6s %-26s %-14s %-10s %s\n' \
    "--------------" "------" "--------------------------" "--------------" "----------" "------------------------------------"

  local entry bdf target_cpu desc
  local total_irqs=0 pinned_irqs=0
  for entry in "${CONTROLLERS[@]}"; do
    IFS='|' read -r bdf target_cpu desc <<< "${entry}"
    if [[ ! -d "/sys/bus/pci/devices/${bdf}" ]]; then
      printf '%-14s %-6s %-26s %-14s %-10s %s\n' \
        "${bdf}" "cpu${target_cpu}" "(device missing)" "-" "MISSING" "${desc}"
      continue
    fi

    mapfile -t irqs < <(discover_pci_irqs "${bdf}")
    if [[ "${#irqs[@]}" -eq 0 ]]; then
      printf '%-14s %-6s %-26s %-14s %-10s %s\n' \
        "${bdf}" "cpu${target_cpu}" "(no IRQs)" "-" "NO_IRQS" "${desc}"
      continue
    fi

    local irq cur all_match=1
    local -a unique_affinities=()
    for irq in "${irqs[@]}"; do
      total_irqs=$((total_irqs + 1))
      if [[ -r "/proc/irq/${irq}/smp_affinity_list" ]]; then
        cur="$(tr -d '[:space:]' < "/proc/irq/${irq}/smp_affinity_list")"
      else
        cur="unreadable"
      fi
      if [[ "${cur}" == "${target_cpu}" ]]; then
        pinned_irqs=$((pinned_irqs + 1))
      else
        all_match=0
      fi
      local seen=0 existing
      for existing in "${unique_affinities[@]}"; do
        if [[ "${existing}" == "${cur}" ]]; then
          seen=1
          break
        fi
      done
      if [[ "${seen}" -eq 0 ]]; then
        unique_affinities+=("${cur}")
      fi
    done

    local irq_str aff_str state
    irq_str="$(format_irq_list "${irqs[@]}")"
    aff_str="$(format_irq_list "${unique_affinities[@]}")"
    if [[ "${all_match}" -eq 1 ]]; then
      state="PINNED"
    else
      state="UNPINNED"
    fi

    printf '%-14s %-6s %-26s %-14s %-10s %s\n' \
      "${bdf}" "cpu${target_cpu}" "${irq_str}" "${aff_str}" "${state}" "${desc}"
  done

  echo ""
  echo "Summary: ${pinned_irqs}/${total_irqs} xHCI MSI IRQs pinned to target CCD 1 CPUs."
}

apply_pinning() {
  if [[ "${DRY_RUN}" -eq 0 && "${EUID}" -ne 0 ]]; then
    echo "error: must run as root to write /proc/irq/*/smp_affinity_list (use sudo or --dry-run)" >&2
    exit 1
  fi

  local entry bdf target_cpu desc
  local total_irqs=0 changed=0 already=0 errors=0

  for entry in "${CONTROLLERS[@]}"; do
    IFS='|' read -r bdf target_cpu desc <<< "${entry}"

    if [[ ! -d "/sys/bus/pci/devices/${bdf}" ]]; then
      echo "warn: PCI device ${bdf} (${desc}) not found under /sys/bus/pci/devices — skipping" >&2
      continue
    fi

    if [[ ! -d "/sys/devices/system/cpu/cpu${target_cpu}" ]]; then
      echo "error: target CPU ${target_cpu} for ${bdf} does not exist on this system" >&2
      errors=$((errors + 1))
      continue
    fi

    mapfile -t irqs < <(discover_pci_irqs "${bdf}")
    if [[ "${#irqs[@]}" -eq 0 ]]; then
      echo "warn: no MSI/legacy IRQs found for ${bdf} (${desc}) — skipping" >&2
      continue
    fi

    local irq cur affinity_file
    for irq in "${irqs[@]}"; do
      total_irqs=$((total_irqs + 1))
      affinity_file="/proc/irq/${irq}/smp_affinity_list"
      if [[ ! -e "${affinity_file}" ]]; then
        echo "warn: ${affinity_file} missing for ${bdf} — skipping" >&2
        errors=$((errors + 1))
        continue
      fi

      cur="$(tr -d '[:space:]' < "${affinity_file}" 2>/dev/null || printf 'unknown')"
      if [[ "${cur}" == "${target_cpu}" ]]; then
        already=$((already + 1))
        if [[ "${DRY_RUN}" -eq 1 ]]; then
          printf '[dry-run] already pinned: IRQ %-3s (%s -> cpu%s, %s)\n' \
            "${irq}" "${bdf}" "${target_cpu}" "${desc}"
        fi
        continue
      fi

      if [[ "${DRY_RUN}" -eq 1 ]]; then
        printf '[dry-run] echo %s > %s  # %s (%s) [current: %s]\n' \
          "${target_cpu}" "${affinity_file}" "${bdf}" "${desc}" "${cur}"
        changed=$((changed + 1))
      else
        if printf '%s\n' "${target_cpu}" > "${affinity_file}"; then
          changed=$((changed + 1))
        else
          echo "error: failed to write ${target_cpu} to ${affinity_file}" >&2
          errors=$((errors + 1))
        fi
      fi
    done
  done

  if [[ "${DRY_RUN}" -eq 1 ]]; then
    echo "Dry-run complete: ${changed} IRQ(s) would be pinned, ${already} already pinned (${total_irqs} total)."
  else
    echo "Pinned ${changed} IRQ(s) (${already} already pinned, ${total_irqs} total, ${errors} error(s))."
  fi

  if [[ "${errors}" -gt 0 ]]; then
    exit 1
  fi
}

if [[ "${SHOW_STATUS}" -eq 1 ]]; then
  print_status
  if [[ "${DRY_RUN}" -eq 1 ]]; then
    echo ""
    echo "Planned writes (--dry-run):"
    apply_pinning
  fi
  exit 0
fi

apply_pinning
