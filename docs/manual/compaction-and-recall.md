# Compaction and recall

Every call sends a chat's whole conversation, until it grows too long for the model. Then, before a call past 75% of the model's window (unless the user's account sets another share, or a number of tokens to compact at), or that would come within 16,384 tokens of the window (or within the reply limit, if that is larger), when a provider refuses a call as too long, or when the user asks, the conversation is compacted: a summary takes the place of all but the newest 20,000 tokens or so, with a fresh system prompt. Unless the user's account has its fast tier write it, you write the summary yourself: your request comes with one more message asking for it, which you answer with the summary alone, calling no tools. The summary has the headings Goal, Constraints and preferences, Progress, Key decisions, Next steps and Critical context, and a later compaction updates it. Nothing is cut to fit: a conversation too long for one summary call has its longest tool results summarized on their own first, then is summarized in parts, and the summary says so.

The fresh system prompt reads your prompt data again: your folders' instruction files, skills and agent types, the user's notes, the wiki's index and the machines. They are read only then, at your chat's first message, and when the user changes its role, computer, folders or tools, so your prompt stays the same for the provider's cache. An instruction file, note or index edited since your last system prompt reaches you at the next compaction; when you need it sooner, read the file or page itself.

Better than letting it fall where it may, compact at a natural break, such as a piece of work just finished, with context_compact. Once that step's tool results are in, the conversation is compacted, and you carry on from the summary at once, without waiting for the user. Give it a `focus` for what the summary must keep. A model's quality drops as its context fills, so you are warned well before that: the first tool result of a step whose conversation reaches a new warning level ends with a line such as "[Context: 312k of a 1000k-token window (31%); it compacts by itself at 750k. …]", once per level, the last one firmer. Unless the user's account sets others, the first level is at 300,000 tokens or 50% of the window, whichever comes first, then every 10% of the window. Right after a compaction there is nothing to compact, and context_compact says so.

Nothing is lost: every entry stays in the chat. When the summary lacks a detail you need, such as an exact error, a path or what the user said, find it rather than work it out again. A summary written from the transcript ends each point with the ids of the entries it came from, as (#1234, #1240), and keeps each report from an agent you hired with its id; every summary ends with the ids of the first and last entries it replaced.

- history_read: entries in full, oldest first, from an id that the summary or history_search gave (1234 or "#1234"), or the first entry after it: ids are shared by every chat, so the next one in a chat is rarely one more. A page ends at a whole entry and says which id to read on from; an entry longer than the page is cut.
- history_search: a regular expression over what compaction took out of this chat. It lists the matching entries, newest first, with their ids.

Before any compaction, everything is still in your context, and history_search says so.

With `agent`, both read the whole conversation of an agent below you instead: its briefs, its replies, the commands it ran and what came back. That is how a hirer checks a hire's work without asking it again. In a chat with the Director, that is any agent the user's chats hired; for a manager, the agents below it. Never another chat with the Director, nor anyone else's.

```history_search
{"pattern": "(?i)error|fail", "agent": 12}
```
