---
title: 'vibe-talk: daily check for tool-free mode in new agy releases before enabling agy summarizer'
status: open
priority: 3
issue_type: task
created_at: 2026-12-29T15:10:06.981031831+00:00
updated_at: 2026-12-29T15:10:06.981031831+00:00
---

# Description

agy 1.6.5 has no --tools flag, rejects --settings disableAllTools, and runs Google-hosted search_web over the same Google API channel, so it cannot be safely isolated for untrusted chat summarization. Keep agy disabled in vibe-talk-summarizerd. Run vibe-talk/scripts/check-agy-tool-free.py in daily jobs; once a future agy release offers a tool-free mode, run vibe-talk/scripts/test-summarizer-isolation.py (both negative and positive control) and enable agy only after it passes.
