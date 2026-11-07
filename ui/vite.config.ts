import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

import { devProxy } from "./src/dev-proxy.ts";

export default defineConfig({
  plugins: [react(), tailwindcss()],
  server: { proxy: devProxy() },
  test: {
    // The token test reads stylesheets as text, which needs CSS files to be processed.
    css: true,
    environment: "happy-dom",
    include: ["src/**/*.test.{ts,tsx}"],
    setupFiles: ["src/test-setup.ts"],
  },
});
