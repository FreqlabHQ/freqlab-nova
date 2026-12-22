// The web build (`nova web`): the examples' real DSP, compiled to WebAssembly, running in an
// AudioWorklet behind their own editors. Build first:
//   nova web -p nova_gain --wam --out target/web-tests/gain
//   nova web -p nova_synth --out target/web-tests/synth
import { expect, test, type Page } from "@playwright/test";

const startAudio = async (page: Page, path: string) => {
  await page.goto(path);
  await page.locator(".nova-web-overlay").click();
  await page.waitForFunction(() => window.__novaEngine?.context.state === "running");
};

/** The latest value of a one-value signal the page streams, once a frame of it has come. */
const signalValue = (page: Page, key: string) =>
  page.evaluate((signal) => {
    const store = window.__nova?.signals.get(signal);
    return store?.framesReceived ? store.data[0] : undefined;
  }, key);

test("the gain DSP runs in the page: gain, bypass and signals", async ({ page }) => {
  await startAudio(page, "gain/");
  await page.evaluate(async () => {
    const engine = window.__novaEngine;
    if (!engine) throw new Error("the web build isn't running");
    const context: AudioContext = engine.context;
    const buffer = context.createBuffer(2, context.sampleRate, context.sampleRate);
    for (let channel = 0; channel < 2; channel += 1) {
      const data = buffer.getChannelData(channel);
      for (let index = 0; index < data.length; index += 1) {
        data[index] = 0.5 * Math.sin((2 * Math.PI * 441 * index) / context.sampleRate);
      }
    }
    await engine.setInput({ kind: "buffer", buffer });
  });
  const peak = () => signalValue(page, "output.peak");
  await expect.poll(peak).toBeCloseTo(0.5, 2);
  await page.evaluate(() => window.__nova?.set("gain", -12));
  // -12 dB of 0.5.
  await expect.poll(peak).toBeCloseTo(0.5 * 10 ** (-12 / 20), 2);
  await page.evaluate(() => window.__nova?.set("bypass", 1));
  await expect.poll(peak).toBeCloseTo(0.5, 2);
  // About 60 analyses a second, and they keep coming.
  await expect
    .poll(() => page.evaluate(() => window.__nova?.signals.get("output.peak").framesReceived))
    .toBeGreaterThan(80);
});

test("a binary message one byte over the limit is refused, and the DSP keeps running", async ({ page }) => {
  const refusals: string[] = [];
  page.on("console", (message) => {
    if (message.text().includes("refused")) refusals.push(message.text());
  });
  await startAudio(page, "gain/");
  const thrown = await page.evaluate(() => {
    const engine = window.__novaEngine;
    if (!engine) throw new Error("the web build isn't running");
    const oversized = new Uint8Array(64 * 1024 + 1).fill(0xff);
    // Straight to the worklet, past the engine's own check: the plugin has the last word.
    engine.node.port.postMessage({ type: "bytes", tag: 1, id: 0, bytes: oversized });
    try {
      engine.bytes?.(1, 0, oversized);
      return "";
    } catch (error) {
      return String(error);
    }
  });
  expect(thrown).toBe("RangeError: a binary message carries at most 65536 bytes");
  await expect
    .poll(() => refusals)
    .toEqual(["nova web: a binary message of 65537 bytes was refused: it carries at most 65536"]);
  // Signals still come from the DSP.
  const frames = () => page.evaluate(() => window.__nova?.signals.get("output.peak").framesReceived ?? 0);
  const before = await frames();
  await expect.poll(frames).toBeGreaterThan(before + 30);
});

test("the synth DSP plays notes from the editor", async ({ page }) => {
  await startAudio(page, "synth/");
  // The editor knows its DSP is running, not a replay.
  await expect(page.locator(".brand-version")).toHaveText("web · live DSP");
  // Signals stream only while something reads them: this test reads these itself.
  await page.evaluate(() => {
    window.__nova?.retainSignal("output.rms");
    window.__nova?.retainSignal("notes");
  });
  const rms = () => signalValue(page, "output.rms");
  await expect.poll(rms).toBe(0);
  await page.evaluate(() => window.__nova?.playNote(60, 0.9));
  await expect.poll(rms).toBeGreaterThan(0.01);
  await expect.poll(() => signalValue(page, "notes")).toBe(60);
  await page.evaluate(() => window.__nova?.releaseNote(60));
  // The release tail runs out.
  await expect.poll(rms, { timeout: 10_000 }).toBeLessThan(1e-4);
});
