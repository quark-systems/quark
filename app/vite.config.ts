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
  // The browser specs map made-up host names to 127.0.0.1; allow only those, and only
  // when the spec runner sets the name (a normal dev server keeps Vite's default).
  server: { port: 1420, strictPort: true, host: "127.0.0.1", allowedHosts: process.env.VITE_ALLOWED_HOSTS ? process.env.VITE_ALLOWED_HOSTS.split(",") : undefined },
  build: { target: "es2022", sourcemap: false, chunkSizeWarningLimit: 2000 },
  test: { environment: "node", include: ["src/**/*.test.ts"] },
});
