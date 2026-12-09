import { useState } from "react";
import { Link, useLocation, useNavigate } from "react-router";
import { api } from "./api";
import type { ChatSize } from "./bindings/ChatSize";
import type { DeletedPage } from "./bindings/DeletedPage";
import type { DemandRow } from "./bindings/DemandRow";
import type { Ledger } from "./bindings/Ledger";
import type { ModelRow } from "./bindings/ModelRow";
import type { OrgWiki } from "./bindings/OrgWiki";
import type { Storage } from "./bindings/Storage";
import type { SupplyRow } from "./bindings/SupplyRow";
import type { SupplySource } from "./bindings/SupplySource";
import type { TeamSpend } from "./bindings/TeamSpend";
import type { Use } from "./bindings/Use";
import { ledgerTokens, timeAgo } from "./format";
import { deleteQuestion, tree } from "./chat-menu";
import { confirmDialog } from "./dialogs";
import { formatUsd } from "./money";
import { useChatList, useCatalogs, usePage } from "./shell-state";
import { Loaded, useAction, useLoad } from "./load";
import { PoolSection } from "./pool-settings";
import { Segmented } from "./segmented";
import { formatBytes, percentFull, useText, WARN_FROM } from "./storage";
import type { UsableTeam } from "./teams";
import { SpendCells } from "./usage";

/**
 * Settings → Usage. First what the account's chats and its orgs' wikis hold against this server's
 * limits (`GET /api/me/storage`), with its biggest chats to delete and, to an org's managers, its
 * deleted pages to delete with their history. Then each managed team's pool (`PoolSection`).
 * Then what each team the
 * account manages paid for in chats, by period (`GET /api/teams/:id/spend`), its members' chats
 * included. Then the ledger (`GET /api/ledger`): the account's own chats' model calls over the
 * last 30 days, by the team that paid and where each call went (supply), then by model or by the
 * agent tree or chat that made it (demand). The ledger's tables count the same calls, so their
 * totals match.
 */
