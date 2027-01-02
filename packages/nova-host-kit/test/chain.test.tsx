// @vitest-environment happy-dom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { MacroMapper, RackApp, RackProvider, type RackClient, type Step } from "../src";
import { createMockRackClient, type MockRackClient } from "../src/mock";
import { dropTarget, laneTarget, moveTarget, withoutSlot, withSlot } from "../src/topology";

afterEach(cleanup);

function renderRack(client: RackClient) {
  return render(
    <RackProvider client={client} pollMs={20}>
      <RackApp />
    </RackProvider>,
  );
}

/** Nova Gain (1), then AUDelay (2) with Dragonfly Hall Reverb (3) beside it. */
async function splitChain(): Promise<MockRackClient> {
  const client = createMockRackClient();
  await client.load("clap:com.freqlab.nova-gain");
  await client.addSlot({ step: 1 }, "au:aufx:dely:appl");
  await client.addSlot({ parallelTo: 2 }, "vst3:com.dragonfly.hall");
  return client;
}

const strip = () => screen.getByRole("group", { name: /Rack/ });

async function openChain() {
  fireEvent.click(await within(strip()).findByRole("button", { name: /^Chain/ }));
  return screen.findByRole("dialog", { name: "Chain" });
}

const chip = (within_: HTMLElement, name: string) => within(within_).getByRole("group", { name });

