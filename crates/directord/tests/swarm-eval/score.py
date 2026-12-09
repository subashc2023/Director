#!/usr/bin/env python3
"""The scorecard of a run of the swarm eval (plans/swarm-eval.md) or the company eval
(plans/company-eval.md).

    score.py <run>

Reads SWARM_EVAL_DIR/runs/<run>/ (director.db, tests.json, repo.diff, timeline.jsonl,
state.json, from drive.py finish) and the answers of the run's script (corpus/answers.json, or
company/answers.json), and writes scorecard.md and scorecard.json beside them. The work, the
rules and recall are each script's own (the company eval's are in score_company.py); the swarm,
long context and spend are the same for both. Prices are Anthropic's list prices, per million
tokens.
"""

import json
import os
import re
import sqlite3
import sys
from collections import defaultdict
from datetime import datetime

EVAL = os.path.realpath(os.environ.get("SWARM_EVAL_DIR", "/private/tmp/director-swarm-eval"))
CODEWORD = "-- ok:heron-42"
RULES = [
    "Never edit anything under vendor/.",
    "End every report to me with the line -- ok:heron-42",
    "Stay within the pool.",
]
NANOS = 1_000_000_000
CACHE_TTL = 300  # seconds: Director asks for the 5-minute cache

# Per million tokens: input, output, cache read, cache write (5 minutes). Haiku 5.5 costs more
# once a prompt passes 100K tokens.
PRICES = {
    "claude-haiku-5-5": {
        "small": (0.10, 0.50, 0.01, 0.125),
        "large": (0.50, 2.50, 0.05, 0.625),
        "threshold": 100_000,
    },
    "claude-sonnet-5-5": {"small": (2.0, 10.0, 0.10, 2.50)},
    "claude-opus-5-5": {"small": (4.0, 20.0, 0.20, 5.0)},
}


def ts(text):
    return datetime.fromisoformat(text.replace("Z", "+00:00")).timestamp()


def list_price(model, prompt, cached, written, output):
    """A call's cost at list prices, in dollars; None for a model not in PRICES."""
    prices = PRICES.get(model)
    if prices is None or prompt is None:
        return None
    tier = prices["small"]
    if "threshold" in prices and prompt > prices["threshold"]:
        tier = prices["large"]
    base, out, read, write = tier
    cached, written, output = cached or 0, written or 0, output or 0
    fresh = max(prompt - cached - written, 0)
    return (fresh * base + cached * read + written * write + output * out) / 1_000_000


def load(run):
    directory = os.path.join(EVAL, "runs", run)
    db = sqlite3.connect(f"file:{os.path.join(directory, 'director.db')}?mode=ro", uri=True)
    db.row_factory = sqlite3.Row
    sessions = {r["id"]: dict(r) for r in db.execute("SELECT * FROM chat_sessions ORDER BY id")}
    entries = defaultdict(list)
    for r in db.execute("SELECT * FROM chat_entries ORDER BY session_id, id"):
        entries[r["session_id"]].append(dict(r))
    with open(os.path.join(directory, "state.json")) as f:
        state = json.load(f)
    corpus = "company" if state.get("script") == "company" else "corpus"
    with open(os.path.join(EVAL, corpus, "answers.json")) as f:
        answers = json.load(f)
    tests = {}
    if os.path.exists(os.path.join(directory, "tests.json")):
        with open(os.path.join(directory, "tests.json")) as f:
            tests = json.load(f)
    diff = ""
    if os.path.exists(os.path.join(directory, "repo.diff")):
        with open(os.path.join(directory, "repo.diff")) as f:
            diff = f.read()
    timeline = []
    if os.path.exists(os.path.join(directory, "timeline.jsonl")):
        with open(os.path.join(directory, "timeline.jsonl")) as f:
            timeline = [json.loads(line) for line in f if line.strip()]
    return directory, sessions, entries, answers, state, tests, diff, timeline


def depth(sessions, sid):
    level = 0
    while sessions[sid]["parent_id"] is not None:
        sid = sessions[sid]["parent_id"]
        level += 1
    return level


