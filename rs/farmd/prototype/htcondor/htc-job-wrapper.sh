#!/bin/sh
# USER_JOB_WRAPPER: move this job into the service's jobs/ cgroup, then run it.
# Refuses to run the job if it cannot be placed (fail closed: an unplaced job
# would escape farmd's backstop kill).
svc=/sys/fs/cgroup$(sed -n 's/^0:://p' /proc/self/cgroup)
svc=${svc%/daemons}
echo $$ > "$svc/jobs/cgroup.procs" || { echo "farm: cannot place job in $svc/jobs" >&2; exit 1; }
exec "$@"
