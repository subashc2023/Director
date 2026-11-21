import { Conversation } from "../conversation";

export const handle = { title: "New chat", fill: true };

/** A draft: nothing exists on the daemon until the first message creates the session. */
export default function NewChat() {
  return <Conversation initial={null} inTeam={false} />;
}
