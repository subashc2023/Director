import { ArrowUp, Paperclip, Square, X } from "lucide-react";
import { useCallback, useEffect, useRef, useState, type DragEvent } from "react";
import { createPortal } from "react-dom";
import { ACCEPT, messageProblem, readFile, readsProblem, type ReadFile } from "./attachments";
import type { Job } from "./bindings/Job";
import type { QueuedMessage } from "./bindings/QueuedMessage";
import type { Timer } from "./bindings/Timer";
import { FileChip } from "./file-chips";
import { FolderMenu } from "./folder-menu";
import { clockTime } from "./format";
import { harnessOf } from "./harnesses";
import { LockButton } from "./machine-lock";
import { ModelMenu, NoKeyNote } from "./model-menu";
import { providerReady, useOpenChat, useCatalogs, type ChatView } from "./shell-state";
import { ICON_SIZE } from "./icons";
import { formatBytes } from "./storage";

const FORM_ID = "composer-form";
const KEYS_ID = "composer-keys";

/** A file in the message box: read (`readFile`) once `reading` is false. Not kept across a reload. */
export interface DraftFile extends ReadFile {
  key: number;
  name: string;
  reading: boolean;
}

/**
 * The message box's files, and what adds and removes them. A send removes the files it sent
 * (`drop`), not all: one attached while it was on its way stays for the next message.
 */
export function useDraftFiles() {
  const [files, setFiles] = useState<DraftFile[]>([]);
  const nextKey = useRef(0);
  const attach = useCallback((added: File[]) => {
    for (const file of added) {
      const key = nextKey.current++;
      const reading: DraftFile = {
        key,
        name: file.name,
        reading: true,
        kind: null,
        bytes: file.size,
        data: "",
        preview: null,
        problem: null,
      };
      setFiles((current) => [...current, reading]);
      // One removed while it was read stays removed: nothing matches its key.
      const settle = (read: ReadFile) =>
        setFiles((current) => current.map((f) => (f.key === key ? { ...f, ...read, reading: false } : f)));
      readFile(file).then(settle, (cause: unknown) =>
        settle({
          kind: null,
          bytes: file.size,
          data: "",
          preview: null,
          problem: cause instanceof Error ? cause.message : "Can't read it",
        }),
      );
    }
  }, []);
  const remove = useCallback((key: number) => setFiles((current) => current.filter((f) => f.key !== key)), []);
  const drop = useCallback(
    (keys: number[]) => setFiles((current) => current.filter((f) => !keys.includes(f.key))),
    [],
  );
  return { files, attach, remove, drop };
}

/** Whether a drag carries files (rather than text or a link). */
function draggingFiles(event: DragEvent): boolean {
  return event.dataTransfer.types.includes("Files");
}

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
 *
 * Files come by the Attach button, a paste or a drop, and show as chips above the text; one that
 * can't be sent says why, and Send waits until it's removed. Claude Code and Codex chats take
 * text only, so they have no Attach.
 */
