import { useState } from "react";
import { api } from "./api";
import type { ModelCall } from "./bindings/ModelCall";
import type { NextRequest } from "./bindings/NextRequest";
import type { SessionContext } from "./bindings/SessionContext";
import { contextUsage, meterRows, usageLabel } from "./context-usage";
import { ESTIMATE_NOTE } from "./estimate-info";
import { compactionLabel, compactTokens, formatDateTime } from "./format";
import { errorText } from "./load";
import { formatCost } from "./money";
import { useOpenChat, useCatalogs, type ChatView } from "./shell-state";
import { HARNESS_LABELS, harnessOf } from "./harnesses";
import { Loaded } from "./load";

/** The context window the next call would use, and the session's model calls. */
export function ContextSections({ view }: { view: ChatView }) {
  const { context, reloadContext } = useOpenChat();
  if (view.session === null) {
    return (
      <>
        <h2>Context window</h2>
        <p className="muted">Starts with the first message.</p>
      </>
    );
  }
  const harness = harnessOf(view.provider);
  if (harness !== undefined) {
    return (
      <>
        <h2>Context window</h2>
        <p className="muted">{HARNESS_LABELS[harness]} manages its own.</p>
      </>
    );
  }
  if (context.status !== "ready") return <Loaded what="the context" state={context} retry={reloadContext} />;
  return (
    <>
      <Window context={context.data} running={view.running} onCompact={view.compact} />
      <Calls context={context.data} />
      <Raw sessionId={view.session.id} />
    </>
  );
}

