import { Check, Copy } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { ICON_SIZE } from "./icons";

/** How long "Copied" shows after a copy. */
const COPIED_MS = 1500;

/** Copies to the clipboard and says how it went, for a moment. `copy` resolves to whether it worked. */
export function useCopy(): ["idle" | "copied" | "failed", (text: string) => Promise<boolean>] {
  const [state, setState] = useState<"idle" | "copied" | "failed">("idle");
  useEffect(() => {
    if (state === "idle") return;
    const timer = setTimeout(() => setState("idle"), COPIED_MS);
    return () => clearTimeout(timer);
  }, [state]);
  const copy = (text: string) =>
    navigator.clipboard.writeText(text).then(
      () => {
        setState("copied");
        return true;
      },
      () => {
        setState("failed");
        return false;
      },
    );
  return [state, copy];
}

export const COPY_LABEL = { idle: "Copy", copied: "Copied", failed: "Copy failed" } as const;

/** The copy icon, a check once copied, and a word when it failed. */
export function CopyFace({ state }: { state: "idle" | "copied" | "failed" }) {
  const Glyph = state === "copied" ? Check : Copy;
  return (
    <>
      <Glyph className="icon" size={ICON_SIZE.menu} aria-hidden="true" />
      {state === "failed" && <span>Failed</span>}
    </>
  );
}

/**
 * A one-time link or command to copy: shown in full (the box can be selected by hand), then a
 * Copy button whose "Copied." clears after `COPIED_MS`. `children` follow the button in its row.
 */
export function CopyField({ text, children }: { text: string; children?: ReactNode }) {
  const [state, copy] = useCopy();
  return (
    <>
      <code className="join-command">{text}</code>
      <div className="row">
        <button type="button" onClick={() => void copy(text)}>
          Copy
        </button>
        {state === "copied" && <span role="status">Copied.</span>}
        {state === "failed" && <span role="status">Couldn't copy; select it instead.</span>}
        {children}
      </div>
    </>
  );
}

export function CopyButton({ text }: { text: string }) {
  const [state, copy] = useCopy();
  return (
    <button
      type="button"
      className="icon-button"
      aria-label={COPY_LABEL[state]}
      title={COPY_LABEL[state]}
      onClick={() => copy(text)}
    >
      <CopyFace state={state} />
    </button>
  );
}