describe("the chain's steps", () => {
  const steps: Step[] = [{ slot: 1 }, { split: [[2, 4], [3]] }, { slot: 5 }];

  it("takes a slot out, leaving no empty lane and no split of one lane", () => {
    expect(withoutSlot(steps, 4)).toEqual([{ slot: 1 }, { split: [[2], [3]] }, { slot: 5 }]);
    expect(withoutSlot(steps, 3)).toEqual([{ slot: 1 }, { slot: 2 }, { slot: 4 }, { slot: 5 }]);
    expect(withSlot(steps, 6, { parallelTo: 5 })).toEqual([
      { slot: 1 },
      { split: [[2, 4], [3]] },
      { split: [[5], [6]] },
    ]);
    expect(withSlot(steps, 6, { lane: { split: 1, lane: 2, index: 0 } })?.[1]).toEqual({ split: [[2, 4], [3], [6]] });
    // A lane of its own just after, or just before, another slot's lane.
    expect(withSlot(steps, 6, { parallelTo: 2 })?.[1]).toEqual({ split: [[2, 4], [6], [3]] });
    expect(withSlot(steps, 6, { parallelBefore: 3 })?.[1]).toEqual({ split: [[2, 4], [6], [3]] });
    expect(withSlot(steps, 6, { parallelBefore: 1 })?.[0]).toEqual({ split: [[6], [1]] });
    expect(withSlot(steps, 6, { lane: { split: 0, lane: 0, index: 0 } })).toBeNull();
    expect(withSlot(steps, 3, { step: 0 })).toBeNull();
  });

  it("moves a slot past the step beside it, along its lane, and out of a split at its ends", () => {
    expect(moveTarget(steps, 1, "earlier")).toBeNull();
    expect(moveTarget(steps, 1, "later")).toEqual({ step: 1 });
    expect(moveTarget(steps, 5, "later")).toBeNull();
    expect(moveTarget(steps, 2, "later")).toEqual({ lane: { split: 1, lane: 0, index: 1 } });
    expect(moveTarget(steps, 4, "earlier")).toEqual({ lane: { split: 1, lane: 0, index: 0 } });
    expect(moveTarget(steps, 2, "earlier")).toEqual({ step: 1 });
    expect(moveTarget(steps, 4, "later")).toEqual({ step: 2 });
    // Without 3 the split is steps 2 and 4: after them is step 3.
    expect(moveTarget(steps, 3, "later")).toEqual({ step: 3 });
    const moved = withSlot(withoutSlot(steps, 3), 3, moveTarget(steps, 3, "later")!);
    expect(moved).toEqual([{ slot: 1 }, { slot: 2 }, { slot: 4 }, { slot: 3 }, { slot: 5 }]);
  });

  it("moves a slot in a split up or down a lane", () => {
    const layers: Step[] = [{ split: [[1], [2], [3]] }, { slot: 4 }];
    const moved = (slot: number, direction: "up" | "down") => {
      const to = laneTarget(layers, slot, direction);
      return to && withSlot(withoutSlot(layers, slot), slot, to);
    };
    expect(moved(3, "up")?.[0]).toEqual({ split: [[1], [3], [2]] });
    expect(moved(1, "down")?.[0]).toEqual({ split: [[2], [1], [3]] });
    expect(laneTarget(layers, 1, "up")).toBeNull();
    expect(laneTarget(layers, 3, "down")).toBeNull();
    expect(laneTarget(layers, 4, "up")).toBeNull();
    // Two lanes: the split goes and comes back the other way round.
    const two: Step[] = [{ split: [[1], [2]] }];
    const to = laneTarget(two, 2, "up");
    expect(to && withSlot(withoutSlot(two, 2), 2, to)).toEqual([{ split: [[2], [1]] }]);
  });

  it("drops a slot before, after, above or below another, or at the end, and knows a drop that changes nothing", () => {
    const dropped = (
      slot: number,
      target: number | "end",
      side?: "before" | "after" | "above" | "below" | "stepBefore" | "stepAfter",
    ) => {
      const to = dropTarget(steps, slot, target, side);
      return to && withSlot(withoutSlot(steps, slot), slot, to);
    };
    expect(dropped(5, 1, "before")).toEqual([{ slot: 5 }, { slot: 1 }, { split: [[2, 4], [3]] }]);
    expect(dropped(1, 4, "after")).toEqual([{ split: [[2, 4, 1], [3]] }, { slot: 5 }]);
    expect(dropped(5, 3, "below")).toEqual([{ slot: 1 }, { split: [[2, 4], [3], [5]] }]);
    expect(dropped(5, 3, "above")).toEqual([{ slot: 1 }, { split: [[2, 4], [5], [3]] }]);
    expect(dropped(1, 5, "below")).toEqual([{ split: [[2, 4], [3]] }, { split: [[5], [1]] }]);
    // Before or after the whole step a slot is in: a stack's frame, or the gap before it.
    expect(dropped(5, 2, "stepBefore")).toEqual([{ slot: 1 }, { slot: 5 }, { split: [[2, 4], [3]] }]);
    expect(dropped(1, 3, "stepAfter")).toEqual([{ split: [[2, 4], [3]] }, { slot: 1 }, { slot: 5 }]);
    expect(dropTarget(steps, 1, 2, "stepBefore")).toBeNull();
    // Out of a split of two lanes: the other lane's slot becomes a step.
    expect(dropped(3, "end")).toEqual([{ slot: 1 }, { slot: 2 }, { slot: 4 }, { slot: 5 }, { slot: 3 }]);
    // Before a slot in a lane is into that lane.
    expect(dropped(1, 2, "before")).toEqual([{ split: [[1, 2, 4], [3]] }, { slot: 5 }]);
    // Nothing moves: onto itself, just before the slot it is before, at the end when last.
    expect(dropTarget(steps, 1, 1)).toBeNull();
    expect(dropTarget(steps, 2, 4, "before")).toBeNull();
    expect(dropTarget(steps, 5, "end")).toBeNull();
    expect(dropTarget(steps, 1, 9)).toBeNull();
  });
});