export function Composer({
  docked,
  inTeam,
  view,
  text,
  onText,
  files,
  onAttach,
  onRemoveFile,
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
  files: DraftFile[];
  onAttach: (files: File[]) => void;
  onRemoveFile: (key: number) => void;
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
  const { bottomSlot } = useOpenChat();
  const { reloadMachines, providers, models } = useCatalogs();
  const picker = useRef<HTMLInputElement>(null);
  const [dropping, setDropping] = useState(false);
  // A refused send may be a machine that locked since the list was loaded: Unlock then shows.
  useEffect(() => {
    if (error !== null) reloadMachines();
  }, [error, reloadMachines]);
  const provider = providers.status === "ready" ? providers.data.find((p) => p.id === view.provider) : undefined;
  const noKey = provider !== undefined && !providerReady(provider);
  const canAttach = harnessOf(view.provider) === undefined;
  // A model the list doesn't have may read anything: the daemon decides.
  const reads = models.status === "ready" ? (models.data.models.find((m) => m.id === view.model)?.reads ?? null) : null;
  const problems = files.map((file) => file.problem ?? (file.kind === null ? null : readsProblem(file.kind, reads)));
  // A draft's files stay when its model turns to Claude Code or Codex; they can't go there.
  const filesProblem =
    files.length > 0 && !canAttach ? "Text only in this chat" : messageProblem(files.map((file) => file.bytes));
  const filesReady = filesProblem === null && files.every((file, i) => !file.reading && problems[i] === null);
  const send = () => {
    if (!noKey && filesReady) onSend();
  };
  const drop = canAttach
    ? {
        onDragOver: (event: DragEvent) => {
          if (!draggingFiles(event)) return;
          event.preventDefault();
          setDropping(true);
        },
        onDragLeave: (event: DragEvent) => {
          if (!(event.relatedTarget instanceof Node && event.currentTarget.contains(event.relatedTarget))) {
            setDropping(false);
          }
        },
        onDrop: (event: DragEvent) => {
          if (!draggingFiles(event)) return;
          event.preventDefault();
          setDropping(false);
          onAttach(Array.from(event.dataTransfer.files));
        },
      }
    : {};
  const place = docked ? (inTeam ? "composer docked in-team" : "composer docked") : "composer card";
  const line = (
    <ConfigLine
      view={view}
      canSend={!view.running && !sending && (text.trim() !== "" || files.length > 0) && filesReady}
      onAttach={canAttach ? () => picker.current?.click() : null}
      noKey={noKey}
      stopping={stopping}
      onStop={onStop}
      stopLabel={stopLabel}
      agentsWorking={agentsWorking}
    />
  );
  return (
    <>
      <div className={dropping ? `${place} dropping` : place} {...drop}>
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
                {message.files.length > 0 && (
                  <span className="muted small">
                    +{message.files.length} {message.files.length === 1 ? "file" : "files"}
                  </span>
                )}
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
        {files.length > 0 && (
          <ul className="file-chips" aria-label="Files">
            {files.map((file, i) => (
              <FileChip
                key={file.key}
                name={file.name}
                size={file.reading ? "Reading…" : formatBytes(file.bytes)}
                preview={file.preview}
                problem={problems[i] ?? null}
                onRemove={() => onRemoveFile(file.key)}
              />
            ))}
          </ul>
        )}
        {filesProblem !== null && (
          <p role="alert" className="error">
            {filesProblem}
          </p>
        )}
        <input
          ref={picker}
          type="file"
          multiple
          accept={ACCEPT}
          hidden
          onChange={(event) => {
            const chosen = Array.from(event.target.files ?? []);
            // The same file can be picked again after it was removed.
            event.target.value = "";
            if (chosen.length > 0) onAttach(chosen);
          }}
        />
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
            onPaste={(event) => {
              // A screenshot pastes as a file alone. A copy from a document or a sheet carries its
              // text too (often with a picture of it), and pastes as that text.
              if (!canAttach || event.clipboardData.types.includes("text/plain")) return;
              const pasted = Array.from(event.clipboardData.files);
              if (pasted.length === 0) return;
              event.preventDefault();
              onAttach(pasted);
            }}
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
 * The line under the message box: Attach, the folder and model dropdowns, then Send, or Stop
 * while a turn runs. While only the agents below it work, Stop shows before Send. While the chat's
 * machine is locked, Unlock shows instead of Send, and without a key for the model's provider,
 * the note saying so.
 */
function ConfigLine({
  view,
  canSend,
  onAttach,
  noKey,
  stopping,
  onStop,
  stopLabel,
  agentsWorking,
}: {
  view: ChatView;
  canSend: boolean;
  /** Opens the file picker; null where files can't go (a Claude Code or Codex chat). */
  onAttach: (() => void) | null;
  noKey: boolean;
  stopping: boolean;
  onStop: () => void;
  stopLabel: string;
  agentsWorking: boolean;
}) {
  const { machines, reloadMachines } = useCatalogs();
  const machine =
    view.machineId === null || machines.status !== "ready"
      ? undefined
      : machines.data.machines.find((m) => m.id === view.machineId);
  const locked = machine?.online === true && machine.lock.state === "locked";
  const stop = (
    <button type="button" className="send danger" onClick={onStop} disabled={stopping}>
      <Square size={ICON_SIZE.inline} aria-hidden="true" />
      {stopping ? "Stopping…" : stopLabel}
    </button>
  );
  return (
    <div className="config-line">
      <div className="config-chips">
        {onAttach !== null && (
          <button type="button" className="icon-btn" aria-label="Attach" title="Attach" onClick={onAttach}>
            <Paperclip size={ICON_SIZE.inline} aria-hidden="true" />
          </button>
        )}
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
