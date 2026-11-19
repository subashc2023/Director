import { Link } from "react-router";

export const handle = { title: "Not found" };

/**
 * Any path no other route matches. It sits inside the shell so the shell's loader holds the first
 * render on the root's "Loading…", which is what the prerendered index.html shows: the router's
 * own 404 had no loader to wait for, rendered the error page at once, and React reported a
 * hydration mismatch (error #418).
 */
export default function NotFound() {
  return (
    <p className="muted">
      No page here. <Link to="/chat">New chat</Link>
    </p>
  );
}
