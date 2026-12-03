import { useId, useState, type ReactNode } from "react";
import { Link, useNavigate } from "react-router";
import type { AsksGoTo } from "./bindings/AsksGoTo";
import type { Compactor } from "./bindings/Compactor";
import type { MachineSessions } from "./bindings/MachineSessions";
import type { MemoryStatus } from "./bindings/MemoryStatus";
import type { ModelTiers } from "./bindings/ModelTiers";
import { api, json } from "./api";
import { useCatalogs, usePage } from "./shell-state";
import { errorText, Loaded, useLoad } from "./load";
import { formatCost, formatUsd } from "./money";
import { openRight } from "./prefs";
import { promptHref } from "./prompt-view";
import { Switch } from "./switch";
import { wikiHref } from "./wiki-list";

/** Who answers a hired agent's ask first, as the menu names them. */
const ASKS_GO_TO: { to: AsksGoTo; label: string }[] = [
  { to: "hirer", label: "Their hirer" },
  { to: "user", label: "You" },
];

/** How a chat compacts, as the menu names the ways (compaction.rs `Compactor`). */
const COMPACTORS: { by: Compactor; label: string }[] = [
  { by: "cached", label: "Same model, cached" },
  { by: "fast", label: "Fast tier" },
];

/** The turns without you an account may set (director.rs `UNATTENDED_TURNS`). */
const TURNS = { min: 10, max: 10000 };

/** The context limits an account may set (compaction.rs `WARN_TOKENS` and the rest). */
const WARN_TOKENS_K = { min: 10, max: 10000 };
const WARN_PERCENT = { min: 10, max: 90 };
const WARN_EVERY_PERCENT = { min: 5, max: 50 };
const COMPACT_PERCENT = { min: 50, max: 100 };
const COMPACT_TOKENS_K = { min: 50, max: 10000 };

/** A setting on a row: its name, and a hint where one is needed, on the left; its control on the right. */
function Row({ id, label, hint, children }: { id?: string; label: string; hint?: string | null; children: ReactNode }) {
  return (
    <div className="setting-row">
      <div className="setting-name">
        {id === undefined ? <span>{label}</span> : <label htmlFor={id}>{label}</label>}
        {hint && <p className="muted small">{hint}</p>}
      </div>
      <div className="setting-control">{children}</div>
    </div>
  );
}

/** Reads a whole number from `min` to `max`, times `scale` (1000 for a field in thousands of tokens). */
function whole(range: { min: number; max: number }, scale = 1) {
  return (typed: string) => {
    const number = Number(typed);
    return Number.isInteger(number) && number >= range.min && number <= range.max ? number * scale : null;
  };
}

/**
 * A number typed into its row's field and saved on its own: Save shows once the field changes,
 * and `save` gets `parse` of what was typed, which is null while that isn't a value it takes.
 * `shown`: the saved value, as the field shows it.
 */
function NumberRow({
  label,
  hint,
  unit,
  shown,
  field,
  parse,
  save,
}: {
  label: string;
  hint?: string;
  unit?: string;
  shown: string;
  field: { min: number; max?: number; step: number; inputMode: "numeric" | "decimal" };
  parse: (typed: string) => number | null;
  save: (value: number) => void;
}) {
  const id = useId();
  /** What is being typed; null while the field shows the saved value. */
  const [typed, setTyped] = useState<string | null>(null);
  const parsed = typed === null ? null : parse(typed);
  return (
    <Row id={id} label={label} hint={hint}>
      <form
        className="budget-form"
        onSubmit={(event) => {
          event.preventDefault();
          if (parsed === null) return;
          save(parsed);
          setTyped(null);
        }}
      >
        <input
          id={id}
          type="number"
          {...field}
          value={typed ?? shown}
          onChange={(event) => setTyped(event.target.value)}
        />
        {unit !== undefined && <span className="muted">{unit}</span>}
        {typed !== null && (
          <button type="submit" disabled={parsed === null}>
            Save
          </button>
        )}
      </form>
    </Row>
  );
}

/**
 * Settings → Director: what every chat with it shares (`/api/director`): the allowance a new chat
 * starts with, who answers its agents' asks and how many turns they run without you, when chats
 * are warned that their context is filling up, and when and with what they compact. Its notes are
 * edited in the Prompt tab, and its tools in the right sidebar's Tools tab.
 */
