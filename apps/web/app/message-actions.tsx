import { Copy, PenLine, RotateCw, TicketPlus } from "lucide-react";
import { useCallback, useEffect, useId, useRef, useState, type HTMLAttributes, type ReactNode } from "react";
import { imageType } from "./attachments";
import type { ChatEntry } from "./bindings/ChatEntry";
import { useNavigate } from "react-router";
import type { FileInfo } from "./bindings/FileInfo";
import { COPY_LABEL, CopyButton, CopyFace, useCopy } from "./copy";
import { FileChip, fileUrl, MessageFiles } from "./file-chips";
import { ICON_SIZE } from "./icons";
import { formatBytes } from "./storage";
import { ticketDraft } from "./tickets-section";

export type UserEntry = Extract<ChatEntry, { kind: "user" }>;
type Reply = Extract<ChatEntry, { kind: "assistant" }>;
/** Never empty; its first entry is the user message (except in a page that starts mid-turn). */
export type Turn = [ChatEntry, ...ChatEntry[]];
/** A screen with no mouse. The same query hides the buttons under messages in app.css. */
const TOUCH_SCREEN = "(hover: none) and (pointer: coarse)";
/** How long a touch stays on a message, without moving, to open its actions. */
const HOLD_MS = 500;
/** How far (px) a touch can drift and still count as holding still rather than scrolling. */
const HOLD_SLOP = 10;

/** What a user message's buttons do, and why they can't right now (null: they can). */
export interface MessageActions {
  resendBlocked: string | null;
  switchBlocked: string | null;
  showVersion: (entryId: number) => void;
  /** Sends a new version of a message with `text` and the message's files `keep`. */
  sendVersion: (versionOf: number, text: string, keep: number[]) => Promise<boolean>;
}

/**
 * A user message with its files, Copy, Edit, Retry and Save as ticket, and arrows between its
 * versions when it has several. On a touch screen, holding the message opens them in a sheet
 * instead. Retry sends the files again; Edit can drop some, but not add any. Save as ticket opens
 * the Agents page's ticket form with the text as the brief. Without `actions` (a chat shared with
 * you), only Copy.
 */
