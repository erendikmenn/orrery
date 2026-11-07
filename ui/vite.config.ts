import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

export default defineConfig({
  plugins: [react(), tailwindcss()],
  server: {
    proxy: {
      "/api": { target: "http://127.0.0.1:8484", changeOrigin: true },
      "/langsmith": { target: "http://127.0.0.1:8484", changeOrigin: true },
    },
  },
  test: {
    // The token test reads stylesheets as text, which needs CSS files to be processed.
    css: true,
    environment: "happy-dom",
    include: ["src/**/*.test.{ts,tsx}"],
    setupFiles: ["src/test-setup.ts"],
  },
});
