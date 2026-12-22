// @vitest-environment happy-dom
import { fnv1a32, type GeneratedBindings, type ParamSpec } from "@freqlab/nova-core";
import { connectBrowser } from "@freqlab/nova-core/browser";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  FilmstripKnob,
  FilmstripSlider,
  filmstripFrame,
  filmstripStyle,
  ImageButton,
  ImageSwitch,
  imageFor,
  NineSlice,
  NovaProvider,
  pickImage,
  preloadImages,
  Skin,
  SkinItem,
  skinScale,
  SvgKnob,
  useSkinScale,
} from "../src";
import { nineSliceStyle } from "../src/images";

const spec = (key: string, extra: Partial<ParamSpec>): ParamSpec => ({
  key,
  id: fnv1a32(key),
  name: key,
  kind: "float",
  min: 0,
  max: 1,
  default: 0,
  unit: "",
  taper: "linear",
  skew: 1,
  precision: 2,
  choices: [],
  group: "",
  automatable: true,
  bypass: false,
  ...extra,
});
const bindings: GeneratedBindings = {
  plugin: {
    id: "com.test",
    name: "Test",
    vendor: "T",
    kind: "effect",
    stateVersion: 1,
    ui: { option: "dom", layout: "scale", size: [400, 300], allowedOrigins: [] },
  },
  params: {
    drive: spec("drive", { name: "Drive", default: 0.5 }),
    cutoff: spec("cutoff", { name: "Cutoff", min: 20, max: 20000, default: 1000, taper: "log", unit: "Hz" }),
    mode: spec("mode", { kind: "choice", max: 2, choices: ["Clean", "Warm", "Hot"], name: "Mode" }),
    bypass: spec("bypass", { kind: "bool", name: "Bypass" }),
  },
  signals: {},
};

/** The store's state for a parameter the bindings declare. */
function paramState(client: ReturnType<typeof connectBrowser>, key: string) {
  const state = client.store.getState().params[key];
  if (!state) throw new Error(`no parameter "${key}" in the store`);
  return state;
}

async function setup(ui: React.ReactNode) {
  const client = connectBrowser(bindings, { signals: [] });
  await client.ready;
  render(<NovaProvider client={client}>{ui}</NovaProvider>);
  const value = (key: string) => paramState(client, key).value;
  return { client, value };
}

afterEach(() => cleanup());

const wait = () => act(() => new Promise((resolve) => setTimeout(resolve, 20)));

describe("multi-resolution images", () => {
  const knob = { 1: "knob.png", 2: "knob@2x.png", 3: "knob@3x.png" };

  it("picks the smallest image dense enough, or the densest", () => {
    expect(imageFor(knob, 1)).toBe("knob.png");
    expect(imageFor(knob, 1.25)).toBe("knob@2x.png");
    expect(imageFor(knob, 2)).toBe("knob@2x.png");
    expect(imageFor(knob, 6)).toBe("knob@3x.png");
    expect(pickImage(knob, 2.5)).toEqual({ url: "knob@3x.png", density: 3 });
    expect(imageFor("plain.png", 3)).toBe("plain.png");
    expect(imageFor({}, 1)).toBe("");
  });
});

describe("preloading images", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("reports an image that doesn't load and still resolves, with or without decode()", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => undefined);
    vi.stubGlobal(
      "Image",
      class {
        src = "";
        decode() {
          return this.src.includes("missing") ? Promise.reject(new Error("no such file")) : Promise.resolve();
        }
      },
    );
    await expect(preloadImages(["ok-a.png", "missing-a.png"])).resolves.toBeUndefined();
    // An engine without decode(): the load and error events.
    vi.stubGlobal(
      "Image",
      class {
        onload: (() => void) | null = null;
        onerror: (() => void) | null = null;
        set src(url: string) {
          queueMicrotask(() => (url.includes("missing") ? this.onerror?.() : this.onload?.()));
        }
      },
    );
    await expect(preloadImages(["ok-b.png", "missing-b.png"])).resolves.toBeUndefined();
    expect(warn.mock.calls).toEqual([
      ["[nova] loading the image missing-a.png failed: no such file"],
      ["[nova] loading the image missing-b.png failed: the image didn't load"],
    ]);
  });
});

