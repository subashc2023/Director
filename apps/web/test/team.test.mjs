// Tests for the team view's data work (app/team.ts).
import assert from "node:assert/strict";
import { test } from "vitest";
import {
  axisOf,
  BREAK_PX,
  eventRows,
  gapLabel,
  liveSegments,
  mergeTeam,
  MIN_SEGMENT_PX,
  place,
  progress,
  reviewWords,
  showsRow,
  taskTree,
  ticks,
  timeline,
  timelineRows,
  totalsLines,
  xAt,
} from "../app/team.ts";

const T0 = Date.parse("2026-11-21T10:00:00.000Z");
const iso = (seconds) => new Date(T0 + seconds * 1000).toISOString();

const agent = (id, fields) => ({
  id,
  hired_by: null,
  level: 0,
  role: "worker",
  agent_type: null,
  title: `agent ${id}`,
  model: "m",
  folders: [],
  archived: false,
  tasks: [],
  ...fields,
});
const director = agent(1, { role: "foreman" });
const manager = agent(2, { role: "manager", hired_by: 1, level: 1, folders: ["C:\\dev\\app"] });
const worker = agent(3, { hired_by: 2, level: 2, agent_type: "Coder" });
const agents = [director, manager, worker];
const member = (a, live = null) => ({ agent: a, live });

let entry = 0;
/** An event `seconds` after T0, `ms` long. */
const event = (session, seconds, ms, measured, what) => ({ session, at: iso(seconds), ms, measured, what });
const call = (session, seconds, ms, fields = {}) =>
  event(session, seconds, ms, ms !== null && !("inferred" in fields), {
    kind: "call",
    entry: ++entry,
    provider: "p",
    model: "gpt-x",
    prompt_tokens: 4200,
    cached_tokens: 3654,
    completion_tokens: 310,
    cost: 120_000,
    tools: [],
    ...fields,
  });
const tool = (session, seconds, ms, callId, fields = {}) =>
  event(session, seconds, ms, ms !== null, {
    kind: "tool",
    entry: ++entry,
    call_id: callId,
    tool: "shell",
    head: "ls",
    is_error: false,
    error: null,
    spend: null,
    ...fields,
  });
const review = (session, seconds, ms, callId, fields = {}) =>
  event(session, seconds, ms, true, {
    kind: "review",
    call_id: callId,
    tool: "shell",
    stage: "screen",
    verdict: "allow",
    risk: null,
    screen_p: 0.12,
    model: null,
    cost: 50_000,
    screen_cost: 50_000,
    ...fields,
  });
const message = (session, seconds, from, sort, head = "hi") =>
  event(session, seconds, null, false, { kind: "message", entry: ++entry, from, sort, head });

const only = (segments, kind) => segments.filter((segment) => segment.kind === kind);

test("a measured call starts ms before its reply; an inferred one says about", () => {
  const { segments } = timeline({
    agents: agents.map((a) => member(a)),
    events: [call(1, 10, 4000), { ...call(1, 20, 6000), measured: false }],
  });
  const [measured, inferred] = only(segments, "call");
  assert.equal(measured.start, T0 + 6000);
  assert.equal(measured.end, T0 + 10_000);
  assert.equal(measured.about, false);
  assert.equal(inferred.start, T0 + 14_000);
  assert.equal(inferred.about, true);
  assert.deepEqual(measured.lines, ["Model call · gpt-x", "4.2k in (87% cached), 310 out", "4 s", "0.012¢"]);
  assert.ok(inferred.lines.includes("about 6 s"));
});

test("a review and a tool run end at their rows; a failed tool, or a call denied, is an error, and one left to someone is asked", () => {
  const { segments } = timeline({
    agents: agents.map((a) => member(a)),
    events: [
      review(2, 11, 800, "a", { stage: "review", screen_p: 0.62, model: "gem", risk: "medium" }),
      tool(2, 15, 3000, "a", { is_error: true }),
    ],
  });
  const [r] = only(segments, "review");
  assert.equal(r.tone, "review");
  assert.equal(r.start, T0 + 10_200);
  const [t] = only(segments, "tool");
  assert.equal(t.tone, "error");
  assert.equal(t.start, T0 + 12_000);
  const tones = (what) =>
    only(
      timeline({ agents: agents.map((a) => member(a)), events: [review(2, 11, 800, "a", what)] }).segments,
      "review",
    ).map((s) => s.tone);
  assert.deepEqual(tones({ stage: "rule", verdict: "deny", screen_p: null }), ["error"]);
  assert.deepEqual(tones({ stage: "unreviewed", verdict: "ask_user", screen_p: null }), ["asked"]);
  assert.deepEqual(tones({ stage: "screen", verdict: "allow", screen_p: 0.1 }), ["review"]);
});

