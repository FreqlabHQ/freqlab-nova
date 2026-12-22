// @vitest-environment happy-dom
import { fnv1a32, type GeneratedBindings } from "@freqlab/nova-core";
import { connectBrowser } from "@freqlab/nova-core/browser";
import { bufferToBase64, encodeBatch } from "@freqlab/nova-core/testing";
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { Meter, NovaProvider, useAnimationFrame, useSignalEnvelope } from "../src";
import { stepMeter, type MeterLevel } from "../src/hooks";

const FRAME = 1 / 60;

/** Runs the ballistics at 60 frames a second for `seconds` with a constant input. */
function run(level: MeterLevel, target: number, seconds: number, options = { attack: 0.01, release: 0.3, hold: 0.5 }) {
  for (let time = 0; time < seconds - 1e-9; time += FRAME) stepMeter(level, target, FRAME, options);
}

describe("meter ballistics", () => {
  it("rises with the attack time and falls with the release time", () => {
    const level: MeterLevel = { current: 0, peak: 0, held: 0 };
    // One attack time constant covers 1 - 1/e of the step.
    stepMeter(level, 1, 0.01, { attack: 0.01, release: 0.3 });
    expect(level.current).toBeCloseTo(1 - Math.exp(-1), 9);
    run(level, 1, 0.2);
    expect(level.current).toBeGreaterThan(0.999);
    // One release time constant leaves 1/e of the way to go.
    const from = level.current;
    stepMeter(level, 0, 0.3, { attack: 0.01, release: 0.3 });
    expect(level.current).toBeCloseTo(from * Math.exp(-1), 9);
    // A time of zero jumps.
    stepMeter(level, 0.7, FRAME, { attack: 0, release: 0 });
    expect(level.current).toBe(0.7);
    stepMeter(level, 0.2, FRAME, { attack: 0, release: 0 });
    expect(level.current).toBe(0.2);
  });

  it("holds the peak, then lets it fall to the level", () => {
    const level: MeterLevel = { current: 0, peak: 0, held: 0 };
    run(level, 0.8, 0.2);
    const top = level.peak;
    expect(top).toBeGreaterThan(0.79);
    expect(top).toBe(level.current);
    // The signal stops: the level falls at once, the peak stays for the hold time.
    run(level, 0, 0.45);
    expect(level.current).toBeLessThan(0.2);
    expect(level.peak).toBe(top);
    // Past the hold it falls at the release rate, never below the level.
    run(level, 0, 0.3);
    expect(level.peak).toBeLessThan(top * 0.7);
    expect(level.peak).toBeGreaterThanOrEqual(level.current);
    run(level, 0, 3);
    expect(level.peak).toBeLessThan(0.001);
    // A louder moment takes the peak back up and restarts the hold.
    run(level, 0.5, 0.2);
    expect(level.peak).toBeGreaterThan(0.49);
    expect(level.held).toBe(0);
  });

  it("keeps moving until the level and the peak land on the signal, then rests", () => {
    const level: MeterLevel = { current: 0, peak: 0, held: 0 };
    run(level, 0.8, 0.2);
    let frames = 0;
    // Falling to silence: every frame of the fall asks for the next one.
    while (stepMeter(level, 0, FRAME)) {
      frames += 1;
      expect(frames).toBeLessThan(600);
    }
    // Rests exactly at silence (no level left hanging mid-fall), within the hold and a
    // few release times.
    expect(level.current).toBe(0);
    expect(level.peak).toBe(0);
    expect(frames * FRAME).toBeGreaterThan(0.5);
    expect(frames * FRAME).toBeLessThan(5);
    // At rest, a frame with nothing new doesn't move it.
    expect(stepMeter(level, 0, FRAME)).toBe(false);
    expect(stepMeter(level, 0, 0)).toBe(false);
    // A steady signal: rests on it once it got there.
    expect(stepMeter(level, 0.5, 0)).toBe(true);
    while (stepMeter(level, 0.5, FRAME));
    expect(level.current).toBe(0.5);
    expect(level.peak).toBe(0.5);
  });
});

