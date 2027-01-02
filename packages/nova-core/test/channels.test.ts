import { describe, expect, it } from "vitest";

import {
  SURROUND_LAYOUTS,
  channelAbbreviation,
  channelLabels,
  channelName,
  channelNames,
  channelTypes,
} from "../src/channels";

describe("channel names", () => {
  it("labels every channel of the named layouts", () => {
    expect(channelLabels("stereo")).toEqual(["L", "R"]);
    expect(channelLabels("mono")).toEqual(["M"]);
    expect(channelLabels("5.1")).toEqual(["L", "R", "C", "LFE", "Ls", "Rs"]);
    expect(channelLabels("lcrs")).toEqual(["L", "R", "C", "Cs"]);
    expect(channelLabels("6.1")).toEqual(["L", "R", "C", "LFE", "Ls", "Rs", "Cs"]);
    expect(channelLabels("7.1.4")).toEqual([
      "L",
      "R",
      "C",
      "LFE",
      "Ls",
      "Rs",
      "Lss",
      "Rss",
      "Tfl",
      "Tfr",
      "Trl",
      "Trr",
    ]);
    expect(channelNames("7.0.2").slice(-2)).toEqual(["Top Front Left", "Top Front Right"]);
  });

  it("numbers ambisonic and discrete channels", () => {
    expect(channelLabels("ambisonic-1")).toEqual(["ACN0", "ACN1", "ACN2", "ACN3"]);
    expect(channelTypes("ambisonic-7")).toHaveLength(64);
    expect(channelLabels("discrete-3")).toEqual(["1", "2", "3"]);
    expect(channelNames("discrete-2")).toEqual(["Discrete 1", "Discrete 2"]);
    expect(channelTypes("discrete-65")).toEqual([]);
    expect(channelTypes("9.2.6")).toEqual([]);
  });

  it("names a CLAP channel map directly", () => {
    expect(channelLabels([0, 1, 2, 3, 4, 5, 18, 19])).toEqual(["L", "R", "C", "LFE", "Ls", "Rs", "Tsl", "Tsr"]);
    expect(channelName({ kind: "speaker", position: 8 })).toBe("Centre Surround");
    expect(channelLabels("9.1.6").slice(-2)).toEqual(["Lw", "Rw"]);
    expect(channelAbbreviation({ kind: "speaker", position: 42 })).toBe("?");
    expect(channelName({ kind: "mono" })).toBe("Mono");
  });

  it("keeps surround layouts in speaker order", () => {
    for (const [name, positions] of Object.entries(SURROUND_LAYOUTS)) {
      positions.slice(1).forEach((position, index) => {
        expect(position > positions[index]!, name).toBe(true);
      });
    }
  });
});
