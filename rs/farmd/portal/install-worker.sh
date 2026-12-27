#!/usr/bin/env bash
# Interactive CLI pairing installer for a Linux farmd farmd worker.
#
# Flow:
#   1. Verifies or downloads the `farmd` binary and checks its SHA-256.
#   2. Pins the farm SSH host key / fingerprint and `farmd` server public key.
#   3. Prompts (masked/no-echo) for the one-time worker token and writes it mode 0600.
#   4. Prompts "Start farmd worker automatically on user login? [Y/n]:" (default Yes).
#   5. Writes polite idle-priority worker config + systemd --user units (when enabled).
#   6. Runs a live `farmd ping` smoke test and prints a crisp PASS/FAIL summary.
set -euo pipefail

PORTAL_URL="https://farm.example.com"
WORKER_NAME=""
SSH_HOST="farm-server.example.com"
SSH_USER="farmd"
SSH_FINGERPRINT=""
SSH_KNOWN_HOSTS_LINE=""
SSH_KEY="${HOME}/.ssh/farmd-tunnel_ed25519"
SERVER_KEY="39bec9a304f45aa9bfd9e97a55d67c3a37ab5b7764f5d2b6ba3b9646578f5090"
FARMD_BIN=""
FARMD_SHA256=""
RELEASE_KEYS=()
AUTOSTART="prompt"
CONFIG_DIR="${HOME}/.config/farmd"
STATE_DIR="${HOME}/.local/state/farmd"
BIN_DIR="${HOME}/.local/bin"
UNITS_DIR="${HOME}/.config/systemd/user"
TOKEN_FILE=""
SOCKET_PATH=""
SMOKE_SOCKET=""
SKIP_SYSTEMD=0
WORKER_STARTED=0
SKIP_SMOKE=0
DRY_RUN=0