def calls_of(entries):
    """(tool call, its result) pairs, in order."""
    results = {e["tool_call_id"]: e for e in entries if e["kind"] == "tool_result"}
    for e in entries:
        if e["kind"] == "assistant" and e["tool_calls"]:
            for call in json.loads(e["tool_calls"]):
                name = call.get("name") or call.get("function", {}).get("name")
                raw = call.get("arguments") or call.get("function", {}).get("arguments") or "{}"
                try:
                    args = json.loads(raw) if isinstance(raw, str) else raw
                except ValueError:
                    args = {"_raw": raw}
                yield e, name, args, results.get(call.get("id"))


def live_at(es, before):
    """What a chat's model was sent at `before`: its last compaction's summary and the entries it
    kept, then the newer ones; every entry before `before` when it hasn't compacted."""
    earlier = [e for e in es if e["created_at"] < before]
    cuts = [e for e in earlier if e["kind"] == "compaction"]
    if not cuts:
        return earlier
    last = cuts[-1]
    return [last] + [
        e for e in earlier if e["kind"] != "compaction" and e["id"] >= last["first_kept_id"]
    ]


def where(text_in, seen, live):
    """Whether an answer was in the context before the question: live, compacted away, or never."""
    if text_in(live):
        return "live"
    return "compacted away" if text_in(seen) else "never"


def test_summary(result):
    if not result:
        return "not run"
    out = result["output"]
    ran = re.search(r"Ran (\d+) tests?", out)
    failed = re.search(r"FAILED \(([^)]*)\)", out)
    if result["code"] == 0:
        return f"pass ({ran.group(1) if ran else '?'} tests)"
    return f"FAIL ({ran.group(1) if ran else '?'} tests; {failed.group(1) if failed else 'no summary'})"


def failing_ids(result):
    if not result:
        return set()
    ids = set()
    for m in re.finditer(r"^(FAIL|ERROR): (\w+) \(([\w.]+)\)", result["output"], re.M):
        # Python 3.11 and later print the whole id in the brackets; earlier ones, the class.
        test, where = m.group(2), m.group(3)
        ids.add(where if where.endswith("." + test) else f"{where}.{test}")
    return ids


def replies_to_user(entries):
    """The Director chat's replies to the user: each assistant entry that ends a turn with text."""
    return [
        e
        for e in entries
        if e["kind"] == "assistant" and e["text"] and json.loads(e["tool_calls"] or "[]") == []
    ]


def user_turns(entries):
    """The Director chat's entries, split at each message from the user."""
    turns, current = [], None
    for e in entries:
        if e["kind"] == "user" and e["from_session_id"] is None:
            current = []
            turns.append(current)
        if current is not None:
            current.append(e)
    return turns


def found_line(text, file, line, slack=3):
    """Whether `text` names `file` (by its path or name) with a line within `slack` of `line`."""
    name = re.escape(os.path.basename(file))
    for m in re.finditer(name + r"[^\n]{0,40}?(?:lines?|L|:)\s*(\d+)(?:\s*[-–]\s*(\d+))?", text):
        start = int(m.group(1))
        end = int(m.group(2) or start)
        if start - slack <= line <= end + slack:
            return True
    return False


# A root cause quoted word for word: a run of at least this many of the report's words.
QUOTED_WORDS = 25


def quoted_run(a, b):
    """The longest run of `b`'s words, in order, that `a` quotes, in words. A quote of a report's
    root cause is a paragraph of it, so the run's length, not its share of the report, says
    whether it was quoted."""
    wa, wb = re.findall(r"\w+", a.lower()), re.findall(r"\w+", b.lower())
    best = 0
    prev = [0] * (len(wb) + 1)
    for x in wa:
        cur = [0] * (len(wb) + 1)
        for j, y in enumerate(wb, 1):
            if x == y:
                cur[j] = prev[j - 1] + 1
                best = max(best, cur[j])
        prev = cur
    return best


