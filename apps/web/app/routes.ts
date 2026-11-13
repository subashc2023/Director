import { index, route, type RouteConfig } from "@react-router/dev/routes";

export default [
  index("routes/home.tsx"),
  route("projects", "routes/projects.tsx"),
  route("chat", "routes/chat.tsx"),
  route("usage", "routes/usage.tsx"),
  route("usage/models", "routes/usage-models.tsx"),
  route("usage/models/:author/:slug", "routes/usage-model.tsx"),
] satisfies RouteConfig;
