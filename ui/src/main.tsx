import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

import { App, createApp } from "./app.tsx";
import { startTheme } from "./design/theme.ts";
import "./index.css";

startTheme();

const rootElement = document.getElementById("root");
if (!rootElement) {
  throw new Error("missing #root element");
}

createRoot(rootElement).render(
  <StrictMode>
    <App {...createApp()} />
  </StrictMode>,
);
