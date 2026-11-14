import { ArrowUp, Gauge, SlidersHorizontal, Square, Wrench } from "lucide-react";
import { createPortal } from "react-dom";
import { contextUsage, usageLabel } from "./context-usage";
import { formatCost } from "./money";
import { openRight } from "./prefs";
import { useWorkspace, type ChatView } from "./workspace";

const FORM_ID = "composer-form";
const KEYS_ID = "composer-keys";

/**
 * The message box and its config line. On a draft it's a card floating mid-page, with the line
 * under the text. Once there is a session it docks: the textarea sits on the bottom bar and the
 * line moves into the bar, through a portal, so both share the chat width.
 */
export function Composer({
  docked,
  view,
  text,
  onText,
  onSend,
  onStop,
  sending,
  stopping,
  error,
}: {
  docked: boolean;
  view: ChatView;
  text: string;
  onText: (text: string) => void;
  onSend: () => void;
  onStop: () => void;
  sending: boolean;
  stopping: boolean;
  error: string | null;
}) {
  const { bottomSlot } = useWorkspace();
  const line = (
    <ConfigLine
      view={view}
      canSend={!view.running && !sending && text.trim() !== ""}
      stopping={stopping}
      onStop={onStop}
    />
  );
  return (
    <>
      <div className={docked ? "composer docked" : "composer card"}>
        <form
          id={FORM_ID}
          onSubmit={(event) => {
            event.preventDefault();
            onSend();
          }}
        >
          {/* maxLength mirrors MAX_USER_CHARS in crates/directord/src/chat.rs. rows only applies
              where field-sizing doesn't: app.css sizes the box to its text. */}
          <textarea
            aria-label="Message to the Director"
            aria-describedby={KEYS_ID}
            placeholder="Send a message"
            rows={3}
            maxLength={20000}
            value={text}
            onChange={(event) => onText(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) {
                event.preventDefault();
                onSend();
              }
            }}
          />
        </form>
        {error && (
          <p role="alert" className="error">
            {error}
          </p>
        )}
        {!docked && line}
      </div>
      {docked && bottomSlot !== null && createPortal(line, bottomSlot)}
    </>
  );
}

function ConfigLine({
  view,
  canSend,
  stopping,
  onStop,
}: {
  view: ChatView;
  canSend: boolean;
  stopping: boolean;
  onStop: () => void;
}) {
  const { models, tools, context } = useWorkspace();
  // Tools the model is offered: those in toolsets that aren't hidden.
  const enabled =
    tools.status === "ready"
      ? tools.data
          .filter((toolset) => !view.hiddenToolsets.includes(toolset.id))
          .reduce((count, toolset) => count + toolset.tools.length, 0)
      : null;
  const awaiting = !view.running && view.session?.awaiting_approval != null;
  const usage =
    context.status === "ready"
      ? contextUsage(context.data, models.status === "ready" ? models.data.models : null)
      : null;
  return (
    <div className="config-line">
      <button type="button" className="chip" onClick={() => openRight("config")} title="Model">
        <SlidersHorizontal size={14} aria-hidden="true" />
        <span className="chip-text">{view.model ?? "Model"}</span>
      </button>
      <button type="button" className="chip" onClick={() => openRight("tools")} title="Tools">
        <Wrench size={14} aria-hidden="true" />
        <span className="chip-text">
          {enabled === null ? "Tools" : `${enabled} ${enabled === 1 ? "tool" : "tools"}`}
        </span>
      </button>
      <button type="button" className="chip" onClick={() => openRight("context")} title="Context and spend">
        <Gauge size={14} aria-hidden="true" />
        <span className="chip-text">
          {context.status === "ready" && usage !== null
            ? `${usageLabel(usage)} · ${formatCost(context.data.spend.total)}`
            : "Context"}
        </span>
      </button>
      {view.running || awaiting ? (
        <span className="muted working">{awaiting ? "Needs approval" : "Working…"}</span>
      ) : (
        <span id={KEYS_ID} className="muted keys">
          <span>
            <kbd>Enter</kbd> send
          </span>
          <span>
            <kbd>Shift</kbd>+<kbd>Enter</kbd> new line
          </span>
        </span>
      )}
      {view.running ? (
        <button type="button" className="send" onClick={onStop} disabled={stopping}>
          <Square size={14} aria-hidden="true" />
          {stopping ? "Stopping…" : "Stop"}
        </button>
      ) : (
        <button type="submit" form={FORM_ID} className="send" disabled={!canSend}>
          <ArrowUp size={14} aria-hidden="true" />
          Send
        </button>
      )}
    </div>
  );
}
