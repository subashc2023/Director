import { Settings } from "lucide-react";
import { NavLink, Outlet, redirect, useMatches } from "react-router";
import { api } from "../api";
import type { AuthState } from "../bindings/AuthState";
import type { Project } from "../bindings/Project";
import { LeftBody, LeftHeader, UserCorner } from "../left-sidebar";
import { settle } from "../load";
import { usePrefs } from "../prefs";
import { RightBody, RightHeader } from "../right-sidebar";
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
 * Three rem bars on all four sides and a square in each corner. The sidebars are the left and
 * right bars; expanding one widens its column, which turns its corners into rectangles.
 */
function Grid({ user, projects }: Pick<Route.ComponentProps["loaderData"], "user" | "projects">) {
  const { leftOpen, rightOpen } = usePrefs();
  const { view, setBottomSlot } = useWorkspace();
  const matches = useMatches();
  const handle = pageHandle(matches.at(-1)?.handle);
  const title = view?.session?.title ?? handle.title ?? "Director";

  return (
    <div className="workspace" data-left={leftOpen ? "open" : "closed"} data-right={rightOpen ? "open" : "closed"}>
      <div className="corner tl">
        <LeftHeader />
      </div>
      <h1 className="topbar">{title}</h1>
      <div className="corner tr">
        <RightHeader />
      </div>

      <aside id="left-sidebar" className="side left" aria-label="Navigation">
        <LeftBody projects={projects} />
      </aside>
      <main data-fill={handle.fill ? "" : undefined}>
        <Outlet />
      </main>
      <aside id="right-sidebar" className="side right" aria-label="Session">
        <RightBody />
      </aside>

      <div className="corner bl">
        <UserCorner user={user} />
      </div>
      <footer className="bottombar">
        {/* A docked composer portals its config line in here. */}
        <div className="dock-slot" ref={setBottomSlot} />
      </footer>
      <div className="corner br">
        <NavLink to="/settings" className="settings-link" aria-label={rightOpen ? undefined : "Settings"} title="Settings">
          <Settings size={18} aria-hidden="true" />
          {rightOpen && <span>Settings</span>}
        </NavLink>
      </div>
    </div>
  );
}