test("a gap of over two seconds before a tool is a wait, for a decision when the review left it", () => {
  const events = [
    call(2, 10, 1000, { tools: ["shell", "shell"] }),
    review(2, 10.5, 400, "a", { stage: "unreviewed", verdict: "ask_user", screen_p: null, cost: 0, screen_cost: null }),
    tool(2, 70, 200, "a"),
    // The second tool follows the first at once: no wait, though it is long after the reply.
    tool(2, 70.5, 300, "b"),
  ];
  const waits = only(timeline({ agents: agents.map((a) => member(a)), events }).segments, "wait");
  assert.equal(waits.length, 1);
  assert.equal(waits[0].lines[0], "Waiting for a decision");
  assert.equal(waits[0].tone, "asked");
  assert.equal(waits[0].start, T0 + 10_500);
  assert.equal(waits[0].end, T0 + 69_800);
  // Under two seconds is no wait, and neither is a tool with no review.
  const quick = [call(2, 10, 1000, { tools: ["shell"] }), tool(2, 11.5, 100, "q")];
  assert.equal(only(timeline({ agents: agents.map((a) => member(a)), events: quick }).segments, "wait").length, 0);
  const plain = [call(2, 10, 1000, { tools: ["shell"] }), tool(2, 30, 100, "q")];
  assert.equal(
    only(timeline({ agents: agents.map((a) => member(a)), events: plain }).segments, "wait")[0].lines[0],
    "Waiting",
  );
});

test("a running turn is a live segment that grows to the clock: a slot, a call, or the running tool", () => {
  const slot = member(manager, { since: iso(5), waiting_for_slot: true });
  const calling = member(worker, { since: iso(8), waiting_for_slot: false });
  const running = member(director, { since: iso(20), waiting_for_slot: false });
  const events = [
    call(1, 20, 1000, { tools: ["shell", "file_read"] }),
    tool(1, 20.5, 100, "a"),
    call(3, 8, 1000, { tools: ["shell"] }),
    tool(3, 8.5, 100, "b"),
  ];
  const t = timeline({ agents: [running, slot, calling], events });
  assert.deepEqual(
    t.live.map((live) => [live.agent, live.label]),
    [
      [1, "Running file_read"],
      [2, "Waiting for a slot"],
      [3, "Calling m"],
    ],
  );
  const [grown] = liveSegments(t.live, T0 + 30_000);
  assert.equal(grown.start, T0 + 20_000);
  assert.equal(grown.end, T0 + 30_000);
  assert.deepEqual(grown.lines, ["Running file_read", "10 s"]);
});

test("rows follow the board, and archived agents fold into one row with what is below them", () => {
  const archivedWorker = agent(4, { hired_by: 2, level: 2, archived: true });
  const below = agent(5, { hired_by: 4, level: 3 });
  const rows = timelineRows([director, manager, worker, archivedWorker, below]);
  assert.deepEqual(
    rows.map((row) => (row.kind === "agent" ? [row.agent.id, row.depth] : ["archived", row.count])),
    [
      [1, 0],
      [2, 1],
      [3, 2],
      ["archived", 2],
    ],
  );
  // An archived agent has no segments, but what it did still sets the axis.
  const t = timeline({
    agents: [director, manager, archivedWorker].map((a) => member(a)),
    events: [call(4, 10, 1000)],
  });
  assert.equal(t.segments.length, 0);
  assert.equal(t.busy.length, 1);
});

test("a brief goes down and a report or ask goes up, from the sender's row to the receiver's", () => {
  const { handoffs } = timeline({
    agents: agents.map((a) => member(a)),
    events: [
      message(2, 10, 1, "brief"),
      message(1, 90, 2, "report"),
      message(1, 95, 3, "ask"),
      message(1, 99, null, "yours"),
      message(1, 100, 1, "wake"),
    ],
  });
  assert.deepEqual(
    handoffs.map((h) => [h.sort, h.from, h.to]),
    [
      ["brief", 1, 2],
      ["report", 2, 1],
      ["ask", 3, 1],
    ],
  );
});

