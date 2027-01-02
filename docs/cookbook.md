# Cookbook

Short recipes for common tasks when building an effect or instrument. In the DSP code,
`p` is `nova_generated::param_index`. [plugin-toml.md](plugin-toml.md) covers every
manifest field used here, and [cli.md](cli.md) every command.

## Add a parameter

Declare the parameter in plugin.toml:

```toml
[[param]]
key = "cutoff"
range = [20.0, 20000.0]
default = 2000.0
unit = "Hz"
taper = "log"
```

Read it in the DSP:

```rust
fn process(&mut self, block: &mut Block<'_>) {
    let cutoff = block.param(p::CUTOFF);            // plain Hz, constant for this block
    self.filter.set(cutoff, 0.7, block.sample_rate());  // self.filter: nova::plugin::dsp::Svf
    // ...or per sample, smoothed over smoothing_ms (10 ms by default for floats):
    // let cutoff = block.smoothed(p::CUTOFF);
}
```

Add a control to the editor:

```tsx
<Knob param="cutoff" />
```

`nova check` regenerates the bindings, so a wrong key shows up as a type error in the
editor.

## Show your own parameter text

Set `custom_text = true` and the plugin formats and parses the value text itself:

```toml
[[param]]
key = "time"
range = [1.0, 2000.0]
unit = "ms"
center = 250.0       # 250 ms at the middle of the knob
step = 1.0           # whole milliseconds
custom_text = true
```

```rust
impl Dsp for Delay {
    type Sample = f32;

    // ...
    fn format_param(index: usize, plain: f64) -> Option<String> {
        (index == p::TIME && plain == 500.0).then(|| "1/4 at 120".to_string())
    }

    fn parse_param(index: usize, text: &str) -> Option<f64> {
        (index == p::TIME && text.trim() == "1/4 at 120").then_some(500.0)
    }
}
```

Return `None` to fall back to Nova's own text, such as "250 ms".

## Name controls after what they control

When a control's meaning follows other state, such as the effect in a chain slot, name it
and format its text from that state. `param_name` and `param_text` see every parameter's
value and the plugin data:

```toml
[[param]]
key = "slot_amount"
name = "Slot {n} Amount"
range = [0.0, 1.0]
count = 16
custom_text = true
```

```rust
impl Dsp for Chain {
    // ...
    fn param_name(index: usize, state: &ParamState<'_>) -> Option<String> {
        let slot = p::SLOT_AMOUNT.iter().position(|&each| each == index)?;
        let effect = slot_effect(state, slot)?;
        Some(format!("Slot {} {effect} Amount", slot + 1))
    }

    fn param_text(index: usize, plain: f64, state: &ParamState<'_>) -> Option<String> {
        let slot = p::SLOT_AMOUNT.iter().position(|&each| each == index)?;
        match slot_effect(state, slot)? {
            "delay" => Some(format!("{:.0} ms", plain * 2000.0)),
            _ => None,
        }
    }
}

/// The effect the editor put in `slot`, from plugin data like
/// `{ "slots": ["delay", "drive"] }`.
fn slot_effect<'a>(state: &ParamState<'a>, slot: usize) -> Option<&'a str> {
    state.data().get("slots")?.get(slot)?.as_str()
}
```

Nova asks for the names again when the plugin data changes, a session or preset load
included, and after the editor sets a parameter. It tells the host when a name changed,
so hosts show the new names whether the editor is open or not. A name that follows a
parameter the host automates changes the next time Nova asks; call
`context.refresh_host_info()` in your `MainThread` to ask sooner. `param_parse` reads
typed text back the same way. Leave `unit` empty on a parameter whose text carries its
own units: some hosts show the unit after the text.

Note names and controller pages can follow state too: a sampler names its pads after
their samples, a chain gives each effect a page. Set `NOTE_NAMES_FOLLOW_STATE` and return
`KeyName`s from `note_names`, or set `REMOTE_PAGES_FOLLOW_STATE` and return `RemotePage`s
from `remote_pages`. Nova asks for them when it asks for the names. CLAP hosts show both,
and VST3 hosts show the note names when the VST3 is built with the native backend.

## Add a level meter

Add a signal, then draw it in the editor:

```toml
[[signal]]
key = "output.peak"
kind = "peak"
```

```tsx
<Meter signal="output.peak" decibels />
```

The plugin only measures while the editor shows the meter. For a meter the host shows,
such as gain reduction, use a read-only parameter: set `readonly = true` in plugin.toml
and call `block.set_output(p::REDUCTION, db)` in `process`.

