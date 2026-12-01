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

"Facts now" names where the plan's result is described today. ARCHITECTURE means
[docs/ARCHITECTURE.md](../docs/ARCHITECTURE.md), by section; README is [README.md](../README.md);
hosting and machines are [docs/hosting.md](../docs/hosting.md) and
[docs/machines.md](../docs/machines.md).

| Plan | Status | Facts now |
| --- | --- | --- |
| [append-only-requests](append-only-requests.md) | done | ARCHITECTURE: The chat (the system prompt is an entry), Providers and models (Claude's thinking) |
| [autopilot](autopilot.md) | done; deployed as director-0.1.0-97df016dff | ARCHITECTURE: The sentinel (Autopilot) |
| [chat-attachments](chat-attachments.md) | done; deployed as director-0.1.0-7386cdb7fd | ARCHITECTURE: The chat (Files), Providers and models (Files), Security and access (files attached to chats), The web app; README; hosting (backups) |
| [chat-split](chat-split.md) | done; deployed as director-0.1.0-f57a9146b1 | ARCHITECTURE: The chat (the three areas); `chat.rs`'s first comment and its shape test |
| [cheap-compaction](cheap-compaction.md) | done; deployed as director-0.1.0-be1a138f13 | ARCHITECTURE: The chat (compaction) |
| [ci-releases](ci-releases.md) | done; deployed as director-0.1.0-021b1c3950. Three checks wait: reusing machine builds, a Mac's download, release-linux.ps1 on the Windows PC | hosting (On a Linux server); machines (Getting the program) |
| [cleanup](cleanup.md) | done; deployed 2026-11-19 as director-0.1.0-08b6b987b1 | Each doc as it lands; this run restructured ARCHITECTURE and split the README |
| [collapse-migrations](collapse-migrations.md) | done; deployed as director-0.1.0-8617e4f5f1 (schema 67, unchanged) | AGENTS.md (Don't touch); hosting (Schema versions); `crates/directord/schema.sql` |
| [compaction-warnings](compaction-warnings.md) | done; deployed with cheap-compaction | ARCHITECTURE: The chat (the context window) |
| [corners](corners.md) | done | ARCHITECTURE: The web app (Settings, A curved screen) |
| [direct-providers](direct-providers.md) | done | ARCHITECTURE: Providers and models |
| [director-chat](director-chat.md) | done | ARCHITECTURE: The chat, Turns |
| [director-chats](director-chats.md) | done | ARCHITECTURE: Agents (allowance), The chat (star, archive, delete); README |
| [director-rename](director-rename.md) | done | ARCHITECTURE: Agents |
| [foreman](foreman.md) | done | ARCHITECTURE: Agents, Ledger |
| [harness-core](harness-core.md) | done | ARCHITECTURE: The chat (system entry, compaction), Turns (retries, limits) |
| [hire-asks](hire-asks.md) | done; deployed as director-0.1.0-008e447889 | ARCHITECTURE: The chat (a manager's notes), Tools and approvals (deny) |
| [hire-new-folder](hire-new-folder.md) | done | ARCHITECTURE: Agents (hiring); docs/machines.md (New folder) |
| [host-load-and-tenancy](host-load-and-tenancy.md) | done | ARCHITECTURE: Turns (event streams), Security and access; docs/hosting.md (the load line) |
| [http-tests](http-tests.md) | done; merged as aaf3cb2, deployed with director-0.1.0-7ef1364a16 | AGENTS.md (Tests); http.rs's test_support and the wildcard test |
| [install-own-user](install-own-user.md) | active | docs/machine-isolation.md (On Linux: one command); machines (Running it as its own user) |
| [machine-downloads](machine-downloads.md) | done | docs/machines.md (Getting the program) |
| [machine-self-update](machine-self-update.md) | done | ARCHITECTURE: Machines; docs/machines.md (Updating it) |
| [machine-trust](machine-trust.md) | done | ARCHITECTURE: Machines, Security and access; docs/machines.md (The lock); README (Passkeys) |
| [machines-as-supply](machines-as-supply.md) | done | ARCHITECTURE: Machines; docs/machines.md (Models on a machine) |
| [managed-deployment](managed-deployment.md) | done, except deploy day's item 10 (the first invite), which waits for the owner | docs/hosting.md (On a Linux server, backups); ARCHITECTURE: Turns (stopping the daemon) |
| [markdown-rendering](markdown-rendering.md) | done | ARCHITECTURE: The web app |
| [mcp-on-machines](mcp-on-machines.md) | done | ARCHITECTURE: Machines, Tools and approvals; docs/machines.md (MCP servers) |
| [message-actions](message-actions.md) | done | ARCHITECTURE: The chat (versions and branches), The web app; README |
| [model-picker](model-picker.md) | done | ARCHITECTURE: Providers and models (pins), The web app |
| [model-picking](model-picking.md) | done | ARCHITECTURE: Tools and approvals (the `models` toolset) |
| [model-visibility](model-visibility.md) | done | ARCHITECTURE: Providers and models |
| [notifications](notifications.md) | done; deployed as director-0.1.0-d17acb7a1f; a test push reached the Mac and the iPhone | ARCHITECTURE: Notifications; README; hosting |
| [openai-responses](openai-responses.md) | done | ARCHITECTURE: Providers and models |
| [openrouter-supply](openrouter-supply.md) | done; the cleanup run cut it to a balance and key panel in Settings → Providers | ARCHITECTURE: Providers and models |
| [organizations-and-machines](organizations-and-machines.md) | done | ARCHITECTURE: Accounts, orgs, teams, keys; Machines; docs/hosting.md; docs/machines.md |
| [ownership-by-type](ownership-by-type.md) | done; deployed as director-0.1.0-3807e674c2 | ARCHITECTURE: Security and access (an id from outside); `chat/owned.rs`, `machines/own.rs` |
| [polish-run](polish-run.md) | done | README; ARCHITECTURE: Retired (the desktop app) |
| [prompt-layers](prompt-layers.md) | done; deployed as director-0.1.0-15a1fd6321 | ARCHITECTURE: The chat (the system entry) |
| [providers-and-tool-policy](providers-and-tool-policy.md) | done | ARCHITECTURE: Tools and approvals, Accounts, orgs, teams, keys (keys), Providers and models |
| [read-connections](read-connections.md) | active | architecture/database.md (read connections, indexes for spend); architecture/spend.md (the ledger); hosting (the load line) |
| [reply-length](reply-length.md) | done | ARCHITECTURE: Providers and models |
| [repo-cleanup](repo-cleanup.md) | done; open question 9 answered 2026-11-28 (yes), and collapse-migrations used it | AGENTS.md (Landing); README (prerequisites); hosting (releases and tags, rollback); machines (The lock, Running it as its own user, Python and the terminal); `.github/workflows/` |
| [restart-gap](restart-gap.md) | done | ARCHITECTURE: Turns (stopping the daemon); docs/hosting.md (upgrades) |
| [robust-tools](robust-tools.md) | done, except the real Tavily search, which waits for the owner's OK | ARCHITECTURE: Tools and approvals, Machines; docs/machines.md |
| [scheduled-agents](scheduled-agents.md) | done; deployed as director-0.1.0-7ef1364a16 (schema 67) | ARCHITECTURE: Principles (8), Agents (Scheduled runs), Notifications; README; the manual's limits.md |
| [security-gaps](security-gaps.md) | done; deployed as director-0.1.0-73f1844db5 | ARCHITECTURE: The sentinel (what it doesn't see), Security and access, The lock; hosting (cookies, HSTS, nginx); machines (Reviewing, Protected names, The lock) |
| [self-fix-loop](self-fix-loop.md) | done through step 5; step 7, the paid run, waits for the owner's OK | ARCHITECTURE: Agents (the team wiki's `director/self-fix`) |
| [settings-overhaul](settings-overhaul.md) | done | ARCHITECTURE: The web app (Settings) |
| [shared-machine-models](shared-machine-models.md) | done; deployed in the super-agent build (its own Status line, not edited, says not deployed) | ARCHITECTURE: Machines (sharing models); docs/machines.md |
| [sign-in-anywhere](sign-in-anywhere.md) | done; deployed as director-0.1.0-fd67d371c3 | README (Passkeys); ARCHITECTURE: Security and access (Signing in anywhere); hosting (Mail); machines (The lock) |
| [stop-cancels-the-call](stop-cancels-the-call.md) | done | ARCHITECTURE: Turns |
| [storage-limits](storage-limits.md) | done; deployed as director-0.1.0-c413242976 | ARCHITECTURE: Accounts, orgs, teams, keys (Storage); hosting (disk) |
| [streaming-and-parity](streaming-and-parity.md) | done | ARCHITECTURE: Providers and models |
| [subscription-workers](subscription-workers.md) | done | ARCHITECTURE: Machines (harnesses); docs/machines.md (Claude Code and Codex) |
| [summaries](summaries.md) | done; deployed as director-0.1.0-b5c3361db4; the live runs' prompt fixes followed in their own pull requests | ARCHITECTURE: The chat (Titles and labels); README (`DIRECTOR_SUMMARY_MODEL`) |
| [superagent](superagent.md) | done | ARCHITECTURE: Agents, Tools and approvals, The chat (recall) |
| [team-view](team-view.md) | done; deployed as director-0.1.0-74833ea788 | ARCHITECTURE: Agents (the team API, re-briefing with a model), The chat (archive any agent, `call_ms`), Tools and approvals (`tasks`, `screen_nanos`), The web app |
| [the-company](the-company.md) | done | ARCHITECTURE: Tools and approvals (asks go up), Agents |
| [thinking-levels](thinking-levels.md) | done | ARCHITECTURE: Providers and models |
| [tool-call-duration](tool-call-duration.md) | done | The code (`duration_ms` on a tool result, migration 14) and the plan |
| [tool-definitions](tool-definitions.md) | done; deployed as director-0.1.0-175d6ce348 | ARCHITECTURE: Tools and approvals (`tools::TOOLS`); tools.rs's first comment (adding a tool) |
| [ui-overhaul](ui-overhaul.md) | done; deployed as director-0.1.0-7510e27b4d; the walk has gaps (sign-in pages, Safari) | The code (`apps/web/app/themes.ts`, `theme-check.ts`, `styles/`) and the plan |
| [ui-polish](ui-polish.md) | done | ARCHITECTURE: The web app |
| [ui-system](ui-system.md) | done; deployed as director-0.1.0-c39ead50aa | The code (`apps/web/app/app.css`'s tokens) and the plan |
| [unified-director](unified-director.md) | done; deployed as director-0.1.0-2fc313afc3 | ARCHITECTURE: Agents, The chat (the system entry), The web app (the Agents page) |
| [v1-roadmap](v1-roadmap.md) | done: phases A to E built, with deploy day's item 10 still waiting | The phase plans above |
| [wake-timers](wake-timers.md) | done | ARCHITECTURE: Agents (waking later), Tools and approvals (`wake`) |
| [web-structure](web-structure.md) | done; deployed as director-0.1.0-b43cea652e | ARCHITECTURE: The web app (its streams and shared state); README (checks); AGENTS.md (Tests) |
| [workspace](workspace.md) | done | ARCHITECTURE: Accounts, orgs, teams, keys; The chat; The web app |
| [workspaces-and-tools](workspaces-and-tools.md) | done | ARCHITECTURE: Tools and approvals (the sentinel), Machines |
| [write-then-run](write-then-run.md) | active | ARCHITECTURE: The sentinel (Write, then run; what it doesn't see) |
