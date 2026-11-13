import { reactRouter } from "@react-router/dev/vite";
import { defineConfig } from "vite";

export default defineConfig({
  plugins: [reactRouter()],
  server: {
    // Next to the daemon's 7777, and off Vite's default 5173 so other projects' dev servers
    // don't collide. Strict because the desktop app's devUrl expects exactly this port.
    port: 7778,
    strictPort: true,
    proxy: {
      // Same-origin /api in development. changeOrigin sends the daemon a loopback Host
      // header, which its DNS-rebinding guard requires.
      "/api": { target: "http://127.0.0.1:7777", changeOrigin: true },
    },
  },
});
