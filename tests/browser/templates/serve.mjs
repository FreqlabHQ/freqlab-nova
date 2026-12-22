// Serves each template project's built editor at /<name>/ (see build.mjs):
//
//   node tests/browser/templates/serve.mjs <port> [out-dir]
import { createReadStream, existsSync, statSync } from "node:fs";
import { createServer } from "node:http";
import { extname, resolve, sep } from "node:path";

const port = Number(process.argv[2] ?? 4330);
const out = resolve(import.meta.dirname, "../../..", process.argv[3] ?? "target/template-tests");
const TYPES = {
  ".html": "text/html",
  ".js": "text/javascript",
  ".css": "text/css",
  ".json": "application/json",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".woff2": "font/woff2",
};

createServer((request, response) => {
  const path = decodeURIComponent(new URL(request.url ?? "/", "http://localhost").pathname);
  const [, project, ...rest] = path.split("/");
  const dist = resolve(out, project ?? "", "src-gui", "dist");
  let file = resolve(dist, rest.join("/") || "index.html");
  if (!file.startsWith(dist + sep) || !existsSync(file)) {
    response.writeHead(404).end();
    return;
  }
  if (statSync(file).isDirectory()) file = resolve(file, "index.html");
  response.writeHead(200, { "content-type": TYPES[extname(file)] ?? "application/octet-stream" });
  createReadStream(file).pipe(response);
}).listen(port, "127.0.0.1");
