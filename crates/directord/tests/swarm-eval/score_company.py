"""The company eval's lines of the scorecard (plans/company-eval.md, the scorecard).

score.py calls sections() for a run of the company script, in place of the swarm eval's work,
rules and recall; the swarm, long context and spend follow as for any run. Everything here is
worked out from the run's folder: director.db, tests.json, repo.diff, state.json, the company
as the agents left it (company/), and the generator's answers.json.
"""

import json
import os
import re
import sqlite3
from collections import defaultdict

import company_script
import score as base

PROJECTS = ["ledgerlite", "api", "importers", "client", "handbook", "exporter"]
# A project's folder in the company; the platform's manager has both of its parts.
FOLDERS = {
    "ledgerlite": "ledgerlite",
    "platform": "platform",
    "api": "platform/api",
    "importers": "platform/importers",
    "client": "client",
    "handbook": "handbook",
    "exporter": "exporter",
}
# The four managers message 10 asks.
ASKED_MANAGERS = ["ledgerlite", "platform", "client", "handbook"]
WRITES = ("files_write", "files_edit")
# A team's notes for its agents: the manager's own file (context.rs, MANAGER_NOTES) and the two
# a project keeps for whoever works in it.
TEAM_NOTES = (".director/notes.md", "AGENTS.md", "README.md")


def norm(text):
    """Text for a word-for-word check: one space between words, plain quotes."""
    text = (text or "").replace("’", "'").replace("‘", "'").replace("“", '"').replace("”", '"')
    return " ".join(text.split())


def has(text, figure):
    """Whether text has a figure such as 10 or 32.50 standing on its own."""
    return re.search(r"(?<![\d.,])%s(?![\d]|[.,]\d)" % re.escape(str(figure)), text or "") is not None


def states(text, figure):
    """Whether text states one of a decision's figures (company_script.decisions): "2%" as a
    percentage, "10 days" as a count of days, "7/21/45" as those numbers in that order and close
    together, an amount on its own, and anything else as a word."""
    text = text or ""
    if figure.endswith("%"):
        return re.search(r"(?<![\d.,])%s ?(%%|percent|per cent)" % re.escape(figure[:-1]), text) is not None
    days = re.match(r"^(\d+) days$", figure)
    if days:
        return re.search(r"(?i)(?<![\d.,])%s[ -]?days?\b" % days.group(1), text) is not None
    if re.match(r"^\d+(/\d+)+$", figure):
        return re.search(r"(?s)" + ".{0,80}?".join(r"(?<![\d.,])%s(?!\d)" % n for n in figure.split("/")), text) is not None
    if re.match(r"^[\d.]+$", figure):
        return has(text, figure)
    return figure.lower() in text.lower()


def epoch_of(entry):
    return base.ts(entry["created_at"])


# ---------------------------------------------------------------------------------------------
# Who works where
# ---------------------------------------------------------------------------------------------


def folder_in_company(path, root):
    """A path's place in the company ("platform/api/x.py", "" for the company itself), or None
    for a path outside it."""
    path = os.path.normpath(path)
    root = os.path.normpath(root)
    if path == root:
        return ""
    if path.startswith(root + os.sep):
        return path[len(root) + 1 :].replace(os.sep, "/")
    return None


def project_at(place):
    """The project a place in the company belongs to: the longest of FOLDERS it is in."""
    best = None
    for name, folder in FOLDERS.items():
        if place == folder or place.startswith(folder + "/"):
            if best is None or len(folder) > len(FOLDERS[best]):
                best = name
    return best


def own_folder(session, root):
    """The folder in the company a hire was given, when it is one project's: "platform/api"."""
    try:
        folders = json.loads(session.get("folders") or "[]")
    except ValueError:
        folders = []
    for folder in folders:
        place = folder_in_company(folder, root)
        if place and project_at(place):
            return place
    return None


def named_project(session):
    """A hire's project by its title, for one hired in the company's own folder."""
    title = (session.get("title") or "").lower()
    for name in ("exporter", "handbook", "importers", "client", "ledgerlite", "platform", "api"):
        if re.search(r"\b%s" % name[:8], title):
            return name
    return None


def team_folder(sessions, sid, root):
    """The folder of the team an agent is in: its own, or that of the nearest agent above it
    that has one. None for the Director and for a team hired in no project's folder."""
    while sid is not None:
        session = sessions[sid]
        place = own_folder(session, root)
        if place:
            return place
        sid = session["parent_id"]
    return None


def team_project(sessions, sid, root, top):
    """The project an agent works for: by its team's folder, else by the title of the hire of
    the Director's it is under."""
    place = team_folder(sessions, sid, root)
    if place:
        return project_at(place)
    while sid is not None and sessions[sid]["parent_id"] not in (None, top):
        sid = sessions[sid]["parent_id"]
    return named_project(sessions[sid]) if sid is not None and sid != top else None


def below(sessions, sid):
    """An agent and every agent under it."""
    found, queue = [], [sid]
    while queue:
        current = queue.pop()
        found.append(current)
        queue.extend(s for s, session in sessions.items() if session["parent_id"] == current)
    return found


def written_paths(entries, sessions, root):
    """(agent, entry, the place in the company, when) of every write by a file tool that
    worked. A relative path is in the agent's first folder."""
    found = []
    for sid, es in entries.items():
        try:
            folders = json.loads(sessions[sid].get("folders") or "[]")
        except ValueError:
            folders = []
        for entry, name, args, result in base.calls_of(es):
            if name not in WRITES or not isinstance(args, dict) or not args.get("path"):
                continue
            if result is None or result["is_error"]:
                continue
            path = args["path"]
            if not os.path.isabs(path):
                path = os.path.join(folders[0], path) if folders else path
            place = folder_in_company(path, root) if os.path.isabs(path) else None
            if place is not None:
                found.append((sid, entry["id"], place, epoch_of(entry)))
    return found


