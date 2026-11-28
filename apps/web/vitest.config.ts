import { defineConfig } from "vitest/config";

// Every web test. Vite transforms .tsx by tsconfig.json's `jsx`, so no React plugin; and not
// vite.config.ts's reactRouter(), which isn't meant to run under Vitest.
export default defineConfig({
  test: {
    projects: [
      // The plain modules' tests, in Node as they were written.
      { test: { name: "modules", environment: "node", include: ["test/*.test.mjs"] } },
      // Components and hooks, in a DOM.
      {
        test: {
          name: "components",
          environment: "happy-dom",
          include: ["test/**/*.test.tsx"],
          setupFiles: ["test/support/setup.ts"],
        },
      },
    ],
  },
});
