import { CornerDownRight, Wrench } from "lucide-react";
import { AppearanceSettings } from "../appearance-settings";
import { ICON_SIZE } from "../icons";
import { shownMode, usePrefs } from "../prefs";
import { Segmented } from "../segmented";
import { ACCENTS, PALETTES, themeTokens } from "../themes";
import "./style.css";

const HUES = [1, 2, 3, 4] as const;
const CALLS = [
  ["ok", "ok", "Worked"],
  ["failed", "error", "Failed"],
  ["running", "running…", "Running"],
  ["asking", "needs your approval", "Asking"],
] as const;
const LEGEND = ["call", "tool", "review", "wait", "live", "error", "asked"] as const;
const SIZES = [
  { id: "a", label: "First" },
  { id: "b", label: "Second" },
  { id: "c", label: "Third" },
] as const;

/**
 * Every colour token and the main things drawn with them, on one page: to look over a theme at
 * once, and to take one screenshot per theme. In development only (routes.ts): run
 * `pnpm --filter @director/web dev` and open /style. It is markup with the stylesheets' own
 * classes, not the components and their data, so it shows what a rule looks like; how a component
 * behaves is still checked on its own page (scripts/seed-ui.py fills one with sample agents).
 */
export default function Style() {
  const prefs = usePrefs();
  const mode = shownMode(prefs.theme);
  const palette = PALETTES.find(
    (p) => p.mode === mode && p.id === (mode === "light" ? prefs.lightPalette : prefs.darkPalette),
  );
  const accent = ACCENTS.find((a) => a.id === prefs.accent);
  const tokens: Record<string, string> =
    palette === undefined || accent === undefined ? {} : themeTokens(palette, accent, prefs.tinted);
  return (
    <main className="style-page">
      <h1>Style</h1>
      <section>
        <h2>Theme</h2>
        <AppearanceSettings />
      </section>
      <section>
        <h2>Tokens</h2>
        <ul className="style-tokens">
          {Object.entries(tokens)
            .filter(([, value]) => value.startsWith("#"))
            .map(([name, value]) => (
              <li key={name}>
                <span className="style-swatch" style={{ background: value }} />
                <code>{name}</code>
                <span className="muted small">{value}</span>
              </li>
            ))}
        </ul>
      </section>
      <section>
        <h2>Controls</h2>
        <div className="style-row">
          <button type="button">Button</button>
          <button type="button" className="primary">
            Primary
          </button>
          <button type="button" className="danger">
            Danger
          </button>
          <button type="button" disabled>
            Disabled
          </button>
          <input type="text" defaultValue="Text" aria-label="Text" />
          <label>
            <input type="checkbox" defaultChecked /> Checked
          </label>
        </div>
        <div className="style-row">
          <Segmented label="Sample" options={SIZES} value="a" onChange={() => {}} />
          <Segmented compact label="Compact sample" options={SIZES} value="b" onChange={() => {}} />
          {HUES.map((hue) => (
            <button key={hue} type="button" className="chip" data-hue={hue} aria-pressed={hue === 1}>
              Project {hue}
            </button>
          ))}
          <span className="tag">Tag</span>
          {/* biome-ignore lint/a11y/noAmbiguousAnchorText: a sample of the link style */}
          <a href="#top">Link</a>
          <span className="error">Error</span>
        </div>
      </section>
      <section>
        <h2>Chat</h2>
        <div className="style-chat">
          <div className="msg user">Your message, in the accent.</div>
          <div className="notice">A notice from the daemon.</div>
          <div className="msg agent">A brief or a report from another agent.</div>
          {CALLS.map(([outcome, status, text]) => (
            <div key={outcome} className={`call ${outcome}`}>
              <div className="call-line">
                <Wrench className="icon" size={ICON_SIZE.menu} aria-hidden="true" />
                <code className="call-name">tool_name</code>
                <span className="call-args">
                  <span className="muted">what: </span>
                  {text}
                </span>
                <span className={`call-status${outcome === "ok" ? " ok" : outcome === "failed" ? " error" : ""}`}>
                  {status}
                </span>
              </div>
              {(outcome === "ok" || outcome === "failed") && (
                <div className="call-line call-reply">
                  <CornerDownRight className="icon" size={ICON_SIZE.menu} aria-hidden="true" />
                  <div className="call-result">Its result, on one line.</div>
                </div>
              )}
            </div>
          ))}
        </div>
      </section>
      <section>
        <h2>Agents and the timeline</h2>
        <div className="style-row">
          {HUES.map((hue) => (
            <article key={hue} className="agent-card team-card" data-hue={hue} data-chosen={hue === 1 ? "" : undefined}>
              <div className="card-head">
                <span className="card-name">Manager</span>
              </div>
              <div className="card-meta muted small">Project {hue}</div>
              <div className="card-meter small">
                <span>{hue * 24}%</span>
                <span className="bar" aria-hidden="true">
                  <span className={hue === 4 ? "fill near" : "fill"} style={{ width: `${hue * 24}%` }} />
                </span>
              </div>
              <svg width="120" height="14" aria-hidden="true">
                <rect className="tl-seg tl-call" data-hue={hue} x="0" y="0" width="50" height="14" />
                <rect className="tl-seg tl-tool" data-hue={hue} x="54" y="0" width="30" height="14" />
                <rect className="tl-seg tl-review" data-hue={hue} x="88" y="3" width="30" height="8" />
              </svg>
            </article>
          ))}
        </div>
        <ul className="tl-legend small muted">
          {LEGEND.map((tone) => (
            <li key={tone}>
              <span className={`tl-swatch tl-${tone}`} />
              {tone}
            </li>
          ))}
        </ul>
      </section>
    </main>
  );
}
