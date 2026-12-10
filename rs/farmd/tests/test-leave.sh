#!/bin/bash
# test-leave.sh: `farm-setup.sh leave` must never stop farm-ci.slice (killing CI runners).
# Runs against stub systemctl/podman and a fake cgroup tree; touches nothing real.
# Usage: tests/test-leave.sh [path/to/farm-setup.sh]
set -u
SETUP=${1:-$(cd "$(dirname "$0")/.." && pwd)/prototype/setup/farm-setup.sh}
pass=0; fail=0
check() { if eval "$2"; then pass=$((pass+1)); echo "ok   $1"; else fail=$((fail+1)); echo "FAIL $1"; fi; }

# run_leave CASE: builds a fresh sandbox for CASE, runs leave, sets $rc, $calls and $out.
run_leave() {
  local t; t=$(mktemp -d)
  export HOME=$t/home XDG_CONFIG_HOME=$t/home/.config XDG_STATE_HOME=$t/home/.state
  mkdir -p "$HOME" "$t/bin"; export FARM_CGROUP_ROOT=$t/cg CALLS=$t/calls; : > "$CALLS"
  local cg=/user.slice/user-$(id -u).slice/user@$(id -u).service/farm.slice/farm-ci.slice
  local show_cmd="echo $cg"
  case $1 in
    runner)   mkdir -p "$t/cg$cg/libpod-x.scope/container"; : > "$t/cg$cg/cgroup.procs"
              : > "$t/cg$cg/libpod-x.scope/cgroup.procs"
              printf '11\n12\n13\n' > "$t/cg$cg/libpod-x.scope/container/cgroup.procs";;
    empty)    mkdir -p "$t/cg$cg/libpod-x.scope"; : > "$t/cg$cg/cgroup.procs"
              : > "$t/cg$cg/libpod-x.scope/cgroup.procs";;
    noslice)  ;;
    showfail) mkdir -p "$t/cg$cg"; printf '5\n' > "$t/cg$cg/cgroup.procs"; show_cmd="exit 1";;
    noprocs)  mkdir -p "$t/cg$cg";;   # directory exists but holds no cgroup files: uninspectable
  esac
  cat > "$t/bin/systemctl" <<S
#!/bin/bash
echo "systemctl \$*" >> "\$CALLS"
if [[ \$* == *"show farm-ci.slice"* ]]; then $show_cmd; fi
exit 0
S
  printf '#!/bin/bash\necho "podman $*" >> "$CALLS"\n' > "$t/bin/podman"
  chmod +x "$t/bin/systemctl" "$t/bin/podman"
  PATH=$t/bin:$PATH bash "$SETUP" leave > "$t/out" 2>&1; rc=$?
  calls=$(grep -v ' show ' "$CALLS"); out=$(cat "$t/out")
  rm -rf -- "${t:?}"
}

run_leave runner
check "runner in slice: leave refuses"              '[[ $rc != 0 ]]'
check "runner in slice: no unit stopped/disabled"   '! grep -q "stop\|disable" <<<"$calls"'
check "runner in slice: farm containers untouched"  '! grep -q podman <<<"$calls"'
check "runner in slice: says REFUSED"               'grep -q REFUSED <<<"$out"'
run_leave showfail
check "systemd show fails, procs present: refuses"  '[[ $rc != 0 ]] && ! grep -q "stop" <<<"$calls"'
run_leave noprocs
check "uninspectable cgroup: refuses (fail closed)" '[[ $rc != 0 ]] && ! grep -q "stop" <<<"$calls"'
run_leave empty
check "empty slice: leave succeeds"                 '[[ $rc == 0 ]]'
check "empty slice: slices are stopped"             'grep -q "stop farm-htc.slice farm-selfplay.slice farm-train.slice farm-ci.slice farm.slice" <<<"$calls"'
run_leave noslice
check "no slice at all: leave succeeds"             '[[ $rc == 0 ]]'
echo "$pass passed, $fail failed"; (( fail == 0 ))
