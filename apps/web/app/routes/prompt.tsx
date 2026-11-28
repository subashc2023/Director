import { useState } from "react";
import { Link, useNavigate } from "react-router";
import { api, json } from "../api";
import type { Machine } from "../bindings/Machine";
import type { MachineList } from "../bindings/MachineList";
import type { MachineUpdate } from "../bindings/MachineUpdate";
import type { PromptPiece } from "../bindings/PromptPiece";
import type { PromptView } from "../bindings/PromptView";
import type { WikiPage } from "../bindings/WikiPage";
import type { WikiWrite } from "../bindings/WikiWrite";
import { Loaded, useAction, useLoad } from "../load";
import { PageEditor } from "../page-editor";
import { usePromptPlace } from "../prompt-list";
import { promptHref, sizeLine, sizeOf, writer } from "../prompt-view";
import { useCatalogs } from "../shell-state";

/** Longest About line (`MAX_ABOUT_CHARS` in the daemon). */
const MAX_ABOUT_CHARS = 500;

/**
 * What every agent of a kind is told (`GET /api/prompt`), in four parts: Director's, read-only;
 * yours, edited here (the notes as wiki pages, a type's text, each machine's About line); what each
 * project's folders fill in; and what each chat fills in. The kinds are listed in the left sidebar
 * (`PromptList`).
 */
export const handle = { title: "Prompt" };

export default function Prompt() {
  const { teams } = useCatalogs();
  const { kind, team } = usePromptPlace();
  const navigate = useNavigate();
  const usable = teams.status === "ready" ? teams.data : [];
  if (team === null) return <p className="muted">Loading…</p>;
  return (
    <div className="wide prompt-page">
      {usable.length > 1 && (
        <label className="team-select">
          Team
          <select value={team} onChange={(event) => void navigate(promptHref(kind, Number(event.target.value)))}>
            {usable.map((choice) => (
              <option key={choice.id} value={choice.id}>
                {choice.label}
              </option>
            ))}
          </select>
        </label>
      )}
      <PromptPage key={`${team}:${kind}`} kind={kind} team={team} />
    </div>
  );
}

function PromptPage({ kind, team }: { kind: string; team: number }) {
  const [view, reload] = useLoad<PromptView>(`/prompt?kind=${encodeURIComponent(kind)}&team=${team}`);
  if (view.status !== "ready") {
    return (
      <>
        <Loaded what="the prompt" state={view} retry={reload} />
        {view.status === "error" && <Link to={promptHref("director", team)}>Director</Link>}
      </>
    );
  }
  const { fixed, yours, project, chat } = view.data;
  const typeText = view.data.fixed.pieces.find((piece) => piece.page?.startsWith("agents/"));
  return (
    <>
      <h2>{kind === "director" ? "Director" : kind}</h2>

      <section aria-labelledby="prompt-fixed">
        <h3 id="prompt-fixed">Director's</h3>
        <details className="prompt-fold">
          <summary>
            {fixed.pieces.map((piece) => piece.label).join(", ")}{" "}
            <span className="muted small">· {fixed.chars.toLocaleString("en-US")} characters</span>
          </summary>
          <pre className="wiki-text">{fixed.text}</pre>
        </details>
        {typeText !== undefined && (
          <TypeCard team={view.data.team} piece={typeText} file={view.data.type_file} reload={reload} />
        )}
      </section>

      <section aria-labelledby="prompt-yours">
        <h3 id="prompt-yours">Yours</h3>
        {yours.pieces.map((piece) =>
          piece.source === "machines" ? (
            <MachinesCard key={piece.label} piece={piece} reload={reload} />
          ) : (
            <NoteCard key={piece.label} team={view.data.notes_team} piece={piece} reload={reload} />
          ),
        )}
      </section>

      {project.pieces.length > 0 && (
        <section aria-labelledby="prompt-project">
          <h3 id="prompt-project">Each project's</h3>
          <FilledIn pieces={project.pieces} />
        </section>
      )}

      <section aria-labelledby="prompt-chat">
        <h3 id="prompt-chat">Each chat's</h3>
        <FilledIn pieces={chat.pieces} />
        <p className="muted small">A chat's Context tab shows its exact prompt.</p>
      </section>

      <p className="prompt-sizes muted">{sizeLine(view.data)}</p>
    </>
  );
}

/** What each project or chat fills in, by name, with any cap. */
function FilledIn({ pieces }: { pieces: PromptPiece[] }) {
  return (
    <ul className="prompt-chat">
      {pieces.map((piece) => (
        <li key={piece.label}>
          {piece.label}
          {piece.cap !== null && (
            <span className="muted small"> · up to {piece.cap.toLocaleString("en-US")} characters</span>
          )}
        </li>
      ))}
    </ul>
  );
}

