# Kache clean calls idle targets in use

Kache 2.5.1 skips two Cargo targets as "in use by a running command or
program" on dry run, real clean and rerun. Both changed=False with no
removed paths.

The newest file in either target is eleven days old. No process holds
a cwd, executable, descriptor, map, command or environment reference,
and all six Cargo flocks are free. Four incremental.kache-auto
in-flight.json files say in_flight=true with active_leases=0, which is
the likely stale signal. Clean, doctor and daemon expose no supported
release or repair verb for it.

Expected: zero leases plus no holder should let clean judge the target,
or doctor should name and repair the stale marker.

## Limit mechanism, not applied

Scratch uses cache.local_max_size in its store config, currently
60GiB. Home has no explicit value and stats show the 100GiB default.
Back up both configs first, set scratch to 20GiB with kache config set
--file, and home to 50GiB with --global. The daemon's periodic GC
should evict on its next pass; stats show last GC and bytes, which is
the readback. Reversing the values restores capacity but not evicted
entries. Risks are colder builds, GC load beside live work, and two
daemons reading different configs if the scratch daemon isn't the one
restarted or reloaded.

Receipt: wrkbox applied a 10GiB scratch limit, GC reclaimed
31,126,680,444 B, and the store now measures 10,007,416,432 B with
scratch at 87,479,320,576 B free. Both false-in-use targets remain.
