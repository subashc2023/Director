import { index, layout, route, type RouteConfig } from "@react-router/dev/routes";

export default [
  // Outside the shell: nobody is signed in here.
  route("setup", "routes/setup.tsx"),
  route("signin", "routes/signin.tsx"),
  route("invite", "routes/invite.tsx"),
  route("reset", "routes/reset.tsx"),
  route("approve", "routes/approve.tsx"),
  // Every token and control on one page, to look over a theme: in development only.
  ...(import.meta.env.DEV ? [route("style", "routes/style.tsx")] : []),
  layout("routes/shell.tsx", [
    index("routes/home.tsx"),
    route("chat", "routes/chat.tsx"),
    route("chat/:id", "routes/chat-session.tsx"),
    route("team/:id", "routes/team.tsx"),
    route("wiki", "routes/wiki.tsx"),
    route("wiki/graph", "routes/wiki-graph.tsx"),
    route("agents", "routes/agents.tsx"),
    route("prompt", "routes/prompt.tsx"),
    route("*", "routes/not-found.tsx"),
  ]),
] satisfies RouteConfig;
