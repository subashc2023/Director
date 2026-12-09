# Plans

One plan per significant change, written before the work and kept after it. A plan holds the
reasoning, the options that lost and a Progress section; the facts it produced move to the docs
once the work is done, so the docs are what to read for how Director works now.

Status is **done** (built and merged, and deployed where the plan says so), **active** or
**deferred** (proposed, never approved). It comes from each plan's own Status and Progress and
from `git log`. A done plan's own Status line may say "pushed" or "not deployed" for the day it was
written.

A plan's own Status is written when it's approved and when it ends, not at each step between. A
deploy is a tag and a GitHub release (docs/hosting.md), not a commit to the plan.
`scripts/check-plans.mjs`, run by `pnpm check`, fails when a plan has no row here.

"Facts now" names where the plan's result is described today. The map is
[docs/ARCHITECTURE.md](../docs/ARCHITECTURE.md); `architecture/<page>.md` is an area page in
[docs/architecture/](../docs/architecture/), with its section in brackets. README is
[README.md](../README.md); hosting and machines are [docs/hosting.md](../docs/hosting.md) and
[docs/machines.md](../docs/machines.md).

| Plan | Status | Facts now |
| --- | --- | --- |
| [append-only-requests](append-only-requests.md) | done | architecture/context.md (the system entry); architecture/providers.md (prompt caching, thinking) |
| [autopilot](autopilot.md) | done; deployed as director-0.1.0-97df016dff | architecture/sentinel.md (Autopilot) |
| [chat-attachments](chat-attachments.md) | done; deployed as director-0.1.0-7386cdb7fd | architecture/chat.md (files); architecture/providers.md (files in a call); architecture/security.md (what the server serves); architecture/web-app.md (a chat); README; hosting (backups) |
| [chat-sharing](chat-sharing.md) | done, except a live try with a second account, which waits for the owner | architecture/chat.md (Sharing); architecture/accounts.md; architecture/security.md; architecture/web-app.md |
| [chat-split](chat-split.md) | done; deployed as director-0.1.0-f57a9146b1 | the map (the code); `chat.rs`'s first comment and its shape test |
| [cheap-compaction](cheap-compaction.md) | done; deployed as director-0.1.0-be1a138f13 | architecture/context.md (compaction) |
| [ci-releases](ci-releases.md) | done; deployed as director-0.1.0-021b1c3950; machine builds first reused at director-0.1.0-175d6ce348. Two checks wait: a Mac's download, release-linux.ps1 on the Windows PC | hosting (On a Linux server); machines (Getting the program) |
| [cleanup](cleanup.md) | done; deployed 2026-11-19 as director-0.1.0-08b6b987b1 | Each doc as it lands; this run restructured ARCHITECTURE and split the README |
| [collapse-migrations](collapse-migrations.md) | done; deployed as director-0.1.0-8617e4f5f1 (schema 67, unchanged) | architecture/database.md (the schema); AGENTS.md (Don't touch); hosting (Schema versions); `crates/directord/schema.sql` |
| [compact-at-tokens](compact-at-tokens.md) | done; deployed as director-0.1.0-8bc7d0b742 (schema 78) | architecture/context.md (compaction); the manual's compaction-and-recall.md |
| [compaction-warnings](compaction-warnings.md) | done; deployed with cheap-compaction | architecture/context.md (context warnings, the context endpoint) |
| [company-eval](company-eval.md) | active: the dry run and runs 1 to 5 on Haiku read; the mix waits for the owner's OK | To come: this plan's Findings; `crates/directord/tests/swarm-eval/` |
| [corners](corners.md) | done | architecture/web-app.md (the shell, Settings) |
| [direct-providers](direct-providers.md) | done | architecture/providers.md |
| [director-chat](director-chat.md) | done | architecture/chat.md; architecture/turns.md |
| [director-chats](director-chats.md) | done | architecture/spend.md (budgets and the hold); architecture/chat.md (star, rename, archive and delete); README |
| [director-rename](director-rename.md) | done | architecture/agents.md (roles) |
| [eval-leftovers](eval-leftovers.md) | done; deployed as director-0.1.0-8bc7d0b742 (schema 78) | architecture/turns.md, context.md, spend.md, machines.md, providers.md; the manual's tools.md, limits.md, roles-and-hiring.md |
| [foreman](foreman.md) | done | architecture/agents.md; architecture/spend.md |
| [harness-core](harness-core.md) | done | architecture/context.md (the system entry, compaction); architecture/turns.md (retries and limits) |
| [hire-asks](hire-asks.md) | done; deployed as director-0.1.0-008e447889 | architecture/context.md (the system entry: a manager's notes); architecture/tools.md (asks go up) |
| [hire-new-folder](hire-new-folder.md) | done | architecture/agents.md (hiring); machines (New folder) |
| [host-load-and-tenancy](host-load-and-tenancy.md) | done | architecture/turns.md (event streams); architecture/security.md; architecture/database.md (waits and the load line); hosting (the load line) |
| [http-tests](http-tests.md) | done; merged as aaf3cb2, deployed with director-0.1.0-7ef1364a16 | AGENTS.md (Tests); http.rs's test_support and the wildcard test |
| [install-own-user](install-own-user.md) | active | docs/machine-isolation.md (On Linux: one command); machines (Running it as its own user) |
| [machine-downloads](machine-downloads.md) | done | docs/machines.md (Getting the program) |
| [machine-self-update](machine-self-update.md) | done | architecture/machines.md (the link); machines (Updating it) |
| [machine-trust](machine-trust.md) | done | architecture/machines.md (the lock); architecture/security.md (signing in anywhere); machines (The lock); README (Passkeys) |
| [machines-as-supply](machines-as-supply.md) | done | architecture/machines.md (the link); architecture/providers.md (provider and model); machines (Models on a machine) |
| [managed-deployment](managed-deployment.md) | done; deploy day's item 10, the first invite, by 2026-12-02 | hosting (On a Linux server, backups); architecture/turns.md (stopping the daemon) |
| [markdown-rendering](markdown-rendering.md) | done | architecture/web-app.md (a chat) |
| [mcp-on-machines](mcp-on-machines.md) | done | architecture/machines.md (MCP servers); architecture/tools.md (definitions, tool settings); machines (MCP servers) |
| [memory-from-chats](memory-from-chats.md) | active: built; the live run waits for the owner, and Settings' counts and estimate aren't built | architecture/wiki.md (memory); architecture/context.md; architecture/machines.md (transcripts); the manual's memory.md and tools.md; README |
| [message-actions](message-actions.md) | done | architecture/chat.md (versions and branches); architecture/web-app.md; README |
| [model-picker](model-picker.md) | done | architecture/providers.md (the account's model settings); architecture/web-app.md |
| [model-picking](model-picking.md) | done | architecture/tools.md (toolsets: `models_pick`) |
| [model-visibility](model-visibility.md) | done | architecture/providers.md (the account's model settings) |
| [notifications](notifications.md) | done; deployed as director-0.1.0-d17acb7a1f; a test push reached the Mac and the iPhone | architecture/notifications.md; architecture/security.md (what the server fetches); README; hosting |
| [openai-responses](openai-responses.md) | done | architecture/providers.md (the wires) |
| [openrouter-supply](openrouter-supply.md) | done; the cleanup run cut it to a balance and key panel in Settings → Providers | architecture/providers.md (OpenRouter's panel) |
| [organizations-and-machines](organizations-and-machines.md) | done | architecture/accounts.md; architecture/machines.md; docs/hosting.md; docs/machines.md |
| [ownership-by-type](ownership-by-type.md) | done; deployed as director-0.1.0-3807e674c2 | architecture/security.md (an id from outside); `chat/owned.rs`, `machines/own.rs` |
| [polish-run](polish-run.md) | done | README; the map (principle 7: the retired desktop app) |
| [pool-sources](pool-sources.md) | active: items 1 to 4 deployed as director-0.1.0-b443f5f3a4; item 5 waits for its own plan | architecture/spend.md (the pool, keys' balances, waiting for money); architecture/web-app.md (Settings → Usage); README; the manual's limits.md |
| [prompt-layers](prompt-layers.md) | done; deployed as director-0.1.0-15a1fd6321 | architecture/context.md (the system entry) |
| [providers-and-tool-policy](providers-and-tool-policy.md) | done | architecture/tools.md; architecture/accounts.md (keys); architecture/providers.md |
| [read-connections](read-connections.md) | done; merged in #48 and deployed from director-0.1.0-400b6c7047 | architecture/database.md (read connections, indexes for spend); architecture/spend.md (the ledger); hosting (the load line) |
| [reply-length](reply-length.md) | done | architecture/providers.md (reply length) |
| [repo-cleanup](repo-cleanup.md) | done; open question 9 answered 2026-11-28 (yes), and collapse-migrations used it | AGENTS.md (Landing); README (prerequisites); hosting (releases and tags, rollback); machines (The lock, Running it as its own user, Python and the terminal); `.github/workflows/` |
| [reports-together](reports-together.md) | built; run 4 measured it | architecture/agents.md (briefs and reports); architecture/tools.md (the `hirer` toolset); the manual's roles-and-hiring and tools |
| [restart-gap](restart-gap.md) | done | architecture/turns.md (stopping the daemon); docs/hosting.md (upgrades) |
| [robust-tools](robust-tools.md) | done, except the real Tavily search, which waits for the owner's OK | architecture/tools.md; architecture/sentinel.md; architecture/machines.md (kernels and terminals); docs/machines.md |
| [scheduled-agents](scheduled-agents.md) | done; deployed as director-0.1.0-7ef1364a16 (schema 67) | the map (principle 8); architecture/agents.md (scheduled runs); architecture/notifications.md; README; the manual's limits.md |
| [security-gaps](security-gaps.md) | done; deployed as director-0.1.0-73f1844db5 | architecture/sentinel.md (what it doesn't see); architecture/security.md; architecture/machines.md (the lock); hosting (cookies, HSTS, nginx); machines (Reviewing, Protected names, The lock) |
| [self-fix-loop](self-fix-loop.md) | done: steps 1 to 8, the paid run passed and the merged pass ran 2026-11-20; updating the machines was left to the owner | architecture/wiki.md (the manual: self-fix) |
| [settings-overhaul](settings-overhaul.md) | done | architecture/web-app.md (Settings) |
| [shared-machine-models](shared-machine-models.md) | done; deployed in the super-agent build (its own Status line, not edited, says not deployed) | architecture/machines.md (shared models); docs/machines.md |
| [shared-pages](shared-pages.md) | done; deployed as director-0.1.0-432f8a289e | architecture/chat.md (what the user sees); architecture/agents.md (briefs and reports, waking later); architecture/wiki.md (pages a brief links); architecture/context.md (checkpoints); architecture/tools.md; the manual's roles-and-hiring, wiki and tools |
| [sign-in-anywhere](sign-in-anywhere.md) | done; deployed as director-0.1.0-fd67d371c3 | README (Passkeys); architecture/security.md (signing in anywhere); hosting (Mail); machines (The lock) |
| [simpler-harness](simpler-harness.md) | active: Phases 1 and 2 deployed as director-0.1.0-8bc7d0b742; the rest waits on use | architecture/context.md (compaction); architecture/tools.md (toolsets); architecture/agents.md (types); architecture/turns.md (`DIRECTOR_AGENT_TURNS`); the manual's roles-and-hiring.md |
| [stop-cancels-the-call](stop-cancels-the-call.md) | done | architecture/turns.md (Stop) |
| [storage-limits](storage-limits.md) | done; deployed as director-0.1.0-c413242976 | architecture/accounts.md (storage limits); architecture/database.md (triggers); hosting (Sizing the disk) |
| [streaming-and-parity](streaming-and-parity.md) | done | architecture/providers.md (streaming) |
| [subscription-workers](subscription-workers.md) | done | architecture/machines.md (harness workers); docs/machines.md (Claude Code and Codex) |
| [summaries](summaries.md) | done; deployed as director-0.1.0-b5c3361db4; the live runs' prompt fixes followed in their own pull requests | architecture/chat.md (titles and labels); README (`DIRECTOR_SUMMARY_MODEL`) |
| [superagent](superagent.md) | done | architecture/agents.md; architecture/tools.md; architecture/context.md (recall); architecture/wiki.md |
| [rebrief-folders](rebrief-folders.md) | done; deployed as director-0.1.0-8bc7d0b742 | architecture/agents.md (Re-briefing with folders); the manual's roles-and-hiring.md |
| [swarm-eval](swarm-eval.md) | done; deployed as director-0.1.0-8bc7d0b742 | this plan's Findings; `crates/directord/tests/swarm-eval/` |
| [team-view](team-view.md) | done; deployed as director-0.1.0-74833ea788 | architecture/agents.md (the team view, hiring); architecture/chat.md (star, rename, archive and delete); architecture/turns.md (event streams: `call_ms`); architecture/tools.md (toolsets: `tasks_update`); architecture/sentinel.md (`screen_nanos`); architecture/web-app.md |
| [the-company](the-company.md) | done | the map (how an ask moves up); architecture/tools.md (asks go up); architecture/agents.md |
| [thinking-levels](thinking-levels.md) | done | architecture/providers.md (thinking) |
| [tool-call-duration](tool-call-duration.md) | done | The code (`duration_ms` on a tool result, migration 14) and the plan |
| [tool-definitions](tool-definitions.md) | done; deployed as director-0.1.0-175d6ce348 | architecture/tools.md (definitions); tools.rs's first comment (adding a tool) |
| [tree-rules](tree-rules.md) | done; deployed as director-0.1.0-8bc7d0b742 (schema 78) | architecture/agents.md (briefs and reports); the manual's tools.md and roles-and-hiring.md |
| [ui-overhaul](ui-overhaul.md) | done; deployed as director-0.1.0-7510e27b4d; the walk has gaps (sign-in pages, Safari) | The code (`apps/web/app/themes.ts`, `theme-check.ts`, `styles/`) and the plan |
| [ui-polish](ui-polish.md) | done | architecture/web-app.md |
| [ui-system](ui-system.md) | done; deployed as director-0.1.0-c39ead50aa | The code (`apps/web/app/app.css`'s tokens) and the plan |
| [unified-director](unified-director.md) | done; deployed as director-0.1.0-2fc313afc3 | architecture/agents.md (roles); architecture/context.md (the system entry); architecture/web-app.md (the Agents page) |
| [v1-roadmap](v1-roadmap.md) | done: phases A to E built, and deploy day's item 10 done | The phase plans above |
| [wake-timers](wake-timers.md) | done | architecture/agents.md (waking later); architecture/tools.md (toolsets: `wake_after`) |
| [warm-cache-hold](warm-cache-hold.md) | done; deployed as director-0.1.0-8bc7d0b742 | architecture/spend.md (before each model call) |
| [web-structure](web-structure.md) | done; deployed as director-0.1.0-b43cea652e | architecture/web-app.md (streams and shared state); README (Check); AGENTS.md (Tests) |
| [wiki-search-and-links](wiki-search-and-links.md) | done; deployed as director-0.1.0-a54dd0a8f0 (schema 71) | architecture/wiki.md (the team wiki, search, links); architecture/database.md (the schema, read connections, triggers); hosting (Sizing the disk); the manual's wiki.md and tools.md |
| [work-queue](work-queue.md) | active: Phases 1 to 3 deployed as director-0.1.0-5e9fcd97cb; leftovers and Phase 4 open (Progress) | architecture/spend.md (the pool, before each call, waiting for money); architecture/agents.md (roles, pausing, tickets); architecture/turns.md (tickets give way, retries and limits); architecture/machines.md (what it has, and when it's free); architecture/web-app.md (Settings, the Agents page); architecture/database.md (triggers); the manual (director/limits, director/tools); README; machines (when it's free) |
| [workspace](workspace.md) | done | architecture/accounts.md; architecture/chat.md; architecture/web-app.md |
| [workspaces-and-tools](workspaces-and-tools.md) | done | architecture/sentinel.md; architecture/machines.md |
| [write-then-run](write-then-run.md) | done; deployed as director-0.1.0-c4c5aed869 | architecture/sentinel.md (write, then run; what it doesn't see); machines (Reviewing) |
