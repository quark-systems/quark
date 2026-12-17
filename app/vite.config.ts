/// <reference types="vitest/config" />
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { buildInfo } from "./buildInfo.ts";
import { fileURLToPath } from "node:url";

export default defineConfig({
  // Relative asset URLs, so a hosted page also works under a base path (`/dp/<id>/`).
  base: "./",
  define: { __QUARK_BUILD__: JSON.stringify(buildInfo(fileURLToPath(new URL(".", import.meta.url)))) },
  plugins: [react(), tailwindcss()],
  clearScreen: false,
  server: { port: 1420, strictPort: true, host: "127.0.0.1" },
  build: { target: "es2022", sourcemap: false, chunkSizeWarningLimit: 2000 },
  test: { environment: "node", include: ["src/**/*.test.ts"] },
});
