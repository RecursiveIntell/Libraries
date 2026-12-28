import { useEffect, useRef } from "react";
import { listen } from "@tauri-apps/api/event";
import type { DependencyList, EventBindings } from "./types";

/**
 * Subscribe to multiple Tauri events and clean up partial subscriptions.
 *
 * Handlers are kept fresh via `bindingsRef` — re-subscription only occurs
 * when `deps` changes (bindings arrays are typically static).
 *
 * @param bindings - Object mapping event names to handler functions
 * @param deps     - Dependencies that trigger re-subscription
 */
export function useTauriEvents(
  bindings: EventBindings,
  deps: DependencyList = [],
): void {
  const bindingsRef = useRef(bindings);
  bindingsRef.current = bindings;

  useEffect(() => {
    let cancelled = false;
    const unlisteners: (() => void)[] = [];

    const release = async (unlisten: () => void) => {
      try {
        await unlisten();
      } catch (error) {
        console.error("Could not unsubscribe from Tauri events", error);
      }
    };

    const cleanup = () => {
      cancelled = true;
      for (const unlisten of unlisteners.splice(0)) {
        void release(unlisten);
      }
    };

    void Promise.all(
      Object.keys(bindingsRef.current).map(async (event) => {
        const unlisten = await listen(event, (e) => {
          if (!cancelled) {
            bindingsRef.current[event]?.(e.payload);
          }
        });

        if (cancelled) {
          await release(unlisten);
        } else {
          unlisteners.push(unlisten);
        }
      }),
    ).catch((error) => {
      if (!cancelled) {
        cleanup();
        console.error("Could not subscribe to Tauri events", error);
      }
    });

    return cleanup;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, deps);
}
