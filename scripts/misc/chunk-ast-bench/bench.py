#!/usr/bin/env python3
"""Interleaved main vs rebased-PoC benchmark with the `minify_prof` driver.

Each process runs ITERS builds in-process; per-build numbers are process totals / ITERS.
Rounds alternate the binary order. Results append to OUT_DIR/results.jsonl as they arrive.

Usage (from the repository root, after `just setup-bench` and
`node scripts/misc/setup-benchmark-input/chunk-hook-workload.mjs --out tmp/bench/chunk-hook`):
  MAIN_BIN=/path/minify_prof_main POC_BIN=/path/minify_prof_poc python3 scripts/misc/chunk-ast-bench/bench.py [config-substring ...]
or, with more binaries (for example an A/A copy of main), BINS=main=/a,aa=/b,poc=/c. Each other
binary is compared with `main`; each round rotates the order.
Build each binary with `cargo build --profile profile -p bench --example minify_prof` in its tree.
The main tree needs this branch's crates/bench changes (example + create_bench_context_with_plugins)
and a `tmp` symlink to this repository's `tmp`, because bench inputs resolve from the build tree.
"""
import json, os, re, subprocess, sys, statistics, time, pathlib

S = pathlib.Path(os.environ.get("OUT_DIR", "tmp/chunk-ast-bench")).resolve()
S.mkdir(parents=True, exist_ok=True)
if "BINS" in os.environ:
    BIN = {k: pathlib.Path(v) for k, v in (item.split("=", 1) for item in os.environ["BINS"].split(","))}
else:
    BIN = {"main": pathlib.Path(os.environ["MAIN_BIN"]), "poc": pathlib.Path(os.environ["POC_BIN"])}
CWD = os.getcwd()
OUT = S / "results.jsonl"
ROUNDS = int(os.environ.get("ROUNDS", "5"))
ITERS = int(os.environ.get("ITERS", "5"))

three_entries = ",".join(
    f"./copy{i}/Three.js" for i in range(1, 11)
)
hook_entries = ",".join(
    f"./entry-{i}.js" for i in range(8)
)

CONFIGS_HOOK = [
    ("hook/three10x/dce/map/replaced", "three10x", "dce", {"DEFER": "replaced"}),
    ("hook/three10x/full/map/replaced", "three10x", "full", {"DEFER": "replaced"}),
    ("hook/three10x/dce/map/unchanged", "three10x", "dce", {"DEFER": "unchanged"}),
    ("hook/three10x/dce/map/intro-addon", "three10x", "dce", {"DEFER": "addon"}),
    ("hook/rome/dce/map/replaced", "rome", "dce", {"DEFER": "replaced"}),
    ("hook/antd/dce/map/replaced", "tmp/bench/antd:antd.js", "dce", {"DEFER": "replaced"}),
    ("hook/antd/full/map/replaced", "tmp/bench/antd:antd.js", "full", {"DEFER": "replaced"}),
    ("hook/chunk-hook-16/dce/map/replaced", "tmp/bench/chunk-hook:entry-0.js", "dce", {"BENCH_ENTRIES": ",".join(f"./entry-{i}.js" for i in range(8)), "DEFER": "replaced"}),
]
# A renderChunk hook served one at a time by a busy "main thread" (HOOK_MS each), emulating a
# JavaScript plugin. Main overlaps each chunk's minification with the later chunks' hooks.
CONFIGS_SERIAL = [
    (f"serial/{label}/{minify}/map/{defer}", bench, minify, dict(env, DEFER=defer))
    for label, bench, env in [
        ("chunk-hook-16", "tmp/bench/chunk-hook:entry-0.js", {"BENCH_ENTRIES": hook_entries}),
        ("three10x-10entries", "three10x", {"BENCH_ENTRIES": three_entries}),
    ]
    for minify in ["dce", "full"]
    for defer in ["serial", "serial-replaced"]
]
CONFIGS = CONFIGS_SERIAL + CONFIGS_HOOK + [
    # name, bench arg, minify, env
    ("three10x/dce/map", "three10x", "dce", {}),
    ("three10x/dce/nomap", "three10x", "dce", {"NO_MAP": "1"}),
    ("three10x/full/map", "three10x", "full", {}),
    ("three10x/off/map", "three10x", "off", {}),
    ("three10x/dce/map/renderChunk-noop", "three10x", "dce", {"DEFER": "unchanged"}),
    ("three10x-10entries/dce/map", "three10x", "dce", {"BENCH_ENTRIES": three_entries}),
    ("three10x-10entries/full/map", "three10x", "full", {"BENCH_ENTRIES": three_entries}),
    ("rome/dce/map", "rome", "dce", {}),
    ("rome/full/map", "rome", "full", {}),
    ("antd/dce/map", "tmp/bench/antd:antd.js", "dce", {}),
    ("antd/full/map", "tmp/bench/antd:antd.js", "full", {}),
    ("chunk-hook-16/dce/map", "tmp/bench/chunk-hook:entry-0.js", "dce", {"BENCH_ENTRIES": hook_entries}),
    ("chunk-hook-16/full/map", "tmp/bench/chunk-hook:entry-0.js", "full", {"BENCH_ENTRIES": hook_entries}),
    ("chunk-hook-16/dce/map/renderChunk-noop", "tmp/bench/chunk-hook:entry-0.js", "dce", {"BENCH_ENTRIES": hook_entries, "DEFER": "unchanged"}),
    ("chunk-hook-16/full/map/renderChunk-noop", "tmp/bench/chunk-hook:entry-0.js", "full", {"BENCH_ENTRIES": hook_entries, "DEFER": "unchanged"}),
    ("chunk-hook-16/full/map/replaced", "tmp/bench/chunk-hook:entry-0.js", "full", {"BENCH_ENTRIES": hook_entries, "DEFER": "replaced"}),
] + [
    # Smaller chunks of the same shape (chunk-hook-workload.mjs --modules 2 --functions 5 / 4 15).
    (f"chunk-{size}-16/{minify}/map", f"tmp/bench/chunk-{size}:entry-0.js", minify, {"BENCH_ENTRIES": hook_entries})
    for size in ["tiny", "small"]
    for minify in ["dce", "full"]
] + [
    (f"{fmt}/{name}/{minify}/map", bench, minify, {"FORMAT": fmt})
    for fmt in ["cjs", "iife", "umd"]
    for name, bench in [("three10x", "three10x"), ("antd", "tmp/bench/antd:antd.js")]
    for minify in ["dce", "full"]
] + [
    (f"{scenario}/chunk-hook-16/{minify}/map", "tmp/bench/chunk-hook:entry-0.js", minify, {"BENCH_ENTRIES": hook_entries, "DEFER": scenario})
    for scenario in ["inline", "dev"]
    for minify in ["dce", "full"]
]