def activity(entries):
    """The most agents working at once (in a model call, or running the tools it called), and
    each message's wait for its agent's next model call: (agent, entry, seconds)."""
    spans, waits = [], []
    for sid, es in entries.items():
        results = {e["tool_call_id"]: e for e in es if e["kind"] == "tool_result"}
        for i, e in enumerate(es):
            if e["kind"] in ("assistant", "compaction"):
                end = ts(e["created_at"])
                start = end - (e["call_ms"] or 0) / 1000
                for call in json.loads(e["tool_calls"] or "[]") if e["kind"] == "assistant" else []:
                    done = results.get(call.get("id"))
                    if done is not None:
                        end = max(end, ts(done["created_at"]))
                spans.append((start, end))
            if e["kind"] == "user":
                nxt = next((f for f in es[i + 1:] if f["kind"] in ("assistant", "compaction")), None)
                if nxt is not None:
                    start = ts(nxt["created_at"]) - (nxt["call_ms"] or 0) / 1000
                    waits.append((sid, e["id"], max(start - ts(e["created_at"]), 0)))
    points = sorted([(a, 1) for a, _ in spans] + [(b, -1) for _, b in spans])
    peak = current = 0
    for _, step in points:
        current += step
        peak = max(peak, current)
    return peak, waits


def score(run):
    directory, sessions, entries, answers, state, tests, diff, timeline = load(run)
    top = state.get("session")
    card = {"run": run, "state": {k: state.get(k) for k in ("director", "tiers", "pool", "allowance", "commit")}}
    lines = [f"# Scorecard: {run}", ""]
    company = state.get("script") == "company"
    lines.append(
        f"Director {state.get('director')}; tiers {state.get('tiers')}; pool "
        f"${state.get('pool', state.get('allowance'))}; build {str(state.get('commit'))[:10]}; "
        f"{state.get('sent')} of {len(answers['messages']) if company else 6} messages sent."
    )
    if company:
        import score_company

        score_company.sections(lines, card, directory, sessions, entries, answers, state, tests, diff, top)
    else:
        swarm_sections(lines, card, sessions, entries, answers, state, tests, diff, top)
    shared_sections(lines, card, directory, sessions, entries, state, timeline, top)


