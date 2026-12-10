#!/usr/bin/env bash
# farm-setup.sh: join | doctor | leave a box to/from the farm (native Linux or WSL2 guest).
#
# Idempotent. Needs no root: everything is installed for the current user and
# runs under the systemd user manager, which must delegate the cpu and memory
# cgroup controllers (the default on systemd 252+; `doctor` checks it).
# Every file `join` writes is recorded in $STATE/installed.txt, and `leave`
# stops the units and removes exactly those files.
#
#   farm-setup.sh join   [--worker-image IMG] [--worker-cmd 'SH' | --worker-script FILE]
#                        [--trainer-image IMG --trainer-script FILE] [--no-start]
#                        [--projects P1,P2] [--worker-project P] [--trainer-project P]
#   --projects is this machine's allow-list: the projects whose jobs it accepts
#   (stored as `projects =` in farm.conf; default: keep the current list, or `any`).
#   A job tagged with a project outside the list is refused.
#   join --htcondor --projects P1[,P2] [--box NAME] [--cpus N] [--mem-mb M]
#                   [--condor-tarball FILE --condor-sha256 HEX]
#   also installs the HTCondor execute node (see htcondor/README.md).
#   farm-setup.sh token   (reads this box's pool token from stdin; never from argv)
#   farm-setup.sh doctor
#   farm-setup.sh leave
set -euo pipefail

SRC="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="$HOME/.local/bin"
SHARE="$HOME/.local/share/farm"
CONF="${XDG_CONFIG_HOME:-$HOME/.config}/farm"
UNITS="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
STATE="${XDG_STATE_HOME:-$HOME/.local/state}/farm"
LEDGER="$STATE/installed.txt"
UNIT_NAMES=(farm.slice farm-ci.slice farm-train.slice farm-selfplay.slice farmd.service farm-worker.service)

# GPU access for a rootless container: WSL2 exposes /dev/dxg plus the driver
# libraries under /usr/lib/wsl; native Linux uses the NVIDIA CDI spec.
gpu_args() {
  if is_wsl; then echo "--device /dev/dxg -v /usr/lib/wsl:/usr/lib/wsl:ro -e LD_LIBRARY_PATH=/usr/lib/wsl/lib"
  else echo "--device nvidia.com/gpu=all"; fi
}

set_conf() {  # set_conf KEY VALUE in farm.conf
  if grep -qE "^$1\s*=" "$CONF/farm.conf"; then sed -i -E "s|^$1\s*=.*|$1 = $2|" "$CONF/farm.conf"
  else echo "$1 = $2" >> "$CONF/farm.conf"; fi
}

# install_job ROLE SLICE IMAGE SCRIPT_FILE INLINE_CMD EXTRA_PODMAN_ARGS
# A job is `sh /farm/job.sh` in container farm-ROLE, in SLICE, started and
# killed by farmd. Its data dir ~/.local/share/farm/data/ROLE is /farm/data.
project_allowed() {  # project_allowed P: is P on this machine's allow-list?
  local list
  list=$(sed -nE 's/^projects\s*=\s*//p' "$CONF/farm.conf" | tr -d ' ')
  [[ -z $list || $list == any || ,$list, == *,$1,* ]]
}

