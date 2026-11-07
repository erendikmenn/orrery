import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { searchForWorkspaceRoot } from "vite";
import { defineConfig } from "vitest/config";

import { devProxy } from "./src/dev-proxy.ts";

export default defineConfig(({ mode }) => ({
  plugins: [react(), tailwindcss()],
  build: {
    // Every asset is a file of this origin: the content security policy refuses data:
    // fonts and images (docs/ui.md section 5).
    assetsInlineLimit: 0,
  },
  server: {
    proxy: devProxy(),
    // Tests may also read docs/: the token test checks the contrast tables of docs/ui.md
    // against the tokens. The dev server serves nothing outside ui/.
    fs: {
      allow: [searchForWorkspaceRoot(import.meta.dirname), ...(mode === "test" ? ["../docs"] : [])],
    },
  },
  test: {
    // The token test reads stylesheets as text, which needs CSS files to be processed.
    css: true,
    environment: "happy-dom",
    include: ["src/**/*.test.{ts,tsx}"],
    setupFiles: ["src/test-setup.ts"],
  },
}));
