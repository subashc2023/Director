import { Link, Outlet, redirect, useMatches } from "react-router";
import { api } from "../api";
import type { AuthState } from "../bindings/AuthState";
import type { Project } from "../bindings/Project";
import { LeftSidebar, LeftToggle, UserCorner } from "../left-sidebar";
import { settle } from "../load";
import { usePrefs } from "../prefs";
import { RightCorner, RightSidebar } from "../right-sidebar";
import { SettingsDialog } from "../settings-dialog";
import { formatDateTime } from "../usage";
import { useWorkspace, WorkspaceProvider } from "../workspace";
import type { Route } from "./+types/shell";

/** What a route says about itself to the shell, through `export const handle`. */
interface PageHandle {
  title?: string;
  /** The page lays itself out and scrolls its own panels, so the shell adds no padding. */
  fill?: boolean;
}

function pageHandle(value: unknown): PageHandle {
  if (typeof value !== "object" || value === null) return {};
  return {
    ...("title" in value && typeof value.title === "string" ? { title: value.title } : {}),
    ...("fill" in value && value.fill === true ? { fill: true } : {}),
  };
}

/**
 * Everything behind the sign-in. The daemon says who is signed in (or that there is nobody yet);
 * anything but a signed-in user leaves the shell for /setup or /signin.
 */
export async function clientLoader({ request }: Route.ClientLoaderArgs) {
  const auth = await api<AuthState>("/auth");
  if (auth.needs_setup) throw redirect("/setup");
  if (auth.user === null) {
    const { pathname, search } = new URL(request.url);
    throw redirect(`/signin?next=${encodeURIComponent(pathname + search)}`);
  }
  // Here, not in the sidebar, so creating a project (a route action) refreshes the list.
  return { user: auth.user, projects: await settle(api<Project[]>("/projects")) };
}

/**
 * Every navigation reloads the shell: the Director creates projects from the chat, and another
 * browser can sign this one out, neither of which is a route action here. Two loopback calls.
 */
export function shouldRevalidate() {
  return true;
}

export default function Shell({ loaderData }: Route.ComponentProps) {
  return (
    <WorkspaceProvider>
      <Grid user={loaderData.user} projects={loaderData.projects} />
    </WorkspaceProvider>
  );
}

/**
 * Four rem bars on all four sides and a square in each corner. The sidebars are the left and
 * right bars; expanding one widens its column, which turns its corners into rectangles.
 */
function Grid({ user, projects }: Pick<Route.ComponentProps["loaderData"], "user" | "projects">) {
  const { leftOpen, rightOpen } = usePrefs();
  const { view, setBottomSlot, settings, setSettings } = useWorkspace();
  const matches = useMatches();
  const handle = pageHandle(matches.at(-1)?.handle);
  const title = view?.session?.title ?? handle.title ?? "Director";

  return (
    <div className="workspace" data-left={leftOpen ? "open" : "closed"} data-right={rightOpen ? "open" : "closed"}>
      <div className="corner tl">
        <Link to="/" className="logo" aria-label="Director">
          <span className="logo-d" aria-hidden="true">
            D
          </span>
          {leftOpen && (
            <span className="logo-rest" aria-hidden="true">
              irector
            </span>
          )}
        </Link>
      </div>
      <LeftToggle />
      <div className="topbar">
        <h1>{title}</h1>
        {view?.session && (
          <time dateTime={view.session.created_at}>Created {formatDateTime(view.session.created_at)}</time>
        )}
      </div>
      <div className="corner tr">
        <RightCorner />
      </div>

      <aside id="left-sidebar" className="side left" aria-label="Navigation">
        <LeftSidebar projects={projects} />
      </aside>
      <main data-fill={handle.fill ? "" : undefined}>
        <Outlet />
      </main>
      <aside id="right-sidebar" className="side right" aria-label="Session">
        <RightSidebar />
      </aside>

      <div className="corner bl">
        <UserCorner user={user} onSettings={() => setSettings("account")} />
      </div>
      <footer className="bottombar">
        {/* A docked composer portals its config line in here. */}
        <div className="dock-slot" ref={setBottomSlot} />
      </footer>
      <div className="corner br" />

      <SettingsDialog user={user} tab={settings} onTab={setSettings} onClose={() => setSettings(null)} />
    </div>
  );
}
