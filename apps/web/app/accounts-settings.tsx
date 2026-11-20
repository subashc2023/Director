import { useState } from "react";
import { api } from "./api";
import type { Account } from "./bindings/Account";
import type { ResetLink } from "./bindings/ResetLink";
import type { User } from "./bindings/User";
import { CopyField } from "./copy";
import { Loaded, useAction, useLoad } from "./load";
import { formatDateTime } from "./format";
import { formatBytes } from "./storage";

/**
 * The server's accounts, for its owner alone: what each one's chats hold, and a reset link for
 * anyone who lost their password. Nothing is emailed, so the owner hands the link over, as with
 * invites. Their own password they change under Account.
 */
export function AccountsSettings({ user }: { user: User }) {
  const [accounts, reloadAccounts] = useLoad<Account[]>("/accounts");
  const [made, setMade] = useState<{ account: User; link: ResetLink } | null>(null);
  const action = useAction();

  function makeLink(account: User) {
    void action.run(async () =>
      setMade({ account, link: await api<ResetLink>(`/accounts/${account.id}/reset-link`, { method: "POST" }) }),
    );
  }

  // The token stays in the fragment, which browsers never send to the server.
  const url = made === null ? null : `${window.location.origin}/reset#${made.link.token}`;
  return (
    <section>
      <h3>Accounts</h3>
      <Loaded what="the accounts" state={accounts} retry={reloadAccounts} />
      {accounts.status === "ready" && (
        <div className="table-scroll">
          <table>
            <thead>
              <tr>
                <th>Name</th>
                <th>Email</th>
                <th>Since</th>
                <th className="num">Storage</th>
                <th>
                  <span className="visually-hidden">Reset link</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {accounts.data.map((account) => (
                <tr key={account.id}>
                  <td>{account.name}</td>
                  <td>{account.email}</td>
                  <td>{formatDateTime(account.created_at)}</td>
                  <td className="num">{formatBytes(account.chat_bytes)}</td>
                  <td>
                    {account.id !== user.id && (
                      <button type="button" disabled={action.pending} onClick={() => makeLink(account)}>
                        Reset link
                      </button>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {action.error !== null && (
        <p role="alert" className="error">
          {action.error}
        </p>
      )}
      {made !== null && url !== null && (
        <div className="stack">
          <CopyField text={url} />
          <p className="muted small">
            For {made.account.name}. Works once, until {formatDateTime(made.link.expires_at)}, and signs out their other
            devices. Making another replaces it. It isn't shown again.
          </p>
        </div>
      )}
    </section>
  );
}