describe("the chain view", () => {
  it("keeps a rack with one slot as it was, with a chain button and no count", async () => {
    const client = createMockRackClient();
    await client.load("clap:com.freqlab.nova-gain");
    renderRack(client);
    const button = await within(strip()).findByRole("button", { name: "Chain" });
    expect(button.textContent).toBe("");
    const chain = await openChain();
    expect(within(chain).getAllByRole("group")).toHaveLength(1);
    expect(within(chain).queryByRole("list", { name: "Parallel lanes" })).toBeNull();
  });

  it("shows the chain left to right with a split's lanes, the selected slot, and selects one", async () => {
    const client = await splitChain();
    const select = vi.spyOn(client, "selectSlot");
    renderRack(client);
    await within(strip()).findByRole("button", { name: "Chain: 3 slots" });
    const chain = await openChain();
    const steps = within(chain).getByRole("list", { name: "Chain" });
    // Two steps and the add button.
    expect(steps.children).toHaveLength(3);
    const lanes = within(chain).getByRole("list", { name: "Parallel lanes" });
    expect(within(within(lanes).getByRole("list", { name: "Lane 1" })).getByText("AUDelay")).toBeTruthy();
    expect(within(within(lanes).getByRole("list", { name: "Lane 2" })).getByText("Dragonfly Hall Reverb")).toBeTruthy();
    // The slot added last is selected, and the strip names it.
    const hall = chip(chain, "Dragonfly Hall Reverb");
    expect(
      within(hall)
        .getByRole("button", { name: /^Dragonfly Hall Reverb/ })
        .getAttribute("aria-current"),
    ).toBe("true");
    await within(strip()).findByRole("button", { name: /Dragonfly Hall Reverb/ });

    fireEvent.click(within(chip(chain, "Nova Gain")).getByRole("button", { name: /^Nova Gain/ }));
    await waitFor(() => expect(select).toHaveBeenCalledWith(1));
    await within(strip()).findByRole("button", { name: /Nova Gain/ });
    await waitFor(() =>
      expect(
        within(chip(chain, "Nova Gain"))
          .getByRole("button", { name: /^Nova Gain/ })
          .getAttribute("aria-current"),
      ).toBe("true"),
    );
  });

  it("drags a slot onto another's side or middle, showing where it lands, and moves it there", async () => {
    const client = await splitChain();
    const move = vi.spyOn(client, "moveSlot");
    renderRack(client);
    const chain = await openChain();
    const hall = chip(chain, "Dragonfly Hall Reverb");
    // The pointer is over the Hall's chip, 100 px wide: x 80 is its right third.
    vi.spyOn(hall, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 100, 40));
    const under = vi.spyOn(document, "elementFromPoint").mockReturnValue(hall);
    const grip = within(chip(chain, "Nova Gain")).getByRole("button", { name: "Drag Nova Gain" });
    fireEvent.pointerDown(grip, { button: 0, pointerId: 1, clientX: 5, clientY: 5 });
    fireEvent.pointerMove(grip, { pointerId: 1, clientX: 80, clientY: 10 });
    await waitFor(() => expect(chip(chain, "Dragonfly Hall Reverb").dataset.landing).toBe("after"));
    expect(chip(chain, "Nova Gain").dataset.dragging).toBe("true");
    fireEvent.pointerUp(grip, { pointerId: 1, clientX: 80, clientY: 10 });
    // Without Gain the split is the first step: after the Hall is its lane, index 1.
    await waitFor(() => expect(move).toHaveBeenCalledWith(1, { lane: { split: 0, lane: 1, index: 1 } }));
    await waitFor(() => expect(chip(chain, "Dragonfly Hall Reverb").dataset.landing).toBeUndefined());
    // Escape gives a drag up.
    const delay = within(chip(chain, "AUDelay")).getByRole("button", { name: "Drag AUDelay" });
    fireEvent.pointerDown(delay, { button: 0, pointerId: 2, clientX: 5, clientY: 5 });
    fireEvent.pointerMove(delay, { pointerId: 2, clientX: 50, clientY: 10 });
    fireEvent.keyDown(delay, { key: "Escape" });
    under.mockReturnValue(null);
    fireEvent.pointerUp(delay, { pointerId: 2, clientX: 50, clientY: 10 });
    expect(move).toHaveBeenCalledTimes(1);
    under.mockRestore();
  });

  it("cancels a slot's load from its chip, whichever slot is shown", async () => {
    const client = await splitChain();
    const cancel = vi.spyOn(client, "cancelLoad");
    client.startLoading(1, "Nova Synth");
    renderRack(client);
    const chain = await openChain();
    const gain = chip(chain, "Nova Gain");
    fireEvent.click(await within(gain).findByRole("button", { name: "Cancel loading Nova Synth" }));
    await waitFor(() => expect(cancel).toHaveBeenCalledWith(1));
    await waitFor(() =>
      expect(within(chip(chain, "Nova Gain")).queryByRole("button", { name: /^Cancel loading/ })).toBeNull(),
    );
  });

  it("bypasses, solos, mixes, moves and removes slots, dimming what isn't heard", async () => {
    const client = await splitChain();
    const mix = vi.spyOn(client, "setSlotMix");
    const move = vi.spyOn(client, "moveSlot");
    renderRack(client);
    const chain = await openChain();

    fireEvent.click(within(chip(chain, "Nova Gain")).getByRole("button", { name: "Bypass Nova Gain" }));
    await waitFor(() => expect(chip(chain, "Nova Gain").dataset.dimmed).toBe("true"));
    // Solo in one lane leaves the other lane out.
    fireEvent.click(within(chip(chain, "AUDelay")).getByRole("button", { name: "Solo AUDelay" }));
    await waitFor(() => expect(chip(chain, "Dragonfly Hall Reverb").dataset.dimmed).toBe("true"));
    expect(chip(chain, "AUDelay").dataset.dimmed).toBeUndefined();

    fireEvent.change(within(chip(chain, "AUDelay")).getByRole("slider", { name: "Mix of AUDelay" }), {
      target: { value: "40" },
    });
    await waitFor(() => expect(mix).toHaveBeenCalledWith(2, 0.4));
    await waitFor(async () => expect((await client.status()).slots?.find((slot) => slot.id === 2)?.mix).toBe(0.4));

    expect(
      within(chip(chain, "Nova Gain")).getByRole<HTMLButtonElement>("button", { name: "Move Nova Gain earlier" })
        .disabled,
    ).toBe(true);
    fireEvent.click(within(chip(chain, "Nova Gain")).getByRole("button", { name: "Move Nova Gain later" }));
    await waitFor(() => expect(move).toHaveBeenCalledWith(1, { step: 1 }));
    await waitFor(async () => expect((await client.status()).topology?.[1]).toEqual({ slot: 1 }));

    fireEvent.click(within(chip(chain, "AUDelay")).getByRole("button", { name: "Remove AUDelay" }));
    await waitFor(() => expect(within(chain).queryByRole("group", { name: "AUDelay" })).toBeNull());
    // The split is gone with its lane.
    expect(within(chain).queryByRole("list", { name: "Parallel lanes" })).toBeNull();
    expect((await client.status()).topology).toEqual([{ slot: 3 }, { slot: 1 }]);
  });

  it("adds a plugin at the end through the browser, and goes back to the chain", async () => {
    const client = createMockRackClient();
    await client.load("clap:com.freqlab.nova-gain");
    const add = vi.spyOn(client, "addSlot");
    renderRack(client);
    let chain = await openChain();
    fireEvent.click(within(chain).getByRole("button", { name: "Add a plugin at the end" }));
    const browser = await screen.findByRole("dialog", { name: "Add a plugin" });
    fireEvent.click(await within(browser).findByText("AUDelay"));
    fireEvent.click(within(browser).getByRole("button", { name: "Add" }));
    await waitFor(() => expect(add).toHaveBeenCalledWith({ step: 1 }, "au:aufx:dely:appl", "Installed"));
    chain = await screen.findByRole("dialog", { name: "Chain" });
    await within(chain).findByRole("group", { name: "AUDelay" });
    expect(within(chain).getByRole("group", { name: "Nova Gain" })).toBeTruthy();
    // The add went to a new slot, not into the selected one.
    expect((await client.status()).slots?.map((slot) => slot.plugin?.name)).toEqual(["Nova Gain", "AUDelay"]);
  });

  it("adds a plugin in parallel to a slot", async () => {
    const client = createMockRackClient();
    await client.load("clap:com.freqlab.nova-gain");
    const add = vi.spyOn(client, "addSlot");
    renderRack(client);
    const chain = await openChain();
    fireEvent.click(within(chain).getByRole("button", { name: "Add in parallel to Nova Gain" }));
    const browser = await screen.findByRole("dialog", { name: "Add a plugin" });
    const row = await within(browser).findByRole("option", { name: /Dragonfly Hall Reverb/ });
    fireEvent.keyDown(row, { key: "Enter" });
    await waitFor(() => expect(add).toHaveBeenCalledWith({ parallelTo: 1 }, "vst3:com.dragonfly.hall", "Installed"));
    const lanes = await within(await screen.findByRole("dialog", { name: "Chain" })).findByRole("list", {
      name: "Parallel lanes",
    });
    expect(
      within(lanes)
        .getAllByRole("group")
        .map((group) => group.getAttribute("aria-label")),
    ).toEqual(["Nova Gain", "Dragonfly Hall Reverb"]);
  });

  it("layers an instrument added to an instrument rack, and offers no move it would refuse", async () => {
    const mock = createMockRackClient({ kind: "instrument" });
    await mock.load("clap:com.surge.xt");
    let chainError: string | null = null;
    const client: RackClient = { ...mock, status: async () => ({ ...(await mock.status()), chainError }) };
    const move = vi.spyOn(client, "moveSlot");
    renderRack(client);
    let chain = await openChain();
    // The browser opens on instruments; one added at the end goes beside the first.
    fireEvent.click(within(chain).getByRole("button", { name: "Add a plugin at the end" }));
    const browser = await screen.findByRole("dialog", { name: "Add a plugin" });
    expect(within(browser).getByRole("button", { name: "Instruments" }).getAttribute("aria-pressed")).toBe("true");
    fireEvent.keyDown(await within(browser).findByRole("option", { name: /Nova Synth/ }), { key: "Enter" });
    chain = await screen.findByRole("dialog", { name: "Chain" });
    const lanes = await within(chain).findByRole("list", { name: "Parallel lanes" });
    expect(
      within(lanes)
        .getAllByRole("group")
        .map((group) => group.getAttribute("aria-label")),
    ).toEqual(["Surge XT", "Nova Synth"]);
    // A lane takes a plugin at its end: an effect on that layer alone.
    const addToLane = vi.spyOn(client, "addSlot");
    fireEvent.click(within(lanes).getByRole("button", { name: "Add a plugin at the end of lane 2" }));
    const laneBrowser = await screen.findByRole("dialog", { name: "Add a plugin" });
    fireEvent.click(within(laneBrowser).getByRole("button", { name: "Instruments" }));
    fireEvent.click(within(laneBrowser).getByRole("button", { name: "Effects" }));
    const [laneGain] = await within(laneBrowser).findAllByRole("option", { name: /Nova Gain/ });
    if (!laneGain) throw new Error("no Nova Gain to add");
    fireEvent.keyDown(laneGain, { key: "Enter" });
    await waitFor(() => expect(addToLane).toHaveBeenCalled());
    expect(addToLane.mock.calls[0]?.[0]).toEqual({ lane: { split: 0, lane: 1, index: 1 } });
    fireEvent.click(
      await within(await screen.findByRole("dialog", { name: "Chain" })).findByRole("button", {
        name: "Remove Nova Gain",
      }),
    );
    await waitFor(() => expect(screen.queryByRole("group", { name: "Nova Gain" })).toBeNull());
    // Layers reorder up and down their lanes.
    fireEvent.click(
      within(screen.getByRole("list", { name: "Parallel lanes" })).getByRole("button", {
        name: "Move Nova Synth up a lane",
      }),
    );
    await waitFor(() =>
      expect(
        within(screen.getByRole("list", { name: "Parallel lanes" }))
          .getAllByRole("group")
          .map((group) => group.getAttribute("aria-label")),
      ).toEqual(["Nova Synth", "Surge XT"]),
    );
    chain = await screen.findByRole("dialog", { name: "Chain" });

    // An effect after them can't move before an instrument.
    fireEvent.click(within(chain).getByRole("button", { name: "Add a plugin at the end" }));
    const effects = await screen.findByRole("dialog", { name: "Add a plugin" });
    fireEvent.click(within(effects).getByRole("button", { name: "Instruments" }));
    fireEvent.click(within(effects).getByRole("button", { name: "Effects" }));
    const [gainOption] = await within(effects).findAllByRole("option", { name: /Nova Gain/ });
    if (!gainOption) throw new Error("no Nova Gain to add");
    fireEvent.keyDown(gainOption, { key: "Enter" });
    chain = await screen.findByRole("dialog", { name: "Chain" });
    const gain = await within(chain).findByRole("group", { name: "Nova Gain" });
    const earlier = within(gain).getByRole<HTMLButtonElement>("button", { name: /earlier/i });
    expect(earlier.disabled).toBe(true);
    const moves = move.mock.calls.length;
    fireEvent.click(earlier);
    expect(move).toHaveBeenCalledTimes(moves);

    // Why a slot's plugin didn't load shows in the chain.
    chainError = "Big Synth didn't load: the file is damaged";
    fireEvent.click(within(strip()).getByRole("button", { name: /^Chain/ }));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Chain" })).toBeNull());
    chain = await openChain();
    expect((await within(chain).findByRole("alert")).textContent).toBe(chainError);
  });
});

