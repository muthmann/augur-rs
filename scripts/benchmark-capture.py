#!/usr/bin/env python3
"""Measure EVK4 capture with/without competing writes on the recording volume.

Requires a connected camera and an explicit TOML config. The CLI applies that
config to the sensor. Scene labels describe the operator's setup, not a verified
dark condition. Raw recordings and load files use temporary storage; the JSON
retains CLI counters, config, sidecar metadata, commands and file sizes.
"""

import argparse
import hashlib
import json
import os
import platform
import signal
import subprocess
import tempfile
import threading
import time
from pathlib import Path


def storage_load(path, stop, result):
    block = bytes(1024 * 1024)
    written = 0
    started = time.perf_counter()
    try:
        with path.open("wb", buffering=0) as output:
            while not stop.is_set():
                if output.tell() >= 256 * len(block):
                    output.seek(0)
                written += output.write(block)
                if written % (64 * len(block)) == 0:
                    os.fsync(output.fileno())
            os.fsync(output.fileno())
    except OSError as error:
        result["error"] = str(error)
    finally:
        result.update(bytes_written=written, elapsed_s=time.perf_counter() - started)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--config", type=Path, required=True)
    parser.add_argument("--work-dir", type=Path, required=True, help="existing recording volume/directory")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--scene", required=True, help="operator label, e.g. covered-lens or moving-target")
    parser.add_argument("--duration-s", type=int, default=60)
    parser.add_argument("--trials", type=int, default=3)
    args = parser.parse_args()
    if args.duration_s < 1 or args.trials < 1:
        parser.error("duration and trials must be positive")
    binary = args.binary.resolve(strict=True)
    config = args.config.resolve(strict=True)
    if not args.work_dir.is_dir():
        parser.error("work-dir must be an existing directory")
    report = {"platform": platform.platform(), "scene": args.scene,
              "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
              "config": config.read_text(), "temporary_recordings_retained": False,
              "runs": []}
    args.out.parent.mkdir(parents=True, exist_ok=True)
    for trial in range(args.trials):
        for loaded in ([False, True] if trial % 2 == 0 else [True, False]):
            with tempfile.TemporaryDirectory(prefix="augur-capture-bench-", dir=args.work_dir) as directory:
                root = Path(directory)
                output = root / "capture.raw"
                command = [str(binary), "record", str(output), "--config", str(config),
                           "--duration-s", str(args.duration_s), "--notes", args.scene]
                stop = threading.Event()
                load_stats = {}
                load = threading.Thread(target=storage_load, args=(root / "load.bin", stop, load_stats))
                if loaded:
                    load.start()
                started = time.perf_counter()
                timed_out = False
                process = None
                try:
                    process = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
                    try:
                        stdout, stderr = process.communicate(timeout=args.duration_s + 60)
                    except subprocess.TimeoutExpired:
                        timed_out = True
                        process.send_signal(signal.SIGINT)
                        try:
                            stdout, stderr = process.communicate(timeout=10)
                        except subprocess.TimeoutExpired:
                            process.kill()
                            stdout, stderr = process.communicate()
                finally:
                    if process is not None and process.poll() is None:
                        process.send_signal(signal.SIGINT)
                        try:
                            process.communicate(timeout=10)
                        except subprocess.TimeoutExpired:
                            process.kill()
                            process.communicate()
                    stop.set()
                    if loaded:
                        load.join()
                sidecar = output.with_suffix(".toml")
                record = {"trial": trial + 1, "competing_io": loaded, "command": command,
                          "elapsed_s": time.perf_counter() - started, "exit_code": process.returncode,
                          "timed_out": timed_out, "stdout": stdout, "stderr": stderr,
                          "raw_bytes": output.stat().st_size if output.exists() else 0,
                          "sidecar": sidecar.read_text() if sidecar.exists() else None,
                          "storage_load": load_stats}
                report["runs"].append(record)
                args.out.write_text(json.dumps(report, indent=2) + "\n")
                if process.returncode or timed_out or "error" in load_stats:
                    raise RuntimeError(f"capture failed; partial evidence saved in {args.out}")
                print(f"trial {trial + 1}, competing_io={loaded}: passed", flush=True)


if __name__ == "__main__":
    main()
