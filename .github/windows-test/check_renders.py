# Checks the REAPER smoke test: every plugin loaded, its editor window
# opened, and its track rendered audible, finite audio. Prints a summary and a GitHub
# step summary table; exits 1 on any failure.
import json
import math
import os
import struct
import sys
import wave


def peak_dbfs(path):
    with wave.open(path, "rb") as wav:
        width = wav.getsampwidth()
        data = wav.readframes(wav.getnframes())
    if width == 2:
        samples = struct.unpack(f"<{len(data) // 2}h", data)
        scale = 32768.0
    elif width == 3:
        samples = [
            int.from_bytes(data[i : i + 3], "little", signed=True) for i in range(0, len(data), 3)
        ]
        scale = 8388608.0
    elif width == 4:
        # REAPER writes 32-bit float WAVs as format 3; wave reads the bytes regardless.
        samples = struct.unpack(f"<{len(data) // 4}f", data)
        if any(not math.isfinite(s) for s in samples):
            return float("nan")
        scale = 1.0
    else:
        raise ValueError(f"unexpected sample width {width}")
    peak = max((abs(s) for s in samples), default=0) / scale
    return 20 * math.log10(peak) if peak > 0 else float("-inf")


def main():
    results = json.load(open(sys.argv[1], encoding="utf-8"))
    out = sys.argv[2]
    rows = []
    failed = False
    for plugin in results["plugins"]:
        problems = []
        if plugin["fx_index"] < 0:
            problems.append("didn't load")
        if not plugin["editor_open"]:
            problems.append("editor didn't open")
        render = os.path.join(out, plugin["track"] + ".wav")
        peak = None
        if not os.path.exists(render):
            problems.append("no render")
        else:
            try:
                peak = peak_dbfs(render)
            except (wave.Error, ValueError) as error:
                problems.append(f"unreadable render ({error})")
            else:
                if math.isnan(peak):
                    problems.append("render has NaN or infinity")
                elif peak < -60:
                    problems.append(f"render is silent ({peak:.1f} dBFS)")
        failed |= bool(problems)
        peak_text = "" if peak is None else f"{peak:.1f} dBFS"
        rows.append((plugin["name"], plugin.get("fx_name", ""), peak_text, "; ".join(problems) or "ok"))
        print(f"{plugin['name']}: {rows[-1][3]} {peak_text}")

    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a", encoding="utf-8") as handle:
            handle.write(f"### REAPER smoke test ({results.get('reaper', '')})\n\n")
            handle.write("| Plugin | REAPER's name | Render peak | Result |\n| --- | --- | --- | --- |\n")
            for row in rows:
                handle.write("| " + " | ".join(row) + " |\n")
    sys.exit(1 if failed else 0)


main()
