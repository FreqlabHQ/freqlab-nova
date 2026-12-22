import { useEffect, useState } from "react";

import { withClass } from "./class-name";
import { useFault, usePluginInfo } from "./hooks";

/** How long after Reload the banner waits for the restart before it says the host didn't
 * make one. Hosts restart on their next main-thread tick, well inside this. */
export const RELOAD_WAIT_MS = 3000;

/** The banner's text, for an editor in another language. */
export type FaultBannerLabels = {
  /** While the processor is stopped. */
  stopped: string;
  /** After Reload, while the restart is awaited. */
  restarting: string;
  /** When no restart came: what the user can do. */
  notRestarted: string;
  /** `notRestarted` in the standalone app, which restarts its own audio. */
  notRestartedStandalone: string;
  /** The button. */
  reload: string;
};

/** The banner's English text: what `labels` overrides. */
export const FAULT_BANNER_LABELS: FaultBannerLabels = {
  stopped: "Stopped processing after an internal error; audio muted.",
  restarting: "Restarting the plugin…",
  notRestarted: "The host didn't restart the plugin. Reopen the session, or remove the plugin and add it again.",
  notRestartedStandalone: "The plugin didn't restart. Start audio again in the audio settings, or reopen the app.",
  reload: "Reload",
};

type Phase = "stopped" | "restarting" | "notRestarted";

/**
 * Shown while the plugin's processor is stopped after an internal error (a panic): the
 * plugin outputs silence until the host restarts it. Reload asks for that restart, and the
 * banner goes once the new processor runs. Debug builds show the panic's text; release
 * builds leave it to the plugin's log.
 *
 * An alert, so screen readers announce it. Styled by `.nova-fault-banner` (nova-theme).
 */
export function FaultBanner({
  className,
  labels: labelOverrides,
}: {
  className?: string;
  labels?: Partial<FaultBannerLabels>;
}) {
  const { fault, reload } = useFault();
  const format = usePluginInfo().runtime?.pluginFormat;
  const [phase, setPhase] = useState<Phase>("stopped");
  // A fault that clears and comes back starts over.
  const [shownFault, setShownFault] = useState(fault);
  if (fault !== shownFault) {
    setShownFault(fault);
    setPhase("stopped");
  }

  useEffect(() => {
    if (phase !== "restarting") return;
    const timer = window.setTimeout(() => setPhase("notRestarted"), RELOAD_WAIT_MS);
    return () => window.clearTimeout(timer);
  }, [phase]);

  if (!fault) return null;
  const labels = { ...FAULT_BANNER_LABELS, ...labelOverrides };
  const status =
    phase === "stopped"
      ? labels.stopped
      : phase === "restarting"
        ? labels.restarting
        : format === "standalone"
          ? labels.notRestartedStandalone
          : labels.notRestarted;
  return (
    <div role="alert" className={withClass("nova-fault-banner", className)}>
      <p className="nova-fault-status">{status}</p>
      {fault.message !== null && <pre className="nova-fault-message">{fault.message}</pre>}
      <button
        type="button"
        className="nova-fault-reload"
        onClick={() => {
          setPhase("restarting");
          void reload().then((asked) => {
            if (!asked) setPhase("notRestarted");
          });
        }}
      >
        {labels.reload}
      </button>
    </div>
  );
}
