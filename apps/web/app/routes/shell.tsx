import { MessageSquare, Users } from "lucide-react";
import { useEffect, type KeyboardEvent, type PointerEvent } from "react";
import { Link, Outlet, redirect, useLocation, useMatches } from "react-router";
import { api } from "../api";
import { Backdrop } from "../backdrop";
import type { AuthState } from "../bindings/AuthState";
import { teamRootOf } from "../chat-groups";
import { ICON_SIZE } from "../icons";
import { LeftSidebar, LeftToggle, UserCorner } from "../left-sidebar";
import {
  clampSidebarWidth,
  previewSidebarWidth,
  SIDEBAR_WIDTH,
  type Side,
  setPrefs,
  usePrefs,
} from "../prefs";
import { RightBottomCorner, RightCorner, RightSidebar } from "../right-sidebar";
import { SettingsDialog } from "../settings-dialog";
import { formatDateTime, timeAgo } from "../format";
import { projectName } from "../labels";
import { useShell, ShellProvider } from "../shell-state";
import { SignInRequests } from "../signin-requests";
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
  return {
    user: auth.user,
    serverOwner: auth.server_owner,
    passkeys: auth.passkeys,
    storage: auth.storage,
    limited: auth.limited,
  };
}

/**
 * Every navigation reloads the shell: another browser can sign this one out, which isn't a route
 * action here. One loopback call.
 */
export function shouldRevalidate() {
  return true;
}

export default function Shell({ loaderData }: Route.ComponentProps) {
  return (
    <ShellProvider user={loaderData.user} limited={loaderData.limited}>
      <Grid
        user={loaderData.user}
        serverOwner={loaderData.serverOwner}
        passkeys={loaderData.passkeys}
        storage={loaderData.storage}
      />
      <SignInRequests limited={loaderData.limited} />
    </ShellProvider>
  );
}

/**
 * Says how many things wait for you in the tab's title ("(2) Director") and on the installed
 * app's icon, where the browser has app badges. Both go back to plain at zero and when the shell
 * closes.
 */
function useAttention(waiting: number) {
  useEffect(() => {
    document.title = waiting > 0 ? `(${waiting}) Director` : "Director";
    return () => {
      document.title = "Director";
    };
  }, [waiting]);
  useEffect(() => {
    if (!("setAppBadge" in navigator)) return;
    const done = waiting > 0 ? navigator.setAppBadge(waiting) : navigator.clearAppBadge();
    done.catch((cause: unknown) => console.error("The app badge wasn't set", cause));
  }, [waiting]);
  useEffect(
    () => () => {
      if ("clearAppBadge" in navigator) {
        navigator.clearAppBadge().catch((cause: unknown) => console.error("The app badge wasn't cleared", cause));
      }
    },
    [],
  );
}

/**
 * Four rem bars on all four sides and a square in each corner. The sidebars are the left and
 * right bars; expanding one widens its column, which turns its corners into rectangles, and
 * gives it an edge to drag. Behind the page of a new chat's draft, in the same grid area, is the
 * animated backdrop; every other page is plain.
 * The grid places each part by its area, so the order here is only the keyboard's: after the
 * page come its bottom bar (a docked composer's controls) and the chat's switches in the corner,
 * then the session sidebar, then the account corner.
 */
function Grid({
  user,
  serverOwner,
  passkeys,
  storage,
}: Pick<Route.ComponentProps["loaderData"], "user" | "serverOwner" | "passkeys" | "storage">) {
  const { leftOpen, rightOpen } = usePrefs();
  const { view, sessions, setBottomSlot, settings, setSettings, waiting } = useShell();
  // The team page (`routes/team.tsx`) links to the chosen agent's chat; a chat links to its team
  // while its tree has a hire.
  const onTeam = useLocation().pathname.startsWith("/team/");
  const hasTeam =
    sessions.status === "ready" && view?.session != null && teamRootOf(sessions.data, view.session.id) !== undefined;
  const matches = useMatches();
  const handle = pageHandle(matches.at(-1)?.handle);
  // The list's copy first: a rename (chat-menu.tsx) refreshes the list, not the open chat's own.
  const openId = view?.session?.id;
  const listed = sessions.status === "ready" ? sessions.data.find((s) => s.id === openId) : undefined;
  const shown = view?.session ? (listed ?? view.session) : null;
  const title = shown?.title ?? handle.title ?? "Director";
  const project = view?.session ? projectName(view.session) : null;
  useAttention(waiting);

  return (
    <div className="shell" data-left={leftOpen ? "open" : "closed"} data-right={rightOpen ? "open" : "closed"}>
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
        {project !== null && (
          <span className="tag" title={view?.session?.folders[0]}>
            Manager · {project}
          </span>
        )}
        {shown && (
          <span className="when">
            <time dateTime={shown.created_at} title={formatDateTime(shown.created_at)}>
              Created {timeAgo(shown.created_at)}
            </time>
            {" · "}
            <time dateTime={shown.updated_at} title={formatDateTime(shown.updated_at)}>
              updated {timeAgo(shown.updated_at)}
            </time>
          </span>
        )}
        {view?.session && (onTeam || hasTeam) && (
          <Link className="button team-link" to={`/${onTeam ? "chat" : "team"}/${view.session.id}`}>
            {onTeam ? (
              <MessageSquare size={ICON_SIZE.inline} aria-hidden="true" />
            ) : (
              <Users size={ICON_SIZE.inline} aria-hidden="true" />
            )}
            {onTeam ? "Chat" : "Team"}
          </Link>
        )}
      </div>
      <div className="corner tr">
        <RightCorner />
      </div>

      <aside id="left-sidebar" className="side left" aria-label="Navigation">
        <LeftSidebar />
      </aside>
      {leftOpen && <SidebarEdge side="left" />}
      {view?.session === null && <Backdrop />}
      <main data-fill={handle.fill ? "" : undefined}>
        <Outlet />
      </main>
      <footer className="bottombar">
        {/* A docked composer portals its config line in here. */}
        <div className="dock-slot" ref={setBottomSlot} />
      </footer>
      <div className="corner br">
        <RightBottomCorner />
      </div>
      <aside id="right-sidebar" className="side right" aria-label="Session">
        <RightSidebar />
      </aside>
      {rightOpen && <SidebarEdge side="right" />}
      <div className="corner bl">
        <UserCorner user={user} storage={storage} onSettings={setSettings} />
      </div>

      <SettingsDialog
        user={user}
        serverOwner={serverOwner}
        passkeys={passkeys}
        tab={settings}
        onTab={setSettings}
        onClose={() => setSettings(null)}
      />
    </div>
  );
}

