// The rack's chain: its slots left to right, a split's lanes stacked, each slot a chip
// that shows it in the editor, with its bypass, solo, mix, moves, remove, and an add in
// parallel beside it.
import { memo, useCallback, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { useShallow } from "zustand/react/shallow";

import { useRack, useRackFailure, useRackStatus } from "./context";
import {
  AddIcon,
  BypassIcon,
  CloseIcon,
  DownIcon,
  EarlierIcon,
  GripIcon,
  LaterIcon,
  ParallelIcon,
  UpIcon,
} from "./icons";
import { type DropSide, dropTarget, keepsSourcesFirst, laneTarget, moveTarget } from "./topology";
import type { ChainPosition, RackStatus, SlotId, SlotRole, SlotStatus, Step } from "./types";

/** Asks for a plugin to add at `at`, in a slot of `role` (the browser offers instruments
 * for a source, else processors). */
export type AddToChain = (at: ChainPosition, role: SlotRole) => void;

/** A slot's name: its plugin's, the missing plugin's, the one loading, or "Empty". */
export function slotName(slot: SlotStatus): string {
  return slot.plugin?.name ?? slot.placeholder?.name ?? slot.loading?.name ?? "Empty";
}

/** What a slot is doing, in a word or two, when it isn't simply playing or empty. */
export function slotState(slot: SlotStatus): string | null {
  if (slot.loading) return `Loading ${slot.loading.name}…`;
  if (slot.crash) return "Crashed";
  if (slot.placeholder) return "Missing";
  if (slot.error) return "Error";
  if (slot.state === "standby") return "Standby";
  if (slot.state === "reloading") return "Reloading…";
  return null;
}

/** A slot's light: as the strip's, for one slot. */
function slotLevel(slot: SlotStatus): "ok" | "warn" | "error" | "empty" {
  if (slot.crash || slot.error) return "error";
  if (slot.placeholder || slot.loading || slot.state === "standby" || slot.state === "reloading") return "warn";
  return slot.plugin ? "ok" : "empty";
}

/** Why a slot's light is what it is, for its tooltip. */
function slotReason(slot: SlotStatus): string {
  return slot.crash ?? slot.error ?? slot.placeholder?.reason ?? slotState(slot) ?? (slot.plugin ? "Running" : "Empty");
}

/** Where a dragged slot would land: on a slot (before, beside or after it) or at the end. */
type Landing = { target: SlotId | "end"; side: DropSide };

/** Whether the rack takes slot `slot` moved to `to`. */
type Allows = (slot: SlotId, to: ChainPosition) => boolean;

/** A slot being dragged, and where it would land now. */
type Drag = { slot: SlotId; landing: Landing | null };

/** What a grip needs of the drag: its pointer handlers, for one slot. */
type Grip = (slot: SlotId) => {
  onPointerDown(event: ReactPointerEvent<HTMLElement>): void;
  onPointerMove(event: ReactPointerEvent<HTMLElement>): void;
  onPointerUp(event: ReactPointerEvent<HTMLElement>): void;
  onLostPointerCapture(): void;
  onKeyDown(event: React.KeyboardEvent<HTMLElement>): void;
};

/** What is under the pointer: a slot's chip (its left third is before it, its right third
 * after it, the middle a lane of its own above or below the slot's, by which half) or the
 * chain's end. */
function landingAt(x: number, y: number): Landing | null {
  const element = document.elementFromPoint(x, y);
  if (element?.closest("[data-chain-end]")) return { target: "end", side: "before" };
  const chip = element?.closest<HTMLElement>("[data-slot-id]");
  if (!chip) return stepLandingAt(element, x);
  const rect = chip.getBoundingClientRect();
  const across = rect.width > 0 ? (x - rect.left) / rect.width : 0.5;
  const down = rect.height > 0 ? (y - rect.top) / rect.height : 1;
  const side: DropSide = across < 1 / 3 ? "before" : across > 2 / 3 ? "after" : down < 0.5 ? "above" : "below";
  return { target: Number(chip.dataset.slotId), side };
}

/** Off the chips: a step's frame (a split's dashed box) puts the slot before or after the
 * whole step, by which half; the gap between two steps puts it before the later one. */
function stepLandingAt(element: Element | null, x: number): Landing | null {
  const step = element?.closest<HTMLElement>("[data-step-anchor]");
  if (step) {
    const rect = step.getBoundingClientRect();
    const side: DropSide = x < rect.left + rect.width / 2 ? "stepBefore" : "stepAfter";
    return { target: Number(step.dataset.stepAnchor), side };
  }
  const chain = element?.closest<HTMLElement>(".nhk-chain");
  if (!chain) return null;
  for (const each of chain.querySelectorAll<HTMLElement>(":scope > [data-step-anchor]")) {
    if (x < each.getBoundingClientRect().left) return { target: Number(each.dataset.stepAnchor), side: "stepBefore" };
  }
  return chain.querySelector("[data-chain-end]") ? { target: "end", side: "before" } : null;
}

/** Dragging slots by their grips: the pointer is captured, the chip under it shows where
 * the slot would land, and letting go moves it there (Escape, or losing the pointer, gives
 * up). The move buttons do the same from the keyboard. */
function useSlotDrag(steps: Step[], allows: Allows) {
  const { run } = useRack();
  const [drag, setDrag] = useState<Drag | null>(null);
  const current = useRef<Drag | null>(null);
  const update = (next: Drag | null) => {
    current.current = next;
    setDrag(next);
  };
  const grip: Grip = useCallback(
    (slot) => ({
      onPointerDown: (event) => {
        if (event.button !== 0) return;
        event.currentTarget.setPointerCapture?.(event.pointerId);
        update({ slot, landing: null });
      },
      onPointerMove: (event) => {
        if (current.current?.slot !== slot) return;
        update({ slot, landing: landingAt(event.clientX, event.clientY) });
      },
      onPointerUp: (event) => {
        const dragged = current.current;
        update(null);
        if (dragged?.slot !== slot) return;
        const landing = landingAt(event.clientX, event.clientY) ?? dragged.landing;
        const to = landing && dropTarget(steps, slot, landing.target, landing.side);
        if (to && allows(slot, to)) void run((client) => client.moveSlot(slot, to));
      },
      onLostPointerCapture: () => {
        if (current.current?.slot === slot) update(null);
      },
      onKeyDown: (event) => {
        if (event.key === "Escape" && current.current) {
          event.stopPropagation();
          update(null);
        }
      },
    }),
    [run, steps, allows],
  );
  /** Where slot `id` would take the dragged one, when it would move it at all. */
  const landing = (id: SlotId | "end", step: boolean): DropSide | undefined => {
    const at = drag?.landing;
    if (!drag || !at || at.target !== id || (at.side === "stepBefore" || at.side === "stepAfter") !== step) {
      return undefined;
    }
    const to = dropTarget(steps, drag.slot, at.target, at.side);
    return to && allows(drag.slot, to) ? at.side : undefined;
  };
  /** Where a drop on slot `id` (or the end) would take the dragged one. */
  const landingOn = (id: SlotId | "end") => landing(id, false);
  /** Where a drop before or after the step `anchor` starts would take it. */
  const stepLandingOn = (anchor: SlotId) => landing(anchor, true);
  return { dragging: drag?.slot ?? null, grip, landingOn, stepLandingOn };
}

/** One slot: selects it, and its controls. Memoised: a slot redraws when it changes, it is
 * selected, the chain's shape changes or a drag lands on it. */
const SlotChip = memo(function SlotChip({
  slot,
  selected,
  steps,
  onAdd,
  grip,
  dragging,
  landing,
  allows,
}: {
  slot: SlotStatus;
  selected: boolean;
  steps: Step[];
  allows: Allows;
  onAdd?: AddToChain;
  grip: Grip;
  dragging: boolean;
  landing?: DropSide;
}) {
  const { run } = useRack();
  const name = slotName(slot);
  const state = slotState(slot);
  const level = slotLevel(slot);
  const allowed = (to: ChainPosition | null) => (to && allows(slot.id, to) ? to : null);
  const earlier = allowed(moveTarget(steps, slot.id, "earlier"));
  const later = allowed(moveTarget(steps, slot.id, "later"));
  // Up and down the lanes, for a slot in a split.
  const inSplit = steps.some((step) => "split" in step && step.split.some((lane) => lane.includes(slot.id)));
  const up = allowed(laneTarget(steps, slot.id, "up"));
  const down = allowed(laneTarget(steps, slot.id, "down"));
  const move = (to: ChainPosition | null) => {
    if (to) void run((client) => client.moveSlot(slot.id, to));
  };
  return (
    <div
      className="nhk-slot"
      role="group"
      aria-label={name}
      data-slot-id={slot.id}
      data-selected={selected || undefined}
      data-dimmed={slot.bypassed || slot.muted || undefined}
      data-dragging={dragging || undefined}
      data-landing={landing}
    >
      <div className="nhk-slot-head">
        <button
          type="button"
          className="nhk-icon-button nhk-slot-button nhk-slot-grip"
          aria-label={`Drag ${name}`}
          title="Drag onto a slot: its left side puts it before, its right side after, its middle in a lane of its own above or below. Drag onto a stack's frame, or the gap between slots, to go before or after the whole stack"
          {...grip(slot.id)}
        >
          <GripIcon />
        </button>
        <span
          className={`nhk-light nhk-light-${level}`}
          role="img"
          aria-label={`Status: ${level}`}
          title={slotReason(slot)}
        />
        <button
          type="button"
          className="nhk-slot-name"
          aria-current={selected || undefined}
          title={selected ? `${name}: in the editor` : `Show ${name} in the editor`}
          onClick={() => void run((client) => client.selectSlot(slot.id))}
        >
          <span className="nhk-title-name">{name}</span>
          {state ? <span className="nhk-slot-state">{state}</span> : null}
        </button>
        {slot.loading ? (
          <button
            type="button"
            className="nhk-button nhk-slot-cancel"
            aria-label={`Cancel loading ${slot.loading.name}`}
            title="Give up this load: the slot keeps what it had"
            onClick={() => void run((client) => client.cancelLoad(slot.id))}
          >
            Cancel
          </button>
        ) : null}
        <button
          type="button"
          className="nhk-icon-button nhk-slot-button"
          aria-label={`Remove ${name}`}
          title="Remove it from the chain (the only slot is emptied)"
          onClick={() => void run((client) => client.removeSlot(slot.id))}
        >
          <CloseIcon />
        </button>
      </div>
      <div className="nhk-slot-controls">
        <button
          type="button"
          className="nhk-icon-button nhk-slot-button"
          aria-label={`Bypass ${name}`}
          aria-pressed={slot.bypass}
          title={slot.bypassed && !slot.bypass ? "Bypassed by the rack's bypass or another slot's solo" : "Bypass"}
          onClick={() => void run((client) => client.setSlotBypass(slot.id, !slot.bypass))}
        >
          <BypassIcon />
        </button>
        <button
          type="button"
          className="nhk-icon-button nhk-slot-button nhk-solo"
          aria-label={`Solo ${name}`}
          aria-pressed={slot.solo}
          title="Solo: bypasses every other slot that isn't an instrument, and leaves the lanes beside it out"
          onClick={() => void run((client) => client.setSlotSolo(slot.id, !slot.solo))}
        >
          S
        </button>
        <SlotMix slot={slot.id} name={name} mix={slot.mix} />
      </div>
      <div className="nhk-slot-controls">
        <button
          type="button"
          className="nhk-icon-button nhk-slot-button"
          aria-label={`Move ${name} earlier`}
          disabled={!earlier}
          onClick={() => move(earlier)}
        >
          <EarlierIcon />
        </button>
        <button
          type="button"
          className="nhk-icon-button nhk-slot-button"
          aria-label={`Move ${name} later`}
          disabled={!later}
          onClick={() => move(later)}
        >
          <LaterIcon />
        </button>
        {inSplit ? (
          <>
            <button
              type="button"
              className="nhk-icon-button nhk-slot-button"
              aria-label={`Move ${name} up a lane`}
              disabled={!up}
              onClick={() => move(up)}
            >
              <UpIcon />
            </button>
            <button
              type="button"
              className="nhk-icon-button nhk-slot-button"
              aria-label={`Move ${name} down a lane`}
              disabled={!down}
              onClick={() => move(down)}
            >
              <DownIcon />
            </button>
          </>
        ) : null}
        {onAdd ? (
          <button
            type="button"
            className="nhk-icon-button nhk-slot-button"
            aria-label={`Add in parallel to ${name}`}
            title="Add a plugin in a lane of its own beside this one"
            onClick={() => onAdd({ parallelTo: slot.id }, slot.role)}
          >
            <ParallelIcon />
          </button>
        ) : null}
        {slot.role === "source" ? <span className="nhk-slot-role">Source</span> : null}
      </div>
    </div>
  );
});

/** A slot's mix, 0 to 100 %. While changes are on their way the slider shows the value
 * sent last, so it doesn't jump back to what an older status said. */
function SlotMix({ slot, name, mix }: { slot: SlotId; name: string; mix: number }) {
  const { run } = useRack();
  const [draft, setDraft] = useState<number | null>(null);
  const pending = useRef(0);
  const percent = draft ?? Math.round(mix * 100);
  return (
    <span className="nhk-slot-mix" title="Mix: the plugin's share of the slot's output">
      <input
        type="range"
        min={0}
        max={100}
        step={1}
        value={percent}
        aria-label={`Mix of ${name}`}
        aria-valuetext={`${percent}%`}
        onChange={(event) => {
          const value = Number(event.target.value);
          setDraft(value);
          pending.current += 1;
          void run((client) => client.setSlotMix(slot, value / 100)).finally(() => {
            pending.current -= 1;
            if (pending.current === 0) setDraft(null);
          });
        }}
      />
      <span className="nhk-slot-percent" aria-hidden>
        {percent}%
      </span>
    </span>
  );
}

/** A slot still loading its first plugin: shown below the chain until it joins, with
 * Cancel, which gives the load up and the slot with it. */
function JoiningSlot({ slot }: { slot: SlotStatus }) {
  const { run } = useRack();
  const name = slotName(slot);
  return (
    <li className="nhk-slot" role="status">
      <span className="nhk-spinner" aria-hidden="true" />
      {slotState(slot) ?? `Loading ${name}…`}
      <button
        type="button"
        className="nhk-button nhk-slot-cancel"
        aria-label={`Cancel adding ${name}`}
        onClick={() => void run((client) => client.cancelLoad(slot.id))}
      >
        Cancel
      </button>
    </li>
  );
}

/** The steps of a rack that reports no chain. */
const NO_STEPS: Step[] = [];

/** What the chain view shows of the status. */
function chainStatus(status: RackStatus | null) {
  if (!status?.topology || !status.slots) return null;
  return {
    steps: status.topology,
    slots: status.slots,
    selected: status.selected ?? null,
    error: status.chainError ?? null,
  };
}

/**
 * The chain, left to right; a split's lanes stacked, top to bottom. Each slot is a chip:
 * click its name to show it in the editor; bypass, solo, mix, move it, or remove it.
 * Bypassed slots and lanes left out are dimmed. With `onAdd`, a button after the last step
 * and one on each slot ask for a plugin to add there (`RackApp` opens the browser for it).
 */
export function ChainView({ onAdd }: { onAdd?: AddToChain }) {
  const chain = useRackStatus(useShallow(chainStatus));
  const failure = useRackFailure();
  const steps = chain?.steps ?? NO_STEPS;
  const slots = chain?.slots;
  // An instrument rack's instruments start the chain: moves that would put one further
  // along aren't offered.
  const allows: Allows = useCallback(
    (slot, to) => {
      const sources = new Set((slots ?? []).filter((each) => each.role === "source").map((each) => each.id));
      return keepsSourcesFirst(steps, slot, to, sources);
    },
    [steps, slots],
  );
  const { dragging, grip, landingOn, stepLandingOn } = useSlotDrag(steps, allows);
  if (!chain || !slots) return <p className="nhk-muted">This rack hosts one plugin.</p>;
  const { selected, error } = chain;
  const byId = new Map(slots.map((slot) => [slot.id, slot]));
  const chip = (id: SlotId) => {
    const slot = byId.get(id);
    return slot ? (
      <SlotChip
        slot={slot}
        selected={id === selected}
        steps={steps}
        onAdd={onAdd}
        grip={grip}
        dragging={dragging === id}
        landing={landingOn(id)}
        allows={allows}
      />
    ) : null;
  };
  const loading = slots.filter((slot) => !slot.placed);
  return (
    <div className="nhk-chain-view">
      {error ? (
        <p className="nhk-error" role="alert">
          {error}
        </p>
      ) : null}
      {failure && failure !== error ? (
        <p className="nhk-error" role="alert">
          {failure}
        </p>
      ) : null}
      <ol className="nhk-chain" aria-label="Chain">
        {steps.map((step, stepIndex) =>
          "slot" in step ? (
            <li
              key={step.slot}
              className="nhk-step"
              data-step-anchor={step.slot}
              data-landing={stepLandingOn(step.slot)}
            >
              {chip(step.slot)}
            </li>
          ) : (
            <li
              key={`split-${step.split[0]?.[0]}`}
              className="nhk-step"
              data-step-anchor={step.split[0]?.[0]}
              data-landing={step.split[0]?.[0] === undefined ? undefined : stepLandingOn(step.split[0][0])}
            >
              <ol className="nhk-split" aria-label="Parallel lanes">
                {step.split.map((lane, index) => (
                  <li key={lane[0]} className="nhk-lane-item">
                    <ol className="nhk-lane" aria-label={`Lane ${index + 1}`}>
                      {lane.map((id) => (
                        <li key={id}>{chip(id)}</li>
                      ))}
                      {onAdd ? (
                        <li className="nhk-lane-end">
                          <button
                            type="button"
                            className="nhk-icon-button nhk-lane-add"
                            aria-label={`Add a plugin at the end of lane ${index + 1}`}
                            title="Add a plugin at the end of this lane"
                            onClick={() =>
                              onAdd({ lane: { split: stepIndex, lane: index, index: lane.length } }, "processor")
                            }
                          >
                            <AddIcon />
                          </button>
                        </li>
                      ) : null}
                    </ol>
                  </li>
                ))}
              </ol>
            </li>
          ),
        )}
        {onAdd ? (
          <li className="nhk-step" data-chain-end data-landing={landingOn("end")}>
            <button
              type="button"
              className="nhk-button nhk-chain-add"
              aria-label="Add a plugin at the end"
              title="Add a plugin at the end of the chain"
              onClick={() => onAdd({ step: steps.length }, "processor")}
            >
              <AddIcon />
            </button>
          </li>
        ) : null}
      </ol>
      {loading.length ? (
        <ul className="nhk-chain-loading" aria-label="Joining the chain">
          {loading.map((slot) => (
            <JoiningSlot key={slot.id} slot={slot} />
          ))}
        </ul>
      ) : null}
    </div>
  );
}
