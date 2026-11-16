import { useState } from "react";
import { Link, useNavigate } from "react-router";
import { api, json } from "../api";
import type { WikiPage } from "../bindings/WikiPage";
import type { WikiPages } from "../bindings/WikiPages";
import type { WikiRevisions } from "../bindings/WikiRevisions";
import { formatDateTime } from "../usage";
import { errorText } from "../load";
import { useLoad, useShell } from "../shell-state";
import type { Route } from "./+types/wiki";

/**
 * The team wiki (`/api/teams/:id/wiki`), `?team=<id>` or the personal team, and `&page=<path>`:
 * its pages, one as plain text with an editor, and that page's history, an agent's change
 * linking to its chat. Markdown isn't rendered: model text is shown as plain text on purpose.
 */
export const handle = { title: "Wiki" };

export function clientLoader({ request }: Route.ClientLoaderArgs) {
  const params = new URL(request.url).searchParams;
  const team = params.get("team");
  return { team: team === null ? null : Number(team), page: params.get("page") };
}

export default function Wiki({ loaderData }: Route.ComponentProps) {
  const { teams } = useShell();
  const navigate = useNavigate();
  const usable = teams.status === "ready" ? teams.data : [];
  const team = loaderData.team ?? usable[0]?.id ?? null;
  const at = (page: string | null, chosen = team) =>
    `/wiki?team=${chosen}${page === null ? "" : `&page=${encodeURIComponent(page)}`}`;
  if (team === null) return <p className="muted">Loading…</p>;
  return (
    <div className="wide">
      {usable.length > 1 && (
        <label className="team-select">
          Team
          <select value={team} onChange={(event) => void navigate(at(null, Number(event.target.value)))}>
            {usable.map((choice) => (
              <option key={choice.id} value={choice.id}>
                {choice.label}
              </option>
            ))}
          </select>
        </label>
      )}
      <div className="wiki">
        <PageList team={team} open={loaderData.page} at={at} />
        {loaderData.page === null ? (
          <p className="muted">Pick a page, or make one.</p>
        ) : (
          <PageView key={`${team}:${loaderData.page}`} team={team} path={loaderData.page} at={at} />
        )}
      </div>
    </div>
  );
}

function PageList({ team, open, at }: { team: number; open: string | null; at: (page: string | null) => string }) {
  const [list] = useLoad<WikiPages>(`/teams/${team}/wiki`, open ?? "");
  const [filter, setFilter] = useState("");
  const navigate = useNavigate();
  const [path, setPath] = useState("");
  return (
    <nav aria-label="Pages" className="wiki-pages">
      <input type="search" placeholder="Filter" value={filter} onChange={(event) => setFilter(event.target.value)} />
      {list.status === "loading" && <p className="muted">Loading…</p>}
      {list.status === "error" && (
        <p role="alert" className="error">
          {list.message}
        </p>
      )}
      {list.status === "ready" && (
        <ul>
          {list.data.pages
            .filter((page) => page.path.includes(filter))
            .map((page) => (
              <li key={page.path}>
                <Link to={at(page.path)} aria-current={page.path === open ? "page" : undefined}>
                  {page.path}
                </Link>
              </li>
            ))}
        </ul>
      )}
      <form
        className="row"
        onSubmit={(event) => {
          event.preventDefault();
          if (path.trim() !== "") void navigate(at(path.trim()));
        }}
      >
        <input aria-label="New page's path" placeholder="how/release" value={path} onChange={(event) => setPath(event.target.value)} />
        <button type="submit">New page</button>
      </form>
    </nav>
  );
}

/** One page: its text, an editor, and its history. A page that doesn't exist yet opens in the editor. */
function PageView({ team, path, at }: { team: number; path: string; at: (page: string | null) => string }) {
  const base = `/teams/${team}/wiki`;
  const query = `path=${encodeURIComponent(path)}`;
  const [page, reload] = useLoad<WikiPage>(`${base}/page?${query}`);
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
    } catch (cause) {
      setError(errorText(cause));
    }
  };
  const remove = async () => {
    if (current === null || !window.confirm(`Delete ${path}? Its history stays.`)) return;
    try {
      await api(`${base}/page?${query}&revision=${current.revision}`, { method: "DELETE" });
      void navigate(at(null));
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
          <pre className="wiki-text">{current?.text}</pre>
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
