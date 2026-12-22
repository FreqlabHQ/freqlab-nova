import { defineConfig } from "vite";

// Serves the WAM host page; the repo root is allowed so it can import an example's
// generated bindings.
export default defineConfig({
  root: __dirname,
  server: { fs: { allow: ["../../.."] } },
  // ES2022 keeps class fields as they are: the WAM SDK stringifies its worklet code, and
  // esbuild's lowered fields call helpers the worklet doesn't have.
  build: { target: "es2022" },
  optimizeDeps: { esbuildOptions: { target: "es2022" } },
});