## Draw a spectrum

An `fft` signal gives you a spectrum to draw:

```toml
[[signal]]
key = "output.spectrum"
kind = "fft"
bins = 512
```

```tsx
useSignalFrame("output.spectrum", (spectrum) => {
  // spectrum.data: Float32Array of 512 bands, log-spaced from 20 Hz to Nyquist, 0..1 over
  // -90..0 dBFS. Draw on a canvas or upload to a texture.
});
```

## Add a sidechain input

Declare an input bus, then read it in `process`:

```toml
[[bus]]
key = "sidechain"
name = "Sidechain"
direction = "input"
```

```rust
for frame in 0..block.len() {
    let key = block.aux_input(0, 0).map_or(0.0, |sidechain| sidechain[frame]);
    let gain = self.compressor.next_gain(key);
    for channel in 0..block.channel_count() {
        if let Some(samples) = block.channel_mut(channel) {
            samples[frame] *= gain;
        }
    }
}
```

Buses are numbered in the order you declare them. `aux_input` returns `None` when the host
has switched the bus off. `examples/ducker` is a complete sidechain plugin.

## Oversample a distortion

Oversampling adds latency. Report it to the host from `Dsp::latency`, and delay the dry
signal to match:

```rust
use nova::plugin::dsp::{DryWetMixer, MixCurve, Oversampler, soft_clip};

// Dsp::new
let oversampler = Oversampler::new(2, context.max_block);          // 4x
let latency = oversampler.latency();                                // whole samples
let mixer = DryWetMixer::new(latency, context.max_block, MixCurve::EqualPower);

// Dsp::process (one oversampler and mixer per channel)
self.mixer.set_mix(block.param(p::MIX) * 0.01);
let drive = block.param(p::DRIVE);
if let Some(samples) = block.channel_mut(0) {
    self.mixer.push_dry(samples);
    self.oversampler.process_block(samples, |up| {
        for sample in up {
            *sample = soft_clip::tanh(*sample * drive);
        }
    });
    self.mixer.mix_wet(samples);
}

// Dsp::latency
fn latency(&self) -> u32 { self.latency }
```

## Sync a delay to tempo

Get the delay time from the host's tempo, with a fallback for when there isn't one:

```rust
use nova::plugin::NoteModifier;

let samples = block
    .transport()
    .and_then(|transport| transport.note_division(1, 8, NoteModifier::Dotted, block.sample_rate()))
    .unwrap_or(0.375 * block.sample_rate());
let delayed = self.line.read_hermite(samples as f32);
```

## Handle MIDI notes

Each event has a sample offset in the block (`time`) and what happened (`kind`):

```rust
use nova::prelude::{Event, EventKind};
for event in block.events() {
    match event.kind {
        EventKind::NoteOn { key, velocity, .. } => { /* a note starts at event.time */ }
        EventKind::NoteOff { key: Some(key), .. } => { /* and ends */ }
        EventKind::Control { controller: 1, value, .. } => { /* the mod wheel, 0..=1 */ }
        _ => {}
    }
}
block.send_note(Event::note_on(0, 60, 0.8));    // needs `[midi] output = true`
```

## Build a polyphonic synth

Make the plugin an instrument, and add a `notes` signal for the editor's keyboard:

```toml
[plugin]
kind = "instrument"

[midi]
voices = 16

[[signal]]
key = "notes"
kind = "notes"
```

Implement `Voice` and let `Polyphony` handle voice allocation, as the instrument template
does:

```rust
impl Voice for SynthVoice {
    fn start(&mut self, note: NoteStart) { /* key, velocity: reset the envelope */ }
    fn release(&mut self) { /* start the release */ }
    fn stop(&mut self) { /* silence now */ }
    fn is_finished(&self) -> bool { /* release done */ }
}

// Dsp::new: Polyphony::new(voices)
// Dsp::process:
self.poly.process(block, |span, _block| {
    let range = span.range();
    span.for_each(|voice, expression, bend| {
        let pitch = voice.key as f32 + bend + expression.tuning;
        // render frames `range` into a mix buffer
    });
}, |_other_event| {});
```

```tsx
<PianoKeyboard signal="notes" />
```

Mono, legato, unison and glide are settings on the same `Polyphony`, such as
`set_mode(VoiceMode::Mono)` and `set_unison(n)`. For MPE, set `[midi] mpe = true` and
create it with `Polyphony::new(voices).with_mpe(Mpe::default())`. `examples/synth` is a
complete instrument.

## Add presets

