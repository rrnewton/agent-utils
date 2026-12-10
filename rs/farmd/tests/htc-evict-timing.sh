#!/bin/bash
# S1-4 timing harness: HTCondor's own eviction time (farm decision -> job cgroup empty) and the
# restart time after backfill is allowed again. Temporarily points the slot's probe at a fake
# decision log and raises farmd's backstop grace so farmd stays out of the way; a trap restores both.
# Needs one queued farm job (max_retries) for this box. Usage: htc-evict-timing.sh TRIALS
set -u
N=${1:-3}; C=~/.config/farm/condor.conf; F=~/.config/farm/farm.conf
FAKE=$(mktemp); echo '{"level":"idle","selfplay_allowed":false}' > "$FAKE"
restore() { sed -i '/^STARTD_CRON_FARMLEVEL_ENV = /d' "$C"; sed -i '/^htc_grace_s = 600$/d' "$F"
            systemctl --user restart farmd farm-htc.service; echo "restored test settings"; }
trap restore EXIT
echo "STARTD_CRON_FARMLEVEL_ENV = \"FARM_LOG=$FAKE\"" >> "$C"; echo "htc_grace_s = 600" >> "$F"
systemctl --user restart farmd farm-htc.service; sleep 15
J=/sys/fs/cgroup$(systemctl --user show farm-htc.service -p ControlGroup --value)/jobs
for t in $(seq 1 "$N"); do
  t0=$(date +%s.%N); echo '{"level":"idle","selfplay_allowed":true}' >> "$FAKE"
  for i in $(seq 1 1200); do grep -q 'populated 1' "$J/cgroup.events" && break; sleep 0.1; done
  ts=$(date +%s.%N)
  grep -q 'populated 1' "$J/cgroup.events" || { printf 'trial %d: NO START within 120 s\n' "$t"; echo '{"level":"gaming","selfplay_allowed":false}' >> "$FAKE"; sleep 3; continue; }
  sleep 3
  t1=$(date +%s.%N); echo '{"level":"gaming","selfplay_allowed":false}' >> "$FAKE"
  while grep -q 'populated 1' "$J/cgroup.events"; do sleep 0.02; done; t2=$(date +%s.%N)
  printf 'trial %d: start_after_allowed_s=%.2f evict_s=%.2f\n' "$t" "$(echo "$ts-$t0"|bc -l)" "$(echo "$t2-$t1"|bc -l)"
  sleep 2
done
