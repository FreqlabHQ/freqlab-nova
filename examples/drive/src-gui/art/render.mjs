// Renders the skin's filmstrips and sprites at 1x and 2x, as a designer's export would
// arrive. Drawn from shapes, so the example carries no third-party images.
//
//   node art/render.mjs        (from examples/drive/src-gui; writes src/skin/*.png)
//
// No dependencies: shapes are sampled 4x4 per pixel for antialiasing and written with a
// small PNG encoder on node:zlib.
import { writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { deflateSync } from "node:zlib";

const OUT = join(dirname(fileURLToPath(import.meta.url)), "../src/skin");

const CRC_TABLE = Array.from({ length: 256 }, (_, n) => {
  let c = n;
  for (let k = 0; k < 8; k += 1) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
  return c >>> 0;
});

function crc32(bytes) {
  let c = 0xffffffff;
  for (const byte of bytes) c = CRC_TABLE[(c ^ byte) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

function chunk(type, data) {
  const length = Buffer.alloc(4);
  length.writeUInt32BE(data.length);
  const body = Buffer.concat([Buffer.from(type, "ascii"), data]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(body));
  return Buffer.concat([length, body, crc]);
}

/** An RGBA image as a PNG file. */
function png(width, height, rgba) {
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width, 0);
  header.writeUInt32BE(height, 4);
  header.set([8, 6, 0, 0, 0], 8);
  const rows = Buffer.alloc((width * 4 + 1) * height);
  for (let y = 0; y < height; y += 1) {
    rows[y * (width * 4 + 1)] = 0;
    rgba.copy(rows, y * (width * 4 + 1) + 1, y * width * 4, (y + 1) * width * 4);
  }
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk("IHDR", header),
    chunk("IDAT", deflateSync(rows, { level: 9 })),
    chunk("IEND", Buffer.alloc(0)),
  ]);
}

const hex = (value, alpha = 1) => [
  parseInt(value.slice(1, 3), 16),
  parseInt(value.slice(3, 5), 16),
  parseInt(value.slice(5, 7), 16),
  alpha,
];
const mix = (a, b, t) => a.map((v, i) => v + (b[i] - v) * t);

/** Paints `paint(x, y) -> [r, g, b, a] | undefined` (coordinates in 1x units) layered over
 * transparency, 4x4 samples per pixel. */
function rasterize(width, height, density, paint) {
  const w = width * density;
  const h = height * density;
  const out = Buffer.alloc(w * h * 4);
  const n = 4;
  for (let py = 0; py < h; py += 1) {
    for (let px = 0; px < w; px += 1) {
      let [r, g, b, a] = [0, 0, 0, 0];
      for (let sy = 0; sy < n; sy += 1) {
        for (let sx = 0; sx < n; sx += 1) {
          const color = paint((px + (sx + 0.5) / n) / density, (py + (sy + 0.5) / n) / density);
          if (!color) continue;
          const alpha = color[3];
          r += color[0] * alpha;
          g += color[1] * alpha;
          b += color[2] * alpha;
          a += alpha;
        }
      }
      const at = (py * w + px) * 4;
      const coverage = a / (n * n);
      out[at] = a ? Math.round(r / a) : 0;
      out[at + 1] = a ? Math.round(g / a) : 0;
      out[at + 2] = a ? Math.round(b / a) : 0;
      out[at + 3] = Math.round(coverage * 255);
    }
  }
  return out;
}

/** Frames stacked top to bottom into one strip. */
function strip(frameWidth, frameHeight, frames, density, paintFrame) {
  const parts = Array.from({ length: frames }, (_, frame) =>
    rasterize(frameWidth, frameHeight, density, paintFrame(frame / Math.max(1, frames - 1), frame)),
  );
  return { width: frameWidth * density, height: frameHeight * density * frames, data: Buffer.concat(parts) };
}

function write(name, image) {
  writeFileSync(join(OUT, name), png(image.width, image.height, image.data));
  console.log(`${name}: ${image.width} x ${image.height}`);
}

/** Composites layers: later layers over earlier ones. */
function over(...layers) {
  let result;
  for (const layer of layers) {
    if (!layer) continue;
    if (!result) {
      result = layer;
      continue;
    }
    const t = layer[3];
    const alpha = t + result[3] * (1 - t);
    result = alpha > 0 ? [...mix(result.slice(0, 3), layer.slice(0, 3), t / alpha), alpha] : [0, 0, 0, 0];
  }
  return result;
}

const AMBER = hex("#ffa23a");
const AMBER_DIM = hex("#4a3420");

