#!/usr/bin/env python3
"""Interleaved peak-live-heap comparison of `minify_prof` binaries (one build per process).

Build each binary in its tree with
  cargo build --profile profile -p bench --example minify_prof --features tracking_allocator
then, from the repository root (inputs as for bench.py):
  BINS=main=/path/a,poc=/path/b[,...] python3 scripts/misc/chunk-ast-bench/heap.py [config-substring ...]
Prints the median (range) of peak live heap and of max RSS per binary; appends samples to
OUT_DIR/heap.jsonl. See README.md for why RSS is reported but not usable for comparisons here.
"""

import json
import os
import pathlib
import re
import statistics
import subprocess
import sys

BIN = dict(item.split("=", 1) for item in os.environ["BINS"].split(","))
ROUNDS = int(os.environ.get("ROUNDS", "5"))
OUT = pathlib.Path(os.environ.get("OUT_DIR", "tmp/chunk-ast-bench")).resolve()
OUT.mkdir(parents=True, exist_ok=True)

HOOK = {"BENCH_ENTRIES": ",".join(f"./entry-{i}.js" for i in range(8))}
CONFIGS = (
    [
        (
            f"chunk-hook-16/{minify}/{defer}",
            "tmp/bench/chunk-hook:entry-0.js",
            minify,
            dict(HOOK, DEFER=defer),
        )
        for minify in ["dce", "full"]
        for defer in ["none", "unchanged", "replaced"]
    ]
    + [
        (f"{name}/{minify}", bench, minify, {})
        for minify in ["dce", "full"]
        for name, bench in [
            ("rome", "rome"),
            ("antd", "tmp/bench/antd:antd.js"),
            ("three10x", "three10x"),
        ]
    ]
    + [("three10x/dce/renderChunk-noop", "three10x", "dce", {"DEFER": "unchanged"})]
    + [
        (f"chunk-{size}-16/{minify}", f"tmp/bench/chunk-{size}:entry-0.js", minify, dict(HOOK))
        for size in ["tiny", "small"]
        for minify in ["dce", "full"]
    ]
    + [
        (f"{fmt}/{name}/{minify}", bench, minify, {"FORMAT": fmt})
        for fmt in ["cjs", "iife", "umd"]
        for name, bench in [("three10x", "three10x"), ("antd", "tmp/bench/antd:antd.js")]
        for minify in ["dce", "full"]
    ]
    + [
        (f"{scenario}/chunk-hook-16/{minify}", "tmp/bench/chunk-hook:entry-0.js", minify, dict(HOOK, DEFER=scenario))
        for scenario in ["inline", "dev"]
        for minify in ["dce", "full"]
    ]
)

HEAP = re.compile(r"peak_heap=([\d.]+)MiB")
RSS = re.compile(r"max_rss=([\d.]+)MiB")


def run(binary, bench, minify, env):
    e = dict(os.environ, **env)
    for key in ["RUST_BACKTRACE", "NO_MAP", "BENCH_ENTRIES", "DEFER", "FORMAT"]:
        if key not in env:
            e.pop(key, None)
    p = subprocess.run(
        [BIN[binary], bench, "1", minify],
        env=e,
        capture_output=True,
        text=True,
        check=False,
    )
    heap, rss = HEAP.search(p.stdout), RSS.search(p.stdout)
    if not heap:
        raise SystemExit(
            f"{binary} {bench} {minify}: no peak_heap (built without tracking_allocator?)\n{p.stdout}{p.stderr[-2000:]}"
        )
    return float(heap.group(1)), float(rss.group(1))


def fmt(values, digits):
    return f"{statistics.median(values):7.{digits}f} ({min(values):.{digits}f}-{max(values):.{digits}f})"


only = sys.argv[1:]
names = list(BIN)
for name, bench, minify, env in CONFIGS:
    if only and not any(o in name for o in only):
        continue
    heap = {b: [] for b in names}
    rss = {b: [] for b in names}
    for r in range(ROUNDS):
        for binary in names[r % len(names) :] + names[: r % len(names)]:
            h, m = run(binary, bench, minify, env)
            heap[binary].append(h)
            rss[binary].append(m)
    with (OUT / "heap.jsonl").open("a") as f:
        f.write(json.dumps({"config": name, "heap": heap, "rss": rss}) + "\n")
    print(
        f"{name:30s} heap " + "  ".join(f"{b} {fmt(v, 1)}" for b, v in heap.items()),
        flush=True,
    )
    print(
        f"{'':30s} rss  " + "  ".join(f"{b} {fmt(v, 0)}" for b, v in rss.items()),
        flush=True,
    )
