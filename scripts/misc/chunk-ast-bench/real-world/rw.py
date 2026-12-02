#!/usr/bin/env python3
"""Interleaved production builds of real-world projects against several rolldown package builds.

usage: rw.py PROJECT ROUNDS [variant,...]
  variants are NAME=/path/to/packages/rolldown pairs in $RD_VARIANTS, e.g.
  RD_VARIANTS=main=/home/user/rd-main/packages/rolldown,aa=/home/user/rd-aa/packages/rolldown,poc=...
Each round runs one build per variant in a rotating order. Every rolldown package directory in the
project's node_modules is replaced by a symlink to the variant's package (the original moves to
`<dir>.stock`). Wall time, user+system CPU and peak RSS of the build process tree come from
wait4(2). One JSON line per build is appended to $RW_OUT (default /home/user/bench-logs/rw.jsonl).
The first build of each variant keeps a copy of its output in $RW_LOGS/out-PROJECT-VARIANT.
"""
import json, os, pathlib, shutil, subprocess, sys, time

HOME = pathlib.Path("/home/user")
# rolldown/benchmarks pins Node "24" in .node-version, which the session's node shim cannot resolve.
BENCH_NODE = os.environ.get("BENCH_NODE", shutil.which("node") or "node")
PROJECTS = {
    # name: (cwd, argv, output dir relative to cwd, extra env)
    "bench-10000-rolldown": ("benchmarks/apps/10000", [BENCH_NODE, "../../node_modules/rolldown/bin/cli.mjs", "--config", "rolldown.config.mjs"], "dist", {}),
    "bench-10000-vite": ("benchmarks/apps/10000", [BENCH_NODE, "../../node_modules/vite/bin/vite.js", "build"], "dist", {}),
    "bench-5000-rolldown": ("benchmarks/apps/5000", [BENCH_NODE, "../../node_modules/rolldown/bin/cli.mjs", "--config", "rolldown.config.mjs"], "dist", {}),
    "bench-1000-vite": ("benchmarks/apps/1000", [BENCH_NODE, "../../node_modules/vite/bin/vite.js", "build"], "dist", {}),
    "bench-rome-rolldown": ("benchmarks/apps/rome", [BENCH_NODE, "../../node_modules/rolldown/bin/cli.mjs", "--config", "rolldown.config.mjs"], "dist", {}),
    "bench-three10x-rolldown": ("benchmarks/apps/three10x", [BENCH_NODE, "../../node_modules/rolldown/bin/cli.mjs", "--config", "rolldown.config.mjs"], "dist", {}),
    "lazy-barrel": ("benchmarks/examples/lazy-barrel", [BENCH_NODE, "../../node_modules/rolldown/bin/cli.mjs", "-c", "rolldown.config.mjs"], "dist", {}),
    "outline": ("outline", ["node", "node_modules/vite/bin/vite.js", "build"], "build/app", {}),
    "n8n": ("n8n/packages/frontend/editor-ui", ["node", "node_modules/vite/bin/vite.js", "build"], "dist",
            {"RELEASE": "bench-1", "VUE_APP_PUBLIC_PATH": "/{{BASE_PATH}}/", "NODE_OPTIONS": "--max-old-space-size=8192"}),
    "lobehub-spa": ("lobehub", ["node", "node_modules/vite/bin/vite.js", "build"], "public/_spa", {"NODE_OPTIONS": "--max-old-space-size=8192"}),
    "vue-vscode": ("language-tools/extensions/vscode", ["node", "node_modules/rolldown/bin/cli.mjs", "--config"], "dist", {}),
    # tsdown libraries, their own full build (`tsdown` with the repository config).
    "tsdown-vue-router": ("router/packages/router", [BENCH_NODE, "../../node_modules/tsdown/dist/run.mjs"], "dist", {}),
    "tsdown-valibot": ("valibot/library", [BENCH_NODE, "node_modules/tsdown/dist/run.mjs"], "dist", {}),
    "svelte-dev": ("svelte.dev/apps/svelte.dev", ["node", "node_modules/vite/bin/vite.js", "build"], ".svelte-kit/output", {}),
}