export function UserMessage({
  sessionId,
  entry,
  actions,
}: {
  sessionId: number;
  entry: UserEntry;
  actions: MessageActions | null;
}) {
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(entry.text);
  const [kept, setKept] = useState<FileInfo[]>(entry.files);
  const [sheet, setSheet] = useState(false);
  const hold = useHold(() => setSheet(true));
  const navigate = useNavigate();
  const position = entry.versions.indexOf(entry.id);
  const previous = entry.versions[position - 1];
  const next = entry.versions[position + 1];
  const resendBlocked = actions?.resendBlocked ?? null;
  const switchBlocked = actions?.switchBlocked ?? null;

  const canSendEdit = (draft.trim() !== "" || kept.length > 0) && resendBlocked === null;

  async function sendEdit() {
    const keep = kept.map((file) => file.id);
    if (await actions?.sendVersion(entry.id, draft, keep)) setEditing(false);
  }

  function edit() {
    setDraft(entry.text);
    setKept(entry.files);
    setEditing(true);
  }

  function retry() {
    void actions?.sendVersion(
      entry.id,
      entry.text,
      entry.files.map((file) => file.id),
    );
  }

  function saveAsTicket() {
    void navigate("/agents", { state: ticketDraft(entry.text) });
  }

  if (editing) {
    return (
      <div className="msg user editing">
        <textarea
          aria-label="Edit message"
          value={draft}
          rows={Math.min(12, draft.split("\n").length + 1)}
          maxLength={20000}
          autoFocus
          onChange={(event) => setDraft(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Escape") setEditing(false);
            if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) {
              event.preventDefault();
              if (canSendEdit) void sendEdit();
            }
          }}
        />
        {kept.length > 0 && (
          <ul className="file-chips" aria-label="Files">
            {kept.map((file) => (
              <FileChip
                key={file.id}
                name={file.name}
                size={formatBytes(file.bytes)}
                preview={imageType(file.kind) === null ? null : fileUrl(sessionId, file.id)}
                problem={null}
                onRemove={() => setKept((current) => current.filter((f) => f.id !== file.id))}
              />
            ))}
          </ul>
        )}
        <div className="msg-actions">
          <button type="button" onClick={() => setEditing(false)}>
            Cancel
          </button>
          <button
            type="button"
            className="primary"
            disabled={!canSendEdit}
            title={resendBlocked ?? undefined}
            onClick={() => void sendEdit()}
          >
            Send
          </button>
        </div>
      </div>
    );
  }

  return (
    <div className={entry.text === "" ? "user-message files-only" : "user-message"}>
      {entry.text !== "" && (
        <div className="msg user" {...hold}>
          {entry.text}
        </div>
      )}
      {entry.files.length > 0 && <MessageFiles sessionId={sessionId} files={entry.files} />}
      <div className="msg-actions">
        {actions !== null && entry.versions.length > 1 && (
          <span className="versions" title={switchBlocked ?? undefined}>
            <button
              type="button"
              aria-label="Previous version"
              disabled={previous === undefined || switchBlocked !== null}
              onClick={() => previous !== undefined && actions.showVersion(previous)}
            >
              ‹
            </button>
            <span>
              <span aria-hidden="true">
                {position + 1} / {entry.versions.length}
              </span>
              <span className="visually-hidden">
                Version {position + 1} of {entry.versions.length}
              </span>
            </span>
            <button
              type="button"
              aria-label="Next version"
              disabled={next === undefined || switchBlocked !== null}
              onClick={() => next !== undefined && actions.showVersion(next)}
            >
              ›
            </button>
          </span>
        )}
        {entry.text !== "" && <CopyButton text={entry.text} />}
        {actions !== null && (
          <>
            <button
              type="button"
              className="icon-btn"
              aria-label="Edit"
              disabled={resendBlocked !== null}
              title={resendBlocked ?? "Edit"}
              onClick={edit}
            >
              <PenLine className="icon" size={ICON_SIZE.menu} aria-hidden="true" />
            </button>
            <button
              type="button"
              className="icon-btn"
              aria-label="Retry"
              disabled={resendBlocked !== null}
              title={resendBlocked ?? "Retry"}
              onClick={retry}
            >
              <RotateCw className="icon" size={ICON_SIZE.menu} aria-hidden="true" />
            </button>
            {entry.text !== "" && (
              <button
                type="button"
                className="icon-btn"
                aria-label="Save as ticket"
                title="Save as ticket"
                onClick={saveAsTicket}
              >
                <TicketPlus className="icon" size={ICON_SIZE.menu} aria-hidden="true" />
              </button>
            )}
          </>
        )}
      </div>
      {sheet && (
        <ActionSheet label="Message actions" text={entry.text} onClose={() => setSheet(false)}>
          <SheetCopy text={entry.text} onCopied={() => setSheet(false)}>
            Copy
          </SheetCopy>
          {actions !== null && (
            <>
              <button
                type="button"
                disabled={resendBlocked !== null}
                onClick={() => {
                  setSheet(false);
                  edit();
                }}
              >
                <PenLine className="icon" size={ICON_SIZE.menu} aria-hidden="true" />
                Edit
              </button>
              <button
                type="button"
                disabled={resendBlocked !== null}
                onClick={() => {
                  setSheet(false);
                  retry();
                }}
              >
                <RotateCw className="icon" size={ICON_SIZE.menu} aria-hidden="true" />
                Retry
              </button>
              <button type="button" onClick={saveAsTicket}>
                <TicketPlus className="icon" size={ICON_SIZE.menu} aria-hidden="true" />
                Save as ticket
              </button>
              {resendBlocked !== null && <p className="muted small">{resendBlocked}</p>}
            </>
          )}
        </ActionSheet>
      )}
    </div>
  );
}

/**
 * The copy menu under the Director's reply to a turn. Copy: the reply's final answer (its last
 * text). Copy all: every step's thinking and text, in order. The same two in a sheet while `sheet`
 * (a touch screen, where holding the reply's text opens it).
 */
export function ReplyActions({ turn, sheet, onSheetClose }: { turn: Turn; sheet: boolean; onSheetClose: () => void }) {
  const replies = turn.filter((entry): entry is Reply => entry.kind === "assistant");
  const answer = replies.findLast((reply) => reply.text !== null)?.text ?? null;
  const all = replies
    .flatMap((reply) => [reply.thinking === null ? null : `Thinking:\n${reply.thinking}`, reply.text])
    .filter((part): part is string => part !== null)
    .join("\n\n");
  if (all === "") return null;
  return (
    <>
      <div className="msg-actions reply-actions">
        <CopyMenu answer={answer} all={all} />
      </div>
      {/* Outside the row: the row is hidden on a touch screen until something in it has focus. */}
      {sheet && (
        <ActionSheet label="Reply actions" text={all} onClose={onSheetClose}>
          <SheetCopy text={answer} onCopied={onSheetClose}>
            Copy{" "}
            <span className="muted small">
              {answer === null ? "this reply has no answer text" : "the final answer"}
            </span>
          </SheetCopy>
          <SheetCopy text={all} onCopied={onSheetClose}>
            Copy all <span className="muted small">with thinking</span>
          </SheetCopy>
        </ActionSheet>
      )}
    </>
  );
}

/**
 * Pointer handlers that call `onHold` once a touch has stayed on the element, still, for HOLD_MS.
 * Only on a touch screen: with a mouse, the buttons under a message do the same. app.css turns the
 * browser's own long press (selecting text, the callout) off on the elements these go on.
 */
