import { ChevronDown, CornerDownRight, Shield } from "lucide-react";
import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { Link } from "react-router";
import type { ChatEntry } from "./bindings/ChatEntry";
import type { ContextSnapshot } from "./bindings/ContextSnapshot";
import type { ToolReview } from "./bindings/ToolReview";
import { CopyButton } from "./copy";
import { compactTokens, formatDuration } from "./format";
import { reviewLabel } from "./labels";
import { Markdown } from "./markdown-view";
import { useHold, type UserEntry } from "./message-actions";
import { ICON_SIZE, toolIcon } from "./icons";
import { useCatalogs } from "./shell-state";
import { argPairs, valueText } from "./tool-args";

export type ToolResult = Extract<ChatEntry, { kind: "tool_result" }>;

/** The model call in flight, as far as it has streamed in (from the events stream). */
export interface LiveCall {
  call: number;
  thinking: string;
  text: string;
  /** The reply's entry once stored: the live copy shows until the entries include it. */
  entry: number | null;
  /** The turn waits for a free slot (its team's or the server's) before its first call. */
  waiting: boolean;
}

/** The tool call a stopped turn waits on, and how to answer it. */
export interface Approval {
  callId: string;
  /** The sentinel's review, when that is what left the call to the user. */
  review: ToolReview | null;
  deciding: boolean;
  decide: (allow: boolean) => void;
}

/** Run anyway on a call the sentinel's reviewer denied, and why it can't right now (null: it can). */
export interface Rerun {
  blocked: string | null;
  run: (callId: string) => void;
}

/**
 * A reply as it streams in, until it is stored. Its thinking is the newest, so it is open. Busy,
 * so a screen reader waits for the whole.
 */
export function LiveReply({ live }: { live: LiveCall }) {
  return (
    <div className="msg assistant streaming" aria-busy="true">
      {live.thinking !== "" && (
        <details className="thinking" open>
          <summary className="muted">
            <span className="glow">Thinking</span>
          </summary>
          <div className="muted">{live.thinking}</div>
        </details>
      )}
      {live.text !== "" && (
        <div className="text md">
          <Markdown text={live.text} />
        </div>
      )}
    </div>
  );
}

/**
 * A transcript entry other than a user message. `thinkingOpen`: a reply's thinking shows open (it
 * is the newest); otherwise folded, until opened by hand. `onHold`: what holding a reply's text or
 * thinking on a touch screen does (opens its turn's sheet); tool rows keep the browser's own.
 */
export function EntryView({
  entry,
  results,
  called,
  thinkingOpen,
  running,
  approval,
  rerun,
  onHold,
}: {
  entry: Exclude<ChatEntry, UserEntry>;
  results: Map<string, ToolResult>;
  called: Set<string>;
  thinkingOpen: boolean;
  running: boolean;
  approval: Approval | null;
  rerun: Rerun | null;
  onHold: (() => void) | null;
}) {
  const hold = useHold(onHold);
  switch (entry.kind) {
    case "notice":
      return (
        <div className="notice" role="status">
          {entry.text}
        </div>
      );
    case "tool_result":
      // Normally shown inside its call; this is a result whose call isn't in the page.
      return called.has(entry.tool_call_id) ? null : (
        <ToolRow
          name={entry.tool_name}
          args={null}
          result={entry}
          running={false}
          approval={null}
          rerun={null}
          callId={null}
        />
      );
    case "assistant":
      return (
        <div className="msg assistant">
          {entry.thinking !== null && (
            <details className="thinking" open={thinkingOpen}>
              <summary className="muted">
                <span className="glow">Thinking</span>
              </summary>
              <div className="muted" {...hold}>
                {entry.thinking}
              </div>
            </details>
          )}
          {entry.text !== null && (
            <div className="text md" {...hold}>
              <Markdown text={entry.text} />
            </div>
          )}
          {entry.text === null && entry.tool_calls.length === 0 && entry.thinking === null && (
            <div className="muted">(no reply)</div>
          )}
          {entry.tool_calls.map((call) =>
            // A message to the user reads as the Director's own, unless it waits for approval.
            call.name === "user_tell" && approval?.callId !== call.id ? (
              <TellMessage key={call.id} args={call.arguments} />
            ) : (
              <ToolRow
                key={call.id}
                callId={call.id}
                name={call.name}
                args={call.arguments}
                result={results.get(call.id) ?? null}
                running={running}
                approval={approval}
                rerun={rerun}
              />
            ),
          )}
        </div>
      );
    case "system":
      return (
        <ContextRow
          title="System prompt"
          detail={
            entry.snapshot.reloaded.length > 0
              ? `Reloaded: ${entry.snapshot.reloaded.join(", ")}`
              : snapshotDetail(entry.snapshot)
          }
          text={entry.text}
        >
          {entry.snapshot.problems.map((problem) => (
            <div key={problem} className="problem">
              {problem}
            </div>
          ))}
        </ContextRow>
      );
    case "context":
      return <ContextRow title="Context changed" detail={null} text={entry.text} />;
    case "compaction":
      return (
        <ContextRow
          title="Earlier messages summarized"
          detail={`from ~${compactTokens(entry.tokens_before)} tokens`}
          text={entry.summary}
        />
      );
    default: {
      // Every kind is handled above: a new one fails to compile here.
      const unhandled: never = entry;
      return unhandled;
    }
  }
}

