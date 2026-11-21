import { ArrowUp, Square, X } from "lucide-react";
import { useEffect } from "react";
import { createPortal } from "react-dom";
import type { Job } from "./bindings/Job";
import type { QueuedMessage } from "./bindings/QueuedMessage";
import type { Timer } from "./bindings/Timer";
import { FolderMenu } from "./folder-menu";
import { clockTime } from "./format";
import { LockButton } from "./machine-lock";
import { ModelMenu, NoKeyNote } from "./model-menu";
import { providerReady, useShell, type ChatView } from "./shell-state";
import { ICON_SIZE } from "./icons";

const FORM_ID = "composer-form";
const KEYS_ID = "composer-keys";

/**
 * The message box and its config line. On a draft it's a card floating mid-page, with the line
 * under the text. Once there is a session it docks: the textarea sits on the bottom bar and the
 * line moves into the bar, through a portal, so both share the chat width (in the team view's
 * panel it stays under the box instead). While a turn runs,
 * Enter still sends: the message is queued for the turn's next step, and shows above the box
 * until then. On a machine that is locked, Unlock takes Send's place. When the chat's team has no
 * key for the model's provider, a note saying so does, and nothing sends: the key is missing
 * before the message is written, not after it is sent. A timer the chat set (`wake_after`) shows
 * above the box too, with its note, until it fires or its × cancels it; so does each background
 * command it runs (`shell_start`), until it ends or its Stop stops it.
 */
export function Composer({
  docked,
  inTeam,
  view,
  text,
  onText,
  onSend,
  onStop,
  queued,
  onUnqueue,
  sending,
  stopping,
  error,
  stopLabel,
  agentsWorking,
  note,
  timer,
  onCancelTimer,
  jobs,
  onStopJob,
}: {
  docked: boolean;
  /** In the team view's panel, where the config line stays under the box, not in the bottom bar. */
  inTeam: boolean;
  view: ChatView;
  text: string;
  onText: (text: string) => void;
  onSend: () => void;
  onStop: () => void;
  queued: QueuedMessage[];
  onUnqueue: (id: number) => void;
  sending: boolean;
  stopping: boolean;
  error: string | null;
  /** "Stop all" on an agent with agents: Stop stops them too. */
  stopLabel: string;
  /** Agents below this chat are working while it isn't, so Stop shows beside Send. */
  agentsWorking: boolean;
  /** Why a paused agent waits, above the box. */
  note: string | null;
  /** The chat's timer, if it set one. */
  timer: Timer | null;
  onCancelTimer: () => void;
  /** The background commands it runs. */
  jobs: Job[];
  onStopJob: (id: number) => void;
}) {
  const { bottomSlot, reloadMachines, providers } = useShell();
  // A refused send may be a machine that locked since the list was loaded: Unlock then shows.
  useEffect(() => {
    if (error !== null) reloadMachines();
  }, [error, reloadMachines]);
  const provider = providers.status === "ready" ? providers.data.find((p) => p.id === view.provider) : undefined;
  const noKey = provider !== undefined && !providerReady(provider);
  const send = () => {
    if (!noKey) onSend();
  };
  const line = (
    <ConfigLine
      view={view}
      canSend={!view.running && !sending && text.trim() !== ""}
      noKey={noKey}
      stopping={stopping}
      onStop={onStop}
      stopLabel={stopLabel}
      agentsWorking={agentsWorking}
    />
  );
  return (
    <>
      <div className={docked ? (inTeam ? "composer docked in-team" : "composer docked") : "composer card"}>
        {note !== null && (
          <p className="notice paused-note" role="status">
            {note}
          </p>
        )}
        {timer !== null && (
          <ul className="queued" aria-label="Timer">
            <li>
              <span className="muted small">Wakes at {clockTime(timer.due_at)}</span>
              <span className="queued-text" title={timer.note}>
                {timer.note}
              </span>
              <button
                type="button"
                className="icon-btn"
                aria-label="Cancel timer"
                title="Cancel timer"
                onClick={onCancelTimer}
              >
                <X size={ICON_SIZE.inline} aria-hidden="true" />
              </button>
            </li>
          </ul>
        )}
        {jobs.length > 0 && (
          <ul className="queued" aria-label="Background commands">
            {jobs.map((job) => (
              <li key={job.id}>
                <span className="muted small">Running</span>
                <code className="queued-text" title={job.command}>
                  {job.command}
                </code>
                <span className="muted small">
                  {job.machine ?? "this computer"} · since {clockTime(job.started_at)}
                </span>
                <button
                  type="button"
                  className="icon-btn"
                  aria-label="Stop job"
                  title="Stop job"
                  onClick={() => onStopJob(job.id)}
                >
                  <Square size={ICON_SIZE.inline} aria-hidden="true" />
                </button>
              </li>
            ))}
          </ul>
        )}
        {queued.length > 0 && (
          <ul className="queued" aria-label="Queued messages">
            {queued.map((message) => (
              <li key={message.id}>
                <span className="muted small">Queued</span>
                <span className="queued-text">{message.text}</span>
                <button
                  type="button"
                  className="icon-btn"
                  aria-label="Take back"
                  title="Take back"
                  onClick={() => onUnqueue(message.id)}
                >
                  <X size={ICON_SIZE.inline} aria-hidden="true" />
                </button>
              </li>
            ))}
          </ul>
        )}
        <form
          id={FORM_ID}
          onSubmit={(event) => {
            event.preventDefault();
            send();
          }}
        >
          {/* maxLength mirrors MAX_USER_CHARS in crates/directord/src/chat.rs. rows only applies
              where field-sizing doesn't: app.css sizes the box to its text. The keys are told
              to screen readers only; the bar doesn't show them. */}
          <textarea
            aria-label="Message"
            aria-describedby={KEYS_ID}
            placeholder={view.running ? "Add to the running turn" : "Send a message"}
            rows={3}
            maxLength={20000}
            value={text}
            onChange={(event) => onText(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) {
                event.preventDefault();
                send();
              }
            }}
          />
          <span id={KEYS_ID} className="visually-hidden">
            Enter sends; Shift+Enter starts a new line.
          </span>
        </form>
        {error && (
          <p role="alert" className="error">
            {error}
          </p>
        )}
        {/* A refused model or level change: the bar is where they are made. */}
        {view.configError && (
          <p role="alert" className="error">
            {view.configError}
          </p>
        )}
        {(!docked || inTeam) && line}
      </div>
      {docked && !inTeam && bottomSlot !== null && createPortal(line, bottomSlot)}
    </>
  );
}

