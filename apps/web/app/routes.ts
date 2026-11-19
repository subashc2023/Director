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
    route("wiki", "routes/wiki.tsx"),
    route("agents", "routes/agents.tsx"),
    // OpenRouter's own account and catalog, reached from Settings → Providers.
    route("providers/openrouter", "routes/openrouter.tsx"),
    route("providers/openrouter/models", "routes/openrouter-models.tsx"),
    route("providers/openrouter/models/:author/:slug", "routes/openrouter-model.tsx"),
    route("*", "routes/not-found.tsx"),
  ]),
] satisfies RouteConfig;
