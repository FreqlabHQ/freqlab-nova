// Builds a fixture editor as a project would, for the tests that check what an editor's
// first script contains. nova-r3f's bundle test uses it too.
import { dirname } from "node:path";
import { fileURLToPath } from "node:url";

import react from "@vitejs/plugin-react";
import reactCompiler from "babel-plugin-react-compiler";
import { build } from "vite";
import { vi } from "vitest";

/** The first script's budget, minified and before compression: React, React DOM, the
 * client, the hooks and a knob, built as the templates build them (React Compiler on).
 * Raise it only for something every plugin editor needs at startup. */
export const FIRST_SCRIPT_BUDGET_BYTES = 281_000;

export type EditorBundle = {
  /** The entry chunk: what the page parses before it can paint. */
  first: string;
  /** Every chunk loaded on demand. */
  lazy: string[];
};

/** A production build of the editor whose entry is `main` (a file URL), kept in memory. */
export async function buildEditor(main: URL): Promise<EditorBundle> {
  const input = fileURLToPath(main);
  // Vite and the React plugin build for production only when NODE_ENV says so; the test
  // runner's "test" would keep development JSX and React's development build in.
  vi.stubEnv("NODE_ENV", "production");
  const result = await build({
    configFile: false,
    logLevel: "silent",
    root: dirname(input),
    mode: "production",
    // As the templates build: React Compiler memoises components and hooks.
    plugins: [react({ babel: { plugins: [reactCompiler] } })],
    build: { write: false, target: "safari15", rollupOptions: { input } },
  }).finally(() => vi.unstubAllEnvs());
  const outputs = (Array.isArray(result) ? result : [result]).flatMap((each) => ("output" in each ? each.output : []));
  const chunks = outputs.flatMap((output) => (output.type === "chunk" ? [output] : []));
  const first = chunks.find((chunk) => chunk.isEntry);
  if (!first) throw new Error(`the build of ${input} has no entry chunk`);
  return { first: first.code, lazy: chunks.filter((chunk) => !chunk.isEntry).map((chunk) => chunk.code) };
}
