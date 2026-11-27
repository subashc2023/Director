import { Ban, Circle, CircleCheck, FoldVertical, Info, LoaderCircle, MessageSquare, Shield, Sparkles, type LucideIcon } from "lucide-react";
import { memo, useEffect, useId, useMemo, useRef, useState, type MouseEvent, type PointerEvent } from "react";
import { Link } from "react-router";
import type { BoardAgent } from "./bindings/BoardAgent";
import type { TaskStatus } from "./bindings/TaskStatus";
import type { Team } from "./bindings/Team";
import { ChatMenu } from "./chat-menu";
import { folderName } from "./folder-picker";
import { formatDuration } from "./format";
import { ICON_SIZE, toolIcon } from "./icons";
import { modelAlias } from "./model-picker";
import { formatCost, formatUsd } from "./money";
import { archivedIds, projectHue } from "./projects";
import { useShell } from "./shell-state";
import { boardDot } from "./status";
import { StatusDot } from "./status-dot";
import {
  axisOf,
  eventRows,
  gapLabel,
  kindOf,
  liveSegments,
  place,
  progress,
  agentsOf,
  projects,
  showsRow,
  tagOf,
  taskTree,
  ticks,
  timeline,
  totalsLines,
  xAt,
  type Axis,
  type EventFilter,
  type EventKind,
  type EventRow,
  type Segment,
  type SegmentKind,
  type TaskBranch,
  type Timeline,
} from "./team";
import { LabelsDivider } from "./team-dividers";
import type { TeamState, TeamWindow } from "./team-stream";

/** One of a few choices, side by side: the app's compact segmented control, as the Usage tab's. */
export function Segmented<T extends string>({
  label,
  options,
  value,
  onChange,
}: {
  label: string;
  options: readonly { id: T; text: string }[];
  value: T;
  onChange: (id: T) => void;
}) {
  const name = useId();
  return (
    <div className="segmented compact" role="radiogroup" aria-label={label}>
      {options.map((option) => (
        <label key={option.id}>
          <input type="radio" name={name} checked={option.id === value} onChange={() => onChange(option.id)} />
          {option.text}
        </label>
      ))}
    </div>
  );
}

const ROW_H = 24;
const AXIS_H = 22;
/** Each segment kind's top and height inside its row, in px. */
const BAND: Record<SegmentKind, readonly [top: number, height: number]> = {
  call: [5, 14],
  tool: [5, 14],
  live: [5, 14],
  review: [8, 8],
  wait: [11, 2],
};

const WINDOWS: readonly { id: TeamWindow; text: string }[] = [
  { id: "run", text: "This run" },
  { id: "all", text: "All" },
];

/** A row's bars are its project's colour; these say what the shapes, and the three other colours, mean. */
const LEGEND = [
  ["call", "Model"],
  ["tool", "Tool"],
  ["review", "Review"],
  ["wait", "Waiting"],
  ["live", "Running"],
  ["error", "Failed"],
  ["asked", "Asked"],
] as const;

const clock = (t: number, seconds: boolean) =>
  new Date(t).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", ...(seconds ? { second: "2-digit" } : {}) });

/**
 * The waterfall (`plans/team-view.md`, Part 2): a row for each agent, and on one time axis its
 * model calls, reviews, tool runs and waits, with the briefs and reports that join one row to
 * another. A click on a row or a segment chooses that agent. A running turn's segment grows on
 * a one-second clock set to the daemon's.
 */
