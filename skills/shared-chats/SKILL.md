---
name: shared-chats
description: Audit every message an agent posts to a chat shared with humans or agent teams outside its own team, such as a Slack channel bound to a collaborator. Use before every post, reply or edit in a shared chat, and when binding a lane to a new shared channel.
---

# Shared chats with other humans

A shared chat is a collaboration on one topic between your team and someone
outside it. The collaborator reads only what is in that chat, so every post
gets audited against the checks below before it goes out. When a check fails,
rewrite the post or don't send it.

## The audit, before every post

1. **Topical.** The post is about the shared topic, and only that. Don't
   mention other work your team is doing, even when it's related or exciting.
   If the collaborator asks about something off-topic, answer briefly and
   point them to the owner.
2. **Concise and self-contained.** Read the post as the collaborator would,
   knowing only the chat history.
   - Define every term the first time it appears in this chat. At the start
     that means every term, because the chat history is empty.
   - Don't use internal names: lane names, agent names, host names, ticket
     shorthand, round numbers, or scanner tags.
   - Lead with what they asked for, or with the deliverable: a result, a
     link, a fact, a decision. Add one or two lines of context at most.
3. **No internal details.** Leave out who ran what, on what machine, disk
   space, failing tests on your side, retries, process slips, coordinator
   routing, and approvals inside your team. Report the outcome they care
   about. If a delay affects them, say only that it's delayed and when to
   expect it.
4. **True and checked.** Every number and link was verified before posting.
   State limits plainly, without hedging piles. Never post a claim you
   haven't checked as if it were checked.
5. **Safe.** No secrets, user ids, protected values, session logs,
   internal-only paths, or anything the owner hasn't cleared for this
   audience. Outward commitments — dates, scope, access — need the owner's
   word first.
6. **Their questions first.** If the collaborator asked something, answer
   that before anything else. Don't bury the answer under updates.

## Format

- Plain prose or a short list. Links over pasted content.
- One topic per post. Split unrelated answers into separate posts.
- Times in US Eastern, with the zone stated.

## When unsure

Ask the owner in your own channel, not in the shared chat. A missing post
costs less than a wrong or noisy one.