/** A knob's moving parts: a ring of amber dots for the value and a pointer. The metal cap
 * under them doesn't move, so it is drawn once in the background (background.svg) rather
 * than in every frame: the strip stays mostly transparent and small. */
function knob(size) {
  const c = size / 2;
  const dots = 21;
  const sweep = (270 * Math.PI) / 180;
  const start = -sweep / 2;
  const ring = c - size * 0.06;
  const body = c - size * 0.14;
  return (position) => (x, y) => {
    const dx = x - c;
    const dy = y - c;
    let dot;
    for (let i = 0; i < dots; i += 1) {
      const a = start + (i / (dots - 1)) * sweep;
      const d = Math.hypot(x - (c + Math.sin(a) * ring), y - (c - Math.cos(a) * ring));
      if (d < size * 0.028) dot = i / (dots - 1) <= position + 1e-6 ? AMBER : AMBER_DIM;
    }
    let pointer;
    const a = start + position * sweep;
    const along = dx * Math.sin(a) - dy * Math.cos(a);
    const across = Math.abs(dx * Math.cos(a) + dy * Math.sin(a));
    if (along > body * 0.25 && along < body * 0.88 && across < size * 0.025) pointer = hex("#f4f1ea");
    return over(dot, pointer);
  };
}

/** A fader: a slot and a cap that travels from the bottom (0) to the top (1). */
function fader(width, height) {
  return (position) => (x, y) => {
    const slot = Math.abs(x - width / 2) < 2.5 && y > 10 && y < height - 10 ? hex("#0b0c0e") : undefined;
    const ticks =
      Math.abs(x - width / 2) > 9 && Math.abs(x - width / 2) < 13 && (y - 10) % ((height - 20) / 10) < 0.8
        ? hex("#555a63")
        : undefined;
    const capH = 22;
    const top = 10 + (1 - position) * (height - 20) - capH / 2;
    let cap;
    if (Math.abs(x - width / 2) < width / 2 - 3 && y > top && y < top + capH) {
      const t = (y - top) / capH;
      cap = mix(hex("#c9ccd2"), hex("#5d636c"), t);
      if (Math.abs(y - (top + capH / 2)) < 1) cap = AMBER;
    }
    return over(slot, ticks, cap);
  };
}

/** A three-way selector: one lit segment of three. */
function selector(width, height) {
  return (_, frame) => (x, y) => {
    const segment = Math.floor((x / width) * 3);
    const inSegment = x % (width / 3) > 2 && x % (width / 3) < width / 3 - 2 && y > 2 && y < height - 2;
    if (!inSegment) return undefined;
    return segment === frame ? mix(AMBER, hex("#ffe0a8"), 1 - Math.abs(y - height / 2) / (height / 2)) : hex("#2a2d33");
  };
}

/** A round bypass button: dark when processing, red when bypassed. */
function bypassButton(size) {
  const c = size / 2;
  return (_, frame) => (x, y) => {
    const r = Math.hypot(x - c, y - c);
    if (r > c - 1) return undefined;
    if (r > c - 3) return hex("#111316");
    const lit = frame === 1;
    return mix(lit ? hex("#ff4b3a") : hex("#3a3d44"), lit ? hex("#7a1610") : hex("#1d1f23"), r / (c - 3));
  };
}

/** An LED ladder: `frame` of the LEDs lit, the last two red. */
function ladder(width, height, leds) {
  return (_, frame) => (x, y) => {
    const cell = width / leds;
    const index = Math.floor(x / cell);
    if (x % cell < 1.5 || x % cell > cell - 1.5 || y < 2 || y > height - 2) return undefined;
    const lit = index < frame;
    const color = index >= leds - 2 ? hex("#ff4b3a") : index >= leds - 4 ? hex("#ffd23a") : AMBER;
    return lit ? color : mix(color, hex("#141518"), 0.82);
  };
}

for (const density of [1, 2]) {
  const suffix = density === 1 ? "" : `@${density}x`;
  write(`knob${suffix}.png`, strip(64, 64, 65, density, knob(64)));
  write(`knob-large${suffix}.png`, strip(112, 112, 65, density, knob(112)));
  write(`fader${suffix}.png`, strip(36, 150, 51, density, fader(36, 150)));
  write(`mode${suffix}.png`, strip(96, 26, 3, density, selector(96, 26)));
  write(`bypass${suffix}.png`, strip(26, 26, 2, density, bypassButton(26)));
  write(`meter${suffix}.png`, strip(156, 12, 14, density, ladder(156, 12, 13)));
}