Factory presets are JSON files in `src-plugin/presets/`, with parameter values by key.
Users save their own from the editor:

```tsx
<PresetBrowser />   {/* factory and user presets, with Save */}
<ABToggle />
<UndoButtons keys />
```

Undo covers parameter changes, `setData` changes and the editor's own actions. A
transaction groups several into one named step:

```ts
client.history.beginTransaction("Add Point");
client.history.perform({ redo: () => points.push(p), undo: () => points.pop() });
client.setData({ points: points.length });
client.history.endTransaction();
```

[plugin-toml.md](plugin-toml.md#factory-presets) has the preset file format.

## Ship files with your plugin

Embed small files in the binary, where they can't go missing:

```rust
static IMPULSE: &[u8] = include_bytes!("../resources/hall.wav");
```

Name a folder in `[resources]` for files that must exist on disk, and for a sample
library shared by every format:

```toml
[resources]
bundled = "resources"
shared = "content"
```

Then load them off the audio thread, in `prepare_data` or a task, and stream large files
from disk:

```rust
use nova::audio_io::StreamingReader;
use nova::dsp::Interpolation;
use nova::dsp::source::{ResamplingSource, Source};

let path = nova_generated::RESOURCES
    .shared("pianos/grand/C4.flac")
    .ok_or("the piano samples aren't installed")?;
let reader = StreamingReader::open(path, 96_000)?;   // reads ahead on its own thread
let file_rate = f64::from(reader.sample_rate());
let mut source = ResamplingSource::new(reader, 2, Interpolation::Hermite, 4.0);
source.set_ratio(file_rate / sample_rate);           // play at the session's rate
source.prepare(sample_rate, max_block);
// In process: source.render(&mut out);
```

A `StreamingReader` is a `Source` like a file loaded into memory, so it fits the same
chains. [plugin-toml.md](plugin-toml.md#resources) says where each folder is installed.

## Send data between the editor and the DSP

`sendMessage(name, numbers)` sends up to 8 floats. For more, such as a drawn wavetable,
send bytes, and use `request` to ask the DSP for an answer:

```rust
use nova::plugin::Reply;
use nova::prelude::{Block, message_tag};

const TABLE: u32 = message_tag("table");
const PEAKS: u32 = message_tag("peaks");

impl nova::plugin::Dsp for MyDsp {
    type Sample = f32;

    // Runs on the audio thread at the start of a block. Copy into storage you
    // allocated in `new`.
    fn message_bytes(&mut self, tag: u32, data: &[u8], reply: &mut Reply<'_>) {
        match tag {
            TABLE => self.table.copy_from_le_bytes(data), // your own decoding
            // A request: the editor's promise resolves with what's written here.
            PEAKS if reply.is_request() => {
                reply.write_f32s(&self.peaks);
            }
            _ => {}
        }
    }
    fn process(&mut self, block: &mut Block<'_>) {
        // ...
        block.send_bytes_to_editor(message_tag("scope"), &self.scope_bytes);
    }
    // ...
}
```

```tsx
const nova = useNova();
await nova.sendBytes("table", new Float32Array(table).buffer);
const answer = await nova.request("peaks"); // rejects after 2 s without an answer
const peaks = new Float32Array(answer.buffer);
useBytes("scope", (bytes) => drawScope(bytes));
```

Messages of each kind arrive in order, but floats and bytes aren't ordered with each
other.

## Take files dropped on the editor

A sampler loads samples dropped on its pads. Listening with `useFileDrop` lets files from
other apps in; the page shows where a drag is with its usual drag events, and each drop
arrives with the files' paths and the element under them:

```tsx
function Pad({ index }: { index: number }) {
  const nova = useNova();
  const [over, setOver] = useState(false);
  useFileDrop(({ paths, target }) => {
    if (target?.closest(`[data-pad="${index}"]`)) {
      void nova.callMain("load-sample", { pad: index, path: paths[0] });
    }
  }, ["wav", "aif", "aiff", "flac"]);
  return (
    <div
      data-pad={index}
      className={over ? "pad over" : "pad"}
      onDragEnter={() => setOver(true)}
      onDragLeave={() => setOver(false)}
      onDrop={() => setOver(false)}
    />
  );
}
```

Only files with the extensions given are delivered (any file without). Dropped paths count
as chosen by the user, as with `openFile`, so the page may load them or show them with
`revealPath`. Drops are refused while nothing listens, and links or text dragged in never
navigate the editor away.

## Drag a file out to the DAW

A plugin that renders audio lets the user drag the result onto a track. It writes the
file into its data folder (`nova::plugin::paths::plugin_data`), then the page starts the
drag once the pointer moves with the button held:

```tsx
function Take({ path }: { path: string }) {
  const nova = useNova();
  const press = useRef<{ x: number; y: number } | null>(null);
  return (
    <div
      className="take"
      style={{ userSelect: "none", touchAction: "none" }}
      onPointerDown={(event) => {
        if (event.button === 0) press.current = { x: event.clientX, y: event.clientY };
      }}
      onPointerMove={(event) => {
        const start = press.current;
        if (!start || (event.buttons & 1) === 0) return;
        if (Math.hypot(event.clientX - start.x, event.clientY - start.y) < 4) return;
        press.current = null;
        // The system's drag takes over from the press and carries the file.
        void nova.dragFiles([path]);
      }}
      onPointerUp={() => {
        press.current = null;
      }}
    >
      Drag to your DAW
    </div>
  );
}
```

`dragFiles` takes paths `revealPath` may show: files the user chose or dropped on the
editor, and the plugin's own folders. It rejects when no mouse button is held, and the
drag runs beside the editor and the audio thread, which keep going until the drop. The
gain example's Test tab drops files in, drags them back out and shows them.

## Call the main thread from the editor

Work that mustn't run on the audio thread, such as activating a licence key or reading a
file, goes to the plugin's main-thread side. The editor calls it with any JSON and gets
its answer; a result that takes a while comes back as an event:

```rust
struct Licence { checked: Arc<AtomicU8> }

impl MainThread for Licence {
    fn call(&mut self, name: &str, args: &Value, _: &mut MainContext<'_>) -> Result<Value, String> {
        match name {
            "activate" => {
                let key = args["key"].as_str().ok_or("no key")?.to_owned();
                let checked = self.checked.clone();
                // Off the host's UI thread; the result arrives at the next idle.
                std::thread::spawn(move || checked.store(check_online(&key), Ordering::Release));
                Ok(json!({ "checking": true }))
            }
            _ => Err(format!("no call {name}")),
        }
    }

    fn idle(&mut self, context: &mut MainContext<'_>) {
        match self.checked.swap(0, Ordering::AcqRel) {
            0 => {}
            result => _ = context.emit("licence", json!({ "licensed": result == 1 })),
        }
    }
}
```

```tsx
const nova = useNova();
await nova.callMain("activate", { key });
useEvent<{ licensed: boolean }>("licence", (state) => show(state));
```

`callMain` rejects with the plugin's error, and in the browser preview, which has no
main-thread side. Start long work with `nova::plugin::threads::spawn` rather than
`std::thread::spawn`: the plugin's library then waits for the thread before a host unloads
it (up to `threads::UNLOAD_WAIT`). A thread that may run longer checks
`threads::unloading()` and returns, or calls `threads::keep_loaded()` first. A native editor calls `EditorContext::call_main` and reads events with
`drain_events`.

## Run long work with progress

An analysis, a render or a download runs as a `threads::Job`: it reports its progress,
can be cancelled, and hands back its result. The main-thread side starts it when the
editor asks, and sends its progress on:

```rust
use nova::plugin::threads::Job;

impl MainThread for Analyser {
    fn call(&mut self, name: &str, _: &Value, _: &mut MainContext<'_>) -> Result<Value, String> {
        match name {
            "analyse" => {
                let take = self.take.clone();
                let job = Job::start("analyse", move |control| {
                    let mut notes = Vec::new();
                    for (index, chunk) in take.chunks(4096).enumerate() {
                        if control.is_cancelled() {
                            return None;
                        }
                        notes.extend(detect_notes(chunk));
                        control.set_progress(index as f32 * 4096.0 / take.len() as f32);
                    }
                    Some(notes)
                });
                self.job = Some(job.map_err(|error| error.to_string())?);
                Ok(Value::Null)
            }
            "cancel" => {
                self.job.as_ref().map(Job::cancel);
                Ok(Value::Null)
            }
            _ => Err(format!("no call {name}")),
        }
    }

    fn idle(&mut self, context: &mut MainContext<'_>) {
        let Some(job) = &mut self.job else { return };
        if !job.is_finished() {
            context.emit("progress", json!(job.progress()));
        } else if let Some(Ok(Some(notes))) = job.take_result() {
            context.emit("notes", json!(notes));
            self.job = None;
        }
    }
}
```

The editor calls `callMain("analyse")`, shows `useEvent("progress", ...)`, and calls
`callMain("cancel")` to stop it. The work stops by itself when the host is about to unload
the plugin, and the library waits for it first.

## Save what the plugin holds

The plugin data the editor edits is saved with the session. State the plugin keeps
itself, such as audio it captured or edits held in memory, goes in from its main-thread
side: `MainContext::set_data` changes the plugin data at any time, and `MainThread::save`
adds to each save as it happens.

```rust
impl MainThread for Recorder {
    fn message(&mut self, message: Message, context: &mut MainContext<'_>) {
        // The DSP says a take finished; its samples are in a buffer the two share.
        if message.tag == message_tag("take-done") {
            let mut data = context.data();
            data.insert("takes".into(), json!(self.takes.len()));
            context.set_data(data);
        }
    }

    fn save(&mut self, data: &mut DataMap, _: &mut MainContext<'_>) {
        data.insert("audio".into(), nova::plugin::data::bytes_value(&self.take_as_wav()));
    }
}
```

What `save` adds goes into the saved state only. A state load hands it back as the
plugin data, to `Dsp::prepare_data` (decode it with `data::bytes_from`) and the editor.
Set `Dsp::COMPRESS_STATE` for a state that carries much audio.

## Add MIDI learn

Set `learn = true` in `[midi]` and users can assign a MIDI controller to any parameter.
The editor starts learning with `client.learnMidi(key)`, and mappings are saved with the
session.

To handle it yourself, listen to the MIDI the DSP receives:

```tsx
const nova = useNova();
const [learning, setLearning] = useState<string | null>(null); // a parameter key
useMidiInput(([status, controller]) => {
  if (learning && (status & 0xf0) === 0xb0) {
    // Plugin data: saved with the session, and the DSP gets it (`Dsp::prepare_data`).
    nova.setData({ [`cc${controller}`]: learning });
    setLearning(null);
  }
});
```

## Add items to the parameter menu

Right-clicking a `Knob` or an image control opens the parameter's menu
(`client.showParamMenu`): the host's own where it has one, and Nova's where it has none
(AU and LV2 hosts, the standalone). Nova's menu is the same in every format and on every
platform: Enter Value…, Reset to Default, then the MIDI learn items and your own. Add
your own from the main-thread side, and they show in host menus too:

```rust
impl MainThread for Main {
    fn context_menu(&mut self, target: ContextMenuTarget, items: &mut Vec<ContextMenuItem>) {
        if target == ContextMenuTarget::Param(nova_generated::param::CUTOFF) {
            items.push(ContextMenuItem::Entry {
                label: "Copy Curve".into(),
                action_id: 1,
                enabled: true,
                checked: false,
            });
        }
    }

    fn context_menu_action(&mut self, _: ContextMenuTarget, action_id: u32, _: &mut MainContext<'_>) {
        if action_id == 1 {
            self.copy_curve();
        }
    }
}
```

To draw the menu yourself, pass `{ own: false }` to `showParamMenu` and show
`client.paramMenu(key)` when it resolves false. A native editor gets the same items from
`EditorContext::param_menu` (`param_menu` in `nova_editor_host`).

## Test your plugin

Test the DSP alone with `OfflineRunner`, or through the real CLAP entry with
`test_host!`:

```rust
// `input` is one channel: a Vec<f32>.
let stereo = vec![input.clone(), input];

// The DSP alone (fast)
let mut runner = OfflineRunner::<MyDsp>::new(&nova_generated::PLUGIN, 48_000.0, 256, 2);
runner.set_param("cutoff", 500.0);
let (output, _) = runner.render(&stereo, &[], false);

// Through the CLAP entry, as a DAW drives it (in tests/)
use nova::plugin::testing::TestEvent;
let mut host = nova::test_host!(my_plugin);
let out = host.process(256, &stereo, &[TestEvent::note_on(0, 60, 1.0, 1)], None);
assert!(nova::plugin::testing::peak(&out.audio[0]) > 0.0);
```

In debug builds, `OfflineRunner` aborts if `process` allocates. From the command line:

```sh
nova check                                              # bindings, tests, editor types
nova render --input loop.wav --out out.wav --param cutoff=500Hz
nova render --notes riff.mid --out synth.wav            # instruments
nova validate                                           # every validator
```

## Hot reload the DSP

Install a debug build once, then let `nova dev --hot` rebuild the DSP each time you save:

```sh
nova install
nova dev --hot
```

The plugin in your DAW picks up the new code the next time the host restarts it, keeping
its parameter values. [cli.md](cli.md#dsp-hot-reload) explains what reloads and what
doesn't.
