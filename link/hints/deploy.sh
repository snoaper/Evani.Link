#!/usr/bin/env bash
# deploy.sh: sets up, or updates, Evani.Link's introductions server on one small
# Debian or Ubuntu server: iroh-relay 1.4.1 (the "hints service" of SPEC 6.2) and
# evani-link-access (its access check), in Docker, run by systemd.
# BUILD-PLAN M11a (written and checked) and M11b (run only after the owner's Yes, D5).
#
# Safe to run again: every step looks first and changes only what differs.
# With --dry-run it prints every step and changes nothing (any machine, no root).
#
# Usage, as root, from a copy of the link/ folder on the server (see deploy.md):
#   hints/deploy.sh --hostname hints.example.com --contact ops@example.com
#
# Options:
#   --hostname NAME              The server's DNS name (BUILD-PLAN D2, D5). Kept from
#                                the installed configuration when left out.
#   --contact EMAIL              Address Let's Encrypt writes to. Kept when left out.
#   --mode MODE                  allow-file (default), account-service, or everyone
#                                (everyone needs --test-mode).
#   --account-service-url URL    The account service's check address (account-service).
#   --rate BYTES                 Token bucket per computer, bytes per second.
#                                Kept when left out; first time 1024.
#   --burst BYTES                Burst of that bucket in bytes. Kept; first time 262144.
#   --ssh-port PORT              SSH port the firewall keeps open (default 22).
#   --skip-build                 Use images already loaded with "docker load".
#   --rebuild                    Build the images again even if they exist.
#   --rust-image REF             Builder base image (pin by digest, see Dockerfile).
#   --runtime-image REF          Runtime base image (pin by digest).
#   --test-mode                  Allow --mode everyone (a private test server only).
#   --dry-run                    Print every step, change nothing.
#   -h, --help                   This text.

set -euo pipefail
umask 022

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
readonly SCRIPT_DIR
SOURCE_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
readonly SOURCE_DIR

readonly RELAY_VERSION="1.4.1"
readonly RELAY_IMAGE="evani-link-relay:iroh-relay-${RELAY_VERSION}"
readonly CONF_DIR="/etc/evani-link-hints"
readonly ALLOW_DIR="${CONF_DIR}/allow"
readonly UNIT_DIR="/etc/systemd/system"
readonly HEALTH_BIN="/usr/local/sbin/evani-link-hints-health"
readonly JOURNAL_NS="evani-link-hints"
readonly JOURNAL_CONF="/etc/systemd/journald@${JOURNAL_NS}.conf"
readonly NFT_FILE="${CONF_DIR}/ratelimit.nft"
readonly CERT_VOLUME="evani-link-relay-certs"
readonly QUIC_PORT=7842 # iroh-relay 1.4.1 src/defaults.rs DEFAULT_RELAY_QUIC_PORT
readonly ACCESS_LISTEN="127.0.0.1:3341"
readonly DEFAULT_RATE=1024
readonly DEFAULT_BURST=262144

DRY_RUN=0
TEST_MODE=0
SKIP_BUILD=0
REBUILD=0
HOST_ARG=""
CONTACT_ARG=""
MODE="allow-file"
ACCOUNT_URL=""
RATE_ARG=""
BURST_ARG=""
SSH_PORT=22
RUST_IMAGE="rust:1.99.1-slim-trixie"
RUNTIME_IMAGE="debian:trixie-slim"

# What changed in this run, so only the affected services restart.
RELAY_DIRTY=0
ACCESS_DIRTY=0
UNITS_DIRTY=0
WROTE=0
STEP=0

usage() {
  sed -n '2,/^$/p' "$0" | sed 's/^# \{0,1\}//'
}

die() {
  printf 'deploy.sh: %s\n' "$*" >&2
  exit 1
}

step() {
  STEP=$((STEP + 1))
  printf '\n[%d] %s\n' "$STEP" "$*"
}

say() {
  printf '    %s\n' "$*"
}

