#!/usr/bin/env bash
set -euo pipefail
BIN=$(CDPATH= cd -- "$(dirname -- "$1")" && pwd)/$(basename -- "$1"); mkdir -p "$2"; D=$(CDPATH= cd -- "$2" && pwd); mkdir -p "$D/repo"; pids=(); trap 'kill "${pids[@]}" 2>/dev/null || true' EXIT
cd "$D/repo"; git init -q; git config user.email a@b; git config user.name a; echo hi >x; git add x; git commit -qm x
git bundle create "$D/run.bundle" HEAD >/dev/null; C=$(git rev-parse HEAD); T=$(git rev-parse 'HEAD^{tree}'); cd /
for spec in "me submitter" "w1 worker"; do set -- $spec; (umask 077; "$BIN" token mint --state "$D/state" --id "$1" --role "$2" >"$D/$1.token"); done
KEY=$("$BIN" identity --state "$D/state")
"$BIN" serve --state "$D/state" --listen 127.0.0.1:0 >"$D/server.out" 2>"$D/server.err" & pids+=($!)
until [ -s "$D/server.out" ]; do sleep 0.05; done; ADDR=$(sed -n 's/.*"listening":"\([^"]*\)".*/\1/p' "$D/server.out")
cat >"$D/w1.json" <<JSON
{"state_dir":"$D/w1","slots":1,"cpus":2,"memory_bytes":2000000000,"disk_bytes":5000000000,"labels":["linux"],"veto_file":"$D/veto","poll_ms":50,"profiles":{"check":{"argv":["/bin/sh","-c","cat {checkout}/x > {work}/out.txt"],"classes":["ci"]}}}
JSON
"$BIN" worker --config "$D/w1.json" --server "$ADDR" --server-key "$KEY" --token-file "$D/w1.token" 2>"$D/w1.err" & pids+=($!)
for i in 1 2; do out=$("$BIN" submit --server "$ADDR" --server-key "$KEY" --token-file "$D/me.token" --idempotency-key b-$i --profile check --class ci --output out.txt --bundle "$D/run.bundle" --commit "$C" --tree "$T"); id=$(printf '%s' "$out"|sed -n 's/.*"id": *"\([^"]*\)".*/\1/p'|head -1); "$BIN" wait --job "$id" --server "$ADDR" --server-key "$KEY" --token-file "$D/me.token" >/dev/null; done
echo "stored blobs=$(ls "$D/state/blobs" | wc -l) (one bundle + one identical artifact) jobs=2"
