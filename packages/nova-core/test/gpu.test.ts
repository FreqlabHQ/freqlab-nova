import { describe, expect, it, vi } from "vitest";
import { isSoftwareRenderer, prefersReducedMotion, webglRenderer } from "../src/gpu";

describe("the editor's GPU", () => {
  it("tells software renderers from GPUs", () => {
    for (const name of [
      "ANGLE (Google, Vulkan 1.3.0 (SwiftShader Device (Subzero) (0x0000C0DE)), SwiftShader driver)",
      "llvmpipe (LLVM 17.0.6, 256 bits)",
      "ANGLE (Microsoft, Microsoft Basic Render Driver Direct3D11 vs_5_0 ps_5_0, D3D11)",
      "softpipe",
    ]) {
      expect(isSoftwareRenderer(name), name).toBe(true);
    }
    for (const name of [
      "ANGLE (Apple, ANGLE Metal Renderer: Apple M2, Unspecified Version)",
      "ANGLE (NVIDIA, NVIDIA GeForce RTX 4060 Direct3D11 vs_5_0 ps_5_0, D3D11)",
      "Mesa Intel(R) UHD Graphics 630 (CFL GT2)",
    ]) {
      expect(isSoftwareRenderer(name), name).toBe(false);
    }
  });

  it("reads the unmasked renderer, or the generic one when it's hidden", () => {
    const withDebug = {
      RENDERER: 0x1f01,
      getExtension: () => ({ UNMASKED_RENDERER_WEBGL: 0x9246 }),
      getParameter: (parameter: number) => (parameter === 0x9246 ? "Apple M2" : "WebKit WebGL"),
    } as unknown as WebGL2RenderingContext;
    expect(webglRenderer(withDebug)).toBe("Apple M2");
    const hidden = { ...withDebug, getExtension: () => null } as unknown as WebGL2RenderingContext;
    expect(webglRenderer(hidden)).toBe("WebKit WebGL");
  });

  it("follows the reduced-motion setting", () => {
    vi.stubGlobal("matchMedia", (query: string) => ({ matches: query.includes("reduce") }));
    expect(prefersReducedMotion()).toBe(true);
    vi.stubGlobal("matchMedia", () => ({ matches: false }));
    expect(prefersReducedMotion()).toBe(false);
    vi.unstubAllGlobals();
  });
});