describe("filmstrips", () => {
  it("maps a position onto a frame, ends included", () => {
    expect(filmstripFrame(0, 128)).toBe(0);
    expect(filmstripFrame(1, 128)).toBe(127);
    expect(filmstripFrame(0.5, 101)).toBe(50);
    expect(filmstripFrame(-1, 10)).toBe(0);
    expect(filmstripFrame(2, 10)).toBe(9);
    expect(filmstripFrame(Number.NaN, 10)).toBe(0);
    expect(filmstripFrame(0.7, 1)).toBe(0);
  });

  it("positions frames in percentages so they line up at any size", () => {
    expect(filmstripStyle("k.png", 5, 0)).toMatchObject({ backgroundSize: "100% 500%", backgroundPosition: "0 0%" });
    expect(filmstripStyle("k.png", 5, 2)).toMatchObject({ backgroundPosition: "0 50%" });
    expect(filmstripStyle("k.png", 5, 4, "horizontal")).toMatchObject({
      backgroundSize: "500% 100%",
      backgroundPosition: "100% 0",
    });
    expect(filmstripStyle('we"ird.png', 2, 0).backgroundImage).toBe('url("we\\"ird.png")');
  });

  it("FilmstripKnob shows the frame for the value and edits like a knob", async () => {
    const { client, value } = await setup(<FilmstripKnob param={"drive"} src="knob.png" frames={101} width={64} />);
    const knob = screen.getByRole("slider", { name: "Drive" });
    expect(knob.dataset.frame).toBe("50");
    expect(knob.style.width).toBe("64px");
    expect(knob.style.height).toBe("64px");
    fireEvent.keyDown(knob, { key: "End" });
    fireEvent.keyUp(knob, { key: "End" });
    await wait();
    expect(value("drive")).toBe(1);
    expect(knob.dataset.frame).toBe("100");
    expect(knob.getAttribute("aria-valuetext")).toBe(paramState(client, "drive").text);
    fireEvent.doubleClick(knob);
    await wait();
    expect(value("drive")).toBe(0.5);
    client.dispose();
  });

  it("follows the parameter's taper: a log parameter's frame is its normalised position", async () => {
    const { client } = await setup(<FilmstripKnob param={"cutoff"} src="knob.png" frames={65} />);
    const knob = screen.getByRole("slider", { name: "Cutoff" });
    const normalized = paramState(client, "cutoff").normalized;
    expect(Number(knob.dataset.frame)).toBe(Math.round(normalized * 64));
    expect(normalized).toBeGreaterThan(0.5);
    client.dispose();
  });

  it("FilmstripSlider drags one pixel of travel per design pixel at the skin's scale", async () => {
    const { client, value } = await setup(
      <FilmstripSlider param={"drive"} src="fader.png" frames={64} width={40} height={200} />,
    );
    const slider = screen.getByRole("slider", { name: "Drive" });
    expect(slider.getAttribute("aria-orientation")).toBe("vertical");
    slider.setPointerCapture = () => undefined;
    fireEvent.pointerDown(slider, { button: 0, clientX: 10, clientY: 100, pointerId: 1 });
    fireEvent.pointerMove(slider, { clientX: 10, clientY: 50, pointerId: 1 });
    fireEvent.pointerUp(slider, { pointerId: 1 });
    await wait();
    // 50 px up of a 200 px fader: a quarter of the travel.
    expect(value("drive")).toBeCloseTo(0.75, 2);
    client.dispose();
  });
});

describe("sprite switches, buttons and rotating knobs", () => {
  it("ImageSwitch toggles a bool and steps through a choice", async () => {
    const { client, value } = await setup(
      <>
        <ImageSwitch param={"bypass"} src="switch.png" width={32} />
        <ImageSwitch param={"mode"} src="mode.png" width={48} height={24} />
      </>,
    );
    const toggle = screen.getByRole("switch", { name: "Bypass" });
    expect(toggle.dataset.frame).toBe("0");
    fireEvent.click(toggle);
    await wait();
    expect(value("bypass")).toBe(1);
    expect(toggle.getAttribute("aria-checked")).toBe("true");
    expect(toggle.dataset.frame).toBe("1");
    const mode = screen.getByRole("button", { name: "Mode: Clean" });
    expect(mode.style.backgroundSize).toBe("100% 300%");
    for (const expected of [1, 2, 0]) {
      fireEvent.click(mode);
      await wait();
      expect(value("mode")).toBe(expected);
    }
    client.dispose();
  });

  it("ImageButton shows its pressed frame while held and calls back on click", async () => {
    let clicks = 0;
    const { client } = await setup(
      <ImageButton src="btn.png" frames={3} label="Randomise" onClick={() => (clicks += 1)} width={40} />,
    );
    const button = screen.getByRole("button", { name: "Randomise" });
    fireEvent.pointerEnter(button);
    expect(button.dataset.frame).toBe("2");
    fireEvent.pointerDown(button);
    expect(button.dataset.frame).toBe("1");
    fireEvent.pointerUp(button);
    fireEvent.click(button);
    expect(clicks).toBe(1);
    expect(button.dataset.frame).toBe("2");
    client.dispose();
  });

  it("SvgKnob turns its pointer layer through the sweep", async () => {
    const { client } = await setup(<SvgKnob param={"drive"} src="pointer.svg" background="body.svg" width={80} />);
    const knob = screen.getByRole("slider", { name: "Drive" });
    const layers = knob.querySelectorAll("img");
    expect(layers).toHaveLength(2);
    expect(layers[1]?.getAttribute("data-angle")).toBe("0");
    fireEvent.keyDown(knob, { key: "Home" });
    fireEvent.keyUp(knob, { key: "Home" });
    await wait();
    expect(layers[1]?.style.transform).toBe("rotate(-135deg)");
    client.dispose();
  });
});

