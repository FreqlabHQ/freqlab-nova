#!/usr/bin/env python3
"""Runs the nova signal transport benchmark matrix and records the results.

Each case starts nova-signal-bench, waits for the pages to load and calibrate, then
measures the CPU time and memory of the benchmark process and its WebView processes over
a window while frames stream at 60 Hz.

  macOS:   WebKit runs in XPC services (com.apple.WebKit.*), which are not child
           processes, so the runner counts WebKit processes that started after the
           benchmark did. Close other WebKit apps (Safari, Mail) while it runs.
  Windows: WebView2 runs msedgewebview2.exe children; needs `pip install psutil`.
  Linux:   WebKitGTK processes are children; uses psutil if present, else ps.

Usage (from the repository root):
  cargo build --release -p nova_signal_bench
  python3 tools/signal-bench/run.py [--quick] [--out target/signal-bench]
"""

import argparse
import datetime
import json
import os
import platform
import re
import statistics
import subprocess
import sys
import time

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
EXE = "nova-signal-bench.exe" if os.name == "nt" else "nova-signal-bench"
BENCH = os.path.join(ROOT, "target", "release", EXE)
ENCODINGS = ("number-array", "base64", "fetch")
# (editors, batch bytes). 16 KB is the per-editor tick budget.
CASES = ((1, 1024), (1, 8192), (1, 65536), (8, 8192), (16, 8192), (16, 16384))
FRAMES = 720  # 12 s at 60 Hz
SETTLE_S = 4.0
WINDOW_S = 5.0

try:
    import psutil  # type: ignore
except ImportError:  # pragma: no cover - optional
    psutil = None


def parse_cputime(text):
    """ps TIME: [[dd-]hh:]mm:ss[.ss] -> seconds."""
    days = 0
    if "-" in text:
        day_text, text = text.split("-", 1)
        days = int(day_text)
    parts = [float(p) for p in text.split(":")]
    seconds = 0.0
    for part in parts:
        seconds = seconds * 60 + part
    return days * 86400 + seconds


def parse_etime(text):
    return parse_cputime(text)


def sample_ps(bench_pid, bench_age_s):
    """Returns {pid: (cpu_seconds, rss_kb, name)} for the bench and its WebKit processes."""
    out = subprocess.run(
        ["ps", "-A", "-o", "pid=,etime=,time=,rss=,comm="],
        capture_output=True, text=True, check=True,
    ).stdout
    procs = {}
    for line in out.splitlines():
        match = re.match(r"\s*(\d+)\s+(\S+)\s+(\S+)\s+(\d+)\s+(.*)$", line)
        if not match:
            continue
        pid, etime, cputime, rss, comm = match.groups()
        pid = int(pid)
        name = os.path.basename(comm)
        is_webkit = "WebKit" in comm or name.startswith("WebKit")
        if pid == bench_pid or (is_webkit and parse_etime(etime) <= bench_age_s + 1):
            procs[pid] = (parse_cputime(cputime), int(rss), name)
    return procs


