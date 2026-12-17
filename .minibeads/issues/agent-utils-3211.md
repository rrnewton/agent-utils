---
title: 'wtf-define: WTF shows the candidate term and never saves a usage site as the definition'
status: closed
priority: 0
issue_type: bug
labels:
- vibe-talk
created_at: 2026-12-13T03:28:00-05:00
updated_at: 2026-12-13T12:23:36-05:00
closed_at: 2026-12-13T12:23:36-05:00
---

# Description

Owner, 2026-12-13 3:28-3:30 AM and 12:05 PM ET: "I tried the wtf button. It did not tell me what the term was. Instead it stupidly created a glossary entry using that inexplicable usage site as the DEFINITION... show it in the UI then have a button to ask the coding agent... You should do a little performance evaluation".

# Design

The page shows an editable, trimmed candidate term before anything is saved, and a guard refuses a usage site standing in as the definition. A failure offers Ask the coding agent and extracts the definition from the agent's reply, with dynamic delete and redo. Clean and partial selections trim deterministically where they stand; only neighbouring-word, sentence or clumsy-edge selections ask the model.

# Acceptance Criteria

- The term is visible and editable before it's saved, and a usage site can't become the definition.
- A failed definition can be sent to the coding agent, whose reply is extracted.
- Candidate extraction is measured on noisy real selections, and the model is asked only for the uncertain ones.

# Notes

Restored in tracker bookkeeping: the work shipped under this number but no issue file ever reached main, so this file is written from the shipping commits and the changelog, not from a recovered original. 'created_at' is the owner's ask where that's known and 'closed_at' the last shipping commit. Shipped means code on main; no deploy is claimed here. Shipped in e46045744d and, for the evaluation ask, 567293cfbf (vibe-talk 0.5.2), which the changelog records under this number. Whether the glossary fills up usefully over time is a separate, still-open question (#3233); this issue is the button's correctness.
