# Real-world chunk AST minify benchmark

These scripts benchmark the PoC against main on two large open-source Vite apps whose production
builds run JavaScript `renderChunk` hooks. The results are in the PoC report.

| Project                                 | Commit     | Size                       | `renderChunk` hooks in the production build                                                                                                                                  |
| --------------------------------------- | ---------- | -------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| outline/outline                         | `14242309` | 4,975 modules, 559 chunks  | `vite:asset` and `vite:css-post` return `null` on all chunks; `vite:build-import-analysis` returns code on 1 chunk                                                           |
| n8n-io/n8n, `editor-ui` (`RELEASE` set) | `9bd521d3` | 11,535 modules, 597 chunks | `@sentry/vite-plugin` debug-ID injection returns code on every chunk, so every chunk takes the final-text route; `vite:asset`, `vite:build-import-analysis` return code on 1 |

Measured on rolldown main `5f600cba` vs `poc/chunk-ast-minify` `60e936e8`, release bindings.

## Requirements

- **Vite 8.4.0.** Vite 8.3.x pins rolldown `~1.2`. With main's rolldown 1.3.4 it emits invalid JS
  (`__vite__mapDeps([...])<hash>)`) in 42 of Outline's 560 chunks. Set `vite` to `8.4.0` in
  Outline's `package.json` and in n8n's `pnpm-workspace.yaml` catalog.
- `/usr/bin/time` (GNU time, `apt-get install time`) and the preinstalled Playwright Chromium.

## Setup gotchas

1. Use Vite 8.4.0, as described above.
2. `packages/rolldown/build.ts` needs an existing `dist`, because `rolldown-plugin-dts` imports
   the workspace `rolldown`. In a fresh worktree, build the binding
   (`node --import @oxc-node/core/register ./build-binding.ts --release`), copy the published
   `rolldown@1.3.4` `dist` plus `src/rolldown-binding.*.node` into `dist/`, then run `build.ts`.
3. n8n: if `codeload.github.com` is unreachable, installing the `wa-sqlite` git dependency fails.
   Fetch that commit with git and point `editor-ui`'s `wa-sqlite` at it with `link:`. Then run
   `pnpm install --filter "n8n-editor-ui..."` and `pnpm exec turbo run build --filter 'n8n-editor-ui^...'`.

## Files

Paths are hardcoded to `/home/user/{outline,n8n,rd-main,rd-poc}`; edit them for another layout.

- `outline.vite.bench.config.mts`, `n8n.vite.bench.config.mts`: copy each into its project as
  `vite.bench.config.mts`, next to the project's own config.
  - `RC_MODE=log`: counts `renderChunk` calls per plugin, and how many returned code.
  - `RC_MODE=noop`: also discards every hook result. Measurement only: dropping Vite's
    `__VITE_IS_MODERN__` rewrite breaks the app.
  - `BENCH_MINIFY=0`: turns minification off.
- `use-rd.sh main|poc|stock`: points each project's `vite` at a rolldown build by symlink.
- `bench.py PROJECT ship|noop|nominify ROUNDS [variants]`: interleaved builds under `time -v`,
  appending JSON lines with wall time, CPU and peak RSS; keeps the first output of each variant.
- `diffout.mjs A B`: compares two outputs, pairing files by name without the content hash. JS is
  reprinted with oxc (no compress or mangle, no whitespace or comments) after neutralizing
  chunk-hash references and UUIDs. `pairdiff.mjs` shows the first difference in one file pair.
- `checkmaps.mjs DIR`: decodes every map, checks generated and original bounds, and checks that
  each name-carrying segment points at that name in `sourcesContent`.
- `checkparse.sh DIR`: runs `node --check` on every JS file.
- `smoke.mjs DIST PREFIX [PAGE]`: serves an output in Chromium and reports page errors, failed
  JS loads and the rendered text.
