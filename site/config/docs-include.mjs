// How a site page renders a docs/ file in place: `<!--@include: docs/setup.md-->`, or one
// `<!-- #region name -->` of it with `<!--@include: docs/x.md#name-->`.
//
// Rspress applies `replaceRules` to a page's source both when it compiles the page and
// when it builds the search index, so an include expanded here is rendered, gets its
// headings in the outline and is searchable. The rule has no page path, which is why
// include paths are relative to the repository root rather than to the page.
//
// docs/ files link to each other by file name (`[cli.md](cli.md)`), which works on GitHub
// and in an editor. On the site those files sit at other routes, so an included file's
// relative links to a docs file become its route (DOC_ROUTES), and links to other markdown
// files (READMEs elsewhere in the repository) go to the repository. Rspress then checks
// every route and anchor the rewritten links point at, and fails the build on a dead one.

import { existsSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import remarkGfm from "remark-gfm";
import remarkParse from "remark-parse";
import { unified } from "unified";
import { DOC_ROUTES, repoFile } from "./pages.mjs";

const ROOT = new URL("../../", import.meta.url);
const DOCS = new URL("docs/", ROOT);

export const INCLUDE = /<!--\s*@include:\s*(.*?)\s*-->/g;
const REGION_MARKER = /^[ \t]*<!--\s*#(?:end)?region\b.*?-->[ \t]*\r?\n?/gm;

const parser = unified().use(remarkParse).use(remarkGfm);

function resolveTarget(target) {
  const [path, region] = target.split("#");
  if (!/^docs\/[\w.-]+\.md$/.test(path)) {
    throw new Error(`@include: ${target}: only a file directly in docs/ can be included (docs/<file>.md)`);
  }
  return { name: path.slice("docs/".length), region, file: fileURLToPath(new URL(path, ROOT)) };
}

/** The docs/ files a page includes. Throws on an include it can't read. */
export function includedFiles(source) {
  const includes = [...source.matchAll(INCLUDE)];
  const mentions = source.match(/@include\b/g)?.length ?? 0;
  if (mentions !== includes.length) {
    throw new Error("a malformed @include: write it as <!--@include: docs/<file>.md--> or docs/<file>.md#<region>");
  }
  return includes.map(([, target]) => {
    const { file } = resolveTarget(target);
    if (!existsSync(file)) throw new Error(`@include: ${target}: there is no such file`);
    return file;
  });
}

/**
 * A `replaceRules` replacement: the docs/ file (or region) that `match` names, with its links
 * rewritten.
 */
export function expandInclude(_match, target) {
  const { name, region, file } = resolveTarget(target);
  let text;
  try {
    text = readFileSync(file, "utf8");
  } catch (error) {
    throw new Error(`@include: ${target}: ${error.message}`, { cause: error });
  }
  if (region) text = extractRegion(text, region, name);
  return rewriteLinks(text.replace(REGION_MARKER, ""), name);
}

function extractRegion(text, region, name) {
  const escaped = region.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const start = new RegExp(`^[ \\t]*<!--\\s*#region\\s+${escaped}\\s*-->[ \\t]*\\r?\\n`, "m").exec(text);
  const end = new RegExp(`^[ \\t]*<!--\\s*#endregion(?:\\s+${escaped})?\\s*-->`, "m");
  const rest = start && text.slice(start.index + start[0].length);
  const stop = rest && end.exec(rest);
  if (!stop) throw new Error(`@include: docs/${name} has no "#region ${region}" ... "#endregion"`);
  return rest.slice(0, stop.index);
}

function rewrite(href) {
  if (/^([a-z]+:|\/|#)/i.test(href)) return href;
  const [path, hash] = href.split("#");
  if (!path.endsWith(".md")) return href;
  const name = path.replace(/^\.\//, "");
  const route = DOC_ROUTES[name];
  if (route) return hash ? `${route}#${hash}` : route;
  // Resolved against docs/, so `../tools/x.md` becomes `tools/x.md` in the repository.
  const file = new URL(name, DOCS);
  if (!file.href.startsWith(ROOT.href) || !existsSync(file)) {
    throw new Error(`a link to ${href}, which isn't a file in the repository`);
  }
  return repoFile(`${file.href.slice(ROOT.href.length)}${hash ? `#${hash}` : ""}`);
}

// Rewrites link and definition URLs in the markdown source, at the positions the parser
// found them, so the text stays the author's apart from the URLs.
function rewriteLinks(text, name) {
  const edits = [];
  const visit = (node) => {
    if ((node.type === "link" || node.type === "definition") && node.position) {
      const url = rewrite(node.url);
      if (url !== node.url) {
        // A link's URL follows `](`, after its text; a definition's follows `]:`.
        const from =
          node.type === "link"
            ? (node.children.at(-1)?.position?.end.offset ?? node.position.start.offset)
            : node.position.start.offset;
        const marker = text.indexOf(node.type === "link" ? "](" : "]:", from);
        let at = marker + 2;
        while (/[ \t<]/.test(text[at])) at += 1;
        if (marker < 0 || !text.startsWith(node.url, at)) {
          throw new Error(
            `docs/${name}: can't find the link to ${node.url} at line ${node.position.start.line}; write it as [text](${node.url})`,
          );
        }
        edits.push([at, node.url.length, url]);
      }
    }
    node.children?.forEach(visit);
  };
  try {
    visit(parser.parse(text));
  } catch (error) {
    throw new Error(`docs/${name}: ${error.message}`, { cause: error });
  }
  edits.sort((a, b) => b[0] - a[0]);
  for (const [at, length, url] of edits) text = text.slice(0, at) + url + text.slice(at + length);
  return text;
}
