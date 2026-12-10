#!/bin/bash
# test-join-htc.sh: `join --htcondor`, `token`, `doctor` and `leave` against stub
# systemctl/podman/cargo/loginctl and a fake HTCondor tarball in a temporary HOME.
# Touches nothing real and downloads nothing.
set -u
SRC=$(cd "$(dirname "$0")/.." && pwd)
pass=0; fail=0
check() { if eval "$2"; then pass=$((pass+1)); echo "ok   $1"; else fail=$((fail+1)); echo "FAIL $1"; fi; }
t=$(mktemp -d) || exit 1
trap 'rm -rf -- "${t:?}"' EXIT
export HOME=$t/home XDG_CONFIG_HOME=$t/home/.config XDG_STATE_HOME=$t/home/.state
export FARM_CGROUP_ROOT=$t/cg CALLS=$t/calls; : > "$CALLS"
mkdir -p "$HOME" "$t/bin" "$t/src" "$t/pkg/condor/bin" "$t/pkg/condor/sbin"
cp -r "$SRC/prototype/setup" "$SRC/prototype/windows" "$t/src/"
mkdir -p "$t/src/htcondor"
cp -r "$SRC/htcondor/"* "$SRC/prototype/htcondor/"* "$t/src/htcondor/"
stub() { printf '#!/bin/bash\necho "%s $*" >> "$CALLS"\n%s\n' "$1" "${2:-exit 0}" > "$t/bin/$1"; chmod +x "$t/bin/$1"; }
stub systemctl; stub podman; stub loginctl 'echo yes'
stub cargo 'mkdir -p "$CARGO_TARGET_DIR/release"; echo "#!/bin/sh" > "$CARGO_TARGET_DIR/release/farm"'
export PATH=$t/bin:$PATH
for f in bin/condor_version sbin/condor_master; do printf '#!/bin/sh\nexit 0\n' > "$t/pkg/condor/$f"; chmod +x "$t/pkg/condor/$f"; done
printf '#!/bin/sh\necho slot1@testbox\n' > "$t/pkg/condor/bin/condor_status"; chmod +x "$t/pkg/condor/bin/condor_status"
tar -czf "$t/condor.tar.gz" -C "$t/pkg" condor
sha=$(sha256sum "$t/condor.tar.gz" | cut -d' ' -f1)
S=$t/src/setup/farm-setup.sh
SHARE=$HOME/.local/share/farm CONF=$XDG_CONFIG_HOME/farm UNITS=$XDG_CONFIG_HOME/systemd/user
LEDGER=$XDG_STATE_HOME/farm/installed.txt
join() { out=$(bash "$S" join --htcondor --box testbox --cpus 2 --mem-mb 1000 --condor-tarball "$t/condor.tar.gz" "$@" 2>&1); rc=$?; }

join --condor-sha256 "$sha"
check "no project list: refused before any change"  '[[ $rc != 0 && ! -e $SHARE ]]'
join --projects proj-a --condor-sha256 0000
check "bad checksum: refused, nothing unpacked"     '[[ $rc != 0 && ! -e $SHARE/condor ]]'
: > "$CALLS"
join --projects proj-a --condor-sha256 "$sha"
check "join succeeds"                               '[[ $rc == 0 ]]'
check "config rendered, no placeholders"            'grep -q "FarmProjects = \"proj-a\"" "$CONF/condor.conf" && ! grep -v "^#" "$CONF/condor.conf" | grep -qE "@[A-Z_]+@"'
check "kills stay off (PREEMPT = False)"            'grep -qx "PREEMPT = False" "$CONF/condor.conf"'
check "HTCondor-only box: no standing worker"       '[[ ! -e $UNITS/farm-worker.service ]] && grep -qE "^selfplay_units = *$" "$CONF/farm.conf"'
check "wrappers and probe executable"               '[[ -x $SHARE/htc-start.sh && -x $SHARE/htc-job-wrapper.sh && -x $SHARE/farm-level-probe.sh ]]'
check "htc units in ledger"                         'grep -qx "$UNITS/farm-htc.service" "$LEDGER" && grep -qx "$UNITS/farm-htc.slice" "$LEDGER"'
check "no token: farm-htc not started"              '! grep -q "enable --now farm-htc" "$CALLS"'
check "no token: prints the admin command"          'grep -q "condor_token_create -identity farm-testbox@" <<<"$out"'
join --projects proj-a --condor-sha256 "$sha"
check "second join succeeds (idempotent)"           '[[ $rc == 0 ]]'
check "join never restarts or stops farm-htc"       '! grep -qE "(restart|stop).*farm-htc" "$CALLS"'

out=$(echo 'not a token' | bash "$S" token 2>&1); rc=$?
check "junk token refused, nothing written"         '[[ $rc != 0 && ! -e $HOME/.condor/tokens.d/farm ]]'
: > "$CALLS"
out=$(echo 'aaa.bbb.SECRETsig' | bash "$S" token 2>&1); rc=$?
check "token stored, mode 600"                      '[[ $rc == 0 && $(stat -c %a "$HOME/.condor/tokens.d/farm") == 600 ]]'
check "token never printed or passed to a command"  '! grep -q SECRET <<<"$out" && ! grep -q SECRET "$CALLS"'
check "token starts farm-htc"                       'grep -q "enable --now farm-htc" "$CALLS"'

svc=$t/cgb/farm.slice/farm-htc.slice/farm-htc.service
out=$(FARM_CGROUP_BASE=$t/cgb bash "$S" doctor 2>&1)
check "doctor: missing jobs/ fails"                 'grep -q "FAIL cgroups daemons/ and jobs/" <<<"$out"'
mkdir -p "$svc/daemons" "$svc/jobs"
out=$(FARM_CGROUP_BASE=$t/cgb bash "$S" doctor 2>&1)
check "doctor: cgroups and advertised slot ok"      'grep -q "ok   cgroups daemons" <<<"$out" && grep -q "ok   slot for testbox" <<<"$out"'

jobs=$t/cg/user.slice/user-$(id -u).slice/user@$(id -u).service/farm.slice/farm-htc.slice/farm-htc.service/jobs
mkdir -p "$jobs"; echo 42 > "$jobs/cgroup.procs"; : > "$CALLS"
out=$(bash "$S" leave 2>&1); rc=$?
check "leave refuses while a job runs"              '[[ $rc != 0 ]] && ! grep -qE "stop|disable" "$CALLS"'
: > "$jobs/cgroup.procs"
out=$(bash "$S" leave 2>&1); rc=$?
check "leave removes software, units, token"        '[[ $rc == 0 && ! -e $SHARE/condor-25.0.15 && ! -L $SHARE/condor && ! -e $UNITS/farm-htc.service && ! -e $HOME/.condor/tokens.d/farm ]]'

: > "$CALLS"
join --projects proj-a --condor-sha256 "$sha" --log-only
check "log-only: farm-htc installed, not started"   '[[ $rc == 0 && -f $UNITS/farm-htc.service ]] && ! grep -q "enable --now farm-htc" "$CALLS"'
echo "$pass passed, $fail failed"; (( fail == 0 ))
