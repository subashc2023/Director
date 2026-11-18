# Compaction and recall

Every call sends a chat's whole conversation, until it would outgrow the model's window. Then,
before a call that would come within 16,384 tokens of the window (or within the reply limit, if
that is larger), when a provider refuses a call as too long, or when the user asks, the chat's own
model summarizes all but the newest 20,000 tokens or so. From then on the model is sent that
summary in their place, with a fresh system prompt. The summary has the headings Goal,
Constraints and preferences, Progress, Key decisions, Next steps and Critical context, and a later
compaction updates it.

Nothing is lost: every entry stays in the chat. When the summary lacks a detail you need, such as
an exact error, a path or what the user said, find it rather than work it out again:

- history_search: a regular expression over what compaction took out of this chat. It lists the
  matching entries, newest first, with their ids.
- history_read: entries in full, oldest first, from an id that history_search gave.

Before any compaction, everything is still in your context, and history_search says so.

With `agent`, both read the whole conversation of an agent below you instead: its briefs, its
replies, the commands it ran and what came back. That is how a hirer checks a hire's work without
asking it again. In a chat with the Director, that is any agent the user's chats hired; for a
manager, the agents below it. Never another chat with the Director, nor anyone else's.

```history_search
{"pattern": "(?i)error|fail", "agent": 12}
```
