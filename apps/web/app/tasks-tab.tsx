import { rootOf } from "./chat-groups";
import { useChatList, type ChatView } from "./shell-state";
import { useTeam } from "./team-stream";
import { TaskTree } from "./team-view";

/**
 * The chat's task list (`plans/team-view.md`, Part 4), each task handed to a hire opening into the
 * hire's own list, from its tree's team stream.
 */
export function TasksTab({ view }: { view: ChatView }) {
  const { sessions } = useChatList();
  const id = view.session?.id ?? null;
  const root = id === null || sessions.status !== "ready" ? undefined : rootOf(sessions.data, id);
  const [state, error] = useTeam(root?.id ?? null, "run");
  if (id === null) return <p className="muted">No tasks yet.</p>;
  return (
    <>
      {error !== null && (
        <p role="alert" className="error small">
          Lost touch: {error}
        </p>
      )}
      {state === null ? error === null && <p className="muted">Loading…</p> : <TaskTree team={state.team} from={id} />}
    </>
  );
}
