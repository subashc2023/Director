#!/usr/bin/env python3
"""Reads one agent's transcript from a swarm eval run (plans/swarm-eval.md).

    read.py <run>                  the tree: every agent, its parent, role, calls and spend
    read.py <run> <agent> [--full] one agent's chat, oldest first; results cut unless --full

Reads SWARM_EVAL_DIR/runs/<run>/director.db, or the live data folder while a run is going.
"""

import json
import os
import sqlite3
import sys

EVAL = os.path.realpath(os.environ.get("SWARM_EVAL_DIR", "/private/tmp/director-swarm-eval"))


def open_db(run):
    path = os.path.join(EVAL, "runs", run, "director.db")
    if not os.path.exists(path):
        path = os.path.join(EVAL, "data", "director.db")
    db = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
    db.row_factory = sqlite3.Row
    return db


def cut(text, limit):
    text = text or ""
    if limit is None or len(text) <= limit:
        return text
    return text[: limit // 2] + f"\n[… {len(text) - limit:,} characters …]\n" + text[-limit // 2 :]


def tree(db):
    rows = db.execute(
        """SELECT s.id, s.parent_id, s.role, s.title, s.model, s.paused, s.budget_nanos,
                  COUNT(e.id) FILTER (WHERE e.kind = 'assistant') AS calls,
                  COALESCE(SUM(e.cost_nanos), 0) AS cost,
                  MAX(e.prompt_tokens) AS largest,
                  COUNT(e.id) FILTER (WHERE e.kind = 'compaction') AS compactions
           FROM chat_sessions s LEFT JOIN chat_entries e ON e.session_id = s.id
           GROUP BY s.id ORDER BY s.id"""
    ).fetchall()
    children = {}
    for r in rows:
        children.setdefault(r["parent_id"], []).append(r)

    def show(parent, level):
        for r in children.get(parent, []):
            budget = f" budget ${r['budget_nanos'] / 1e9:.2f}" if r["budget_nanos"] else ""
            paused = f" PAUSED {r['paused']}" if r["paused"] else ""
            print(
                f"{'  ' * level}#{r['id']} {r['role']} {r['model']} \"{r['title']}\": "
                f"{r['calls']} calls, ${r['cost'] / 1e9:.3f}, largest {r['largest'] or 0:,}"
                f", compactions {r['compactions']}{budget}{paused}"
            )
            show(r["id"], level + 1)

    show(None, 0)


def chat(db, sid, limit):
    for e in db.execute("SELECT * FROM chat_entries WHERE session_id = ? ORDER BY id", (sid,)):
        at = e["created_at"][11:19]
        kind = e["kind"]
        if kind == "user":
            source = f"from #{e['from_session_id']}" if e["from_session_id"] else "from the user"
            print(f"\n== {e['id']} {at} USER {source}\n{cut(e['text'], limit and limit * 4)}")
        elif kind == "assistant":
            tokens = (
                f"prompt {e['prompt_tokens'] or 0:,} (cached {e['cached_tokens'] or 0:,}, "
                f"written {e['cache_write_tokens'] or 0:,}), out {e['completion_tokens'] or 0:,}, "
                f"${(e['cost_nanos'] or 0) / 1e9:.4f}, {(e['call_ms'] or 0) / 1000:.1f}s"
            )
            print(f"\n== {e['id']} {at} ASSISTANT [{tokens}]")
            if e["text"]:
                print(cut(e["text"], limit and limit * 4))
            for call in json.loads(e["tool_calls"] or "[]"):
                name = call.get("name") or call.get("function", {}).get("name")
                args = call.get("arguments") or call.get("function", {}).get("arguments")
                print(f"  -> {name} {cut(args if isinstance(args, str) else json.dumps(args), limit)}")
        elif kind == "tool_result":
            error = " ERROR" if e["is_error"] else ""
            took = f" {e['duration_ms'] / 1000:.1f}s" if e["duration_ms"] is not None else ""
            print(f"  <- {e['tool_name']}{error}{took}: {cut(e['text'], limit)}")
        elif kind == "compaction":
            print(
                f"\n== {e['id']} {at} COMPACTION from {e['tokens_before']:,} tokens, kept from "
                f"{e['first_kept_id']}, ${(e['cost_nanos'] or 0) / 1e9:.3f}, "
                f"{(e['call_ms'] or 0) / 1000:.0f}s\n{cut(e['text'], limit and limit * 8)}"
            )
        elif kind in ("notice", "system", "context"):
            print(f"\n== {e['id']} {at} {kind.upper()}: {cut(e['text'], 300 if kind != 'notice' else None)}")


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    if not args:
        sys.exit(__doc__)
    db = open_db(args[0])
    if len(args) == 1:
        tree(db)
    else:
        chat(db, int(args[1]), None if "--full" in sys.argv else 600)


if __name__ == "__main__":
    main()