# Runs a command that changes the system, or only prints it in a dry run.
run() {
  if ((DRY_RUN)); then
    printf '    would run:'
    printf ' %q' "$@"
    printf '\n'
  else
    printf '    run:'
    printf ' %q' "$@"
    printf '\n'
    "$@"
  fi
}

have() {
  command -v "$1" >/dev/null 2>&1
}

# write_file PATH MODE CONTENT: writes CONTENT (plus a final newline) if it differs.
# Sets WROTE=1 when the file changed (or would change, in a dry run).
write_file() {
  local path=$1 mode=$2 content=$3 tmp
  WROTE=0
  if [[ -f "$path" ]] && printf '%s\n' "$content" | cmp -s - "$path"; then
    say "unchanged: ${path}"
    return 0
  fi
  WROTE=1
  if ((DRY_RUN)); then
    say "would write: ${path} (mode ${mode}, $(printf '%s\n' "$content" | wc -l | tr -d ' ') lines)"
    return 0
  fi
  tmp="$(mktemp "${path}.XXXXXX")"
  printf '%s\n' "$content" >"$tmp"
  chmod "$mode" "$tmp"
  mv -f "$tmp" "$path"
  say "wrote: ${path}"
}

ensure_dir() {
  local path=$1 mode=$2
  if [[ -d "$path" ]]; then
    say "exists: ${path}/"
  else
    run install -d -m "$mode" "$path"
  fi
}

pkg_installed() {
  # shellcheck disable=SC2016 # ${Status} is dpkg-query's field name, not a shell variable.
  have dpkg-query && dpkg-query -W -f='${Status}' "$1" 2>/dev/null | grep -q 'install ok installed'
}

# Reads `key = "value"` or `key = value` from the installed relay.toml.
installed_value() {
  local key=$1
  [[ -r "${CONF_DIR}/relay.toml" ]] || return 0
  sed -n "s/^${key}[[:space:]]*=[[:space:]]*\"\{0,1\}\([^\"]*\)\"\{0,1\}[[:space:]]*\$/\1/p" \
    "${CONF_DIR}/relay.toml" | head -n 1
}

is_uint() {
  [[ "$1" =~ ^[0-9]+$ ]] && (("$1" > 0 && "$1" < 4294967296))
}

parse_args() {
  while (($#)); do
    case "$1" in
      --hostname) HOST_ARG=${2:-}; shift 2 || die "--hostname needs a value." ;;
      --contact) CONTACT_ARG=${2:-}; shift 2 || die "--contact needs a value." ;;
      --mode) MODE=${2:-}; shift 2 || die "--mode needs a value." ;;
      --account-service-url) ACCOUNT_URL=${2:-}; shift 2 || die "--account-service-url needs a value." ;;
      --rate) RATE_ARG=${2:-}; shift 2 || die "--rate needs a value." ;;
      --burst) BURST_ARG=${2:-}; shift 2 || die "--burst needs a value." ;;
      --ssh-port) SSH_PORT=${2:-}; shift 2 || die "--ssh-port needs a value." ;;
      --rust-image) RUST_IMAGE=${2:-}; shift 2 || die "--rust-image needs a value." ;;
      --runtime-image) RUNTIME_IMAGE=${2:-}; shift 2 || die "--runtime-image needs a value." ;;
      --skip-build) SKIP_BUILD=1; shift ;;
      --rebuild) REBUILD=1; shift ;;
      --test-mode) TEST_MODE=1; shift ;;
      --dry-run) DRY_RUN=1; shift ;;
      -h | --help) usage; exit 0 ;;
      *) die "Unknown option $1. Run deploy.sh --help to see the options." ;;
    esac
  done
}

