// Runs before Rspress's MDX loader on every page: checks the page's includes and makes
// the docs/ files it includes dependencies of the page, so `rspress dev` recompiles the
// page when one of them changes. The includes themselves are expanded by `replaceRules`
// (docs-include.mjs).
import { includedFiles } from "./docs-include.mjs";

export default function includeLoader(source) {
  for (const file of includedFiles(source)) this.addDependency(file);
  return source;
}
