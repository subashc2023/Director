import { index, layout, route, type RouteConfig } from "@react-router/dev/routes";

export default [
  // Outside the shell: nobody is signed in here.
  route("setup", "routes/setup.tsx"),
  route("signin", "routes/signin.tsx"),
  route("invite", "routes/invite.tsx"),
  route("reset", "routes/reset.tsx"),
  layout("routes/shell.tsx", [
    index("routes/home.tsx"),
    route("chat", "routes/chat.tsx"),
    route("chat/:id", "routes/chat-session.tsx"),
    route("usage", "routes/usage.tsx"),
    route("usage/models", "routes/usage-models.tsx"),
    route("usage/models/:author/:slug", "routes/usage-model.tsx"),
    route("projects", "routes/projects.tsx"),
  ]),
] satisfies RouteConfig;
