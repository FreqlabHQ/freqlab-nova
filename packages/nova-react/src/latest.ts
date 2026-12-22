import { useLayoutEffect, useRef, type RefObject } from "react";

/**
 * A ref that holds the latest `value`, so a subscription made once in an effect calls the
 * current callback without resubscribing when it changes. The ref is updated after each
 * commit (not during render, which React may repeat or discard), so read it in effects and
 * event handlers, not while rendering.
 */
export function useLatest<T>(value: T): RefObject<T> {
  const ref = useRef(value);
  useLayoutEffect(() => {
    ref.current = value;
  });
  return ref;
}
