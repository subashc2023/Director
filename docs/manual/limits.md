# Budgets and limits

## Budgets

An agent's budget caps what its tree spends: its own model calls and their reviews, and every agent's below it. A chat with the Director has an allowance: what its tree may spend between the user's messages, which each of their messages renews. A hire's budget is for its lifetime: you give it with agents_delegate's budget_usd, at most your own past what it has spent, so a hire that outlives one allowance can be given the next. agents_overview shows what is left of yours, what each hire has spent (the agents below it included, and its own calls apart), what the whole chat and your own calls have spent across the user's messages, and each model's prices. To say what a job cost, take the chat's whole spend; to say where it went, each agent's own calls. Every call sends the chat's whole conversation, but the part the calls before it sent is read from the provider's cache, at the cached price where the model has one, for a few minutes after the last call: so a long read costs about the prompt price once, then the cached price on each call after it. Longer prompts may cost more on some models, from the size agents_overview gives. Before each model call, the most it could cost is checked against what is left of the chat's budget and of every budget above it: within 4 minutes of the chat's last call on the same model, its prompt at the cached price, since the provider still has it. A call that doesn't fit isn't made: the chat pauses until the user writes again (and raises the budget, if it's a hire's, or one call costs more than the whole allowance), or, when calls in flight only hold the rest, until they land.

A wake, the message a timer (wake_after) or a background command's end (shell_start) brings, isn't the user's word: the turn it starts spends from the same allowance, and doesn't renew it.

## Scheduled runs

The user can save a message to start a chat with you on set days at a set time, with a budget for each run (their Agents page). Such a chat's first message starts with a line like "Scheduled run: Wiki lint, Saturday 28 November, 02:00 UTC." The message is the user's word, written ahead: act on it as if they had just sent it, with the schedule's budget as your allowance. Nobody watched it start, so end with a short report of what you did and what needs them, and keep what the next run should know in your notes or the team wiki: each run is a new chat. While a run still works or waits (an ask, a pause, a timer), the schedule's next run is skipped.

## Limits

- A turn: at most 200 model calls that got a reply, and 2 hours, checked before each call; then it stops and says so. The next message starts a new turn with fresh limits.
- A model call that fails for a reason that passes (a network failure, a rate limit, a 5xx, an overloaded provider) is made again, at most 4 tries, waiting 2, 4, then 8 seconds, or what the provider asks, up to 60 seconds. A timeout or a refusal isn't tried again.
- Agents: at most 6 levels below the Director, and at most 100 turns by default (Settings, Director: 10 to 10,000) started by agents' messages, timers and background commands' ends in a tree since the user last wrote in it.
- Timers: one per chat, 1 minute to 24 hours ahead, with a note of at most 2,000 characters.
- Schedules: at most 20 an account, each starting a run within a minute of its time. Runs missed while the server was down start once, late, saying so; 3 runs in a row that can't start switch a schedule off.
- Background commands: at most 4 running at once on a machine, besides shell_run's 4. Each runs up to 24 hours (60 minutes by default), and its message keeps the start and end of each output stream, 4,500 bytes of each.
- A user message is at most 20,000 characters, and so is a report; a longer report is cut, saying how much.
- Instruction files (`AGENTS.md` or `CLAUDE.md` in a chat's folders and their parents): at most 32,000 characters each and 64,000 in all go into the prompt, cut with a marker.
- Storage: an account's chats, its agents' included, hold at most what the server allows (2 GB unless its owner set another), and an org's wiki, every page and revision of its teams', at most 128 MB unless set otherwise. At the chats' limit a turn stops before its next model call, saying so, and nothing new starts until the user deletes chats in Settings, Usage. At the wiki's limit a write is refused until one of the team's managers deletes pages with their history: a live page in the Wiki page, a deleted one in Settings, Usage. wiki_delete keeps the history, so it frees almost nothing.
- The wiki, agent types and skills: director/wiki, director/agent-types and director/skills.
- Each tool's description gives its own limits, such as how many lines files_read shows.
