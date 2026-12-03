# The user's rules for a chat's whole tree, word for word

Status: approved and built 2026-12-03 on the `swarm-eval` branch, not merged; from the swarm
eval's runs 4 to 7 (`plans/swarm-eval.md`).
Done 2026-12-03: merged as #61 and deployed as director-0.1.0-8bc7d0b742 (schema 78).

## The problem

- **Rules the user gives for every agent reach hires only through briefs, retold.** The eval's
  first message gives three rules "for you and every agent below you, at every level". In every
  run since run 4, the Director's brief fitted them to the hire: "End every report to the
  user/your hirer with the line…", "Stay within the allowance (your budget; give each hire a small
  share…)". Asked for them word for word, the manager quotes the brief.
- **Each level retells them again.** The manager's briefs to its workers are a third wording, and
  a compaction can drop them.
- **Words don't fix it.** The manual says to quote them, and 287f457 put that in the brief's own
  description: run 7 retold them the same way. The model is adapting them to whom it briefs,
  which is reasonable for each brief and wrong for rules.

## Goal

The chat the user started holds their rules for its tree, as they wrote them, and every agent in
the tree, at any level, is told them in its system prompt.

## Not the goal

- Enforcing them: "never edit vendor/" stays the agents' to keep, as now.
- Rules across chats: the account's agents note already reaches every agent of the user's.
- The user editing them in the web app: they see them where they were set, as a tool call in
  their chat. A field in the Prompt tab can follow.

## Design

- **Store.** `chat_sessions.rules`, nullable text, set only on a chat the user started (a
  migration; at most 4,000 characters).
- **Set.** A tool `rules_set` {rules}, offered only to a chat the user started: "The user's rules
  for every agent in this chat's tree, in their own words, to be told to each in its system
  prompt. Replaces the last; empty clears them." Its result says how many agents will be told.
- **Tell.** Each agent's system prompt, in the chat's part (`prompt::chat_context`), gets the
  rules of its tree's root: "The user's rules for every agent in this chat, word for word:
  <rules>…</rules>". The root's own prompt shows them too. They are in the context snapshot,
  so a change is a checkpoint (`chat_store::is_checkpoint`): each agent's next message gets a
  fresh system prompt, which costs one uncached call each.
- **Words.** The manual's roles-and-hiring page: when the user sets rules for every agent, set
  them with rules_set rather than retelling them in each brief. `docs/architecture/agents.md`.

## Options that lose

- **The brief's wording** (287f457): tried in run 7; no change.
- **Copy the user's first message into every hire's prompt:** it is usually the whole job, not
  rules, and costs every hire its length.
- **A `rules` field on `agents_delegate`:** set at the first hire, so a chat that hires later, or
  never, has nowhere to put them, and a second hire might give other ones.

## Steps

1. The migration, `rules_set`, and the system prompt, with tests: a root sets them, a hire two
   levels down is told them word for word, a change is a checkpoint, and a hire can't set them.
2. The manual and the architecture page.

About 200 lines with tests.

## Progress

- [x] Approved 2026-12-03
- [x] Built: migration 75, `rules_set` in a Director-only `rules` toolset,
  `Settings::rules` from the root, `context::rules_block` in the chat's part, and the rules in
  the checkpoint test. The Director's tools' size limit went from 29,000 to 29,500 characters.
  Tests in `tools`, `chat_store` and `prompt`.
