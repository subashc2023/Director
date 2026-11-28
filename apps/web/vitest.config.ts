import { defineConfig } from "vitest/config";

// The component tests. Vite transforms .tsx by tsconfig.json's `jsx`, so no React plugin; and
// not vite.config.ts's reactRouter(), which isn't meant to run under Vitest. The plain modules'
// tests are test/*.test.mjs, run by `node --test`.
export default defineConfig({
  test: {
    environment: "happy-dom",
    include: ["test/**/*.test.tsx"],
    setupFiles: ["test/support/setup.ts"],
  },
});