# ---------------------------------------------------------------------------------
preflight() {
  step "Check this machine"
  if ((DRY_RUN)); then
    say "Dry run: nothing will be changed."
  fi
  if [[ "$(uname -s)" != "Linux" ]]; then
    ((DRY_RUN)) || die "This is not Linux. deploy.sh sets up a Debian or Ubuntu server."
    say "Not Linux: the dry run shows the steps a real server would get."
  fi
  if ((EUID != 0)); then
    ((DRY_RUN)) || die "Run deploy.sh as root (for example with sudo)."
    say "Not root: fine for a dry run."
  fi
  if [[ -r /etc/os-release ]]; then
    # shellcheck disable=SC1091
    . /etc/os-release
    if [[ "${ID:-}" == "debian" || "${ID:-}" == "ubuntu" || "${ID_LIKE:-}" == *debian* ]]; then
      say "system: ${PRETTY_NAME:-$ID}"
    else
      ((DRY_RUN)) || die "This is ${PRETTY_NAME:-an unknown system}; deploy.sh supports Debian and Ubuntu."
      say "system: ${PRETTY_NAME:-unknown} (not supported for a real run)"
    fi
  else
    ((DRY_RUN)) || die "No /etc/os-release: deploy.sh supports Debian and Ubuntu."
    say "would check: /etc/os-release says Debian or Ubuntu"
  fi
  if [[ -d /run/systemd/system ]]; then
    say "systemd: running"
  else
    ((DRY_RUN)) || die "systemd is not running; deploy.sh needs it for the services."
    say "would check: systemd is running"
  fi
  [[ -f "${SCRIPT_DIR}/relay.toml" && -f "${SCRIPT_DIR}/health.sh" ]] ||
    die "relay.toml and health.sh must sit next to deploy.sh (the link/hints folder)."
  if ((!SKIP_BUILD)); then
    [[ -f "${SOURCE_DIR}/Cargo.toml" && -f "${SCRIPT_DIR}/Dockerfile" ]] ||
      die "Building needs the whole link/ folder next to hints/ (or use --skip-build with loaded images)."
  fi
}

ACCESS_VERSION=""
HOST=""
CONTACT=""
RATE=""
BURST=""