export function useHold(onHold: (() => void) | null): HTMLAttributes<HTMLElement> {
  const press = useRef<{ x: number; y: number; timer: number } | null>(null);
  const cancel = useCallback(() => {
    if (press.current === null) return;
    clearTimeout(press.current.timer);
    press.current = null;
  }, []);
  // A message that leaves the page mid-press doesn't open its sheet afterwards.
  useEffect(() => cancel, [cancel]);
  if (onHold === null) return {};
  return {
    onPointerDown: (event) => {
      if (event.pointerType !== "touch" || !event.isPrimary || !matchMedia(TOUCH_SCREEN).matches) return;
      cancel();
      const timer = window.setTimeout(() => {
        press.current = null;
        onHold();
      }, HOLD_MS);
      press.current = { x: event.clientX, y: event.clientY, timer };
    },
    onPointerMove: (event) => {
      const start = press.current;
      if (start !== null && Math.hypot(event.clientX - start.x, event.clientY - start.y) > HOLD_SLOP) cancel();
    },
    onPointerUp: cancel,
    // The browser took the touch over: a scroll or a pinch.
    onPointerCancel: cancel,
    // Android's own long-press menu.
    onContextMenu: (event) => {
      if (matchMedia(TOUCH_SCREEN).matches) event.preventDefault();
    },
  };
}

/**
 * A message's actions on a touch screen, opened by holding the message: a native <dialog> along
 * the bottom of the screen, shown with showModal(), so the page behind is inert and Esc, Back or a
 * tap on the backdrop closes it. Holding a message no longer selects its text, so the text shows
 * at the top of the sheet, where it can be selected. Mounted only while open.
 *
 * Esc, Back and the backdrop call `onClose` themselves, which unmounts the sheet at once. The
 * dialog's close event can come most of a second after it closes (Chromium), and a hold in that
 * gap would find its sheet still mounted, so it wouldn't open again.
 */
function ActionSheet({
  label,
  text,
  onClose,
  children,
}: {
  label: string;
  text: string;
  onClose: () => void;
  children: ReactNode;
}) {
  const dialog = useRef<HTMLDialogElement>(null);

  useEffect(() => {
    const element = dialog.current;
    if (element !== null && !element.open) element.showModal();
  }, []);

  return (
    // biome-ignore lint/a11y/useKeyWithClickEvents: Escape closes a dialog; a click here is on its backdrop
    <dialog
      ref={dialog}
      className="sheet"
      aria-label={label}
      onCancel={onClose}
      onClose={onClose}
      onClick={(event) => {
        // The content fills the dialog, so a click on the dialog itself is on the backdrop.
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div className="sheet-text">{text}</div>
      <div className="sheet-actions">{children}</div>
    </dialog>
  );
}

/** A sheet's Copy: closes the sheet once copied, and says so when copying failed. `text` null: off. */
function SheetCopy({ text, onCopied, children }: { text: string | null; onCopied: () => void; children: ReactNode }) {
  const [state, copy] = useCopy();
  return (
    <button
      type="button"
      disabled={text === null}
      onClick={() => text !== null && void copy(text).then((copied) => copied && onCopied())}
    >
      <Copy className="icon" size={ICON_SIZE.menu} aria-hidden="true" />
      {state === "failed" ? "Copy failed" : children}
    </button>
  );
}

/** A Copy button for `answer`, and a menu to choose between it and `all`. */
function CopyMenu({ answer, all }: { answer: string | null; all: string }) {
  const id = useId();
  const caret = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const [state, copy] = useCopy();

  // The menu opens in the top layer, so it is placed under its button when it opens.
  useEffect(() => {
    const element = menu.current;
    if (element === null) return;
    const place = (event: Event) => {
      if ((event as ToggleEvent).newState !== "open" || caret.current === null) return;
      const box = caret.current.getBoundingClientRect();
      element.style.top = `${box.bottom + 4}px`;
      element.style.left = `${box.left}px`;
    };
    element.addEventListener("beforetoggle", place);
    return () => element.removeEventListener("beforetoggle", place);
  }, []);

  function choose(text: string) {
    menu.current?.hidePopover();
    void copy(text);
  }

  return (
    <span className="split-button">
      <button
        type="button"
        className="icon-btn"
        aria-label={COPY_LABEL[state]}
        disabled={answer === null}
        title={answer === null ? "This reply has no answer text" : COPY_LABEL[state]}
        onClick={() => answer !== null && copy(answer)}
      >
        <CopyFace state={state} />
      </button>
      <button type="button" ref={caret} popoverTarget={id} aria-label="Copy options">
        ▾
      </button>
      <div id={id} popover="auto" ref={menu} className="menu anchored" role="group" aria-label="Copy options">
        <button type="button" disabled={answer === null} onClick={() => answer !== null && choose(answer)}>
          Copy <span className="muted small">the final answer</span>
        </button>
        <button type="button" onClick={() => choose(all)}>
          Copy all <span className="muted small">with thinking</span>
        </button>
      </div>
    </span>
  );
}