describe("a plugin's context menu", () => {
  async function withMenu() {
    const client = createMockRackClient();
    await client.load("clap:com.freqlab.nova-gain");
    client.openMenu();
    const choose = vi.spyOn(client, "chooseMenuItem");
    const setDrawer = vi.spyOn(client, "setDrawer");
    renderRack(client);
    const menu = await screen.findByRole("menu", { name: "Context menu" });
    return { client, choose, setDrawer, menu };
  }

  it("opens under where the plugin was clicked when its editor is embedded", async () => {
    const client = createMockRackClient();
    await client.load("clap:com.freqlab.nova-gain");
    client.openMenu();
    const status = await client.status();
    if (!status.menu) throw new Error("no menu");
    client.openMenu({ ...status.menu, x: 120 });
    renderRack(client);
    const menu = await screen.findByRole("menu", { name: "Context menu" });
    const root = menu.closest<HTMLElement>(".nhk-menu");
    expect(root?.style.left).toMatch(/^\d+px$/);
    expect(Number.parseInt(root?.style.left ?? "0")).toBeGreaterThanOrEqual(8);
  });

  it("lists the rack's items, then the plugin's, with titles, checks and disabled items", async () => {
    const { menu, setDrawer } = await withMenu();
    expect(menu.textContent).toContain("Tone");
    const items = [...menu.querySelectorAll('[role="menuitem"], [role="menuitemcheckbox"]')];
    expect(items.map((item) => item.textContent)).toEqual([
      "Map to macro›",
      "Learn MIDI controller",
      "Remove mapping",
      "Reset to default",
      "✓Fine adjust",
      "Copy value",
    ]);
    expect(within(menu).getAllByRole("separator")).toHaveLength(2);
    expect(within(menu).getByRole("menuitemcheckbox", { name: "Fine adjust" }).getAttribute("aria-checked")).toBe(
      "true",
    );
    expect(within(menu).getByRole<HTMLButtonElement>("menuitem", { name: "Remove mapping" }).disabled).toBe(true);
    // The keyboard starts on the first item; the menu covers the hosted editor.
    expect(document.activeElement).toBe(items[0]);
    await waitFor(() => expect(setDrawer).toHaveBeenLastCalledWith(true));
  });

  it("opens a submenu from the keyboard and chooses from it", async () => {
    const { client, choose, menu } = await withMenu();
    const submenu = within(menu).getByRole("menuitem", { name: "Map to macro" });
    fireEvent.keyDown(submenu, { key: "ArrowDown" });
    expect(document.activeElement?.textContent).toBe("Learn MIDI controller");
    // Past the disabled item, and round from the last to the first.
    fireEvent.keyDown(document.activeElement!, { key: "ArrowDown" });
    expect(document.activeElement?.textContent).toBe("Reset to default");
    fireEvent.keyDown(document.activeElement!, { key: "End" });
    fireEvent.keyDown(document.activeElement!, { key: "ArrowDown" });
    expect(document.activeElement).toBe(submenu);

    fireEvent.keyDown(submenu, { key: "ArrowRight" });
    const macros = await screen.findByRole("menu", { name: "Map to macro" });
    expect(submenu.getAttribute("aria-expanded")).toBe("true");
    expect(document.activeElement?.textContent).toBe("Macro 1");
    fireEvent.keyDown(document.activeElement!, { key: "ArrowLeft" });
    await waitFor(() => expect(screen.queryByRole("menu", { name: "Map to macro" })).toBeNull());
    expect(document.activeElement).toBe(submenu);
    expect(macros.isConnected).toBe(false);

    fireEvent.click(submenu);
    const opened = await screen.findByRole("menu", { name: "Map to macro" });
    fireEvent.click(within(opened).getByRole("menuitem", { name: "Macro 2" }));
    await waitFor(() => expect(choose).toHaveBeenCalledWith({ Host: 1 }));
    await waitFor(() => expect(screen.queryByRole("menu")).toBeNull());
    expect((await client.macros()).macros[1]?.paramName).toBe("Tone");
  });

  it("sends the plugin's own items as the plugin's", async () => {
    const { choose, menu } = await withMenu();
    fireEvent.click(within(menu).getByRole("menuitemcheckbox", { name: "Fine adjust" }));
    await waitFor(() => expect(choose).toHaveBeenCalledWith({ Plugin: 2 }));
  });

  it("closes without a choice on Escape, leaving a drawer open behind it", async () => {
    const client = createMockRackClient();
    const choose = vi.spyOn(client, "chooseMenuItem");
    renderRack(client);
    fireEvent.click(await screen.findByRole("button", { name: "Diagnostics" }));
    await screen.findByRole("dialog", { name: "Diagnostics" });
    act(() => client.openMenu());
    const menu = await screen.findByRole("menu", { name: "Context menu" });
    fireEvent.keyDown(within(menu).getByRole("menuitem", { name: "Map to macro" }), { key: "Escape" });
    await waitFor(() => expect(choose).toHaveBeenCalledWith("Dismissed"));
    await waitFor(() => expect(screen.queryByRole("menu")).toBeNull());
    expect(screen.getByRole("dialog", { name: "Diagnostics" })).toBeTruthy();
  });

  it("closes without a choice on a click outside it", async () => {
    const { choose, setDrawer } = await withMenu();
    fireEvent.pointerDown(document.body);
    await waitFor(() => expect(choose).toHaveBeenCalledWith("Dismissed"));
    await waitFor(() => expect(screen.queryByRole("menu")).toBeNull());
    await waitFor(() => expect(setDrawer).toHaveBeenLastCalledWith(false));
  });
});