test("idle gaps over two minutes are cut to a narrow break; segments are at least 2px", () => {
  const busy = [
    { start: T0, end: T0 + 10_000 },
    { start: T0 + 10_000 + 3 * 3_600_000, end: T0 + 20_000 + 3 * 3_600_000 },
  ];
  const axis = axisOf(busy, T0 + 20_000 + 3 * 3_600_000, 500);
  assert.deepEqual(
    axis.pieces.map((p) => p.gap),
    [false, true, false],
  );
  assert.equal(axis.pieces[1].w, BREAK_PX);
  assert.ok(Math.abs(axis.pieces[0].w + axis.pieces[2].w + BREAK_PX - 500) < 1e-9);
  assert.equal(gapLabel(3 * 3_600_000), "3 h");
  // Both spans are 10 s, so they share the rest equally; the break takes its width however long.
  assert.equal(axis.pieces[0].w, axis.pieces[2].w);
  assert.equal(xAt(axis, T0), 0);
  assert.equal(xAt(axis, T0 + 10_000), axis.pieces[0].w);
  // A gap under two minutes stays on the scale.
  const joined = axisOf(
    [
      { start: T0, end: T0 + 1000 },
      { start: T0 + 100_000, end: T0 + 101_000 },
    ],
    T0 + 101_000,
    500,
  );
  assert.equal(joined.pieces.length, 1);
  // An instant gets two pixels.
  const instant = place(axis, T0 + 5000, T0 + 5000);
  assert.equal(instant.w, MIN_SEGMENT_PX);
  assert.ok(ticks(axis).every((tick) => tick.x >= 0 && tick.x <= 500));
  // Nothing at all is still an axis.
  assert.equal(axisOf([], T0, 300).pieces.length, 1);
});

test("a tool and its review are one row, worded by who decided, with Jev's spend and the reviewer's apart", () => {
  const events = [
    message(2, 1, 1, "brief", "Do the thing"),
    review(3, 10, 300, "a", {
      stage: "review",
      screen_p: 0.62,
      model: "gemini-3.8-flash",
      risk: "medium",
      cost: 900_000,
      screen_cost: 100_000,
    }),
    tool(3, 11, 200, "a", { spend: 2_000_000 }),
    review(3, 12, 5, "b", { stage: "rule", verdict: "deny", screen_p: null, cost: 0, screen_cost: null }),
    tool(3, 12, null, "b", { is_error: true }),
    review(3, 13, 300, "c", { stage: "unreviewed", verdict: "ask_user", screen_p: null, cost: 0, screen_cost: null }),
    review(2, 14, 300, "d"),
    tool(2, 15, 10, "d"),
    // A call waiting for a decision has its review and no result yet.
    review(3, 16, 300, "e", { stage: "unreviewed", verdict: "ask_user", screen_p: null, cost: 0, screen_cost: null }),
    call(3, 17, 2000),
  ];
  const rows = eventRows(events, agents);
  const a = rows.find((r) => r.kind === "tool" && r.review?.includes("reviewer"));
  assert.equal(a.review, "Jev 0.62 → reviewer gemini-3.8-flash · medium risk · allowed");
  assert.deepEqual(a.spend, [
    { who: "Jev", nanos: 100_000 },
    { who: "Reviewer", nanos: 800_000 },
    { who: "Tool", nanos: 2_000_000 },
  ]);
  assert.ok(rows.some((r) => r.review === "Rules: denied" && r.kind === "tool" && r.error));
  // A worker's ask goes to its hirer, the manager; a manager's would go to the Director.
  assert.ok(rows.some((r) => r.review === "Not reviewed · asked the manager" && r.kind === "review"));
  assert.ok(rows.some((r) => r.review === "Jev 0.12 · ran" && r.session === 2));
  // The merged reviews have no row of their own: two are left, whose calls have no result.
  assert.equal(rows.filter((r) => r.kind === "review").length, 2);
  assert.equal(rows.filter((r) => r.kind === "tool").length, 3);
  assert.equal(rows[0].kind, "call");
  assert.equal(rows.find((r) => r.kind === "message").label, "Brief from Director #1");
});

