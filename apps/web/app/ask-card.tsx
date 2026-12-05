import { Link } from "react-router";
import { api, json } from "./api";
import type { Decision } from "./bindings/Decision";
import type { HeldAsk } from "./bindings/HeldAsk";
import { reviewLabel, ROLE_NAMES } from "./labels";
import { useAction } from "./load";

/** An ask you hold: the call, the sentinel's review, who passed it up and why, and Allow and Deny. */
export function AskCard({ ask, decided }: { ask: HeldAsk; decided: () => void }) {
  const action = useAction();

  async function decide(allow: boolean) {
    const decision: Decision = { call_id: ask.call_id, allow };
    // A refusal is most likely an ask answered already, elsewhere: the reload shows how it stands.
    await action.run(() => api<void>(`/sessions/${ask.session}/decision`, json("POST", decision)));
    decided();
  }

  return (
    <article className="ask-card" aria-label={`Ask from ${ask.title}`}>
      <div>
        <Link to={`/chat/${ask.session}`}>{ask.title}</Link>
        {ask.role !== null && <span className="tag">{ROLE_NAMES[ask.role]}</span>}
      </div>
      <div className="ask-call">
        <code>{ask.tool}</code>
        <pre>{ask.arguments}</pre>
      </div>
      {ask.review !== null && (
        <div className="muted small">
          <p>{reviewLabel(ask.review)}</p>
          {ask.review.summary !== null && <p>{ask.review.summary}</p>}
          <p>{ask.review.reason}</p>
        </div>
      )}
      {ask.notes.length > 0 && (
        <ul className="ask-notes small">
          {ask.notes.map((note, index) => (
            <li key={index}>{note}</li>
          ))}
        </ul>
      )}
      {action.error && (
        <p role="alert" className="error">
          {action.error}
        </p>
      )}
      <div className="approve">
        <button type="button" className="primary" disabled={action.pending} onClick={() => void decide(true)}>
          Allow
        </button>
        <button type="button" disabled={action.pending} onClick={() => void decide(false)}>
          Deny
        </button>
      </div>
    </article>
  );
}
