# @novonotes/webview-bridge

The TypeScript-side IPC bridge for [wxp](https://github.com/novonotes/wxp).
It exposes `invoke` and `Channel` for communicating with the Rust side of a wxp WebView.

## Installation

Freqlab Nova builds it from this copy as a pnpm workspace package (see `VENDORED.md`).

## Usage

For detailed usage of `invoke` and `Channel` including matching Rust-side code, see the
[wxp README](../wxp/README.md).
