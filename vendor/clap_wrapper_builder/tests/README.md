# Wrapper regression tests

On Windows or macOS, build the release Nova Gain VST3 or AUv2 bundle, then run
the tests for the current platform:

```sh
cargo xtask build --release --target=vst3 # Windows; use --target=au on macOS
cargo xtask test-wrapper
```

[Freqlab Nova] On macOS the VST3 host (`vst3_wrapper`) also runs when the release
VST3 bundle exists, and `standalone_smoke` when the release standalone app does
(`--target=au,vst3,standalone`). Pick the plugin with `--artifact-dir` and `--bundle`,
e.g. `cargo xtask test-wrapper --artifact-dir arp --bundle "Nova Arp"`. The tests load
the builds of the default backends (Nova's native VST3, AU and standalone); to test
clap-wrapper's, build and test with `--backend vst3=wrapper,au=wrapper,standalone=wrapper`.
`standalone_device_lookup` always runs: it checks that the standalone finds the
audio devices saved in its settings by their stable id, then by name.

CTest registrations live in [CMakeLists.txt](CMakeLists.txt). Each test source
documents its purpose and any partial skips.