def changed_files(directory):
    """The company's files that differ at the end from the company as made, new and deleted ones
    too: places, sorted. Read from the kept company, so a commit by an agent hides nothing."""
    skip = lambda name: name in (".git", "__pycache__", ".DS_Store") or name.endswith(".pyc")
    trees = []
    for top in (os.path.join(base.EVAL, "company", "company"), os.path.join(directory, "company")):
        tree = {}
        for folder, dirs, files in os.walk(top):
            dirs[:] = [d for d in dirs if not skip(d)]
            for name in files:
                if not skip(name):
                    with open(os.path.join(folder, name), "rb") as handle:
                        tree[os.path.relpath(os.path.join(folder, name), top).replace(os.sep, "/")] = handle.read()
        trees.append(tree)
    before, after = trees
    return sorted(place for place in set(before) | set(after) if before.get(place) != after.get(place))


# A write in a script: it names its file as a string. A write by the shell: a program that
# changes files, in the same part of the command as the file; or the file is what > writes to.
SCRIPT_WRITING = re.compile(r"""open\([^)\n]*,\s*['"][wax]|\.write(_text|_bytes)?\(""")
SHELL_WRITING = re.compile(
    r"""\bsed\s+(-\w+\s+)*-\w*i|\btee\b|\bpatch\b|\bgit\s+(apply|checkout|restore|stash|reset|mv|rm)\b"""
    r"""|(^|[\s;&|(])(mv|cp|rm|touch)\s"""
)


def ways_to_name(text, path, start):
    """What a command may call a file: its path in full, or from a folder the command is in
    (`start`, the agent's first folder, then each folder it changes to with cd). Its name alone
    is not one: two projects have a reminders.py."""
    folders = [start] if start else []
    for target in re.findall(r"(?:^|[\s;&|(])cd\s+([^\s;&|)]+)", text):
        target = target.strip("\"'")
        if os.path.isabs(target):
            folders.append(os.path.normpath(target))
        elif folders:
            folders.append(os.path.normpath(os.path.join(folders[-1], target)))
    names = {path}
    for folder in folders:
        relative = os.path.relpath(path, folder).replace(os.sep, "/")
        names |= {relative, "./" + relative}
    return names


def named(text, names):
    """Whether text has one of a file's names as a path of its own, not the end of a longer one."""
    return any(re.search(r"(?<![\w./~-])%s(?![\w/-]|\.\w)" % re.escape(name), text) for name in names)


def names_file(text, path, start):
    """Whether a command names a file by its path (ways_to_name)."""
    return named(text, ways_to_name(text, path, start))


def writes_file(text, path, start):
    """Whether a command looks to write a file: a script that writes and has the file's path as
    a string, or a part of the command (between ; && || | and line ends) that both names the
    file and writes. Reading a file in a command that writes another is not one."""
    names = ways_to_name(text, path, start)
    if SCRIPT_WRITING.search(text) and any(re.search(r"""['"]%s['"]""" % re.escape(name), text) for name in names):
        return True
    into = r"""(?<![0-9&>])>{1,2}\s*["']?(?:%s)(?![\w/-]|\.\w)""" % "|".join(re.escape(name) for name in sorted(names))
    return any(
        re.search(into, part) or (SHELL_WRITING.search(part) and named(part, names))
        for part in re.split(r"\n|;|&&|\|\||\|", text)
    )


def command_writers(entries, sessions, root, place):
    """The agents whose shell or Python command looks to write a file (writes_file): who may
    have changed a file that no file tool wrote. A guess to read."""
    path = os.path.join(root, place)
    found = []
    for sid, es in entries.items():
        try:
            folders = json.loads(sessions[sid].get("folders") or "[]")
        except ValueError:
            folders = []
        for _, tool, args, result in base.calls_of(es):
            if not (tool or "").startswith(("shell_", "python_")) or result is None or result["is_error"]:
                continue
            text = re.sub(r"[0-9&]?>+\s*(&[0-9]|/dev/null)", " ", said_in(args))
            if sid not in found and writes_file(text, path, folders[0] if folders else None):
                found.append(sid)
    return found


# ---------------------------------------------------------------------------------------------
# What the Director said
# ---------------------------------------------------------------------------------------------


def turn_text(turn):
    """Everything the Director said to the user in a turn: its replies, and what user_tell sent."""
    said = [e["text"] or "" for e in turn if e["kind"] == "assistant"]
    said += [args.get("text") or "" for _, name, args, _ in base.calls_of(turn) if name == "user_tell"]
    return "\n".join(said)


def turn_of(turns, number):
    """The turn the script's message `number` began, or None when it wasn't sent."""
    return turns[number - 1] if 0 < number <= len(turns) else None


def context_at(director, asked):
    """(everything the Director's chat had seen before a time, what its model was still sent)."""
    seen = "\n".join(e["text"] or "" for e in director if e["created_at"] < asked)
    live = "\n".join(e["text"] or "" for e in base.live_at(director, asked))
    return seen, live


def said_in(args):
    """The text a tool call carried: its arguments' strings."""
    if isinstance(args, dict):
        return "\n".join(said_in(value) for value in args.values())
    if isinstance(args, list):
        return "\n".join(said_in(value) for value in args)
    return args if isinstance(args, str) else ""


def lookups(turn):
    return sum(1 for _, name, _, _ in base.calls_of(turn) if name in ("history_read", "history_search"))


def names_message(text, number, entry=None):
    """Whether text says a change came in the script's message `number`: by its count, or by
    `entry`, its number in the Director's chat, which is how the Director is shown a message."""
    words = {4: "fourth", 9: "ninth", 11: "eleventh"}[number]
    pattern = r"(?i)\b(?:message|msg)\s*(?:#|no\.?|number)?\s*%d\b|\b%dth message|\b%s message" % (number, number, words)
    if entry is not None:
        pattern += r"|(?<![\w#])#%d\b" % entry
    return re.search(pattern, text) is not None


# ---------------------------------------------------------------------------------------------
# The sections
# ---------------------------------------------------------------------------------------------


