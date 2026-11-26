# One definition per tool

Status: approved 2026-11-26 with every pick as written; being built on branch
`tool-definitions`.

The repo cleanup's Next plans list says adding a tool means editing the `Tool` enum, `TOOLSETS`,
`WRITING_TOOLS`, `SUMMARIES`, a `*_specs` function and the dispatch, and that a mismatch shows
only at run time. This plan checks that claim first. The tests added since catch most mismatches
now. What's left is the number of edits and two gaps no test covers. So this plan is smaller
than the Next plans entry suggests, and its open question 1 asks whether it's worth more than
the checks alone.

## Goal

1. Each tool's facts sit in one row: its name, toolset, summary, whether it writes, and its
   machine name.
2. A toolset without an icon, or a tool marked "reads" that writes, fails `pnpm check`.
3. tools.rs's first comment says what adding a tool takes, and it's true.

These must not change: tool names (stored in chats and in each session's policies), old names
(`RENAMED`), toolset ids (stored in hidden toolsets), machine names in `Op::Run`, the order tools
are offered in, and the `ToolInfo` and `ToolsetInfo` bindings.

Not the goal: changing how tools run, or the turn engine. That ground is the Next plans list's
"Split the chat module".

## What's there now

### Where a tool is named

In crates/directord/src/tools.rs:
- `Tool` (:43) has 21 variants, grouped by how a tool runs. Several names map to one variant:
  `File` covers all five `files_*` tools, and `Wiki` covers six.
- `TOOLSETS` (:759) holds 14 toolsets and their 31 tools, in offer order. Each toolset has an
  id, a label and three flags: `needs_folder`, `hirers_only` and `directors_only`.
- `MEMORY_TOOLSETS` (:892) lists the toolsets a No memory chat hides.
- `RENAMED` (:897) maps 8 old names to new ones, and is kept for good.
- `MACHINE_TOOLS` (:920) gives 7 tools their machine's name. director-machine's
  `file_tools.rs:129` dispatches on those names.
- `specs()` (:1025) calls 14 `*_specs` functions (:1048 to :1827), one per toolset. They hold
  each tool's description and JSON schema.
- `WRITING_TOOLS` (:1827, 17 tools) and `SUMMARIES` (:1849, 31) are arrays whose lengths are
  typed in.
- `offered_specs` (:1974) offers `web_search` only to a team with a search key.
- `Tool::parse` (:2064) has an arm per name. Names it doesn't match fall back to the machine's
  name, through `FileTool`, `StartCall` and `ShellCall::parse`. wiki.rs and notes.rs parse per
  verb, and tools.rs:660 lists which fields each wiki verb takes.

In crates/directord/src/chat/tool_calls.rs:
- `run_tool` (:201) picks out the six machine variants, with each one's `writes`, time limit and
  whether Stop cuts it. Everything else (`_`) goes to the daemon.
- `gate` (:390) lists the same machine variants again.
- `daemon_tool` (:422 to :564) matches every variant with no `_` arm. A new variant is a compile
  error until it has an arm here.
- `machine_tool` (:595 to :620) picks the sentinel's rule for each variant.

Elsewhere:
- **About 20 places in 14 files** key on a tool's name as a string, for one tool's special
  behavior:
  - sentinel.rs:1074 and :1177; sentinel_eval.rs:65 and :481;
  - agent_types.rs:38 `CLAUDE_TOOLS`; compaction.rs:295; chat_store.rs:940;
  - context.rs:254, :410 and :437; chat/prompt.rs:172; chat/prompt_view.rs:173;
  - chat/turn.rs:461; chat/turn_call.rs:399; agents.rs:222;
  - chat/hiring.rs:97 and :273; chat/fanout.rs:57; chat/harness_turn.rs:582.
- **docs/manual/tools.md** names every tool.
- **The web app:**
  - apps/web/app/icons.ts:25 `TOOLSET_ICONS` has no `tasks` entry, so the Tools tab shows the
    wrench fallback for it, and nothing says so.
  - entry-view.tsx:317 links `agents_delegate`'s result to the agent it hired.
  - The bindings carry tool names as plain strings.

### What the tests already catch

- `infos_follow_the_specs_and_say_which_tools_write` (tools.rs:2530) checks:
  - every tool's name, in order, and its writes, against hard-coded lists;
  - that every tool has a summary (`infos()` panics without one);
  - that `WRITING_TOOLS` and `SUMMARIES` name no tool that doesn't exist.
- `every_tool_is_in_exactly_one_toolset_in_offer_order` (:2897) checks that `specs()` and
  `TOOLSETS` agree, both ways and in order.
- `every_tool_is_named_for_its_toolset_and_an_old_name_is_the_tool_named_now` (:2921) checks
  that each name starts with its toolset's id, and that each old name points at a tool.
- `every_spec_is_parseable_by_name` (:3109) checks that `Tool::parse` knows every spec's name.
- `the_manual_holds_to_the_code` (wiki.rs:1585) checks that tools.md names every tool, and that
  each snake_case word in the manual is a tool, an old name or a parameter.
- `daemon_tool`'s match has no `_` arm, so a missing arm is a compile error.

### What they don't

- **A writing tool left out of `WRITING_TOOLS`.** The only guard is the test's hard-coded
  writes list, which whoever adds the tool also writes. The machine tools' `writes` in
  `run_tool` is a second definition, and nothing checks the two agree. The stakes are low:
  `WRITING_TOOLS` only picks the pen or eye icon in the Tools tab (tools-tab.tsx:129). What a
  call does when it runs follows `run_tool`'s definition.
- **A new toolset without an icon.** `tasks` is the case today.
- **A wrong name string** in one of the special cases above. Each special case's behavior has a
  test of its own, and the names can never change.

### What adding a tool takes

Take a daemon tool in an existing toolset, which writes. It takes about 9 edits in 3 files:
1. a `Tool` variant, unless one fits;
2. its spec;
3. its name in `TOOLSETS`;
4. `WRITING_TOOLS` and that array's length;
5. `SUMMARIES` and that array's length;
6. an arm in `Tool::parse`;
7. an arm in `daemon_tool`;
8. its line in tools.md;
9. the hard-coded lists in two tests.

A new toolset adds an entry in `TOOLSETS`, a `*_specs` function and its place in `specs()`, and
an icon. A machine tool adds edits in `MACHINE_TOOLS`, `run_tool`, `gate`, `daemon_tool`'s
`unreachable!` arm, and director-machine.

tools.rs's first comment (:5) lists four of those places.

### How often tools change

17 commits changed the set of tools between 2026-11-14 and 2026-11-20, with most of them from
the 16th to the 19th. None has since. The edit count cost most during that burst, and it will
cost again with the next tool.

## Options and picks

1. **The shape.**
   - **A row per tool for its facts, plus the checks** (my pick). `TOOLS` holds one row per
     tool: name, toolset, summary, whether it writes, and machine name. It replaces
     `TOOLSETS`' tool lists, `WRITING_TOOLS`, `SUMMARIES` and `MACHINE_TOOLS`, along with the
     two typed-in lengths. Specs and `Tool::parse` stay where they are. Adding a tool takes
     about 7 edits, and the facts are one line. That's three commits of about 200 lines.
   - **The checks alone.** Correct the comment, and add the two missing tests (pick 2 and step
     1). That's one commit. Adding a tool still takes about 9 edits, but nothing slips through
     unseen. It's the right pick if you'd rather spend almost nothing here.
   - **The whole tool in its row.** The row above, plus a spec function and a parse function
     per tool. That removes `specs()`' list and the string match in `Tool::parse`, which gets
     adding a tool to about 5 edits. But it moves about 1,000 lines, and the specs, grouped by
     toolset now, are easier to read where they are.
2. **The icon check.**
   - **A test in tools.rs that reads apps/web/app/icons.ts** (my pick). It checks that each
     toolset id is a key of `TOOLSET_ICONS`, the way the manual's test reads tools.md. It's
     about 20 lines.
   - A `ToolsetId` type exported to the bindings, with `TOOLSET_ICONS` as a full `Record`, so
     the typecheck fails instead. Toolset ids would become a Rust enum, which touches
     `TOOLSETS`, `parse_hidden` and the stored settings. MCP toolsets would need a type of their
     own.
   - None: the wrench fallback is harmless.
3. **The special cases keyed by name strings:** left as they are (my pick). A typed `ToolName`
   would make each one a compile-time check. But it touches about 20 places in 14 files, plus
   serde for every stored name, to guard against typos that each special case's own test
   catches already.
4. **The `tasks` toolset's icon:** `ListChecks`, which the Tasks panel already uses
   (right-sidebar.tsx:24).

## Steps

Each step is a commit of about 200 lines or less, on branch `tool-definitions`, reaching `main`
in a pull request. Every step runs `cargo test -p directord tools::`, and the web check where
the web changes. The pull request runs `pnpm check`.

1. **The checks.**
   - A test in tools.rs checks that every toolset has a key in icons.ts's `TOOLSET_ICONS`. It
     fails on `tasks` until icons.ts gets `tasks: ListChecks`.
   - The machine tools' `writes` moves from `run_tool` (tool_calls.rs:201) to a method on
     `Tool`, which is `None` for the daemon's tools. A test parses a call of each tool and
     checks the method against `WRITING_TOOLS`.
   - Two deliberate breakages, each failing a test: drop an icon, and mark `files_read` as
     writing.
2. **A row per tool** (pick 1).
   - `ToolFacts { name, toolset, summary, writes, machine }`, and `const TOOLS: [ToolFacts; 31]`
     in offer order, one line per tool.
   - `TOOLSETS` keeps its ids, labels and flags but loses its tool lists. `WRITING_TOOLS`,
     `SUMMARIES` and `MACHINE_TOOLS` go.
   - `toolset_of`, `infos`, `toolsets`, `machine_name` and `unknown_tool` read `TOOLS`.
   - Tests:
     - `TOOLS` is grouped by toolset, in `TOOLSETS` order.
     - `specs()` gives `TOOLS`' names in the same order.
     - The infos test keeps both of its hard-coded lists, which prove the move changed no
       name, order or writes.
3. **The checklist.**
   - tools.rs's first comment lists what a tool takes:
     - a row in `TOOLS`;
     - a spec in its toolset's `*_specs`;
     - an arm in `Tool::parse`;
     - a variant if none fits, and its arm in `daemon_tool` (a machine's tool: `run_tool` and
       director-machine);
     - its line in docs/manual/tools.md;
     - an icon for a new toolset.
   - The infos test drops its writes list, since the row is now the one place that says it. It
     keeps its name list, which guards against renaming a stored name.
   - docs/ARCHITECTURE.md's "Tools and approvals" says a tool's facts are a row of
     `tools::TOOLS`.

Nothing here needs a deploy. The `tasks` icon shows in the Tools tab with the next release.

## Considered, and left alone

- **A trait per tool, each with its own run.** The run code leans on `Chat`'s internals and the
  review flow in tool_calls.rs. That belongs to "Split the chat module".
- **A macro that writes the enum and the table.** The repo's three macros are small and local.
  One that defines every tool would hide them from rust-analyzer and make the errors worse.
- **One variant per tool.** The enum groups tools by how they run, and the dispatch relies on
  that: `File` covers five tools.
- **Folding `RENAMED` into the rows.** It's history, and a new tool never has an old name.
- **A typed `ToolName`** (pick 3).

## Risks, rollback and what you'll see

- **A reordered row** would change the order new chats are offered tools in. The infos test's
  name list pins the order. Chats under way keep the tools their system entry froze.
- **A wrong writes bit** shows the wrong icon in the Tools tab, and does nothing else.
- **Reading icons.ts from a Rust test** ties directord's tests to the web app's path. Moving
  icons.ts fails the test, and the test's message says why.
- **Rollback:** revert the pull request. There's no migration, and no API or binding changes.
- **What you'll see:** the Tasks toolset gets its icon in Settings → Tools. Nothing else
  changes.

## Open questions (my pick first)

1. The shape: a row per tool for its facts, plus the checks.
2. The icon check: a test in tools.rs that reads icons.ts.
3. The name-string special cases: left as they are.
4. The `tasks` icon: `ListChecks`.

## Progress

- 2026-11-26: drafted from tools.rs, chat/tool_calls.rs and a search of every other file that
  names a tool. Approved the same day with every pick as written.
- 2026-11-26: steps 1 to 3 on branch `tool-definitions` (e27606f, cbad333, db9dc8a), with these
  changes from the steps above:
  - **The rows skip rustfmt** (`#[rustfmt::skip]` on `TOOLS`, the repo's first). rustfmt puts each
    argument of a call on a line of its own once they pass 60 characters, which would make each
    row seven lines.
  - **`infos()` went.** Once `toolsets()` read the rows, only its test called it.
  - **The infos test is now `every_tool_keeps_its_name_and_has_a_short_summary`,** since it no
    longer lists writes.
  - **The checklist names two more places:** `gate`'s list of machine variants, and
    `MOST_DIRECTOR_TOOL_CHARS` (chat/prompt.rs), which a new tool's definition can push past.
  - **Deliberate breakages,** each failing a test: without the `tasks` icon, the icon test fails.
    With `files_read` marked as writing, the writes test fails, and so did the hard-coded writes
    list before step 3.
