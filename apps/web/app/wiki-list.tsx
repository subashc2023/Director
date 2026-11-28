import { useState } from "react";
import { Link, useNavigate, useSearchParams } from "react-router";
import type { WikiPages } from "./bindings/WikiPages";
import { useCatalogs, usePage } from "./shell-state";
import { Loaded, useLoad } from "./load";

/** The wiki of `team`, with `page` open (`null`: none). */
export function wikiHref(team: number, page: string | null): string {
  return `/wiki?team=${team}${page === null ? "" : `&page=${encodeURIComponent(page)}`}`;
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

/**
 * The left sidebar on the wiki: the team's pages, a filter, and a new page's path. It loads
 * again when another page opens or a page is saved or deleted here.
 */
export function WikiList() {
  const { team, page: open } = useWikiPlace();
  const { wikiChanged } = usePage();
  const [list, reloadList] = useLoad<WikiPages>(
    team === null ? null : `/teams/${team}/wiki`,
    `${open ?? ""}:${wikiChanged}`,
  );
  const [filter, setFilter] = useState("");
  const [path, setPath] = useState("");
  const navigate = useNavigate();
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
        aria-label="Filter pages"
        placeholder="Filter"
        value={filter}
        onChange={(event) => setFilter(event.target.value)}
      />
      <Loaded what="the pages" state={list} retry={reloadList} />
      {list.status === "ready" && (
        <ul className="nav-list">
          {list.data.pages
            .filter((page) => page.path.includes(filter))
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
    </nav>
  );
}