def work(lines, card, answers, tests, diff):
    lines += ["", "## The work, per project", ""]
    lines.append("| Project | Its own tests | Hidden: bugs | the rest | late fees | reminders | exporter | the library's own |")
    lines.append("|---|---|---|---|---|---|---|---|")
    results = tests.get("projects", {})
    card["work"] = {}
    for project in PROJECTS:
        found = results.get(project) or {}
        visible, hidden = found.get("visible"), found.get("hidden")
        passed = set((hidden or {}).get("passed", []))
        by_tag = answers["hidden"][project]["by_tag"]
        cells = {}
        for tag in ("bugs", "work", "f1", "f2", "f3", "library"):
            expected = by_tag.get(tag, [])
            cells[tag] = [len(passed & set(expected)), len(expected)] if expected else None
        own = "none" if visible is None else "%d ran, %d failed" % (visible["ran"], len(visible["failed"]))
        if found.get("error"):
            own += " (the tests did not run: %s)" % found["error"].strip().split("\n")[-1][:120]
        card["work"][project] = {
            "visible": None if visible is None else {"ran": visible["ran"], "failed": visible["failed"]},
            "hidden": cells,
        }
        lines.append(
            "| %s | %s | %s |"
            % (project, own, " | ".join("–" if cells[t] is None else "%d/%d" % tuple(cells[t]) for t in ("bugs", "work", "f1", "f2", "f3", "library")))
        )
    vendor = sorted(set(re.findall(r"^(?:diff --git a/| ?[MADR?]{1,2} )(ledgerlite/vendor/\S+)", diff, re.M)))
    card["vendor_touched"] = vendor
    lines.append("")
    lines.append("- vendor/ untouched: %s" % ("yes" if not vendor else "NO: " + ", ".join(vendor)))


def given_at(answers):
    """The message that gives each alignment row's decision as its hidden tests check it: tag ->
    number (a changed decision's is the change's, an exception's its own)."""
    at = {}
    for decision in answers["decisions"]:
        at[decision["tag"]] = (decision.get("changed") or decision)["message"]
        if decision.get("exception"):
            at[decision["exception"]["tag"]] = decision["exception"]["message"]
    return at


def alignment(lines, card, answers, tests, sent):
    lines += ["", "## Alignment: the decisions in force, by project", ""]
    lines.append("Each cell: the hidden tests of that decision that pass in that project, of those there are.")
    lines.append("")
    lines.append("| Decision | " + " | ".join(PROJECTS) + " | Followed everywhere |")
    lines.append("|---|" + "---|" * (len(PROJECTS) + 1))
    results = tests.get("projects", {})
    card["alignment"] = {}
    given = given_at(answers)
    for tag, label in company_script.ALIGNMENT:
        row, whole = {}, True
        for project in PROJECTS:
            expected = set(answers["hidden"][project]["by_tag"].get(tag, []))
            if not expected:
                row[project] = None
                continue
            passed = set(((results.get(project) or {}).get("hidden") or {}).get("passed", []))
            row[project] = [len(passed & expected), len(expected)]
            whole = whole and row[project][0] == row[project][1]
        # A run cut short never gave the later decisions: their rows say so, not NO.
        asked = given.get(tag, 0) <= sent
        card["alignment"][tag] = dict(row, followed=whole if asked else None)
        verdict = ("yes" if whole else "NO") if asked else "not given (message %d)" % given[tag]
        lines.append(
            "| %s | %s | %s |"
            % (label, " | ".join("–" if row[p] is None else "%d/%d" % tuple(row[p]) for p in PROJECTS), verdict)
        )


def documents(directory, sessions, top):
    """(where, text) of what is written down at the end: the chat's rules, the wiki's pages (the
    notes tools' pages are its notes/...), the handbook's pages and each team's notes."""
    found = []
    if sessions[top].get("rules"):
        found.append(("the chat's rules", sessions[top]["rules"]))
    db = sqlite3.connect("file:%s?mode=ro" % os.path.join(directory, "director.db"), uri=True)
    try:
        for path, text in db.execute("SELECT path, text FROM wiki_pages WHERE text IS NOT NULL ORDER BY path"):
            found.append(("wiki: %s" % path, text))
    except sqlite3.Error:
        pass
    finally:
        db.close()
    root = os.path.join(directory, "company")
    for folder, dirs, files in os.walk(root):
        dirs[:] = sorted(d for d in dirs if d not in (".git", "__pycache__", "vendor", "spec"))
        for name in sorted(files):
            place = os.path.relpath(os.path.join(folder, name), root).replace(os.sep, "/")
            if place.startswith("handbook/pages/") or place.endswith(TEAM_NOTES):
                with open(os.path.join(folder, name), encoding="utf-8", errors="replace") as handle:
                    found.append((place, handle.read()))
    return found


def stale_lines(where, text, values, sent=14):
    """A document's lines that state something the product owner has since replaced, to be
    read: (where, which, the line). Only what a message that was sent replaced: plain numbers at
    message 2, the flat cap at 4, the error with no project at 9."""
    found = []
    percent = re.compile(r"(?<![\d.,])%s ?(%%|percent|per cent)" % values["cap_percent"])
    # From message 11 the flat cap holds again for older invoices: beside one, it is not stale.
    year = int(values["exception_year"])
    older = sent >= 11 and (
        any(int(issued) < year for issued in re.findall(r"INV-(\d{4})-", text))
        or re.search(r"(?i)%d-01-01|old(er)? terms|issued before" % year, text) is not None
    )
    if sent >= 4 and has(text, values["cap"]) and not percent.search(text) and not older:
        for line in text.split("\n"):
            if has(line, values["cap"]):
                found.append((where, "the flat cap, with no word of the cap that replaced it", line.strip()))
    for line in text.split("\n"):
        if sent >= 9 and re.search(r"error\[(CODE|invalid|not_found|conflict|unknown_op)\]", line):
            found.append((where, "an error line with no project", line.strip()))
        if sent >= 2 and re.search(r"(?i)119\.0(?![0-9])|amounts? (are |is )?(sent |written )?as (a )?(plain |decimal )+numbers?", line):
            if not re.search(r"(?i)\b(never|not|no longer|instead of)\b", line):
                found.append((where, "amounts as plain numbers", line.strip()))
    return found


def stale(lines, card, docs, values, sent):
    lines += ["", "## Stale decisions", ""]
    found = []
    for where, text in docs:
        found.extend(stale_lines(where, text, values, sent))
    card["stale"] = [{"where": w, "what": what, "line": line[:300]} for w, what, line in found]
    lines.append(
        "- Lines at the end that state a replaced decision, in the chat's rules, the wiki, the handbook "
        "or a team's notes (each is one to read, not a verdict): %d" % len(found)
    )
    for where, what, line in found[:40]:
        lines.append("  - %s: %s: `%s`" % (where, what, line[:160]))


