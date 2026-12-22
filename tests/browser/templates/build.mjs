// Creates a project from every template (both kinds, every editor option) with `nova new`
// and builds its editor for the "templates" browser project:
//
//   node tests/browser/templates/build.mjs [out-dir]     (default target/template-tests)
//
// Needs a built nova CLI (`cargo build -p nova_cli`; NOVA_BIN overrides the path). An
// existing project is rebuilt, not recreated.
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { resolve } from "node:path";

import { TEMPLATE_PROJECTS } from "./projects.mjs";

const root = resolve(import.meta.dirname, "../../..");
const out = resolve(root, process.argv[2] ?? "target/template-tests");
const nova = process.env.NOVA_BIN ?? resolve(root, "target/debug/nova");

for (const { name, kind, ui } of TEMPLATE_PROJECTS) {
  const dir = resolve(out, name);
  if (!existsSync(dir)) {
    execFileSync(nova, ["new", dir, "--kind", kind, "--ui", ui, "--name", `Template ${kind} ${ui}`], {
      stdio: "inherit",
    });
  }
  // Relative asset paths, so one static server can host every project under its own path.
  execFileSync("pnpm", ["exec", "vite", "build", "--base", "./", "--logLevel", "warn"], {
    cwd: resolve(dir, "src-gui"),
    stdio: "inherit",
  });
}
