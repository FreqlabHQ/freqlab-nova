// In a browser (`pnpm dev`) an in-memory rack stands in for the plugin. Replace
// <RackApp /> with your own arrangement of the kit's components (PluginList,
// PluginDetails, LoadButton, RoutingMatrix, MacroMapper, DiagnosticsPanel, RackStrip,
// Drawer); theme it with the --nhk-* CSS custom properties.
import { isNativeHost, reportAs } from "@freqlab/nova-core";
import { createFrontendRuntime, installNativeCursorBridge } from "@freqlab/nova-frontend-runtime";
import { createRackClient, RackApp, RackProvider, type RackClient } from "@freqlab/nova-host-kit";
import "@freqlab/nova-host-kit/styles.css";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

async function connect(): Promise<RackClient> {
  if (isNativeHost()) {
    const runtime = createFrontendRuntime();
    // Some hosts don't show the page's cursors; the plugin sets them instead.
    installNativeCursorBridge({ runtime, onError: reportAs("reading the runtime context") });
    return createRackClient((command, args) => runtime.invoke(command, args));
  }
  const { createMockRackClient } = await import("@freqlab/nova-host-kit/mock");
  return createMockRackClient();
}

const root = document.getElementById("root");
if (!root) throw new Error("the rack's page has no #root element");
try {
  const client = await connect();
  createRoot(root).render(
    <StrictMode>
      <RackProvider client={client}>
        <RackApp />
      </RackProvider>
    </StrictMode>,
  );
} catch (error) {
  // Said in the page too: an empty editor wouldn't say why.
  root.textContent = `The rack's editor couldn't start: ${error instanceof Error ? error.message : String(error)}`;
  throw error;
}
