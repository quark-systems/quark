// The admin console: a web app of its own that Quark Cloud serves at /console/ (quark-control,
// QUARK_CONTROL_CONSOLE_DIR). It shares this package's code and design but not the Quark app's
// bundle: `npm run build:console` writes dist-console/, which the desktop app never ships.
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { buildInfo } from "./buildInfo.ts";
import { fileURLToPath } from "node:url";

export default defineConfig({
  base: "/console/",
  define: { __QUARK_BUILD__: JSON.stringify(buildInfo(fileURLToPath(new URL(".", import.meta.url)))) },
  plugins: [react(), tailwindcss()],
  clearScreen: false,
  // `npm run dev:console` proxies the API to a running Quark Cloud (QUARK_CLOUD, default the local kind one).
  server: {
    port: 1421,
    strictPort: true,
    host: "127.0.0.1",
    proxy: Object.fromEntries(["/v1", "/auth", "/invite", "/device"].map((p) => [p, { target: process.env.QUARK_CLOUD ?? "http://quark.localhost:8091", changeOrigin: false }])),
  },
  build: {
    target: "es2022",
    outDir: "dist-console",
    emptyOutDir: true,
    sourcemap: false,
    rollupOptions: { input: "console.html" },
  },
});
