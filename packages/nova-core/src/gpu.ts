// What the editor's GPU is, for choosing how much to draw: WebGL renderers that run on the
// CPU (blocklisted GPUs, remote desktops, VMs) and the user's reduced-motion setting.

/** True for WebGL renderers that rasterize on the CPU: SwiftShader (Chromium/WebView2),
 * llvmpipe/softpipe (Mesa), Microsoft Basic Render Driver (Windows without a GPU driver). */
export function isSoftwareRenderer(renderer: string): boolean {
  return /swiftshader|llvmpipe|softpipe|basic render driver|software rasterizer/i.test(renderer);
}

/** The GPU behind a WebGL context, as the driver names it (`UNMASKED_RENDERER_WEBGL`),
 * or the browser's generic name when that's hidden. */
export function webglRenderer(context: WebGLRenderingContext | WebGL2RenderingContext): string {
  const debug = context.getExtension("WEBGL_debug_renderer_info");
  const name: unknown = context.getParameter(debug ? debug.UNMASKED_RENDERER_WEBGL : context.RENDERER);
  return typeof name === "string" ? name : "unknown";
}

/** The media query for the user's reduced-motion setting. */
export const REDUCED_MOTION_QUERY = "(prefers-reduced-motion: reduce)";

/** The user asked the system for less motion (`prefers-reduced-motion: reduce`). */
export function prefersReducedMotion(): boolean {
  return typeof matchMedia === "function" && matchMedia(REDUCED_MOTION_QUERY).matches;
}