usage() {
    cat <<'EOF'
Usage: install-worker.sh [options]

Options:
  --portal-url URL            Registration portal URL (default: https://farm.example.com)
  --worker-name SLUG          Worker ID slug [a-z0-9][a-z0-9-]{1,31}
  --ssh-host HOST             Farm SSH host (default: farm-server.example.com)
  --ssh-user USER             Farm SSH tunnel user (default: farmd)
  --ssh-fingerprint FP        Expected SHA256:... SSH host fingerprint
  --ssh-known-hosts-line LINE Explicit known_hosts line to pin
  --ssh-key PATH              Worker SSH private key (default: ~/.ssh/farmd-tunnel_ed25519)
  --server-key HEX64          Pinned 64-hex farmd server public key
  --release-key HEX64         Key that signs farmd releases; without it the worker never
                              updates itself (repeatable)
  --farmd-bin PATH            Use an existing farmd binary instead of downloading
  --farmd-sha256 HEX64        Expected SHA-256 of the farmd binary
  --autostart=yes|no          Non-interactive override for login autostart prompt
  --config-dir DIR            Config directory (default: ~/.config/farmd)
  --state-dir DIR             State directory (default: ~/.local/state/farmd)
  --bin-dir DIR               Binary install directory (default: ~/.local/bin)
  --units-dir DIR             systemd --user units directory (default: ~/.config/systemd/user)
  --token-file PATH           Destination path for mode-600 worker token file
  --smoke-socket PATH         Existing Unix socket for smoke test (skips starting tunnel)
  --skip-systemd              Write files without invoking systemctl --user
  --skip-smoke                Skip live smoke test
  --dry-run                   Print planned actions without writing files
  -h, --help                  Show this help
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --portal-url) PORTAL_URL="$2"; shift 2 ;;
        --portal-url=*) PORTAL_URL="${1#*=}"; shift ;;
        --worker-name) WORKER_NAME="$2"; shift 2 ;;
        --worker-name=*) WORKER_NAME="${1#*=}"; shift ;;
        --ssh-host) SSH_HOST="$2"; shift 2 ;;
        --ssh-host=*) SSH_HOST="${1#*=}"; shift ;;
        --ssh-user) SSH_USER="$2"; shift 2 ;;
        --ssh-user=*) SSH_USER="${1#*=}"; shift ;;
        --ssh-fingerprint) SSH_FINGERPRINT="$2"; shift 2 ;;
        --ssh-fingerprint=*) SSH_FINGERPRINT="${1#*=}"; shift ;;
        --ssh-known-hosts-line) SSH_KNOWN_HOSTS_LINE="$2"; shift 2 ;;
        --ssh-known-hosts-line=*) SSH_KNOWN_HOSTS_LINE="${1#*=}"; shift ;;
        --ssh-key) SSH_KEY="$2"; shift 2 ;;
        --ssh-key=*) SSH_KEY="${1#*=}"; shift ;;
        --server-key) SERVER_KEY="$2"; shift 2 ;;
        --server-key=*) SERVER_KEY="${1#*=}"; shift ;;
        --release-key) RELEASE_KEYS+=("$2"); shift 2 ;;
        --release-key=*) RELEASE_KEYS+=("${1#*=}"); shift ;;
        --farmd-bin) FARMD_BIN="$2"; shift 2 ;;
        --farmd-bin=*) FARMD_BIN="${1#*=}"; shift ;;
        --farmd-sha256) FARMD_SHA256="$2"; shift 2 ;;
        --farmd-sha256=*) FARMD_SHA256="${1#*=}"; shift ;;
        --autostart) AUTOSTART="$2"; shift 2 ;;
        --autostart=*) AUTOSTART="${1#*=}"; shift ;;
        --config-dir) CONFIG_DIR="$2"; shift 2 ;;
        --config-dir=*) CONFIG_DIR="${1#*=}"; shift ;;
        --state-dir) STATE_DIR="$2"; shift 2 ;;
        --state-dir=*) STATE_DIR="${1#*=}"; shift ;;
        --bin-dir) BIN_DIR="$2"; shift 2 ;;
        --bin-dir=*) BIN_DIR="${1#*=}"; shift ;;
        --units-dir) UNITS_DIR="$2"; shift 2 ;;
        --units-dir=*) UNITS_DIR="${1#*=}"; shift ;;
        --token-file) TOKEN_FILE="$2"; shift 2 ;;
        --token-file=*) TOKEN_FILE="${1#*=}"; shift ;;
        --smoke-socket) SMOKE_SOCKET="$2"; shift 2 ;;
        --smoke-socket=*) SMOKE_SOCKET="${1#*=}"; shift ;;
        --skip-systemd) SKIP_SYSTEMD=1; shift ;;
        --skip-smoke) SKIP_SMOKE=1; shift ;;
        --dry-run) DRY_RUN=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) echo "Unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
done

