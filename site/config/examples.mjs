// The example plugins, for the Examples pages, the sidebar and scripts/build-assets.mjs.
// `demo: true` examples get a `nova web` build in public/demos/<slug>/; the others say why
// they don't have one.

/**
 * @typedef {object} Example
 * @property {string} slug        URL segment and public/demos/ folder
 * @property {string} name        plugin.toml [plugin] name
 * @property {string} package     Cargo package
 * @property {"effect" | "instrument" | "note-effect" | "bundle"} kind
 * @property {string} ui          plugin.toml [ui] option
 * @property {boolean} demo       built for the web and embedded
 * @property {[number, number]} [size]  the editor's default size, for the demo frame
 * @property {string} [noDemo]    why there's no live demo
 */

/** @type {Example[]} */
export const EXAMPLES = [
  {
    slug: "gain",
    name: "Nova Gain",
    package: "nova_gain",
    kind: "effect",
    ui: "r3f-hybrid",
    demo: true,
    size: [640, 420],
  },
  {
    slug: "synth",
    name: "Nova Synth",
    package: "nova_synth",
    kind: "instrument",
    ui: "dom",
    demo: true,
    size: [720, 420],
  },
  { slug: "drive", name: "Nova Drive", package: "nova_drive", kind: "effect", ui: "dom", demo: true, size: [480, 300] },
  {
    slug: "space-delay",
    name: "Space Delay",
    package: "nova_space_delay",
    kind: "effect",
    ui: "r3f-hybrid",
    demo: true,
    size: [760, 480],
  },
  {
    slug: "ducker",
    name: "Nova Ducker",
    package: "nova_ducker",
    kind: "effect",
    ui: "dom",
    demo: false,
    noDemo: "It ducks the main input under a sidechain, and the web build connects only the main bus.",
  },
  {
    slug: "arp",
    name: "Nova Arp",
    package: "nova_arp",
    kind: "note-effect",
    ui: "dom",
    demo: false,
    noDemo: "Its output is MIDI notes, and a web page has no instrument after it to play them.",
  },
  {
    slug: "pair",
    name: "Nova Pair",
    package: "nova_pair",
    kind: "bundle",
    ui: "none",
    demo: false,
    noDemo: "Neither plugin has an editor, and the web build needs one.",
  },
  {
    slug: "widener",
    name: "Nova Widener",
    package: "nova_widener",
    kind: "effect",
    ui: "none",
    demo: false,
    noDemo: "It has no editor (hosts show their generic controls), and the web build needs one.",
  },
  {
    slug: "native-gain",
    name: "Nova Native Gain",
    package: "nova_native_gain",
    kind: "effect",
    ui: "native",
    demo: false,
    noDemo: "Its editor is native code (AppKit, Win32, X11), and the web build needs a web editor.",
  },
  {
    slug: "native-gain-cpp",
    name: "Nova Native Gain Cpp",
    package: "nova_native_gain_cpp",
    kind: "effect",
    ui: "native",
    demo: false,
    noDemo: "Its editor is native C++ code, and the web build needs a web editor.",
  },
  {
    slug: "egui-gain",
    name: "Nova Egui Gain",
    package: "nova_egui_gain",
    kind: "effect",
    ui: "native",
    demo: false,
    noDemo: "Its editor is egui drawn with OpenGL, and the web build needs a web editor.",
  },
  {
    slug: "dev-rack",
    name: "Nova Dev Rack",
    package: "nova_dev_rack",
    kind: "bundle",
    ui: "dom",
    demo: false,
    noDemo: "It hosts installed plugins, which a web page can't load.",
  },
  {
    slug: "rack",
    name: "Nova Rack",
    package: "nova_rack",
    kind: "effect",
    ui: "none",
    demo: false,
    noDemo: "It hosts another CLAP plugin, which a web page can't load.",
  },
  {
    slug: "spectral",
    name: "Nova Spectral",
    package: "nova_spectral",
    kind: "effect",
    ui: "none",
    demo: false,
    noDemo: "It has no editor (hosts show their generic controls), and the web build needs one.",
  },
];