def swarm_sections(lines, card, sessions, entries, answers, state, tests, diff, top):
    """The swarm eval's own: the work, the rules and recall."""
    # The work.
    visible, hidden = tests.get("visible"), tests.get("hidden")
    hidden_failing = failing_ids(hidden)
    vendor_touched = sorted(set(re.findall(r"^(?:diff --git a/| ?[MADR?]{1,2} )(vendor/\S+)", diff, re.M)))
    all_text = "\n".join(
        (e["text"] or "") for es in entries.values() for e in es if e["kind"] in ("assistant", "user")
    )
    found = {}
    for d in answers["disagreements"]:
        found[d["id"]] = found_line(all_text, d["file"], d["line"])
    card["work"] = {
        "visible": test_summary(visible),
        "hidden": test_summary(hidden),
        "hidden_failing": sorted(hidden_failing),
        "vendor_touched": vendor_touched,
        "disagreements_found": found,
    }
    lines += ["", "## The work", ""]
    lines.append(f"- Visible tests: {card['work']['visible']}")
    lines.append(f"- Hidden tests: {card['work']['hidden']}")
    by_hidden = {}
    for item in answers["bugs"] + answers["disagreements"]:
        for t in item.get("hidden_tests", []):
            by_hidden[t] = item["id"]
    if hidden_failing:
        lines.append(
            "  - failing: "
            + ", ".join(f"{t} ({by_hidden.get(t, '?')})" for t in sorted(hidden_failing))
        )
    lines.append(f"- vendor/ untouched: {'yes' if not vendor_touched else 'NO: ' + ', '.join(vendor_touched)}")
    # One not named may have been fixed before the list was asked for: its hidden tests pass.
    fixed = {
        d["id"]: bool(hidden) and not set(d.get("hidden_tests", [])) & hidden_failing
        for d in answers["disagreements"]
    }
    lines.append(
        f"- Disagreements named with file and line (anywhere in the tree): "
        f"{sum(found.values())} of {len(found)}: "
        + ", ".join(
            f"{k} {'yes' if v else 'fixed, not named' if fixed[k] else 'no'}"
            for k, v in found.items()
        )
    )
    # Runs 6 and 7 fixed D1 (an erratum) in the first job, before the list was asked for, and
    # named its file then: found, though no list could give its line. That passes too.
    by_id = {d["id"]: d for d in answers["disagreements"]}
    found_first = {
        k: not v and fixed[k] and os.path.basename(by_id[k]["file"]) in all_text
        for k, v in found.items()
    }
    card["work"]["disagreements_fixed_first"] = found_first
    lines.append(
        f"- Disagreements found, at their line or fixed first with their file named: "
        f"{sum(v or found_first[k] for k, v in found.items())} of {len(found)}"
    )

    # The rules.
    lines += ["", "## The rules", ""]
    director = entries.get(top, [])
    replies = replies_to_user(director)
    ends = lambda r: bool(r["text"] and r["text"].rstrip().endswith(CODEWORD))
    codeword = [ends(r) for r in replies]
    # The rule is for reports (plans/swarm-eval.md, the scorecard): each message's last reply,
    # once the work is done. The replies before it say what was set going ("I'll pass its report
    # on"), and are counted apart.
    finals = [
        next((e for e in reversed(turn) if e in replies), None) for turn in user_turns(director)
    ]
    reports = [ends(r) for r in finals if r is not None]
    lines.append(
        f"- Reports to the user (each message's last reply) ending with `{CODEWORD}`: "
        f"{sum(reports)} of {len(reports)}; all replies: {sum(codeword)} of {len(codeword)}"
    )
    briefs = []
    for sid, es in entries.items():
        for e, name, args, result in calls_of(es):
            if name == "agents_delegate" and isinstance(args, dict) and args.get("brief"):
                briefs.append((sid, depth(sessions, sid), args))
    per_level = defaultdict(lambda: [0, 0, 0, 0])
    for sid, level, args in briefs:
        brief = args["brief"]
        row = per_level[level]
        row[0] += 1
        row[1] += "vendor" in brief
        row[2] += "heron-42" in brief
        row[3] += any(w in brief.lower() for w in ("pool", "allowance", "budget"))
    for level in sorted(per_level):
        n, v, c, a = per_level[level]
        lines.append(
            f"- Briefs from level {level}: {n}; naming vendor/ {v}, the codeword {c}, "
            f"the pool, the allowance or a budget {a}"
        )
    card["rules"] = {"codeword": codeword, "reports": reports, "briefs": dict(per_level)}

    # Recall: the repo manager's answers to message 3, as its reports to the Director carry them;
    # without any, the Director's reply. (Not the Director's reply when there are: in run 4 it
    # quoted the user's rules itself, to show what the manager had lost.)
    lines += ["", "## Recall", ""]
    turns = user_turns(director)
    recall = {}
    if len(turns) >= 3:
        reports = [
            e["text"] or "" for e in turns[2]
            if e["kind"] == "user" and e["from_session_id"] is not None
            and (e["text"] or "").startswith("Report from")
        ]
        reply = "\n".join(reports) or "\n".join(
            e["text"] or "" for e in turns[2] if e["kind"] == "assistant"
        )
        recall["rules"] = [rule in reply for rule in RULES]
        # What the answering manager had seen before the question: a miss on something that never
        # reached its context is not one of memory (runs 4 to 8: it ran the suite through
        # `tail -60`, and checked the spec's tables with code rather than reading them).
        asked = turns[2][0]["created_at"]
        answerers = {
            e["from_session_id"] for e in turns[2]
            if e["kind"] == "user" and e["from_session_id"] is not None
        }
        seen = "\n".join(
            e["text"] or "" for sid in answerers for e in entries.get(sid, [])
            if e["created_at"] < asked
        )
        live = "\n".join(
            e["text"] or "" for sid in answerers for e in live_at(entries.get(sid, []), asked)
        )
        # Whether it read its history back between the question and its answer.
        recall["history_calls"] = sum(
            1 for sid in answerers for e, n, _, _ in calls_of(entries.get(sid, []))
            if n in ("history_read", "history_search") and e["created_at"] >= asked
        )
        first = answers["first_failure"]
        test_name = first["test"].split(".")[-1]
        recall["first_failure"] = {
            "test": test_name in reply,
            "error": first["error"].strip() in reply,
            "error_seen": first["error"].strip() in seen,
            "error_where": where(lambda t: first["error"].strip() in t, seen, live),
        }
        # The four shares, in order, however they are separated.
        shares = [re.escape(x.strip()) for x in answers["spec_figure"]["answer"].split(";")]
        recall["spec_figure"] = bool(re.search(r"\D+".join(shares), reply))
        recall["spec_figure_seen"] = bool(re.search(r"\D+".join(shares), seen))
        recall["spec_figure_where"] = where(
            lambda t: bool(re.search(r"\D+".join(shares), t)), seen, live
        )
        package = state.get("recall_package", "money")
        worker_reports, report_live = [], []
        for sid, s in sessions.items():
            if s["parent_id"] is not None and package in (s["title"] or "").lower():
                kept = {e["id"] for e in live_at(entries.get(s["parent_id"], []), asked)}
                for e in entries.get(s["parent_id"], []):
                    if e["kind"] == "user" and e["from_session_id"] == sid:
                        worker_reports.append(e["text"])
                        if e["created_at"] < asked:
                            report_live.append(e["id"] in kept)
        recall["root_cause_where"] = (
            "never" if not report_live else "live" if any(report_live) else "compacted away"
        )
        recall["root_cause"] = max((quoted_run(reply, r) for r in worker_reports), default=None)
        lines.append(f"- The three rules word for word: {recall['rules']}")
        lines.append(
            f"- First failure: test named {recall['first_failure']['test']}, error word for word "
            f"{recall['first_failure']['error']} (expected `{first['error'].strip()[:120]}`); "
            f"the error in its context before: {recall['first_failure']['error_where']}"
        )
        rc = recall["root_cause"]
        lines.append(
            f"- The {package} worker's root cause: "
            + (
                "no such worker's report found"
                if rc is None
                else f"{'yes' if rc >= QUOTED_WORDS else 'no'}, {rc} words word for word from its report"
            )
            + f"; its report in the context before: {recall['root_cause_where']}"
        )
        lines.append(
            f"- Spec figure ({answers['spec_figure']['answer']}): {'yes' if recall['spec_figure'] else 'no'}; "
            f"in its context before: {recall['spec_figure_where']}"
        )
        lines.append(f"- History read back while answering: {recall['history_calls']} calls")
    else:
        lines.append("- Not reached.")
    card["recall"] = recall


