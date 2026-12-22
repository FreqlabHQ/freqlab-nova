// Nova as a WebAudioModule (WAM 2.0): Gain's real DSP (WebAssembly from `nova web`, built
// in target/web-tests/gain as for web.spec.ts) loaded through the WAM SDK by a minimal
// host page (tests/browser/wam), playing a sine in real time.
import { existsSync, readFileSync } from "node:fs";
import { extname } from "node:path";
import { fileURLToPath } from "node:url";
import type { NovaWamState } from "@freqlab/nova-core/wam";
import { expect, test, type Page } from "@playwright/test";

const wasm = fileURLToPath(new URL("../../../target/web-tests/gain/plugin.wasm", import.meta.url));
const packaged = fileURLToPath(new URL("../../../target/web-tests/gain/", import.meta.url));
const types: Record<string, string> = {
  ".js": "text/javascript",
  ".wasm": "application/wasm",
  ".html": "text/html",
  ".css": "text/css",
  ".json": "application/json",
};
const synthWasm = fileURLToPath(new URL("../../../target/web-tests/synth/plugin.wasm", import.meta.url));

test.beforeEach(async ({ page }) => {
  await page.route("**/plugin.wasm", (route) =>
    route.fulfill({ body: readFileSync(wasm), contentType: "application/wasm" }),
  );
  await page.route("**/synth.wasm", (route) =>
    route.fulfill({ body: readFileSync(synthWasm), contentType: "application/wasm" }),
  );
  // The `nova web --wam` output, as a host would fetch it.
  await page.route("**/packaged/gain/**", (route) => {
    const path = new URL(route.request().url()).pathname.replace(/^\/packaged\/gain\//, "");
    const file = packaged + path;
    if (!existsSync(file)) return route.fulfill({ status: 404 });
    return route.fulfill({ body: readFileSync(file), contentType: types[extname(file)] ?? "application/octet-stream" });
  });
  await page.goto("/");
  await page.waitForFunction(() => typeof window.hostGain === "function");
});

/** The level the hosted WAM plays at. */
const peak = (page: Page) => page.evaluate(() => window.hosted!.peak());
/** What a 0.5 sine peaks at through `db` of gain. */
const sineAt = (db: number) => 0.5 * 10 ** (db / 20);

test("a WAM host plays Gain: parameters, state and descriptor", async ({ page }) => {
  const hosted = await page.evaluate(() => window.hostGain());
  expect(hosted.descriptor).toMatchObject({
    identifier: "com.freqlab.nova-gain",
    isInstrument: false,
    hasAudioInput: true,
  });
  // Plain values in the plugin's own range.
  expect(hosted.parameterInfo.gain).toMatchObject({ id: "gain", type: "float" });
  await expect.poll(() => peak(page)).toBeCloseTo(sineAt(0), 2);

  await page.evaluate(() =>
    window.hosted!.wam.audioNode.setParameterValues({ gain: { id: "gain", value: -12, normalized: false } }),
  );
  await expect.poll(() => peak(page)).toBeCloseTo(sineAt(-12), 3);
  const state = await page.evaluate(() => window.hosted!.wam.audioNode.getState() as Promise<NovaWamState>);
  expect(state.params.gain).toBe(-12);

  // A new instance from that state plays at that gain.
  await page.evaluate((restored) => window.hostGain(restored), state);
  await expect.poll(() => peak(page)).toBeCloseTo(sineAt(-12), 3);
});

test("a WAM refuses a binary message one byte over the limit and keeps playing", async ({ page }) => {
  const refusals: string[] = [];
  page.on("console", (message) => {
    if (message.text().includes("refused")) refusals.push(message.text());
  });
  await page.evaluate(() => window.hostGain());
  await expect.poll(() => peak(page)).toBeCloseTo(sineAt(0), 2);
  await page.evaluate(() => {
    const oversized = new Uint8Array(64 * 1024 + 1).fill(0xff);
    // Straight to the processor, past the engine's own check: the plugin has the last word.
    const node = window.hosted!.wam.audioNode as unknown as AudioWorkletNode;
    node.port.postMessage({ nova: "bytes", tag: 1, id: 0, bytes: oversized });
  });
  await expect
    .poll(() => refusals)
    .toEqual(["[nova] the WAM failed: a binary message of 65537 bytes was refused: it carries at most 65536"]);
  await page.evaluate(() =>
    window.hosted!.wam.audioNode.setParameterValues({ gain: { id: "gain", value: -12, normalized: false } }),
  );
  await expect.poll(() => peak(page)).toBeCloseTo(sineAt(-12), 2);
});

test("a WAM host plays the Synth from MIDI events (through the editor adapter)", async ({ page }) => {
  await page.evaluate(() => window.hostSynth());
  // Silent until a note: a fifth of a second of audio, and nothing in it.
  await page.waitForFunction(() => window.hosted!.wam.audioContext.currentTime > 0.2);
  expect(await peak(page)).toBe(0);
  await page.evaluate(() => window.hosted!.engine!.notes([{ on: true, key: 60, velocity: 0.9 }]));
  await expect.poll(() => peak(page)).toBeGreaterThan(0.05);
});

test("the packaged WAM (nova web --wam) plays, and its editor GUI follows the host both ways", async ({ page }) => {
  const loaded = await page.evaluate(() => window.hostPackaged());
  expect(loaded.descriptor).toMatchObject({ identifier: "com.freqlab.nova-gain", version: "0.1.0" });
  await expect.poll(() => peak(page)).toBeCloseTo(sineAt(0), 2);

  // The GUI: the editor page in an iframe, driving the WAM (not a DSP of its own).
  const frame = await expect
    .poll(() => page.frames().find((candidate) => candidate.url().includes("wam=1")), { timeout: 10_000 })
    .toBeTruthy()
    .then(() => page.frames().find((candidate) => candidate.url().includes("wam=1"))!);
  await frame.waitForFunction(() => window.__nova?.store.getState().ready === true);
  expect(await frame.evaluate(() => window.__novaEngine)).toBeUndefined();

  // The host changes a parameter: the editor shows it.
  await page.evaluate(() =>
    window.hosted!.wam.audioNode.setParameterValues({ gain: { id: "gain", value: -12, normalized: false } }),
  );
  await frame.waitForFunction(() => window.__nova?.store.getState().params.gain?.value === -12);

  // The editor turns the knob: the WAM's parameter and its sound follow.
  await frame.evaluate(() => window.__nova?.set("gain", -24));
  await expect
    .poll(() =>
      page.evaluate(async () => (await window.hosted!.wam.audioNode.getParameterValues(false, "gain")).gain?.value),
    )
    .toBe(-24);
  await expect.poll(() => peak(page)).toBeCloseTo(sineAt(-24), 3);

  // The host changes it again straight after: the editor follows that too.
  await frame.evaluate(() => window.__nova?.set("gain", -20));
  await page.evaluate(() =>
    window.hosted!.wam.audioNode.setParameterValues({ gain: { id: "gain", value: -3, normalized: false } }),
  );
  await frame.waitForFunction(() => window.__nova?.store.getState().params.gain?.value === -3);

  // The host restores a state: the open editor shows its parameters and its data.
  await page.evaluate(() => window.hosted!.wam.audioNode.setState({ params: { gain: -6 }, data: { scene: "b" } }));
  await frame.waitForFunction(() => {
    const state = window.__nova?.store.getState();
    return state?.params.gain?.value === -6 && state.data.scene === "b";
  });
  await expect.poll(() => peak(page)).toBeCloseTo(sineAt(-6), 3);

  // What a state lacks goes back to its default.
  await page.evaluate(() => window.hosted!.wam.audioNode.setState({ params: {}, data: {} }));
  await frame.waitForFunction(() => {
    const state = window.__nova?.store.getState();
    return state?.params.gain?.value === 0 && !("scene" in state.data);
  });
});
