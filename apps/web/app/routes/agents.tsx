import { useCallback, useEffect, useRef, useState } from "react";
import { Link } from "react-router";
import { api, json } from "../api";
import type { AgentsPage } from "../bindings/AgentsPage";
import type { BoardAgent } from "../bindings/BoardAgent";
import type { Decision } from "../bindings/Decision";
import type { HeldAsk } from "../bindings/HeldAsk";
import type { WikiPages } from "../bindings/WikiPages";
import { ChatMenu } from "../chat-menu";
import { folderName } from "../folder-picker";
import { reviewLabel, ROLE_NAMES } from "../labels";
import { compactTokens, timeAgo } from "../format";
import { Markdown } from "../markdown-view";
import { archivedIds, type Card, cards, projectHue, share } from "../projects";
import { boardDot, PAUSED } from "../status";
import { StatusDot } from "../status-dot";
import { Loaded, useAction, useLoad } from "../load";
import { modelAlias } from "../model-picker";
import { formatUsd } from "../money";
import { SchedulesSection } from "../schedules-section";
import { useChatList, useCatalogs } from "../shell-state";
import { WARN_FROM } from "../storage";
import type { UsableTeam } from "../teams";
import { wikiHref } from "../wiki-list";

/** Most hires a card lists; it counts the rest. */
const CARD_HIRES = 8;

/**
 * The swarm view (`GET /api/agents`): what needs you, the asks you hold with Allow and Deny and
 * the paused agents; then every agent of the account as cards (`projects.ts`), one for each chat
 * with the Director and each manager, what needs you first. It reads the page again whenever the
 * session list stream sends a list, which it does as turns start and end and asks are answered.
 */
export const handle = { title: "Agents" };

export default function Agents() {
  const { sessions } = useChatList();
  const { teams } = useCatalogs();
  /** Bumped by each list the stream sends after the first, and by an answer: the page reads again. */
  const [tick, setTick] = useState(0);
  const reload = useCallback(() => setTick((n) => n + 1), []);
  const [page] = useLoad<AgentsPage>("/agents", String(tick));
  // The first list is the one the page loaded with.
  const first = useRef(true);
  useEffect(() => {
    if (first.current) {
      first.current = false;
      return;
    }
    reload();
  }, [sessions, reload]);
  const usable = teams.status === "ready" ? teams.data : [];

  if (page.status !== "ready") return <Loaded what="the agents" state={page} retry={reload} />;
  const { board, asks } = page.data;
  const titles = new Map(board.agents.map((agent) => [agent.id, agent.title]));
  const archived = archivedIds(board.agents);
  const paused = board.agents.flatMap((agent) =>
    agent.state.kind === "paused" && !archived.has(agent.id) ? [{ agent, why: agent.state.why }] : [],
  );
  const listed = cards(board.agents);
  const active = listed.filter((card) => !card.archived);
  const gone = listed.filter((card) => card.archived);
  const grid = (shown: Card[]) => (
    <div className="agent-grid">
      {shown.map((card) => (
        <AgentCard key={card.agent.id} card={card} all={board.agents} titles={titles} />
      ))}
    </div>
  );
  return (
    <div className="agents-page">
      <section>
        <h2>Needs you</h2>
        {asks.length === 0 && paused.length === 0 && <p className="muted">Nothing waits for you.</p>}
        {asks.map((ask) => (
          <AskCard key={`${ask.session}:${ask.call_id}`} ask={ask} decided={reload} />
        ))}
        {paused.length > 0 && (
          <>
            <ul className="paused-list">
              {paused.map(({ agent, why }) => (
                <li key={agent.id}>
                  <Link to={`/chat/${agent.id}`}>{agent.title}</Link> <span className="tag">{PAUSED[why]}</span>
                </li>
              ))}
            </ul>
            <p className="muted small">Write in its chat to go on.</p>
          </>
        )}
      </section>
      <section>
        <h2>Agents</h2>
        {board.agents.length === 0 ? (
          <p className="muted">No agents yet. The Director hires them as it works.</p>
        ) : (
          <>
            {grid(active)}
            {gone.length > 0 && (
              <details className="archived-cards">
                <summary>Archived ({gone.length})</summary>
                {grid(gone)}
              </details>
            )}
          </>
        )}
        {board.idle_left_out > 0 && <p className="muted small">{board.idle_left_out} idle for a week, not listed.</p>}
        {board.past_the_cap > 0 && <p className="muted small">{board.past_the_cap} more past the first 200.</p>}
      </section>
      <SchedulesSection tick={tick} />
      <section>
        <h2>Papercuts</h2>
        {usable.map((team) => (
          <TeamPapercuts key={team.id} team={team} named={usable.length > 1} tick={tick} />
        ))}
      </section>
    </div>
  );
}