export function DirectorSettings() {
  const { director } = useCatalogs();
  const { setSettings } = usePage();
  const id = useId();
  const [tiers] = useLoad<ModelTiers>("/models/tiers");

  const { settings } = director;
  if (settings.status !== "ready") {
    return <Loaded what="your Director's settings" state={settings} retry={director.reload} />;
  }
  const integer = { step: 1, inputMode: "numeric" } as const;
  return (
    <>
      {director.error && (
        <p role="alert" className="error">
          Couldn't save: {director.error}
        </p>
      )}
      <section>
        <h3>Chats</h3>
        <NumberRow
          label="Allowance"
          hint="Dollars a new chat may spend per message"
          shown={String(settings.data.allowance / 1e9)}
          field={{ min: 0.01, step: 0.01, inputMode: "decimal" }}
          parse={(typed) => {
            const nanos = Math.round(Number(typed) * 1e9);
            return Number.isFinite(nanos) && nanos > 0 ? nanos : null;
          }}
          save={(allowance) => director.save({ allowance })}
        />
      </section>
      <section>
        <h3>Agents</h3>
        <Row id={`${id}-asks`} label="Asks go to" hint="Protected asks always come to you">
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
        </Row>
        <NumberRow
          label="Turns without you"
          hint="Agent turns since your last message, then it pauses"
          shown={String(settings.data.unattended_turns)}
          field={{ ...integer, ...TURNS }}
          parse={whole(TURNS)}
          save={(turns) => director.save({ unattended_turns: turns })}
        />
      </section>
      <section>
        <h3>Context</h3>
        <p className="muted small">Each comes at whichever is reached first.</p>
        <NumberRow
          label="Warn at"
          unit="k tokens"
          shown={String(settings.data.context_warn_tokens / 1000)}
          field={{ ...integer, ...WARN_TOKENS_K }}
          parse={whole(WARN_TOKENS_K, 1000)}
          save={(tokens) => director.save({ context_warn_tokens: tokens })}
        />
        <NumberRow
          label="Or at"
          unit="% of the window"
          shown={String(settings.data.context_warn_percent)}
          field={{ ...integer, ...WARN_PERCENT }}
          parse={whole(WARN_PERCENT)}
          save={(percent) => director.save({ context_warn_percent: percent })}
        />
        <NumberRow
          label="Then every"
          unit="%"
          shown={String(settings.data.context_warn_every_percent)}
          field={{ ...integer, ...WARN_EVERY_PERCENT }}
          parse={whole(WARN_EVERY_PERCENT)}
          save={(percent) => director.save({ context_warn_every_percent: percent })}
        />
        <NumberRow
          label="Compact at"
          unit="k tokens"
          shown={String(settings.data.context_compact_tokens / 1000)}
          field={{ ...integer, ...COMPACT_TOKENS_K }}
          parse={whole(COMPACT_TOKENS_K, 1000)}
          save={(tokens) => director.save({ context_compact_tokens: tokens })}
        />
        <NumberRow
          label="Or at"
          unit="% of the window"
          shown={String(settings.data.context_compact_percent)}
          field={{ ...integer, ...COMPACT_PERCENT }}
          parse={whole(COMPACT_PERCENT)}
          save={(percent) => director.save({ context_compact_percent: percent })}
        />
        <Row
          id={`${id}-compactor`}
          label="Compact with"
          hint={
            settings.data.compaction === "fast" && tiers.status === "ready" && tiers.data.fast === null
              ? "Fast tier not set"
              : null
          }
        >
          <select
            id={`${id}-compactor`}
            value={settings.data.compaction}
            onChange={(event) => {
              const picked = COMPACTORS.find((option) => option.by === event.target.value);
              if (picked) director.save({ compaction: picked.by });
            }}
          >
            {COMPACTORS.map((option) => (
              <option key={option.by} value={option.by}>
                {option.label}
              </option>
            ))}
          </select>
        </Row>
      </section>
      <Memory on={settings.data.memory} save={(memory) => director.save({ memory })} />
      <section>
        <h3>Elsewhere</h3>
        <Row label="Notes">
          <Link to={promptHref("director", null)} onClick={() => setSettings(null)}>
            Prompt tab
          </Link>
        </Row>
        {/* A new chat is the Director's, whose Tools tab sets them for every chat with it. */}
        <Row label="Tools">
          <Link
            to="/chat"
            onClick={() => {
              setSettings(null);
              openRight("tools");
            }}
          >
            Tools tab
          </Link>
        </Row>
      </section>
    </>
  );
}

/**
 * Settings → Director → Memory (`/api/memory`): whether chats are remembered, the fast tier that
 * runs it, the pages kept, this month's cost, and Remember for the chats from before memory.
 */