/** What a `user_tell` call told the user, from its arguments: its `text`, or the arguments as they are. */
export function tellText(args: string): string {
  try {
    const parsed: unknown = JSON.parse(args);
    if (typeof parsed === "object" && parsed !== null && "text" in parsed && typeof parsed.text === "string") {
      return parsed.text;
    }
  } catch {
    // Cut short or not JSON: shown as written.
  }
  return args;
}

/** A message the Director sent the user with `user_tell`, shown as its own words. */
export function TellMessage({ args }: { args: string }) {
  return (
    <div className="text md told">
      <Markdown text={tellText(args)} />
    </div>
  );
}

/** What the model was told besides the conversation: folded to one line until opened. */
function ContextRow({
  title,
  detail,
  text,
  children,
}: {
  title: string;
  detail: string | null;
  text: string;
  children?: ReactNode;
}) {
  return (
    <details className="context-entry">
      <summary className="muted">
        {title}
        {detail !== null && <span className="small"> · {detail}</span>}
      </summary>
      {children}
      <div className="context-text">{text}</div>
    </details>
  );
}

/** A system prompt's context in a few words: where, how many folders, files, skills and notes. */
function snapshotDetail(snapshot: ContextSnapshot): string {
  const count = (n: number, one: string) => `${n} ${one}${n === 1 ? "" : "s"}`;
  const parts = [snapshot.computer];
  if (snapshot.folders.length > 0) parts.push(count(snapshot.folders.length, "folder"));
  if (snapshot.instructions.length > 0) {
    parts.push(snapshot.instructions.map((file) => file.path.split(/[\\/]/).pop()).join(", "));
  }
  if (snapshot.skills.length > 0) parts.push(count(snapshot.skills.length, "skill"));
  if (snapshot.notes.length > 0) parts.push(count(snapshot.notes.length, "note"));
  return parts.join(" · ");
}

