import { redirect } from "react-router";

/** `/` has no page of its own: the chat is the home screen. */
export function clientLoader() {
  return redirect("/chat");
}