/** The exact body of the session's next model call, on demand, and the chat as a file. */
function Raw({ sessionId }: { sessionId: number }) {
  const [request, setRequest] = useState<NextRequest | null>(null);
  const [error, setError] = useState<string | null>(null);
  async function show() {
    setError(null);
    try {
      setRequest(await api<NextRequest>(`/sessions/${sessionId}/request`));
    } catch (cause) {
      setError(errorText(cause));
    }
  }
  return (
    <>
      <h2>Next request</h2>
      <p className="compact-row">
        {request === null ? (
          <button type="button" onClick={() => void show()}>
            Show
          </button>
        ) : (
          <button type="button" onClick={() => setRequest(null)}>
            Hide
          </button>
        )}
        <a href={`/api/sessions/${sessionId}/export`} download>
          Export chat
        </a>
      </p>
      {error !== null && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
      {request !== null && (
        <pre className="raw-request" role="group" aria-label={`Body sent to ${request.provider}`}>
          {JSON.stringify(request.body, null, 2)}
        </pre>
      )}
    </>
  );
}

/** " · 62% cached": the share of `prompt` tokens read from the cache; empty when it is 0 or unknown. */
function cachedNote(cached: number | null, prompt: number | null): string {
  if (cached === null || cached === 0 || prompt === null || prompt === 0) return "";
  return ` · ${Math.round((cached / prompt) * 100)}% cached`;
}

/** Exact up to 99,999, then "123k": the calls table's columns stay narrow. */
function callTokens(count: number | null): string {
  if (count === null) return "–";
  return count < 100_000 ? count.toLocaleString("en-US") : compactTokens(count);
}

/**
 * What the next call sends, as a meter of one row per 256k tokens of the window or less
 * (`meterRows`) and a table, then where the conversation compacts and a button to do it now. A
 * row the context hasn't reached is drawn as a thin line.
 */
function Window({
  context,
  running,
  onCompact,
}: {
  context: SessionContext;
  running: boolean;
  onCompact: () => void;
}) {
  const usage = contextUsage(context);
  const rows: { key: string; label: string; tokens: number }[] = [
    { key: "system", label: "System prompt", tokens: context.system_prompt_tokens },
    { key: "tools", label: "Tool definitions", tokens: context.tool_tokens },
    { key: "messages", label: "Messages", tokens: context.message_tokens },
  ];
  return (
    <>
      <h2>Context window</h2>
      <p>
        <strong>{usageLabel(usage)} used</strong>
        <span className="muted">
          {" "}
          · {compactTokens(usage.used)} / {compactTokens(usage.length)}
          {usage.assumed && " (assumed)"}
        </span>
      </p>
      {usage.length > 0 && (
        <div
          className="meter"
          role="img"
          aria-label={`${usageLabel(usage)} of the ${compactTokens(usage.length)} token window used`}
        >
          {meterRows(usage.length, rows).map((segments, i) => (
            <div key={i} className={segments.some((s) => s.width > 0) ? "meter-row" : "meter-row empty"}>
              {segments.map(({ part, width }) => (
                <span key={part.key} className={`seg seg-${part.key}`} style={{ width: `${width}%` }} />
              ))}
            </div>
          ))}
        </div>
      )}
      <table className="rows">
        <tbody>
          {rows.map((row) => (
            <tr key={row.key}>
              <th scope="row">
                <span className={`swatch seg-${row.key}`} aria-hidden="true" />
                {row.label}
              </th>
              <td className="num">{compactTokens(row.tokens)}</td>
              <td className="num muted">{share(row.tokens, usage.length)}</td>
            </tr>
          ))}
          <tr>
            <th scope="row">
              <span className="swatch" aria-hidden="true" />
              Free space
            </th>
            <td className="num">{compactTokens(usage.free)}</td>
            <td className="num muted">{share(usage.free, usage.length)}</td>
          </tr>
        </tbody>
      </table>
      <p className="compact-row">
        <span className="muted">{compactionLabel(context.warn_at_tokens, context.compact_at_tokens)}</span>
        <button type="button" disabled={running} onClick={onCompact}>
          Compact now
        </button>
      </p>
    </>
  );
}

function share(tokens: number, length: number | null): string {
  if (length === null || length === 0) return "";
  const percent = (tokens / length) * 100;
  return percent > 0 && percent < 0.1 ? "<0.1%" : `${percent.toFixed(1)}%`;
}

/** The session's totals, then every model call, newest first. */
function Calls({ context }: { context: SessionContext }) {
  const { calls, spend } = context;
  const { providers } = useCatalogs();
  const estimates = providers.status === "ready" ? providers.data.filter((p) => p.pricing === "estimated") : [];
  const isEstimated = (call: ModelCall) => call.cost !== null && estimates.some((p) => p.id === call.provider);
  if (spend.model_calls === 0) return null;
  const someEstimated = calls.some(isEstimated);
  const unpriced =
    spend.unpriced_calls === 0
      ? undefined
      : `${spend.unpriced_calls} ${spend.unpriced_calls === 1 ? "call" : "calls"} reported no cost`;
  return (
    <>
      <h2>Calls</h2>
      <table className="rows calls">
        <thead>
          <tr>
            <th scope="col">
              <span className="visually-hidden">Step</span>
            </th>
            <th scope="col" className="num">
              In
            </th>
            <th scope="col" className="num">
              Out
            </th>
            <th scope="col" className="num">
              Cost
            </th>
          </tr>
        </thead>
        <tbody>
          <tr className="total">
            <th scope="row">
              Total ({spend.model_calls} {spend.model_calls === 1 ? "call" : "calls"})
              {/* Calls that didn't report their cache count as 0 here, so 0 means unknown. */}
              <span className="muted">{cachedNote(spend.cached_tokens, spend.prompt_tokens)}</span>
            </th>
            <td className="num">{callTokens(spend.prompt_tokens)}</td>
            <td className="num">{callTokens(spend.completion_tokens)}</td>
            <td className="num" title={unpriced ?? (someEstimated ? ESTIMATE_NOTE : undefined)}>
              {unpriced !== undefined ? "≥" : someEstimated ? "≈" : ""}
              {formatCost(spend.total)}
            </td>
          </tr>
          {calls.map((call) => (
            <CallRow key={call.id} call={call} estimated={isEstimated(call)} />
          ))}
        </tbody>
      </table>
      {calls.length < spend.model_calls && (
        <p className="muted small">
          Latest {calls.length} of {spend.model_calls}.
        </p>
      )}
    </>
  );
}

function CallRow({ call, estimated }: { call: ModelCall; estimated: boolean }) {
  return (
    <tr title={`${call.provider} · ${call.model} · ${formatDateTime(call.created_at)}`}>
      <th scope="row">
        {call.summary ? "Summary" : call.tools.length === 0 ? "Reply" : call.tools.join(", ")}
        <span className="muted">{cachedNote(call.cached_tokens, call.prompt_tokens)}</span>
      </th>
      <td className="num">{callTokens(call.prompt_tokens)}</td>
      <td className="num">{callTokens(call.completion_tokens)}</td>
      <td className="num" title={call.cost === null ? "Cost not reported" : estimated ? ESTIMATE_NOTE : undefined}>
        {call.cost === null ? "–" : `${estimated ? "≈" : ""}${formatCost(call.cost)}`}
      </td>
    </tr>
  );
}
