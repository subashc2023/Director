import { useMemo, useState } from "react";
import { useNavigate } from "react-router";
import { api } from "../api";
import type { SessionState } from "../bindings/SessionState";
import { rootOf } from "../chat-groups";
import { Conversation } from "../conversation";
import { RouteError } from "../load";
import { useChatList } from "../shell-state";
import { PaneDivider, TimelineDivider } from "../team-dividers";
import { Segmented } from "../segmented";
import { TeamCards, TeamEvents, TeamTasks, TeamTimeline } from "../team-view";
import { useTeam, type TeamWindow } from "../team-stream";
import type { Route } from "./+types/team";

export const handle = { title: "Team", fill: true };

export function clientLoader({ params }: Route.ClientLoaderArgs): Promise<SessionState> {
  return api<SessionState>(`/sessions/${encodeURIComponent(params.id)}`);
}

/** The panels of the team page on a phone, where one shows at a time. */
type Panel = "team" | "chat" | "tasks" | "events";
const PANELS: readonly { id: Panel; label: string }[] = [
  { id: "team", label: "Team" },
  { id: "chat", label: "Chat" },
  { id: "tasks", label: "Tasks" },
  { id: "events", label: "Events" },
];

/**
 * The team view (`plans/team-view.md`, Part 2): the tree agent `:id` is in, from its root, with
 * `:id` chosen. The timeline on top; below, the agents as cards over the chosen agent's chat, then
 * Tasks, then Events, with dividers between them to drag. Choosing an agent opens its
 * `/team/:id`; this page stays the same route, so the team keeps its stream and only the chat
 * changes.
 */
export default function Team({ loaderData }: Route.ComponentProps) {
  const id = loaderData.session.id;
  const navigate = useNavigate();
  const { sessions } = useChatList();
  const root = sessions.status === "ready" ? rootOf(sessions.data, id) : undefined;
  // A chat shared with you isn't in your list: its stream follows the agent open, any of its tree.
  const follow = root?.id ?? (loaderData.session.shared_by === null ? null : id);
  const [window, setWindow] = useState<TeamWindow>("run");
  const [panel, setPanel] = useState<Panel>("team");
  const [state, error] = useTeam(follow, window);
  // Keyed, so moving between agents starts each chat with its own state; kept as one element so
  // the team's updates don't render the whole transcript again.
  const conversation = useMemo(
    () => <Conversation key={loaderData.session.id} initial={loaderData} inTeam />,
    [loaderData],
  );
  const choose = (agent: number) => {
    if (agent !== id) void navigate(`/team/${agent}`);
  };
  return (
    <div className="team-page" data-panel={panel}>
      <Segmented compact label="Panel" options={PANELS} value={panel} onChange={setPanel} />
      {state === null ? (
        error === null ? (
          <p className="team-wait muted small">Loading the team…</p>
        ) : (
          <p role="alert" className="team-wait error small">
            Couldn't load the team: {error}
          </p>
        )
      ) : (
        <>
          <TeamTimeline
            state={state}
            error={error}
            chosen={id}
            onChoose={choose}
            window={window}
            onWindow={setWindow}
          />
          <TimelineDivider />
        </>
      )}
      <div className="team-lower">
        <div className="team-chat">
          {state !== null && <TeamCards state={state} chosen={id} />}
          {conversation}
        </div>
        {state !== null && <TeamTasks state={state} />}
        {state !== null && <TeamEvents state={state} chosen={id} onChoose={choose} />}
        {state !== null && (
          <>
            <PaneDivider split="teamColumns" at={0} label="Resize Chat and Tasks" />
            <PaneDivider split="teamColumns" at={1} label="Resize Tasks and Events" />
            <PaneDivider split="teamSide" at={0} label="Resize Chat" />
            <PaneDivider split="teamStack" at={0} label="Resize Tasks and Events" />
          </>
        )}
      </div>
    </div>
  );
}

export function ErrorBoundary({ error }: Route.ErrorBoundaryProps) {
  return <RouteError title="Team" error={error} />;
}