export function TeamTimeline({
  state,
  error,
  chosen,
  onChoose,
  window,
  onWindow,
}: {
  state: TeamState;
  error: string | null;
  chosen: number;
  onChoose: (id: number) => void;
  window: TeamWindow;
  onWindow: (window: TeamWindow) => void;
}) {
  const { team, skew } = state;
  const built = useMemo(() => timeline(team), [team]);
  const hues = useMemo(() => projects(agentsOf(team.agents)), [team.agents]);
  const titles = useMemo(() => new Map(team.agents.map((member) => [member.agent.id, member.agent.title])), [team.agents]);
  const live = built.live.length > 0;
  const [now, setNow] = useState(() => Date.now() + skew);
  useEffect(() => {
    setNow(Date.now() + skew);
    if (!live) return;
    const timer = setInterval(() => setNow(Date.now() + skew), 1000);
    return () => clearInterval(timer);
  }, [live, skew]);

  const chart = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(640);
  useEffect(() => {
    const element = chart.current;
    if (element === null) return;
    const observer = new ResizeObserver(([entry]) => entry !== undefined && setWidth(Math.max(120, Math.floor(entry.contentRect.width))));
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  const grown = useMemo(() => liveSegments(built.live, now), [built.live, now]);
  const axis = useMemo(
    () => axisOf([...built.busy, ...built.live.map((item) => ({ start: item.start, end: now }))], live ? now : null, width),
    [built, live, now, width],
  );
  const segments = useMemo(() => [...built.segments, ...grown], [built.segments, grown]);
  /** The segment under the pointer and where the pointer is on the window: the tip is fixed there, so no scroll area cuts it. */
  const [tip, setTip] = useState<{ segment: Segment; x: number; y: number } | null>(null);

  function hover(event: PointerEvent<SVGSVGElement>) {
    const target = event.target;
    const index = target instanceof SVGElement ? target.dataset.seg : undefined;
    const segment = index === undefined ? undefined : segments[Number(index)];
    setTip(segment === undefined ? null : { segment, x: event.clientX, y: event.clientY });
  }
  function click(event: MouseEvent<SVGSVGElement>) {
    const agent = event.target instanceof SVGElement ? event.target.dataset.agent : undefined;
    if (agent !== undefined) onChoose(Number(agent));
  }

  const height = AXIS_H + built.rows.length * ROW_H;
  return (
    <section className="team-timeline" aria-label="Timeline">
      <header className="tl-head">
        <h2>Timeline</h2>
        <Segmented label="Window" options={WINDOWS} value={window} onChange={onWindow} />
        <ul className="tl-legend small muted" aria-hidden="true">
          {LEGEND.map(([tone, text]) => (
            <li key={tone}>
              <span className={`tl-swatch tl-${tone}`} />
              {text}
            </li>
          ))}
        </ul>
        {error !== null && (
          <span role="alert" className="error small">
            Lost touch: {error}
          </span>
        )}
      </header>
      <div className="tl-body">
        <ol className="tl-labels" style={{ paddingTop: AXIS_H }}>
          {built.rows.map((row) =>
            row.kind === "archived" ? (
              <li key="archived" className="tl-label muted">
                <span className="tl-archived">Archived ({row.count})</span>
              </li>
            ) : (
              <li key={row.agent.id} className="tl-label" data-hue={hueOf(hues.get(row.agent.id))}>
                <button
                  type="button"
                  aria-current={row.agent.id === chosen ? "true" : undefined}
                  title={`${tagOf(row.agent)}: ${row.agent.title}`}
                  onClick={() => onChoose(row.agent.id)}
                >
                  <span className="tl-indent" style={{ width: `${row.depth * 0.75}rem` }} />
                  <StatusDotOf agent={row.agent} titles={titles} />
                  <span className="tl-kind">{kindOf(row.agent)}</span>
                  <span className="tl-title">{row.agent.title}</span>
                </button>
              </li>
            ),
          )}
        </ol>
        <LabelsDivider />
        <div className="tl-chart" ref={chart}>
          <svg
            width={width}
            height={height}
            role="img"
            aria-label={`${built.rows.length} rows of agents on a time axis`}
            onPointerMove={hover}
            onPointerLeave={() => setTip(null)}
            onClick={click}
          >
            <Chart built={built} segments={segments} hues={hues} axis={axis} chosen={chosen} height={height} />
          </svg>
          {tip !== null && (
            <div
              className="tl-tip"
              style={{
                left: Math.max(0, Math.min(tip.x + 12, globalThis.innerWidth - 260)),
                top: tip.y > globalThis.innerHeight - 160 ? tip.y - 120 : tip.y + 16,
              }}
              role="tooltip"
            >
              <strong>{agentName(team.agents, tip.segment.agent)}</strong>
              {tip.segment.lines.map((line, index) => (
                <div key={index}>{line}</div>
              ))}
            </div>
          )}
        </div>
      </div>
    </section>
  );
}

function agentName(agents: readonly { agent: BoardAgent }[], id: number): string {
  const found = agents.find((member) => member.agent.id === id);
  return found === undefined ? `#${id}` : tagOf(found.agent);
}

const hueOf = (path: string | null | undefined) => (path == null ? undefined : projectHue(path));

function StatusDotOf({ agent, titles }: { agent: BoardAgent; titles: ReadonlyMap<number, string> }) {
  const dot = agent.archived ? null : boardDot(agent.state, titles);
  return <span className="hire-dot">{dot !== null && <StatusDot dot={dot} />}</span>;
}

/**
 * The chart's marks. Memoized: it redraws when the data, the axis or the chosen row change, and
 * the axis changes each second only while a turn runs.
 */
const Chart = memo(function Chart({
  built,
  segments,
  hues,
  axis,
  chosen,
  height,
}: {
  built: Timeline;
  segments: readonly Segment[];
  /** Each agent's project folder: its row's colour. */
  hues: ReadonlyMap<number, string | null>;
  axis: Axis;
  chosen: number;
  height: number;
}) {
  const top = (row: number) => AXIS_H + row * ROW_H;
  return (
    <>
      {built.rows.map((row, at) =>
        row.kind === "agent" ? (
          <rect
            key={row.agent.id}
            className={row.agent.id === chosen ? "tl-row chosen" : "tl-row"}
            x={0}
            y={top(at)}
            width={axis.width}
            height={ROW_H}
            data-agent={row.agent.id}
          />
        ) : null,
      )}
      <g className="tl-axis" aria-hidden="true">
        {axis.pieces.map((piece) =>
          piece.gap ? (
            <g key={piece.from}>
              <rect className="tl-gap" x={piece.x} y={AXIS_H} width={piece.w} height={height - AXIS_H} />
              <text x={piece.x + piece.w / 2} y={AXIS_H - 8} textAnchor="middle">
                ⋯ {gapLabel(piece.to - piece.from)}
              </text>
            </g>
          ) : null,
        )}
        {ticks(axis).map((tick) => (
          <g key={tick.t}>
            <line x1={tick.x} x2={tick.x} y1={AXIS_H - 4} y2={height} />
            <text x={tick.x + 3} y={AXIS_H - 8}>
              {clock(tick.t, tick.seconds)}
            </text>
          </g>
        ))}
      </g>
      {segments.map((segment, index) => {
        const at = built.rowOf.get(segment.agent);
        if (at === undefined) return null;
        const { x, w } = place(axis, segment.start, segment.end);
        const [offset, band] = BAND[segment.kind];
        return (
          <rect
            key={index}
            className={`tl-seg tl-${segment.tone}${segment.about ? " tl-about" : ""}`}
            x={x}
            y={top(at) + offset}
            width={w}
            height={band}
            data-seg={index}
            data-agent={segment.agent}
            data-hue={hueOf(hues.get(segment.agent))}
          />
        );
      })}
      {built.handoffs.map((handoff, index) => {
        const from = built.rowOf.get(handoff.from);
        const to = built.rowOf.get(handoff.to);
        if (from === undefined || to === undefined) return null;
        const x = xAt(axis, handoff.at);
        return (
          <g key={index} className={`handoff ${handoff.sort}`}>
            <title>{`${handoff.sort}: ${handoff.head}`}</title>
            <line x1={x} x2={x} y1={top(from) + ROW_H / 2} y2={top(to) + ROW_H / 2} />
            <circle className="from" cx={x} cy={top(from) + ROW_H / 2} r={2.5} />
            <circle className="to" cx={x} cy={top(to) + ROW_H / 2} r={3.5} />
          </g>
        );
      })}
    </>
  );
});

/**
 * The agents as cards in a strip, the chosen one lit: its role or type and project first, its
 * title, state, model (a rented attribute, so one quiet line), progress and spend. A card chooses
 * its agent, and has the chat menu (Archive, and Star and Delete on a chat you started).
 */
export function TeamCards({ state, chosen }: { state: TeamState; chosen: number }) {
  const { sessions } = useShell();
  const chats = sessions.status === "ready" ? sessions.data : [];
  const agents = agentsOf(state.team.agents);
  const archived = archivedIds(agents);
  const hues = projects(agents);
  const titles = new Map(agents.map((agent) => [agent.id, agent.title]));
  const ordered = [...agents.filter((agent) => !archived.has(agent.id)), ...agents.filter((agent) => archived.has(agent.id))];
  return (
    <ul className="team-cards" aria-label="Agents">
      {ordered.map((agent) => {
        const path = hues.get(agent.id) ?? null;
        const chat = chats.find((session) => session.id === agent.id);
        const dot = archived.has(agent.id) ? null : boardDot(agent.state, titles);
        const steps = progress(agent.tasks);
        return (
          <li
            key={agent.id}
            className={`agent-card team-card${archived.has(agent.id) ? " archived" : ""}`}
            data-hue={hueOf(path)}
            data-chosen={agent.id === chosen ? "" : undefined}
          >
            <div className="card-head">
              <span className="card-name">
                {kindOf(agent)}
                {path !== null && <span className="muted"> · {folderName(path)}</span>}
              </span>
              {chat !== undefined && <ChatMenu chat={chat} all={chats} />}
            </div>
            <Link className="card-title" to={`/team/${agent.id}`} aria-current={agent.id === chosen ? "true" : undefined}>
              {agent.title}
            </Link>
            <div className="card-state small">
              {dot !== null && <StatusDot dot={dot} />}
              {archived.has(agent.id) ? "Archived" : (dot?.label ?? "Idle")}
            </div>
            <div className="card-meta muted small" title={agent.model}>
              {modelAlias(agent.model)}
            </div>
            {steps !== null && <div className="small">{steps}</div>}
            {agent.spent !== null && <div className="muted small">{formatUsd(agent.spent)}</div>}
          </li>
        );
      })}
    </ul>
  );
}

/** The team's task list, a column of its own: the root's list, nested down the tree. */
export function TeamTasks({ state }: { state: TeamState }) {
  return (
    <section className="team-column team-tasks" aria-label="Tasks">
      <header className="tl-head">
        <h2>Tasks</h2>
      </header>
      <TaskTree team={state.team} from={state.team.root} />
    </section>
  );
}

/** The team's events, a column of its own. */
export function TeamEvents({ state, chosen, onChoose }: { state: TeamState; chosen: number; onChoose: (id: number) => void }) {
  return (
    <section className="team-column team-events" aria-label="Events">
      <header className="tl-head">
        <h2>Events</h2>
      </header>
      <Events state={state} chosen={chosen} onChoose={onChoose} />
    </section>
  );
}

const TASK_ICONS: Record<TaskStatus, typeof Circle> = { pending: Circle, working: LoaderCircle, done: CircleCheck, dropped: Ban };
const TASK_WORDS: Record<TaskStatus, string> = { pending: "To do", working: "Working", done: "Done", dropped: "Dropped" };

/**
 * Agent `from`'s task list, each task handed to an agent opening into that agent's own list: the
 * team page's Tasks column (from the root) and a chat's Tasks tab (from its agent).
 */
export function TaskTree({ team, from }: { team: Team; from: number }) {
  const branch = useMemo(() => taskTree(agentsOf(team.agents), from), [team.agents, from]);
  if (branch === null) return null;
  const empty = branch.items.length === 0 && branch.others.length === 0;
  return (
    <div className="team-list">
      {empty && <p className="muted small">No tasks yet.</p>}
      <TaskList branch={branch} top />
    </div>
  );
}

function TaskList({ branch, top = false }: { branch: TaskBranch; top?: boolean }) {
  const { agent } = branch;
  const dot = boardDot(agent.state, new Map());
  const steps = progress(agent.tasks);
  return (
    <>
      {!top && (
        <div className="task-agent small">
          <Link to={`/team/${agent.id}`}>{tagOf(agent)}</Link>
          {steps !== null ? <span>{steps}</span> : <span className="muted">{[dot?.label ?? "Idle", agent.title].join(" · ")}</span>}
        </div>
      )}
      {(branch.items.length > 0 || branch.others.length > 0) && (
        <ul className="task-list">
          {branch.items.map(({ task, branch: below }, index) => {
            const Icon = TASK_ICONS[task.status];
            return (
              <li key={index} data-status={task.status}>
                <span className="task-line">
                  <Icon size={14} aria-label={TASK_WORDS[task.status]} role="img" />
                  <span className="task-title">{task.title}</span>
                </span>
                {task.note !== null && <span className="muted small">{task.note}</span>}
                {below !== null && <TaskList branch={below} />}
              </li>
            );
          })}
          {branch.others.map((other) => (
            <li key={other.agent.id}>
              <TaskList branch={other} />
            </li>
          ))}
        </ul>
      )}
    </>
  );
}

const FILTERS: readonly { id: EventFilter; text: string }[] = [
  { id: "all", text: "All" },
  { id: "failed", text: "Failed" },
  { id: "calls", text: "Calls" },
  { id: "tools", text: "Tools" },
  { id: "sentinel", text: "Sentinel" },
  { id: "messages", text: "Messages" },
];
/** Rows drawn at first, and added by each "More". */
const PAGE = 200;

/** The window's spend, then its events, newest first. */
function Events({ state, chosen, onChoose }: { state: TeamState; chosen: number; onChoose: (id: number) => void }) {
  const { team } = state;
  const [filter, setFilter] = useState<EventFilter>("all");
  const [only, setOnly] = useState(false);
  const [shown, setShown] = useState(PAGE);
  const agents = useMemo(() => agentsOf(team.agents), [team.agents]);
  const hues = useMemo(() => projects(agents), [agents]);
  const rows = useMemo(() => eventRows(team.events, agents), [team.events, agents]);
  const listed = useMemo(
    () => rows.filter((row) => showsRow(row, filter, only ? chosen : null)),
    [rows, filter, only, chosen],
  );
  const chosenAgent = agents.find((agent) => agent.id === chosen);
  return (
    <div className="team-list">
      <ul className="team-totals small" aria-label="Spend">
        {totalsLines(team.totals).map((line) => (
          <li key={line}>{line}</li>
        ))}
      </ul>
      <div className="event-filters">
        <Segmented label="Events" options={FILTERS} value={filter} onChange={setFilter} />
        {chosenAgent !== undefined && (
          <button type="button" className="chip" aria-pressed={only} onClick={() => setOnly(!only)}>
            Only {tagOf(chosenAgent)}
          </button>
        )}
      </div>
      {listed.length === 0 && <p className="muted small">Nothing yet.</p>}
      <ol className="event-list">
        {listed.slice(0, shown).map((row) => (
          <EventItem key={row.key} row={row} agents={agents} hue={hueOf(hues.get(row.session))} onChoose={onChoose} />
        ))}
      </ol>
      {listed.length > shown && (
        <button type="button" onClick={() => setShown(shown + PAGE)}>
          More
        </button>
      )}
      {team.left_out > 0 && <p className="muted small">{team.left_out} older not listed.</p>}
    </div>
  );
}

/** What kind of event a row is, at a glance; a tool's row takes its toolset's icon. */
const KIND_ICONS: Record<Exclude<EventKind, "tool">, LucideIcon> = {
  call: Sparkles,
  compaction: FoldVertical,
  message: MessageSquare,
  notice: Info,
  review: Shield,
};

/**
 * One event: on its first line the time, whose it is and what it took; under it what it is and
 * the rest (the arguments, the tokens, the message), then the sentinel's review. A failed tool
 * call says "Failed" in the error colour, then why; its name stays as the others'.
 */
const EventItem = memo(function EventItem({
  row,
  agents,
  hue,
  onChoose,
}: {
  row: EventRow;
  agents: readonly BoardAgent[];
  hue: number | undefined;
  onChoose: (id: number) => void;
}) {
  const agent = agents.find((candidate) => candidate.id === row.session);
  const spend = row.spend.map((part) => (part.who === "Model" ? formatCost(part.nanos) : `${part.who} ${formatCost(part.nanos)}`));
  const meta = [...(row.ms === null ? [] : [`${row.about ? "about " : ""}${formatDuration(row.ms)}`]), ...spend];
  const { tools } = useShell();
  const Icon = row.kind === "tool" ? toolIcon(row.label, tools.status === "ready" ? tools.data : []) : KIND_ICONS[row.kind];
  return (
    <li className="event" data-kind={row.kind} data-error={row.error ? "" : undefined}>
      <div className="event-top">
        <time className="muted small" dateTime={row.at}>
          {new Date(row.at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" })}
        </time>
        <button type="button" className="chip" data-hue={hue} onClick={() => onChoose(row.session)}>
          {agent === undefined ? `#${row.session}` : tagOf(agent)}
        </button>
        {meta.length > 0 && <span className="event-meta muted small">{meta.join(" · ")}</span>}
      </div>
      <div className="event-body">
        <Icon className="event-icon" size={ICON_SIZE.inline} aria-hidden="true" />
        <span className="event-label" title={row.full ?? undefined}>
          {row.label}
        </span>
        {row.error && <span className="event-failed"> Failed</span>}
        {row.reason !== null && <span> {row.reason}</span>}
        {row.head !== "" && <span className="muted"> {row.head}</span>}
      </div>
      {row.review !== null && <div className="event-review small">{row.review}</div>}
    </li>
  );
});