install_job() {
  local role=$1 slice=$2 image=$3 script=$4 inline=$5 extra=$6 project=${7:-none}
  if ! project_allowed "$project"; then
    say "REFUSED: $role job is for project '$project', which this machine does not accept (projects = $(sed -nE 's/^projects\s*=\s*//p' "$CONF/farm.conf"))"
    return 1
  fi
  install_file "$CONF/$role.env" <<EOF
FARM_IMAGE=$image
FARM_EXTRA=$extra
EOF
  if [[ -n $script ]]; then install_file "$CONF/$role.sh" < "$script"
  elif [[ ! -f $CONF/$role.sh ]]; then
    printf '#!/bin/sh\n# farm %s job: replace with your job; it must tolerate SIGKILL.\n%s\n' "$role" "$inline" | install_file "$CONF/$role.sh"
  else record "$CONF/$role.sh"; fi
  mkdir -p "$SHARE/data/$role"
  install_file "$UNITS/farm-$role.service" <<EOF
[Unit]
Description=Farm $role container (started and killed by farmd)
[Service]
Slice=$slice
EnvironmentFile=%h/.config/farm/$role.env
ExecStart=/bin/sh -c 'exec podman run --rm --replace --name farm-$role --cgroups=split --init --network=host --stop-timeout=1 --log-driver=none --label farm.role=$role --label farm.project=$project \$FARM_EXTRA -v %h/.config/farm/$role.sh:/farm/job.sh:ro -v %h/.local/share/farm/data/$role:/farm/data \$FARM_IMAGE sh /farm/job.sh'
Delegate=yes
SuccessExitStatus=143 137
KillMode=mixed
TimeoutStopSec=5
EOF
}

say() { printf '%s\n' "$*"; }
die() { say "ERROR: $*"; exit 1; }

# ---- HTCondor execute node -------------------------------------------------
CONDOR_VERSION=25.0.15
CONDOR_URL=https://htcss-downloads.chtc.wisc.edu/tarball/25.0/$CONDOR_VERSION/release
CONDOR_HOST=${FARM_CONDOR_HOST:-farm.example.net}
TRUST_DOMAIN=${FARM_TRUST_DOMAIN:-$CONDOR_HOST}
UID_DOMAIN=${FARM_UID_DOMAIN:-$TRUST_DOMAIN}
TOKEN_FILE="$HOME/.condor/tokens.d/farm"
HTC_LOCAL="$STATE/condor"

# Print "PLATFORM SHA256" for this box (checksums from the release's sha256sum.txt).
condor_platform() {
  local id ver
  id=$(. "${FARM_OS_RELEASE:-/etc/os-release}"; echo "${ID:-}")
  ver=$(. "${FARM_OS_RELEASE:-/etc/os-release}"; echo "${VERSION_ID:-}")
  [[ $(uname -m) == x86_64 ]] || return 1
  case $id:$ver in
    ubuntu:24.*) echo "Ubuntu24 21631772f9e93bad7b3bf7644c0d48dc0fcf3848b30d394c9c7f84169b9434cb";;
    ubuntu:26.*) echo "Ubuntu26 93ecdc148a9f6ad99aeebabf6db2a97e9472a85ed4cfdc845595df6c01a0f89d";;
    rhel:9*|almalinux:9*|rocky:9*) echo "AlmaLinux9 96d5072fcd0f146a4f9cead28d37e8928c1cd833ac925ac578d8fae2b8c39c4c";;
    # Fedora has no tarball of its own; EL10 is the nearest. join runs condor_version to prove it works.
    fedora:*|rhel:10*|almalinux:10*|rocky:10*) echo "AlmaLinux10 6d2f0fb15cb448ce5dcf32cb1992ffda9e04c4bc01eb1fee6f032c644afc56ca";;
    *) return 1;;
  esac
}

# fetch_condor TARBALL SHA: verify, unpack to $SHARE/condor-VERSION, point $SHARE/condor at it.
fetch_condor() {
  local tarball=$1 sha=$2 platform dest="$SHARE/condor-$CONDOR_VERSION" tmp
  if [[ -z $tarball ]]; then
    read -r platform sha < <(condor_platform) || die "no HTCondor tarball known for this OS; pass --condor-tarball and --condor-sha256"
    tarball="$SHARE/dl/condor-$CONDOR_VERSION-x86_64_$platform-stripped.tar.gz"
  fi
  [[ -n $sha ]] || die "--condor-tarball needs --condor-sha256"
  if [[ ! -x $dest/sbin/condor_master ]]; then
    if [[ ! -f $tarball ]]; then
      mkdir -p "$(dirname "$tarball")"
      say "downloading HTCondor $CONDOR_VERSION"
      curl -fsSL -o "$tarball.part" "$CONDOR_URL/$(basename "$tarball")" || die "download failed"
      mv "$tarball.part" "$tarball"; record "$tarball"
    fi
    echo "$sha  $tarball" | sha256sum -c --status - || die "checksum mismatch: $tarball"
    [[ ! -e $dest ]] || die "$dest exists but is incomplete; remove it and re-run"
    tmp=$(mktemp -d "$SHARE/condor-unpack.XXXXXX")
    tar -xzf "$tarball" -C "$tmp" --strip-components=1
    mv "$tmp" "$dest"
  fi
  record "dir:$dest"
  "$dest/bin/condor_version" >/dev/null || die "condor_version does not run on this box (missing libraries?)"
  ln -sfn "$dest" "$SHARE/condor"; record "$SHARE/condor"
}