/**
 * How many papercuts a team's wiki holds (pages under `papercuts/`, director/papercuts), linking
 * to the first, in a line of its own; the wiki's page list shows the rest.
 */
function TeamPapercuts({ team, named, tick }: { team: UsableTeam; named: boolean; tick: number }) {
  const [pages] = useLoad<WikiPages>(`/teams/${team.id}/wiki?prefix=papercuts/`, String(tick));
  const where = named ? ` in ${team.label}` : "";
  if (pages.status === "loading") return null;
  if (pages.status === "error") {
    return (
      <p role="alert" className="error">
        Couldn't count the papercuts{where}: {pages.message}
      </p>
    );
  }
  const [first] = pages.data.pages;
  if (first === undefined) return <p className="muted">No papercuts{where}.</p>;
  return (
    <p>
      <Link to={wikiHref(team.id, first.path)}>
        {pages.data.pages.length} open{where}
      </Link>
    </p>
  );
}

/** An ask you hold: the call, the sentinel's review, who passed it up and why, and Allow and Deny. */
function AskCard({ ask, decided }: { ask: HeldAsk; decided: () => void }) {
  const action = useAction();

  async function decide(allow: boolean) {
    const decision: Decision = { call_id: ask.call_id, allow };
    // A refusal is most likely an ask answered already, elsewhere: the reload shows how it stands.
    await action.run(() => api<void>(`/sessions/${ask.session}/decision`, json("POST", decision)));
    decided();
  }

  return (
    <article className="ask-card" aria-label={`Ask from ${ask.title}`}>
      <div>
        <Link to={`/chat/${ask.session}`}>{ask.title}</Link>
        {ask.role !== null && <span className="tag">{ROLE_NAMES[ask.role]}</span>}
      </div>
      <div className="ask-call">
        <code>{ask.tool}</code>
        <pre>{ask.arguments}</pre>
      </div>
      {ask.review !== null && (
        <div className="muted small">
          <p>{reviewLabel(ask.review)}</p>
          {ask.review.summary !== null && <p>{ask.review.summary}</p>}
          <p>{ask.review.reason}</p>
        </div>
      )}
      {ask.notes.length > 0 && (
        <ul className="ask-notes small">
          {ask.notes.map((note, index) => (
            <li key={index}>{note}</li>
          ))}
        </ul>
      )}
      {action.error && (
        <p role="alert" className="error">
          {action.error}
        </p>
      )}
      <div className="approve">
        <button type="button" className="primary" disabled={action.pending} onClick={() => void decide(true)}>
          Allow
        </button>
        <button type="button" disabled={action.pending} onClick={() => void decide(false)}>
          Deny
        </button>
      </div>
    </article>
  );
}

/**
 * A chat with the Director or a manager: its project (the left edge in the project's colour) and
 * machine, its state, title, kind, model and who started it, its spend against its budget, how full
 * and how cached its context is, the asks it holds, the agents it hired, its last report and when
 * it was last active. Its title opens its team (`routes/team.tsx`), with it chosen.
 */
