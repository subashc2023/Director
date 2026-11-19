import { useId, useState } from "react";
import { Link } from "react-router";
import type { AsksGoTo } from "./bindings/AsksGoTo";
import type { Note } from "./bindings/Note";
import type { WikiPages } from "./bindings/WikiPages";
import { useShell } from "./shell-state";
import { useLoad } from "./load";
import { wikiHref } from "./wiki-list";

/** Longest note the Director writes (notes.rs `MAX_NOTE_CHARS`); a longer one is cut in prompts. */
const MAX_NOTE_CHARS = 6000;

/** The notes, in the order chats are told them, each with what it holds. */
const NOTES: { name: Note; holds: string }[] = [
  { name: "agents", holds: "Your standing instructions" },
  { name: "soul", holds: "Who it is" },
  { name: "user", holds: "What it knows of you" },
  { name: "environment", holds: "Your setup" },
  { name: "memory", holds: "What it keeps" },
];

/** Who answers a hired agent's ask first, as the menu names them. */
const ASKS_GO_TO: { to: AsksGoTo; label: string }[] = [
  { to: "hirer", label: "Their hirer" },
  { to: "user", label: "You" },
];

/** The turns without you an account may set (director.rs `UNATTENDED_TURNS`). */
const TURNS = { min: 10, max: 10000 };

/**
 * Settings → Director: what every chat with it shares (`/api/director`): the allowance a new chat
 * starts with, who answers its agents' asks and how many turns they run without you, and its
 * notes, pages of your personal team's wiki under `notes/`, which open in the wiki's editor. Its
 * tools are set in any chat's Config → Tools.
 */
export function DirectorSettings() {
  const { director, teams, setSettings } = useShell();
  /** The dollars being typed; null while the field shows the saved allowance. */
  const [typed, setTyped] = useState<string | null>(null);
  /** The turns being typed; null while the field shows the saved number. */
  const [typedTurns, setTypedTurns] = useState<string | null>(null);
  const id = useId();
  const personal = teams.status === "ready" ? (teams.data.find((team) => team.personal)?.id ?? null) : null;
  const [pages] = useLoad<WikiPages>(personal === null ? null : `/teams/${personal}/wiki?prefix=notes/`);

  const { settings } = director;
  if (settings.status !== "ready") {
    return settings.status === "error" ? (
      <p role="alert" className="error">
        Couldn't load your Director's settings: {settings.message}
      </p>
    ) : (
      <p className="muted">Loading…</p>
    );
  }
  const usd = typed === null ? null : Number(typed);
  const nanos = usd === null || !Number.isFinite(usd) ? null : Math.round(usd * 1e9);
  const turns = typedTurns === null ? null : Number(typedTurns);
  const turnsOk = turns !== null && Number.isInteger(turns) && turns >= TURNS.min && turns <= TURNS.max;
  return (
    <>
      {director.error && (
        <p role="alert" className="error">
          Couldn't save: {director.error}
        </p>
      )}
      <section>
        <h3>Allowance</h3>
        <p className="muted small">What a new chat and its agents may spend per message from you.</p>
        <form
          className="budget-form"
          onSubmit={(event) => {
            event.preventDefault();
            if (nanos === null || nanos <= 0) return;
            director.save({ allowance: nanos });
            setTyped(null);
          }}
        >
          <label htmlFor={id}>Dollars</label>
          <input
            id={id}
            type="number"
            min="0.01"
            step="0.01"
            inputMode="decimal"
            value={typed ?? String(settings.data.allowance / 1e9)}
            onChange={(event) => setTyped(event.target.value)}
          />
          {typed !== null && (
            <button type="submit" disabled={nanos === null || nanos <= 0}>
              Save
            </button>
          )}
        </form>
      </section>
      <section>
        <h3>Agents</h3>
        <p className="muted small">Protected asks always come to you.</p>
        <div className="setting">
          <label htmlFor={`${id}-asks`}>Asks go to</label>
          <select
            id={`${id}-asks`}
            value={settings.data.asks_go_to}
            onChange={(event) => {
              const picked = ASKS_GO_TO.find((option) => option.to === event.target.value);
              if (picked) director.save({ asks_go_to: picked.to });
            }}
          >
            {ASKS_GO_TO.map((option) => (
              <option key={option.to} value={option.to}>
                {option.label}
              </option>
            ))}
          </select>
        </div>
        <form
          className="budget-form"
          onSubmit={(event) => {
            event.preventDefault();
            if (!turnsOk) return;
            director.save({ unattended_turns: turns });
            setTypedTurns(null);
          }}
        >
          <label htmlFor={`${id}-turns`}>Turns without you</label>
          <input
            id={`${id}-turns`}
            type="number"
            min={TURNS.min}
            max={TURNS.max}
            step="1"
            inputMode="numeric"
            value={typedTurns ?? String(settings.data.unattended_turns)}
            onChange={(event) => setTypedTurns(event.target.value)}
          />
          {typedTurns !== null && (
            <button type="submit" disabled={!turnsOk}>
              Save
            </button>
          )}
        </form>
      </section>
      <section>
        <h3>Notes</h3>
        <p className="muted small">Every chat with it is told them. Agents and soul are yours.</p>
        {pages.status === "error" && (
          <p role="alert" className="error">
            Couldn't load your notes: {pages.message}
          </p>
        )}
        {personal !== null && (
          <ul className="note-list">
            {NOTES.map((note) => {
              const path = `notes/${note.name}`;
              const page = pages.status === "ready" ? pages.data.pages.find((p) => p.path === path) : undefined;
              const size =
                page === undefined || page.chars === 0
                  ? "empty"
                  : `${page.chars.toLocaleString()} / ${MAX_NOTE_CHARS.toLocaleString()}`;
              return (
                <li key={note.name}>
                  <Link to={wikiHref(personal, path)} onClick={() => setSettings(null)}>
                    {note.name}
                  </Link>
                  <span className="muted small">
                    {" "}
                    {note.holds} · {size}
                  </span>
                </li>
              );
            })}
          </ul>
        )}
      </section>
      <section>
        <h3>Tools</h3>
        <p className="muted small">Set in any chat's Config → Tools, for every chat.</p>
      </section>
    </>
  );
}
