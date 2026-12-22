// Builds what the site serves but doesn't keep in git, into site/public/ (git-ignored):
//
//   demos/<slug>/   each example's `nova web --wam` build (the live demos)
//   api/rust/       rustdoc for the public crates (`cargo xtask api-docs`)
//   api/ts/         TypeDoc for the @freqlab/nova-* packages
//
// Each API folder gets a search-entries.json, its items for the site search
// (theme/searchHooks.ts): scripts/api-search-rust.mjs for rustdoc, the TypeDoc plugin
// scripts/typedoc-search.mjs for TypeDoc.
//
// Usage: node scripts/build-assets.mjs [demos] [api]   (both when neither is named)
// Environment: NOVA=<path to the nova binary> (default: `cargo run -p nova_cli --`).

import { spawnSync } from "node:child_process";
import { cpSync, mkdirSync, renameSync, rmSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { writeDemoLoop } from "./demo-loop.mjs";
import { EXAMPLES } from "../config/examples.mjs";
import { writeRustSearchEntries } from "./api-search-rust.mjs";

const site = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const root = resolve(site, "..");
const publicDir = join(site, "public");
const cache = join(site, ".cache");

// TypeDoc runs through `pnpm dlx` at an exact version instead of as a workspace
// dependency: its `yaml` dependency would otherwise resolve Vite's optional peer across
// every package in the lockfile.
const TYPEDOC = ["dlx", "--package", "typedoc@0.28.20", "--package", "typescript@5.9.3", "typedoc"];

const run = (command, args, options = {}) => {
  console.log(`$ ${command} ${args.join(" ")}`);
  const result = spawnSync(command, args, { stdio: "inherit", cwd: root, ...options });
  if (result.status !== 0) {
    throw new Error(`${command} ${args[0]} failed (exit ${result.status ?? result.signal})`);
  }
  return result;
};

// Runs `command` and returns the lines it wrote to stdout; the rest goes to the terminal.
const lines = (command, args) =>
  run(command, args, { stdio: ["inherit", "pipe", "inherit"], encoding: "utf8" })
    .stdout.split("\n")
    .filter(Boolean);

const nova = (args) => {
  if (process.env.NOVA) run(process.env.NOVA, args);
  else run("cargo", ["run", "--quiet", "-p", "nova_cli", "--", ...args]);
};

// Replaces `target` with what `build(staging)` writes, so a failed build leaves the
// previous output in place.
const replace = (target, build) => {
  const staging = `${target}.staging`;
  rmSync(staging, { recursive: true, force: true });
  build(staging);
  rmSync(target, { recursive: true, force: true });
  renameSync(staging, target);
};

function buildDemos() {
  mkdirSync(cache, { recursive: true });
  const loop = join(cache, "demo-loop.wav");
  writeDemoLoop(loop);
  for (const example of EXAMPLES.filter((entry) => entry.demo)) {
    replace(join(publicDir, "demos", example.slug), (out) => {
      const args = ["web", "-p", example.package, "--wam", "--out", out];
      if (example.kind === "effect") args.push("--input", loop);
      nova(args);
    });
  }
}

function buildApi() {
  replace(join(publicDir, "api", "rust"), (out) => {
    // Which crates are public, and the features each is documented with, come from the
    // manifests' `[package.metadata.docs.rs]`; their pages are alone in the folder it
    // prints (xtask/src/api_docs.rs).
    const [docs] = lines("cargo", ["xtask", "api-docs"]);
    cpSync(docs, out, { recursive: true });
    const { count, bytes } = writeRustSearchEntries(out);
    console.log(`api/rust search entries: ${count} items, ${bytes} bytes`);
  });
  replace(join(publicDir, "api", "ts"), (out) => {
    run("pnpm", [...TYPEDOC, "--options", join(site, "typedoc.json"), "--out", out], { cwd: site });
  });
}

const wanted = new Set(process.argv.slice(2));
const all = wanted.size === 0;
if (all || wanted.has("demos")) buildDemos();
if (all || wanted.has("api")) buildApi();
console.log(`site assets in ${publicDir}`);
