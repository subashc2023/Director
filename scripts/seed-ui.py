#!/usr/bin/env python3
"""Sample agents for looking at the web UI: a Director, two managers and three workers, with
their model calls, tool results (some failed, one denied, one waiting for a decision), reviews,
tasks, briefs and reports.

For a fresh data folder only, after the first account is made there:

    DIRECTOR_ADDR=127.0.0.1:7791 DIRECTOR_DATA_DIR=/tmp/director-ui cargo run -p directord
    # open http://127.0.0.1:7791, create the account, stop the daemon, then:
    python3 scripts/seed-ui.py /tmp/director-ui/director.db

It writes rows straight into the database, so it is tied to the schema in crates/directord/src/db.rs
and refuses a database that already has chats. Never point it at a real data folder.
"""
import datetime
import json
import sqlite3
import sys

if len(sys.argv) != 2:
    sys.exit(__doc__)
db = sqlite3.connect(sys.argv[1], timeout=10)
if db.execute("SELECT COUNT(*) FROM chat_sessions").fetchone()[0] > 0:
    sys.exit("This database already has chats: seed a fresh data folder.")
if db.execute("SELECT COUNT(*) FROM users").fetchone()[0] == 0:
    sys.exit("Create the first account in the web UI, then run this.")
# The chats are the first account's, and its first team's when it has one.
USER = db.execute("SELECT MIN(id) FROM users").fetchone()[0]
TEAM = db.execute("SELECT MIN(id) FROM teams").fetchone()[0]
base = datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(minutes=13)
def at(sec): return (base + datetime.timedelta(seconds=sec)).strftime('%Y-%m-%dT%H:%M:%S.') + f"{int((sec%1)*1000):03d}Z"
S = "anthropic/claude-sonnet-4.5"; H = "anthropic/claude-haiku-4.5"
sessions = [
 (1, "Ship the 0.2 release", S, "foreman", None, [], None, None),
 (2, "Release notes", S, "manager", 1, ["/Users/sam/dev/harbor"], None, None),
 (3, "Draft the changelog", H, "worker", 2, ["/Users/sam/dev/harbor"], None, None),
 (4, "Check every link in the docs", H, "worker", 2, ["/Users/sam/dev/harbor"], None, None),
 (5, "Docs site", S, "manager", 1, ["/Users/sam/dev/harbor-docs"], None, None),
 (6, "Fix broken anchors", H, "worker", 5, ["/Users/sam/dev/harbor-docs"], at(600), None),
]
tasks = {
 1: [{"title":"Write the release notes","status":"working","agent":2,"note":None},{"title":"Update the docs site","status":"done","agent":5,"note":"Anchors fixed, build is green"},{"title":"Tag and publish 0.2","status":"pending","agent":None,"note":None},{"title":"Post to the forum","status":"dropped","agent":None,"note":"Not this release"}],
 2: [{"title":"Draft the changelog","status":"done","agent":3,"note":None},{"title":"Check every link","status":"working","agent":4,"note":"212 of 340 checked"},{"title":"Merge into RELEASE.md","status":"pending","agent":None,"note":None}],
 3: [{"title":"Read merged pull requests","status":"done","agent":None,"note":None},{"title":"Group changes by area","status":"done","agent":None,"note":"Server, web, machines"}],
 5: [{"title":"Fix broken anchors","status":"done","agent":6,"note":None},{"title":"Rebuild the site","status":"done","agent":None,"note":None}],
}
for (id, title, model, role, parent, folders, archived, _) in sessions:
    db.execute("INSERT INTO chat_sessions (id,user_id,title,model,provider,team_id,role,parent_id,folders,archived_at,tasks,created_at,updated_at,budget_nanos) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        (id,USER,title,model,"openrouter",TEAM,role,parent,json.dumps(folders),archived,json.dumps(tasks[id]) if id in tasks else None,at(-5),at(700),5_000_000_000 if id==1 else 1_000_000_000))
last = {}
def add(session, kind, sec, **c):
    cols = dict(session_id=session, kind=kind, created_at=at(sec), parent_id=last.get(session), team_id=TEAM, **c)
    q = f"INSERT INTO chat_entries ({','.join(cols)}) VALUES ({','.join('?'*len(cols))})"
    last[session] = db.execute(q, tuple(cols.values())).lastrowid
    return last[session]
def user(s, sec, text, frm=None): add(s, "user", sec, text=text, from_session_id=frm)
def reply(s, sec, text, calls=(), model=None, ms=2400, cost=9_400_000, pin=18400, pout=620, thinking=None):
    add(s, "assistant", sec, text=text, tool_calls=json.dumps([{"id":i,"name":n,"arguments":json.dumps(a)} for (i,n,a) in calls]), model=model or (S if s in (1,2,5) else H), provider="openrouter", cost_nanos=cost, prompt_tokens=pin, completion_tokens=pout, cached_tokens=int(pin*0.8), call_ms=ms, thinking=thinking)
def result(s, sec, cid, tool, text, err=0, ms=180): add(s, "tool_result", sec, text=text, tool_call_id=cid, tool_name=tool, is_error=err, duration_ms=ms)
def review(s, sec, cid, tool, args, stage, verdict, risk=None, p=None, model=None, cost=0, screen=None, ms=240, reason="ok"):
    db.execute("INSERT INTO tool_reviews (session_id,call_id,tool_name,arguments,team_id,stage,verdict,risk,reason,screen_p,model,cost_nanos,screen_nanos,ms,created_at,summary) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        (s,cid,tool,json.dumps(args),TEAM,stage,verdict,risk,reason,p,model,cost,screen,ms,at(sec),reason))

# 1: the Director
user(1, 0, "Cut the 0.2 release of harbor: write the release notes from the merged pull requests, check every link in the docs, fix what's broken, then tag and publish. Keep it under $5.")
reply(1, 4, "I'll split this between the two projects.", [("d1","tasks_update",{"tasks":[{"title":"Write the release notes"},{"title":"Update the docs site"},{"title":"Tag and publish 0.2"}]}),("d2","agents_delegate",{"to":"manager","folder":"/Users/sam/dev/harbor","title":"Release notes","brief":"Write RELEASE.md for 0.2 from the merged pull requests since v0.1.4. Group by area. Check every link."}),("d3","agents_delegate",{"to":"manager","folder":"/Users/sam/dev/harbor-docs","title":"Docs site","brief":"Find and fix broken anchors, then rebuild the site."})], thinking="The user wants a release cut. Two folders are involved, so two managers. The publish step waits on both.", ms=5100, cost=31_200_000, pin=24100, pout=910)
result(1, 5, "d1", "tasks_update", "3 tasks.", ms=12)
result(1, 7, "d2", "agents_delegate", "Briefed manager #2 (Release notes).", ms=1400)
result(1, 9, "d3", "agents_delegate", "Briefed manager #5 (Docs site).", ms=1250)
reply(1, 12, "Both managers are briefed. I'll wait for their reports.", [("d4","wake_after",{"minutes":5,"note":"Check on the release notes"})], ms=1800, cost=6_100_000)
result(1, 13, "d4", "wake_after", "Timer set for 5 minutes.", ms=9)
# 2: Release notes manager
user(2, 10, "Brief from director #1 (Ship the 0.2 release):\n\nWrite RELEASE.md for 0.2 from the merged pull requests since v0.1.4. Group by area. Check every link.", frm=1)
reply(2, 16, "", [("m1","shell_run",{"command":"git log v0.1.4..HEAD --merges --oneline | wc -l"}),("m2","files_read",{"path":"RELEASE.md"}),("m3","files_read",{"path":"docs/changelog/0.1.4.md","lines":"1-80"})], ms=3900, cost=22_800_000)
review(2, 16.5, "m1", "shell_run", {"command":"git log"}, "screen", "allow", p=0.03, model="google/gemini-3.8-flash", cost=41_000, screen=41_000, ms=210)
result(2, 18, "m1", "shell_run", "      47\n", ms=640)
result(2, 18.5, "m2", "files_read", "files_read: RELEASE.md: no such file", err=1, ms=14)
result(2, 19, "m3", "files_read", "# 0.1.4\n\n- Machines: self-update...", ms=22)
reply(2, 24, "47 merges. I'll hand the changelog and the link check to two workers.", [("m4","tasks_update",{"tasks":[{"title":"Draft the changelog"},{"title":"Check every link"},{"title":"Merge into RELEASE.md"}]}),("m5","agents_delegate",{"to":"worker","title":"Draft the changelog","model":"anthropic/claude-haiku-4.5","brief":"List merged PRs since v0.1.4 and group them by area: server, web, machines."}),("m6","agents_delegate",{"to":"worker","title":"Check every link in the docs","model":"anthropic/claude-haiku-4.5","brief":"Check every link under docs/. Report the broken ones with file and line."}),("m7","agents_delegate",{"to":"worker","title":"Proofread","model":"openai/gpt-9-nano","brief":"Proofread."})], ms=4700, cost=27_500_000)
result(2, 25, "m4", "tasks_update", "3 tasks.", ms=11)
result(2, 27, "m5", "agents_delegate", "Briefed worker #3 (Draft the changelog).", ms=1300)
result(2, 29, "m6", "agents_delegate", "Briefed worker #4 (Check every link in the docs).", ms=1280)
result(2, 30, "m7", "agents_delegate", "agents_delegate: no model named openai/gpt-9-nano is offered to this team", err=1, ms=40)
# 3: changelog worker
user(3, 28, "Brief from manager #2 (Release notes):\n\nList merged PRs since v0.1.4 and group them by area: server, web, machines.", frm=2)
reply(3, 33, "", [("w1","shell_run",{"command":"gh pr list --state merged --search 'merged:>2026-10-01' --json number,title,labels --limit 100"}),("w2","files_read",{"path":"docs/ARCHITECTURE.md","lines":"1-40"})], ms=2100, cost=1_900_000, pin=9100, pout=210)
review(3, 33.4, "w1", "shell_run", {"command":"gh pr list"}, "review", "allow", "low", p=0.41, model="anthropic/claude-sonnet-4.5", cost=3_900_000, screen=38_000, ms=1900, reason="Reads the pull request list.")
result(3, 38, "w1", "shell_run", "[{\"number\":212,...}]", ms=3100)
result(3, 38.4, "w2", "files_read", "# Architecture\n...", ms=18)
reply(3, 44, "", [("w3","llm_map",{"model":"anthropic/claude-haiku-4.5","prompt":"Which area does this pull request change: server, web or machines? Answer with one word.","items":47}),("w4","files_write",{"path":"notes/changelog-draft.md","content":"# 0.2\n\n## Server\n..."})], ms=2600, cost=2_300_000, pin=14200, pout=380)
review(3, 44.5, "w4", "files_write", {"path":"notes/changelog-draft.md"}, "screen", "allow", p=0.08, model="google/gemini-3.8-flash", cost=39_000, screen=39_000, ms=190)
result(3, 71, "w3", "llm_map", "llm_map: 3 of 47 items failed: the model returned no text (items 12, 30, 41)", err=1, ms=26400)
result(3, 72, "w4", "files_write", "Wrote notes/changelog-draft.md (2.1 KB).", ms=31)
reply(3, 78, "", [("w5","llm_map",{"model":"anthropic/claude-haiku-4.5","prompt":"Which area does this pull request change: server, web or machines? Answer with one word.","items":3})], ms=1500, cost=1_200_000)
result(3, 86, "w5", "llm_map", "3 of 3 done.", ms=7600)
reply(3, 92, "Draft done: notes/changelog-draft.md. 19 server, 21 web, 7 machines.", ms=2200, cost=1_700_000)
user(2, 94, "Report from worker #3 (Draft the changelog):\n\nDraft done: notes/changelog-draft.md. 19 server, 21 web, 7 machines.", frm=3)
# 4: link checker, held on an approval
user(4, 30, "Brief from manager #2 (Release notes):\n\nCheck every link under docs/. Report the broken ones with file and line.", frm=2)
reply(4, 36, "", [("l1","shell_run",{"command":"grep -rhoE 'https?://[^ )]+' docs | sort -u | wc -l"}),("l2","web_fetch",{"url":"https://harbor.example.test/docs/install"})], ms=1900, cost=1_500_000, pin=8800, pout=190)
review(4, 36.3, "l1", "shell_run", {"command":"grep"}, "screen", "allow", p=0.02, model="google/gemini-3.8-flash", cost=36_000, screen=36_000, ms=180)
result(4, 39, "l1", "shell_run", "     340\n", ms=410)
result(4, 52, "l2", "web_fetch", "web_fetch: harbor.example.test: the request took over 10 seconds", err=1, ms=10020)
reply(4, 58, "One site timed out. I'll check the rest in a loop.", [("l3","shell_run",{"command":"for u in $(cat /tmp/links.txt); do curl -sS -o /dev/null -w '%{http_code} %{url_effective}\\n' --max-time 8 \"$u\"; done > /tmp/link-status.txt"})], ms=2300, cost=1_800_000)
review(4, 58.6, "l3", "shell_run", {"command":"curl loop"}, "review", "deny", "high", p=0.83, model="anthropic/claude-sonnet-4.5", cost=4_400_000, screen=40_000, ms=2300, reason="Requests 340 outside addresses from this machine.")
result(4, 61, "l3", "shell_run", "Denied by the sentinel: requests 340 outside addresses from this machine. Ask your manager.", err=1, ms=0)
reply(4, 66, "The loop was denied. I'll try the first 20.", [("l5","shell_run",{"command":"head -20 /tmp/links.txt | xargs -n1 curl -sS -o /dev/null -w '%{http_code}\\n' --max-time 8"})], ms=1700, cost=1_400_000)
review(4, 66.5, "l5", "shell_run", {"command":"curl batch"}, "unreviewed", "ask_user", ms=0, reason="No sentinel model is set.")
user(2, 67, "Ask from worker #4 (Check every link in the docs), hired by manager #2 (Release notes): it waits for a decision on shell_run {\"command\":\"head -20 /tmp/links.txt | xargs -n1 curl ...\"} on this computer in /Users/sam/dev/harbor.\nWhy it asks: the call is reviewed before it runs, and no review could be made.", frm=4)
# 5: docs site manager and its archived worker
user(5, 11, "Brief from director #1 (Ship the 0.2 release):\n\nFind and fix broken anchors, then rebuild the site.", frm=1)
reply(5, 18, "", [("s1","agents_delegate",{"to":"worker","title":"Fix broken anchors","brief":"Run the anchor check and fix each broken anchor."}),("s2","wiki_read",{"page":"docs-site/build"})], ms=3300, cost=19_900_000)
result(5, 20, "s1", "agents_delegate", "Briefed worker #6 (Fix broken anchors).", ms=1310)
result(5, 20.5, "s2", "wiki_read", "# Building the docs site\n\n`pnpm docs:build`...", ms=16)
user(6, 19, "Brief from manager #5 (Docs site):\n\nRun the anchor check and fix each broken anchor.", frm=5)
reply(6, 25, "", [("a1","shell_run",{"command":"pnpm docs:anchors"}),("a2","files_read",{"path":"docs/install.md"})], ms=2000, cost=1_600_000)
review(6, 25.3, "a1", "shell_run", {"command":"pnpm docs:anchors"}, "rule", "deny", ms=0, reason="pnpm isn't on this machine's allowed commands.")
result(6, 26, "a1", "shell_run", "Denied by the sentinel's rules.", err=1, ms=0)
result(6, 26.5, "a2", "files_read", "# Install\n...", ms=15)
reply(6, 33, "", [("a3","files_edit",{"path":"docs/install.md","old":"(#set-up)","new":"(#setup)"}),("a4","files_edit",{"path":"docs/machines.md","old":"(#the-lock-1)","new":"(#the-lock)"})], ms=2400, cost=1_900_000)
review(6, 33.4, "a3", "files_edit", {"path":"docs/install.md"}, "screen", "allow", p=0.05, model="google/gemini-3.8-flash", cost=37_000, screen=37_000, ms=200)
result(6, 35, "a3", "files_edit", "Edited docs/install.md.", ms=28)
result(6, 35.5, "a4", "files_edit", "Edited docs/machines.md.", ms=26)
reply(6, 41, "Fixed 2 anchors: install.md, machines.md.", ms=1500, cost=1_200_000)
user(5, 43, "Report from worker #6 (Fix broken anchors):\n\nFixed 2 anchors: install.md, machines.md.", frm=6)
reply(5, 50, "", [("s3","shell_run",{"command":"pnpm docs:build"})], ms=2700, cost=14_800_000)
review(5, 50.5, "s3", "shell_run", {"command":"pnpm docs:build"}, "review", "allow", "medium", p=0.52, model="anthropic/claude-sonnet-4.5", cost=4_100_000, screen=39_000, ms=2100, reason="Builds the site in its own folder.")
result(5, 95, "s3", "shell_run", "build complete in 41.8 s\n0 broken anchors\n", ms=42100)
reply(5, 96, "", [("s4","tasks_update",{"tasks":[{"title":"Fix broken anchors","status":"done"},{"title":"Rebuild the site","status":"done"}]})], ms=1900, cost=9_800_000)
result(5, 97, "s4", "tasks_update", "2 tasks.", ms=10)
reply(5, 102, "Docs site: 2 anchors fixed, build is green.", ms=2500, cost=13_700_000)
user(1, 104, "Report from manager #5 (Docs site):\n\nDocs site: 2 anchors fixed, build is green.", frm=5)
add(1, "notice", 105, text="The release notes' link check waits for you.")
reply(1, 112, "## Where the release stands\n\nThe **docs site** is done; the **release notes** wait on one approval.\n\n| Part | Owner | State |\n| --- | --- | --- |\n| Changelog draft | Worker #3 | Done: 47 changes |\n| Link check | Worker #4 | Waits for you |\n| Docs site | Manager #5 | Done |\n\n1. Approve the link check's first batch.\n2. I'll merge the draft into `RELEASE.md`.\n3. Then tag and publish:\n\n```bash\ngit tag v0.2.0 && git push origin v0.2.0\n```\n\n> Spend so far is well under the $5 limit.", ms=6200, cost=38_600_000, pin=31200, pout=1240, thinking="Docs are done. The link checker is blocked on an approval the user must give. Summarize as a table and list the next steps.")
for s, head in last.items(): db.execute("UPDATE chat_sessions SET head_id=? WHERE id=?", (head, s))
db.execute("UPDATE chat_sessions SET awaiting_call_id='l5' WHERE id=4")
db.commit()
entries, reviews = (db.execute(f"SELECT COUNT(*) FROM {table}").fetchone()[0] for table in ("chat_entries", "tool_reviews"))
print(f"Seeded {len(sessions)} agents, {entries} entries and {reviews} reviews.")
