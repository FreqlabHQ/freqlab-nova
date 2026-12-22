// Runs React Compiler over a package's sources as an editor's build does, for the tests
// that check every component and hook compiles. nova-r3f's and nova-host-kit's tests use
// it too.
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

import { transformSync } from "@babel/core";
import reactCompiler, { type LoggerEvent } from "babel-plugin-react-compiler";

/** Every function in the `.ts` and `.tsx` files under `dir` (a file URL) that React
 * Compiler left as written, as `file:line reason`. A function it skips runs without
 * automatic memoisation. */
export function uncompiledFunctions(dir: URL): string[] {
  const root = fileURLToPath(dir);
  const files = readdirSync(root, { recursive: true, encoding: "utf8" }).filter((file) => /\.tsx?$/.test(file));
  return files.flatMap((file) => {
    const events: LoggerEvent[] = [];
    transformSync(readFileSync(join(root, file), "utf8"), {
      filename: file,
      babelrc: false,
      configFile: false,
      parserOpts: { plugins: ["typescript", "jsx"] },
      plugins: [
        [reactCompiler, { logger: { logEvent: (_: string | null, event: LoggerEvent) => events.push(event) } }],
      ],
    });
    return events.flatMap((event) => {
      const at = `${file}:${event.kind === "Timing" ? "" : (event.fnLoc?.start.line ?? "")}`;
      switch (event.kind) {
        case "CompileError":
          return [`${at} ${event.detail.reason}`];
        case "CompileSkip":
          return [`${at} ${event.reason}`];
        case "PipelineError":
          return [`${at} ${event.data}`];
        default:
          return [];
      }
    });
  });
}
