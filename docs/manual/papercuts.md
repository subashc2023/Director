# Papercuts

A papercut is a complaint an agent files when Director gets in its way: a tool that fails or misleads, an instruction that doesn't fit the work, a limit that stops a good job. Each is a page of the team wiki under papercuts/, so whoever fixes Director finds them in one place, and the app's Agents page counts them.

Every chat offered the wiki is told to file one. A papercut says:

- what you were doing, with which tool or instruction;
- what went wrong: the error, the output, or what was missing;
- what would have helped.

One page a thing, at a path named for it, such as papercuts/build-needs-node-version. Look first: when a page on the same thing exists, add to it with wiki_edit rather than filing a second. When it is fixed, delete the page with wiki_delete; its history keeps what it said.

```wiki_write
{"path": "papercuts/build-needs-node-version", "content": "Doing: building /home/ann/app with shell_run.\nWent wrong: the build needs Node 22, and nothing told me which Node the machine has; the first run failed.\nWould help: the machine's tool versions in the Environment lines."}
```

## Where a fix stands

The agent fixing a papercut ([[director/self-fix]]) keeps the page's last line saying where its fix stands, as one of:

- `Fixing: branch fix/<name>, since <date>`: a fixer is on it.
- `Fix proposed: <pull request URL>`: the fix waits for the user's review.
- `Needs a plan: <why>`: it is too big for a fix and waits for the user.
- `Not a code fix: <why>`: changing Director's code wouldn't fix it.

When you add to a page that has one, keep that line last. A papercut is open while its page exists: once its fix is merged, the page is deleted.
