// ESLint for Nova's TypeScript: the packages, the example editors, the standalone app's
// settings page, the site, the browser tests and the templates (`pnpm lint`). Type-aware
// rules run wherever a tsconfig covers the file; the templates (which only type-check
// inside a generated project) and plain scripts get the syntax-only rules. `pnpm lint` runs
// ESLint once per workspace package and once for the rest: each process holds only its own
// package's TypeScript program, where one process over every package outgrows Node's
// default heap.
import js from "@eslint/js";
import reactHooks from "eslint-plugin-react-hooks";
import globals from "globals";
import tseslint from "typescript-eslint";

const tests = ["**/test/**", "tests/browser/**"];
const untyped = ["templates/**", "**/*.mjs", "tests/browser/wam/**"];

export default tseslint.config(
  {
    ignores: [
      "**/dist/**",
      "**/node_modules/**",
      "**/*.generated.ts",
      "site/doc_build/**",
      "site/public/**",
      "tests/browser/test-results/**",
    ],
  },
  js.configs.recommended,
  ...tseslint.configs.recommendedTypeChecked,
  reactHooks.configs.flat.recommended,
  {
    languageOptions: {
      globals: { ...globals.browser, ...globals.node },
      parserOptions: { projectService: true, tsconfigRootDir: import.meta.dirname },
    },
    rules: {
      "@typescript-eslint/consistent-type-imports": ["error", { fixStyle: "inline-type-imports" }],
      "@typescript-eslint/no-unused-vars": ["error", { argsIgnorePattern: "^_", varsIgnorePattern: "^_" }],
      // `NovaRegister` is empty until a plugin's bindings merge their keys into it.
      "@typescript-eslint/no-empty-object-type": ["error", { allowWithName: "Register$" }],
    },
  },
  {
    // Test doubles implement async interfaces without awaiting, and assertions name
    // methods (`expect(client.set)`) without calling them.
    files: tests,
    rules: {
      "@typescript-eslint/require-await": "off",
      "@typescript-eslint/unbound-method": "off",
    },
  },
  {
    files: untyped,
    ...tseslint.configs.disableTypeChecked,
  },
);
