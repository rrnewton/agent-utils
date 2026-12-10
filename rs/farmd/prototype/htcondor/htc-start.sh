#!/bin/sh
# ExecStart wrapper for farm-htc.service (Delegate=yes): split the service cgroup into
# daemons/ (condor_master, startd) and jobs/ (every HTCondor job, via htc-job-wrapper.sh),
# so farmd can kill jobs/ alone without taking HTCondor down.
set -eu
cg=/sys/fs/cgroup$(sed -n 's/^0:://p' /proc/self/cgroup)
mkdir -p "$cg/daemons" "$cg/jobs"
echo $$ > "$cg/daemons/cgroup.procs"
echo "+cpu +memory +pids" > "$cg/cgroup.subtree_control" 2>/dev/null || true
exec "$@"