def sample_psutil(bench_pid):
    procs = {}
    try:
        root = psutil.Process(bench_pid)
    except psutil.Error:
        return procs
    for proc in [root] + root.children(recursive=True):
        try:
            times = proc.cpu_times()
            memory = proc.memory_full_info()
            rss = getattr(memory, "uss", memory.rss)
            procs[proc.pid] = (times.user + times.system, rss // 1024, proc.name())
        except psutil.Error:
            pass
    return procs


def sample(bench_pid, started):
    if psutil is not None and sys.platform != "darwin":
        return sample_psutil(bench_pid)
    return sample_ps(bench_pid, time.time() - started)


def run_case(encoding, editors, size):
    started = time.time()
    proc = subprocess.Popen(
        [BENCH, "--encoding", encoding, "--bytes", str(size),
         "--editors", str(editors), "--frames", str(FRAMES)],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True,
    )
    time.sleep(SETTLE_S)
    before = sample(proc.pid, started)
    t0 = time.time()
    time.sleep(WINDOW_S)
    after = sample(proc.pid, started)
    elapsed = time.time() - t0
    out, _ = proc.communicate(timeout=180)
    result = json.loads(out.strip().splitlines()[-1]) if out.strip() else {"errors": ["no output"]}

    cpu_s = sum(after[p][0] - before[p][0] for p in after if p in before)
    rss_mb = sum(v[1] for v in after.values()) / 1024
    pages = result.get("pages", [])

    def page_values(key):
        return [p[key] for p in pages if p.get(key) is not None]

    received = page_values("received")
    return {
        "encoding": encoding,
        "editors": editors,
        "bytes": size,
        "batchBytes": result.get("batchBytes"),
        "cpuPctOfOneCore": round(cpu_s / elapsed * 100, 1),
        "memoryMB": round(rss_mb),
        "processes": len(after),
        "latencyMeanMs": round(statistics.mean(page_values("latencyMean")), 3) if pages else None,
        "latencyP50Ms": round(statistics.median(page_values("latencyP50")), 3) if pages else None,
        "latencyP99Ms": max(page_values("latencyP99")) if pages else None,
        "latencyMaxMs": max(page_values("latencyMax")) if pages else None,
        "decodeMeanMs": round(statistics.mean(page_values("decodeMean")), 3) if pages else None,
        "nativeCallP50Us": round(result.get("nativeCallMicrosP50", 0)),
        "nativeCallP99Us": round(result.get("nativeCallMicrosP99", 0)),
        "minReceived": min(received) if received else 0,
        "outOfOrder": sum(page_values("outOfOrder")),
        "errors": result.get("errors", []),
        "timedOut": result.get("timedOut", False),
    }


def machine():
    info = {"os": platform.platform(), "machine": platform.machine(), "python": platform.python_version()}
    if sys.platform == "darwin":
        def sysctl(name):
            return subprocess.run(["sysctl", "-n", name], capture_output=True, text=True).stdout.strip()
        info["cpu"] = sysctl("machdep.cpu.brand_string")
        info["cores"] = sysctl("hw.ncpu")
        info["memoryGB"] = round(int(sysctl("hw.memsize") or 0) / 2**30)
    else:
        info["cpu"] = platform.processor()
        info["cores"] = os.cpu_count()
    return info


def summarise(rows):
    groups = {}
    for row in rows:
        groups.setdefault((row["editors"], row["bytes"], row["encoding"]), []).append(row)
    summary = []
    for (editors, size, encoding), group in sorted(groups.items()):
        def med(key):
            values = [r[key] for r in group if r[key] is not None]
            return round(statistics.median(values), 3) if values else None
        summary.append({
            "editors": editors, "bytes": size, "encoding": encoding, "runs": len(group),
            "cpuPctOfOneCore": med("cpuPctOfOneCore"), "memoryMB": med("memoryMB"),
            "latencyMeanMs": med("latencyMeanMs"), "latencyP99Ms": med("latencyP99Ms"),
            "latencyMaxMs": max(r["latencyMaxMs"] or 0 for r in group),
            "decodeMeanMs": med("decodeMeanMs"), "nativeCallP50Us": med("nativeCallP50Us"),
            "minReceived": min(r["minReceived"] for r in group),
            "failures": sum(1 for r in group if r["errors"] or r["timedOut"] or r["minReceived"] < FRAMES),
        })
    return summary


def markdown(meta, summary):
    lines = [
        f"# Signal transport benchmark: {meta['machine'].get('cpu', '')}",
        "",
        f"- Date: {meta['date']}",
        f"- OS: {meta['machine']['os']}",
        f"- Runs per case: {meta['reps']}, {FRAMES} frames at 60 Hz, {WINDOW_S:.0f} s measurement window",
        "- CPU is % of one core for the benchmark process plus its WebView processes.",
        "- Memory is summed RSS of the same processes (shared pages are counted more than once on macOS).",
        "- Latency is native send to page decode, after clock calibration. The page clock is",
        "  coarsened to about 1 ms, so means are more reliable than medians below 1 ms.",
        "",
        "| Editors | Batch | Encoding | CPU % | Memory MB | Latency mean ms | Latency p99 ms | Latency max ms | Native call µs | Failures |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    for row in summary:
        lines.append(
            f"| {row['editors']} | {row['bytes'] // 1024} KB | {row['encoding']} | {row['cpuPctOfOneCore']} | "
            f"{row['memoryMB']} | {row['latencyMeanMs']} | {row['latencyP99Ms']} | {row['latencyMaxMs']} | "
            f"{row['nativeCallP50Us']} | {row['failures']} |"
        )
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--quick", action="store_true", help="one run per case")
    parser.add_argument("--reps", type=int, default=3)
    parser.add_argument("--out", default=os.path.join(ROOT, "target", "signal-bench"))
    args = parser.parse_args()
    if not os.path.exists(BENCH):
        sys.exit(f"build first: cargo build --release -p nova_signal_bench ({BENCH} missing)")
    reps = 1 if args.quick else args.reps
    rows = []
    for editors, size in CASES:
        for encoding in ENCODINGS:
            for rep in range(reps):
                row = run_case(encoding, editors, size)
                row["rep"] = rep
                rows.append(row)
                print(json.dumps(row), flush=True)
    meta = {
        "date": datetime.datetime.now().isoformat(timespec="seconds"),
        "machine": machine(),
        "reps": reps,
        "frames": FRAMES,
    }
    summary = summarise(rows)
    os.makedirs(args.out, exist_ok=True)
    tag = f"{sys.platform}-{platform.machine()}-{datetime.date.today().isoformat()}"
    with open(os.path.join(args.out, f"signal-transport-{tag}.json"), "w") as f:
        json.dump({"meta": meta, "summary": summary, "rows": rows}, f, indent=2)
    with open(os.path.join(args.out, f"signal-transport-{tag}.md"), "w") as f:
        f.write(markdown(meta, summary))
    print(markdown(meta, summary))


if __name__ == "__main__":
    main()