const SIDEBAR_LABEL: Record<Side, string> = { left: "the navigation", right: "the session sidebar" };

/**
 * In rem, how wide the sidebar is on screen: app.css may hold it under the stored width on a
 * small window, so a drag or a key press starts from what the user sees.
 */
function shownWidth(side: Side): number {
  const sidebar = document.getElementById(`${side}-sidebar`);
  if (sidebar === null) throw new Error(`No #${side}-sidebar`);
  return sidebar.getBoundingClientRect().width / Number.parseFloat(getComputedStyle(document.documentElement).fontSize);
}

/**
 * The handle on an expanded sidebar's inner edge, over its border (app.css places it; it is hidden
 * under 720px, where an open sidebar covers the page). Dragging it sets the sidebar's width; so
 * do the arrow keys, a rem at a time, and Home and End, to the narrowest and widest. While
 * dragging, only the CSS width changes; the width is stored when the drag ends.
 */
function SidebarEdge({ side }: { side: Side }) {
  const prefs = usePrefs();
  const width = side === "left" ? prefs.leftWidth : prefs.rightWidth;
  const { min, max } = SIDEBAR_WIDTH[side];
  const store = (rem: number) => setPrefs(side === "left" ? { leftWidth: rem } : { rightWidth: rem });

  function onPointerDown(event: PointerEvent<HTMLDivElement>) {
    const shell = event.currentTarget.closest<HTMLElement>(".shell");
    if (event.button !== 0 || shell === null) return;
    event.preventDefault();
    const edge = event.currentTarget;
    edge.setPointerCapture(event.pointerId);
    const startX = event.clientX;
    const start = shownWidth(side);
    const remPx = Number.parseFloat(getComputedStyle(document.documentElement).fontSize);
    let rem = width;
    shell.dataset.resizing = "";
    const move = (e: globalThis.PointerEvent) => {
      const dx = side === "left" ? e.clientX - startX : startX - e.clientX;
      rem = clampSidebarWidth(side, start + dx / remPx);
      previewSidebarWidth(side, rem);
    };
    const end = () => {
      edge.removeEventListener("pointermove", move);
      edge.removeEventListener("pointerup", end);
      edge.removeEventListener("pointercancel", end);
      delete shell.dataset.resizing;
      store(rem);
    };
    edge.addEventListener("pointermove", move);
    edge.addEventListener("pointerup", end);
    edge.addEventListener("pointercancel", end);
  }

  function onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    // The arrows move the edge itself: right widens the left sidebar and narrows the right one.
    const wider = side === "left" ? "ArrowRight" : "ArrowLeft";
    const narrower = side === "left" ? "ArrowLeft" : "ArrowRight";
    const shown = Math.min(width, shownWidth(side));
    const next =
      event.key === wider
        ? shown + 1
        : event.key === narrower
          ? shown - 1
          : event.key === "Home"
            ? min
            : event.key === "End"
              ? max
              : null;
    if (next === null) return;
    event.preventDefault();
    store(clampSidebarWidth(side, next));
  }

  // A focusable separator is ARIA's window splitter pattern.
  return (
    <div
      role="separator"
      aria-orientation="vertical"
      aria-label={`Resize ${SIDEBAR_LABEL[side]}`}
      aria-controls={`${side}-sidebar`}
      aria-valuemin={min}
      aria-valuemax={max}
      aria-valuenow={Math.round(width)}
      aria-valuetext={`${Math.round(width)} rem`}
      tabIndex={0}
      className={`edge ${side}`}
      onPointerDown={onPointerDown}
      onKeyDown={onKeyDown}
    />
  );
}
