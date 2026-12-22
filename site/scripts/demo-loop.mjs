// The loop the effect demos play: two bars of drums, bass and chords at 112 BPM, made
// here so the repository carries no audio file and the site no third-party recording.
// Deterministic: the same bytes on every build. Mono, 16-bit, 44.1 kHz.

import { writeFileSync } from "node:fs";

const RATE = 44_100;
const BPM = 112;
const BEAT = 60 / BPM;
const BARS = 2;
const LENGTH = Math.round(BARS * 4 * BEAT * RATE);

const out = new Float32Array(LENGTH);

// A small linear-congruential generator, so the noise is the same on every run.
let seed = 0x2545f491;
const noise = () => {
  seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
  return seed / 2 ** 31 - 1;
};

const midiToHz = (note) => 440 * 2 ** ((note - 69) / 12);

// Adds `render(t)` (t in seconds from the hit) for `seconds`, wrapping past the loop end
// so tails continue into the next pass.
const add = (start, seconds, render) => {
  const from = Math.round(start * RATE);
  const count = Math.round(seconds * RATE);
  for (let index = 0; index < count; index += 1) {
    out[(from + index) % LENGTH] += render(index / RATE);
  }
};

const kick = (start) =>
  add(start, 0.45, (t) => {
    const phase = 2 * Math.PI * (45 * t + (110 / 30) * (1 - Math.exp(-30 * t)));
    return 0.9 * Math.sin(phase) * Math.exp(-7 * t);
  });

const snare = (start) => {
  let low = 0;
  add(start, 0.3, (t) => {
    low += 0.35 * (noise() - low);
    const body = Math.sin(2 * Math.PI * 190 * t) * Math.exp(-25 * t);
    return 0.35 * (0.6 * (noise() - low) * Math.exp(-14 * t) + 0.5 * body);
  });
};

const hat = (start, level) => {
  let previous = 0;
  add(start, 0.08, (t) => {
    const sample = noise();
    const high = sample - previous;
    previous = sample;
    return level * high * Math.exp(-60 * t);
  });
};

// A plucked saw through a one-pole low-pass that closes over the note.
const pluck = (start, note, seconds, level, brightness) => {
  const frequency = midiToHz(note);
  let state = 0;
  add(start, seconds + 0.05, (t) => {
    const saw = 2 * ((frequency * t) % 1) - 1;
    const cutoff = Math.min(0.9, brightness * Math.exp(-6 * t) + 0.04);
    state += cutoff * (saw - state);
    const release = t < seconds ? 1 : Math.max(0, 1 - (t - seconds) / 0.05);
    return level * state * Math.min(1, t * 400) * release;
  });
};

for (let bar = 0; bar < BARS; bar += 1) {
  const barStart = bar * 4 * BEAT;
  for (const beat of [0, 1.5, 2.5]) kick(barStart + beat * BEAT);
  for (const beat of [1, 3]) snare(barStart + beat * BEAT);
  for (let step = 0; step < 8; step += 1) hat(barStart + (step * BEAT) / 2, step % 2 ? 0.12 : 0.2);
}

// Bass: A minor, then F major.
const bass = [
  [0, 33, 0.4],
  [0.75, 33, 0.2],
  [1.5, 45, 0.2],
  [2, 33, 0.4],
  [3, 36, 0.2],
  [3.5, 38, 0.3],
  [4, 29, 0.4],
  [4.75, 29, 0.2],
  [5.5, 41, 0.2],
  [6, 29, 0.4],
  [7, 31, 0.2],
  [7.5, 32, 0.3],
];
for (const [beat, note, length] of bass) pluck(beat * BEAT, note, length, 0.5, 0.25);

// Chord stabs on the off-beats.
const chords = [
  [57, 60, 64],
  [53, 57, 60],
];
for (let bar = 0; bar < BARS; bar += 1) {
  for (const beat of [0.5, 1.5, 2.75, 3.5]) {
    for (const note of chords[bar]) pluck(bar * 4 * BEAT + beat * BEAT, note, 0.18, 0.12, 0.5);
  }
}

// Normalise to -3 dBFS and write a 16-bit PCM WAV.
const peak = out.reduce((max, sample) => Math.max(max, Math.abs(sample)), 0);
const gain = 10 ** (-3 / 20) / peak;
const data = Buffer.alloc(LENGTH * 2);
for (let index = 0; index < LENGTH; index += 1) {
  data.writeInt16LE(Math.round(Math.max(-1, Math.min(1, out[index] * gain)) * 32767), index * 2);
}
const header = Buffer.alloc(44);
header.write("RIFF", 0);
header.writeUInt32LE(36 + data.length, 4);
header.write("WAVEfmt ", 8);
header.writeUInt32LE(16, 16);
header.writeUInt16LE(1, 20); // PCM
header.writeUInt16LE(1, 22); // mono
header.writeUInt32LE(RATE, 24);
header.writeUInt32LE(RATE * 2, 28);
header.writeUInt16LE(2, 32);
header.writeUInt16LE(16, 34);
header.write("data", 36);
header.writeUInt32LE(data.length, 40);

export function writeDemoLoop(path) {
  writeFileSync(path, Buffer.concat([header, data]));
}