def project_root(cwd: pathlib.Path):
    p = cwd
    while p != HOME and not (p / ".git").exists():
        p = p.parent
    return p


_DIRS = {}


def rolldown_dirs(cwd: pathlib.Path):
    """Real `rolldown` package dirs under the project's node_modules, or our symlinks that replaced
    them. pnpm/yarn links into a store are skipped: the store dir they point to is switched."""
    root = project_root(cwd)
    if root not in _DIRS:
        cands = subprocess.run(
            ["find", str(root), "-path", "*/node_modules/rolldown"], capture_output=True, text=True
        ).stdout.split()
        dirs = []
        for c in cands:
            d = pathlib.Path(c)
            if (d.parent / "rolldown.stock").exists():
                dirs.append(d)
            elif not d.is_symlink() and (d / "package.json").exists() and \
                    json.loads((d / "package.json").read_text()).get("name") == "rolldown":
                dirs.append(d)
        _DIRS[root] = dirs
    return _DIRS[root]


def switch(cwd: pathlib.Path, target: str):
    for d in rolldown_dirs(cwd):
        stock = d.parent / "rolldown.stock"
        if stock.exists():
            d.unlink()
        else:
            d.rename(stock)
        d.symlink_to(target)


def run(cwd, argv, env):
    t0 = time.perf_counter()
    with open(os.environ.get("RW_LOG", "/dev/null"), "w") as log:
        p = subprocess.Popen(argv, cwd=cwd, env=env, stdout=log, stderr=subprocess.STDOUT)
        _, status, ru = os.wait4(p.pid, 0)
    wall = time.perf_counter() - t0
    return status, wall, ru.ru_utime + ru.ru_stime, ru.ru_maxrss / 1024


def main():
    proj, rounds = sys.argv[1], int(sys.argv[2])
    variants = dict(v.split("=", 1) for v in os.environ["RD_VARIANTS"].split(","))
    if len(sys.argv) > 3:
        variants = {k: variants[k] for k in sys.argv[3].split(",")}
    rel, argv, out, extra = PROJECTS[proj]
    cwd = HOME / rel
    env = dict(os.environ)
    for k in ["RUST_BACKTRACE", "CI", "RD_VARIANTS"]:
        env.pop(k, None)
    env.update(extra)
    logs = pathlib.Path(os.environ.get("RW_LOGS", "/home/user/bench-logs"))
    logs.mkdir(parents=True, exist_ok=True)
    out_file = pathlib.Path(os.environ.get("RW_OUT", logs / "rw.jsonl"))
    names = list(variants)
    for r in range(-1, rounds):  # round -1: warm-up, keeps the outputs
        k = r % len(names)
        order = names[k:] + names[:k]
        if (r // len(names)) % 2:
            order.reverse()
        for v in order:
            switch(cwd, variants[v])
            env["RW_LOG"] = str(logs / f"{proj}-{v}-{r}.log")
            os.environ["RW_LOG"] = env["RW_LOG"]
            status, wall, cpu, rss = run(cwd, argv, env)
            if status != 0:
                raise SystemExit(f"{proj} {v} round {r} failed, see {env['RW_LOG']}")
            if r == -1:
                dst = logs / f"out-{proj}-{v}"
                shutil.rmtree(dst, ignore_errors=True)
                if (cwd / out).exists():
                    shutil.copytree(cwd / out, dst, symlinks=True)
                continue
            rec = {"project": proj, "variant": v, "round": r, "wall_s": wall, "cpu_s": cpu, "rss_mib": rss, "t": time.time()}
            with out_file.open("a") as f:
                f.write(json.dumps(rec) + "\n")
            print(f"{proj} r{r} {v:5s} wall {wall:7.2f}s cpu {cpu:7.2f}s rss {rss:7.1f}MiB", flush=True)


if __name__ == "__main__":
    main()