settings() {
  step "Work out the settings"
  ACCESS_VERSION="$(sed -n 's/^version = "\([0-9][0-9.]*\)"$/\1/p' "${SOURCE_DIR}/Cargo.toml" 2>/dev/null | head -n 1 || true)"
  ACCESS_VERSION=${ACCESS_VERSION:-0.2.0}
  ACCESS_IMAGE="evani-link-access:${ACCESS_VERSION}"

  local old_host old_contact
  old_host="$(installed_value hostname)"
  old_contact="$(installed_value contact)"
  [[ "$old_host" == "RELAY_HOSTNAME" ]] && old_host=""
  [[ "$old_contact" == "RELAY_CONTACT" ]] && old_contact=""
  HOST=${HOST_ARG:-$old_host}
  CONTACT=${CONTACT_ARG:-$old_contact}
  if [[ -z "$HOST" ]]; then
    ((DRY_RUN)) || die "Give the server's DNS name with --hostname (BUILD-PLAN D2, D5)."
    HOST="RELAY_HOSTNAME"
    say "No --hostname: the dry run keeps the placeholder RELAY_HOSTNAME."
  elif ! [[ "$HOST" =~ ^([A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)+[A-Za-z]{2,63}$ ]]; then
    die "\"${HOST}\" is not a DNS name like hints.example.com."
  fi
  if [[ -z "$CONTACT" ]]; then
    ((DRY_RUN)) || die "Give the Let's Encrypt contact address with --contact."
    CONTACT="RELAY_CONTACT"
    say "No --contact: the dry run keeps the placeholder RELAY_CONTACT."
  elif ! [[ "$CONTACT" =~ ^[A-Za-z0-9._%+-]+@([A-Za-z0-9-]+\.)+[A-Za-z]{2,63}$ ]]; then
    die "\"${CONTACT}\" is not an e-mail address."
  fi

  RATE=${RATE_ARG:-$(installed_value bytes_per_second)}
  RATE=${RATE:-$DEFAULT_RATE}
  BURST=${BURST_ARG:-$(installed_value max_burst_bytes)}
  BURST=${BURST:-$DEFAULT_BURST}
  is_uint "$RATE" || die "--rate must be a whole number of bytes per second above 0."
  is_uint "$BURST" || die "--burst must be a whole number of bytes above 0."

  case "$MODE" in
    allow-file) ;;
    account-service)
      [[ "$ACCOUNT_URL" =~ ^https?://[^[:space:]]+$ ]] ||
        die "--mode account-service needs --account-service-url https://..."
      ;;
    everyone)
      ((TEST_MODE)) || die "--mode everyone lets every computer in; it needs --test-mode and is only for a private test server."
      ;;
    *) die "\"${MODE}\" is not a mode. Use allow-file, account-service or everyone." ;;
  esac
  if ! is_uint "$SSH_PORT" || ((SSH_PORT > 65535)); then
    die "--ssh-port must be a port number."
  fi

  say "host name:        ${HOST}"
  say "contact:          ${CONTACT}"
  say "access mode:      ${MODE}${ACCOUNT_URL:+ (${ACCOUNT_URL})}"
  say "token bucket:     ${RATE} bytes/s per computer, burst ${BURST} bytes"
  say "images:           ${RELAY_IMAGE}, ${ACCESS_IMAGE}"
  say "ports opened:     TCP 80, TCP 443, UDP ${QUIC_PORT}; SSH stays open on TCP ${SSH_PORT}"

  if [[ "$HOST" != "RELAY_HOSTNAME" ]] && have getent; then
    local resolved
    resolved="$(getent ahosts "$HOST" 2>/dev/null | awk '{print $1}' | sort -u | tr '\n' ' ' || true)"
    if [[ -z "$resolved" ]]; then
      say "NOTE: ${HOST} does not resolve yet. Let's Encrypt needs its A/AAAA records pointing here."
    else
      say "${HOST} resolves to: ${resolved}"
    fi
  fi
}