describe("MIDI learn", () => {
  it("learns a controller for a macro, shows it, cancels and forgets", async () => {
    const client = createMockRackClient();
    await client.load("clap:com.freqlab.nova-gain");
    const learn = vi.spyOn(client, "learnMidi");
    const cancel = vi.spyOn(client, "cancelLearn");
    const forget = vi.spyOn(client, "forgetMidi");
    render(
      <RackProvider client={client} pollMs={20}>
        <MacroMapper everyMs={1000} />
      </RackProvider>,
    );
    fireEvent.click(await screen.findByRole("button", { name: "Learn MIDI for macro 3" }));
    await waitFor(() => expect(learn).toHaveBeenCalledWith(2));
    expect((await screen.findByRole("status")).textContent).toContain("Learning");
    fireEvent.click(screen.getByRole("button", { name: "Stop learning macro 3" }));
    await waitFor(() => expect(cancel).toHaveBeenCalled());
    await screen.findByRole("button", { name: "Learn MIDI for macro 3" });

    fireEvent.click(screen.getByRole("button", { name: "Learn MIDI for macro 3" }));
    await screen.findByRole("status");
    act(() => client.moveController(2, 74));
    // Channels from 1, as the user knows them.
    expect((await screen.findByLabelText("Macro 3 MIDI")).textContent).toBe("CC 74 · ch 3");
    expect(screen.queryByRole("status")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Forget MIDI for macro 3" }));
    await waitFor(() => expect(forget).toHaveBeenCalledWith(2));
    await waitFor(() => expect(screen.queryByLabelText("Macro 3 MIDI")).toBeNull());
  });

  it("learns from the context menu's rack item", async () => {
    const client = createMockRackClient();
    await client.load("clap:com.freqlab.nova-gain");
    client.openMenu();
    renderRack(client);
    const menu = await screen.findByRole("menu", { name: "Context menu" });
    fireEvent.click(within(menu).getByRole("menuitem", { name: "Learn MIDI controller" }));
    fireEvent.click(await screen.findByRole("button", { name: "Macros" }));
    // Macro 3 drives Tone, the menu's parameter.
    await screen.findByRole("button", { name: "Stop learning macro 3" });
  });
});
