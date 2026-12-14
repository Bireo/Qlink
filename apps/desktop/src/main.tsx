import React from "react";
import ReactDOM from "react-dom/client";
import { initAntiDebug } from "./utils/antiDebug";
import App from "./App";
import { StandaloneUpdaterApp } from "./components/DesktopOverlays";
import "./styles/apple.css";

initAntiDebug();

const params = new URLSearchParams(window.location.search);
const isStandaloneUpdater = params.get("mode") === "updater";
const initialTheme = params.get("theme") === "dark" ? "dark" : "light";
if (isStandaloneUpdater) {
  document.documentElement.setAttribute("data-window", "updater");
  document.documentElement.style.background = "transparent";
}

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    {isStandaloneUpdater ? <StandaloneUpdaterApp initialTheme={initialTheme} /> : <App />}
  </React.StrictMode>
);