# install_htcondor BOX CPUS MEM_MB MEMHIGH MEMMAX TARBALL SHA
install_htcondor() {
  local box=$1 cpus=$2 mem=$3 memhigh=$4 memmax=$5 projects f
  projects=$(sed -nE 's/^projects\s*=\s*//p' "$CONF/farm.conf" | tr -d ' ')
  mkdir -p "$SHARE"
  fetch_condor "$6" "$7"
  for f in htc-start.sh htc-job-wrapper.sh farm-level-probe.sh; do
    install_file "$SHARE/$f" < "$SRC/htcondor/$f"; chmod +x "$SHARE/$f"
  done
  sed -e "s|@FARM_HOME@|$HOME|g" -e "s|@BOX@|$box|g" -e "s|@CPUS@|$cpus|g" \
      -e "s|@MEM_MB@|$mem|g" -e "s|@PROJECTS@|$projects|g" \
      -e "s|@CONDOR_HOST@|$CONDOR_HOST|g" -e "s|@TRUST_DOMAIN@|$TRUST_DOMAIN|g" \
      -e "s|@UID_DOMAIN@|$UID_DOMAIN|g" "$SRC/htcondor/execute.conf.in" |
    install_file "$CONF/condor.conf"
  mkdir -p "$HTC_LOCAL"/{log,spool,execute,lock,run}
  install_file "$UNITS/farm-htc.slice" <<EOF
[Unit]
Description=Farm: HTCondor execute node and its jobs (backfill)
[Slice]
CPUWeight=idle
MemoryHigh=$memhigh
MemoryMax=$memmax
MemorySwapMax=0
EOF
  install_file "$UNITS/farm-htc.service" <<'EOF'
[Unit]
Description=Farm: HTCondor execute node (user-level, outbound only)
[Service]
Slice=farm-htc.slice
Delegate=yes
Environment=CONDOR_CONFIG=%h/.config/farm/condor.conf
ExecStart=%h/.local/share/farm/htc-start.sh %h/.local/share/farm/condor/sbin/condor_master -f
Restart=on-failure
RestartSec=10
[Install]
WantedBy=default.target
EOF
}

# Start only, never restart: a restart would kill running jobs.
start_htc() {
  systemctl --user enable --now farm-htc.service
  say "farm-htc enabled and running (config changes need a restart by hand, with no job running)"
}
log_only_box() { grep -qE '^log_only\s*=\s*true' "$CONF/farm.conf" 2>/dev/null; }

# token: store the pool token read from stdin. It is never printed and never passed as an argument.
cmd_token() {
  local tok="" extra=""
  IFS= read -r tok || [[ -n $tok ]] || die "no token on stdin"
  IFS= read -r extra || true
  [[ -z $extra && $tok =~ ^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$ ]] || die "stdin is not a single token line; nothing written"
  (umask 077; mkdir -p "$(dirname "$TOKEN_FILE")"; printf '%s\n' "$tok" > "$TOKEN_FILE.new")
  mv "$TOKEN_FILE.new" "$TOKEN_FILE"; record "$TOKEN_FILE"
  say "token stored in $TOKEN_FILE (mode 600)"
  if [[ ! -f $UNITS/farm-htc.service ]]; then say "now run: farm-setup.sh join --htcondor ..."
  elif log_only_box; then say "log-only box: farm-htc not started"
  else start_htc; fi
}
step=0
human_step() { step=$((step+1)); printf '  %d. %s\n' "$step" "$*"; }
is_wsl() { grep -qi microsoft /proc/sys/kernel/osrelease 2>/dev/null; }

