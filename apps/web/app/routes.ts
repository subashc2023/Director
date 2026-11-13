import { index, route, type RouteConfig } from "@react-router/dev/routes";

export default [
  index("routes/overview.tsx"),
  route("projects", "routes/projects.tsx"),
  route("chat", "routes/chat.tsx"),
] satisfies RouteConfig;
