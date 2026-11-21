import { useMemo, useState } from "react";
import { useNavigate } from "react-router";
import { api } from "../api";
import type { SessionState } from "../bindings/SessionState";
import { teamRootOf } from "../chat-groups";
import { Conversation } from "../conversation";
import { RouteError } from "../load";
import { usePrefs } from "../prefs";
import { useShell } from "../shell-state";
import { Segmented, TeamCards, TeamSide, TeamTimeline } from "../team-view";
import { useTeam, type TeamWindow } from "../team-stream";
import type { Route } from "./+types/chat-session";

export const handle = { title: "Chat", fill: true };

export function clientLoader({ params }: Route.ClientLoaderArgs): Promise<SessionState> {
  return api<SessionState>(`/sessions/${encodeURIComponent(params.id)}`);
}

/** The panels of the team view on a phone, where one shows at a time. */
type Panel = "chat" | "team" | "log";
const PANELS: readonly { id: Panel; text: string }[] = [
  { id: "chat", text: "Chat" },
  { id: "team", text: "Team" },
  { id: "log", text: "Tasks and events" },
];

/**
 * An agent's chat. When the tree it is in has a hire (and the Team button is on), the chat sits in
 * the team view (`plans/team-view.md`, Part 2): the timeline above, the agents as cards over the
 * chosen agent's chat on the left, Tasks and Events on the right. Choosing an agent opens its
 * `/chat/:id`; this page stays the same route, so the team parts keep their stream and only the
 * chat changes. The chat is one element in every layout, so it keeps its state when a hire
 * appears or the Team button is toggled.
 */
export default function ChatSession({ loaderData }: Route.ComponentProps) {
  const id = loaderData.session.id;
  const navigate = useNavigate();
  const { sessions } = useShell();
  const { team: wanted } = usePrefs();
  const root = sessions.status === "ready" ? teamRootOf(sessions.data, id) : undefined;
  const shown = wanted && root !== undefined;
  const [window, setWindow] = useState<TeamWindow>("run");
  const [panel, setPanel] = useState<Panel>("chat");
  const [state, error] = useTeam(shown ? root.id : null, window);
  // Keyed, so moving between sessions starts each one with its own state; kept as one element so
  // the team's updates don't render the whole transcript again.
  const conversation = useMemo(
    () => <Conversation key={loaderData.session.id} initial={loaderData} inTeam={shown} />,
    [loaderData, shown],
  );
  const choose = (agent: number) => {
    if (agent !== id) void navigate(`/chat/${agent}`);
  };
  return (
    <div className="chat-page" data-team={shown ? "" : undefined} data-panel={panel}>
      {shown && (
        <>
          <Segmented label="Panel" options={PANELS} value={panel} onChange={setPanel} />
          {state !== null && (
            <TeamTimeline state={state} error={error} chosen={id} onChoose={choose} window={window} onWindow={setWindow} />
          )}
        </>
      )}
      <div className="team-lower">
        <div className="team-chat">
          {shown && state !== null && <TeamCards state={state} chosen={id} />}
          {conversation}
        </div>
        {shown && state !== null && <TeamSide state={state} chosen={id} onChoose={choose} />}
      </div>
    </div>
  );
}

export function ErrorBoundary({ error }: Route.ErrorBoundaryProps) {
  return <RouteError title="Chat" error={error} />;
}