if [[ -z "${WORKER_NAME}" ]]; then
    raw_host=$(hostname -s 2>/dev/null || hostname 2>/dev/null || echo "worker")
    WORKER_NAME=$(printf '%s' "${raw_host}" | tr '[:upper:]' '[:lower:]' | tr -cd 'a-z0-9-' | cut -c1-32)
    WORKER_NAME="${WORKER_NAME#-}"
    [[ ${#WORKER_NAME} -lt 2 ]] && WORKER_NAME="farm-worker"
fi

if [[ ! "${WORKER_NAME}" =~ ^[a-z0-9][a-z0-9-]{1,31}$ ]]; then
    echo "ERROR: Invalid worker name '${WORKER_NAME}' (expected [a-z0-9][a-z0-9-]{1,31})." >&2
    exit 2
fi

if [[ ! "${SERVER_KEY}" =~ ^[0-9a-f]{64}$ ]]; then
    echo "ERROR: --server-key must be 64 lowercase hex characters." >&2
    exit 2
fi
for key in ${RELEASE_KEYS[@]+"${RELEASE_KEYS[@]}"}; do
    if [[ ! "${key}" =~ ^[0-9a-f]{64}$ ]]; then
        echo "ERROR: --release-key must be 64 lowercase hex characters." >&2
        exit 2
    fi
done

if [[ ! "${SSH_HOST}" =~ ^[A-Za-z0-9][A-Za-z0-9._-]{0,252}$ ]]; then
    echo "ERROR: Invalid --ssh-host '${SSH_HOST}'." >&2
    exit 2
fi

if [[ ! "${SSH_USER}" =~ ^[A-Za-z0-9._-]{1,64}$ ]]; then
    echo "ERROR: Invalid --ssh-user '${SSH_USER}'." >&2
    exit 2
fi

validate_safe_path() {
    local label="$1"
    local val="$2"
    if [[ -z "${val}" ]]; then
        return 0
    fi
    if [[ "${val}" == *$'\n'* || "${val}" == *$'\r'* || "${val}" == *'"'* || "${val}" == *"'"* || "${val}" == *'`'* || "${val}" == *'$'* || "${val}" == *';'* ]]; then
        echo "ERROR: Unsafe characters in ${label}." >&2
        exit 2
    fi
}

validate_safe_path "--portal-url" "${PORTAL_URL}"
validate_safe_path "--config-dir" "${CONFIG_DIR}"
validate_safe_path "--state-dir" "${STATE_DIR}"
validate_safe_path "--bin-dir" "${BIN_DIR}"
validate_safe_path "--units-dir" "${UNITS_DIR}"
validate_safe_path "--ssh-key" "${SSH_KEY}"
validate_safe_path "--token-file" "${TOKEN_FILE}"
validate_safe_path "--farmd-bin" "${FARMD_BIN}"
validate_safe_path "--smoke-socket" "${SMOKE_SOCKET}"

if [[ -z "${TOKEN_FILE}" ]]; then
    TOKEN_FILE="${CONFIG_DIR}/worker-${WORKER_NAME}.token"
fi
SOCKET_PATH="${STATE_DIR}/sock/farmd.sock"
KNOWN_HOSTS_FILE="${CONFIG_DIR}/known_hosts"
SERVER_KEY_FILE="${CONFIG_DIR}/worker-server-key"
WORKER_CONFIG_FILE="${CONFIG_DIR}/worker.json"

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print $1}'
    else
        python3 -c 'import hashlib, sys; print(hashlib.sha256(open(sys.argv[1], "rb").read()).hexdigest())' "$1"
    fi
}

echo "=== farmd Farm Worker Pairing Installer (Linux) ==="
echo "Worker: ${WORKER_NAME}"
echo "Farm server: ${SSH_USER}@${SSH_HOST}"

# 1. Verify or download farmd binary
TARGET_FARMD="${BIN_DIR}/farmd"
if [[ -n "${FARMD_BIN}" ]]; then
    if [[ ! -x "${FARMD_BIN}" ]]; then
        echo "ERROR: --farmd-bin '${FARMD_BIN}' is not an executable file." >&2
        exit 1
    fi
    if [[ -n "${FARMD_SHA256}" ]]; then
        actual_sha=$(sha256_of "${FARMD_BIN}")
        if [[ "${actual_sha,,}" != "${FARMD_SHA256,,}" ]]; then
            echo "ERROR: farmd SHA-256 mismatch (expected ${FARMD_SHA256}, got ${actual_sha})." >&2
            exit 1
        fi
    fi
    TARGET_FARMD="${FARMD_BIN}"
else
    if [[ "${DRY_RUN}" -eq 1 ]]; then
        echo "[dry-run] Would download ${PORTAL_URL%/}/downloads/farmd -> ${TARGET_FARMD}"
    else
        mkdir -p "${BIN_DIR}"
        tmp_farmd=$(mktemp "${BIN_DIR}/.farmd.tmp.XXXXXX")
        tmp_hdr=$(mktemp)
        trap 'rm -f -- "${tmp_farmd:-}" "${tmp_hdr:-}"' EXIT
        echo "Downloading farmd from ${PORTAL_URL%/}/downloads/farmd..."
        curl -fsSL -D "${tmp_hdr}" "${PORTAL_URL%/}/downloads/farmd" -o "${tmp_farmd}"
        hdr_sha=$(awk 'tolower($1)=="x-content-sha256:" {gsub(/\r/,"",$2); print tolower($2)}' "${tmp_hdr}" | tail -n1)
        expected_sha="${FARMD_SHA256:-${hdr_sha}}"
        actual_sha=$(sha256_of "${tmp_farmd}")
        if [[ -n "${expected_sha}" && "${actual_sha,,}" != "${expected_sha,,}" ]]; then
            echo "ERROR: Downloaded farmd SHA-256 mismatch (expected ${expected_sha}, got ${actual_sha})." >&2
            exit 1
        fi
        chmod 0755 "${tmp_farmd}"
        mv -f "${tmp_farmd}" "${TARGET_FARMD}"
        rm -f "${tmp_hdr}"
        trap - EXIT
    fi
fi

# 2. Prompt for worker token (masked / no-echo; never logged)
WORKER_TOKEN=""
if [[ -t 0 ]]; then
    printf 'Paste your farm.example.com worker token: ' >&2
    IFS= read -r -s WORKER_TOKEN
    printf '\n' >&2
else
    printf 'Paste your farm.example.com worker token:\n' >&2
    IFS= read -r WORKER_TOKEN || true
fi
WORKER_TOKEN="${WORKER_TOKEN%$'\r'}"
if [[ -z "${WORKER_TOKEN}" ]]; then
    echo "ERROR: Worker token cannot be empty." >&2
    exit 1
fi

# 3. Prompt for login autostart (default Yes on Enter)
AUTOSTART_ENABLED=1
case "${AUTOSTART,,}" in
    yes|y|true|1)
        AUTOSTART_ENABLED=1
        ;;
    no|n|false|0)
        AUTOSTART_ENABLED=0
        ;;
    prompt)
        printf 'Start farmd worker automatically on user login? [Y/n]: ' >&2
        IFS= read -r reply || reply=""
        reply="${reply%$'\r'}"
        case "${reply,,}" in
            ""|y|yes)
                AUTOSTART_ENABLED=1
                ;;
            n|no)
                AUTOSTART_ENABLED=0
                ;;
            *)
                echo "ERROR: Please answer y or n (got '${reply}')." >&2
                exit 2
                ;;
        esac
        ;;
    *)
        echo "ERROR: Invalid --autostart value '${AUTOSTART}' (expected yes, no, or prompt)." >&2
        exit 2
        ;;
