import { NOTE_FIELDS, noteName, type RegisteredSignalKey } from "@freqlab/nova-core";
import {
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type SVGAttributes,
} from "react";

import { withClass } from "./class-name";
import { useNova } from "./context";
import { useSignalFrame } from "./hooks";
import { wantsKeysAttributes, type WantsKeys } from "./keyboard";
import { useLatest } from "./latest";

const BLACK_KEYS = new Set([1, 3, 6, 8, 10]);
const KEY_WIDTH = 18;
const KEY_HEIGHT = 64;
/** Keyboard focus moves: a note left or right, an octave down or up. */
const FOCUS_MOVES: Readonly<Partial<Record<string, number>>> = {
  ArrowLeft: -1,
  ArrowRight: 1,
  ArrowDown: -12,
  ArrowUp: 12,
};
// The keys the keyboard takes while it has keyboard focus; in host keyboard mode the rest
// (Space, the host's computer-keyboard MIDI) still go to the host, and after a click all do.
const PIANO_KEYS = [...Object.keys(FOCUS_MOVES), "Enter"];

/** A key's accessible name: a typeset sharp, which screen readers say as "sharp". */
const keyName = (note: number) => noteName(note, "♯");

/**
 * A playable keyboard from `first` to `last` (MIDI notes) that lights the notes the plugin
 * plays when given a `notes` signal. Plays through `client.playNote`, so it reaches a
 * plugin the host put to sleep.
 *
 * Pointer: press a key. Keyboard: the keyboard is one Tab stop; Left/Right move to the
 * next note, Up/Down an octave, and Enter plays the focused note while held. (Space
 * belongs to the host's transport, so it isn't used.)
 */
