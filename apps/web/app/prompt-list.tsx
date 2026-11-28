import { Link, useSearchParams } from "react-router";
import type { PromptView } from "./bindings/PromptView";
import { Loaded, useLoad } from "./load";
import { promptHref } from "./prompt-view";
import { useCatalogs, usePage } from "./shell-state";

/**
 * The Prompt tab's place from the URL (`?kind=<director|type>&team=<id>`): the kind defaults to
 * the Director, the team to the account's first usable one, which is null while the teams load.
 */
export function usePromptPlace(): { kind: string; team: number | null } {
  const [params] = useSearchParams();
  const { teams } = useCatalogs();
  const asked = params.get("team");
  const first = teams.status === "ready" ? (teams.data[0]?.id ?? null) : null;
  return { kind: params.get("kind") ?? "director", team: asked === null ? first : Number(asked) };
}

/** The left sidebar on the Prompt tab: the Director, then the agent types the team can hire. */
export function PromptList() {
  const { kind, team } = usePromptPlace();
  const { wikiChanged } = usePage();
  // Any kind's answer lists the team's types; the Director's always exists.
  const [view, reload] = useLoad<PromptView>(
    team === null ? null : `/prompt?kind=director&team=${team}`,
    String(wikiChanged),
  );
  if (team === null) return <p className="muted">Loading…</p>;
  const link = (name: string, label: string, hint?: string) => (
    <li key={name}>
      <Link
        to={promptHref(name, team)}
        className={name === kind ? "active" : undefined}
        aria-current={name === kind ? "page" : undefined}
        title={hint}
      >
        <span className="nav-title">{label}</span>
      </Link>
    </li>
  );
  return (
    <nav aria-label="Agents">
      <Loaded what="the types" state={view} retry={reload} />
      <ul className="nav-list">
        {link("director", "Director")}
        {view.status === "ready" && view.data.types.map((type) => link(type.name, type.name, type.description))}
      </ul>
    </nav>
  );
}
