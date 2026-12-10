#!/bin/bash
# Test 1 with a REAL CI job: wait (up to $1 s) for a runner under farm-ci.slice to hold more
# than 3 processes, then report three times (measurement harness only; polls cgroup files at
# 20 ms, never /proc crawling; reads /proc/<pid>/stat only for the job's own new processes):
#   job_start  = earliest start time of the processes beyond the idle 3 (kernel starttime)
#   governor   = farmd decision-log ts of the first line with ci != null
#   cleared    = self-play cgroup.events says populated 0
set -u
LIMIT=${1:-14400}; LOG=${FARM_LOG:-$HOME/.local/state/farm/decisions.jsonl}
B=/sys/fs/cgroup/user.slice/user-$(id -u).slice/user@$(id -u).service/farm.slice
SP=$B/farm-selfplay.slice; CI=$B/farm-ci.slice
hz=$(getconf CLK_TCK); btime=$(awk '/^btime/{print $2}' /proc/stat)
idle_pids=$(cat "$CI"/*/container/cgroup.procs "$CI"/*/cgroup.procs 2>/dev/null | sort -n)
lines0=$(wc -l < "$LOG"); end=$((SECONDS + LIMIT)); cleared=""
while (( SECONDS < end )); do
  if (( $(cat "$CI"/*/container/cgroup.procs "$CI"/*/cgroup.procs 2>/dev/null | wc -l) > 3 )); then
    now=$(cat "$CI"/*/container/cgroup.procs "$CI"/*/cgroup.procs 2>/dev/null | sort -n)
    grep -q 'populated 0' "$SP/cgroup.events" && cleared=$(date +%s.%N)
    while [[ -z $cleared ]]; do grep -q 'populated 0' "$SP/cgroup.events" && cleared=$(date +%s.%N); sleep 0.02; done
    sleep 2
    first=""
    for p in $(comm -13 <(echo "$idle_pids") <(echo "$now")); do
      st=$(awk '{print $22}' /proc/$p/stat 2>/dev/null) || continue
      [[ -n $st ]] || continue
      t=$(echo "$btime + $st / $hz" | bc -l); [[ -z $first ]] || (( $(echo "$t < $first" | bc) )) && first=$t
    done
    gov=$(tail -n +$((lines0 + 1)) "$LOG" | grep -m1 '"ci":"' | grep -o '"ts":[0-9.]*' | cut -d: -f2)
    echo "job_start=$first governor_logged=$gov selfplay_cleared=$cleared"
    echo "governor_reaction_s=$(echo "$gov - $first" | bc -l)  end_to_end_s=$(echo "$cleared - $first" | bc -l)"
    tail -n +$((lines0 + 1)) "$LOG" | grep -m2 '"ci":"' | cut -c1-400
    exit 0
  fi
  sleep 0.1   # job start comes from the kernel start time, so this poll only delays the report
done
echo "no CI job within $LIMIT s"; exit 1
