// The rack's state for the UI, in a vanilla Zustand store components select from, so each
// re-renders only when the part it shows changes.
//
// The rack's commands are request and reply only (the plugin pushes nothing), so the status
// is asked for on a timer here, in one place. A reply changes the store only where it
// differs from the last one, the timer stops while the page is hidden, and a reply that
// arrives after a newer one is dropped.
import { reconcile } from "@freqlab/nova-core";
import { createStore, type StoreApi } from "zustand/vanilla";

import type { RackClient } from "./client";
import type { CatalogQuery, CatalogResult, ChainPosition, RackInfo, RackStatus } from "./types";

/** What the plugin last reported, and the last failure. */
export type RackState = {
  /** What the rack is (`null` until the plugin has answered). */
  info: RackInfo | null;
  /** The rack's status (`null` until the plugin has answered). */
  status: RackStatus | null;
  /** The last failure's message: an action that failed, or data that couldn't be loaded.
   * Cleared by the next action that succeeds. */
  failure: string | null;
  /** Bumped after every action, so views showing data the action may have changed reload it. */
  revision: number;
};

/** A rack's client, its state, and the actions over them: what a `<RackProvider>` holds. */
export type RackSession = {
  readonly client: RackClient;
  readonly store: StoreApi<RackState>;
  /** Runs an action, then refreshes the status; resolves false, with the reason in
   * `failure`, when it failed. */
  run: (action: (client: RackClient) => Promise<unknown>) => Promise<boolean>;
  /** Loads a plugin as `run` would, showing it loading (`RackStatus.loading`) at once:
   * in process the rack holds the load until the editor has drawn that. With `at`, it
   * goes into a new slot there instead (`RackClient.addSlot`), which the chain shows
   * loading. */
  pick: (plugin: { identifier: string; source?: string; name: string }, at?: ChainPosition) => Promise<boolean>;
  /** The catalog for `query`. Callers that ask for the same query while a request for it
   * is out share its reply, so two views of one catalog cost one transfer. */
  catalog: (query: CatalogQuery) => Promise<CatalogResult>;
  /** Asks the plugin for its status now. */
  refresh: () => Promise<void>;
  /** Records why something in the background failed (data a panel couldn't load). */
  fail: (error: unknown) => void;
  /** Says hello and keeps the status current until the returned function is called. */
  start: () => () => void;
};

const message = (error: unknown) => (error instanceof Error ? error.message : String(error));

export function createRackSession(client: RackClient, { pollMs = 250 }: { pollMs?: number } = {}): RackSession {
  const store = createStore<RackState>(() => ({ info: null, status: null, failure: null, revision: 0 }));
  // Requests are numbered, so a slow reply can't overwrite a newer one.
  let requested = 0;
  let shown = 0;

  const fail = (error: unknown) => {
    const failure = message(error);
    if (store.getState().failure !== failure) store.setState({ failure });
  };

  const refresh = async () => {
    const request = ++requested;
    try {
      const next = await client.status();
      if (request < shown) return;
      shown = request;
      const status = reconcile(store.getState().status, next);
      if (status !== store.getState().status) store.setState({ status });
    } catch (error) {
      fail(error);
    }
  };

  const catalogRequests = new Map<string, Promise<CatalogResult>>();

  const run: RackSession["run"] = async (action) => {
    try {
      await action(client);
      store.setState({ failure: null });
      return true;
    } catch (error) {
      fail(error);
      return false;
    } finally {
      store.setState((state) => ({ revision: state.revision + 1 }));
      await refresh();
    }
  };

  return {
    client,
    store,
    refresh,
    fail,
    catalog(query) {
      const key = JSON.stringify(query);
      let request = catalogRequests.get(key);
      if (!request) {
        request = client.catalog(query).finally(() => catalogRequests.delete(key));
        catalogRequests.set(key, request);
      }
      return request;
    },
    run,
    pick(plugin, at) {
      if (at) return run((client) => client.addSlot(at, plugin.identifier, plugin.source));
      const status = store.getState().status;
      if (status) {
        const loading = { name: plugin.name, seconds: 0, background: status.isolation !== "in-process" };
        store.setState({ status: { ...status, loading } });
      }
      return run((client) => client.load(plugin.identifier, plugin.source));
    },
    start() {
      let timer: ReturnType<typeof setInterval> | undefined;
      // One poll at a time: a plugin slower than the interval isn't asked again meanwhile.
      let polling = false;
      const poll = () => {
        if (polling) return;
        polling = true;
        void refresh().finally(() => {
          polling = false;
        });
      };
      const watch = () => {
        clearInterval(timer);
        timer = undefined;
        if (document.visibilityState === "hidden") return;
        poll();
        timer = setInterval(poll, pollMs);
      };
      client.hello().then((info) => store.setState({ info }), fail);
      watch();
      document.addEventListener("visibilitychange", watch);
      return () => {
        clearInterval(timer);
        document.removeEventListener("visibilitychange", watch);
      };
    },
  };
}
