---
title: 'host-storage-images: per-owner sparse images with fail-closed mount proof'
status: open
priority: 2
issue_type: feature
created_at: 2026-12-16T01:50:00Z
updated_at: 2026-12-16T01:50:00Z
---

# Description

Compiler caches, lane scratch, and build targets share host
filesystems today, so the fastest writer decides when everyone else
stops. Each owner needs a sparse ext4 image it can fill without
taking the host with it, mounted without root through a pinned
fuse2fs.

# Acceptance Criteria

- A mount proves changed device, FUSE type, sized capacity, and
  O_TRUNC before work uses it. Any failure detaches and refuses;
  no plain-directory fallback exists.
- Admission checks image space and a host disk floor together.
- Doctor distinguishes physical bounds from accounting and reports
  apparent, allocated, capacity, and available bytes.
- Migration runs one lane at a time after regenerable cleanup, with
  rollback to the untouched tree during the window.

# Notes

## Progress

`scripts/host_image.py` carries mount, doctor, admission, and
unmount with focused tests. A real gate measurement and lane
migration still owe evidence.