function Memory({ on, save }: { on: boolean; save: (on: boolean) => void }) {
  const { setSettings } = usePage();
  const [loaded, reload] = useLoad<MemoryStatus>("/memory");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const status = loaded.status === "ready" ? loaded.data : null;
  const rememberPast = async () => {
    setBusy(true);
    setError(null);
    try {
      await api<MemoryStatus>("/memory/past", { method: "POST" });
      reload();
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setBusy(false);
    }
  };
  return (
    <section>
      <h3>Memory</h3>
      <Row label="Remember chats" hint="Kept as pages in your wiki">
        <Switch checked={on} onChange={save}>
          {on ? "On" : "Off"}
        </Switch>
      </Row>
      {loaded.status === "error" && <Loaded what="memory" state={loaded} retry={reload} />}
      {status && (
        <>
          <Row label="Runs on" hint={status.problem === null ? "Your fast tier" : sentence(status.problem)}>
            {status.model ?? (
              <button type="button" className="link" onClick={() => setSettings("models")}>
                Models
              </button>
            )}
          </Row>
          <Row label="Pages">
            <span>
              {status.pages} of {status.max_pages}{" "}
              <Link to={wikiHref(status.team, null)} onClick={() => setSettings(null)}>
                Wiki
              </Link>
            </span>
          </Row>
          <Row label="This month">
            <span>{formatCost(status.month_cost)}</span>
          </Row>
          {status.past > 0 && (
            <Row label="Older chats" hint={`${status.past} from before memory`}>
              <button type="button" disabled={busy} onClick={() => void rememberPast()}>
                Remember
              </button>
            </Row>
          )}
          <Imports />
          {status.error && (
            <Row label="Last run" hint={status.error}>
              {null}
            </Row>
          )}
        </>
      )}
      {error && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
    </section>
  );
}

/** `text` with its first letter capitalized, as a hint shows the daemon's reason. */
function sentence(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}

/**
 * Memory's imports: each machine's Claude Code and Codex sessions (`/api/memory/machines`), with
 * an Import that starts a chat of its own reading the new ones, with the budget typed.
 */
function Imports() {
  const [loaded, reload] = useLoad<MachineSessions[]>("/memory/machines");
  if (loaded.status === "error") return <Loaded what="your machines' sessions" state={loaded} retry={reload} />;
  if (loaded.status !== "ready" || loaded.data.length === 0) return null;
  return (
    <>
      <p className="muted small">Imports send Claude Code and Codex sessions to your fast tier.</p>
      {loaded.data.map((machine) => (
        <ImportRow key={machine.machine} machine={machine} started={reload} />
      ))}
    </>
  );
}

/** One machine's sessions: why they can't be listed, the import going, or Import for the new ones. */
function ImportRow({ machine, started }: { machine: MachineSessions; started: () => void }) {
  const id = useId();
  const navigate = useNavigate();
  const { setSettings } = usePage();
  /** The budget being typed, in dollars. */
  const [budget, setBudget] = useState("1");
  const [error, setError] = useState<string | null>(null);
  const nanos = Math.round(Number(budget) * 1e9);
  const valid = Number.isFinite(nanos) && nanos > 0;
  const open = (session: number) => {
    setSettings(null);
    void navigate(`/chat/${session}`);
  };
  if (machine.problem !== null && machine.import === null) {
    return (
      <Row label={machine.name} hint={sentence(machine.problem)}>
        {null}
      </Row>
    );
  }
  if (machine.import !== null) {
    const going = machine.import;
    return (
      <Row label={machine.name} hint="Importing">
        <button type="button" className="link" onClick={() => open(going)}>
          Open
        </button>
      </Row>
    );
  }
  const plural = (n: number) => (n === 1 ? "session" : "sessions");
  if (machine.new === 0) {
    return (
      <Row label={machine.name} hint={`${machine.sessions} ${plural(machine.sessions)}, all read`}>
        {null}
      </Row>
    );
  }
  const about = machine.estimate === null ? "" : ` · up to ${formatUsd(machine.estimate)}`;
  return (
    <Row id={id} label={machine.name} hint={error ?? `${machine.new} new ${plural(machine.new)}${about}`}>
      <form
        className="budget-form"
        onSubmit={(event) => {
          event.preventDefault();
          if (!valid) return;
          setError(null);
          api<{ session: number }>("/memory/imports", json("POST", { machine: machine.machine, budget: nanos })).then(
            (made) => {
              started();
              open(made.session);
            },
            (cause: unknown) => setError(errorText(cause)),
          );
        }}
      >
        <span className="muted">$</span>
        <input
          id={id}
          type="number"
          min={0.01}
          step={0.01}
          inputMode="decimal"
          aria-label="Budget"
          value={budget}
          onChange={(event) => setBudget(event.target.value)}
        />
        <button type="submit" disabled={!valid}>
          Import
        </button>
      </form>
    </Row>
  );
}
