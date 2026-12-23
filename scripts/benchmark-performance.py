#!/usr/bin/env python3
"""Run the performance-review comparisons in separate release-test processes.

Set HDF5_DIR and HDF5_PLUGIN_PATH before running. Metal and process statistics
must be available. No physical camera is opened. Timings and RSS are local
measurements; source fixtures and cache state are documented in the tests.
"""

import argparse
import json
import os
import platform
import re
import subprocess
import time
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--include-idle", action="store_true", help="include 60-second worker and GUI idle runs")
    parser.add_argument("--case", action="append", dest="cases", help="run only this named case; may be repeated")
    args = parser.parse_args()
    if args.repeats < 1:
        parser.error("repeats must be positive")
    build = subprocess.run(
        [os.environ.get("CARGO", "cargo"), "test", "-p", "augur-core", "-p", "augur-runtime", "-p", "augur-gui",
         "--release", "--all-features", "--no-run", "--locked", "--offline",
         "--message-format=json"], capture_output=True, text=True, check=True)
    executables = {}
    for line in build.stdout.splitlines():
        message = json.loads(line)
        if (message.get("reason") == "compiler-artifact" and message.get("executable")
                and message["profile"]["test"]):
            executables[message["target"]["name"]] = message["executable"]
    report = {"platform": platform.platform(), "cache": "warm OS cache; fresh test processes",
              "rustc": subprocess.check_output([os.environ.get("RUSTC", "rustc"), "--version"], text=True).strip(),
              "runs": []}
    cases = [
        ("raw_reader", "augur_core", "replay::tests::benchmark_forward_raw_traversal", {}),
        ("binary_reads_and_backing", "augur_core", "decoded_replay::storage::measurements::measure_decoded_read_buffering_and_file_backing", {}),
        ("hdf5_deflate", "augur_core", "decoded_replay::storage::hdf5_measurements::measure_hdf5_file_backing", {"AUGUR_HDF5_BENCH_CODEC": "deflate"}),
        ("hdf5_ecf", "augur_core", "decoded_replay::storage::hdf5_measurements::measure_hdf5_file_backing", {"AUGUR_HDF5_BENCH_CODEC": "ecf"}),
        ("peak_memory_eager", "augur_core", "decoded_replay::storage::memory_measurements::measure_decoded_peak_memory", {"AUGUR_DECODED_MEMORY_MODE": "eager"}),
        ("peak_memory_backed", "augur_core", "decoded_replay::storage::memory_measurements::measure_decoded_peak_memory", {"AUGUR_DECODED_MEMORY_MODE": "backed"}),
        ("headless_accumulation", "augur_core", "pipeline::tests::performance_analysis_accumulation_comparison", {}),
        ("pipeline_stats", "augur_core", "pipeline::tests::performance_pipeline_stats_timing_overhead", {}),
        ("analysis_backlog_unbounded", "augur_runtime", "tests::performance_backlog_admission", {"AUGUR_ANALYSIS_BACKLOG_MODE": "unbounded"}),
        ("analysis_backlog_slot", "augur_runtime", "tests::performance_backlog_admission", {"AUGUR_ANALYSIS_BACKLOG_MODE": "slot"}),
        ("history_borrow", "augur_runtime", "tests::performance_history_borrow_comparison", {}),
        ("histograms", "AugurRS", "preview_renderer::tests::histogram_readback_performance_comparison", {}),
        ("count_upload", "AugurRS", "preview_renderer::tests::count_upload_performance_comparison", {}),
        ("retained_3d", "AugurRS", "inspection_3d::performance_tests::retained_3d_performance_comparison", {}),
        ("gui_update", "AugurRS", "app::tests::performance_complete_gui_update", {}),
    ]
    if args.include_idle:
        cases.append(("idle_worker", "augur_runtime", "tests::performance_idle_worker_notifications", {}))
        for mode in ["idle", "paused"]:
            for dataset in ["0", "1"]:
                cases.append((f"gui_idle_{mode}_{dataset}", "AugurRS",
                              "app::tests::performance_idle_gui_notifications",
                              {"AUGUR_GUI_IDLE_MODE": mode, "AUGUR_GUI_IDLE_DATASET": dataset}))
    if args.cases:
        unknown = set(args.cases) - {case[0] for case in cases}
        if unknown:
            parser.error(f"unknown cases: {', '.join(sorted(unknown))}")
        cases = [case for case in cases if case[0] in args.cases]
    args.out.parent.mkdir(parents=True, exist_ok=True)
    for name, target, test, extra_env in cases:
        for trial in range(1 if name == "idle_worker" or name.startswith("gui_idle_") else args.repeats):
            task_env = os.environ.copy()
            task_env.update(extra_env)
            command = [executables[target], "--exact", test, "--ignored", "--nocapture", "--test-threads=1"]
            if platform.system() == "Darwin":
                command = ["/usr/bin/time", "-l", *command]
            started = time.perf_counter()
            run = subprocess.run(command, env=task_env, capture_output=True, text=True)
            elapsed = time.perf_counter() - started
            record = {"name": name, "trial": trial + 1, "command": command, "environment": extra_env,
                      "elapsed_s": elapsed, "exit_code": run.returncode,
                      "stdout": run.stdout, "stderr": run.stderr}
            rss = re.search(r"(\d+)\s+maximum resident set size", run.stderr)
            if rss:
                record["peak_rss_bytes"] = int(rss.group(1))
            report["runs"].append(record)
            args.out.write_text(json.dumps(report, indent=2) + "\n")
            if run.returncode or "1 passed" not in run.stdout or "no GPU adapter" in run.stderr:
                raise RuntimeError(f"{name} did not complete its measurement; see {args.out}")
            print(f"{name} trial {trial + 1}: passed ({elapsed:.3f} s)", flush=True)


if __name__ == "__main__":
    main()