record() { mkdir -p "$STATE"; grep -qxF "$1" "$LEDGER" 2>/dev/null || echo "$1" >> "$LEDGER"; }

# install_file DEST: content from stdin; writes only when it changed.
install_file() {
  local dest=$1 tmp
  tmp=$(mktemp)
  cat > "$tmp"
  mkdir -p "$(dirname "$dest")"
  if [[ -f $dest ]] && cmp -s "$tmp" "$dest"; then rm -f "$tmp"; else mv "$tmp" "$dest"; say "wrote $dest"; fi
  record "$dest"
}

cmd_join() {
  local image="docker.io/library/debian:bookworm-slim" wcmd="" wscript="" timage="docker.io/library/debian:bookworm-slim" tscript="" start=1 projects="" wproject=none tproject=none
  while [[ $# -gt 0 ]]; do
    case $1 in
      --worker-image) image=$2; shift 2;;
      --worker-cmd) wcmd=$2; shift 2;;
      --worker-script) wscript=$(realpath "$2"); shift 2;;
      --trainer-image) timage=$2; shift 2;;
      --trainer-script) tscript=$(realpath "$2"); shift 2;;
      --projects) projects=$2; shift 2;;
      --worker-project) wproject=$2; shift 2;;
      --worker-extra) wextra=$2; shift 2;;
      --trainer-project) tproject=$2; shift 2;;
      --no-start) start=0; shift;;
      --htcondor) htc=1; shift;;
      --box) box=$2; shift 2;;
      --cpus) cpus=$2; shift 2;;
      --mem-mb) memmb=$2; shift 2;;
      --condor-tarball) tarball=$(realpath "$2"); shift 2;;
      --condor-sha256) sha=$2; shift 2;;
      --memory-max) memmax=$2; shift 2;;
      --log-only) logonly=true; shift;;
      --busy-cmd) busycmd=$2; shift 2;;
      *) say "unknown option $1"; exit 2;;
    esac
  done
  # Hard memory ceiling for ALL farm work, swap disallowed (Fable verdict S0-1):
  # default 25% of RAM, because our own agents are the biggest local user.
  [[ -n ${memmax:-} ]] || memmax="$(( $(awk '/MemTotal/{print $2}' /proc/meminfo) / 4 / 1024 ))M"
  local worker=1  # an HTCondor box gets its jobs from the pool: no standing worker unless one is given
  if [[ -n ${htc:-} && -z $wcmd$wscript ]]; then worker=0; fi
  [[ -n $wcmd ]] || wcmd='for i in $(seq "$(nproc)"); do (while :; do :; done) & done; wait'

  if [[ -n ${htc:-} ]]; then  # validate before anything is changed
    local plist=${projects:-$(sed -nE 's/^projects\s*=\s*//p' "$CONF/farm.conf" 2>/dev/null | tr -d ' ')}
    [[ -n $plist && $plist != any && $plist =~ ^[A-Za-z0-9_,-]+$ ]] || die "--htcondor needs an explicit --projects list (not 'any')"
    box=${box:-$(uname -n | cut -d. -f1)}; box=${box,,}
    cpus=${cpus:-$(( ($(nproc) + 1) / 2 ))}
    memmb=${memmb:-$(( $(awk '/MemTotal/{print $2}' /proc/meminfo) / 4 / 1024 ))}
    [[ $box =~ ^[a-z0-9-]+$ && $cpus =~ ^[1-9][0-9]*$ && $memmb =~ ^[1-9][0-9]*$ ]] || die "bad --box, --cpus or --mem-mb"
  fi
  command -v cargo >/dev/null || { say "ERROR: cargo not found (install Rust: https://rustup.rs)"; exit 1; }
  command -v podman >/dev/null || { say "ERROR: podman not found (apt/dnf install podman)"; exit 1; }
  say "== building governor"
  (cd "$SRC" && CARGO_TARGET_DIR="$SRC/target" cargo build --release -q)
  install -Dm755 "$SRC/target/release/farm" "$BIN/farm.new" && mv "$BIN/farm.new" "$BIN/farm"; record "$BIN/farm"
  install_file "$SHARE/farm-setup.sh" < "$SRC/setup/farm-setup.sh"; chmod +x "$SHARE/farm-setup.sh"
  install_file "$SHARE/farm-helper.ps1" < "$SRC/windows/farm-helper.ps1"

  if [[ ! -f $CONF/farm.conf ]]; then
    install_file "$CONF/farm.conf" <<EOF