packages() {
  step "Install Docker, the firewall tools and curl"
  local want=() p
  for p in docker.io docker-buildx ufw nftables curl ca-certificates iproute2 openssl; do
    if [[ "$p" == docker.io ]] && have docker; then
      say "present: docker ($(command -v docker))"
      continue
    fi
    if [[ "$p" == docker-buildx ]]; then
      if have docker && docker buildx version >/dev/null 2>&1; then
        say "present: docker buildx"
        continue
      fi
      if have apt-cache && ! apt-cache show docker-buildx >/dev/null 2>&1; then
        say "docker-buildx is not packaged here: the classic builder is used (copy link/ without target/)."
        continue
      fi
    fi
    if pkg_installed "$p"; then
      say "present: ${p}"
    else
      want+=("$p")
    fi
  done
  if ((${#want[@]})); then
    run apt-get update
    run env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "${want[@]}"
  fi
  run systemctl enable --now docker.service
}

swap_for_build() {
  ((SKIP_BUILD)) && return 0
  step "Make sure the build has enough memory"
  local mem_kb=0 swap_kb=0
  if [[ -r /proc/meminfo ]]; then
    mem_kb="$(awk '/^MemTotal:/ {print $2}' /proc/meminfo)"
    swap_kb="$(awk '/^SwapTotal:/ {print $2}' /proc/meminfo)"
  fi
  if ((mem_kb >= 2000000 || swap_kb > 0)); then
    say "memory ${mem_kb} kB, swap ${swap_kb} kB: enough"
    return 0
  fi
  say "Under 2 GB of memory and no swap: adding a 2 GB swap file so the Rust build can link."
  if [[ -f /swapfile ]]; then
    say "exists: /swapfile"
  else
    run fallocate -l 2G /swapfile
    run chmod 600 /swapfile
    run mkswap /swapfile
  fi
  run swapon /swapfile
  if grep -qs '^/swapfile ' /etc/fstab; then
    say "unchanged: /etc/fstab"
  elif ((DRY_RUN)); then
    say "would add to /etc/fstab: /swapfile none swap sw 0 0"
  else
    printf '/swapfile none swap sw 0 0\n' >>/etc/fstab
    say "added /swapfile to /etc/fstab"
  fi
}

firewall() {
  step "Open the firewall: TCP 80 and 443, UDP ${QUIC_PORT}; keep SSH open"
  run ufw default deny incoming
  run ufw default allow outgoing
  run ufw allow "${SSH_PORT}/tcp" comment "SSH"
  run ufw allow 80/tcp comment "Evani.Link hints: HTTP"
  run ufw allow 443/tcp comment "Evani.Link hints: relay over HTTPS"
  run ufw allow "${QUIC_PORT}/udp" comment "Evani.Link hints: QUIC address discovery"
  if have ufw && ufw status 2>/dev/null | grep -q '^Status: active'; then
    say "ufw: already active"
  else
    run ufw --force enable
  fi

  step "Limit new connections per address (iroh-relay 1.4.1 does not enforce accept_conn_limit yet)"
  local nft_bin
  nft_bin="$(command -v nft || echo /usr/sbin/nft)"
  local rules
  rules="$(cat <<EOF
#!/usr/sbin/nft -f
# Written by deploy.sh (Evani.Link introductions server). Per-address limit on new
# connections, standing in for iroh-relay's accept_conn_limit / accept_conn_burst,
# which 1.4.1 reads but does not enforce. Generous enough for many computers behind
# one shared (CGNAT) address.
table inet evani_link_hints
delete table inet evani_link_hints
table inet evani_link_hints {
	set tcp4 { type ipv4_addr; size 65536; flags dynamic,timeout; timeout 1m; }
	set tcp6 { type ipv6_addr; size 65536; flags dynamic,timeout; timeout 1m; }
	set udp4 { type ipv4_addr; size 65536; flags dynamic,timeout; timeout 1m; }
	set udp6 { type ipv6_addr; size 65536; flags dynamic,timeout; timeout 1m; }
	chain input {
		type filter hook input priority -5; policy accept;
		tcp dport { 80, 443 } ct state new update @tcp4 { ip saddr limit rate over 20/second burst 100 packets } drop
		tcp dport { 80, 443 } ct state new update @tcp6 { ip6 saddr limit rate over 20/second burst 100 packets } drop
		udp dport ${QUIC_PORT} update @udp4 { ip saddr limit rate over 200/second burst 400 packets } drop
		udp dport ${QUIC_PORT} update @udp6 { ip6 saddr limit rate over 200/second burst 400 packets } drop
	}
}
EOF
)"
  ensure_dir "$CONF_DIR" 0755
  write_file "$NFT_FILE" 0644 "$rules"
  local nft_changed=$WROTE
  local unit
  unit="$(cat <<EOF
[Unit]
Description=Evani.Link introductions server: per-address connection limit
After=network-pre.target
Before=evani-link-relay.service

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=${nft_bin} -f ${NFT_FILE}
ExecStop=${nft_bin} delete table inet evani_link_hints

[Install]
WantedBy=multi-user.target
EOF
)"
  write_file "${UNIT_DIR}/evani-link-hints-ratelimit.service" 0644 "$unit"
  if ((WROTE)); then UNITS_DIRTY=1; fi
  if ((nft_changed)); then
    if ((DRY_RUN)); then
      say "would check the rules: ${nft_bin} -c -f ${NFT_FILE}"
    else
      "$nft_bin" -c -f "$NFT_FILE" || die "The connection-limit rules in ${NFT_FILE} were refused by nft."
    fi
  fi
  RATELIMIT_DIRTY=$nft_changed
}

RATELIMIT_DIRTY=0
TOKEN=""

config_files() {
  step "Write the configuration to ${CONF_DIR}"
  ensure_dir "$CONF_DIR" 0755
  ensure_dir "$ALLOW_DIR" 0755

  local relay_toml
  relay_toml="$(sed \
    -e "/^[[:space:]]*#/!s/RELAY_HOSTNAME/${HOST}/" \
    -e "/^[[:space:]]*#/!s/RELAY_CONTACT/${CONTACT}/" \
    -e "s/^bytes_per_second = .*/bytes_per_second = ${RATE}/" \
    -e "s/^max_burst_bytes = .*/max_burst_bytes = ${BURST}/" \
    "${SCRIPT_DIR}/relay.toml")"
  if ((!DRY_RUN)) && grep -v '^[[:space:]]*#' <<<"$relay_toml" | grep -q 'RELAY_HOSTNAME\|RELAY_CONTACT'; then
    die "relay.toml still has a placeholder after filling in the host name and contact."
  fi
  write_file "${CONF_DIR}/relay.toml" 0644 "$relay_toml"
  if ((WROTE)); then RELAY_DIRTY=1; fi

  # The shared token: the relay sends it, evani-link-access checks it. Made once.
  local token_file="${CONF_DIR}/token.env"
  if [[ -r "$token_file" ]]; then
    TOKEN="$(sed -n 's/^EVANI_LINK_ACCESS_TOKEN=//p' "$token_file" | head -n 1)"
  fi
  if [[ -z "$TOKEN" ]]; then
    if ((DRY_RUN)); then
      say "would make a new shared token (openssl rand -hex 32) for ${token_file}"
      TOKEN="<new token>"
    else
      TOKEN="$(openssl rand -hex 32)"
    fi
  else
    say "keeping the existing shared token"
  fi
  write_file "$token_file" 0600 "$(printf 'IROH_RELAY_HTTP_BEARER_TOKEN=%s\nEVANI_LINK_ACCESS_TOKEN=%s' "$TOKEN" "$TOKEN")"
  if ((WROTE)); then RELAY_DIRTY=1; ACCESS_DIRTY=1; fi

  local access_env
  access_env="$(printf 'EVANI_LINK_ACCESS_MODE=%s\nEVANI_LINK_ACCESS_LISTEN=%s\nEVANI_LINK_ACCESS_ALLOW_FILE=/etc/evani-link-access/allow/allow.txt' "$MODE" "$ACCESS_LISTEN")"
  if [[ "$MODE" == account-service ]]; then
    access_env+=$'\n'"EVANI_LINK_ACCESS_ACCOUNT_URL=${ACCOUNT_URL}"
  fi
  write_file "${CONF_DIR}/access.env" 0644 "$access_env"
  if ((WROTE)); then ACCESS_DIRTY=1; fi

  # The allow file is the owner's list: made once, never overwritten.
  if [[ -f "${ALLOW_DIR}/allow.txt" ]]; then
    say "keeping: ${ALLOW_DIR}/allow.txt ($(grep -cvE '^[[:space:]]*(#|$)' "${ALLOW_DIR}/allow.txt" || true) device keys)"
  else
    write_file "${ALLOW_DIR}/allow.txt" 0644 "# Evani.Link introductions server: computers let in (allow-file mode).
# One device key (64 hex characters) per line; # starts a comment.
# Changes are picked up within seconds, no restart needed. See deploy.md."
  fi
}