esac

if [[ "${DRY_RUN}" -eq 1 ]]; then
    echo "[dry-run] Would write token (mode 600) to ${TOKEN_FILE}"
    echo "[dry-run] Would pin server key and known_hosts in ${CONFIG_DIR}"
    echo "[dry-run] Autostart on login: $([[ ${AUTOSTART_ENABLED} -eq 1 ]] && echo enabled || echo disabled)"
    exit 0
fi

# 4. Write token atomically with mode 600 + pin server key & known_hosts
mkdir -p "${CONFIG_DIR}" "${STATE_DIR}/worker" "${STATE_DIR}/sock"
chmod 700 "${CONFIG_DIR}" "${STATE_DIR}/sock"

(
    umask 077
    tmp_tok=$(mktemp "${CONFIG_DIR}/.token.tmp.XXXXXX")
    printf '%s\n' "${WORKER_TOKEN}" > "${tmp_tok}"
    chmod 600 "${tmp_tok}"
    mv -f "${tmp_tok}" "${TOKEN_FILE}"
)
unset WORKER_TOKEN

printf '%s\n' "${SERVER_KEY}" > "${SERVER_KEY_FILE}"
chmod 600 "${SERVER_KEY_FILE}"

if [[ -n "${SSH_KNOWN_HOSTS_LINE}" ]]; then
    if [[ -n "${SSH_FINGERPRINT}" ]]; then
        if ! command -v ssh-keygen >/dev/null 2>&1; then
            echo "ERROR: ssh-keygen is required to verify --ssh-fingerprint." >&2
            exit 1
        fi
        kh_tmp=$(mktemp)
        printf '%s\n' "${SSH_KNOWN_HOSTS_LINE}" > "${kh_tmp}"
        actual_fp=$(ssh-keygen -lf "${kh_tmp}" | awk '{print $2}' | head -n1)
        rm -f "${kh_tmp}"
        if [[ "${actual_fp}" != "${SSH_FINGERPRINT}" ]]; then
            echo "ERROR: SSH host key fingerprint mismatch (expected ${SSH_FINGERPRINT}, got ${actual_fp})." >&2
            exit 1
        fi
    fi
    printf '%s\n' "${SSH_KNOWN_HOSTS_LINE}" > "${KNOWN_HOSTS_FILE}"
    chmod 644 "${KNOWN_HOSTS_FILE}"
