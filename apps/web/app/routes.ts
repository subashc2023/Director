import { index, route, type RouteConfig } from "@react-router/dev/routes";

export default [
  index("routes/overview.tsx"),
  route("projects", "routes/projects.tsx"),
  route("chat", "routes/chat.tsx"),
  route("supply", "routes/supply.tsx"),
  route("supply/models", "routes/supply-models.tsx"),
  route("supply/models/:author/:slug", "routes/supply-model.tsx"),
] satisfies RouteConfig;