/**
 * The line under the message box: the folder and model dropdowns, then Send, or Stop while a
 * turn runs. While only the agents below it work, Stop shows before Send. While the chat's
 * machine is locked, Unlock shows instead of Send, and without a key for the model's provider,
 * the note saying so.
 */
function ConfigLine({
  view,
  canSend,
  noKey,
  stopping,
  onStop,
  stopLabel,
  agentsWorking,
}: {
  view: ChatView;
  canSend: boolean;
  noKey: boolean;
  stopping: boolean;
  onStop: () => void;
  stopLabel: string;
  agentsWorking: boolean;
}) {
  const { machines, reloadMachines } = useShell();
  const machine =
    view.machineId === null || machines.status !== "ready"
      ? undefined
      : machines.data.machines.find((m) => m.id === view.machineId);
  const locked = machine !== undefined && machine.online && machine.lock.state === "locked";
  const stop = (
    <button type="button" className="send danger" onClick={onStop} disabled={stopping}>
      <Square size={ICON_SIZE.inline} aria-hidden="true" />
      {stopping ? "Stopping…" : stopLabel}
    </button>
  );
  return (
    <div className="config-line">
      <div className="config-chips">
        <FolderMenu view={view} />
        <ModelMenu view={view} />
      </div>
      {view.running ? (
        stop
      ) : (
        <>
          {agentsWorking && stop}
          {locked ? (
            <LockButton machine={machine} className="send" onChange={reloadMachines} />
          ) : noKey ? (
            <NoKeyNote view={view} className="key-note muted small" />
          ) : (
            <button type="submit" form={FORM_ID} className="send primary" disabled={!canSend}>
              <ArrowUp size={ICON_SIZE.inline} aria-hidden="true" />
              Send
            </button>
          )}
        </>
      )}
    </div>
  );
}
