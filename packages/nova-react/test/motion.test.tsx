// @vitest-environment happy-dom
import { act, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { useReducedMotion } from "../src";

function Motion() {
  return <span data-testid="motion">{useReducedMotion() ? "reduced" : "full"}</span>;
}

describe("useReducedMotion", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("follows the system setting as it changes", () => {
    let matches = true;
    const listeners = new Set<() => void>();
    vi.stubGlobal("matchMedia", (query: string) => ({
      get matches() {
        return query === "(prefers-reduced-motion: reduce)" && matches;
      },
      addEventListener: (_: string, listener: () => void) => listeners.add(listener),
      removeEventListener: (_: string, listener: () => void) => listeners.delete(listener),
    }));
    const { unmount } = render(<Motion />);
    expect(screen.getByTestId("motion").textContent).toBe("reduced");
    act(() => {
      matches = false;
      listeners.forEach((listener) => listener());
    });
    expect(screen.getByTestId("motion").textContent).toBe("full");
    unmount();
    expect(listeners.size).toBe(0);
  });
});
