// The hosted plugin's presets: the user's first, then the plugin's own and its preset
// files by category, with search, and a form that saves the plugin's state as a preset.
import { type FormEvent, type ReactNode, useState } from "react";

import { hostedBuild, useRack, useRackData } from "./context";
import type { PluginPreset, PresetList } from "./types";

/** A preset's category, for grouping ("Other" when it has none). */
function group(preset: PluginPreset): string {
  return preset.category || "Other";
}

/** The plugin's presets matching `text`, grouped by category in the order they came. */
function grouped(presets: PluginPreset[], text: string): [string, PluginPreset[]][] {
  const wanted = text.trim().toLowerCase();
  const groups = new Map<string, PluginPreset[]>();
  for (const preset of presets) {
    const haystack = `${preset.name} ${preset.category} ${preset.creator}`.toLowerCase();
    if (wanted && !haystack.includes(wanted)) continue;
    const list = groups.get(group(preset)) ?? [];
    list.push(preset);
    groups.set(group(preset), list);
  }
  return [...groups];
}

/** Saves the plugin's state as the user's preset, under a name the user types. */
function SavePreset({ list }: { list: PresetList }) {
  const { run } = useRack();
  const [name, setName] = useState("");
  const replaces = list.user.includes(name.trim());
  const save = (event: FormEvent) => {
    event.preventDefault();
    const chosen = name.trim();
    if (!chosen) return;
    void run((client) => client.saveUserPreset(chosen)).then((saved) => saved && setName(""));
  };
  if (!list.canSave) return <p className="nhk-muted">This rack has no folder to keep presets in.</p>;
  return (
    <form className="nhk-preset-save" onSubmit={save}>
      <input
        className="nhk-search"
        aria-label="Preset name"
        placeholder="Save the current sound as…"
        maxLength={120}
        value={name}
        onChange={(event) => setName(event.target.value)}
      />
      <button type="submit" className="nhk-button nhk-primary" disabled={!name.trim()}>
        {replaces ? "Replace" : "Save"}
      </button>
    </form>
  );
}

/** The hosted plugin's presets and the user's: click one to load it. */
export function PresetBrowser() {
  const { run } = useRack();
  const list = useRackData((client) => client.presets(), { watch: hostedBuild });
  const [text, setText] = useState("");
  if (!list) return <p className="nhk-muted">Looking for presets…</p>;
  const wanted = text.trim().toLowerCase();
  const user = list.user.filter((name) => !wanted || name.toLowerCase().includes(wanted));
  const groups = grouped(list.plugin, text);
  const row = (label: string, current: boolean, load: () => void, extra?: ReactNode) => (
    <li key={label} className="nhk-preset" aria-current={current || undefined}>
      <button type="button" className="nhk-preset-load" onClick={load}>
        {label}
      </button>
      {extra}
    </li>
  );
  return (
    <div className="nhk-presets">
      <input
        className="nhk-search"
        type="search"
        aria-label="Search presets"
        placeholder="Search presets"
        value={text}
        onChange={(event) => setText(event.target.value)}
      />
      <SavePreset list={list} />
      <div className="nhk-preset-lists">
        {list.user.length ? (
          <section aria-label="Your presets">
            <h3>Yours</h3>
            <ul>
              {user.map((name) =>
                row(
                  name,
                  list.current === name,
                  () => void run((client) => client.loadUserPreset(name)),
                  <button
                    type="button"
                    className="nhk-icon-button"
                    aria-label={`Delete ${name}`}
                    title="Delete this preset"
                    onClick={() => void run((client) => client.deleteUserPreset(name))}
                  >
                    ×
                  </button>,
                ),
              )}
            </ul>
          </section>
        ) : null}
        {groups.map(([category, presets]) => (
          <section key={category} aria-label={category}>
            <h3>{category}</h3>
            <ul>
              {presets.map((preset) =>
                row(
                  preset.name,
                  list.current === preset.name,
                  () => void run((client) => client.loadPreset(preset.preset)),
                  preset.creator ? <span className="nhk-muted">{preset.creator}</span> : undefined,
                ),
              )}
            </ul>
          </section>
        ))}
        {!list.plugin.length && !list.user.length ? (
          <p className="nhk-muted">This plugin has no presets of its own. Save the current sound to make one.</p>
        ) : null}
      </div>
    </div>
  );
}
