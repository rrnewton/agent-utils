#!/usr/bin/env bash
# Local demo: one server, two host workers, eight synthetic one-second
# jobs, collect every output. Numeric loopback, no root, no container
# runtime, and no proof of SSH, a container, or the governor. Needs
# Bash and GNU coreutils.
#   ~/.local/share/farmd/demo.sh ~/.local/bin/farmd "$(mktemp -d)"
# The work directory must be fresh (absent or empty): a reused one
# already holds the demo token IDs, and minting must never truncate a
# token file. Worker totals below are asserted for sleep jobs, not
# detected from this machine and not sizing guidance. The split
# between the two workers is printed, not guaranteed; scheduling may
# give either worker more jobs, or all of them if the other stalls.
# Startup and registration waits time out by name after
# FARMD_DEMO_TIMEOUT_SECS seconds (default 30).
set -euo pipefail
if [ "$#" -ne 2 ]; then
  echo "usage: demo.sh FARMD_BINARY FRESH_WORK_DIR" >&2
  exit 2
fi
BIN=$1
D=$2
die() {
  echo "demo: $*" >&2
  exit 1
}
[ -x "$BIN" ] || die "$BIN is not an executable farmd binary"
[ -n "$D" ] || die "the work directory is empty"
TIMEOUT=${FARMD_DEMO_TIMEOUT_SECS:-30}
case $TIMEOUT in
  '' | *[!0-9]*) die "FARMD_DEMO_TIMEOUT_SECS $TIMEOUT is not a whole number" ;;
esac
TIMEOUT=$((10#$TIMEOUT))
[ "$TIMEOUT" -gt 0 ] || die "FARMD_DEMO_TIMEOUT_SECS must be positive"
if [ -L "$D" ]; then
  die "$D is a symlink; pass a fresh directory"
elif [ -e "$D" ]; then
  [ -d "$D" ] || die "$D exists and is not a directory"
  [ -z "$(ls -A -- "$D")" ] ||
    die "$D is not empty; use a fresh directory for every run"
else
  mkdir -p -- "$D"
fi
D=$(CDPATH='' cd -- "$D" && pwd -P)
case $D in
  *'"'* | *\\*) die "$D contains a quote or backslash the JSON config cannot carry" ;;
esac
pids=()
cleanup() { kill "${pids[@]}" 2>/dev/null || true; }
trap cleanup EXIT
show_errors() {
  local f
  for f in "$D/server.err" "$D/w1.err" "$D/w2.err"; do
    if [ -s "$f" ]; then
      echo "--- $f" >&2
      cat "$f" >&2
    fi
  done
}
# One bounded wait: a dead child or the deadline fails by name, with
# the error files, instead of an unbounded until loop.
wait_until() {
  local name=$1 deadline=$((SECONDS + TIMEOUT)) p
  shift
  until "$@"; do
    for p in "${pids[@]}"; do
      if ! kill -0 "$p" 2>/dev/null; then
        echo "demo: a farmd process died waiting for $name" >&2
        show_errors
        return 1
      fi
    done
    if [ "$SECONDS" -ge "$deadline" ]; then
      echo "demo: timed out after ${TIMEOUT}s waiting for $name" >&2
      show_errors
      return 1
    fi
    sleep 0.05
  done
}
# The directory is fresh, and the mint still goes to a temporary file
# moved into place only on success: no redirection here can truncate
# a token farmd was about to refuse to replace.
mint() {
  local id=$1 role=$2 tmp
  [ ! -e "$D/$id.token" ] || die "$D/$id.token already exists"
  [ ! -L "$D/$id.token" ] || die "$D/$id.token already exists"
  tmp=$(mktemp "$D/$id.token.tmp.XXXXXX")
  if "$BIN" token mint --state "$D/state" --id "$id" --role "$role" >"$tmp"; then
    chmod 600 "$tmp"
    mv "$tmp" "$D/$id.token"
  else
    rm -f "$tmp"
    return 1
  fi
}
mint me submitter
mint w1 worker
mint w2 worker
KEY=$("$BIN" identity --state "$D/state")
cat >"$D/work.sh" <<'SH'
#!/bin/sh
echo "log-$1-$3"
sleep 1
printf 'worker=%s job=%s\n' "$1" "$3" >"$2/out.txt"
SH
"$BIN" serve --state "$D/state" --listen 127.0.0.1:0 --lease-ms 5000 >"$D/server.out" 2>"$D/server.err" &
pids+=($!)
server_listening() { grep -q '"listening":"' "$D/server.out" 2>/dev/null; }
wait_until "the server to listen" server_listening
ADDR=$(sed -n 's/.*"listening":"\([^"]*\)".*/\1/p' "$D/server.out")
[ -n "$ADDR" ] || die "the server printed no listening address"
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
both_registered() {
  [ "$("$BIN" queue --explain --server "$ADDR" --server-key "$KEY" --token-file "$D/me.token" 2>/dev/null | grep -c '"last_seen_ms"')" = 2 ]
}
wait_until "both workers to register" both_registered

start=$(date +%s%3N)
ids=()
for i in 1 2 3 4 5 6 7 8; do
  out=$("$BIN" submit --server "$ADDR" --server-key "$KEY" --token-file "$D/me.token" \
    --idempotency-key "demo-$i" --profile check --class ci --output out.txt)
  id=$(printf '%s' "$out" | sed -n 's/.*"id": *"\([^"]*\)".*/\1/p' | head -1)
  [ -n "$id" ] || die "submit $i returned no job id: $out"
  ids+=("$id")
done
for id in "${ids[@]}"; do
  "$BIN" wait --job "$id" --server "$ADDR" --server-key "$KEY" --token-file "$D/me.token" >/dev/null
  "$BIN" collect --job "$id" --out "$D/collected/$id" --server "$ADDR" --server-key "$KEY" --token-file "$D/me.token" >/dev/null
done
end=$(date +%s%3N)
outputs=("$D"/collected/*/out.txt)
[ "${#outputs[@]}" -eq 8 ] ||
  die "expected 8 collected outputs, found ${#outputs[@]}"
echo "8 jobs, 2 workers x 2 slots, wall $((end - start))ms (serial sleep alone 8000ms)"
cat "${outputs[@]}"
# Print the split; do not assert it. Eight outputs naming one of the
# two workers is the demo's claim, and a one-sided split still meets it.
counted=0
for w in w1 w2; do
  n=$({ grep -l "worker=$w" "${outputs[@]}" || true; } | wc -l)
  counted=$((counted + n))
  echo "$w ran $n jobs"
done
[ "$counted" -eq 8 ] || die "only $counted of 8 outputs name w1 or w2"
echo "demo ok: outputs and logs under $D/collected"
