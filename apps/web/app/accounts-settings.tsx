import { useState } from "react";
import { api } from "./api";
import type { ResetLink } from "./bindings/ResetLink";
import type { User } from "./bindings/User";
import { errorText } from "./load";
import { useLoad } from "./shell-state";
import { formatDateTime } from "./usage";

/**
 * The server's accounts, for its owner alone: a reset link for anyone who lost their password.
 * Nothing is emailed, so the owner hands the link over, as with invites. Their own password they
 * change under Account.
 */
export function AccountsSettings({ user }: { user: User }) {
  const [accounts] = useLoad<User[]>("/accounts");
  const [made, setMade] = useState<{ account: User; link: ResetLink } | null>(null);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState<"copied" | "failed" | null>(null);

  async function makeLink(account: User) {
    setPending(true);
    setError(null);
    setCopied(null);
    try {
      setMade({ account, link: await api<ResetLink>(`/accounts/${account.id}/reset-link`, { method: "POST" }) });
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setPending(false);
    }
  }

  // The token stays in the fragment, which browsers never send to the server.
  const url = made === null ? null : `${window.location.origin}/reset#${made.link.token}`;
  return (
    <section>
      <h3>Accounts</h3>
      {accounts.status === "error" && (
        <p role="alert" className="error">
          Couldn't load the accounts: {accounts.message}
        </p>
      )}
      {accounts.status === "ready" && (
        <div className="table-scroll">
          <table>
            <thead>
              <tr>
                <th>Name</th>
                <th>Email</th>
                <th>Since</th>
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
                  <td>
                    {account.id !== user.id && (
                      <button type="button" disabled={pending} onClick={() => void makeLink(account)}>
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
      {error !== null && (
        <p role="alert" className="error">
          {error}
        </p>
      )}
      {made !== null && url !== null && (
        <div className="stack">
          <code className="join-command">{url}</code>
          <div className="row">
            <button
              type="button"
              onClick={() =>
                void navigator.clipboard.writeText(url).then(
                  () => setCopied("copied"),
                  () => setCopied("failed"),
                )
              }
            >
              Copy
            </button>
            {copied === "copied" && <span role="status">Copied.</span>}
            {copied === "failed" && <span role="status">Couldn't copy; select it instead.</span>}
          </div>
          <p className="muted small">
            For {made.account.name}. Works once, until {formatDateTime(made.link.expires_at)}, and signs out their other
            devices. Making another replaces it. It isn't shown again.
          </p>
        </div>
      )}
    </section>
  );
}
