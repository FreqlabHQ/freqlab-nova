// The rack for every host-kit component under a <RackProvider>: the client, actions, and
// hooks that select from the rack's state (./store).
import { reconcile } from "@freqlab/nova-core";
import {
  createContext,
  type ReactNode,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useStore } from "zustand";

import type { RackClient } from "./client";
import { createRackSession, type RackSession } from "./store";
import type { CatalogQuery, CatalogResult, RackInfo, RackStatus } from "./types";

/** What `useRack` gives: the client and the actions. All of it is stable for the
 * provider's life, so reading it never re-renders a component. */
export type RackContextValue = Pick<RackSession, "client" | "run" | "pick" | "refresh">;

const RackContext = createContext<RackSession | null>(null);

/**
 * Connects the host-kit components below it to a rack through `client`. The plugin's
 * status is checked every `pollMs` milliseconds (250 by default) while the page is visible
 * (the rack's commands have no push); components re-render only when the part of it they
 * show changes.
 */
export function RackProvider({
  client,
  pollMs,
  children,
}: {
  client: RackClient;
  pollMs?: number;
  children: ReactNode;
}) {
  const session = useMemo(() => createRackSession(client, { pollMs }), [client, pollMs]);
  useEffect(() => session.start(), [session]);
  return <RackContext.Provider value={session}>{children}</RackContext.Provider>;
}

function useRackSession(): RackSession {
  const session = useContext(RackContext);
  if (!session) throw new Error("the host kit's components and hooks need a <RackProvider>");
  return session;
}

/** The rack's client, `run` for actions (a failure lands in `useRackFailure`) and `refresh`. */
export function useRack(): RackContextValue {
  return useRackSession();
}

/**
 * A part of the rack's status (`null` until the plugin has answered), re-rendering when
 * that part changes. Unchanged parts keep their identity between replies, so select the
 * object or value you show (`(status) => status?.plugin`); to pick several, wrap the
 * selector in Zustand's `useShallow`.
 */
export function useRackStatus<T>(selector: (status: RackStatus | null) => T): T {
  return useStore(useRackSession().store, (state) => selector(state.status));
}

/** What the rack is: its name, kind, macros and buses (`null` until the plugin has answered). */
export function useRackInfo(): RackInfo | null {
  return useStore(useRackSession().store, (state) => state.info);
}

/** The last failure's message (an action, or data that didn't load), or `null`. */
export function useRackFailure(): string | null {
  return useStore(useRackSession().store, (state) => state.failure);
}

/** When `useRackData` reloads, besides on mount and after every action. */
export type RackDataOptions = {
  /** Reloads when this part of the status changes (another plugin, a new build): return
   * a value compared with `===`. */
  watch?: (status: RackStatus | null) => string | number | boolean | null | undefined;
  /** Reloads when this changes: what `load` depends on (a query, say), by value. */
  key?: string | number;
  /** Reloads this often as well, while the page is visible: for readings that move on
   * their own (the processing load). */
  everyMs?: number;
};

/** What the slot holds, as one value: it changes with the plugin, its build and its state. */
export function hostedBuild(status: RackStatus | null): string | null {
  if (!status) return null;
  const { plugin, placeholder } = status;
  return [
    status.state,
    plugin?.identifier,
    plugin?.version,
    placeholder?.identifier,
    status.build,
    status.changed,
  ].join("|");
}

/**
 * Loads `load(client)` when the component mounts, after every action, and whenever `key`,
 * `watch` or `everyMs` says so. `null` until the first load; a failed load keeps the last
 * data and puts its reason in `useRackFailure`. Parts of a reply that equal the data
 * already shown keep their identity, and a reply that changes nothing doesn't re-render.
 */
export function useRackData<T>(load: (client: RackClient) => Promise<T>, options: RackDataOptions = {}): T | null {
  const { everyMs, key } = options;
  const session = useRackSession();
  const [data, setData] = useState<T | null>(null);
  const latest = useRef({ load, watch: options.watch });
  useLayoutEffect(() => {
    latest.current = { load, watch: options.watch };
  });
  useEffect(() => {
    let current = true;
    // One request at a time, so replies can't arrive out of order. A reload asked for
    // meanwhile runs when the request returns.
    let loading = false;
    let stale = false;
    const fetch = () => {
      if (loading) {
        stale = true;
        return;
      }
      loading = true;
      void latest.current
        .load(session.client)
        .then((loaded) => {
          if (current) setData((shown) => reconcile(shown, loaded));
        }, session.fail)
        .finally(() => {
          loading = false;
          const again = stale && current;
          stale = false;
          if (again) fetch();
        });
    };
    // A plugin slower than the interval isn't asked again while it answers.
    const tick = () => {
      if (!loading && document.visibilityState !== "hidden") fetch();
    };

    let watched = latest.current.watch?.(session.store.getState().status);
    const unsubscribe = session.store.subscribe((state, previous) => {
      const next = latest.current.watch?.(state.status);
      // The first status isn't news: what was asked for before it arrived is as fresh.
      const changed = previous.status !== null && next !== watched;
      watched = next;
      if (changed || state.revision !== previous.revision) fetch();
    });
    if (!everyMs || document.visibilityState !== "hidden") fetch();
    const timer = everyMs ? setInterval(tick, everyMs) : undefined;
    return () => {
      current = false;
      unsubscribe();
      clearInterval(timer);
    };
  }, [session, everyMs, key]);
  return data;
}

/** How often a running scan's finds are shown. The status says "3 of 400" four times a
 * second; the catalog, which can be thousands of entries, is asked for less often. */
const SCAN_RELOAD_MS = 1000;

/**
 * The catalog for `query`, reloaded when the query changes, after actions, once a second
 * while a scan runs and when it ends. Entries that didn't change keep their identity, and
 * components asking for the same query at the same time share one request.
 */
export function useCatalog(query: CatalogQuery): CatalogResult | null {
  const session = useRackSession();
  // The query by value: callers build a new object each render.
  const key = JSON.stringify(query);
  const scanning = useStore(session.store, (state) => state.status?.scan.running ?? false);
  return useRackData(() => session.catalog(query), {
    key,
    // A running scan's progress is left to the timer; a finished one's totals catch a scan
    // that started and ended between two looks at the status.
    watch: (status) => {
      const scan = status?.scan;
      return scan && (scan.running ? "scanning" : `${scan.done}|${scan.total}`);
    },
    everyMs: scanning ? SCAN_RELOAD_MS : undefined,
  });
}
