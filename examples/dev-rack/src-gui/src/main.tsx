// Inside the plugin the editor talks to the rack's commands. In a browser (`pnpm dev`, the
// browser tests) an in-memory rack stands in, loaded only there, and the query string sets
// it up: `?kind=instrument` or `?kind=note-effect` for the other racks, `?layout=7.1.4` for
// the main buses' layout, `?plugin=<identifier>` to start with one loaded, `?chain=<identifier>,…`
// to add more after it, and `?menu` to open a plugin's context menu.
import { isNativeHost, reportAs, SURROUND_LAYOUTS } from "@freqlab/nova-core";
import { createFrontendRuntime, installNativeCursorBridge } from "@freqlab/nova-frontend-runtime";
import { createRackClient, RackApp, RackProvider, RackSettings, type RackClient } from "@freqlab/nova-host-kit";
import "@freqlab/nova-host-kit/styles.css";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

async function connect(): Promise<RackClient> {
  if (isNativeHost()) {
    const runtime = createFrontendRuntime();
    // In a host that doesn't show the page's cursors, the plugin sets them (for the life of
    // the page, which is the editor's).
    installNativeCursorBridge({ runtime, onError: reportAs("reading the runtime context") });
    return createRackClient((command, args) => runtime.invoke(command, args));
  }
  const { createMockRackClient } = await import("@freqlab/nova-host-kit/mock");
  const params = new URLSearchParams(location.search);
  const kinds = ["effect", "instrument", "note-effect"] as const;
  const kind = kinds.find((name) => name === params.get("kind")) ?? "effect";
  const positions = SURROUND_LAYOUTS[params.get("layout") ?? ""];
  const main = positions ? { channels: positions.length, kind: "surround" as const, positions } : undefined;
  const mock = createMockRackClient({ kind, main });
  const plugin = params.get("plugin");
  if (plugin) await mock.load(plugin);
  for (const identifier of params.get("chain")?.split(",").filter(Boolean) ?? []) {
    await mock.addSlot({ step: (await mock.status()).topology?.length ?? 1 }, identifier);
  }
  if (params.has("menu")) mock.openMenu();
  return mock;
}

const root = document.getElementById("root");
if (!root) throw new Error("the rack's page has no #root element");
try {
  const client = await connect();
  createRoot(root).render(
    <StrictMode>
      <RackProvider client={client}>
        {/* A development rack: its settings can end the hosted plugin's process, to try
            crash handling. */}
        <RackApp drawers={{ settings: <RackSettings crashTest /> }} />
      </RackProvider>
    </StrictMode>,
  );
} catch (error) {
  // Said in the page too: an empty editor wouldn't say why.
  root.textContent = `The rack's editor couldn't start: ${error instanceof Error ? error.message : String(error)}`;
  throw error;
}
