import { Link, useNavigate } from "react-router";
import { PageEditor } from "../page-editor";
import { openLeft, usePrefs } from "../prefs";
import { useCatalogs } from "../shell-state";
import { useWikiPlace, wikiGraphHref, wikiHref } from "../wiki-list";

/**
 * The team wiki (`/api/teams/:id/wiki`), `?team=<id>` or the personal team, and `&page=<path>`:
 * one page rendered as markdown (`Markdown`, never as HTML) with an editor, and that page's
 * history, an agent's change linking to its chat. A past revision shows as written, for comparing.
 * The pages are listed in the left sidebar (`WikiList`).
 */
export const handle = { title: "Wiki" };

export default function Wiki() {
  const { teams } = useCatalogs();
  const { leftOpen } = usePrefs();
  const navigate = useNavigate();
  const { team, page } = useWikiPlace();
  const usable = teams.status === "ready" ? teams.data : [];
  if (team === null) return <p className="muted">Loading…</p>;
  return (
    <div className="wide">
      <div className="row wiki-head">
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
        <Link className="button" to={wikiGraphHref(team)}>
          Graph
        </Link>
      </div>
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

/**
 * One page under its path. A page that doesn't exist yet opens in the editor. The team's managers
 * may also delete it with its history, which frees what it held of the org's wiki limit.
 */
function PageView({ team, path }: { team: number; path: string }) {
  const navigate = useNavigate();
  const { teams } = useCatalogs();
  const manages = teams.status === "ready" && teams.data.some((usable) => usable.id === team && usable.manages);
  return (
    <article className="wiki-page">
      <h2>{path}</h2>
      <PageEditor
        team={team}
        path={path}
        remove={{ label: "Delete", confirm: `Delete ${path}? Its history stays.` }}
        purge={
          manages
            ? { label: "Delete with history", confirm: `Delete ${path} and its history? This can't be undone.` }
            : undefined
        }
        onRemoved={() => void navigate(wikiHref(team, null))}
      />
    </article>
  );
}