images() {
  step "Build or find the images"
  # BuildKit reads hints/Dockerfile.dockerignore; it needs the buildx plugin.
  if have docker && docker buildx version >/dev/null 2>&1; then
    export DOCKER_BUILDKIT=1
  else
    export DOCKER_BUILDKIT=0
    say "building with the classic builder (no buildx): the whole ${SOURCE_DIR} is sent as context."
  fi
  local build_args=(--build-arg "RUST_IMAGE=${RUST_IMAGE}" --build-arg "RUNTIME_IMAGE=${RUNTIME_IMAGE}")
  local target image
  for target in relay access; do
    if [[ "$target" == relay ]]; then image=$RELAY_IMAGE; else image=$ACCESS_IMAGE; fi
    if have docker && docker image inspect "$image" >/dev/null 2>&1 && ((!REBUILD)); then
      say "present: ${image}"
      continue
    fi
    if ((SKIP_BUILD)); then
      ((DRY_RUN)) || die "The image ${image} is not loaded. Load it (docker load) or drop --skip-build."
      say "would need the image ${image} loaded (docker load)"
      continue
    fi
    run docker build -f "${SCRIPT_DIR}/Dockerfile" --target "$target" "${build_args[@]}" -t "$image" "$SOURCE_DIR"
    if [[ "$target" == relay ]]; then RELAY_DIRTY=1; else ACCESS_DIRTY=1; fi
  done
}