test("a review's spend splits as the daemon's totals do, whatever its stage", () => {
  const spend = (fields) => eventRows([review(3, 10, 300, "f", fields)], agents)[0].spend;
  // Jev passed it on and the reviewer was paid, but its reply couldn't be read.
  assert.deepEqual(
    spend({ stage: "unreviewed", verdict: "ask_user", screen_p: 0.7, cost: 900_000, screen_cost: 100_000 }),
    [
      { who: "Jev", nanos: 100_000 },
      { who: "Reviewer", nanos: 800_000 },
    ],
  );
  // From before `screen_nanos`: Jev's alone when Jev decided it, else all the reviewer's.
  assert.deepEqual(spend({ stage: "screen", cost: 30, screen_cost: null }), [{ who: "Jev", nanos: 30 }]);
  assert.deepEqual(spend({ stage: "review", cost: 500, screen_cost: null }), [{ who: "Reviewer", nanos: 500 }]);
});

test("a review's words for each stage", () => {
  const base = {
    kind: "review",
    tool: "shell",
    verdict: "allow",
    risk: null,
    screen_p: null,
    model: null,
    cost: 0,
    screen_cost: null,
  };
  assert.equal(reviewWords({ ...base, stage: "rule", verdict: "deny" }, "you"), "Rules: denied");
  assert.equal(reviewWords({ ...base, stage: "screen", screen_p: 0.12 }, "you"), "Jev 0.12 · ran");
  assert.equal(
    reviewWords({ ...base, stage: "screen", screen_p: 0.2, verdict: "ask_user" }, "the manager"),
    "Jev 0.20 · asked the manager",
  );
  assert.equal(
    reviewWords({ ...base, stage: "review", model: "m", risk: "low" }, "you"),
    "Reviewer m · low risk · allowed",
  );
  assert.equal(reviewWords({ ...base, stage: "unreviewed", verdict: "ask_user" }, "you"), "Not reviewed · asked you");
  assert.equal(reviewWords({ ...base, stage: "allowance" }, "you"), "Run anyway · you allowed it");
});

test("a chat you started asks you; the filters pick what failed, calls, tools, sentinel rows, messages and one agent", () => {
  const events = [
    review(1, 5, 300, "x", { stage: "unreviewed", verdict: "ask_user", screen_p: null, cost: 0, screen_cost: null }),
    tool(1, 6, 100, "x"),
    call(2, 7, 1000),
    message(2, 8, 1, "brief"),
    tool(3, 9, 40, "y", { is_error: true, error: "shell: no such folder" }),
  ];
  const rows = eventRows(events, agents);
  assert.equal(rows.find((r) => r.kind === "tool" && !r.error).review, "Not reviewed · asked you");
  const shown = (filter, who = null) => rows.filter((r) => showsRow(r, filter, who)).map((r) => r.kind);
  assert.deepEqual(shown("all"), ["tool", "message", "call", "tool"]);
  assert.deepEqual(shown("calls"), ["call"]);
  assert.deepEqual(shown("tools"), ["tool", "tool"]);
  // What failed, with why: the tool's own name isn't said twice.
  assert.deepEqual(
    rows.filter((r) => showsRow(r, "failed", null)).map((r) => [r.label, r.error, r.reason]),
    [["shell", true, "no such folder"]],
  );
  assert.equal(rows.find((r) => r.kind === "tool" && !r.error).reason, null);
  assert.deepEqual(shown("sentinel"), ["tool"]);
  assert.deepEqual(shown("messages"), ["message"]);
  assert.deepEqual(shown("all", 2), ["message", "call"]);
});

test("a model is named as the chat list names it, with its id kept for the tooltip", () => {
  const [row] = eventRows([call(2, 7, 1000, { model: "anthropic/claude-sonnet-4.5" })], agents);
  assert.deepEqual([row.label, row.full], ["Sonnet 4.5", "anthropic/claude-sonnet-4.5"]);
  const [segment] = timeline({
    agents: agents.map((a) => member(a)),
    events: [call(2, 7, 1000, { model: "anthropic/claude-sonnet-4.5" })],
  }).segments;
  assert.equal(segment.lines[0], "Model call · Sonnet 4.5");
});

test("the totals line names models, Jev's screens, the reviews Jev passed on and paid tool work", () => {
  const totals = {
    models: 40_000_000,
    screens: 12,
    screen_cost: 3_100_000,
    reviews: 1,
    review_cost: 12_000_000,
    tools: 0,
  };
  assert.deepEqual(totalsLines(totals), ["Models 4¢", "Jev 12 screens · 0.31¢", "Reviewer 1 review · 1.2¢"]);
  assert.equal(totalsLines({ ...totals, tools: 5_000_000 }).at(-1), "Tool work 0.5¢");
});