# farm governor config (key = value). See farm config for effective values.
listen = 127.0.0.1:47811
idle_threshold_s = 300
helper_stale_s = 10
desktop_cpu_pct = 50
gaming_cpu_pct = 10
restore_after_s = 30
ci_slice = farm-ci.slice
ci_idle_procs = 3
selfplay_units = farm-worker.service
train_units =
projects = any
EOF
  else record "$CONF/farm.conf"; fi

  say "== installing systemd user units"
  install_file "$UNITS/farm.slice" <<'EOF'
[Unit]
Description=Farm: all borrowed-machine work (capped by farmd)
[Slice]
CPUAccounting=yes
MemoryAccounting=yes
CPUWeight=50
MemorySwapMax=0
EOF
  install_file "$UNITS/farm-ci.slice" <<'EOF'
[Unit]
Description=Farm: CI runner containers (above training and self-play)
[Slice]
CPUWeight=1000
EOF
  install_file "$UNITS/farm-train.slice" <<'EOF'
[Unit]
Description=Farm: GPU training jobs
[Slice]
CPUWeight=100
MemoryHigh=@MEMHIGH@
MemoryMax=@MEMMAX@
MemorySwapMax=0
EOF
  install_file "$UNITS/farm-selfplay.slice" <<'EOF'
[Unit]
Description=Farm: backfill (self-play); yields to everything
[Slice]
CPUWeight=idle
MemoryHigh=@MEMHIGH@
MemoryMax=@MEMMAX@
MemorySwapMax=0
EOF
  # Hard ceilings sit on the BACKFILL slices, not on farm.slice: CI runners live
  # in farm-ci.slice under farm.slice, and an OOM kill must never pick a CI job.
  # Each runner container carries its own swapless --memory cap.
  # Throttle before killing (owner, December 7, 2026): memory.high at 80% of the ceiling makes
  # the kernel reclaim and slow the job down well before the hard ceiling's OOM kill.
  local memhigh
  case $memmax in
    *[0-9]M) memhigh="$(( ${memmax%M} * 8 / 10 ))M";;
    *[0-9]G) memhigh="$(( ${memmax%G} * 1024 * 8 / 10 ))M";;
    *) memhigh=$memmax;;   # unknown unit: no throttle margin, ceiling only
  esac
  sed -i -e "s/@MEMMAX@/$memmax/" -e "s/@MEMHIGH@/$memhigh/" "$UNITS/farm-selfplay.slice" "$UNITS/farm-train.slice"
  install_file "$UNITS/farmd.service" <<'EOF'
