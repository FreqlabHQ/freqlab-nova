// Channel names for Nova's channel layouts, for meter and routing labels in the editor. Mirrors
// `ChannelType` in nova_plugin (crates/nova_plugin/src/info.rs); the layout table mirrors
// crates/nova_manifest/src/layouts.rs and a Rust test keeps the two in step.

/** Abbreviation and name per speaker position: `CLAP_SURROUND_*` (0..19), then Lw and Rw. */
const SPEAKERS: readonly (readonly [string, string])[] = [
  ["L", "Left"],
  ["R", "Right"],
  ["C", "Centre"],
  ["LFE", "LFE"],
  ["Ls", "Left Surround"],
  ["Rs", "Right Surround"],
  ["Lc", "Left Centre"],
  ["Rc", "Right Centre"],
  ["Cs", "Centre Surround"],
  ["Lss", "Left Surround Side"],
  ["Rss", "Right Surround Side"],
  ["Tc", "Top Centre"],
  ["Tfl", "Top Front Left"],
  ["Tfc", "Top Front Centre"],
  ["Tfr", "Top Front Right"],
  ["Trl", "Top Rear Left"],
  ["Trc", "Top Rear Centre"],
  ["Trr", "Top Rear Right"],
  ["Tsl", "Top Side Left"],
  ["Tsr", "Top Side Right"],
  ["Lw", "Left Wide"],
  ["Rw", "Right Wide"],
];

/** Speaker positions of each named surround layout (plugin.toml names), in channel order. */
export const SURROUND_LAYOUTS: Readonly<Record<string, readonly number[]>> = {
  lcr: [0, 1, 2],
  lcrs: [0, 1, 2, 8],
  quad: [0, 1, 4, 5],
  "5.0": [0, 1, 2, 4, 5],
  "5.1": [0, 1, 2, 3, 4, 5],
  "6.0": [0, 1, 2, 4, 5, 8],
  "6.1": [0, 1, 2, 3, 4, 5, 8],
  "7.0": [0, 1, 2, 4, 5, 9, 10],
  "7.1": [0, 1, 2, 3, 4, 5, 9, 10],
  "5.1.2": [0, 1, 2, 3, 4, 5, 12, 14],
  "7.0.2": [0, 1, 2, 4, 5, 9, 10, 12, 14],
  "7.1.2": [0, 1, 2, 3, 4, 5, 9, 10, 12, 14],
  "5.1.4": [0, 1, 2, 3, 4, 5, 12, 14, 15, 17],
  "7.0.4": [0, 1, 2, 4, 5, 9, 10, 12, 14, 15, 17],
  "7.1.4": [0, 1, 2, 3, 4, 5, 9, 10, 12, 14, 15, 17],
  "7.1.6": [0, 1, 2, 3, 4, 5, 9, 10, 12, 14, 15, 17, 18, 19],
  "9.1.6": [0, 1, 2, 3, 4, 5, 9, 10, 12, 14, 15, 17, 18, 19, 20, 21],
};

/** What one channel carries; see {@link channelTypes}. */
export type ChannelType =
  | { kind: "mono" }
  | { kind: "speaker"; position: number }
  | { kind: "ambisonic"; acn: number }
  | { kind: "discrete"; index: number };

/**
 * The channel types of a layout, by plugin.toml name (`"stereo"`, `"5.1"`,
 * `"ambisonic-1"`, `"discrete-4"`), or of a CLAP surround channel map. Unknown names
 * give an empty list.
 */
export function channelTypes(layout: string | readonly number[]): ChannelType[] {
  if (typeof layout !== "string") return layout.map((position) => ({ kind: "speaker", position }));
  if (layout === "mono") return [{ kind: "mono" }];
  if (layout === "stereo") return [0, 1].map((position) => ({ kind: "speaker", position }));
  const positions = SURROUND_LAYOUTS[layout];
  if (positions) return positions.map((position) => ({ kind: "speaker", position }));
  const ambisonic = /^ambisonic-([1-7])$/.exec(layout);
  if (ambisonic) {
    const side = Number(ambisonic[1]) + 1;
    return Array.from({ length: side * side }, (_, acn) => ({ kind: "ambisonic", acn }));
  }
  const discrete = /^discrete-(\d+)$/.exec(layout);
  const count = discrete ? Number(discrete[1]) : 0;
  if (count >= 1 && count <= 64) {
    return Array.from({ length: count }, (_, index) => ({ kind: "discrete", index }));
  }
  return [];
}

/** A short label: `L`, `LFE`, `Tfl`, `ACN3`, `M` for mono, `1`, `2`, ... for discrete. */
export function channelAbbreviation(channel: ChannelType): string {
  switch (channel.kind) {
    case "mono":
      return "M";
    case "speaker":
      return SPEAKERS[channel.position]?.[0] ?? "?";
    case "ambisonic":
      return `ACN${channel.acn}`;
    case "discrete":
      return String(channel.index + 1);
  }
}

/** A full name: `Left`, `Top Front Left`, `Ambisonic 3`, `Discrete 1`, `Mono`. */
export function channelName(channel: ChannelType): string {
  switch (channel.kind) {
    case "mono":
      return "Mono";
    case "speaker":
      return SPEAKERS[channel.position]?.[1] ?? "Unknown";
    case "ambisonic":
      return `Ambisonic ${channel.acn}`;
    case "discrete":
      return `Discrete ${channel.index + 1}`;
  }
}

/** Short labels for every channel of a layout: `channelLabels("5.1")` is L R C LFE Ls Rs. */
export function channelLabels(layout: string | readonly number[]): string[] {
  return channelTypes(layout).map(channelAbbreviation);
}

/** Full names for every channel of a layout. */
export function channelNames(layout: string | readonly number[]): string[] {
  return channelTypes(layout).map(channelName);
}
