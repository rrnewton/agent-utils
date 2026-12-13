#!/usr/bin/env bash
# Local demo: one server, two workers,
# eight synthetic jobs, collect every output. Loopback only, no root.
# Fresh work directory every run (a reused one holds the demo token IDs):
#   rs/farmd/install.sh
#   ~/.local/share/farmd/demo.sh ~/.local/bin/farmd "$(mktemp -d)"
set -euo pipefail
BIN=${1:?usage: demo.sh FARMD_BINARY WORK_DIR}
D=${2:?usage: demo.sh FARMD_BINARY WORK_DIR}
mkdir -p "$D"
pids=()
cleanup() { kill "${pids[@]}" 2>/dev/null || true; }
trap cleanup EXIT

for spec in "me submitter" "w1 worker" "w2 worker"; do
  set -- $spec
  (umask 077; "$BIN" token mint --state "$D/state" --id "$1" --role "$2" >"$D/$1.token")
done
KEY=$("$BIN" identity --state "$D/state")
cat >"$D/work.sh" <<'SH'
#!/bin/sh
echo "log-$1-$3"
sleep 1
printf 'worker=%s job=%s\n' "$1" "$3" >"$2/out.txt"
SH
"$BIN" serve --state "$D/state" --listen 127.0.0.1:0 --lease-ms 5000 >"$D/server.out" 2>"$D/server.err" &
pids+=($!)
until [ -s "$D/server.out" ]; do sleep 0.05; done
ADDR=$(sed -n 's/.*"listening":"\([^"]*\)".*/\1/p' "$D/server.out")
echo "server $ADDR state $D/state"
for w in w1 w2; do
  cat >"$D/$w.json" <<JSON
{"state_dir":"$D/$w-state","slots":2,"cpus":8,"memory_bytes":8000000000,
 "disk_bytes":20000000000,"labels":["linux"],"veto_file":"$D/$w.veto",
 "poll_ms":50,"renew_ms":250,
 "profiles":{"check":{"argv":["/bin/sh","$D/work.sh","$w","{work}","{job_id}"],
                      "classes":["ci","batch","backfill"]}}}
JSON
  "$BIN" worker --config "$D/$w.json" --server "$ADDR" --server-key "$KEY" --token-file "$D/$w.token" 2>"$D/$w.err" &
  pids+=($!)
done
# Wait until both workers have registered (a condition, not a sleep).
until [ "$("$BIN" queue --explain --server "$ADDR" --server-key "$KEY" --token-file "$D/me.token" | grep -c '"last_seen_ms"')" = 2 ]; do sleep 0.05; done

start=$(date +%s%3N)
ids=()
for i in 1 2 3 4 5 6 7 8; do
  out=$("$BIN" submit --server "$ADDR" --server-key "$KEY" --token-file "$D/me.token" \
    --idempotency-key "demo-$i" --profile check --class ci --output out.txt)
  ids+=("$(printf '%s' "$out" | sed -n 's/.*"id": *"\([^"]*\)".*/\1/p' | head -1)")
done
for id in "${ids[@]}"; do
  "$BIN" wait --job "$id" --server "$ADDR" --server-key "$KEY" --token-file "$D/me.token" >/dev/null
  "$BIN" collect --job "$id" --out "$D/collected/$id" --server "$ADDR" --server-key "$KEY" --token-file "$D/me.token" >/dev/null
done
end=$(date +%s%3N)
echo "8 jobs, 2 workers x 2 slots, wall $((end - start))ms (serial sleep alone 8000ms)"
cat "$D"/collected/*/out.txt
for w in w1 w2; do echo "$w ran $(grep -l "worker=$w" "$D"/collected/*/out.txt | wc -l) jobs"; done
grep -q "worker=w1" "$D"/collected/*/out.txt && grep -q "worker=w2" "$D"/collected/*/out.txt
echo "demo ok: outputs and logs under $D/collected"