elif [[ -n "${SSH_FINGERPRINT}" ]]; then
    if ! command -v ssh-keyscan >/dev/null 2>&1 || ! command -v ssh-keygen >/dev/null 2>&1; then
        echo "ERROR: ssh-keyscan and ssh-keygen are required to pin --ssh-fingerprint." >&2
        exit 1
    fi
    scanned=$(ssh-keyscan -t ed25519 -- "${SSH_HOST}" 2>/dev/null | head -n1 || true)
    if [[ -z "${scanned}" ]]; then
        echo "ERROR: Failed to scan SSH host key for ${SSH_HOST}; refusing to proceed without pinned host key." >&2
        exit 1
    fi
    kh_tmp=$(mktemp)
    printf '%s\n' "${scanned}" > "${kh_tmp}"
    actual_fp=$(ssh-keygen -lf "${kh_tmp}" | awk '{print $2}' | head -n1)
    rm -f "${kh_tmp}"
    if [[ "${actual_fp}" != "${SSH_FINGERPRINT}" ]]; then
        echo "ERROR: Scanned SSH host fingerprint mismatch (expected ${SSH_FINGERPRINT}, got ${actual_fp})." >&2
        exit 1
    fi
    printf '%s\n' "${scanned}" > "${KNOWN_HOSTS_FILE}"
    chmod 644 "${KNOWN_HOSTS_FILE}"
fi

# 5. Write polite idle-priority worker config if not already present
if [[ ! -f "${WORKER_CONFIG_FILE}" ]]; then
    cat > "${WORKER_CONFIG_FILE}" <<EOF
{
  "state_dir": "${STATE_DIR}/worker",
  "slots": 2,
  "cpus": 2,
  "memory_bytes": 4294967296,
  "disk_bytes": 21474836480,
  "labels": ["x86-64-v3"],
  "veto_file": "${CONFIG_DIR}/VETO",
  "allowed_submitters": ["newton"]
}
EOF
    chmod 600 "${WORKER_CONFIG_FILE}"