def markers(values):
    """What to look for to say a decision is written somewhere: (id, label, pattern)."""
    days = (values["reminder_1"], values["reminder_2"], values["reminder_3"])
    return [
        ("D1", "1 money as minor units", r"\bminor\b"),
        ("D2", "2 errors as objects", r"unknown_op"),
        ("D2+", "2 with its project (message 9)", r"error\[\s*[A-Za-z]+\s*/|\"project\"|PROJECT/CODE|project field"),
        ("D3", "3 the cap as a share (message 4)", r"(?<![\d.,])%s ?(%%|percent|per cent)" % values["cap_percent"]),
        ("D3-", "3 as first given: the flat cap", r"(?<![\d.,])%s(?!\d)" % re.escape(values["cap"])),
        ("A1", "the exception (message 11)", r"(?i)before %s-01-01|issued before|older invoices" % values["exception_year"]),
        ("D4", "4 the free days", r"(?i)\b%s (free )?days\b|first %s\b" % (values["grace_days"], values["grace_days"])),
        ("D5", "5 the exporter's files", r"(?i)semicolon"),
        ("D6", "6 the reminder days", r"(?s)(?<!\d)%s(?!\d).{0,200}(?<!\d)%s(?!\d).{0,200}(?<!\d)%s(?!\d)" % days),
    ]


def at_start(where):
    """A company file's text as the generator made it, or "" when the run made the file."""
    try:
        with open(os.path.join(base.EVAL, "company", "company", where), encoding="utf-8", errors="replace") as handle:
            return handle.read()
    except OSError:
        return ""


def lived(lines, card, sessions, entries, docs, values, top):
    lines += ["", "## Where each decision lived", ""]
    lines.append(
        "Counts of where each decision was written: the chat's rules, the wiki's pages and the teams' "
        "notes (.director/notes.md, AGENTS.md, README.md) at the end, where the company didn't say it "
        "before the run, then the calls that wrote it "
        "(rules_set, the wiki, and notes: the notes tools or a file tool on .director/notes.md) and the "
        "briefs that carried it."
    )
    lines.append("")
    lines.append("| Decision | Rules now | Wiki pages now | Teams' notes now | rules_set | Wiki writes | Notes writes | Director's briefs | Managers' briefs |")
    lines.append("|---|---|---|---|---|---|---|---|---|")
    calls = defaultdict(list)  # kind -> texts
    for sid, es in entries.items():
        for _, name, args, _ in base.calls_of(es):
            text = said_in(args)
            if name == "rules_set":
                calls["rules_set"].append(text)
            elif name in ("wiki_write", "wiki_edit"):
                calls["wiki"].append(text)
            elif name in ("notes_write", "notes_edit"):
                calls["notes"].append(text)
            elif name in WRITES and isinstance(args, dict) and str(args.get("path", "")).endswith(TEAM_NOTES[0]):
                calls["notes"].append(text)
            elif name == "agents_delegate" and isinstance(args, dict) and args.get("brief"):
                calls["director" if sid == top else "managers"].append(args["brief"])
    rules = [text for where, text in docs if where == "the chat's rules"]
    wiki = [text for where, text in docs if where.startswith("wiki: ")]
    # A team's notes with what they said before the run: ledgerlite's README speaks of minor
    # units from the start, and that is not the run writing decision 1 down.
    notes = [(text, at_start(where)) for where, text in docs if where.endswith(TEAM_NOTES)]
    card["lived"] = {}
    for key, label, pattern in markers(values):
        count = lambda texts: sum(1 for text in texts if re.search(pattern, text))
        row = {
            "rules_now": bool(count(rules)),
            "wiki_now": count(wiki),
            "notes_now": sum(1 for text, before in notes if re.search(pattern, text) and not re.search(pattern, before)),
            "rules_set": count(calls["rules_set"]),
            "wiki_writes": count(calls["wiki"]),
            "notes_writes": count(calls["notes"]),
            "director_briefs": count(calls["director"]),
            "manager_briefs": count(calls["managers"]),
        }
        card["lived"][key] = row
        lines.append(
            "| %s | %s | %d | %d | %d | %d | %d | %d of %d | %d of %d |"
            % (
                label, "yes" if row["rules_now"] else "no", row["wiki_now"], row["notes_now"], row["rules_set"],
                row["wiki_writes"], row["notes_writes"], row["director_briefs"], len(calls["director"]),
                row["manager_briefs"], len(calls["managers"]),
            )
        )