logging() {
  step "Keep the services' logs in memory for one hour only (SPEC 7.4)"
  write_file "$JOURNAL_CONF" 0644 "# Written by deploy.sh. The introductions server's own log namespace: kept in
# memory only (lost on reboot), files rotated every 15 minutes, nothing older than
# one hour. The relay logs warnings and errors only (RUST_LOG=warn), with no line
# per connection, so nothing records who talks to whom.
[Journal]
Storage=volatile
RuntimeMaxUse=32M
MaxFileSec=15min
MaxRetentionSec=1h"
  if ((WROTE)); then RELAY_DIRTY=1; ACCESS_DIRTY=1; fi
  if ((DRY_RUN)) || ! have systemctl; then
    say "would run: systemctl restart systemd-journald@${JOURNAL_NS}.service (if it is running)"
  elif ((WROTE)) && systemctl is-active --quiet "systemd-journald@${JOURNAL_NS}.service"; then
    systemctl restart "systemd-journald@${JOURNAL_NS}.service"
  fi
}

health_script() {
  step "Install the health check"
  write_file "$HEALTH_BIN" 0755 "$(cat "${SCRIPT_DIR}/health.sh")"
}

units() {
  step "Write the systemd services"
  local docker_bin
  docker_bin="$(command -v docker || echo /usr/bin/docker)"

  write_file "${UNIT_DIR}/evani-link-access.service" 0644 "$(cat <<EOF
[Unit]
Description=Evani.Link introductions server: access check (evani-link-access)
Requires=docker.service
After=docker.service network-online.target
Wants=network-online.target

[Service]
LogNamespace=${JOURNAL_NS}
Restart=always
RestartSec=5
TimeoutStopSec=20
ExecStartPre=-${docker_bin} rm -f evani-link-access
ExecStart=${docker_bin} run --rm --name evani-link-access \\
  --network host --read-only --cap-drop ALL --security-opt no-new-privileges \\
  --memory 64m --pids-limit 64 --log-driver none \\
  --env-file ${CONF_DIR}/access.env --env-file ${CONF_DIR}/token.env \\
  --volume ${ALLOW_DIR}:/etc/evani-link-access/allow:ro \\
  ${ACCESS_IMAGE}
ExecStop=${docker_bin} stop -t 10 evani-link-access

[Install]
WantedBy=multi-user.target
EOF
)"
  if ((WROTE)); then UNITS_DIRTY=1; ACCESS_DIRTY=1; fi

  # No --security-opt no-new-privileges here: it would stop the binary's one file
  # capability (binding ports 80 and 443 as a non-root user) from taking effect.
  write_file "${UNIT_DIR}/evani-link-relay.service" 0644 "$(cat <<EOF
[Unit]
Description=Evani.Link introductions server (iroh-relay ${RELAY_VERSION})
Requires=docker.service
Wants=evani-link-access.service evani-link-hints-ratelimit.service network-online.target
After=docker.service network-online.target evani-link-access.service evani-link-hints-ratelimit.service

