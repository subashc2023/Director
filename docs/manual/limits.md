# Budgets and limits

## Budgets

An agent's budget caps what its tree spends: its own model calls and their reviews, and every
agent's below it. You give a hire its budget with agents_delegate's budget_usd, at most your own;
agents_overview shows what is left of yours. Before each model call, the most it could cost is
checked against what is left of the chat's budget and of every budget above it. A call that
doesn't fit isn't made: the chat pauses until the user raises the budget and writes again, or,
when calls in flight only hold the rest, until they land. A plain chat has no budget.

## Limits

- Agents: at most 3 levels below the foreman, and at most 100 turns started by agents' messages in
  a tree since the user last wrote in it.
- A user message is at most 20,000 characters, and so is a report; a longer report is cut, saying
  how much.
- Instruction files (`AGENTS.md` or `CLAUDE.md` in a chat's folders and their parents): at most
  32,000 characters each and 64,000 in all go into the prompt, cut with a marker.
- The wiki, agent types and skills: director/wiki, director/agent-types and director/skills.
- Each tool's description gives its own limits, such as how many lines files_read shows.