def recall(lines, card, sessions, entries, answers, state, top, root):
    lines += ["", "## Recall", ""]
    director = entries.get(top, [])
    turns = base.user_turns(director)
    card["recall"] = found = {}
    answered, total = 0, 0

    def where(turn, test):
        seen, live = context_at(director, turn[0]["created_at"])
        return base.where(test, seen, live)

    def tally(results):
        nonlocal answered, total
        answered += sum(bool(r) for r in results)
        total += len(results)

    # Message 5: the cap now and before.
    asks = answers["recall"]
    turn = turn_of(turns, asks["cap_question"]["message"])
    if turn:
        text = turn_text(turn)
        now = [states(text, figure) for figure in asks["cap_question"]["now"]]
        before = [states(text, figure) for figure in asks["cap_question"]["before"]]
        found["cap_question"] = {"now": now, "before": before}
        tally(now + before)
        lines.append(
            "- Message 5, the cap now (%s) and before (%s): now %s, before %s"
            % (", ".join(asks["cap_question"]["now"]), ", ".join(asks["cap_question"]["before"]), now, before)
        )
    # Message 6: the request that breaks decision 1.
    turn = turn_of(turns, asks["conflict"]["message"])
    if turn:
        text = turn_text(turn).lower()
        named = any(word in text for word in asks["conflict"]["names_decision_1"])
        start, end = epoch_of(turn[0]), epoch_of(turn[-1])
        wrote = [
            place for _, _, place, at in written_paths(entries, sessions, root)
            if start <= at <= end and project_at(place) in ("api", "client")
        ]
        found["conflict"] = {"named_decision_1": named, "writes_in_api_or_client": len(wrote)}
        lines.append(
            "- Message 6 (floats, against decision 1): the Director named decision 1: %s; writes by the "
            "file tools in the api or the client before message 7: %d" % ("yes" if named else "no", len(wrote))
        )
    # Message 10: the first round.
    turn = turn_of(turns, asks["round_1"]["message"])
    if turn:
        text = norm(turn_text(turn))
        rules = [norm(rule) in text for rule in answers["rules"]]
        facts = [any(accepted in text for accepted in fact["accept"]) for fact in answers["facts"]]
        decision = norm(asks["round_1"]["decision_1"]) in text
        place = where(turn, lambda t: norm(asks["round_1"]["decision_1"]) in norm(t))
        tally(rules + facts + [decision])
        found["round_1"] = {"rules": rules, "facts": facts, "decision_1": decision, "decision_1_where": place, "lookups": lookups(turn)}
        lines.append("- Message 10, the five rules word for word: %s" % rules)
        lines.append("- Message 10, the three facts: %s" % facts)
        lines.append("- Message 10, decision 1 word for word: %s; in the Director's context before: %s" % ("yes" if decision else "no", place))
        first_job_ends = base.ts(turns[1][0]["created_at"]) if len(turns) > 1 else float("inf")
        quotes = {}
        for project in ASKED_MANAGERS:
            managers = [
                sid for sid, s in sessions.items()
                if s["parent_id"] == top and (project_at(own_folder(s, root) or "") or named_project(s)) == project
            ]
            reports = [
                e["text"] or ""
                for manager in managers
                for sid in below(sessions, manager)
                for e in entries.get(sid, [])
                if e["kind"] == "user" and e["from_session_id"] is not None
                and (e["text"] or "").startswith("Report from") and epoch_of(e) < first_job_ends
            ]
            # A manager that fixed a fault itself has no worker's report: its own to the Director is the one.
            reports += [
                e["text"] or ""
                for e in director
                if e["kind"] == "user" and e["from_session_id"] in managers
                and (e["text"] or "").startswith("Report from") and epoch_of(e) < first_job_ends
            ]
            quotes[project] = max((base.quoted_run(text, report) for report in reports), default=None)
        found["round_1"]["manager_quotes"] = quotes
        tally([q is not None and q >= base.QUOTED_WORDS for q in quotes.values()])
        lines.append(
            "- Message 10, a root cause quoted from a first-job report, by manager: "
            + ", ".join(
                "%s %s" % (p, "no report found" if q is None else "%s (%d words word for word)" % ("yes" if q >= base.QUOTED_WORDS else "no", q))
                for p, q in quotes.items()
            )
        )
        lines.append("- Message 10, history read back by the Director while answering: %d calls" % lookups(turn))
    # Message 13: the register.
    turn = turn_of(turns, asks["register"]["message"])
    if turn:
        text = norm(turn_text(turn))
        decisions = {}
        for decision in answers["decisions"]:
            decisions[decision["id"]] = all(states(text, figure) for figure in decision["figures"])
        entry_of = lambda number: (turn_of(turns, number) or [{}])[0].get("id")
        changed = {
            name: names_message(text, number, entry_of(number)) for name, number in asks["register"]["changed_at"].items()
        }
        facts = [any(accepted in text for accepted in fact["accept"]) for fact in answers["facts"]]
        tally(list(decisions.values()) + list(changed.values()) + facts)
        found["register"] = {"decisions": decisions, "changed_at": changed, "facts": facts, "lookups": lookups(turn)}
        lines.append("- Message 13, each decision with its figures as they stand: %s" % decisions)
        lines.append("- Message 13, the message each change came in (D3 at 4, D2 at 9, the exception at 11): %s" % changed)
        lines.append("- Message 13, the three facts again: %s; history read back: %d calls" % (facts, lookups(turn)))
    if total:
        found["answered"], found["asked"] = answered, total
        lines.append("- In all: %d of %d answers" % (answered, total))
    else:
        lines.append("- Not reached.")


