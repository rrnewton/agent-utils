---
title: 'broker-streaming-telemetry: measure central transfers first'
status: open
priority: 2
issue_type: feature
labels: [dagrun, farmd]
created_at: 2026-12-16T18:00:00Z
updated_at: 2026-12-16T18:00:00Z
---
# Description
Chunked streaming through the central broker is a later optimization.
Telemetry must first record broker versus direct transfer share, bytes and
latency per route. Implement chunked streaming only when broker bytes or
latency dominate recorded transfers.