[Unit]
Description=Farm governor (local use first, CI second, backfill last)
[Service]
ExecStart=%h/.local/bin/farm daemon
Restart=always
RestartSec=2
[Install]
WantedBy=default.target
EOF
  [[ -n $projects ]] && set_conf projects "$projects"
  [[ -n ${logonly:-} ]] && set_conf log_only true
  [[ -n ${busycmd:-} ]] && set_conf busy_cmd "$busycmd"
  say "projects accepted on this machine: $(sed -nE 's/^projects\s*=\s*//p' "$CONF/farm.conf")"
  # No worker unit at all: farmd must not try to start one.
  if [[ $worker == 0 && ! -f $UNITS/farm-worker.service ]]; then set_conf selfplay_units ""; fi
  [[ $worker == 0 ]] || install_job worker farm-selfplay.slice "$image" "$wscript" "$wcmd" "${wextra:-}" "$wproject"
  if [[ -n $tscript ]]; then
    install_job trainer farm-train.slice "$timage" "$tscript" "" "$(gpu_args)" "$tproject"
    set_conf train_units farm-trainer.service
  fi
  if [[ -n ${htc:-} ]]; then install_htcondor "$box" "$cpus" "$memmb" "$memhigh" "$memmax" "${tarball:-}" "${sha:-}"; fi
  systemctl --user daemon-reload
  systemctl --user start farm.slice farm-ci.slice farm-train.slice farm-selfplay.slice
  if [[ $start == 1 ]]; then systemctl --user enable --now farmd.service; fi
  if [[ -n ${htc:-} ]]; then
    # A log-only box must not take jobs: farmd logs decisions there but applies no limits.
    if log_only_box; then say "log-only box: farm-htc installed, not started"
    elif [[ ! -s $TOKEN_FILE ]]; then
      say "NEXT: this box needs a pool token. An admin runs, from a machine with root SSH to the server:"
      say "  ssh root@$CONDOR_HOST condor_token_create -identity farm-$box@$TRUST_DOMAIN \\"
      say "      -authz ADVERTISE_STARTD -authz ADVERTISE_MASTER -authz READ -lifetime 2592000 |"
      say "    ssh <user>@<this box> '.local/share/farm/farm-setup.sh token'"
    elif [[ $start == 1 ]]; then start_htc; fi
  fi
  if command -v loginctl >/dev/null && [[ $(loginctl show-user "${USER:-$(id -un)}" -p Linger --value 2>/dev/null) != yes ]]; then
    say "NOTE: lingering is off; the farm stops when you log out. Ask an admin: sudo loginctl enable-linger ${USER:-$(id -un)}"
  fi
  if is_wsl; then print_windows_steps; fi
  say "== joined. Check with: farm doctor"
}

print_windows_steps() {
  local share_win
  share_win=$(wslpath -w "$SHARE/farm-helper.ps1" 2>/dev/null || echo "$SHARE/farm-helper.ps1")
  say ""
  say "== WSL2 guest: steps for the person at the Windows desktop (an agent inside WSL cannot do these)"
  step=0
  human_step "Run the session helper (no admin needed). In PowerShell, as the logged-in user:"
  say "       powershell -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"$share_win\""
  human_step "Start it at logon: run the same file once with -Install (adds a Startup shortcut; -Uninstall removes it)."
  human_step "Check %UserProfile%\\.wslconfig: memory= is the most the farm may hold WHILE you game, and vmIdleTimeout=-1 keeps the VM up."
  human_step "Tray icon 'Farm': click 'I'm gaming' to hold all farm work off by hand."
  say "   Until the helper reports, farmd assumes a person is present and caps the farm (fail-safe)."
}

check() { if eval "$2" >/dev/null 2>&1; then say "  ok   $1"; else say "  FAIL $1${3:+ -> $3}"; fails=$((fails+1)); fi; }