describe("Meter", () => {
  afterEach(cleanup);

  const bindings: GeneratedBindings = {
    plugin: {
      id: "com.test.meter",
      name: "Meter",
      vendor: "T",
      kind: "effect",
      stateVersion: 1,
      ui: { option: "dom", size: [400, 300], allowedOrigins: [] },
    },
    params: {},
    signals: {
      "output.peak": { key: "output.peak", id: fnv1a32("output.peak"), kind: "peak", source: "output", size: 1 },
    },
  };
  // A stub engine: browser mode then streams no synthetic frames over the test's own.
  const engine = {
    connect: () => undefined,
    setParam: () => undefined,
    notes: () => undefined,
    midi: () => undefined,
    data: () => undefined,
    message: () => undefined,
  };
  const send = (sequence: number, value: number) => {
    const batch = encodeBatch([
      { id: fnv1a32("output.peak"), kind: 1, sequence, sampleRate: 48000, samplePosition: 0, data: [value] },
    ]);
    window.__novaSignals?.("base64", bufferToBase64(batch));
  };
  const wait = (ms: number) => act(() => new Promise((resolve) => setTimeout(resolve, ms)));
  /** The number in a `scaleX(…)` or `translateX(-…%)` style. */
  const amount = (element: Element | null) =>
    Number(/\(-?([\d.e-]+)/.exec((element as HTMLElement).style.transform)?.[1]);

  it("keeps a peak marker up while the bar falls, only when peakHold is set", async () => {
    const client = connectBrowser(bindings, { signals: [], engine });
    await client.ready;
    const levels: { current: number; peak: number }[] = [];
    function Probe() {
      levels.push(useSignalEnvelope("output.peak", { attack: 0, release: 0.02, hold: 10 }));
      return null;
    }
    const { container } = render(
      <NovaProvider client={client}>
        <Meter signal={"output.peak"} attack={0} release={0.02} peakHold={10} />
        <Meter signal={"output.peak"} orientation="vertical" />
        <Probe />
      </NovaProvider>,
    );
    const [held, plain] = [...container.querySelectorAll(".nova-meter")];
    expect(held?.querySelector(".nova-meter-peak")).not.toBeNull();
    expect(plain?.querySelector(".nova-meter-peak")).toBeNull();

    send(1, 0.8);
    await wait(100);
    expect(amount(held?.querySelector(".nova-meter-bar") ?? null)).toBeCloseTo(0.8, 5);
    // The marker box is slid back by what is left above the peak: 20%.
    expect(amount(held?.querySelector(".nova-meter-peak") ?? null)).toBeCloseTo(20, 3);
    expect((plain?.querySelector(".nova-meter-bar") as HTMLElement).style.transform).toMatch(/^scaleY\(/);

    send(2, 0);
    await wait(250);
    expect(amount(held?.querySelector(".nova-meter-bar") ?? null)).toBeLessThan(0.05);
    expect(amount(held?.querySelector(".nova-meter-peak") ?? null)).toBeCloseTo(20, 3);
    // The hook hands out one object for the component's life, with both readings.
    expect(new Set(levels).size).toBe(1);
    expect(levels[0]?.peak).toBeCloseTo(0.8, 5);
    expect(levels[0]?.current).toBeLessThan(0.05);
    client.dispose();
  });

  it("falls to rest, then the frame loop sleeps until a new level arrives", async () => {
    const client = connectBrowser(bindings, { signals: [], engine });
    await client.ready;
    let frames = 0;
    function Counter() {
      useAnimationFrame(() => {
        frames += 1;
      });
      return null;
    }
    const { container } = render(
      <NovaProvider client={client}>
        <Meter signal={"output.peak"} attack={0} release={0.02} />
        <Counter />
      </NovaProvider>,
    );
    const bar = () => amount(container.querySelector(".nova-meter-bar"));
    send(1, 0.8);
    await wait(100);
    expect(bar()).toBeCloseTo(0.8, 5);
    send(2, 0);
    // The fall runs to the end, the peak's hold (0.5 s) and fall included: the bar lands
    // at empty rather than stopping on the way.
    await wait(1000);
    expect(bar()).toBe(0);
    const resting = frames;
    await wait(200);
    expect(frames).toBe(resting);
    // The same level again changes nothing and wakes nothing.
    send(3, 0);
    await wait(100);
    expect(frames).toBe(resting);
    // A new level wakes it.
    send(4, 0.5);
    await wait(100);
    expect(frames).toBeGreaterThan(resting);
    expect(bar()).toBeCloseTo(0.5, 5);
    client.dispose();
  });

  it("keeps drawing every frame with frameloop always", async () => {
    const client = connectBrowser(bindings, { signals: [], engine, frameloop: "always" });
    await client.ready;
    expect(client.frameloop).toBe("always");
    let frames = 0;
    function Counter() {
      useAnimationFrame(() => {
        frames += 1;
      });
      return null;
    }
    render(
      <NovaProvider client={client}>
        <Counter />
      </NovaProvider>,
    );
    await wait(100);
    const before = frames;
    await wait(200);
    expect(frames).toBeGreaterThan(before + 3);
    client.dispose();
  });
});
