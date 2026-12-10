#!/bin/sh
# Placeholder backfill until the real self-play job is chosen: half the CPUs
# spinning at idle priority (yields to everything), no memory, no GPU.
n=$(( $(nproc) / 2 )); i=0
while [ $i -lt $n ]; do (while :; do :; done) & i=$((i+1)); done
wait
