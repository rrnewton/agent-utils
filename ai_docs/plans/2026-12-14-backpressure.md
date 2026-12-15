# #762 agent-teams-backpressure
Before send, scan own outbox same addressed_to non-terminal: >=3 or oldest
>15m refuses distinct exit naming oldest/reason, --queue-anyway override.
Clock injected; accepted receipt alarm separate watcher slice.
Implementation point: cmd_send after same-key retry, before envelope; scan
sender::outbox_dir JSON, skip terminal/malformed named, exit code distinct
from refused (allocate in exit_code_for table first).

Send slice: exit 77, envelope team and host destination, terminal and
presented excluded, malformed neighbours skipped, reply forwards
--queue-anyway. Still open: accepted-to-receipt alarm, per-destination
status health, and watcher escalation to coordinator then owner.
