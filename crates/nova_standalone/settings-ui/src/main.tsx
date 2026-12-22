// The settings page's entry point: the wxp client and the theme that follows the system's.
import { createRoot } from "react-dom/client";

import "@freqlab/nova-theme/tokens.css";
import { createStandaloneClient } from "./client";
import { SettingsPage } from "./SettingsPage";
import "./style.css";

const dark = window.matchMedia("(prefers-color-scheme: dark)");
const applyTheme = () => {
  document.documentElement.dataset.theme = dark.matches ? "dark" : "light";
};
applyTheme();
dark.addEventListener("change", applyTheme);

const root = document.getElementById("root");
if (!root) throw new Error("index.html has no #root element");
createRoot(root).render(<SettingsPage client={createStandaloneClient()} />);