function AgentCard({ card, all, titles }: { card: Card; all: BoardAgent[]; titles: Map<number, string> }) {
  const { sessions } = useChatList();
  const { agent, hires, project } = card;
  const chats = sessions.status === "ready" ? sessions.data : [];
  const chat = chats.find((session) => session.id === agent.id);
  const dot = boardDot(agent.state, titles);
  const kind = agent.agent_type ?? ROLE_NAMES[agent.role];
  const name = project !== null ? folderName(project) : agent.role === "foreman" ? "Director" : kind;
  const place = [project, agent.machine].filter((part) => part !== null);
  const who = agent.hired_by === null ? "yours" : `hired by ${titles.get(agent.hired_by) ?? `#${agent.hired_by}`}`;
  const held = all.filter((other) => other.state.kind === "asking" && other.state.held_by === agent.id);
  return (
    <article
      className="agent-card"
      data-hue={project === null ? undefined : projectHue(project)}
      aria-label={agent.title}
    >
      <div className="card-head">
        <span className="card-name">{name}</span>
        <span className="card-state small">
          {!card.archived && dot !== null && <StatusDot dot={dot} />}
          {card.archived ? "Archived" : (dot?.label ?? "Idle")}
        </span>
        {chat !== undefined && <ChatMenu chat={chat} all={chats} />}
      </div>
      {place.length > 0 && <div className="card-path muted small">{place.join(" · ")}</div>}
      <Link className="card-title" to={`/team/${agent.id}`}>
        {agent.title}
      </Link>
      <div className="card-meta muted small" title={agent.model}>
        {[kind, modelAlias(agent.model), who].join(" · ")}
      </div>
      <BudgetLine agent={agent} />
      <ContextLine agent={agent} />
      {held.length > 0 && <div className="small">Holds asks from {held.map((other) => other.title).join(", ")}</div>}
      {hires.length > 0 && (
        <>
          <div className="card-rule muted small">{hires.length === 1 ? "1 agent" : `${hires.length} agents`}</div>
          <ul className="card-hires small">
            {hires.slice(0, CARD_HIRES).map((hire) => (
              <HireRow key={hire.id} agent={hire} titles={titles} />
            ))}
          </ul>
          {hires.length > CARD_HIRES && <div className="muted small">{hires.length - CARD_HIRES} more</div>}
        </>
      )}
      {agent.last_report !== null && (
        <div className="card-report md small">
          <Markdown text={agent.last_report} />
        </div>
      )}
      <time className="muted small" dateTime={agent.last_active}>
        {timeAgo(agent.last_active)}
      </time>
    </article>
  );
}

/** A meter's fill: the accent, and red from `WARN_FROM` percent of its limit, as the storage bars are. */
const fillClass = (used: number) => (used * 100 >= WARN_FROM ? "fill near" : "fill");

/** An agent's spend, against its budget (a chat you started: its allowance per message) when it has one. */
function BudgetLine({ agent }: { agent: BoardAgent }) {
  if (agent.spent === null) return null;
  const used = share(agent.spent, agent.budget);
  const label =
    agent.budget === null ? formatUsd(agent.spent) : `${formatUsd(agent.spent)} of ${formatUsd(agent.budget)}`;
  return (
    <div className="card-meter small" title={agent.hired_by === null ? "Allowance per message" : "Budget"}>
      <span>{label}</span>
      {used !== null && (
        <span className="bar" aria-hidden="true">
          <span className={fillClass(used)} style={{ width: `${used * 100}%` }} />
        </span>
      )}
    </div>
  );
}

/** How full an agent's context is, against its model's window when that is known, and its cache share. */
function ContextLine({ agent }: { agent: BoardAgent }) {
  const { context, cache_percent: cache } = agent;
  if (context === null && cache === null) return null;
  const used = context === null ? null : share(context.tokens, context.window);
  return (
    <div className="card-meter small">
      {context !== null && (
        <span>context {used === null ? compactTokens(context.tokens) : `${Math.round(used * 100)}%`}</span>
      )}
      {used !== null && (
        <span className="bar" aria-hidden="true">
          <span className={fillClass(used)} style={{ width: `${used * 100}%` }} />
        </span>
      )}
      {cache !== null && <span className="muted">cache {cache}%</span>}
    </div>
  );
}

/** One of a card's hires: its state, type or role, title (a link to its team, with it chosen) and spend. */
function HireRow({ agent, titles }: { agent: BoardAgent; titles: Map<number, string> }) {
  const dot = boardDot(agent.state, titles);
  return (
    <li>
      <span className="hire-dot">{dot !== null && <StatusDot dot={dot} />}</span>
      <span className="tag">{agent.agent_type ?? ROLE_NAMES[agent.role]}</span>
      <Link to={`/team/${agent.id}`} title={agent.title}>
        {agent.title}
      </Link>
      <span className="muted">{agent.spent === null ? "" : formatUsd(agent.spent)}</span>
    </li>
  );
}
