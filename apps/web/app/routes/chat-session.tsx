import { api } from "../api";
import type { SessionState } from "../bindings/SessionState";
import { Conversation } from "../conversation";
import { RouteError } from "../load";
import type { Route } from "./+types/chat-session";

export const handle = { title: "Chat", fill: true };

export function clientLoader({ params }: Route.ClientLoaderArgs): Promise<SessionState> {
  return api<SessionState>(`/sessions/${encodeURIComponent(params.id)}`);
}

export default function ChatSession({ loaderData }: Route.ComponentProps) {
  // Keyed, so moving between sessions starts each one with its own state.
  return <Conversation key={loaderData.session.id} initial={loaderData} />;
}

export function ErrorBoundary({ error }: Route.ErrorBoundaryProps) {
  return <RouteError title="Chat" error={error} />;
}