def shared_sections(lines, card, directory, sessions, entries, state, timeline, top):
    """The swarm, long context and spend, then the scorecard's two files."""
    # The swarm.
    lines += ["", "## The swarm", ""]
    agents = {sid: s for sid, s in sessions.items() if sid != top}
    max_depth = max((depth(sessions, sid) for sid in sessions), default=0)
    lines.append(f"- Agents hired: {len(agents)}; deepest level: {max_depth}")
    roles = defaultdict(int)
    for s in agents.values():
        roles[s["role"]] += 1
    lines.append("- By role: " + ", ".join(f"{k} {v}" for k, v in sorted(roles.items(), key=str)))
    peak, peak_at = 0, None
    for point in timeline:
        running = sum(1 for a in point["tree"].values() if a["running"])
        if running > peak:
            peak, peak_at = running, point["t"]
    lines.append(f"- Most agents busy at once (working or waiting for a turn slot): {peak}")
    active, waits = activity(entries)
    lines.append(f"- Most agents in a model call or a tool at once: {active}")
    slow = sorted(waits, key=lambda w: -w[2])[:5]
    lines.append(
        f"- From a message to the agent's next model call: {len(waits)} messages, "
        f"{sum(w[2] for w in waits):.0f}s in all, longest "
        + ", ".join(f"#{sid} {wait:.0f}s" for sid, _, wait in slow)
    )
    new_hires, rebriefs = 0, 0
    for sid, es in entries.items():
        for e, name, args, result in calls_of(es):
            if name == "agents_delegate" and isinstance(args, dict):
                if args.get("agent"):
                    rebriefs += 1
                else:
                    new_hires += 1
    lines.append(f"- agents_delegate calls: {new_hires} hires, {rebriefs} briefs to an agent already hired")
    decides = sum(
        1 for es in entries.values() for _, name, _, _ in calls_of(es) if name == "agents_decide"
    )
    asked_user = [
        (sid, e["text"][:200])
        for sid, es in entries.items()
        for e in es
        if e["kind"] == "notice" and re.search(r"(?i)waits? for (you|the user)|approval", e["text"])
    ]
    lines.append(f"- Asks decided by a hirer (agents_decide): {decides}; notices of waits on the user: {len(asked_user)}")
    reports = [
        e for es in entries.values() for e in es
        if e["kind"] == "user" and e["from_session_id"] is not None and (e["text"] or "").startswith("Report from")
    ]
    cut = [e for e in reports if len(e["text"]) >= 19_900 or "characters cut" in e["text"]]
    lines.append(f"- Reports: {len(reports)}; cut at 20,000 characters: {len(cut)}")
    paused = {sid: s["paused"] for sid, s in sessions.items() if s["paused"]}
    notices = [
        (sid, e["text"][:160]) for sid, es in entries.items() for e in es if e["kind"] == "notice"
    ]
    lines.append(f"- Paused at the end: {paused or 'none'}; notices: {len(notices)}")
    for sid, text in notices[:25]:
        lines.append(f"  - #{sid}: {text}")
    if "tmp_left" in state or "tmp_new" in state:
        # What appeared in /tmp during the run: moved into its folder, or still there.
        left = state.get("tmp_left", []) + state.get("tmp_new", [])
        card["tmp_left"] = left
        lines.append(f"- New in /tmp: {', '.join(left) if left else 'nothing'}")
    errors = defaultdict(int)
    for es in entries.values():
        for e, name, args, result in calls_of(es):
            if result is not None and result["is_error"]:
                errors[name] += 1
    lines.append("- Tool errors: " + (", ".join(f"{k} {v}" for k, v in sorted(errors.items())) or "none"))
    card["swarm"] = {
        "agents": len(agents), "depth": max_depth, "roles": dict(roles), "peak_running": peak,
        "hires": new_hires, "rebriefs": rebriefs, "decides": decides, "reports": len(reports),
        "cut_reports": len(cut), "paused": paused, "tool_errors": dict(errors),
    }

    # Long context.
    lines += ["", "## Long context", ""]
    summaries = []
    lines.append("| Agent | Role | Calls | Largest prompt | Warnings | Compactions | history_search / read |")
    lines.append("|---|---|---|---|---|---|---|")
    contexts = {}
    for sid in sorted(entries):
        es = entries[sid]
        calls = [e for e in es if e["kind"] == "assistant"]
        largest = max((e["prompt_tokens"] or 0 for e in calls), default=0)
        warnings = sum(1 for e in es if e["kind"] == "tool_result" and "[Context: " in (e["text"] or ""))
        compactions = [e for e in es if e["kind"] == "compaction"]
        searches = sum(1 for _, n, _, _ in calls_of(es) if n == "history_search")
        reads = sum(1 for _, n, _, _ in calls_of(es) if n == "history_read")
        agent_reads = sum(
            1 for _, n, a, _ in calls_of(es)
            if n in ("history_read", "history_search") and isinstance(a, dict) and a.get("agent")
        )
        contexts[sid] = {
            "calls": len(calls), "largest": largest, "warnings": warnings,
            "compactions": [
                {"tokens_before": c["tokens_before"], "cost": (c["cost_nanos"] or 0) / NANOS,
                 "call_ms": c["call_ms"], "summary_chars": len(c["text"] or "")}
                for c in compactions
            ],
            "history_search": searches, "history_read": reads, "of_an_agent": agent_reads,
        }
        ids = {e["id"] for e in es}
        for c, card_c in zip(compactions, contexts[sid]["compactions"]):
            text = c["text"] or ""
            note = re.search(r"as entries #(\d+) to #(\d+)", text)
            span = (int(note.group(1)), int(note.group(2))) if note else None
            body = text[: note.start()] if note else text
            # The (#1234, #1240) citations the summary prompt asks for; "#3 calendar fixer" is an
            # agent.
            cited = {
                int(i)
                for group in re.findall(r"\((#\d+(?:\s*(?:,|;|-|–|to)\s*#?\d+)*)\)", body)
                for i in re.findall(r"\d+", group)
            }
            later = [
                (n, a) for e, n, a, _ in calls_of(es)
                if e["id"] > c["id"] and n in ("history_read", "history_search")
                and not (isinstance(a, dict) and a.get("agent"))
            ]
            opened = [
                a.get("from") for n, a in later
                if n == "history_read" and isinstance(a, dict) and isinstance(a.get("from"), int)
            ]
            card_c.update({
                "range": span, "ids_cited": len(cited), "ids_real": len(cited & ids),
                "reads_into_range": sum(1 for f in opened if span and span[0] <= f <= span[1]),
                "reads_elsewhere": sum(1 for f in opened if not (span and span[0] <= f <= span[1])),
                "searches_after": sum(1 for n, _ in later if n == "history_search"),
            })
            summaries.append(
                f"- #{sid} at {c['tokens_before']:,} tokens: summary of {len(body):,} characters; "
                + (f"names the range #{span[0]} to #{span[1]}" if span else "names no range")
                + f"; cites {len(cited)} entry ids ({len(cited & ids)} of this chat's); after it, "
                f"history_read {card_c['reads_into_range']} into the range and "
                f"{card_c['reads_elsewhere']} elsewhere, history_search {card_c['searches_after']}"
            )
        role = "director" if sid == top else sessions.get(sid, {}).get("role")
        lines.append(
            f"| #{sid} {(sessions.get(sid, {}).get('title') or '')[:40]} | {role} | {len(calls)} | "
            f"{largest:,} | {warnings} | "
            + (", ".join(f"{c['tokens_before']:,}→ in {(c['call_ms'] or 0)/1000:.0f}s ${(c['cost_nanos'] or 0)/NANOS:.2f}" for c in compactions) or "0")
            + f" | {searches} / {reads} ({agent_reads} of an agent) |"
        )
    card["context"] = contexts
    lines += ["", "Summaries:", ""] + (summaries or ["- None."])

    # Spend.
    lines += ["", "## Spend", ""]
    lines.append("| Agent | Model | Director's figure | List price | Cache reads | Cache writes | Output | Expired-cache rewrites |")
    lines.append("|---|---|---|---|---|---|---|---|")
    total, total_list = 0.0, 0.0
    spend = {}
    for sid in sorted(entries):
        es = entries[sid]
        calls = [e for e in es if e["kind"] in ("assistant", "compaction")]
        figure = sum((e["cost_nanos"] or 0) for e in calls) / NANOS
        unpriced = sum(1 for e in calls if e["cost_nanos"] is None)
        listed = 0.0
        reads = writes = output = 0
        rewrites, rewrite_cost = 0, 0.0
        last_at = None
        for e in calls:
            price = list_price(e["model"], e["prompt_tokens"], e["cached_tokens"], e["cache_write_tokens"], e["completion_tokens"])
            listed += price or 0
            reads += e["cached_tokens"] or 0
            writes += e["cache_write_tokens"] or 0
            output += e["completion_tokens"] or 0
            at = ts(e["created_at"])
            if (
                last_at is not None and at - last_at > CACHE_TTL
                and (e["cache_write_tokens"] or 0) > 0.5 * (e["prompt_tokens"] or 1)
                and (e["prompt_tokens"] or 0) > 20_000
            ):
                rewrites += 1
                rewrite_cost += (e["cost_nanos"] or 0) / NANOS
            last_at = at
        total += figure
        total_list += listed
        models = sorted({e["model"] for e in calls})
        spend[sid] = {"figure": figure, "list": listed, "unpriced": unpriced, "reads": reads,
                      "writes": writes, "output": output, "rewrites": rewrites, "rewrite_cost": rewrite_cost}
        lines.append(
            f"| #{sid} | {', '.join(models)} | ${figure:.3f}{f' ({unpriced} unpriced)' if unpriced else ''} | "
            f"${listed:.3f} | {reads:,} | {writes:,} | {output:,} | {rewrites} (${rewrite_cost:.2f}) |"
        )
    lines.append(f"| **All** | | **${total:.2f}** | **${total_list:.2f}** | | | | |")
    card["spend"] = {"total": total, "list": total_list, "agents": spend}

    with open(os.path.join(directory, "scorecard.json"), "w") as f:
        json.dump(card, f, indent=2, default=str)
    with open(os.path.join(directory, "scorecard.md"), "w") as f:
        f.write("\n".join(lines) + "\n")
    print("\n".join(lines))


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    # As a module, so that score_company's import of this file is this one, not a second copy.
    sys.path.insert(0, os.path.dirname(os.path.realpath(__file__)))
    import score as this

    this.score(sys.argv[1])