LINE = re.compile(r"wall=([\d.]+)ms proc_cpu=([\d.]+)ms max_rss=([\d.]+)MiB")


def run(binary, bench, minify, env, out_dir=None):
    args = [str(BIN[binary]), bench, str(ITERS), minify] + ([out_dir] if out_dir else [])
    e = dict(os.environ, **env)
    e.pop("RUST_BACKTRACE", None)
    p = subprocess.run(args, cwd=CWD, env=e, capture_output=True, text=True)
    m = LINE.search(p.stdout)
    if not m:
        raise SystemExit(f"{binary} {bench} {minify} {env.keys()} failed:\n{p.stdout}\n{p.stderr[-3000:]}")
    wall, cpu, rss = map(float, m.groups())
    return wall / ITERS, cpu / ITERS, rss


def output_size(directory):
    total = 0
    for path in pathlib.Path(directory).rglob("*"):
        if path.is_file() and not path.name.endswith(".map"):
            total += path.stat().st_size
    return total


only = sys.argv[1:]
for name, bench, minify, env in CONFIGS:
    # An argument starting with `=` names one config exactly; others match as substrings.
    if only and not any(name == o[1:] if o.startswith("=") else o in name for o in only):
        continue
    sizes = {}
    for binary in BIN:
        out_dir = str(S / "out" / name.replace("/", "_") / binary)
        subprocess.run(["rm", "-rf", out_dir])
        # Warm-up run that also writes the output once.
        run(binary, bench, minify, env, out_dir)
        sizes[binary] = output_size(out_dir)
    samples = {b: [] for b in BIN}
    for r in range(ROUNDS):
        names = list(BIN)
        order = names[r % len(names):] + names[: r % len(names)]
        if r // len(names) % 2:
            order.reverse()
        for binary in order:
            samples[binary].append(run(binary, bench, minify, env))
    rec = {"config": name, "rounds": ROUNDS, "iters": ITERS, "sizes": sizes}
    for binary, values in samples.items():
        rec[binary] = {
            "wall_ms": statistics.median(v[0] for v in values),
            "wall_min": min(v[0] for v in values),
            "wall_max": max(v[0] for v in values),
            "cpu_ms": statistics.median(v[1] for v in values),
            "rss_mib": statistics.median(v[2] for v in values),
            "samples": values,
        }
    with OUT.open("a") as f:
        f.write(json.dumps(rec) + "\n")
    m = rec["main"]
    for other in [b for b in BIN if b != "main"]:
        p = rec[other]
        print(
            f"{name:40s} {other:5s} wall {m['wall_ms']:8.1f} -> {p['wall_ms']:8.1f} ({(p['wall_ms']/m['wall_ms']-1)*100:+6.1f}%)"
            f"  cpu {m['cpu_ms']:8.1f} -> {p['cpu_ms']:8.1f} ({(p['cpu_ms']/m['cpu_ms']-1)*100:+6.1f}%)"
            f"  rss {m['rss_mib']:7.1f} -> {p['rss_mib']:7.1f}  size {sizes['main']} -> {sizes[other]}",
            flush=True,
        )