export function PianoKeyboard({
  first = 48,
  last = 84,
  signal,
  velocity = 0.8,
  className,
  wantsKeys,
  ...rest
}: {
  first?: number;
  last?: number;
  signal?: RegisteredSignalKey;
  velocity?: number;
  className?: string;
  /** When its arrows and Enter stay in the editor in host keyboard mode (default: while it
   * has keyboard focus). See `WantsKeys`. */
  wantsKeys?: WantsKeys;
} & Omit<
  SVGAttributes<SVGSVGElement>,
  // The handlers the keyboard plays with aren't props: a caller's would replace them.
  | "className"
  | "onPointerUp"
  | "onPointerLeave"
  | "onPointerCancel"
  | "onLostPointerCapture"
  | "onKeyDown"
  | "onKeyUp"
  | "onBlur"
>) {
  const client = useNova();
  const svg = useRef<SVGSVGElement>(null);
  const held = useRef<number | undefined>(undefined);
  const keyHeld = useRef<number | undefined>(undefined);
  const id = useId();
  const keys = useMemo(() => {
    const list: { note: number; black: boolean; x: number }[] = [];
    let white = 0;
    for (let note = first; note <= last; note += 1) {
      const black = BLACK_KEYS.has(note % 12);
      list.push({ note, black, x: black ? white * KEY_WIDTH - KEY_WIDTH * 0.3 : white++ * KEY_WIDTH });
    }
    // Black keys last, so they draw over the white ones.
    return {
      list: [...list.filter((key) => !key.black), ...list.filter((key) => key.black)],
      width: white * KEY_WIDTH,
    };
  }, [first, last]);
  const [focused, setFocused] = useState(() => (first <= 60 && 60 <= last ? 60 : first));
  const focusedNote = Math.min(last, Math.max(first, focused));
  // The key elements by note (filled by their refs) and the notes lit now, so a frame
  // touches only the keys whose state changed.
  const keyElements = useRef(new Map<number, SVGRectElement>());
  const lit = useRef(new Set<number>());
  const lightNotes = useCallback((on: ReadonlySet<number>) => {
    for (const note of lit.current) {
      if (on.has(note)) continue;
      lit.current.delete(note);
      keyElements.current.get(note)?.removeAttribute("data-on");
    }
    for (const note of on) {
      if (lit.current.has(note)) continue;
      lit.current.add(note);
      keyElements.current.get(note)?.setAttribute("data-on", "");
    }
    // How many notes are lit, for tests and styling.
    const active = String(on.size);
    if (svg.current && svg.current.getAttribute("data-active") !== active) {
      svg.current.setAttribute("data-active", active);
    }
  }, []);
  const release = () => {
    if (held.current !== undefined) client.releaseNote(held.current);
    held.current = undefined;
  };
  const releaseKey = () => {
    if (keyHeld.current !== undefined) client.releaseNote(keyHeld.current);
    keyHeld.current = undefined;
  };
  const releaseAll = useLatest(() => {
    release();
    releaseKey();
  });
  useEffect(() => () => releaseAll.current(), [releaseAll]);
  const onKeyDown = (event: KeyboardEvent<SVGSVGElement>) => {
    if (event.altKey || event.ctrlKey || event.metaKey) return;
    const move = FOCUS_MOVES[event.key];
    if (move !== undefined) {
      event.preventDefault();
      releaseKey();
      setFocused(Math.min(last, Math.max(first, focusedNote + move)));
    } else if (event.key === "Enter") {
      event.preventDefault();
      if (event.repeat || keyHeld.current !== undefined) return;
      keyHeld.current = focusedNote;
      client.playNote(focusedNote, velocity);
    }
  };
  return (
    <svg
      role="group"
      aria-label={`Keyboard, ${keyName(first)} to ${keyName(last)}`}
      aria-roledescription="piano keyboard"
      aria-activedescendant={`${id}-${focusedNote}`}
      tabIndex={0}
      data-nova-focus-keys={PIANO_KEYS.join(" ")}
      {...wantsKeysAttributes(wantsKeys, PIANO_KEYS)}
      data-active="0"
      {...rest}
      ref={svg}
      className={withClass("nova-keyboard", className)}
      viewBox={`0 0 ${keys.width} ${KEY_HEIGHT}`}
      preserveAspectRatio="none"
      onPointerUp={release}
      onPointerLeave={release}
      onPointerCancel={release}
      onLostPointerCapture={release}
      onKeyDown={onKeyDown}
      onKeyUp={(event) => {
        if (event.key === "Enter") releaseKey();
      }}
      onBlur={releaseKey}
    >
      {signal && <NotesLighting signal={signal} onNotes={lightNotes} />}
      {keys.list.map((key) => (
        <rect
          key={key.note}
          id={`${id}-${key.note}`}
          ref={(element) => {
            if (element) keyElements.current.set(key.note, element);
            else keyElements.current.delete(key.note);
          }}
          role="button"
          aria-label={keyName(key.note)}
          data-note={key.note}
          data-focus={key.note === focusedNote ? "" : undefined}
          className={key.black ? "nova-key nova-key-black" : "nova-key nova-key-white"}
          x={key.x}
          y={0}
          width={key.black ? KEY_WIDTH * 0.6 : KEY_WIDTH - 1}
          height={key.black ? KEY_HEIGHT * 0.6 : KEY_HEIGHT}
          onPointerDown={(event) => {
            if (event.button !== 0) return;
            event.currentTarget.setPointerCapture?.(event.pointerId);
            release();
            held.current = key.note;
            setFocused(key.note);
            client.playNote(key.note, velocity);
          }}
        />
      ))}
    </svg>
  );
}

/** Subscribes to a notes signal (a component, so the subscription isn't a conditional hook). */
function NotesLighting({
  signal,
  onNotes,
}: {
  signal: RegisteredSignalKey;
  onNotes: (on: ReadonlySet<number>) => void;
}) {
  // One set, refilled each frame, rather than a new one per frame.
  const on = useRef(new Set<number>());
  useSignalFrame(signal, ({ data }) => {
    on.current.clear();
    // The key is the first of each note's fields.
    for (let index = 0; index + NOTE_FIELDS <= data.length; index += NOTE_FIELDS) {
      on.current.add(Math.round(data[index] ?? 0));
    }
    onNotes(on.current);
  });
  return null;
}
