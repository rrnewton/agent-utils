---
title: 'vt-channel-alpha: channel lists are alphabetical in the selector, Cmd-K and Settings'
status: closed
priority: 0
issue_type: feature
labels:
- vibe-talk
created_at: 2026-12-11T15:24:00-05:00
updated_at: 2026-12-11T16:06:27-05:00
closed_at: 2026-12-11T16:06:27-05:00
---

# Description

Owner, 2026-12-11 3:24 PM ET: "just make the channel list alpahbetical... When I press cmd-k or click the channel selecteor".

# Design

One comparator in the foundation: the picker name (alias, '#' off), case- and accent-insensitive and numeric, then name and id. Cmd-K opens the same bar picker, service groups stay in server order with alphabetical order inside each, Settings uses the same picker, and DMs and containers sort by the name shown. No recent or favourite section exists.

# Acceptance Criteria

- The channel selector, Cmd-K and Settings list channels alphabetically inside their service groups.
- A fresh flat window still opens on the server's first channel, a grouped one on the first shown.

# Notes

Citation note, and the reason this file carries a new number: the work shipped as "#3208 vt-channel-alpha" in ef3fa60338 on 2026-12-11 and vibe-talk/CHANGELOG.md 0.4.0 cites "(#3208, #3212)", but no issue file was ever written for it. #3208 on main is tab-gardening-foreground-runner, filed by another lane in c369f86d19 on 2026-12-13 and closed in 6fb998b7f1. That issue keeps the number. Readers following the changelog's #3208 for alphabetical channels want this issue.

Validation recorded in the shipping commit: full voice_page 2798, page_build, unit, a channel-search browser test red on main, and stills on phone and desk in light and dark. Shipped means code on main; no deploy is claimed here.
