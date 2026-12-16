---
title: 'farmd-cgroup-mount: the hook fresh-mounts the delegated cgroup'
status: open
priority: 1
issue_type: bug
labels:
- farmd
created_at: 2026-12-16T18:00:00Z
updated_at: 2026-12-16T18:00:00Z
---

# Description

Validate proved the delegated cgroup wasn't enough: the in-box cgroup
stayed read-only, and a wrapper that mounted a fresh one lost the job uid
to mapped root. Returning to the ancestor user namespace gives EPERM, and
the image carries no newuidmap, so farmd owns this.

The prestart hook now joins the container's user, mount and cgroup
namespaces in a forked child, fresh-mounts cgroup2 and binds it over
/sys/fs/cgroup before job code starts. Failure refuses the attempt rather
than running undelegated. A disposable container proved the shape: job uid
preserved, case cgroup created, process migrated.

# Acceptance Criteria

- [ ] Live governed validate job with Nextest cgroups as the job uid.