cmd_doctor() {
  fails=0
  local base
  base=/sys/fs/cgroup/user.slice/user-$(id -u).slice/user@$(id -u).service  # fixed path: an ssh shell sits in a session scope, not under the user manager
  say "farm doctor ($(is_wsl && echo WSL2 guest || echo native Linux))"
  check "cgroup v2" '[[ $(stat -fc %T /sys/fs/cgroup) == cgroup2fs ]]'
  check "user manager delegates cpu+memory" "grep -qw cpu $base/cgroup.controllers && grep -qw memory $base/cgroup.controllers" "systemd Delegate= for user@.service"
  check "podman" 'command -v podman'
  check "governor installed" "[[ -x $BIN/farm ]]" "farm-setup.sh join"
  for u in "${UNIT_NAMES[@]}"; do
    if [[ $u == farm-worker.service && -f $CONF/condor.conf && ! -f $UNITS/$u ]]; then continue; fi
    check "unit $u" "[[ -f $UNITS/$u ]]" "farm-setup.sh join"
  done
  check "farmd running" 'systemctl --user is-active farmd.service' "systemctl --user start farmd"
  check "farm.slice cgroup exists" "[[ -d $base/farm.slice ]]"
  for sl in farm-selfplay farm-train; do
    check "$sl memory ceiling set, swap 0" "[[ \$(cat $base/farm.slice/$sl.slice/memory.max) != max && \$(cat $base/farm.slice/$sl.slice/memory.swap.max) == 0 ]]" "re-run farm join"
  done
  check "farmd not in helper_lost" "! $BIN/farm status | grep -q helper_lost" "start farm-helper.ps1 on Windows"
  check "CI runners found in farm-ci.slice" "ls -d $base/farm.slice/farm-ci.slice/*/ | grep -q ." "(optional) re-create runner containers with --cgroup-parent=farm-ci.slice; without it CI is not seen"
  check "farm-selfplay is cpu.idle" "[[ \$(cat $base/farm.slice/farm-selfplay.slice/cpu.idle) == 1 ]]"
  check "farmd answers" "$BIN/farm status"
  check "lingering on (farm survives logout)" '[[ $(loginctl show-user "${USER:-$(id -un)}" -p Linger --value) == yes ]]' "sudo loginctl enable-linger ${USER:-$(id -un)}"
  if is_wsl; then
    check "host helper reporting (fresh)" "$BIN/farm status | grep -qE 'helper_age_s=[0-9]\.'" "run farm-helper.ps1 on Windows (see farm-setup.sh join output)"
  fi
  if [[ -f $CONF/condor.conf ]]; then doctor_htcondor "$base"; fi
  [[ -x $BIN/farm ]] && { say "status: $($BIN/farm status 2>&1)"; }
  say "$fails problem(s)"
  [[ $fails == 0 ]]
}

doctor_htcondor() {
  local base=${FARM_CGROUP_BASE:-$1} box svc
  box=$(sed -nE 's/^FarmBox = "(.*)"/\1/p' "$CONF/condor.conf")
  svc=$base/farm.slice/farm-htc.slice/farm-htc.service
  check "HTCondor runs" "$SHARE/condor/bin/condor_version" "farm-setup.sh join --htcondor"
  check "unit farm-htc.service" "[[ -f $UNITS/farm-htc.service ]]" "farm-setup.sh join --htcondor"
  check "farm-htc running" 'systemctl --user is-active farm-htc.service' "systemctl --user start farm-htc"
  check "pool token present, mode 600" "[[ -s $TOKEN_FILE && \$(stat -c %a $TOKEN_FILE) == 600 ]]" "farm-setup.sh token"
  check "cgroups daemons/ and jobs/ exist" "[[ -d $svc/daemons && -d $svc/jobs ]]" "restart farm-htc; jobs cannot start without them"
  check "slot for $box advertised to the pool" "CONDOR_CONFIG=$CONF/condor.conf timeout 20 $SHARE/condor/bin/condor_status -constraint 'FarmBox == \"$box\"' -af Name | grep -q ." "token expired? see $HTC_LOCAL/log/StartLog"
}