/**
 * A type's text: a team page (`agents/<name>`), edited here and reset by deleting it, which brings
 * back a built-in type of its name; or the built-in text, read-only, which Customize copies whole
 * (`file`, its frontmatter's tools and model included) to the team page that then overrides it.
 */
function TypeCard({
  team,
  piece,
  file,
  reload,
}: {
  team: number;
  piece: PromptPiece;
  file: string | null;
  reload: () => void;
}) {
  const customize = useAction(reload);
  return (
    <div className="prompt-card">
      <h4>
        Type text <span className="tag">{piece.source === "type_page" ? "Team page" : "Built in"}</span>
      </h4>
      {piece.source === "type_page" && piece.page !== null ? (
        <PageEditor
          team={team}
          path={piece.page}
          remove={{
            label: "Reset",
            confirm: `Reset ${piece.label}? Its page goes; a built-in text comes back. History stays.`,
          }}
          onSaved={reload}
          onRemoved={reload}
        />
      ) : (
        <>
          <pre className="wiki-text">{piece.text}</pre>
          {file !== null && piece.page !== null && (
            <button
              type="button"
              disabled={customize.pending}
              onClick={() => {
                const write: WikiWrite = { text: file, revision: null };
                const path = encodeURIComponent(piece.page ?? "");
                void customize.run(() => api<WikiPage>(`/teams/${team}/wiki/page?path=${path}`, json("PUT", write)));
              }}
            >
              Customize
            </button>
          )}
          {customize.error && (
            <p role="alert" className="error">
              {customize.error}
            </p>
          )}
        </>
      )}
    </div>
  );
}

/** A note: who writes it, its size against its cap, and its page in the editor when opened. */
function NoteCard({ team, piece, reload }: { team: number; piece: PromptPiece; reload: () => void }) {
  const [open, setOpen] = useState(false);
  const cut = piece.cap !== null && piece.chars > piece.cap;
  return (
    <div className="prompt-card">
      <h4>
        {piece.label} <span className="tag">{writer(piece)}</span>
        <span className={cut ? "error small" : "muted small"}> {sizeOf(piece)}</span>
      </h4>
      {piece.page !== null && (
        <>
          <button
            type="button"
            aria-expanded={open}
            aria-label={`${open ? "Close" : "Open"} ${piece.label}`}
            onClick={() => setOpen(!open)}
          >
            {open ? "Close" : "Open"}
          </button>
          {open && <PageEditor team={team} path={piece.page} onSaved={reload} />}
        </>
      )}
    </div>
  );
}

/** The machines as told, and an About line for each, saved on its own. */
function MachinesCard({ piece, reload }: { piece: PromptPiece; reload: () => void }) {
  const [tick, setTick] = useState(0);
  const [machines, retry] = useLoad<MachineList>("/machines", String(tick));
  const saved = () => {
    setTick((n) => n + 1);
    reload();
  };
  return (
    <div className="prompt-card">
      <h4>
        {piece.label} <span className="tag">{writer(piece)}</span>
        <span className="muted small"> {sizeOf(piece)}</span>
      </h4>
      <Loaded what="the machines" state={machines} retry={retry} />
      {machines.status === "ready" &&
        (machines.data.machines.length === 0 ? (
          <p className="muted">No machines.</p>
        ) : (
          <ul className="about-list">
            {machines.data.machines.map((machine) => (
              <AboutRow key={`${machine.id}:${machine.about}`} machine={machine} saved={saved} />
            ))}
          </ul>
        ))}
      {piece.text !== null && piece.text !== "" && (
        <details className="prompt-fold">
          <summary>As told</summary>
          <pre className="wiki-text">{piece.text}</pre>
        </details>
      )}
    </div>
  );
}

function AboutRow({ machine, saved }: { machine: Machine; saved: () => void }) {
  const [typed, setTyped] = useState<string | null>(null);
  const action = useAction(saved);
  const value = typed ?? machine.about;
  const changed = typed !== null && typed.trim() !== machine.about;
  return (
    <li>
      <form
        className="row"
        onSubmit={(event) => {
          event.preventDefault();
          if (!changed) return;
          const update: MachineUpdate = { about: value };
          void action.run(() => api<Machine>(`/machines/${machine.id}`, json("PATCH", update)));
        }}
      >
        <label>
          <span className="small">{machine.name}</span>
          <input
            aria-label={`About ${machine.name}`}
            placeholder="What it is for"
            maxLength={MAX_ABOUT_CHARS}
            value={value}
            onChange={(event) => setTyped(event.target.value)}
          />
        </label>
        {changed && (
          <button type="submit" disabled={action.pending}>
            Save
          </button>
        )}
      </form>
      {action.error && (
        <p role="alert" className="error">
          {action.error}
        </p>
      )}
    </li>
  );
}
