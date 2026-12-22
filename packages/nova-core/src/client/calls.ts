// Fire-and-forget calls to the plugin, under the policy `NovaClient` documents: they never
// reject, and a failure is logged with the command's name.
import type { FrontendRuntime } from "@freqlab/nova-frontend-runtime";

import { reportFailure } from "../report";

export type InvokeArgs = Parameters<FrontendRuntime["invoke"]>[1];

export type PluginCalls = {
  /**
   * Sends `command` and passes its reply to `onReply`. Resolves once it has settled and
   * never rejects for the command failing. An exception `onReply` throws is not the
   * command's failure: it rejects as itself (an editor's store listener can throw there).
   */
  notify<T = unknown>(command: string, args?: InvokeArgs, onReply?: (reply: T) => void): Promise<void>;
  /** The same policy for an operation that isn't a single command (a resize request). */
  settle<T>(what: string, operation: Promise<T>, onResult?: (result: T) => void): Promise<void>;
};

export function createPluginCalls(runtime: FrontendRuntime): PluginCalls {
  // Commands whose last call failed. Their repeats aren't reported again, so a drag against
  // a closing plugin leaves one warning, not one per frame (in a plugin every console line
  // is a call to the host's log).
  const failing = new Set<string>();

  // The two-argument `then`: only the operation's own rejection is its failure.
  const settle = <T>(what: string, operation: Promise<T>, onResult?: (result: T) => void): Promise<void> =>
    operation.then(
      (result) => {
        failing.delete(what);
        onResult?.(result);
      },
      (error: unknown) => {
        if (!failing.has(what)) reportFailure(what, error);
        failing.add(what);
      },
    );

  return {
    settle,
    // `runtime.invoke` is looked up on every call: tests and tools may replace it.
    notify: <T>(command: string, args?: InvokeArgs, onReply?: (reply: T) => void) =>
      settle(command, runtime.invoke<T>(command, args), onReply),
  };
}
