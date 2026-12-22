# Nova project templates

`nova new` assembles a project from these layers:

| Layer | Becomes | Notes |
| --- | --- | --- |
| `project/` | the project root | the Cargo workspace, `.gitignore`, README, `AGENTS.md` |
| `project-web/` | the project root | `package.json` and the pnpm workspace, for a project with a web editor |
| `plugin/common/` and `plugin/<kind>/` | `src-plugin/` | `effect` or `instrument` |
| `ui/common/`, `ui/kind/<kind>/`, `ui/r3f-common/` (R3F options) and `ui/<option>/` | `src-gui/` | `--ui dom`, `r3f-hybrid` or `r3f-full` |
| `native/` | `src-plugin/` | `--ui native`: the plugin's own view, no `src-gui/` |
| `rack/project/`, `rack/plugin/`, `rack/ui/` | the root's `Cargo.toml`, `src-plugin/`, `src-gui/` | `--kind rack` only, after `project/` and `project-web/` (no `plugin/` or `ui/` layers) |
| `rack/variant/<variant>/` | `src-plugin/` | `--kind rack`: the plugin.toml of `--rack-variant effect`, `surround` or `note-effect` |

`--ui none` takes `project/` and `plugin/` alone.

Files ending in `.tmpl` have their placeholders filled and the suffix dropped; everything
else is copied as is. A value inside a double-quoted string in a `.toml`, `.json`, `.ts`
or `.rs` file is escaped for that string (a vendor like `Dave "Wave" Audio` stays valid),
and HTML-escaped in `.html`. The project's values:

| Placeholder | Example |
| --- | --- |
| `{{NAME}}` | `Space Delay` |
| `{{CRATE}}` | `space_delay` |
| `{{SLUG}}` | `space-delay` |
| `{{ID}}` | `com.you.space-delay` |
| `{{VENDOR}}` | `You` |
| `{{AU_MANUFACTURER}}` / `{{AU_SUBTYPE}}` | `Youx` / `Sp` + two characters hashed from the ID (`Spb3`), so similar names don't collide |
| `{{VST3_COMPONENT}}` | a random UUID |
| `{{NOVA_PATH}}` | the Nova checkout, absolute |
| `{{YEAR}}` | `2026` |

Ten more depend on the editor (`--ui`). Those that add whole lines are empty when they
don't apply and otherwise start with a line break, so a template puts them at the end of
the line before:

| Placeholder | Filled with |
| --- | --- |
| `{{NOVA_FEATURE}}` | `nova`'s feature in `Cargo.toml`: `editor`, `native-editor` or `plugin` |
| `{{UI_SECTION}}` | the keys of plugin.toml's `[ui]` |
| `{{NATIVE_EDITOR_DEPENDENCIES}}` | the native editor's platform crates in `Cargo.toml` |
| `{{DSP_EDITOR}}` / `{{EDITOR_MODULE}}` | `Dsp::editor` and `mod editor;` in `lib.rs`, for the native editor |
| `{{EDITOR_SUMMARY}}` | the editor in a few words, for `AGENTS.md` and the project README |
| `{{EDITOR_LAYOUT_ROWS}}` / `{{EDITOR_COMMAND_ROWS}}` / `{{EDITOR_RULES}}` | the editor's rows and rules in `AGENTS.md` |
| `{{README_EDITOR}}` | the editor's line in the project README |

Generated files (`params.lock`, `src-gui/src/nova.generated.ts`) are not templates:
`nova new` runs codegen after copying.

`project/` also writes `AGENTS.md` (rules and commands for coding agents, pointing at
Nova's docs) and a `CLAUDE.md` that imports it.
