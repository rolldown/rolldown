#!/usr/bin/env python3
"""Interleaved main vs poc production-build benchmark for Outline and n8n editor-ui.

usage: bench.py PROJECT RC_MODE ROUNDS   (PROJECT: outline|n8n, RC_MODE: ship|noop)
Each round runs one build per variant, alternating variant order between rounds.
Appends one JSON line per build to /home/user/bench-logs/results.jsonl.
The first build of each variant/mode keeps a copy of the output dir for diffing.
"""
import json, os, re, shutil, subprocess, sys, time

PROJ, MODE, ROUNDS = sys.argv[1], sys.argv[2], int(sys.argv[3])
VARIANTS = sys.argv[4].split(",") if len(sys.argv) > 4 else ["main", "poc"]
LOGS = "/home/user/bench-logs"
P = {
    "outline": dict(cwd="/home/user/outline", out="build/app", env={}),
    "n8n": dict(
        cwd="/home/user/n8n/packages/frontend/editor-ui",
        out="dist",
        env={"RELEASE": "bench-1", "VUE_APP_PUBLIC_PATH": "/{{BASE_PATH}}/", "NODE_OPTIONS": "--max-old-space-size=8192"},
    ),
}[PROJ]

env = dict(os.environ)
env.pop("RUST_BACKTRACE", None)
env.pop("CI", None)
env.update(P["env"])
env.pop("RC_MODE", None)
if MODE == "nominify":
    env["BENCH_MINIFY"] = "0"
if MODE == "noop":
    env["RC_MODE"] = "noop"
    env["RC_OUT"] = f"{LOGS}/rc-{PROJ}-noop.json"

def head(variant):
    d = {"main": "/home/user/rd-main", "poc": "/home/user/rd-poc", "stock": None}[variant]
    if not d:
        return "stock"
    return subprocess.check_output(["git", "-C", d, "rev-parse", "--short=8", "HEAD"], text=True).strip()

for r in range(ROUNDS):
    order = VARIANTS if r % 2 == 0 else VARIANTS[::-1]
    for v in order:
        subprocess.check_call(["/home/user/bench-scripts/use-rd.sh", v])
        log = f"{LOGS}/run-{PROJ}-{MODE}-{v}-{r}.log"
        with open(log, "w") as f:
            rc = subprocess.call(
                ["/usr/bin/time", "-v", "npx", "vite", "build", "-c", "vite.bench.config.mts"],
                cwd=P["cwd"], env=env, stdout=f, stderr=subprocess.STDOUT,
            )
        txt = open(log).read()
        m = re.search(r"Elapsed \(wall clock\) time \(h:mm:ss or m:ss\): (?:(\d+):)?(\d+):([\d.]+)", txt)
        wall = (int(m.group(1) or 0) * 3600 + int(m.group(2)) * 60 + float(m.group(3))) if m else None
        rss = int(re.search(r"Maximum resident set size \(kbytes\): (\d+)", txt).group(1)) // 1024
        user = float(re.search(r"User time \(seconds\): ([\d.]+)", txt).group(1))
        sys_ = float(re.search(r"System time \(seconds\): ([\d.]+)", txt).group(1))
        b = re.search(r"built in ([\d.]+)(m?s)", txt)
        built = (float(b.group(1)) / (1000 if b.group(2) == "ms" else 1)) if b else None
        rec = dict(proj=PROJ, mode=MODE, variant=v, commit=head(v), round=r, rc=rc, wall=wall,
                   built_in=built, rss_mib=rss, cpu=round(user + sys_, 2), t=time.strftime("%H:%M:%S"))
        print(json.dumps(rec), flush=True)
        with open(f"{LOGS}/results.jsonl", "a") as f:
            f.write(json.dumps(rec) + "\n")
        keep = f"/home/user/bench-out/{PROJ}-{MODE}-{v}"
        if rc == 0 and not os.path.exists(keep):
            shutil.copytree(os.path.join(P["cwd"], P["out"]), keep, symlinks=True)
