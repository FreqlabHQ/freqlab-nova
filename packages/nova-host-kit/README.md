# @freqlab/nova-host-kit

The UI for a plugin that hosts plugins: React components over the rack commands of the
`nova_host_kit` crate.

```tsx
import { createRackClient, RackApp, RackProvider } from "@freqlab/nova-host-kit";
import "@freqlab/nova-host-kit/styles.css";

<RackProvider client={createRackClient(invoke)}>
  <RackApp />
</RackProvider>;
```

- `RackApp` is the whole rack. Its parts are exported for a product to arrange itself:
  the browser (`PluginSearch`, `PluginFilters`, `PluginList`, `PluginDetails`,
  `LoadButton`, `ScanStatus`), the panels (`RoutingMatrix`, `MacroMapper`,
  `BuildChanges`, `DiagnosticsPanel`), the chain (`ChainView`), a plugin's context menu
  (`RackMenu`, `ContextMenu`), the hosted parameters with the rack's actions for each
  (`HostedParams`, in `MacroMapper`: the same items as a plugin's menu, for plugins whose
  editors show none) and the strip (`RackStrip`, `Drawer`).
- `useRackStatus(selector)` re-renders when the selected part of the status changes;
  `useRackData` and `useCatalog` load what the status doesn't carry.
- `./mock` is an in-memory rack for a browser, tests and designing a product's UI, with a
  chain of slots, a context menu to open and a MIDI controller to move.
- `./styles.css` is the default look; theme it with the `--nhk-*` custom properties.
