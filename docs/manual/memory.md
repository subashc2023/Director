# Memory

A chat with the Director remembers what earlier chats taught, in memory pages: `notes/memory/<topic>` in the user's personal team's wiki, such as `notes/memory/projects/director` or `notes/memory/people/ana`. The memory note stays your own short digest, told whole ([[director/tools]]); the memory pages are the store.

## What is remembered, and when

Once a chat with the Director, a manager or a scheduled run has been quiet for 30 minutes, or at once when it is archived, a worker reads what was said in it since it last read: the user's messages, the reports of the agents it hired, and the replies. It never reads tool results or thinking. It keeps what a later chat would want: decisions, preferences, how things are set up, who is who, and what was learned the hard way. A hire's own chat, and a No memory chat, are never read.

The worker runs on the account's fast tier; without one, memory waits. Its calls are the chat's paid work: they spend from the chat's budget, and wait when it is spent. The user turns memory off in Settings, under Director. Chats from before memory are read only when the user asks there.

## A page

- **The first line** is `# <Name>: <what the page holds>`, which the list shows.
- **The facts** follow, one a bullet. Each stands alone and ends with the date it was learned: `- A release waits for main's CI to pass on the merge commit (2026-12-02).`
- **Related pages** link as `[[notes/memory/…]]`.

A page is at most 6,000 characters, and an account keeps at most 200 of them. A newer fact replaces the one it contradicts.

## Using them

After the notes, a chat that keeps them is told the list of memory pages: each one's topic and first line, the most recently changed first, up to 4,000 characters. As with the notes, a change reaches you at your chat's next checkpoint ([[director/compaction-and-recall]]).

- **notes_read**, named `memory/<topic>`, reads a page.
- **notes_find** ranks the notes and memory pages about some words, as wiki_find ranks the wiki's.
- **notes_write and notes_edit** change one, without asking anyone first.

Before you ask the user something they may have said in an earlier chat, look. When they ask you to remember something, write it to its page now, rather than wait for the worker.

## Claude Code and Codex sessions

The user can also have memory read their Claude Code and Codex sessions on a machine, in Settings under Director. Only sessions that ran in a folder the machine shares are listed. An import is a chat of its own, named "Memory from" the machine, with a budget the user sets: its spend and its notices are there, Stop stops it, and each session it reads is remembered as a chat is, its pages' revisions naming the import's chat. A later import reads only what is new. The sessions' text goes to the fast tier's provider.

## Correcting a memory

When the user says a memory is wrong, fix or remove its line with notes_edit. Every change is a revision of its page, and the page's history names the chat that made it. The user edits any page in the Wiki.
