/**
 * Logs a failed call to the plugin or a failed editor action as `[nova] <what> failed:
 * <reason>`. The one place Nova reports failures it doesn't throw: fire-and-forget calls
 * and user actions whose promise nobody awaits.
 */
export function reportFailure(what: string, error: unknown): void {
  const reason = error instanceof Error ? error.message : String(error);
  console.warn(`[nova] ${what} failed: ${reason}`);
}

/**
 * A `catch` handler for an action nobody awaits (a preset that won't load, audio the
 * browser refused): the failure is logged as `what`, not left as an unhandled rejection.
 */
export function reportAs(what: string): (error: unknown) => void {
  return (error) => reportFailure(what, error);
}

/**
 * A reporter for callbacks that run many times a second (per animation frame, per signal
 * frame): the first failure of each callback is reported as `what`, its repeats aren't.
 * In a plugin every console line is a call to the host's log.
 */
export function failureReporter(what: string): (callback: object, error: unknown) => void {
  const reported = new WeakSet<object>();
  return (callback, error) => {
    if (reported.has(callback)) return;
    reported.add(callback);
    reportFailure(what, error);
  };
}
