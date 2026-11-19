import { useState } from "react";
import { Link, useNavigate } from "react-router";
import { api, json } from "../api";
import type { WikiPage } from "../bindings/WikiPage";
import type { WikiRevisions } from "../bindings/WikiRevisions";
import { formatDateTime } from "../usage";
import { errorText, useLoad } from "../load";
import { Markdown } from "../markdown-view";
import { openLeft, usePrefs } from "../prefs";
import { useShell } from "../shell-state";
import { useWikiPlace, wikiHref } from "../wiki-list";

/**
 * The team wiki (`/api/teams/:id/wiki`), `?team=<id>` or the personal team, and `&page=<path>`:
 * one page rendered as markdown (`Markdown`, never as HTML) with an editor, and that page's
 * history, an agent's change linking to its chat. A past revision shows as written, for comparing.
 * The pages are listed in the left sidebar (`WikiList`).
 */
export const handle = { title: "Wiki" };

export default function Wiki() {
  const { teams } = useShell();
  const { leftOpen } = usePrefs();
  const navigate = useNavigate();
  const { team, page } = useWikiPlace();
  const usable = teams.status === "ready" ? teams.data : [];
  if (team === null) return <p className="muted">Loading…</p>;
  return (
    <div className="wide">
      {usable.length > 1 && (
        <label className="team-select">
          Team
          <select value={team} onChange={(event) => void navigate(wikiHref(Number(event.target.value), null))}>
            {usable.map((choice) => (
              <option key={choice.id} value={choice.id}>
                {choice.label}
              </option>
            ))}
          </select>
        </label>
      )}
      {page === null ? (
        <p className="muted">
          {leftOpen ? (
            "Pick a page, or make one."
          ) : (
            <>
              <button type="button" className="link" onClick={openLeft}>
                Show the pages
              </button>{" "}
              to pick one or make one.
            </>
          )}
        </p>
      ) : (
        <PageView key={`${team}:${page}`} team={team} path={page} />
      )}
    </div>
  );
}

/** One page: its text, an editor, and its history. A page that doesn't exist yet opens in the editor. */
function PageView({ team, path }: { team: number; path: string }) {
  const base = `/teams/${team}/wiki`;
  const query = `path=${encodeURIComponent(path)}`;
  const [page, reload] = useLoad<WikiPage>(`${base}/page?${query}`);
  const { wikiSaved } = useShell();
  const [draft, setDraft] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [history, setHistory] = useState(false);
  const navigate = useNavigate();
  const missing = page.status === "error" && page.message.startsWith("there is no page");
  if (page.status === "loading") return <p className="muted">Loading…</p>;
  if (page.status === "error" && !missing) {
    return (
      <p role="alert" className="error">
        {page.message}
      </p>
    );
  }
  const current = page.status === "ready" ? page.data : null;
  const editing = draft ?? (current === null ? "" : null);
  const save = async (text: string) => {
    setError(null);
    try {
      await api<WikiPage>(`${base}/page?${query}`, json("PUT", { text, revision: current?.revision ?? null }));
      setDraft(null);
      reload();
      wikiSaved();
    } catch (cause) {
      setError(errorText(cause));
    }
  };
  const remove = async () => {
    if (current === null || !window.confirm(`Delete ${path}? Its history stays.`)) return;
    try {
      await api(`${base}/page?${query}&revision=${current.revision}`, { method: "DELETE" });
      wikiSaved();
      void navigate(wikiHref(team, null));
    } catch (cause) {
      setError(errorText(cause));
    }
  };
  return (
    <article className="wiki-page">
      <h2>{path}</h2>
      {current !== null && (
        <p className="muted small">
          {current.read_only ? (
            "Director's manual, read only"
          ) : (
            <>
              Revision {current.revision}, {formatDateTime(current.updated_at)}
            </>
          )}
        </p>
      )}
      {error && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
      {editing === null ? (
        <>
          {current !== null && (
            <div className="wiki-text md">
              <Markdown text={current.text} />
            </div>
          )}
          {!current?.read_only && (
            <div className="row">
              <button type="button" onClick={() => setDraft(current?.text ?? "")}>
                Edit
              </button>
              <button type="button" onClick={() => setHistory(!history)} aria-expanded={history}>
                History
              </button>
              <button type="button" className="danger" onClick={() => void remove()}>
                Delete
              </button>
            </div>
          )}
        </>
      ) : (
        <form
          onSubmit={(event) => {
            event.preventDefault();
            void save(editing);
          }}
        >
          <textarea aria-label={`${path}'s text`} rows={20} value={editing} onChange={(event) => setDraft(event.target.value)} />
          <div className="row">
            <button type="submit">Save</button>
            {current !== null && (
              <button type="button" onClick={() => setDraft(null)}>
                Cancel
              </button>
            )}
          </div>
        </form>
      )}
      {history && current !== null && <History url={`${base}/revisions?${query}`} key={current.revision} />}
    </article>
  );
}

function History({ url }: { url: string }) {
  const [revisions] = useLoad<WikiRevisions>(url);
  const [shown, setShown] = useState<number | null>(null);
  if (revisions.status === "loading") return <p className="muted">Loading…</p>;
  if (revisions.status === "error") {
    return (
      <p role="alert" className="error">
        {revisions.message}
      </p>
    );
  }
  return (
    <ol className="wiki-history" aria-label="History">
      {revisions.data.revisions.map((done) => (
        <li key={done.revision}>
          <button type="button" className="link" onClick={() => setShown(shown === done.revision ? null : done.revision)}>
            Revision {done.revision}
          </button>{" "}
          {done.text === null ? "deleted by" : "by"}{" "}
          {done.agent === null ? (done.by ?? "someone gone") : <Link to={`/chat/${done.agent}`}>{done.by ?? `agent #${done.agent}`}</Link>},{" "}
          {formatDateTime(done.created_at)}
          {shown === done.revision && done.text !== null && <pre className="wiki-text">{done.text}</pre>}
        </li>
      ))}
    </ol>
  );
}
