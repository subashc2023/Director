import { useMemo, useState } from "react";
import { Link } from "react-router";
import { api, json } from "./api";
import type { WikiPage } from "./bindings/WikiPage";
import type { WikiRevisions } from "./bindings/WikiRevisions";
import { confirmDialog } from "./dialogs";
import { formatDateTime } from "./format";
import { errorText, Loaded, useLoad } from "./load";
import { Markdown, type WikiLinks } from "./markdown-view";
import { usePage } from "./shell-state";
import { wikiHref } from "./wiki-list";

/** What deleting a page is called, and what the user is asked first. */
export interface PageRemoval {
  label: string;
  confirm: string;
}

/**
 * One wiki page of `team`: its text as markdown (`Markdown`, never as HTML), its `[[path]]` links
 * opening the wiki's pages, the pages that link to it, an editor, and its history. A page that
 * doesn't exist yet opens in the editor. A save is made against the revision
 * loaded, so one made over another's change is refused, not lost. `onSaved` runs after a save,
 * `onRemoved` after `remove` deleted the page (history stays) or `purge` deleted it with its
 * history (the team's managers'); without them the page can't be deleted from here. The wiki's
 * page and the Prompt tab's notes and types use it.
 */
export function PageEditor({
  team,
  path,
  remove,
  purge,
  onSaved,
  onRemoved,
}: {
  team: number;
  path: string;
  remove?: PageRemoval;
  purge?: PageRemoval;
  onSaved?: () => void;
  onRemoved?: () => void;
}) {
  const base = `/teams/${team}/wiki`;
  const query = `path=${encodeURIComponent(path)}`;
  const [page, reload] = useLoad<WikiPage>(`${base}/page?${query}`);
  const { wikiSaved } = usePage();
  const [draft, setDraft] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [history, setHistory] = useState(false);
  const missingList = page.status === "ready" ? page.data.missing : null;
  const links = useMemo<WikiLinks>(
    () => ({ href: (to) => wikiHref(team, to), missing: new Set(missingList) }),
    [team, missingList],
  );
  const missing = page.status === "error" && page.message.startsWith("there is no page");
  if (page.status === "loading" || (page.status === "error" && !missing)) {
    return <Loaded what="the page" state={page} retry={reload} />;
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
      onSaved?.();
    } catch (cause) {
      setError(errorText(cause));
    }
  };
  const removePage = async (how: PageRemoval, withHistory: boolean) => {
    if (current === null) return;
    if (!(await confirmDialog({ message: how.confirm, action: how.label, danger: true }))) return;
    try {
      const purging = withHistory ? "&purge=true" : "";
      await api(`${base}/page?${query}&revision=${current.revision}${purging}`, { method: "DELETE" });
      wikiSaved();
      onRemoved?.();
    } catch (cause) {
      setError(errorText(cause));
    }
  };
  return (
    <>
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
              <Markdown text={current.text} wiki={links} />
            </div>
          )}
          {current !== null && current.linked_from.length > 0 && (
            <p className="muted small wiki-backlinks">
              Linked from{" "}
              {current.linked_from.map((from, index) => (
                <span key={from}>
                  {index > 0 && ", "}
                  <Link to={wikiHref(team, from)}>{from}</Link>
                </span>
              ))}
            </p>
          )}
          {!current?.read_only && (
            <div className="row">
              <button type="button" onClick={() => setDraft(current?.text ?? "")}>
                Edit
              </button>
              <button type="button" onClick={() => setHistory(!history)} aria-expanded={history}>
                History
              </button>
              {remove !== undefined && (
                <button type="button" className="danger" onClick={() => void removePage(remove, false)}>
                  {remove.label}
                </button>
              )}
              {purge !== undefined && (
                <button type="button" className="danger" onClick={() => void removePage(purge, true)}>
                  {purge.label}
                </button>
              )}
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
          <textarea
            aria-label={`${path}'s text`}
            rows={20}
            value={editing}
            onChange={(event) => setDraft(event.target.value)}
          />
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
    </>
  );
}

function History({ url }: { url: string }) {
  const [revisions, reload] = useLoad<WikiRevisions>(url);
  const [shown, setShown] = useState<number | null>(null);
  if (revisions.status !== "ready") return <Loaded what="the history" state={revisions} retry={reload} />;
  return (
    <ol className="wiki-history" aria-label="History">
      {revisions.data.revisions.map((done) => (
        <li key={done.revision}>
          <button
            type="button"
            className="link"
            onClick={() => setShown(shown === done.revision ? null : done.revision)}
          >
            Revision {done.revision}
          </button>{" "}
          {done.text === null ? "deleted by" : "by"}{" "}
          {done.agent === null ? (
            (done.by ?? "someone gone")
          ) : (
            <Link to={`/chat/${done.agent}`}>{done.by ?? `agent #${done.agent}`}</Link>
          )}
          , {formatDateTime(done.created_at)}
          {shown === done.revision && done.text !== null && <pre className="wiki-text">{done.text}</pre>}
        </li>
      ))}
    </ol>
  );
}