function ToolRow({
  callId,
  name,
  args,
  result,
  running,
  approval,
  rerun,
}: {
  callId: string | null;
  name: string;
  args: string | null;
  result: ToolResult | null;
  running: boolean;
  approval: Approval | null;
  /** Null for a result whose call isn't in the page. */
  rerun: Rerun | null;
}) {
  const { tools } = useCatalogs();
  const Icon = toolIcon(name, tools.status === "ready" ? tools.data : []);
  const asking = result === null && approval !== null && approval.callId === callId;
  const review = result?.review ?? (asking ? approval.review : null);
  const [open, setOpen] = useState(false);
  const [clipped, setClipped] = useState(false);
  const argsLine = useRef<HTMLSpanElement>(null);
  const resultLine = useRef<HTMLDivElement>(null);
  // A call waiting for approval shows its arguments whole: the user sees what they allow.
  const whole = open || asking;
  const pairs = args === null ? null : argPairs(args);
  const output = result?.output ?? null;
  const ranFor = result?.duration_ms ?? null;
  // One line drops line breaks, so text that has them can always be opened.
  const multiline =
    (output?.includes("\n") ?? false) ||
    (pairs === null
      ? (args?.includes("\n") ?? false)
      : pairs.some(([, value]) => typeof value === "string" && value.includes("\n")));

  // Whether either line is cut short, measured while they are one line each (open, they wrap).
  useLayoutEffect(() => {
    if (whole) return;
    const lines = [argsLine.current, resultLine.current].filter((line) => line !== null);
    const measure = () => setClipped(lines.some((line) => line.scrollWidth > line.clientWidth));
    measure();
    const observer = new ResizeObserver(measure);
    for (const line of lines) observer.observe(line);
    return () => observer.disconnect();
  }, [whole, args, output]);

  let status: string;
  if (result !== null) status = result.is_error ? "error" : "ok";
  else if (asking) status = "needs your approval";
  // A later call of the same reply waits for the one being asked about.
  else if (approval !== null) status = "waiting";
  else status = running ? "running…" : "no result";
  const tone = result === null ? "" : result.is_error ? " error" : " ok";
  // A running call is `info` and a failed one red; one that worked is plain or green (the toolStyle preference).
  const outcome =
    result !== null
      ? result.is_error
        ? " failed"
        : " ok"
      : asking
        ? " asking"
        : approval === null && running
          ? " running"
          : "";
  return (
    <div className={`call${outcome}${whole ? " whole" : ""}`}>
      <div className="call-line">
        <Icon className="icon" size={ICON_SIZE.menu} aria-hidden="true" />
        <code className="call-name">{name}</code>
        <span ref={argsLine} className="call-args">
          {pairs === null
            ? args
            : pairs.map(([key, value], index) => (
                <span key={key} className="arg">
                  {!whole && index > 0 && ", "}
                  {/* One argument needs no name: "history_search plum". */}
                  {pairs.length > 1 && <span className="muted">{key}: </span>}
                  {valueText(value, whole)}
                </span>
              ))}
        </span>
        <span className={`call-status${tone}`}>{status}</span>
        {(clipped || multiline) && !asking && (
          <button
            type="button"
            className="icon-btn call-toggle"
            aria-expanded={open}
            aria-label={open ? "Show less" : "Show all"}
            title={open ? "Show less" : "Show all"}
            onClick={() => setOpen(!open)}
          >
            <ChevronDown className="icon" size={ICON_SIZE.menu} aria-hidden="true" />
          </button>
        )}
      </div>
      {output !== null && (
        <div className="call-line call-reply">
          <CornerDownRight className="icon" size={ICON_SIZE.menu} aria-hidden="true" />
          <div ref={resultLine} className="call-result">
            {whole ? prettyJson(output) : output}
          </div>
          {/* Calls from before the tools were renamed keep the old name. */}
          {(name === "agents_delegate" || name === "delegate") && <AgentLink output={output} />}
          {/* Outside the part cut to fit, so it always shows. None when the tool didn't run. */}
          {ranFor !== null && (
            <span className="call-time" title="How long the tool ran">
              {formatDuration(ranFor)}
            </span>
          )}
        </div>
      )}
      {review !== null && (
        <ReviewLine
          review={review}
          asking={asking}
          rerun={rerun !== null && callId !== null ? { blocked: rerun.blocked, run: () => rerun.run(callId) } : null}
        />
      )}
      {asking && (
        <div className="approve">
          <button type="button" className="primary" disabled={approval.deciding} onClick={() => approval.decide(true)}>
            Allow
          </button>
          <button type="button" disabled={approval.deciding} onClick={() => approval.decide(false)}>
            Deny
          </button>
        </div>
      )}
    </div>
  );
}

