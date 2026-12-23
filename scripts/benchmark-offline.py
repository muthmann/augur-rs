#!/usr/bin/env python3
"""Compare two release CLIs on the fixed RAW fixture from the performance review.

Each variant gets a warmup. Measured trials alternate order to reduce drift.
The OS file cache is warm; no claim about cold storage or GPU/camera work is made.
"""

import argparse
import hashlib
import json
import math
import platform
import statistics
import struct
import subprocess
import tempfile
import time
from pathlib import Path


def summarize(samples):
    ordered = sorted(samples)
    return {
        "samples_s": samples,
        "median_s": statistics.median(samples),
        "min_s": min(samples),
        "max_s": max(samples),
        "p95_s": ordered[math.ceil(len(ordered) * 0.95) - 1],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--before", type=Path, required=True)
    parser.add_argument("--after", type=Path, required=True)
    parser.add_argument("--trials", type=int, default=7)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.trials < 3:
        parser.error("use at least three independent process trials")
    binaries = {name: path.resolve(strict=True) for name, path in
                (("before", args.before), ("after", args.after))}
    report = {"platform": platform.platform(), "cache": "warm OS cache",
              "binaries": {name: {"path": str(path), "sha256": hashlib.sha256(path.read_bytes()).hexdigest()}
                           for name, path in binaries.items()},
              "trials": args.trials, "cases": []}
    with tempfile.TemporaryDirectory(prefix="augur-offline-bench-") as directory:
        root = Path(directory)
        fixture = root / "fixture.raw"
        body = bytearray(b"% format EVT3;width=16;height=16\n% geometry 16x16\n% evt 3.0\n% end\n")
        for timestamp in range(100_000):
            body.extend(struct.pack("<4H", 0x8000 | (timestamp >> 12),
                                    0x6000 | (timestamp & 0xfff), 1, 0x2801))
        fixture.write_bytes(body)
        report["fixture_sha256"] = hashlib.sha256(body).hexdigest()
        assert report["fixture_sha256"] == "402ad0db47c0dad98ce4c0ee8009f55c630be97fdb337e054446bcaacc24bc23"
        plugins = root / "plugins"
        plugins.mkdir()
        for width in (10_000, 1_000, 100):
            config = root / f"window-{width}.toml"
            config.write_text(f"acq_time_us = {width}\n")
            samples = {name: [] for name in binaries}
            diagnostics = {}
            for trial in range(-1, args.trials):
                order = ("before", "after") if trial % 2 else ("after", "before")
                for name in order:
                    output = root / f"out-{width}-{trial}-{name}"
                    command = [str(binaries[name]), "analyze", str(fixture),
                               "--config", str(config), "--out", str(output),
                               "--plugins-dir", str(plugins)]
                    started = time.perf_counter()
                    run = subprocess.run(command, capture_output=True, text=True, check=True)
                    elapsed = time.perf_counter() - started
                    if trial >= 0:
                        samples[name].append(elapsed)
                    diagnostics[name] = [line for line in run.stdout.splitlines()
                                         if line.startswith(("Done.", "RAW input:"))]
                    assert not list(output.rglob("*")), "no-plugin baseline must export no data"
            case = {"windows": 100_000 // width, "window_us": width,
                    **{name: summarize(values) for name, values in samples.items()},
                    "diagnostics": diagnostics}
            case["speedup"] = case["before"]["median_s"] / case["after"]["median_s"]
            report["cases"].append(case)
            print(f"{case['windows']} windows: {case['speedup']:.2f}x", flush=True)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