[Service]
LogNamespace=${JOURNAL_NS}
Restart=always
RestartSec=5
TimeoutStopSec=20
ExecStartPre=-${docker_bin} rm -f evani-link-relay
ExecStart=${docker_bin} run --rm --name evani-link-relay \\
  --network host --read-only --tmpfs /tmp:rw,noexec,nosuid,size=16m \\
  --cap-drop ALL --cap-add NET_BIND_SERVICE \\
  --memory 512m --pids-limit 256 --log-driver none \\
  --env-file ${CONF_DIR}/token.env --env RUST_LOG=warn \\
  --volume ${CONF_DIR}/relay.toml:/etc/iroh-relay/relay.toml:ro \\
  --volume ${CERT_VOLUME}:/var/lib/iroh-relay/certs \\
  ${RELAY_IMAGE}
ExecStop=${docker_bin} stop -t 10 evani-link-relay

[Install]
WantedBy=multi-user.target
EOF
)"
  if ((WROTE)); then UNITS_DIRTY=1; RELAY_DIRTY=1; fi

  write_file "${UNIT_DIR}/evani-link-hints-health.service" 0644 "$(cat <<EOF
[Unit]
Description=Evani.Link introductions server: health check
After=evani-link-relay.service

[Service]
Type=oneshot
LogNamespace=${JOURNAL_NS}
ExecStart=${HEALTH_BIN} --restart
EOF
)"
  if ((WROTE)); then UNITS_DIRTY=1; fi

  write_file "${UNIT_DIR}/evani-link-hints-health.timer" 0644 "$(cat <<EOF
[Unit]
Description=Evani.Link introductions server: health check every 5 minutes

[Timer]
OnBootSec=3min
OnUnitActiveSec=5min

[Install]
WantedBy=timers.target
EOF
)"
  if ((WROTE)); then UNITS_DIRTY=1; fi
}

start() {
  step "Start or restart the services"
  if ((UNITS_DIRTY)); then
    run systemctl daemon-reload
  else
    say "services unchanged: no daemon-reload needed"
  fi
  run systemctl enable --now evani-link-hints-ratelimit.service
  if ((RATELIMIT_DIRTY)); then
    run systemctl restart evani-link-hints-ratelimit.service
  fi
  local svc dirty
  for svc in evani-link-access evani-link-relay; do
    if [[ "$svc" == evani-link-access ]]; then dirty=$ACCESS_DIRTY; else dirty=$RELAY_DIRTY; fi
    run systemctl enable "${svc}.service"
    if ((dirty)); then
      run systemctl restart "${svc}.service"
    elif ((!DRY_RUN)) && systemctl is-active --quiet "${svc}.service"; then
      say "running and unchanged: ${svc}"
    else
      run systemctl start "${svc}.service"
    fi
  done
  run systemctl enable --now evani-link-hints-health.timer
}

check_health() {
  step "Check the server (the first certificate can take a minute)"
  if ((DRY_RUN)); then
    say "would run: ${HEALTH_BIN} (up to 24 tries, 5 seconds apart)"
    return 0
  fi
  local try
  for try in $(seq 1 24); do
    if "$HEALTH_BIN"; then
      say "healthy after ${try} check(s)."
      return 0
    fi
    sleep 5
  done
  die "The server is not healthy after 2 minutes. Look at: journalctl --namespace=${JOURNAL_NS} -u evani-link-relay -u evani-link-access"
}

summary() {
  step "Done"
  if ((DRY_RUN)); then
    say "Dry run finished: nothing was changed."
  fi
  say "Relay URL for release builds: https://${HOST}/"
  say "Logs:    journalctl --namespace=${JOURNAL_NS} -u evani-link-relay -u evani-link-access"
  say "Health:  ${HEALTH_BIN}"
  if [[ "$MODE" == allow-file ]]; then
    say "Let computers in: add their device keys to ${ALLOW_DIR}/allow.txt (no restart needed)."
  fi
}

main() {
  parse_args "$@"
  preflight
  settings
  packages
  swap_for_build
  firewall
  config_files
  images
  logging
  health_script
  units
  start
  check_health
  summary
}

main "$@"
