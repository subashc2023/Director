import type { Config } from "@react-router/dev/config";

export default {
  // A static SPA: directord serves the build; no Node server.
  ssr: false,
} satisfies Config;