export function UsageSettings() {
  const { teams, reloadOrgs } = useCatalogs();
  const [ledger, reload] = useLoad<Ledger>("/ledger");
  const managed = teams.status === "ready" ? teams.data.filter((team) => team.manages) : [];
  return (
    <>
      <StorageSection />
      {managed.length > 0 && <PoolSection teams={managed} />}
      <section>
        <h3>Team spend</h3>
        <Loaded what="your teams" state={teams} retry={reloadOrgs} />
        {teams.status === "ready" && (
          <div className="table-scroll">
            <table>
              <thead>
                <tr>
                  <th>Team</th>
                  <th className="num">Today</th>
                  <th className="num">This week</th>
                  <th className="num">This month</th>
                  <th className="num">All time</th>
                </tr>
              </thead>
              <tbody>
                {managed.map((team) => (
                  <TeamSpendRow key={team.id} team={team} />
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>
      <section>
        <h3>Your chats, last 30 days</h3>
        <Loaded what="your chats" state={ledger} retry={reload} />
        {ledger.status === "ready" &&
          (ledger.data.demand.length === 0 ? (
            <p className="muted">No model calls.</p>
          ) : (
            <>
              <Supply rows={ledger.data.supply} />
              <Breakdown ledger={ledger.data} />
            </>
          ))}
      </section>
    </>
  );
}

/** Your chats and each org's wiki against their limits, your biggest chats, its deleted pages. */
function StorageSection() {
  const [storage, reload] = useLoad<Storage>("/me/storage");
  return (
    <section>
      <h3>Storage</h3>
      <Loaded what="the storage" state={storage} retry={reload} />
      {storage.status === "ready" && (
        <>
          <UseLine label="Your chats" use={storage.data.chats} />
          {storage.data.biggest.length > 0 && <BiggestChats rows={storage.data.biggest} onDeleted={reload} />}
          <h4>Wikis</h4>
          {storage.data.wikis.map((org) => (
            <div key={org.org_id}>
              <UseLine label={org.name} use={org.wiki} />
              {org.teams.length > 1 && (
                <p className="muted small">
                  {org.teams.map((team) => `${team.name} ${formatBytes(team.bytes)}`).join(" · ")}
                </p>
              )}
              {org.deleted.length > 0 && <DeletedPages org={org} onPurged={reload} />}
            </div>
          ))}
        </>
      )}
    </section>
  );
}

/** What `use` holds against its limit, and a bar, red from `WARN_FROM`%; no limit, no bar. */
function UseLine({ label, use }: { label: string; use: Use }) {
  const percent = percentFull(use);
  return (
    <div className="storage-use">
      <div className="storage-figures">
        <span>{label}</span>
        <span className="muted">{useText(use)}</span>
      </div>
      {percent !== null && (
        <div className={percent >= WARN_FROM ? "storage-bar near" : "storage-bar"} aria-hidden="true">
          <span style={{ width: `${Math.min(percent, 100)}%` }} />
        </div>
      )}
    </div>
  );
}

/** The chats holding the most, each with its hires: to open, or to delete for room. */
function BiggestChats({ rows, onDeleted }: { rows: ChatSize[]; onDeleted: () => void }) {
  // A chat opens behind the dialog, so the dialog closes.
  const { sessions, refreshSessions } = useChatList();
  const { setSettings } = usePage();
  const navigate = useNavigate();
  const { pathname } = useLocation();
  const action = useAction(() => {
    refreshSessions();
    onDeleted();
  });
  const all = sessions.status === "ready" ? sessions.data : [];

  async function remove(row: ChatSize) {
    const chat = all.find((session) => session.id === row.session_id);
    const question = chat === undefined ? `Delete "${row.title}"? This can't be undone.` : deleteQuestion(chat, all);
    if (!(await confirmDialog({ message: question, action: "Delete", danger: true }))) return;
    void action.run(async () => {
      await api<void>(`/sessions/${row.session_id}`, { method: "DELETE" });
      // The open chat went with it: show a new one instead.
      if (chat !== undefined && tree(all, chat).some(({ session }) => pathname === `/chat/${session.id}`)) {
        void navigate("/chat");
      }
    });
  }

  return (
    <>
      <h4>Biggest chats</h4>
      <div className="table-scroll">
        <table>
          <thead>
            <tr>
              <th>Chat</th>
              <th className="num">Size</th>
              <th>Updated</th>
              <th>
                <span className="visually-hidden">Delete</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {rows.map((row) => (
              <tr key={row.session_id}>
                <td>
                  <Link to={`/chat/${row.session_id}`} onClick={() => setSettings(null)}>
                    {row.title}
                  </Link>
                  {row.archived && <small className="muted"> archived</small>}
                </td>
                <td className="num">{formatBytes(row.bytes)}</td>
                <td>{timeAgo(row.updated_at)}</td>
                <td>
                  <button type="button" className="danger" disabled={action.pending} onClick={() => void remove(row)}>
                    Delete
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {action.error !== null && (
        <p role="alert" className="error">
          {action.error}
        </p>
      )}
    </>
  );
}

/**
 * An org's deleted pages, which still hold their history, for its managers: each to delete with
 * that history for room (`DELETE .../wiki/page?purge=true`, from the deletion's revision).
 */
function DeletedPages({ org, onPurged }: { org: OrgWiki; onPurged: () => void }) {
  const action = useAction(onPurged);

  async function purge(page: DeletedPage) {
    const message = `Delete ${page.path}'s history? This can't be undone.`;
    if (!(await confirmDialog({ message, action: "Delete", danger: true }))) return;
    const query = `path=${encodeURIComponent(page.path)}&revision=${page.revision}&purge=true`;
    void action.run(() => api<void>(`/teams/${page.team_id}/wiki/page?${query}`, { method: "DELETE" }));
  }

  return (
    <>
      <div className="table-scroll">
        <table>
          <thead>
            <tr>
              <th>Deleted page</th>
              <th className="num">Size</th>
              <th>Deleted</th>
              <th>
                <span className="visually-hidden">Delete history</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {org.deleted.map((page) => (
              <tr key={`${page.team_id}:${page.path}`}>
                <td>
                  {page.path}
                  {org.teams.length > 1 && (
                    <div className="muted small">{org.teams.find((team) => team.team_id === page.team_id)?.name}</div>
                  )}
                </td>
                <td className="num">{formatBytes(page.bytes)}</td>
                <td>{timeAgo(page.deleted_at)}</td>
                <td>
                  <button type="button" className="danger" disabled={action.pending} onClick={() => void purge(page)}>
                    Delete history
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {action.error !== null && (
        <p role="alert" className="error">
          {action.error}
        </p>
      )}
    </>
  );
}

/** One team's spend, loaded on its own. */
function TeamSpendRow({ team }: { team: UsableTeam }) {
  const [spent, reload] = useLoad<TeamSpend>(`/teams/${team.id}/spend`);
  return (
    <tr>
      <th scope="row">
        {team.label}
        {spent.status === "ready" && spent.data.unpriced_calls > 0 && (
          <div className="muted small">{spent.data.unpriced_calls.toLocaleString()} unpriced calls not counted</div>
        )}
      </th>
      {spent.status === "ready" && <SpendCells spend={spent.data.spend} />}
      {spent.status !== "ready" && (
        <td colSpan={4}>
          <Loaded what="the spend" state={spent} retry={reload} />
        </td>
      )}
    </tr>
  );
}

function sourceLabel(source: SupplySource): string {
  switch (source.kind) {
    case "provider":
      return source.label;
    case "machine":
      return `${source.name} (machine)`;
    case "removed_machine":
      return "Removed machine";
    case "harness":
      return `${source.label} · ${source.machine}`;
    case "reviews":
      return "Sentinel reviews";
  }
}

function sum<T>(rows: T[], value: (row: T) => number): number {
  return rows.reduce((total, row) => total + value(row), 0);
}

/** A token count, short ("2.432M"), the exact count on hover; "–" when none was reported. */
function TokenCell({ count }: { count: number | null }) {
  if (count === null) return <td className="num">–</td>;
  return (
    <td className="num" title={count.toLocaleString()}>
      {ledgerTokens(count)}
    </td>
  );
}

/** The input tokens read from the cache, with what share of the input that is under them. */
function CachedCell({ cached, input }: { cached: number | null; input: number | null }) {
  if (cached === null) return <td className="num">–</td>;
  return (
    <td className="num" title={cached.toLocaleString()}>
      {ledgerTokens(cached)}
      {input !== null && input > 0 && <div className="muted small">{Math.round((cached / input) * 100)}%</div>}
    </td>
  );
}

/** A cost, with how many calls it leaves out for coming without a price. */
function CostCell({ cost, unpriced }: { cost: number; unpriced: number }) {
  return (
    <td className="num">
      {formatUsd(cost)}
      {unpriced > 0 && <small className="muted"> + {unpriced.toLocaleString()} unpriced</small>}
    </td>
  );
}

/** A source's cost: a harness is paid by its owner's subscription, not here. */
function SourceCost({ row }: { row: { source: SupplySource; cost: number; unpriced_calls: number } }) {
  if (row.source.kind === "harness") {
    return <td className="num muted">subscription</td>;
  }
  return <CostCell cost={row.cost} unpriced={row.unpriced_calls} />;
}

function Supply({ rows }: { rows: SupplyRow[] }) {
  return (
    <>
      <h4>By source</h4>
      <div className="table-scroll">
        <table>
          <thead>
            <tr>
              <th>Team</th>
              <th>Source</th>
              <th className="num">Calls</th>
              <th className="num">Input</th>
              <th className="num">Output</th>
              <th className="num">Cost</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((row, index) => (
              <tr key={index}>
                <td>{row.team ?? <span className="muted">Deleted team</span>}</td>
                <td>{sourceLabel(row.source)}</td>
                <td className="num">{row.calls.toLocaleString()}</td>
                <TokenCell count={row.prompt_tokens} />
                <TokenCell count={row.completion_tokens} />
                <SourceCost row={row} />
              </tr>
            ))}
          </tbody>
          <tfoot>
            <tr>
              <th scope="row" colSpan={2}>
                Total
              </th>
              <td className="num">{sum(rows, (row) => row.calls).toLocaleString()}</td>
              <TokenCell count={sum(rows, (row) => row.prompt_tokens ?? 0)} />
              <TokenCell count={sum(rows, (row) => row.completion_tokens ?? 0)} />
              <CostCell cost={sum(rows, (row) => row.cost)} unpriced={sum(rows, (row) => row.unpriced_calls)} />
            </tr>
          </tfoot>
        </table>
      </div>
    </>
  );
}

const BREAKDOWNS = [
  { id: "model", label: "By model" },
  { id: "chat", label: "By chat" },
] as const;

/** The same calls by model or by chat, one table at a time. */
function Breakdown({ ledger }: { ledger: Ledger }) {
  const [by, setBy] = useState<(typeof BREAKDOWNS)[number]["id"]>("model");
  return (
    <>
      <Segmented compact className="breakdown" label="Break down" options={BREAKDOWNS} value={by} onChange={setBy} />
      {by === "model" ? <Models rows={ledger.models} /> : <Demand rows={ledger.demand} />}
    </>
  );
}

function Models({ rows }: { rows: ModelRow[] }) {
  return (
    <div className="table-scroll">
      <table>
        <thead>
          <tr>
            <th>Model</th>
            <th className="num">Calls</th>
            <th className="num">Input</th>
            <th className="num">Cached</th>
            <th className="num">Output</th>
            <th className="num">Cost</th>
          </tr>
        </thead>
        <tbody>
          {rows.map((row, index) => (
            <tr key={index}>
              <td>
                {row.model ?? sourceLabel(row.source)}
                {row.model !== null && <div className="muted small">{sourceLabel(row.source)}</div>}
              </td>
              <td className="num">{row.calls.toLocaleString()}</td>
              <TokenCell count={row.prompt_tokens} />
              <CachedCell cached={row.cached_tokens} input={row.prompt_tokens} />
              <TokenCell count={row.completion_tokens} />
              <SourceCost row={row} />
            </tr>
          ))}
        </tbody>
        <tfoot>
          <tr>
            <th scope="row">Total</th>
            <td className="num">{sum(rows, (row) => row.calls).toLocaleString()}</td>
            <TokenCell count={sum(rows, (row) => row.prompt_tokens ?? 0)} />
            <CachedCell
              cached={sum(rows, (row) => row.cached_tokens ?? 0)}
              input={sum(rows, (row) => row.prompt_tokens ?? 0)}
            />
            <TokenCell count={sum(rows, (row) => row.completion_tokens ?? 0)} />
            <CostCell cost={sum(rows, (row) => row.cost)} unpriced={sum(rows, (row) => row.unpriced_calls)} />
          </tr>
        </tfoot>
      </table>
    </div>
  );
}

function Demand({ rows }: { rows: DemandRow[] }) {
  // A chat opens behind the dialog, so the dialog closes.
  const { setSettings } = usePage();
  return (
    <div className="table-scroll">
      <table>
        <thead>
          <tr>
            <th>Chat</th>
            <th className="num">Calls</th>
            <th className="num">Cost</th>
          </tr>
        </thead>
        <tbody>
          {rows.map((row) => (
            <tr key={row.session_id ?? "deleted"}>
              <td>
                {/* Deleted chats are one row, with nothing to open. */}
                {row.session_id === null ? (
                  row.title
                ) : (
                  <Link to={`/chat/${row.session_id}`} onClick={() => setSettings(null)}>
                    {row.title}
                  </Link>
                )}
                {row.tree && <small className="muted"> and its agents</small>}
              </td>
              <td className="num">{row.calls.toLocaleString()}</td>
              <CostCell cost={row.cost} unpriced={row.unpriced_calls} />
            </tr>
          ))}
        </tbody>
        <tfoot>
          <tr>
            <th scope="row">Total</th>
            <td className="num">{sum(rows, (row) => row.calls).toLocaleString()}</td>
            <CostCell cost={sum(rows, (row) => row.cost)} unpriced={sum(rows, (row) => row.unpriced_calls)} />
          </tr>
        </tfoot>
      </table>
    </div>
  );
}
