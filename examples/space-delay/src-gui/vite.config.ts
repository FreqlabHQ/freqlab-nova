import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

export default defineConfig({
  plugins: [react({ babel: { plugins: ["babel-plugin-react-compiler"] } })],
  server: {
    // Debug plugins load the editor from 127.0.0.1; `localhost` may bind only to the IPv6
    // loopback on some machines, which shows a black editor.
    host: "127.0.0.1",
    port: 5173,
    strictPort: true,
  },
  build: {
    outDir: "dist",
    emptyOutDir: true,
    // macOS 12 ships Safari 15's WebKit, the oldest WKWebView Nova targets.
    target: "safari15",
    // three.js alone is larger than Vite's default warning size.
    chunkSizeWarningLimit: 1500,
  },
});