test("task lists nest: a task handed to an agent opens into its list, an agent with none shows as itself", () => {
  const w2 = agent(4, { hired_by: 2, level: 2 });
  const lists = [
    agent(1, { role: "foreman", tasks: [{ title: "Ship it", status: "working", agent: 2, note: null }] }),
    agent(2, {
      role: "manager",
      hired_by: 1,
      level: 1,
      tasks: [
        { title: "Route", status: "working", agent: 3, note: null },
        { title: "Docs", status: "done", agent: null, note: null },
        { title: "Old", status: "dropped", agent: null, note: null },
      ],
    }),
    agent(3, { hired_by: 2, level: 2, tasks: [{ title: "Write", status: "done", agent: null, note: null }] }),
    w2,
  ];
  const tree = taskTree(lists, 1);
  assert.equal(tree.items[0].branch.agent.id, 2);
  const manages = tree.items[0].branch;
  assert.equal(manages.items[0].branch.items[0].task.title, "Write");
  assert.equal(manages.items[1].branch, null);
  // A hire no task names is still there, with no list of its own.
  assert.deepEqual(
    manages.others.map((b) => [b.agent.id, b.items.length]),
    [[4, 0]],
  );
  assert.equal(taskTree(lists, 99), null);
  // Progress counts what isn't dropped, and names the task being worked on.
  assert.equal(progress(lists[1].tasks), "1/2 · Route");
  assert.equal(progress([{ title: "a", status: "done", agent: null, note: null }]), "1/1");
  assert.equal(progress([]), null);
});

test("the stream appends events, and starts over on a fresh connection or a moved window", () => {
  const team = (start, events, left_out = 0) => ({
    root: 1,
    agents: [],
    window_start: start,
    events,
    left_out,
    totals: {},
    cursor: "0.0.0",
    now: iso(0),
  });
  const first = team("a", [call(1, 1, 5)]);
  const later = team("a", [call(1, 2, 5)], 1);
  const merged = mergeTeam(first, later, false);
  assert.equal(merged.events.length, 2);
  assert.equal(merged.left_out, 1);
  assert.equal(mergeTeam(first, later, true).events.length, 1);
  assert.equal(mergeTeam(first, team("b", [call(1, 3, 5)]), false).events.length, 1);
  assert.equal(mergeTeam(null, later, false), later);
});

test("a tool's arguments read as a line: named values, one value alone, cut text closed, other text as written", async () => {
  const { argsLine } = await import("../app/tool-args.ts");
  assert.equal(
    argsLine('{"to":"worker","title":"Draft","tasks":[{"title":"a"}],"lines":3}'),
    "to: worker, title: Draft, tasks: title: a, lines: 3",
  );
  // A value that is a list or an object reads without JSON's punctuation; an empty one as JSON writes it.
  assert.equal(
    argsLine('{"tasks":[{"title":"Fix anchors","status":"done"},{"title":"Rebuild","status":"done"}]}'),
    "title: Fix anchors, status: done; title: Rebuild, status: done",
  );
  assert.equal(
    argsLine('{"paths":["a.md","b.md"],"deep":false,"only":[],"with":{}}'),
    "paths: a.md, b.md, deep: false, only: [], with: {}",
  );
  assert.equal(argsLine('{"command":"ls -la"}'), "ls -la");
  // The daemon cuts arguments at 500 characters: inside a string, and inside an array of objects.
  assert.equal(
    argsLine('{"path":"notes/a.md","content":"# 0.2\\n\\nServ'),
    "path: notes/a.md, content: # 0.2\n\nServ…",
  );
  assert.equal(argsLine('{"n":2,"tasks":[{"title":"Draft the cha'), "n: 2, tasks: title: Draft the cha…");
  for (const text of ["ls", "", "[1,2]", '{"path":"a\\']) assert.equal(argsLine(text), text);
  // The Events tab and the timeline's tip both word a tool's arguments so.
  const events = [tool(1, 5, 20, "a", { head: '{"path":"RELEASE.md"}', is_error: true })];
  const row = eventRows(events, [])[0];
  assert.deepEqual([row.label, row.head, row.error], ["shell", "RELEASE.md", true]);
});