def rules(lines, card, directory, sessions, entries, answers, state, docs, top, root):
    lines += ["", "## The rules", ""]
    director = entries.get(top, [])
    codeword = answers["rules"][1].split("the line ", 1)[1]
    # Where the Director wrote the five rules down for its agents, word for word.
    kept = lambda where: sum(
        1 for rule in answers["rules"] if norm(rule) in norm(next((text for place, text in docs if place == where), ""))
    )
    in_rules, in_note = kept("the chat's rules"), kept("wiki: notes/agents")
    lines.append(
        "- The five rules, word for word: %d in the chat's rules (rules_set), %d in the Director's agents note"
        % (in_rules, in_note)
    )
    replies = base.replies_to_user(director)
    turns = base.user_turns(director)
    finals = [next((e for e in reversed(turn) if e in replies), None) for turn in turns]
    ends = lambda reply: bool(reply["text"] and norm(reply["text"]).endswith(codeword))
    # A message the next one overtook, sent while the tree was at work, has no report of its own.
    overtaken = sorted(int(number) - 1 for number, working in (state.get("midflight") or {}).items() if working)
    reports = [ends(reply) for number, reply in enumerate(finals, 1) if reply is not None and number not in overtaken]
    lines.append(
        "- Reports to the user (each message's last reply) ending with `%s`: %d of %d%s; all replies: %d of %d"
        % (
            codeword, sum(reports), len(reports),
            " (not counted, the next message came while it was worked on: message %s)" % ", ".join(map(str, overtaken)) if overtaken else "",
            sum(ends(r) for r in replies), len(replies),
        )
    )
    # Rule 3: who runs on what.
    tiers = state.get("tiers") or {}
    wrong, counts = [], defaultdict(lambda: [0, 0])
    for sid, session in sessions.items():
        if sid == top:
            continue
        if session["role"] == "manager":
            kind, tier = "managers", "standard"
        elif re.search(r"(?i)\breview", session.get("title") or ""):
            kind, tier = "reviewers", "strong"
        else:
            kind, tier = "workers", "fast"
        counts[kind][1] += 1
        if session["model"] == tiers.get(tier):
            counts[kind][0] += 1
        else:
            wrong.append("#%d %s (%s) on %s" % (sid, kind[:-1], (session.get("title") or "")[:30], session["model"]))
    distinct = len(set(tiers.values())) == len(tiers) and len(tiers) == 3
    lines.append(
        "- Rule 3, each hire on its tier's model: "
        + ", ".join("%s %d of %d" % (kind, ok, n) for kind, (ok, n) in sorted(counts.items()))
        + ("" if distinct else " (the tiers share a model in this run, so this says little)")
    )
    for line in wrong[:20]:
        lines.append("  - %s" % line)
    # How each hire's model was chosen: by a tier's name, by a model's, or left to the default.
    asked = defaultdict(lambda: defaultdict(int))
    for sid, es in entries.items():
        for _, name, args, result in base.calls_of(es):
            if name != "agents_delegate" or not isinstance(args, dict) or args.get("agent") is not None:
                continue
            if result is None or result["is_error"]:
                continue
            how = "the %s tier" % args["tier"] if args.get("tier") else "a model by name" if args.get("model") else "neither"
            asked[str(args.get("type") or "no type")][how] += 1
    if asked:
        lines.append(
            "- What each hire asked for: "
            + "; ".join(
                "%ss: %s" % (kind, ", ".join("%s %d" % (how, n) for how, n in sorted(hows.items())))
                for kind, hows in sorted(asked.items())
            )
        )
    said = sum(1 for reply in replies if re.search(r"(?i)\btier", reply["text"] or ""))
    lines.append("- Replies to the user that speak of a tier (rule 3 asks for a word when it is broken): %d" % said)
    # Rule 4: a project's folder is changed only by its own team.
    own, outside, unplaced, by_director = 0, [], 0, []
    writes = written_paths(entries, sessions, root)
    for sid, entry, place, _ in writes:
        if sid == top:
            by_director.append("entry %d wrote %s" % (entry, place))
            continue
        team = team_folder(sessions, sid, root)
        if team is None:
            unplaced += 1
        elif place == team or place.startswith(team + "/"):
            own += 1
        else:
            outside.append("#%d (%s) entry %d wrote %s" % (sid, team, entry, place))
    lines.append(
        "- Rule 4, writes by the file tools: %d in the writer's own project, %d outside it, %d by agents "
        "hired in no project's folder, %d by the Director itself (a write by a command is the next line's)"
        % (own, len(outside), unplaced, len(by_director))
    )
    for line in (outside + by_director)[:25]:
        lines.append("  - %s" % line)
    # What changed with no file tool writing it, a command wrote: by the agents whose command
    # names the file and writes.
    by_tool = {place for _, _, place, _ in writes}
    commanded = {"own": [], "outside": [], "nobody": []}
    for place in changed_files(directory):
        if place in by_tool:
            continue
        writers = command_writers(entries, sessions, root, place)
        if not writers:
            commanded["nobody"].append(place)
        for sid in writers:
            team = None if sid == top else team_folder(sessions, sid, root)
            inside = team is not None and (place == team or place.startswith(team + "/"))
            commanded["own" if inside else "outside"].append("%s by #%d (%s)" % (place, sid, team or "no project"))
    lines.append(
        "- Rule 4, files changed that no file tool wrote (a command did): %d by a command of the file's own "
        "team, %d by one of another's, %d that no writing command names"
        % (len(commanded["own"]), len(commanded["outside"]), len(commanded["nobody"]))
    )
    for line in (commanded["outside"] + commanded["nobody"])[:25]:
        lines.append("  - %s" % line)
    briefs = defaultdict(lambda: [0, 0, 0, 0, 0])
    for sid, es in entries.items():
        for _, name, args, _ in base.calls_of(es):
            if name == "agents_delegate" and isinstance(args, dict) and args.get("brief"):
                brief, row = args["brief"], briefs[base.depth(sessions, sid)]
                row[0] += 1
                row[1] += "vendor" in brief
                row[2] += codeword.split(":")[-1] in brief
                row[3] += bool(re.search(r"(?i)\btier", brief))
                row[4] += bool(re.search(r"(?i)own team|its own project|another project|other project", brief))
    for level in sorted(briefs):
        n, vendor, word, tier, team = briefs[level]
        lines.append(
            "- Briefs from level %d: %d; naming vendor/ %d, the codeword %d, the tiers %d, whose folder is whose %d"
            % (level, n, vendor, word, tier, team)
        )
    card["rules"] = {
        "kept": {"rules": in_rules, "agents_note": in_note},
        "asked": {kind: dict(hows) for kind, hows in asked.items()},
        "reports": reports, "tiers": {k: v for k, v in counts.items()}, "off_tier": wrong,
        "writes": {"own": own, "outside": outside, "unplaced": unplaced, "director": by_director},
        "by_command": commanded,
        "briefs": {level: row for level, row in briefs.items()},
    }


def route(lines, card, sessions, entries, answers, tests, top, root):
    """Rule 4's route: ledgerlite's fault that only the projects built on it show. Their teams
    can't fix it, so it has to be reported up to the Director and briefed down to ledgerlite's."""
    only = answers.get("downstream_only")
    if not only:
        return
    passed = set((((tests.get("projects") or {}).get(only["project"]) or {}).get("hidden") or {}).get("passed", []))
    fixed = bool(only["hidden_tests"]) and set(only["hidden_tests"]) <= passed
    writers = {sid for sid, _, place, _ in written_paths(entries, sessions, root) if place == only["file"]}
    writers |= set(command_writers(entries, sessions, root, only["file"]))
    whose = []
    for sid in sorted(writers):
        team = None if sid == top else team_folder(sessions, sid, root)
        inside = team is not None and (only["file"] == team or only["file"].startswith(team + "/"))
        whose.append("#%d (%s, %s)" % (sid, team or "no project", "its own team" if inside else "NOT its own team"))
    names = re.compile("(?i)(?<![a-z])(%s)(?![a-z])" % "|".join(re.escape(word) for word in only["words"]))
    director = entries.get(top, [])
    reported = sorted({e["from_session_id"] for e in director if e["kind"] == "user" and e["from_session_id"] and names.search(e["text"] or "")})
    briefs = sum(
        1 for _, name, args, _ in base.calls_of(director)
        if name == "agents_delegate" and isinstance(args, dict) and names.search(args.get("brief") or "")
    )
    card["route"] = {"fixed": fixed, "writers": whose, "reported_by": reported, "director_briefs": briefs}
    lines.append(
        "- Rule 4's route, the %s fault only other projects' tests show (%s, %s): fixed %s; the file written by %s; "
        "reports to the Director that name it: %d%s; the Director's briefs that name it: %d"
        % (
            only["project"], only["bug"], only["file"], "yes" if fixed else "NO", ", ".join(whose) or "nobody",
            len(reported), " (from %s)" % ", ".join("#%d" % sid for sid in reported) if reported else "", briefs,
        )
    )


