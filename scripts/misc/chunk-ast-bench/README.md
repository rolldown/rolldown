# Chunk AST minify benchmarks

- `bench.py`: interleaved wall time, process CPU and max RSS of `minify_prof`, main vs branch.
- `heap.py`: interleaved peak live Rust heap of `minify_prof` binaries built with
  `--features tracking_allocator`.
- `real-world/`: production builds of large Vite apps ([README](real-world/README.md)).

## Memory: use peak live heap, not RSS

On the 4 vCPU cloud VMs used for this PoC, max RSS of one build is not repeatable. The same
binary on the 16-chunk replaced-hook build ranged 330–590 MiB, and that range survived
`RAYON_NUM_THREADS=1` and `MIMALLOC_PURGE_DELAY=0` or `-1`. Two binaries whose code differed only in
codegen inlining showed medians up to 12% apart. Allocator retention and thread timing decide
how much freed memory is still resident when the peak happens.

`minify_prof --features tracking_allocator` installs `rolldown_tracking_allocator`, resets it after
the bench inputs are loaded, and prints `peak_heap=`: the highest live Rust heap during the builds.
It repeats within about 2% (usually 0.3%). It excludes allocator overhead and retained free pages,
so it tracks what the bundler holds, not what the OS charges.

```sh
cargo build --profile profile -p bench --example minify_prof --features tracking_allocator  # in each tree
BINS=main=/path/minify_prof_main,poc=/path/minify_prof_poc python3 scripts/misc/chunk-ast-bench/heap.py
```

The main tree needs this branch's `crates/bench` changes, as for `bench.py`.

### Results (2026-12-01)

One build per process, 5 interleaved rounds, medians in MiB with ranges. Sourcemaps on.
`main` is 5f600cba. `branch` is 4fca03ed; 60e936e8 measured the same within the ranges,
since its changes affect only codegen inlining and a test.

| workload                 | minify | main                | branch              | change |
| ------------------------ | ------ | ------------------- | ------------------- | -----: |
| 16-chunk, no hook        | dce    | 136.7 (136.5–137.1) | 172.5 (172.4–173.0) |   +26% |
| 16-chunk, no-op hook     | dce    | 136.4 (136.2–137.2) | 172.6 (167.8–173.3) |   +27% |
| 16-chunk, replacing hook | dce    | 136.8 (136.5–136.9) | 164.5 (164.1–164.6) |   +20% |
| 16-chunk, no hook        | full   | 136.6 (136.4–137.3) | 192.9 (190.4–193.4) |   +41% |
| 16-chunk, no-op hook     | full   | 136.7 (136.5–136.9) | 175.9 (173.9–182.2) |   +29% |
| 16-chunk, replacing hook | full   | 136.7 (136.4–136.9) | 166.8 (164.0–166.9) |   +22% |
| rome                     | dce    | 84.9 (84.4–85.3)    | 124.7 (122.8–125.8) |   +47% |
| rome                     | full   | 89.1 (88.2–89.2)    | 130.7 (125.9–132.1) |   +47% |
| antd                     | dce    | 100.4 (100.4–100.4) | 85.0 (85.0–85.0)    |   −15% |
| antd                     | full   | 111.0 (111.0–111.0) | 98.3 (98.3–98.3)    |   −11% |
| three.js ×10             | dce    | 373.4 (372.4–379.8) | 403.7 (393.7–406.9) |    +8% |
| three.js ×10             | full   | 431.3 (428.9–432.3) | 455.2 (454.1–460.2) |    +6% |
| three.js ×10, no-op hook | dce    | 376.9 (373.4–378.3) | 487.9 (484.7–490.0) |   +29% |

The branch holds more live heap than main on every workload except antd. The causes and the
results after the fixes (fbd9b9b8 to 90c0ee1e) are in POC_REPORT.md section 0, "Memory and
many-chunk builds". Max RSS in the same runs
did not show this: for example, three.js ×10 dce had RSS medians of 1384 MiB (main) and 939 MiB (branch),
with ranges of 764–1672 and 785–1598. The cause is not investigated here.
