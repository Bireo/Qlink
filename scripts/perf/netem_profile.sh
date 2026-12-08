#!/usr/bin/env bash
# Qlink Stage 1 Linux tc netem Weak-Network Profile Controller
# Run on an isolated Linux transparent bridge / router VM between Host and Viewer.
# Profiles match Stage 1 matrix:
#   lan        : 0% loss, 1ms RTT (0.5ms each dir), 0ms jitter, 1000 Mbps
#   metro_wan  : 0.5% loss, 30ms RTT (15ms each dir), 10ms jitter (5ms each dir), 50 Mbps
#   poor_5pct  : 5% loss, 80ms RTT (40ms each dir), 80ms jitter (40ms each dir), 2 Mbps (64 KiB buffer)
#   poor_10pct : 10% loss, 80ms RTT (40ms each dir), 80ms jitter (40ms each dir), 2 Mbps (64 KiB buffer)
#
# Usage:
#   sudo ./netem_profile.sh apply <lan|metro_wan|poor_5pct|poor_10pct> <iface> [bidir_iface]
#   sudo ./netem_profile.sh status <iface> [bidir_iface]
#   sudo ./netem_profile.sh reset  <iface> [bidir_iface]

set -euo pipefail

CMD="${1:-}"
ARG2="${2:-}"
ARG3="${3:-}"
ARG4="${4:-}"

usage() {
  echo "Usage:"
  echo "  sudo $0 apply <lan|metro_wan|poor_5pct|poor_10pct> <iface> [second_iface]"
  echo "  sudo $0 status <iface> [second_iface]"
  echo "  sudo $0 reset <iface> [second_iface]"
  exit 2
}

require_root() {
  if [[ "${EUID:-$(id -u)}" -ne 0 ]]; then
    echo "ERROR: tc requires root privileges (use sudo)." >&2
    exit 1
  fi
}

reset_iface() {
  local dev="$1"
  tc qdisc del dev "$dev" root 2>/dev/null || true
  echo "[netem] reset $dev -> default qdisc"
}

apply_one_iface() {
  local profile="$1"
  local dev="$2"
  local half="$3" # "1" when applying symmetrically on two bridge interfaces, "0" when single iface

  reset_iface "$dev"

  local delay jitter loss rate burst limit_bytes
  case "$profile" in
    lan)
      delay=$([[ "$half" == "1" ]] && echo "0.5ms" || echo "1ms")
      jitter="0ms"
      loss="0%"
      rate="1000mbit"
      burst="256kb"
      limit_bytes="262144"
      ;;
    metro_wan)
      delay=$([[ "$half" == "1" ]] && echo "15ms" || echo "30ms")
      jitter=$([[ "$half" == "1" ]] && echo "5ms" || echo "10ms")
      loss=$([[ "$half" == "1" ]] && echo "0.25%" || echo "0.5%")
      rate="50mbit"
      burst="64kb"
      limit_bytes="131072"
      ;;
    poor_5pct)
      delay=$([[ "$half" == "1" ]] && echo "40ms" || echo "80ms")
      jitter=$([[ "$half" == "1" ]] && echo "40ms" || echo "80ms")
      loss=$([[ "$half" == "1" ]] && echo "2.53%" || echo "5%")
      rate="2mbit"
      burst="16kb"
      limit_bytes="65536"
      ;;
    poor_10pct)
      delay=$([[ "$half" == "1" ]] && echo "40ms" || echo "80ms")
      jitter=$([[ "$half" == "1" ]] && echo "40ms" || echo "80ms")
      loss=$([[ "$half" == "1" ]] && echo "5.13%" || echo "10%")
      rate="2mbit"
      burst="16kb"
      limit_bytes="65536"
      ;;
    *)
      echo "ERROR: unknown profile '$profile'" >&2
      usage
      ;;
  esac

  # Root TBF enforces realistic bottleneck rate & bounded queue depth; child netem injects delay/jitter/loss
  tc qdisc add dev "$dev" root handle 1: tbf rate "$rate" burst "$burst" limit "$limit_bytes"
  if [[ "$jitter" == "0ms" ]]; then
    tc qdisc add dev "$dev" parent 1:1 handle 10: netem delay "$delay" loss random "$loss"
  else
    tc qdisc add dev "$dev" parent 1:1 handle 10: netem delay "$delay" "$jitter" distribution normal loss random "$loss"
  fi
  echo "[netem] applied '$profile' on $dev (delay=$delay jitter=$jitter loss=$loss rate=$rate limit=${limit_bytes}B)"
}

case "$CMD" in
  apply)
    require_root
    [[ -n "$ARG2" && -n "$ARG3" ]] || usage
    if [[ -n "$ARG4" ]]; then
      apply_one_iface "$ARG2" "$ARG3" "1"
      apply_one_iface "$ARG2" "$ARG4" "1"
    else
      apply_one_iface "$ARG2" "$ARG3" "0"
    fi
    ;;
  status)
    [[ -n "$ARG2" ]] || usage
    echo "=== tc qdisc show dev $ARG2 ==="
    tc -s qdisc show dev "$ARG2"
    if [[ -n "$ARG3" ]]; then
      echo "=== tc qdisc show dev $ARG3 ==="
      tc -s qdisc show dev "$ARG3"
    fi
    ;;
  reset)
    require_root
    [[ -n "$ARG2" ]] || usage
    reset_iface "$ARG2"
    if [[ -n "$ARG3" ]]; then
      reset_iface "$ARG3"
    fi
    ;;
  *)
    usage
    ;;
esac
