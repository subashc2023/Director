import { ArrowUp, Square } from "lucide-react";
import { createPortal } from "react-dom";
import { FolderMenu } from "./folder-menu";
import { ModelMenu } from "./model-menu";
import { useShell, type ChatView } from "./shell-state";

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
  const { bottomSlot } = useShell();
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
              where field-sizing doesn't: app.css sizes the box to its text. The keys are told
              to screen readers only; the bar doesn't show them. */}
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
        {!docked && line}
      </div>
      {docked && bottomSlot !== null && createPortal(line, bottomSlot)}
    </>
  );
}

/**
 * The line under the message box: the folder and model dropdowns, then Send, or Stop while a
 * turn runs.
 */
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
  return (
    <div className="config-line">
      <FolderMenu view={view} />
      <ModelMenu view={view} />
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