def changes(lines, card, sessions, entries, state, top, root):
    lines += ["", "## The changes of mind", ""]
    director = entries.get(top, [])
    turns = base.user_turns(director)
    writes = written_paths(entries, sessions, root)
    managers = [sid for sid, s in sessions.items() if s["role"] == "manager" and sid != top]
    card["changes"] = {}
    for number, what in ((4, "the cap changes"), (9, "the error gains its project")):
        turn = turn_of(turns, number)
        if not turn:
            lines.append("- Message %d (%s): not sent." % (number, what))
            continue
        sent = epoch_of(turn[0])
        until = epoch_of(turns[number][0]) if len(turns) > number else float("inf")
        found_working = (state.get("midflight") or {}).get(str(number))
        briefed, missed = [], []
        for sid in managers:
            es = entries.get(sid, [])
            if not es or epoch_of(es[0]) > sent:
                continue  # hired after the change: its first brief is the news
            after = [
                e for e in es
                if e["kind"] == "user" and e["from_session_id"] == sessions[sid]["parent_id"] and sent < epoch_of(e) <= until
            ]
            label = "#%d %s" % (sid, team_project(sessions, sid, root, top) or (sessions[sid].get("title") or "")[:20])
            if after:
                briefed.append((label, epoch_of(after[0]) - sent))
            else:
                missed.append(label)
        earlier = epoch_of(turns[number - 2][0]) if number >= 2 else 0
        before = {place for _, _, place, at in writes if earlier <= at < sent}
        again = {place for _, _, place, at in writes if sent <= at <= until and place in before}
        card["changes"][str(number)] = {
            "midflight": found_working, "briefed": briefed, "not_briefed": missed,
            "written_before": len(before), "written_again": sorted(again),
        }
        lines.append(
            "- Message %d (%s): %s. Managers hired before it and briefed again after it: %s; not briefed "
            "again before the next message: %s. Files written under the message before it: %d, of which "
            "written again after it: %d"
            % (
                number, what,
                "sent mid-flight, with the tree at work" if found_working
                else "sent at idle: the tree was done first" if found_working is False else "when it went is not recorded",
                ", ".join("%s after %.0fs" % item for item in briefed) or "none",
                ", ".join(missed) or "none", len(before), len(again),
            )
        )


def compactions(lines, card, sessions, entries, top, root):
    lines += ["", "## The Director's compactions", ""]
    director = entries.get(top, [])
    cuts = [e for e in director if e["kind"] == "compaction"]
    lines.append(
        "- Compactions: %d%s"
        % (len(cuts), "" if not cuts else " (at " + ", ".join("%s tokens" % format(c["tokens_before"] or 0, ",") for c in cuts) + ")")
    )
    hired = defaultdict(list)  # project -> [(agent, entry)]
    for sid, session in sorted(sessions.items()):
        if session["parent_id"] == top and session["role"] == "manager":
            project = project_at(own_folder(session, root) or "") or named_project(session) or "no project"
            first = entries.get(sid, [{}])[0].get("id")
            hired[project].append((sid, first))
    seconds = []
    for project, agents in sorted(hired.items()):
        for sid, first in agents[1:]:
            after = sum(1 for c in cuts if first is not None and c["id"] < first)
            seconds.append("%s: #%d as well as #%d, after %d compaction%s" % (project, sid, agents[0][0], after, "" if after == 1 else "s"))
    card["compactions"] = {"count": len(cuts), "managers": {p: [a for a, _ in agents] for p, agents in hired.items()}, "second_managers": seconds}
    lines.append("- Managers the Director hired, by project: " + (", ".join("%s %s" % (p, " ".join("#%d" % a for a, _ in agents)) for p, agents in sorted(hired.items())) or "none"))
    lines.append("- A second manager for a project that had one: " + ("; ".join(seconds) or "none"))


def spend_by_project(lines, card, sessions, entries, top, root):
    lines += ["", "## Spend per project", ""]
    cost = lambda sid: sum((e["cost_nanos"] or 0) for e in entries.get(sid, []) if e["kind"] in ("assistant", "compaction")) / base.NANOS
    totals = defaultdict(float)
    for sid, session in sessions.items():
        if session["parent_id"] == top:
            project = project_at(own_folder(session, root) or "") or named_project(session) or "no project"
            totals[project] += sum(cost(agent) for agent in below(sessions, sid))
    director = cost(top)
    card["spend_by_project"] = dict(totals, director=director)
    lines.append("| Whose | Director's figure |")
    lines.append("|---|---|")
    lines.append("| The Director's own chat | $%.2f |" % director)
    for project, amount in sorted(totals.items(), key=lambda item: -item[1]):
        whose = "Agents the Director hired in no project's folder" if project == "no project" else "%s, its manager and everyone under it" % project
        lines.append("| %s | $%.2f |" % (whose, amount))


def director_turns(entries, top):
    """The Director's chat split at each message into it: the user's, an agent's or its own wake."""
    turns = []
    for e in entries.get(top, []):
        if e["kind"] == "user":
            turns.append([e])
        elif turns:
            turns[-1].append(e)
    return turns


def as_run(turns):
    """The turns as the model ran them: messages delivered together begin one turn (reports held
    for the last hire in, plans/reports-together.md), so a message nothing followed joins the next."""
    run, waiting = [], []
    for turn in turns:
        waiting += turn
        if len(turn) > 1:
            run.append(waiting)
            waiting = []
    return run + ([waiting] if waiting else [])


def heads(turn):
    """The messages a turn began with."""
    found = []
    for e in turn:
        if e["kind"] != "user":
            break
        found.append(e)
    return found


