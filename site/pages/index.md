---
pageType: home
title: Freqlab Nova

hero:
  name: Freqlab Nova
  text: Audio plugins in Rust, with web or native editors.
  tagline: Write the DSP in Rust and describe the plugin in plugin.toml. Nova builds it as CLAP, VST3, AU, AUv3 and AAX plugins and a standalone app, and can run it on a web page.
  actions:
    - theme: brand
      text: Get started
      link: /start/setup
    - theme: alt
      text: Cookbook
      link: /guides/cookbook
    - theme: alt
      text: Examples
      link: /examples/

features:
  - title: plugin.toml
    details: Identity, formats, parameters, buses and signals are declared once. Rust and TypeScript bindings are generated from it.
    link: /reference/plugin-toml
  - title: The nova command
    details: new, dev, check, build, validate, render, export and bundle, each with JSON output for scripts.
    link: /reference/cli
  - title: Crates and features
    details: DSP, MIDI, audio files, OSC, hosting and the editors are separate crates and packages. A plugin without a web editor compiles no WebView code.
    link: /reference/modules
  - title: Examples
    details: Complete plugins, from a gain to a polyphonic synth. Some run here in the browser.
    link: /examples/
---

<div class="nova-home-status">

**0.1.0, the first release.** Validators and automated tests run on macOS, Windows and
Linux. It hasn't been tried in a DAW yet, the API may change in later 0.x releases, and AAX
is a preview.

</div>
