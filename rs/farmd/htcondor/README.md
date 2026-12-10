# HTCondor execute node (Stage 1)

## Join
    ./prototype/setup/farm-setup.sh join --htcondor --projects proj-a [--box NAME] [--cpus N] [--mem-mb M]
Downloads HTCondor 25.0.15 (checksum pinned in farm-setup.sh), renders `execute.conf.in` to
`~/.config/farm/condor.conf`, installs the wrappers, the probe and `farm-htc.slice`/`.service`
(all in the `installed.txt` ledger). Defaults: half the CPUs, a quarter of RAM, one slot.
No standing `farm-worker` is installed unless `--worker-script`/`--worker-cmd` is given.
A `--log-only` box gets the files but `farm-htc` is not started.
Fedora uses the AlmaLinux 10 tarball (no Fedora build exists); NOT yet tried on a real Fedora host.

## Token (decision, December 8, 2026: hand it over by SSH, not `condor_token_request`)
`condor_token_request` from a box with no token needs anonymous SSL on the collector: a host
certificate and a new authentication method on the public port. For a handful of boxes that is
not worth the exposure. Instead an admin with root SSH to the server mints the token and pipes it
straight to the box (`join` prints the exact command with the box name filled in):

    ssh root@farm.example.net condor_token_create -identity farm-BOX@farm.example.net \
        -authz ADVERTISE_STARTD -authz ADVERTISE_MASTER -authz READ -lifetime 2592000 |
      ssh USER@BOX '.local/share/farm/farm-setup.sh token'

The token never appears on a screen, argv or chat. It lasts 30 days: rerun to renew. It cannot
submit jobs. `leave` deletes it. Revisit `condor_token_request` before boxes we cannot SSH to (Stage 2).

## Check
`~/.local/share/farm/farm-setup.sh doctor`: HTCondor runs, unit active, token mode 600,
`daemons/` and `jobs/` cgroups exist, and the pool lists this box's slot.

## Leave
Refuses while HTCondor jobs run (`farm gaming on` stops new ones; wait, then rerun).
