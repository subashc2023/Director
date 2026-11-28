import { useId, useState } from "react";
import { Link } from "react-router";
import type { AsksGoTo } from "./bindings/AsksGoTo";
import type { Compactor } from "./bindings/Compactor";
import type { ModelTiers } from "./bindings/ModelTiers";
import { useCatalogs, usePage } from "./shell-state";
import { Loaded, useLoad } from "./load";
import { promptHref } from "./prompt-view";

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

/**
 * A whole number from `min` to `max` in its field, saved on its own: `save` gets it times
 * `scale` (1000 for a field in thousands of tokens), as the setting holds it.
 */
function NumberSetting({
  label,
  value,
  range,
  scale = 1,
  save,
}: {
  label: string;
  value: number;
  range: { min: number; max: number };
  scale?: number;
  save: (value: number) => void;
}) {
  const id = useId();
  /** What is being typed; null while the field shows the saved value. */
  const [typed, setTyped] = useState<string | null>(null);
  const number = typed === null ? null : Number(typed);
  const ok = number !== null && Number.isInteger(number) && number >= range.min && number <= range.max;
  return (
    <form
      className="budget-form"
      onSubmit={(event) => {
        event.preventDefault();
        if (number === null || !ok) return;
        save(number * scale);
        setTyped(null);
      }}
    >
      <label htmlFor={id}>{label}</label>
      <input
        id={id}
        type="number"
        min={range.min}
        max={range.max}
        step="1"
        inputMode="numeric"
        value={typed ?? String(value / scale)}
        onChange={(event) => setTyped(event.target.value)}
      />
      {typed !== null && (
        <button type="submit" disabled={!ok}>
          Save
        </button>
      )}
    </form>
  );
}

/**
 * Settings → Director: what every chat with it shares (`/api/director`): the allowance a new chat
 * starts with, who answers its agents' asks and how many turns they run without you, when chats
 * are warned that their context is filling up, and when and with what they compact. Its notes are
 * edited in the Prompt tab. Its tools are set in
 * any chat's Config → Tools.
 */
export function DirectorSettings() {
  const { director } = useCatalogs();
  const { setSettings } = usePage();
  /** The dollars being typed; null while the field shows the saved allowance. */
  const [typed, setTyped] = useState<string | null>(null);
  /** The turns being typed; null while the field shows the saved number. */
  const [typedTurns, setTypedTurns] = useState<string | null>(null);
  const id = useId();
  const [tiers] = useLoad<ModelTiers>("/models/tiers");

  const { settings } = director;
  if (settings.status !== "ready") {
    return <Loaded what="your Director's settings" state={settings} retry={director.reload} />;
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
        <h3>Context</h3>
        <p className="muted small">The first warning comes at whichever is reached first.</p>
        <div className="context-limits">
          <NumberSetting
            label="Warn at k tokens"
            value={settings.data.context_warn_tokens}
            range={WARN_TOKENS_K}
            scale={1000}
            save={(tokens) => director.save({ context_warn_tokens: tokens })}
          />
          <NumberSetting
            label="or % of window"
            value={settings.data.context_warn_percent}
            range={WARN_PERCENT}
            save={(percent) => director.save({ context_warn_percent: percent })}
          />
          <NumberSetting
            label="Then every %"
            value={settings.data.context_warn_every_percent}
            range={WARN_EVERY_PERCENT}
            save={(percent) => director.save({ context_warn_every_percent: percent })}
          />
          <NumberSetting
            label="Compact at %"
            value={settings.data.context_compact_percent}
            range={COMPACT_PERCENT}
            save={(percent) => director.save({ context_compact_percent: percent })}
          />
        </div>
        <div className="setting">
          <label htmlFor={`${id}-compactor`}>Compact with</label>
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
          {settings.data.compaction === "fast" && tiers.status === "ready" && tiers.data.fast === null && (
            <p className="muted small">Fast tier not set</p>
          )}
        </div>
      </section>
      <section>
        <h3>Notes</h3>
        <p className="muted small">
          Edited in the{" "}
          <Link to={promptHref("director", null)} onClick={() => setSettings(null)}>
            Prompt tab
          </Link>
          .
        </p>
      </section>
      <section>
        <h3>Tools</h3>
        <p className="muted small">Set in any chat's Config → Tools, for every chat.</p>
      </section>
    </>
  );
}
