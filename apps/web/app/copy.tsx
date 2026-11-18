import { useEffect, useState } from "react";
import { Icon } from "./icon";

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
  return (
    <>
      <Icon name={state === "copied" ? "check" : "copy"} />
      {state === "failed" && <span>Failed</span>}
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
