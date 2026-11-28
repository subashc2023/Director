import { useEffect, useId, useRef, useState } from "react";

/**
 * The app's own confirm() and prompt(): a small modal <dialog> over whatever is open, Settings
 * included, in the app's colours rather than the browser's. Each call resolves once its dialog
 * closes. `<Dialogs />` (root.tsx) shows them one at a time, in the order asked.
 */

/** A question before something happens. */
export interface Confirmation {
  /** The question, in a sentence or two. */
  message: string;
  /** The button that goes ahead: a verb, such as "Delete". */
  action: string;
  /** Going ahead loses something, so its button is red. */
  danger?: boolean;
}

/** A line of text to type. */
export interface TextQuestion {
  /** The dialog's heading, such as "Rename chat". */
  title: string;
  /** What the field starts with, selected. */
  value: string;
  /** The button that goes ahead, such as "Rename". */
  action: string;
  maxLength?: number;
}

type Question =
  | { kind: "confirm"; question: Confirmation; answer: (yes: boolean) => void }
  | { kind: "text"; question: TextQuestion; answer: (text: string | null) => void };
/** A question in the queue; the id keys its dialog. */
type Asked = Question & { id: number };

let lastId = 0;
let ask: ((question: Asked) => void) | null = null;

function show(question: Question) {
  if (ask === null) throw new Error("No <Dialogs /> is mounted");
  lastId += 1;
  ask({ ...question, id: lastId });
}

/** Like confirm(): true once the user goes ahead, false if they cancel. */
export function confirmDialog(question: Confirmation): Promise<boolean> {
  return new Promise((answer) => show({ kind: "confirm", question, answer }));
}

/** Like prompt(): the text typed, or null if the user cancels. */
export function textDialog(question: TextQuestion): Promise<string | null> {
  return new Promise((answer) => show({ kind: "text", question, answer }));
}

export function Dialogs() {
  const [queue, setQueue] = useState<Asked[]>([]);
  useEffect(() => {
    ask = (question) => setQueue((queue) => [...queue, question]);
    return () => {
      ask = null;
    };
  }, []);
  const first = queue[0];
  if (first === undefined) return null;
  return (
    <Shown key={first.id} asked={first} onClosed={() => setQueue((queue) => queue.filter((q) => q !== first))} />
  );
}

/**
 * One question, shown with showModal(), which focuses its first control: a confirmation's Cancel,
 * or the text field, whose text is selected. Esc and a click on the backdrop cancel. Answers as it
 * closes, not on the close event, which can come most of a second later (Chromium).
 */
function Shown({ asked, onClosed }: { asked: Asked; onClosed: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const id = useId();
  const [text, setText] = useState(asked.kind === "text" ? asked.question.value : "");
  const settled = useRef(false);
  // Where the last press began: a text selection dragged out of the field onto the backdrop
  // doesn't cancel.
  const pressedBackdrop = useRef(false);

  useEffect(() => {
    const element = dialog.current;
    if (element === null || element.open) return;
    element.showModal();
    element.querySelector("input")?.select();
  }, []);

  function finish(yes: boolean) {
    if (settled.current) return;
    settled.current = true;
    // Closed before it unmounts, so focus goes back to where it was.
    if (dialog.current?.open) dialog.current.close();
    if (asked.kind === "confirm") asked.answer(yes);
    else asked.answer(yes ? text : null);
    onClosed();
  }

  const typed = asked.kind === "text";
  return (
    // biome-ignore lint/a11y/useKeyWithClickEvents: Escape closes a dialog; a click here is on its backdrop
    <dialog
      ref={dialog}
      className="ask"
      role={typed ? undefined : "alertdialog"}
      aria-labelledby={id}
      onCancel={(event) => {
        event.preventDefault();
        finish(false);
      }}
      onClose={() => finish(false)}
      onPointerDown={(event) => {
        pressedBackdrop.current = event.target === event.currentTarget;
      }}
      onClick={(event) => {
        if (pressedBackdrop.current && event.target === event.currentTarget) finish(false);
      }}
    >
      <form
        onSubmit={(event) => {
          event.preventDefault();
          finish(true);
        }}
      >
        {asked.kind === "text" ? (
          <>
            <h2 id={id}>{asked.question.title}</h2>
            <input
              type="text"
              aria-labelledby={id}
              value={text}
              maxLength={asked.question.maxLength}
              onChange={(event) => setText(event.target.value)}
            />
          </>
        ) : (
          <p id={id}>{asked.question.message}</p>
        )}
        <div className="ask-actions">
          <button type="button" onClick={() => finish(false)}>
            Cancel
          </button>
          <button
            type="submit"
            className={asked.kind === "confirm" && asked.question.danger ? "danger" : "primary"}
            disabled={typed && text.trim() === ""}
          >
            {asked.question.action}
          </button>
        </div>
      </form>
    </dialog>
  );
}
