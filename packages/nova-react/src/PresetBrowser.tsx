import { reportAs } from "@freqlab/nova-core";
import { useState } from "react";

import { usePresets, useUserPresets } from "./hooks";

/**
 * Which option a preset list shows. The plugin records the preset loaded last in the
 * editor state: a factory preset's key, or a user preset's name (user options are
 * `user:<path>`). A pick made here wins while the recorded preset is still the one from
 * before the pick (the plugin's update is on its way) or is that pick's name; once the
 * recorded preset changes to anything else (the host loaded one), it follows that.
 * @internal Exported for tests.
 */
export function presetSelection(
  current: string | undefined,
  factory: readonly { key: string }[],
  user: readonly { name: string; path: string }[],
  pick: { value: string; base: string | undefined } | undefined,
): string {
  if (pick) {
    const picked = pick.value.startsWith("user:")
      ? user.find((preset) => `user:${preset.path}` === pick.value)?.name
      : pick.value;
    if (current === pick.base || current === picked) return pick.value;
  }
  if (current === undefined) return "";
  if (factory.some((preset) => preset.key === current)) return current;
  const named = user.find((preset) => preset.name === current);
  return named ? `user:${named.path}` : "";
}

/** Factory and user presets in one list, with save. */
export function PresetBrowser() {
  const factory = usePresets();
  const user = useUserPresets();
  const [name, setName] = useState("");
  // The option picked here, and the recorded preset when it was picked.
  const [pick, setPick] = useState<{ value: string; base: string | undefined } | undefined>(undefined);
  const selected = presetSelection(factory.current, factory.presets, user.presets, pick);
  return (
    <div className="nova-presets">
      <select
        aria-label="Preset"
        value={selected}
        onChange={(event) => {
          const value = event.target.value;
          if (!value) return;
          const picked = { value, base: factory.current };
          setPick(picked);
          const [load, what] = value.startsWith("user:")
            ? [user.load(value.slice(5)), value.slice(5)]
            : [factory.load(value), value];
          // A load that fails changes nothing: drop the pick (unless a newer one replaced
          // it) so the list shows the recorded preset again.
          void load.catch((error: unknown) => {
            setPick((current) => (current === picked ? undefined : current));
            reportAs(`loading the preset ${what}`)(error);
          });
        }}
      >
        <option value="" disabled>
          Presets
        </option>
        {factory.presets.length > 0 && (
          <optgroup label="Factory">
            {factory.presets.map((preset) => (
              <option key={preset.key} value={preset.key}>
                {preset.name}
              </option>
            ))}
          </optgroup>
        )}
        {user.presets.length > 0 && (
          <optgroup label="User">
            {user.presets.map((preset) => (
              <option key={preset.path} value={`user:${preset.path}`}>
                {preset.name}
              </option>
            ))}
          </optgroup>
        )}
      </select>
      <form
        className="nova-presets-save"
        onSubmit={(event) => {
          event.preventDefault();
          const trimmed = name.trim();
          if (!trimmed) return;
          void user
            .save(trimmed)
            .then((path) => {
              setName("");
              setPick({ value: `user:${path}`, base: factory.current });
            })
            .catch(reportAs(`saving the preset ${trimmed}`));
        }}
      >
        <input
          aria-label="Preset name"
          placeholder="Save as…"
          value={name}
          onChange={(event) => setName(event.target.value)}
        />
        <button type="submit" disabled={!name.trim()}>
          Save
        </button>
      </form>
    </div>
  );
}
