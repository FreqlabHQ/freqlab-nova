// Fails when the committed ../ui/settings.html isn't what the sources build. The Rust side
// embeds that file with `include_str!`, so a stale one would ship unnoticed.
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { build } from "vite";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const committed = join(root, "..", "ui", "settings.html");
const outDir = await mkdtemp(join(tmpdir(), "nova-settings-"));

try {
  await build({ root, logLevel: "warn", build: { outDir, emptyOutDir: true } });
  const [fresh, current] = await Promise.all([
    readFile(join(outDir, "settings.html"), "utf8"),
    readFile(committed, "utf8"),
  ]);
  if (fresh !== current) {
    console.error(
      "error: crates/nova_standalone/ui/settings.html is out of date with settings-ui.\n" +
        "Rebuild and commit it: pnpm --filter nova-standalone-settings build",
    );
    process.exitCode = 1;
  }
} finally {
  await rm(outDir, { recursive: true, force: true });
}
