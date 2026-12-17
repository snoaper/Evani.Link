#!/usr/bin/env bash
# health.sh: checks Evani.Link's introductions server on this machine (BUILD-PLAN
# M11a). Installed by deploy.sh as /usr/local/sbin/evani-link-hints-health and run
# every 5 minutes by evani-link-hints-health.timer.
#
#   evani-link-hints-health             check and report (exit 1 if anything failed)
#   evani-link-hints-health --restart   also restart the service whose check failed
#
# Read-only apart from --restart. Prints one line per check.

set -euo pipefail

readonly CONF_DIR="${EVANI_HINTS_CONF_DIR:-/etc/evani-link-hints}"
readonly RELAY_CONF="${CONF_DIR}/relay.toml"
readonly ACCESS_URL="http://127.0.0.1:3341/health"
# The shared box (deploy-shared.sh) serves the counters on 9092: EVANI_HINTS_METRICS_URL.
readonly METRICS_URL="${EVANI_HINTS_METRICS_URL:-http://127.0.0.1:9090/metrics}"
readonly QUIC_PORT=7842 # iroh-relay 1.4.1 src/defaults.rs DEFAULT_RELAY_QUIC_PORT

restart=0
case "${1:-}" in
  --restart) restart=1 ;;
  "") ;;
  -h|--help)
    sed -n '2,9p' "$0" | sed 's/^# \{0,1\}//'
    exit 0
    ;;
  *)
    echo "health.sh: unknown option $1 (use --restart or nothing)." >&2
    exit 2
    ;;
esac

if [[ ! -r "$RELAY_CONF" ]]; then
  echo "FAIL  the relay configuration ${RELAY_CONF} is missing or unreadable."
  exit 1
fi
host="$(sed -n 's/^hostname[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$RELAY_CONF" | head -n 1)"
if [[ -z "$host" ]]; then
  echo "FAIL  no hostname in ${RELAY_CONF}."
  exit 1
fi

access_ok=1
relay_ok=1

# 1. The access check answers.
if curl -fsS --max-time 5 "$ACCESS_URL" | grep -qx 'ok'; then
  echo "ok    the access check (evani-link-access) answers."
else
  echo "FAIL  the access check (evani-link-access) does not answer on ${ACCESS_URL}."
  access_ok=0
fi

# 2. The relay answers over HTTPS with a certificate that is valid for its name.
#    Connect locally but check the certificate against the real host name.
if curl -fsS --max-time 10 --resolve "${host}:443:127.0.0.1" "https://${host}/healthz" | grep -q '"ok"'; then
  echo "ok    the relay answers on https://${host}/ with a valid certificate."
else
  echo "FAIL  the relay does not answer on https://${host}/healthz, or its certificate is not valid."
  relay_ok=0
fi

# 3. QUIC address discovery listens on its UDP port.
if ss -Hlun "sport = :${QUIC_PORT}" | grep -q .; then
  echo "ok    QUIC address discovery listens on UDP port ${QUIC_PORT}."
else
  echo "FAIL  nothing listens on UDP port ${QUIC_PORT} (QUIC address discovery)."
  relay_ok=0
fi

# 4. The relay's counters are served on this machine, and say how many computers
#    were throttled by the token bucket (a rising number is worth a look).
if metrics="$(curl -fsS --max-time 5 "$METRICS_URL")"; then
  throttled="$(printf '%s\n' "$metrics" | awk '/conns_rx_ratelimited/ && !/^#/ {s += $2} END {print s + 0}')"
  echo "ok    the relay's counters are served; connections throttled since start: ${throttled}."
else
  echo "FAIL  the relay's counters are not served on ${METRICS_URL}."
  relay_ok=0
fi

if (( access_ok && relay_ok )); then
  exit 0
fi
if (( restart )); then
  if (( ! access_ok )); then
    echo "Restarting evani-link-access."
    systemctl restart evani-link-access.service
  fi
  if (( ! relay_ok )); then
    echo "Restarting evani-link-relay."
    systemctl restart evani-link-relay.service
  fi
fi
exit 1
