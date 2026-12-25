#!/usr/bin/env python3
"""Downloads the pinned open-source plugins in zoo.json into a scratch folder, checks each
one with Nova's host (the plugin_zoo example) and writes a report. Run it with `python3 -I`
so nothing in the current folder or the downloads can be imported. See README.md."""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request
import xml.etree.ElementTree as ET
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
BUNDLE_SUFFIXES = (".clap", ".vst3", ".component")
FORMAT_OF_SUFFIX = {".clap": "clap", ".vst3": "vst3", ".component": "au"}


def log(message):
    print(f"[zoo] {message}", file=sys.stderr, flush=True)


def disk_use(path):
    total = 0
    for root, dirs, files in os.walk(path, followlinks=False):
        for name in files:
            try:
                total += os.lstat(os.path.join(root, name)).st_size
            except OSError:
                pass
    return total


class Peak:
    """The zoo's largest size seen, sampled after each download and extraction (the moments
    it can only have grown since the last sample)."""

    def __init__(self, zoo):
        self.zoo = zoo
        self.bytes = 0

    def sample(self):
        self.bytes = max(self.bytes, disk_use(self.zoo))
        return self.bytes


def sha256_of(path):
    digest = hashlib.sha256()
    with open(path, "rb") as file:
        for chunk in iter(lambda: file.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def download(url, target):
    # urllib follows GitHub's redirect to its asset host; a user agent is required there.
    request = urllib.request.Request(url, headers={"User-Agent": "plugin-zoo"})
    with urllib.request.urlopen(request, timeout=60) as response, open(target, "wb") as out:
        shutil.copyfileobj(response, out, 1 << 20)


def find_bundles(root):
    """Plugin bundles under root, not looking inside a bundle once found."""
    found = []
    for current, dirs, files in os.walk(root):
        for name in list(dirs) + files:
            if name.lower().endswith(BUNDLE_SUFFIXES):
                found.append(Path(current) / name)
        dirs[:] = [d for d in dirs if not d.lower().endswith(BUNDLE_SUFFIXES)]
    return found


def expand_pkg(pkg, work):
    out = work / ("pkg-" + pkg.stem.replace(" ", "_"))
    subprocess.run(["pkgutil", "--expand-full", str(pkg), str(out)], check=True,
                   stdout=subprocess.DEVNULL)
    return out


def collect(source_root, dest, formats, work, include=None):
    """Copies the wanted bundles from an extracted archive (expanding any installer
    packages in it) to dest. Symlinks are copied as links so nothing outside is pulled in.
    `include` limits it to bundles with these names (without extension)."""
    roots = [source_root]
    for pkg in [p for p in source_root.rglob("*.pkg") if p.is_file()]:
        roots.append(expand_pkg(pkg, work))
    copied = []
    for root in roots:
        for bundle in find_bundles(root):
            fmt = FORMAT_OF_SUFFIX[bundle.suffix.lower()]
            if fmt not in formats or (include and bundle.stem not in include):
                continue
            target = dest / fmt / bundle.name
            if target.exists():
                continue
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copytree(bundle, target, symlinks=True)
            copied.append(target)
    return copied


def extract(archive, dest, formats, work, peak, include=None):
    suffix = archive.suffix.lower()
    if suffix == ".zip":
        unpacked = work / "unzipped"
        # ditto keeps bundle symlinks and permissions as macOS zips store them.
        subprocess.run(["ditto", "-x", "-k", str(archive), str(unpacked)], check=True)
        peak.sample()
        return collect(unpacked, dest, formats, work, include)
    if archive.name.lower().endswith((".tar.gz", ".tgz")):
        unpacked = work / "untarred"
        unpacked.mkdir()
        # bsdtar refuses absolute paths and ".." members by default.
        subprocess.run(["tar", "-xzf", str(archive), "-C", str(unpacked)], check=True)
        peak.sample()
        return collect(unpacked, dest, formats, work, include)
    if suffix == ".pkg":
        return collect(expand_pkg(archive, work), dest, formats, work, include)
    if suffix == ".dmg":
        mount = work / "mount"
        mount.mkdir()
        # Some images carry a licence agreement that hdiutil asks to accept on stdin.
        subprocess.run(["hdiutil", "attach", "-nobrowse", "-readonly", "-noverify",
                        "-mountpoint", str(mount), str(archive)],
                       input=b"Y\n", check=True, stdout=subprocess.DEVNULL)
        try:
            return collect(mount, dest, formats, work, include)
        finally:
            peak.sample()
            subprocess.run(["hdiutil", "detach", "-force", str(mount)],
                           stdout=subprocess.DEVNULL)
    raise ValueError(f"unknown archive type: {archive.name}")


def install(entry, zoo, peak):
    """Downloads, verifies and extracts one plugin. Returns (status, detail, bundles)."""
    name = entry["name"]
    dest = zoo / "plugins" / name
    if dest.exists():
        bundles = find_bundles(dest)
        if bundles:
            return "installed", "already present", bundles
    # Each download gets its own fresh folder; nothing in it is ever executed.
    download_dir = Path(tempfile.mkdtemp(prefix=f"{name}-", dir=zoo / "downloads"))
    work = Path(tempfile.mkdtemp(prefix=f"{name}-", dir=zoo / "work"))
    archive = download_dir / Path(entry["url"]).name
    try:
        log(f"{name}: downloading {entry['url']}")
        download(entry["url"], archive)
        peak.sample()
        actual = sha256_of(archive)
        if actual != entry["sha256"]:
            return "hash-mismatch", f"expected {entry['sha256']}, got {actual}", []
        dest.mkdir(parents=True, exist_ok=True)
        bundles = extract(archive, dest, set(entry["formats"]), work, peak,
                          set(entry.get("include", [])))
        peak.sample()
        if not bundles:
            return "no-bundles", "the archive held no wanted bundles", []
        return "installed", f"{len(bundles)} bundles", bundles
    except Exception as error:  # one plugin's broken archive mustn't stop the others
        return "error", str(error), []
    finally:
        shutil.rmtree(download_dir, ignore_errors=True)
        shutil.rmtree(work, ignore_errors=True)


def target_dir():
    env = os.environ.get("CARGO_TARGET_DIR")
    if env:
        return Path(env)
    meta = subprocess.run(["cargo", "metadata", "--format-version", "1", "--no-deps"],
                          cwd=REPO, check=True, capture_output=True, text=True)
    return Path(json.loads(meta.stdout)["target_directory"])


def build():
    log("building the checker and nova-plugin-scanner")
    subprocess.run(["cargo", "build", "-p", "nova_plugin_host", "--features", "vst3",
                    "--example", "plugin_zoo", "--bin", "nova-plugin-scanner"],
                   cwd=REPO, check=True)
    target = target_dir() / "debug"
    return target / "examples" / "plugin_zoo", target / "nova-plugin-scanner"


def run_checker(checker, scanner, out, timeout, home, folders, presets=None):
    # Plugins write settings and user folders under the home directory (found through HOME,
    # or CFFIXED_USER_HOME for CoreFoundation); pointing both at the zoo keeps ~/Library
    # and ~/Documents untouched.
    env = dict(os.environ, HOME=str(home), CFFIXED_USER_HOME=str(home))
    command = [str(checker), "--scanner", str(scanner), "--out", str(out),
               "--timeout", str(timeout)]
    if presets:
        command += ["--presets", str(presets)]
    subprocess.run(command + [str(f) for f in folders], check=False, env=env)


# Element's binary XML wrapper: "VC2!", a little-endian length, the text and a NUL.
def element_xml_read(data):
    if data[:4] != b"VC2!":
        raise ValueError("not an Element XML state")
    length = int.from_bytes(data[4:8], "little")
    return ET.fromstring(data[8:8 + length].rstrip(b"\0"))


def element_xml_write(root):
    text = ET.tostring(root, encoding="utf-8", xml_declaration=True) + b"\0"
    return b"VC2!" + len(text).to_bytes(4, "little") + text


def element_session(template, child_format, child_path, learned=None):
    """An Element session (its CLAP state) with `child_path` added to the root graph.
    Without `learned` the child is unconnected: Element then reports the child's ports in
    the state it saves back (`learned`), which the second pass wires from Audio In through
    the child to Audio Out."""
    root = element_xml_read(template)
    graph = root.find("graphs/Node")
    nodes, arcs = graph.find("nodes"), graph.find("arcs")
    by_identifier = {n.get("identifier"): n for n in nodes.findall("Node")}
    audio_in, audio_out = by_identifier["audio.input"], by_identifier["audio.output"]
    if learned is None:
        ET.SubElement(nodes, "Node", {
            "id": str(max(int(n.get("id")) for n in nodes.findall("Node")) + 1),
            "type": "plugin", "format": child_format, "identifier": str(child_path),
            "name": Path(child_path).stem, "enabled": "1", "bypass": "0",
        })
        return element_xml_write(root)
    learned_nodes = element_xml_read(learned).find("graphs/Node/nodes")
    child = next((n for n in learned_nodes.findall("Node")
                  if n.get("identifier") == str(child_path)), None)
    if child is None:
        raise ValueError("Element didn't keep the child node; see its saved state")
    nodes.append(child)

    def audio_ports(node, flow):
        ports = [p for p in node.findall("ports/Port")
                 if p.get("type") == "audio" and p.get("flow") == flow]
        return sorted(ports, key=lambda p: int(p.get("channel")))

    wires = [(audio_in, child), (child, audio_out)]
    for source, dest in wires:
        for out_port, in_port in zip(audio_ports(source, "output"), audio_ports(dest, "input")):
            ET.SubElement(arcs, "Arc", {
                "sourceNode": source.get("id"), "sourcePort": out_port.get("index"),
                "destNode": dest.get("id"), "destPort": in_port.get("index"),
            })
    return element_xml_write(root)


def nesting(manifest, zoo, checker, scanner, timeout, home):
    """Nova -> a plugin-host plugin -> a zoo plugin, by giving the host a session that
    references the child (`nest` in zoo.json). Returns a summary for the report."""
    nest = manifest.get("nest")
    if not nest:
        return None
    report = zoo / "report"
    host_bundle = zoo / "plugins" / nest["host_bundle"]
    child = zoo / "plugins" / nest["child_bundle"]
    template = report / "logs" / f"{nest['host_slug']}.state"
    summary = {"host": str(host_bundle), "child": str(child)}
    if not (host_bundle.exists() and child.exists() and template.exists()):
        summary["status"] = "not run: the host, the child or the host's saved state is missing"
        return summary
    presets = report / "nested" / "presets"
    presets.mkdir(parents=True, exist_ok=True)
    preset = presets / f"{nest['host_slug']}.state"
    out_a, out_b = report / "nested" / "unwired", report / "nested" / "wired"
    preset.write_bytes(element_session(template.read_bytes(), nest["child_format"], child))
    run_checker(checker, scanner, out_a, timeout, home, [host_bundle], presets)
    learned = out_a / "logs" / f"{nest['host_slug']}.preset-saved.state"
    if not learned.exists():
        summary["status"] = "the host saved no state after loading the session"
        return summary
    try:
        wired = element_session(template.read_bytes(), nest["child_format"], child,
                                learned.read_bytes())
    except ValueError as error:
        summary["status"] = f"first pass: {error}"
        return summary
    preset.write_bytes(wired)
    run_checker(checker, scanner, out_b, timeout, home, [host_bundle], presets)
    saved = out_b / "logs" / f"{nest['host_slug']}.preset-saved.state"
    if saved.exists():
        root = element_xml_read(saved.read_bytes())
        node = next((n for n in root.findall("graphs/Node/nodes/Node")
                     if n.get("identifier") == str(child)), None)
        arcs = root.findall("graphs/Node/arcs/Arc")
        summary["child_loaded"] = node is not None and node.get("missing") != "1"
        summary["arcs"] = len(arcs)
        summary["missing_arcs"] = sum(1 for a in arcs if a.get("missing") == "1")
    for name, out in (("unwired", out_a), ("wired", out_b)):
        if (out / "results.json").exists():
            summary[name] = json.loads((out / "results.json").read_text())
            # The audio after the session loaded: silent unwired, the child's output wired.
            for row in summary[name]["rows"]:
                for step in row["steps"]:
                    if step["step"] == "deactivate":
                        summary[name + "_audio"] = step.get("detail", step["status"])
        if (out / "results.md").exists():
            summary[name + "_md"] = (out / "results.md").read_text()
    summary["status"] = "ran"
    return summary


def nesting_markdown(summary):
    if not summary:
        return ""
    lines = ["## Nesting: Nova -> host plugin -> zoo plugin", "",
             f"Host {summary['host']}, child {summary['child']}: {summary['status']}."]
    if "child_loaded" in summary:
        lines.append(f"Child loaded inside the host: {summary['child_loaded']}; "
                     f"{summary['arcs']} connections ({summary['missing_arcs']} missing).")
    for name in ("unwired", "wired"):
        if summary.get(name + "_audio"):
            lines.append(f"Audio after loading the {name} session: {summary[name + '_audio']}.")
    for name in ("unwired", "wired"):
        if summary.get(name + "_md"):
            lines += ["", f"### Pass: {name}", "",
                      summary[name + "_md"].replace("## Results", "").strip()]
    return "\n".join(lines) + "\n"


def markdown_report(manifest, installs, peak_bytes, results_md):
    lines = ["# Nova plugin zoo", "",
             "| Plugin | Framework | Version | Licence | Formats | SHA-256 | Install |",
             "|---|---|---|---|---|---|---|"]
    for entry in manifest["plugins"]:
        status, detail, _ = installs.get(entry["name"], ("not selected", "", []))
        lines.append(f"| {entry['title']} | {entry.get('framework', '?')} | {entry['version']} | "
                     f"{entry['licence']} | "
                     f"{', '.join(entry['formats'])} | `{entry['sha256'][:16]}...` | "
                     f"{status}{': ' + detail if detail else ''} |")
    notes = [f"- {e['title']}: {e['note']}" for e in manifest["plugins"] if e.get("note")]
    if notes:
        lines += ["", "Notes:", ""] + notes
    lines += ["", "Excluded:", ""]
    lines += [f"- {e['name']}: {e['reason']}" for e in manifest.get("excluded", [])]
    lines += ["", f"Peak zoo disk use: {peak_bytes / 1e6:.0f} MB", "", results_md]
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--zoo", default=os.environ.get("NOVA_PLUGIN_ZOO"),
                        help="scratch folder for downloads, plugins and the report "
                             "(or NOVA_PLUGIN_ZOO)")
    parser.add_argument("--only", nargs="*", help="plugin names from zoo.json to use")
    parser.add_argument("--no-check", action="store_true", help="install only")
    parser.add_argument("--timeout", type=int, default=240,
                        help="seconds each plugin's checks may take")
    parser.add_argument("--checker", help="a built plugin_zoo example (skips the build)")
    parser.add_argument("--scanner", help="a built nova-plugin-scanner (with --checker)")
    parser.add_argument("--clean", action="store_true",
                        help="afterwards delete everything in the zoo but the report")
    args = parser.parse_args()
    if not args.zoo:
        parser.error("give --zoo or set NOVA_PLUGIN_ZOO")
    zoo = Path(args.zoo).resolve()
    for sub in ("downloads", "work", "plugins", "report", "home"):
        (zoo / sub).mkdir(parents=True, exist_ok=True)

    manifest = json.loads((HERE / "zoo.json").read_text())
    entries = [e for e in manifest["plugins"] if not args.only or e["name"] in args.only]
    peak = Peak(zoo)
    installs = {}
    for entry in entries:
        installs[entry["name"]] = install(entry, zoo, peak)
        status, detail, _ = installs[entry["name"]]
        log(f"{entry['name']}: {status} ({detail}); zoo now {disk_use(zoo) / 1e6:.0f} MB")

    report = zoo / "report"
    results_md = ""
    results = None
    nested = None
    if not args.no_check:
        if args.checker:
            checker, scanner = Path(args.checker), Path(args.scanner)
        else:
            checker, scanner = build()
        folders = [zoo / "plugins" / e["name"] for e in entries
                   if installs[e["name"]][0] == "installed"]
        started = time.time()
        run_checker(checker, scanner, report, args.timeout, zoo / "home", folders)
        nested = nesting(manifest, zoo, checker, scanner, args.timeout, zoo / "home")
        log(f"checks took {time.time() - started:.0f} s")
        peak.sample()
        results_md = (report / "results.md").read_text() if (report / "results.md").exists() else ""
        if (report / "results.json").exists():
            results = json.loads((report / "results.json").read_text())

    (report / "report.md").write_text(markdown_report(manifest, installs, peak.bytes, results_md)
                                      + "\n" + nesting_markdown(nested))
    (report / "report.json").write_text(json.dumps({
        "plugins": entries,
        "excluded": manifest.get("excluded", []),
        "installs": {k: {"status": s, "detail": d, "bundles": [str(b) for b in bs]}
                     for k, (s, d, bs) in installs.items()},
        "peak_disk_bytes": peak.bytes,
        "results": results,
        "nesting": {k: v for k, v in (nested or {}).items() if not k.endswith("_md")},
    }, indent=2))
    log(f"report: {report / 'report.md'} and {report / 'report.json'}")

    if args.clean:
        for sub in ("downloads", "work", "plugins", "home"):
            shutil.rmtree(zoo / sub, ignore_errors=True)
        log(f"cleaned; {zoo} now holds only the report")


if __name__ == "__main__":
    main()