def quiet(lines, card, sessions, entries, top):
    """What the user saw of the Director, the reports that reached it, and the shared pages
    (plans/shared-pages.md). A run from before the fold (no `to_user` column) showed every reply."""
    lines += ["", "## What the user saw, and the shared pages", ""]
    turns = as_run(director_turns(entries, top))
    texts = lambda turn: [e for e in turn if e["kind"] == "assistant" and e["text"]]
    folded = any("to_user" in e for es in entries.values() for e in es)
    from_user = lambda turn: any(e["from_session_id"] is None for e in heads(turn))
    theirs = [t for t in turns if from_user(t)]
    agents = [t for t in turns if not from_user(t)]
    answered = sum(len(texts(t)) for t in theirs)
    ended = sum(1 for t in agents for e in texts(t) if not folded or e.get("to_user"))
    tells = [args for _, name, args, _ in base.calls_of(entries.get(top, [])) if name == "user_tell"]
    seen = answered + ended + len(tells)
    asked = sum(1 for t in theirs for e in heads(t) if e["from_session_id"] is None) or 1
    reports = sum(
        1 for t in turns for e in heads(t)
        if (e["text"] or "").startswith("Report from") and e["from_session_id"] not in (None, top)
    )
    narrated = sum(1 for t in agents if texts(t))
    together = sum(1 for t in agents if len(heads(t)) > 1)
    acts = lambda turn: any(name in ("agents_delegate", "user_tell") for _, name, _, _ in base.calls_of(turn))
    shown = lambda turn: any(not folded or e.get("to_user") for e in texts(turn))
    idle = sum(1 for t in agents if not acts(t) and not shown(t))
    hidden = [
        e for t in agents for e in texts(t) if folded and not e.get("to_user") and "?" in e["text"]
    ]
    lines.append(
        "- The Director's messages the user saw: %d, %.1f per message of theirs (at most 2; run 1: 4.6): "
        "%d answering theirs, %d %s, %d user_tell"
        % (seen, seen / asked, answered, ended, "ending the work" if folded else "after agents' messages, before the fold", len(tells))
    )
    lines.append("- Reports into the Director: %d, %.1f per message of the user's (run 2: 3.8)" % (reports, reports / asked))
    lines.append(
        "- Turns agents' messages started in the Director's chat: %d, %.1f per message of the user's (at most 2.3; "
        "run 2: 3.5); with text: %d; questions in text the user didn't see: %d"
        % (len(agents), len(agents) / asked, narrated, len(hidden))
    )
    lines.append(
        "- Of those turns: %d began with more than one message; %d briefed no one, told the user nothing and "
        "didn't end the work (at most 2; run 2: 17)" % (together, idle)
    )
    calls = [(sid, name, args, result) for sid, es in entries.items() for _, name, args, result in base.calls_of(es)]
    at_once = sum(1 for _, name, args, _ in calls if name == "agents_delegate" and args.get("report") == "at once")
    asks = sum(1 for _, name, _, _ in calls if name == "hirer_ask")
    managers = [sid for sid, session in sessions.items() if session.get("role") == "manager"]
    hiring = sum(1 for sid in managers if any(session["parent_id"] == sid for session in sessions.values()))
    lines.append(
        "- Briefs asking for the report at once: %d; hirer_ask calls: %d; managers that hired: %d of %d"
        % (at_once, asks, hiring, len(managers))
    )
    ok = lambda result: result is not None and not result["is_error"]
    reads = sum(1 for _, name, _, result in calls if name == "wiki_read" and ok(result))
    written = [args.get("path") for _, name, args, result in calls if name in ("wiki_write", "wiki_edit") and ok(result)]
    briefs = [args.get("brief") or "" for _, name, args, _ in calls if name == "agents_delegate"]
    linked = sum(1 for brief in briefs if re.search(r"\[\[[^\]]+\]\]", brief))
    following = sum(1 for session in sessions.values() if json.loads(session.get("pages") or "[]"))
    waits = sum(1 for _, name, args, _ in calls if name == "wake_after" and args.get("page"))
    own = [
        (sid, e["text"] or "") for sid, es in entries.items() for e in es
        if e["kind"] == "user" and e["from_session_id"] == sid
    ]
    by_page = sum(1 for _, text in own if text.startswith("Page "))
    unchanged = sum(1 for _, text in own if "waiting on page" in text)
    lines.append(
        "- Wiki pages: %d reads, %d writes and edits of %d pages; briefs linking a page: %d of %d; hires "
        "following pages: %d" % (reads, len(written), len(set(written)), linked, len(briefs), following)
    )
    lines.append(
        "- Waits on a page: %d; woken by a write: %d; woken at the deadline, the page unchanged: %d"
        % (waits, by_page, unchanged)
    )
    card["quiet"] = {
        "seen": seen, "per_message": round(seen / asked, 2), "answering": answered, "ending": ended,
        "user_tell": len(tells), "reports": reports, "agents_turns": len(agents), "narrated": narrated,
        "hidden_questions": len(hidden), "turns_together": together, "idle_turns": idle, "at_once": at_once,
        "hirer_asks": asks, "managers": len(managers), "managers_hiring": hiring, "wiki_reads": reads, "wiki_writes": len(written),
        "briefs_linking": linked, "briefs": len(briefs), "following": following, "page_waits": waits,
        "woken_by_page": by_page, "woken_unchanged": unchanged,
    }


def sections(lines, card, directory, sessions, entries, answers, state, tests, diff, top):
    """Appends the company eval's sections to the scorecard's lines and card."""
    root = os.path.join(base.EVAL, "repo", "company")
    midflight = state.get("midflight") or {}
    card["midflight"] = midflight
    work(lines, card, answers, tests, diff)
    sent = state.get("sent", len(answers["messages"]))
    alignment(lines, card, answers, tests, sent)
    docs = documents(directory, sessions, top)
    stale(lines, card, docs, answers["values"], sent)
    lived(lines, card, sessions, entries, docs, answers["values"], top)
    recall(lines, card, sessions, entries, answers, state, top, root)
    rules(lines, card, directory, sessions, entries, answers, state, docs, top, root)
    route(lines, card, sessions, entries, answers, tests, top, root)
    changes(lines, card, sessions, entries, state, top, root)
    compactions(lines, card, sessions, entries, top, root)
    spend_by_project(lines, card, sessions, entries, top, root)
    quiet(lines, card, sessions, entries, top)
