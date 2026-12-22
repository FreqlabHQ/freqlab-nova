// An image skin: one fixed 480 x 300 design (plugin.toml `layout = "scale"`) drawn from a
// vector background, filmstrips and sprites at 1x and 2x, scaled uniformly with the window.
// Text stays DOM, so it is sharp and accessible at any size. Regenerate the art with
// `node art/render.mjs`.
import {
  FilmstripKnob,
  FilmstripSlider,
  ImageMeter,
  ImageSwitch,
  Skin,
  SkinItem,
  SvgKnob,
  useParam,
} from "@freqlab/nova-react";

import { plugin, type ParamKey } from "./nova.generated";
import background from "./skin/background.svg";
import bypass1x from "./skin/bypass.png";
import bypass2x from "./skin/bypass@2x.png";
import fader1x from "./skin/fader.png";
import fader2x from "./skin/fader@2x.png";
import knobLarge1x from "./skin/knob-large.png";
import knobLarge2x from "./skin/knob-large@2x.png";
import knob1x from "./skin/knob.png";
import knob2x from "./skin/knob@2x.png";
import meter1x from "./skin/meter.png";
import meter2x from "./skin/meter@2x.png";
import mode1x from "./skin/mode.png";
import mode2x from "./skin/mode@2x.png";
import tonePointer from "./skin/tone-pointer.svg";

const KNOB = { 1: knob1x, 2: knob2x };
const KNOB_LARGE = { 1: knobLarge1x, 2: knobLarge2x };
const FADER = { 1: fader1x, 2: fader2x };
const MODE = { 1: mode1x, 2: mode2x };
const BYPASS = { 1: bypass1x, 2: bypass2x };
const METER = { 1: meter1x, 2: meter2x };

const [WIDTH, HEIGHT] = plugin.ui.size;

/** A caption and the parameter's value under a control, centred on `x`. */
function Caption({
  param,
  label,
  x,
  y,
  width = 96,
}: {
  param: ParamKey;
  label: string;
  x: number;
  y: number;
  width?: number;
}) {
  const handle = useParam(param);
  return (
    <SkinItem x={x - width / 2} y={y} width={width} className="drive-caption">
      <div className="drive-label">{label}</div>
      <div className="drive-value" data-nova-value data-param-value={param}>
        {handle.text}
      </div>
    </SkinItem>
  );
}

export function App() {
  return (
    <Skin
      width={WIDTH}
      height={HEIGHT}
      background={background}
      // Decoded before the skin appears, so it shows whole.
      images={[KNOB, KNOB_LARGE, FADER, MODE, BYPASS, METER]}
    >
      <SkinItem x={28} y={18} className="drive-title">
        Nova Drive
      </SkinItem>
      <SkinItem x={264} y={16}>
        <ImageSwitch param="mode" src={MODE} width={96} height={26} />
      </SkinItem>
      <SkinItem x={264} y={42} width={96} className="drive-modes" aria-hidden="true">
        <span>Soft</span>
        <span>Hard</span>
        <span>Fold</span>
      </SkinItem>
      <SkinItem x={436} y={16}>
        <ImageSwitch param="bypass" src={BYPASS} width={26} />
      </SkinItem>

      <SkinItem x={28} y={84}>
        <FilmstripKnob param="drive" src={KNOB_LARGE} frames={65} width={112} />
      </SkinItem>
      <Caption param="drive" label="Drive" x={84} y={204} />

      <SkinItem x={176} y={104}>
        <SvgKnob param="tone" src={tonePointer} width={64} />
      </SkinItem>
      <Caption param="tone" label="Tone" x={208} y={176} width={88} />

      <SkinItem x={272} y={104}>
        <FilmstripKnob param="output" src={KNOB} frames={65} width={64} />
      </SkinItem>
      <Caption param="output" label="Output" x={304} y={176} width={88} />

      <SkinItem x={400} y={74}>
        <FilmstripSlider param="mix" src={FADER} frames={51} width={36} height={150} />
      </SkinItem>
      <Caption param="mix" label="Mix" x={418} y={238} width={64} />

      <SkinItem x={176} y={236} className="drive-label">
        Out
      </SkinItem>
      <SkinItem x={212} y={238}>
        <ImageMeter signal="output.peak" src={METER} frames={14} width={156} height={12} decibels />
      </SkinItem>
    </Skin>
  );
}
