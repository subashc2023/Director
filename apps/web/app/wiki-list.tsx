import { Fragment, useEffect, useState } from "react";
import { Link, useNavigate, useSearchParams } from "react-router";
import type { SnippetPart } from "./bindings/SnippetPart";
import type { WikiFound } from "./bindings/WikiFound";
import type { WikiPages } from "./bindings/WikiPages";
import { useCatalogs, usePage } from "./shell-state";
import { Loaded, useLoad } from "./load";

/** The wiki of `team` with `page` open; with no page, its graph, the wiki's first view. */
export function wikiHref(team: number, page: string | null): string {
  return page === null ? wikiGraphHref(team) : `/wiki?team=${team}&page=${encodeURIComponent(page)}`;
}

/** The graph of `team`'s wiki (`routes/wiki-graph.tsx`). */
export function wikiGraphHref(team: number): string {
  return `/wiki/graph?team=${team}`;
}

/** Which team's wiki is open, when the account has several; a pick opens that team's graph. */
export function WikiTeamSelect({ team }: { team: number }) {
  const { teams } = useCatalogs();
  const navigate = useNavigate();
  const usable = teams.status === "ready" ? teams.data : [];
  if (usable.length < 2) return null;
  return (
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
  );
}

/**
 * The wiki's team and open page from the URL (`?team=<id>&page=<path>`): without a team, the
 * account's first usable one, which is null while the teams load.
 */
export function useWikiPlace(): { team: number | null; page: string | null } {
  const [params] = useSearchParams();
  const { teams } = useCatalogs();
  const asked = params.get("team");
  const first = teams.status === "ready" ? (teams.data[0]?.id ?? null) : null;
  return { team: asked === null ? first : Number(asked), page: params.get("page") };
}

/** How long typing pauses before the sidebar searches the pages' text. */
const FIND_AFTER_MS = 250;
/** Fewest characters the sidebar searches the pages' text for. */
const FIND_FROM = 2;

/** `value`, once it has held still for `ms`. */
function useSettled(value: string, ms: number): string {
  const [settled, setSettled] = useState(value);
  useEffect(() => {
    const timer = window.setTimeout(() => setSettled(value), ms);
    return () => window.clearTimeout(timer);
  }, [value, ms]);
  return settled;
}

/**
 * The left sidebar on the wiki: a new page's path, a search, and the team's pages. The search
 * filters the list by path, and under it, In pages lists the pages whose text holds its words,
 * best first (`GET .../wiki/find`). It loads again when another page opens or a page is saved or
 * deleted here.
 */
export function WikiList() {
  const { team, page: open } = useWikiPlace();
  const { wikiChanged } = usePage();
  const [list, reloadList] = useLoad<WikiPages>(
    team === null ? null : `/teams/${team}/wiki`,
    `${open ?? ""}:${wikiChanged}`,
  );
  const [filter, setFilter] = useState("");
  const query = useSettled(filter.trim(), FIND_AFTER_MS);
  const [found] = useLoad<WikiFound>(
    team === null || query.length < FIND_FROM ? null : `/teams/${team}/wiki/find?q=${encodeURIComponent(query)}`,
    String(wikiChanged),
  );
  const [path, setPath] = useState("");
  const navigate = useNavigate();
  const byPath = filter.trim().toLowerCase();
  if (team === null) return <p className="muted">Loading…</p>;
  return (
    <nav aria-label="Pages" className="wiki-pages">
      <form
        className="row"
        onSubmit={(event) => {
          event.preventDefault();
          if (path.trim() === "") return;
          void navigate(wikiHref(team, path.trim()));
          setPath("");
        }}
      >
        <input
          aria-label="New page's path"
          placeholder="how/release"
          value={path}
          onChange={(event) => setPath(event.target.value)}
        />
        <button type="submit">New page</button>
      </form>
      <input
        type="search"
        aria-label="Search pages"
        placeholder="Search"
        value={filter}
        onChange={(event) => setFilter(event.target.value)}
      />
      <Loaded what="the pages" state={list} retry={reloadList} />
      {list.status === "ready" && (
        <ul className="nav-list">
          {list.data.pages
            .filter((page) => page.path.includes(byPath))
            .map((page) => (
              <li key={page.path}>
                <Link
                  to={wikiHref(team, page.path)}
                  className={page.path === open ? "active" : undefined}
                  aria-current={page.path === open ? "page" : undefined}
                >
                  <span className="nav-title">{page.path}</span>
                </Link>
              </li>
            ))}
        </ul>
      )}
      {query.length >= FIND_FROM && found.status === "error" && (
        <p role="alert" className="error small">
          Couldn't search: {found.message}
        </p>
      )}
      {query.length >= FIND_FROM && found.status === "ready" && (
        <section className="wiki-found" aria-label="In pages">
          <h3 className="muted small">In pages</h3>
          {found.data.hits.length === 0 && <p className="muted small">No matches.</p>}
          {found.data.close_to.length > 0 && <p className="muted small">Close to {found.data.close_to.join(", ")}</p>}
          <ul className="nav-list">
            {found.data.hits.map((hit) => (
              <li key={hit.path}>
                <Link to={wikiHref(team, hit.path)} className="wiki-hit">
                  <span className="nav-title">{hit.path}</span>
                  <Snippet parts={hit.snippet} />
                </Link>
              </li>
            ))}
          </ul>
        </section>
      )}
    </nav>
  );
}

/** A search hit's text around its match, the words that matched marked. */
function Snippet({ parts }: { parts: SnippetPart[] }) {
  return (
    <span className="wiki-snippet small">
      {parts.map((part, index) =>
        part.marked ? <mark key={index}>{part.text}</mark> : <Fragment key={index}>{part.text}</Fragment>,
      )}
    </span>
  );
}
