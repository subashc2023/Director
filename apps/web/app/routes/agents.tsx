import { useCallback, useEffect, useRef, useState } from "react";
import { Link } from "react-router";
import { api, json } from "../api";
import type { AgentsPage } from "../bindings/AgentsPage";
import type { BoardAgent } from "../bindings/BoardAgent";
import type { BoardState } from "../bindings/BoardState";
import type { Decision } from "../bindings/Decision";
import type { HeldAsk } from "../bindings/HeldAsk";
import type { Paused } from "../bindings/Paused";
import type { WikiPages } from "../bindings/WikiPages";
import { reviewLabel } from "../conversation";
import { timeAgo } from "../format";
import { errorText } from "../load";
import { formatUsd } from "../money";
import { ROLE_NAMES } from "../right-sidebar";
import { useLoad, useShell } from "../shell-state";
import type { UsableTeam } from "../teams";
import { wikiHref } from "../wiki-list";

/**
 * The swarm view (`GET /api/agents`): what needs you, the asks you hold with Allow and Deny and
 * the paused agents; then every agent of the account, one indented tree per chat with the
 * Director. It reads the page again whenever the session list stream sends a list, which it does
 * as turns start and end and asks are answered.
 */
export const handle = { title: "Agents" };

const PAUSED: Record<Paused, string> = { stopped: "Stopped", unattended: "Out of turns", budget: "Out of budget" };

export default function Agents() {
  const { sessions, teams } = useShell();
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

  if (page.status === "loading") return <p className="muted">Loading…</p>;
  if (page.status === "error") {
    return (
      <p role="alert" className="error">
        Couldn't load the agents: {page.message}
      </p>
    );
  }
  const { board, asks } = page.data;
  const titles = new Map(board.agents.map((agent) => [agent.id, agent.title]));
  const paused = board.agents.flatMap((agent) => (agent.state.kind === "paused" ? [{ agent, why: agent.state.why }] : []));
  return (
    <div className="agents-page">
      <section>
        <h2>Needs you</h2>
        {asks.length === 0 && paused.length === 0 && <p className="muted">Nothing.</p>}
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
        <h2>Company</h2>
        {board.agents.length === 0 ? (
          <p className="muted">No agents yet.</p>
        ) : (
          <ul className="board">
            {board.agents.map((agent) => (
              <AgentRow key={agent.id} agent={agent} all={board.agents} titles={titles} />
            ))}
          </ul>
        )}
        {board.idle_left_out > 0 && <p className="muted small">{board.idle_left_out} idle for a week, not listed.</p>}
        {board.past_the_cap > 0 && <p className="muted small">{board.past_the_cap} more past the first 200.</p>}
      </section>
      <section>
        <h2>Papercuts</h2>
        <ul className="paused-list">
          {usable.map((team) => (
            <TeamPapercuts key={team.id} team={team} named={usable.length > 1} tick={tick} />
          ))}
        </ul>
      </section>
    </div>
  );
}

/**
 * How many papercuts a team's wiki holds (pages under `papercuts/`, director/papercuts), linking
 * to the first; the wiki's page list shows the rest.
 */
function TeamPapercuts({ team, named, tick }: { team: UsableTeam; named: boolean; tick: number }) {
  const [pages] = useLoad<WikiPages>(`/teams/${team.id}/wiki?prefix=papercuts/`, String(tick));
  const where = named ? ` in ${team.label}` : "";
  if (pages.status === "loading") return null;
  if (pages.status === "error") {
    return (
      <li role="alert" className="error">
        Couldn't count the papercuts{where}: {pages.message}
      </li>
    );
  }
  const [first] = pages.data.pages;
  return (
    <li>
      {first === undefined ? (
        `None${where}`
      ) : (
        <Link to={wikiHref(team.id, first.path)}>
          {pages.data.pages.length} open{where}
        </Link>
      )}
    </li>
  );
}

/** An ask you hold: the call, the sentinel's review, who passed it up and why, and Allow and Deny. */
function AskCard({ ask, decided }: { ask: HeldAsk; decided: () => void }) {
  const [deciding, setDeciding] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function decide(allow: boolean) {
    setDeciding(true);
    setError(null);
    try {
      const decision: Decision = { call_id: ask.call_id, allow };
      await api<void>(`/sessions/${ask.session}/decision`, json("POST", decision));
    } catch (cause) {
      // Most likely answered already, elsewhere: the reload shows how it stands.
      setError(errorText(cause));
    } finally {
      setDeciding(false);
      decided();
    }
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
      {error && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
      <div className="approve">
        <button type="button" className="primary" disabled={deciding} onClick={() => void decide(true)}>
          Allow
        </button>
        <button type="button" disabled={deciding} onClick={() => void decide(false)}>
          Deny
        </button>
      </div>
    </article>
  );
}

/** What an agent is doing, in a word or two; an ask names who holds it. */
function stateText(state: BoardState, titles: Map<number, string>): string {
  switch (state.kind) {
    case "working":
      return "Working";
    case "asking":
      return state.held_by === null ? "Asks you" : `Asks ${titles.get(state.held_by) ?? `#${state.held_by}`}`;
    case "paused":
      return PAUSED[state.why];
    case "waiting":
      return "Waiting";
    case "idle":
      return "Idle";
  }
}

/** The status dot's class for a state, as the chat list draws them; none when idle. */
const DOT: Record<BoardState["kind"], string | null> = {
  working: "dot",
  asking: "dot asking",
  paused: "dot paused",
  waiting: "dot waiting",
  idle: null,
};

/**
 * One agent, indented by its level: its title (a link to its chat), type or role, state, model and
 * machine, spent of its budget, when it was last active, the asks it holds, and its last report.
 */
function AgentRow({ agent, all, titles }: { agent: BoardAgent; all: BoardAgent[]; titles: Map<number, string> }) {
  const dot = DOT[agent.state.kind];
  const held = all.filter((other) => other.state.kind === "asking" && other.state.held_by === agent.id);
  const money =
    agent.spent === null ? null : agent.budget === null ? formatUsd(agent.spent) : `${formatUsd(agent.spent)} of ${formatUsd(agent.budget)}`;
  const meta = [
    stateText(agent.state, titles),
    agent.machine === null ? agent.model : `${agent.model} on ${agent.machine}`,
    money,
    timeAgo(agent.last_active),
  ].filter((part) => part !== null);
  return (
    <li className="board-row" style={{ paddingInlineStart: `${agent.level * 16}px` }}>
      <div className="board-title">
        {dot !== null && <span className={dot} role="img" aria-label={stateText(agent.state, titles)} />}
        <Link to={`/chat/${agent.id}`}>{agent.title}</Link>
        <span className="tag">{agent.agent_type ?? ROLE_NAMES[agent.role]}</span>
      </div>
      <div className="muted small">{meta.join(" · ")}</div>
      {held.length > 0 && <div className="small">Holds asks from {held.map((other) => other.title).join(", ")}</div>}
      {agent.last_report !== null && <div className="board-report muted small">{agent.last_report}</div>}
    </li>
  );
}