/**
 * A link to the agent a `delegate` call hired or briefed, which its result names first ("Hired
 * worker #12 (…)…", "Briefed manager #3 (…)…"); nothing for a refusal.
 */
function AgentLink({ output }: { output: string }) {
  const id = /^(?:Hired|Briefed) \w+ #(\d+) /.exec(output)?.[1];
  if (id === undefined) return null;
  return (
    <Link to={`/chat/${id}`} className="call-link">
      Open
    </Link>
  );
}

/**
 * A brief or a report: a message another agent wrote (`from`). Its first line names the sender,
 * and links to its chat; the rest is what it says. No Edit or Retry: it isn't the user's. A wake
 * (`timers`) is the chat's own message, `from` null: its heading links nowhere.
 */
export function AgentMessage({ entry, from }: { entry: UserEntry; from: number | null }) {
  // "Brief from director #1 (…):\n\n…", "Report from worker #12 (…):\n\n…",
  // "Worker #12 (…) stopped without a final answer: …" (`agents::report`), or
  // "Timer set at 13:55 UTC:\n\n…" (`timers::fire_due`).
  const parts =
    /^([^\n]*?):\n\n([\s\S]*)$/.exec(entry.text) ?? /^(.* stopped without a final answer): ([\s\S]*)$/.exec(entry.text);
  const [heading, body] = parts === null ? [entry.text, ""] : [parts[1] ?? "", parts[2] ?? ""];
  return (
    <div className="user-message">
      <div className="msg agent">
        {from === null ? (
          <span className="agent-from">{heading}</span>
        ) : (
          <Link to={`/chat/${from}`} className="agent-from">
            {heading}
          </Link>
        )}
        {body !== "" && (
          <div className="agent-body md">
            <Markdown text={body} />
          </div>
        )}
      </div>
      <div className="msg-actions">
        <CopyButton text={entry.text} />
      </div>
    </div>
  );
}

/**
 * The sentinel's review on a tool row: its verdict in a few words and, while the call is `asking`
 * the user or unless it allowed the call or a rule decided (the result says why), what the call
 * would do and why. A call that is asking after a review allowed it has a protected path. A
 * reviewer's denial offers Run anyway, once; `rerun` is null where it can't be offered.
 */
function ReviewLine({
  review,
  asking,
  rerun,
}: {
  review: ToolReview;
  asking: boolean;
  rerun: { blocked: string | null; run: () => void } | null;
}) {
  const why = asking || (review.verdict !== "allow" && review.stage !== "rule");
  const offer = review.stage === "review" && review.verdict === "deny";
  return (
    <div className="call-review">
      <div className="call-line">
        <Shield className="icon" size={ICON_SIZE.menu} aria-hidden="true" />
        <span className="call-review-label" title={why ? undefined : review.reason}>
          {reviewLabel(review)}
        </span>
      </div>
      {why && (
        <div className="call-review-why">
          {review.summary !== null && <p>{review.summary}</p>}
          <p className="muted">{review.reason}</p>
          {asking && review.verdict === "allow" && (
            <p className="muted">You're asked anyway: its path usually holds secrets or runs code.</p>
          )}
        </div>
      )}
      {offer &&
        rerun !== null &&
        (review.run_anyway ? (
          <p className="call-review-why muted">You chose Run anyway.</p>
        ) : (
          <div className="approve">
            <button
              type="button"
              disabled={rerun.blocked !== null}
              title={rerun.blocked ?? "The model makes this call again, and it runs once"}
              onClick={rerun.run}
            >
              Run anyway
            </button>
          </div>
        ))}
    </div>
  );
}

/** Indents `text` if it is JSON; a tool's output may not be (an error, or cut short), so otherwise as is. */
function prettyJson(text: string): string {
  try {
    return JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    return text;
  }
}