fi
# Also into settings from an earlier install: a worker without the key never updates.
if [[ ${#RELEASE_KEYS[@]} -gt 0 ]]; then
    python3 - "${WORKER_CONFIG_FILE}" "${RELEASE_KEYS[@]}" <<'EOF' || {
import json, os, sys
path, keys = sys.argv[1], sys.argv[2:]
with open(path, encoding="utf-8") as f:
    config = json.load(f)
if config.get("release_keys") != keys:
    config["release_keys"] = keys
    with open(path + ".new", "w", encoding="utf-8", opener=lambda p, flags: os.open(p, flags, 0o600)) as f:
        json.dump(config, f, indent=2)
        f.write("\n")
    os.replace(path + ".new", path)
EOF
        echo "ERROR: Could not write the release key into ${WORKER_CONFIG_FILE}. Without it this computer never updates itself." >&2
        exit 1
    }
fi

# 6. Configure login-autostart systemd --user units when requested
if [[ "${AUTOSTART_ENABLED}" -eq 1 ]]; then
    mkdir -p "${UNITS_DIR}"
    kh_opt=""
    if [[ -f "${KNOWN_HOSTS_FILE}" ]]; then
        kh_opt="-o StrictHostKeyChecking=yes -o UserKnownHostsFile=${KNOWN_HOSTS_FILE}"
    fi
    key_opt=""
    if [[ -f "${SSH_KEY}" ]]; then
        key_opt="-i ${SSH_KEY}"
    fi
    cat > "${UNITS_DIR}/backfill.slice" <<'EOF'
[Unit]
Description=farmd farm compressible (backfill) jobs; yields to interactive work

[Slice]
CPUWeight=idle
IOWeight=1
MemoryMax=4G
MemorySwapMax=0
EOF
    cat > "${UNITS_DIR}/farmd-tunnel.service" <<EOF
[Unit]
Description=farmd: SSH forward to ${SSH_HOST} farm server socket
After=network-online.target
Wants=network-online.target

[Service]
ExecStartPre=/bin/sh -c 'mkdir -p "${STATE_DIR}/sock" && chmod 700 "${STATE_DIR}/sock"'
ExecStart=/usr/bin/ssh -N -o BatchMode=yes -o ExitOnForwardFailure=yes -o ServerAliveInterval=30 -o StreamLocalBindUnlink=yes ${kh_opt} ${key_opt} -L "${SOCKET_PATH}:/run/farmd/farmd.sock" "${SSH_USER}@${SSH_HOST}"
Restart=always
RestartSec=15

[Install]
WantedBy=default.target
EOF
    cat > "${UNITS_DIR}/farmd-worker.service" <<EOF
[Unit]
Description=farmd worker ${WORKER_NAME} against ${SSH_HOST}
Wants=farmd-tunnel.service
After=farmd-tunnel.service

[Service]
Slice=backfill.slice
Nice=19
IOSchedulingClass=idle
CPUWeight=idle
IOWeight=1
MemoryMax=4G
MemorySwapMax=0
# The SSH tunnel owns the Internet connection. A private user namespace
# here can prevent rootless Podman from creating its own namespace.
# Allow local sockets and kernel queries only. Jobs also use --network=none.
RestrictAddressFamilies=AF_UNIX AF_NETLINK
ExecStartPre=/usr/bin/env podman info --format {{.Host.Security.Rootless}}
ExecStart=${TARGET_FARMD} worker --config ${WORKER_CONFIG_FILE} --server unix:${SOCKET_PATH} --server-key ${SERVER_KEY} --token-file ${TOKEN_FILE}
Restart=on-failure
RestartSec=60

[Install]
WantedBy=default.target
EOF
    if [[ "${SKIP_SYSTEMD}" -eq 0 ]] && command -v systemctl >/dev/null 2>&1; then
        systemctl --user daemon-reload
        if ! systemctl --user enable --now farmd-tunnel.service farmd-worker.service; then
            echo "ERROR: The tunnel or worker could not start. To see the reason, enter: journalctl --user -u farmd-tunnel -u farmd-worker -n 20" >&2
            exit 1
        fi
        WORKER_STARTED=1
    fi
fi

# 7. Automated live smoke test
SMOKE_STATUS="SKIPPED"
SMOKE_RC=0
if [[ "${SKIP_SMOKE}" -eq 0 ]]; then
    target_sock="${SMOKE_SOCKET:-${SOCKET_PATH}}"
    if [[ -z "${SMOKE_SOCKET}" && "${SKIP_SYSTEMD}" -eq 0 && "${AUTOSTART_ENABLED}" -eq 1 ]]; then
        for _ in $(seq 1 40); do
            [[ -S "${target_sock}" ]] && break
            sleep 0.25
        done
    fi
    set +e
    ping_out=$("${TARGET_FARMD}" ping --server "unix:${target_sock}" --server-key "${SERVER_KEY}" --token-file "${TOKEN_FILE}" 2>&1)
    ping_rc=$?
    set -e
    if [[ "${ping_rc}" -eq 0 && "${ping_out}" =~ \"role\"[[:space:]]*:[[:space:]]*\"worker\" ]]; then
        SMOKE_STATUS="PASS"
    else
        SMOKE_STATUS="FAIL"
        SMOKE_RC=1
        echo "Smoke test detail: ${ping_out}" >&2
    fi
fi

echo ""
echo "=== farmd Worker Pairing Summary ==="
echo "Worker:             ${WORKER_NAME}"
echo "farmd binary:       ${TARGET_FARMD}"
echo "Token file:         ${TOKEN_FILE} (mode 0600)"
echo "Autostart on login: $([[ ${AUTOSTART_ENABLED} -eq 1 ]] && echo enabled || echo disabled)"
echo "Smoke test:         ${SMOKE_STATUS}"
# systemd calls a service started as soon as its program is launched, so look again.
if [[ "${WORKER_STARTED}" -eq 1 ]]; then
    sleep 5
    if systemctl --user is-active --quiet farmd-worker.service; then
        echo "Worker:             running"
    else
        echo "ERROR: The worker does not run, so this computer gets no jobs. To see the reason, enter: journalctl --user -u farmd-worker -n 20" >&2
        exit 1
    fi
fi
if ! command -v podman >/dev/null 2>&1; then
    echo "ERROR: This computer can't run farm jobs yet, because Podman is missing. Install it with: sudo apt install podman" >&2
    exit 1
fi
exit "${SMOKE_RC}"
