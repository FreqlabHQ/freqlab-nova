-- REAPER smoke test, run by .github/workflows/windows-test.yml.
--
-- For each plugin in NOVA_SMOKE_PLUGINS ("effect|VST3:Nova Gain;instrument|CLAP:Nova Synth"),
-- adds a track with a test tone (effects) or a few MIDI notes (instruments), inserts the
-- plugin, opens its editor in a floating window, waits so the harness can take a
-- screenshot, renders each track to NOVA_SMOKE_OUT/<track name>.wav, and writes
-- NOVA_SMOKE_OUT/results.json. The harness closes REAPER once results.json exists.

local out = os.getenv("NOVA_SMOKE_OUT")
local tone = os.getenv("NOVA_SMOKE_TONE")
local spec = os.getenv("NOVA_SMOKE_PLUGINS") or ""
local wait_seconds = tonumber(os.getenv("NOVA_SMOKE_EDITOR_WAIT") or "20")

local log_file = io.open(out .. "\\reaper-smoke.log", "w")
local function log(message)
  log_file:write(message .. "\n")
  log_file:flush()
end

local function json_string(value)
  return '"' .. tostring(value):gsub("\\", "\\\\"):gsub('"', '\\"') .. '"'
end

local entries = {}
for item in spec:gmatch("[^;]+") do
  local kind, name = item:match("^(%w+)|(.+)$")
  if kind then
    entries[#entries + 1] = { kind = kind, name = name }
  end
end
log("plugins: " .. #entries)

local function add_notes(track)
  local item = reaper.CreateNewMIDIItemInProj(track, 0, 3, false)
  local take = reaper.GetActiveTake(item)
  local ppq = 960
  local notes = { 60, 64, 67, 72 }
  for index, pitch in ipairs(notes) do
    local start = (index - 1) * ppq
    reaper.MIDI_InsertNote(take, false, false, start, start + ppq * 0.9, 0, pitch, 100, true)
  end
  reaper.MIDI_Sort(take)
end

local function add_tone(track)
  reaper.SetOnlyTrackSelected(track)
  reaper.SetEditCurPos(0, false, false)
  reaper.InsertMedia(tone, 0)
end

for index, entry in ipairs(entries) do
  reaper.InsertTrackAtIndex(index - 1, true)
  local track = reaper.GetTrack(0, index - 1)
  local label = string.format("%02d %s", index, entry.name:gsub("[:]", " "))
  reaper.GetSetMediaTrackInfo_String(track, "P_NAME", label, true)
  if entry.kind == "instrument" then
    add_notes(track)
  else
    add_tone(track)
  end
  entry.track = track
  entry.label = label
  entry.fx = reaper.TrackFX_AddByName(track, entry.name, false, -1)
  log(string.format("%s: fx index %d", entry.name, entry.fx))
  if entry.fx >= 0 then
    reaper.TrackFX_Show(track, entry.fx, 3)
  end
end

local started = reaper.time_precise()

local function finish()
  for _, entry in ipairs(entries) do
    entry.editor_open = entry.fx >= 0 and reaper.TrackFX_GetFloatingWindow(entry.track, entry.fx) ~= nil
    if entry.fx >= 0 then
      local _, fx_name = reaper.TrackFX_GetFXName(entry.track, entry.fx, "")
      entry.fx_name = fx_name
      entry.params = reaper.TrackFX_GetNumParams(entry.track, entry.fx)
    end
  end

  -- Render every track as its own file (stems of selected tracks), whole project.
  for _, entry in ipairs(entries) do
    reaper.SetTrackSelected(entry.track, true)
  end
  reaper.GetSetProjectInfo_String(0, "RENDER_FILE", out, true)
  reaper.GetSetProjectInfo_String(0, "RENDER_PATTERN", "$track", true)
  reaper.GetSetProjectInfo(0, "RENDER_SETTINGS", 2, true)
  reaper.GetSetProjectInfo(0, "RENDER_BOUNDSFLAG", 1, true)
  reaper.GetSetProjectInfo(0, "RENDER_SRATE", 48000, true)
  reaper.GetSetProjectInfo(0, "RENDER_CHANNELS", 2, true)
  log("rendering")
  reaper.Main_OnCommand(42230, 0) -- Render project, most recent settings, auto-close
  log("rendered")

  local parts = {}
  for _, entry in ipairs(entries) do
    parts[#parts + 1] = string.format(
      '{"kind":%s,"name":%s,"track":%s,"fx_index":%d,"fx_name":%s,"params":%d,"editor_open":%s}',
      json_string(entry.kind), json_string(entry.name), json_string(entry.label), entry.fx,
      json_string(entry.fx_name or ""), entry.params or -1, tostring(entry.editor_open))
  end
  local results = io.open(out .. "\\results.json", "w")
  results:write('{"reaper":' .. json_string(reaper.GetAppVersion()) .. ',"plugins":[' .. table.concat(parts, ",") .. "]}\n")
  results:close()
  log("done")
end

-- Give WebView2 editors time to load (and the harness time for a screenshot).
local function wait()
  if reaper.time_precise() - started < wait_seconds then
    reaper.defer(wait)
  else
    finish()
  end
end
wait()
