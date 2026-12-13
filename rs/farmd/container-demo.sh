#!/usr/bin/env bash
set -euo pipefail
BIN=$1; D=$2; IMAGE=${3:?usage: container-demo.sh BIN DIR name@sha256:digest (image already local; e.g. podman pull docker.io/nixos/nix then use its digest)}
mkdir -p "$D"; pids=(); trap 'kill "${pids[@]}" 2>/dev/null || true' EXIT
for spec in "me submitter" "w1 worker"; do set -- $spec; (umask 077; "$BIN" token mint --state "$D/state" --id "$1" --role "$2" >"$D/$1.token"); done
KEY=$("$BIN" identity --state "$D/state")
"$BIN" serve --state "$D/state" --listen 127.0.0.1:0 --lease-ms 10000 >"$D/server.out" 2>"$D/server.err" & pids+=($!)
until [ -s "$D/server.out" ]; do sleep 0.05; done
ADDR=$(sed -n 's/.*"listening":"\([^"]*\)".*/\1/p' "$D/server.out")
cat >"$D/w1.json" <<JSON
{"state_dir":"$D/w1-state","slots":1,"cpus":2,"memory_bytes":2000000000,"disk_bytes":5000000000,"labels":["linux"],"veto_file":"$D/w1.veto","poll_ms":50,"renew_ms":250,
 "profiles":{"box":{"argv":["/bin/sh","-c","echo container-job; id; printf done > {work}/out.txt"],"classes":["ci"],
 "executor":{"kind":"podman","image":"$IMAGE","pids":128}}}}
JSON
"$BIN" doctor --config "$D/w1.json"
"$BIN" worker --config "$D/w1.json" --server "$ADDR" --server-key "$KEY" --token-file "$D/w1.token" 2>"$D/w1.err" & pids+=($!)
out=$("$BIN" submit --server "$ADDR" --server-key "$KEY" --token-file "$D/me.token" --idempotency-key box-1 --profile box --class ci --output out.txt --memory-bytes 512000000)
id=$(printf '%s' "$out" | sed -n 's/.*"id": *"\([^"]*\)".*/\1/p' | head -1)
"$BIN" wait --job "$id" --server "$ADDR" --server-key "$KEY" --token-file "$D/me.token"
"$BIN" collect --job "$id" --out "$D/collected" --server "$ADDR" --server-key "$KEY" --token-file "$D/me.token"
cat "$D/collected/out.txt"; echo; cat "$D/collected/job.log"