describe("skins", () => {
  it("scales a design to fit (contain) or fill (cover) its box", () => {
    expect(skinScale({ width: 800, height: 600 }, 400, 300)).toBe(2);
    expect(skinScale({ width: 800, height: 300 }, 400, 300)).toBe(1);
    expect(skinScale({ width: 800, height: 300 }, 400, 300, "cover")).toBe(2);
    expect(skinScale({ width: 0, height: 300 }, 400, 300)).toBe(1);
  });

  it("lays children out in design pixels and shows at once without images to wait for", async () => {
    const { client } = await setup(
      <Skin width={400} height={300}>
        <SkinItem x={20} y={40} width={64} height={64}>
          <FilmstripKnob param={"drive"} src={{ 1: "k.png", 2: "k@2x.png" }} frames={10} width={64} />
        </SkinItem>
      </Skin>,
    );
    const design = document.querySelector<HTMLElement>(".nova-skin-design");
    expect(design?.style.width).toBe("400px");
    expect(design?.style.visibility).toBe("");
    const item = document.querySelector<HTMLElement>(".nova-skin-item");
    expect([item?.style.left, item?.style.top]).toEqual(["20px", "40px"]);
    expect(document.querySelector(".nova-skin")?.getAttribute("data-ready")).toBe("true");
    client.dispose();
  });

  it("a slider in a skin follows the pointer at the skin's exact scale, not its image density", async () => {
    // A 480 x 360 window around a 400 x 300 design: scale 1.2, images picked for 1.5.
    const size = (name: "clientWidth" | "clientHeight", value: number) =>
      vi.spyOn(HTMLElement.prototype, name, "get").mockReturnValue(value);
    const sizes = [size("clientWidth", 480), size("clientHeight", 360)];
    function Scale() {
      return <span data-testid="scale">{useSkinScale()}</span>;
    }
    const { client, value } = await setup(
      <Skin width={400} height={300}>
        <FilmstripSlider param={"drive"} src={{ 1: "f.png", 2: "f@2x.png" }} frames={64} width={40} height={200} />
        <Scale />
      </Skin>,
    );
    expect(screen.getByTestId("scale").textContent).toBe("1.2");
    const slider = screen.getByRole("slider", { name: "Drive" });
    expect(slider.style.backgroundImage).toContain("f@2x.png");
    slider.setPointerCapture = () => undefined;
    fireEvent.pointerDown(slider, { button: 0, clientX: 10, clientY: 200, pointerId: 1 });
    // 60 screen pixels are 50 design pixels: a quarter of the 200-pixel fader.
    fireEvent.pointerMove(slider, { clientX: 10, clientY: 140, pointerId: 1 });
    fireEvent.pointerUp(slider, { pointerId: 1 });
    await wait();
    expect(value("drive")).toBeCloseTo(0.75, 5);
    for (const spy of sizes) spy.mockRestore();
    client.dispose();
  });

  it("NineSlice slices the picked image in its own pixels and borders in CSS pixels", async () => {
    expect(nineSliceStyle("panel@2x.png", 2, [8, 6, 8, 6])).toMatchObject({
      borderImageSource: 'url("panel@2x.png")',
      borderImageSlice: "16 12 16 12 fill",
      borderImageWidth: "8px 6px 8px 6px",
      borderWidth: "8px 6px 8px 6px",
    });
    const { client } = await setup(<NineSlice src="panel.png" slice={[8, 6, 8, 6]} width={200} height={100} />);
    expect(document.querySelector<HTMLElement>(".nova-nine-slice")?.style.borderImageSource).toContain("panel.png");
    client.dispose();
  });
});