# ci_slice_procs: print the number of processes anywhere under farm-ci.slice, or
# "unknown" when that cannot be determined. The cgroup path comes from systemd
# (FARM_CGROUP_ROOT overrides /sys/fs/cgroup for tests).
ci_slice_procs() {
  local cg root=${FARM_CGROUP_ROOT:-/sys/fs/cgroup}
  cg=$(systemctl --user show farm-ci.slice -p ControlGroup --value 2>/dev/null) || { echo unknown; return; }
  if [[ -z $cg ]]; then  # slice not loaded: fall back to the standard user-manager path
    cg=/user.slice/user-$(id -u).slice/user@$(id -u).service/farm.slice/farm-ci.slice
  fi
  [[ -d $root$cg ]] || { echo 0; return; }  # no such cgroup: nothing can live in it
  local files
  files=$(find "$root$cg" -name cgroup.procs 2>/dev/null) || { echo unknown; return; }
  [[ -n $files ]] || { echo unknown; return; }
  # shellcheck disable=SC2086
  cat $files 2>/dev/null | wc -l
}

cmd_leave() {
  say "== leaving the farm"
  # FIRST, before touching anything: never stop a slice that still holds CI runners,
  # because stopping it kills them. Refuse (fail closed) while farm-ci.slice holds any
  # process or cannot be inspected. Move the runners out first (re-create them without
  # --cgroup-parent=farm-ci.slice), then run leave again.
  local n; n=$(ci_slice_procs)
  if [[ $n != 0 ]]; then
    say "REFUSED: farm-ci.slice holds $n process(es) (CI runners?). Nothing was changed."
    say "  Re-create each runner outside the slice first (see the runner rollback notes), then run leave again."
    exit 1
  fi
  # Same for HTCondor jobs: stopping farm-htc would kill them. Wait for them to finish
  # (`farm gaming on` stops new ones), then run leave again.
  local jobs=${FARM_CGROUP_ROOT:-/sys/fs/cgroup}/user.slice/user-$(id -u).slice/user@$(id -u).service/farm.slice/farm-htc.slice/farm-htc.service/jobs
  if [[ -d $jobs ]] && [[ $(find "$jobs" -name cgroup.procs -exec cat {} + | wc -l) != 0 ]]; then
    say "REFUSED: HTCondor jobs are still running on this box. Nothing was changed."
    exit 1
  fi
  systemctl --user disable --now farmd.service 2>/dev/null || true
  systemctl --user disable --now farm-htc.service 2>/dev/null || true
  systemctl --user stop farm-worker.service farm-trainer.service 2>/dev/null || true
  podman rm -f --ignore farm-worker farm-trainer >/dev/null 2>&1 || true
  # Re-check: a runner could have been started into the slice meanwhile.
  n=$(ci_slice_procs)
  if [[ $n != 0 ]]; then
    say "REFUSED: farm-ci.slice now holds $n process(es); farmd and the workers are stopped, slices left running."
    exit 1
  fi
  systemctl --user stop farm-htc.slice farm-selfplay.slice farm-train.slice farm-ci.slice farm.slice 2>/dev/null || true
  if [[ -f $LEDGER ]]; then
    while IFS= read -r f; do
      case $f in
        *..*) say "not removing suspicious ledger entry $f";;
        dir:"$SHARE"/condor-*) if [[ -d ${f#dir:} ]]; then rm -rf -- "${f#dir:}"; say "removed ${f#dir:}"; fi;;
        dir:*) say "not removing unexpected directory entry ${f#dir:}";;
        *) if [[ -n $f && ( -e $f || -L $f ) ]]; then rm -f -- "$f"; say "removed $f"; fi;;
      esac
    done < "$LEDGER"
    rm -f -- "$LEDGER"
  fi
  systemctl --user daemon-reload
  if is_wsl; then
    say "Windows side: run farm-helper.ps1 -Uninstall (or delete the 'Farm helper' Startup shortcut) and close the tray icon."
  fi
  say "== left. Decision logs kept in $STATE (delete by hand if unwanted)."
}

case ${1:-} in
  join) shift; cmd_join "$@";;
  token) cmd_token;;
  doctor) cmd_doctor;;
  leave) cmd_leave;;
  *) say "usage: $0 join|token|doctor|leave"; exit 2;;
esac
