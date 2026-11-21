import { api } from "../api";
import type { SessionState } from "../bindings/SessionState";
import { Conversation } from "../conversation";
import { RouteError } from "../load";
import type { Route } from "./+types/chat-session";

export const handle = { title: "Chat", fill: true };

export function clientLoader({ params }: Route.ClientLoaderArgs): Promise<SessionState> {
  return api<SessionState>(`/sessions/${encodeURIComponent(params.id)}`);
}

/** An agent's chat. Its team, when it has hires, is a page of its own (`routes/team.tsx`), a link in the top bar. */
export default function ChatSession({ loaderData }: Route.ComponentProps) {
  // Keyed, so moving between sessions starts each one with its own state.
  return <Conversation key={loaderData.session.id} initial={loaderData} inTeam={false} />;
}

export function ErrorBoundary({ error }: Route.ErrorBoundaryProps) {
  return <RouteError title="Chat" error={error} />;
}
