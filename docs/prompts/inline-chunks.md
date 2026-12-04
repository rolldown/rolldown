# Configure Inline Chunks

Paste this prompt into your coding agent to measure [Inline Chunks](/in-depth/inline-chunks) in your project.

## What you get

```js [vite.config.js]
import { defineConfig } from 'vite';

export default defineConfig({
  build: {
    rolldownOptions: {
      output: {
        codeSplitting: {
          inlineChunks: {
            maxSize: 24 * 1024, // example value
          },
        },
      },
    },
  },
});
```

The agent picks `maxSize` from builds of your project and reports the JavaScript file count and gzip bytes for each page.
It can also set `maxDuplicatedSize` to keep heavily copied chunks separate.
Try the result on the local preview URL it gives you.

## Prompt

<div class="prompt">

```md
Configure Rolldown's `output.codeSplitting.inlineChunks` for this project by following the steps below.

The option copies eligible common chunks smaller than `maxSize` into the chunks that use them, which can save JS requests.
`maxSize` counts module sizes in bytes before rendering and minification.
Rolldown uses the size of each transformed module or a size reported by a plugin.
See https://rolldown.rs/in-depth/inline-chunks.md for details.

## Rules

- Change only the build configuration and any Rolldown or Vite update needed in step 1.
- Ask me before a major upgrade, such as from Vite 7 to Vite 8.
- Write build outputs and measurement files outside the project or to a folder Git ignores.
  Tools such as Tailwind CSS scan project files and may generate different CSS if they see the trial builds.

## 1. Set up

- Check the Rolldown version the build resolves, including any overrides.
  Keep a compatible pin or override.
  If the build needs an update to support `inlineChunks`, use a release in the current major of Rolldown or Vite that supports it.
- Build and run the project's tests on its current configuration.
  If either fails, stop and tell me.
- Enable inlining only for a browser application build.
  Skip library and SSR builds and explain why.
- Check that the output is ESM and that `output.preserveModules` and `experimental.onDemandWrapping` are off.
  `output.strictExecutionOrder` must be `true` or unset.
  Leave inlining off if any of these settings conflict and report the setting.
- Check whether another project or the runtime uses the entry exports.
  `preserveEntrySignatures: false` lets Rolldown remove unused entry exports.
  Leave inlining off if consumers need those exports and explain why.
- This release requires an effective `preserveEntrySignatures: false`.
  Set it explicitly in a standalone Rolldown browser app if the setting is absent and its entry exports have no consumers.
  Vite normally sets it to `false` for a browser app.
  If the build uses `'exports-only'` (for example, with React Router) or another signature mode, keep the setting, leave inlining off and report that the mode is unsupported.
- Set `inlineChunks` under `output.codeSplitting` in Rolldown or `build.rolldownOptions.output.codeSplitting` in Vite.
- If that config already uses `experimentalInlineCommonChunks`, rename the key to `inlineChunks` and keep its value.
  Measure the old and new builds using steps 2 and 3, skip steps 4 and 5, and check that the build no longer prints the deprecation warning.

## 2. Choose the loads to measure

- The initial load of each entry.
- The routes users visit most that load through dynamic imports.
  Opening a route can load several chunks this way, such as a layout and the page.
  Count them all.
- If the router does not show which pages matter most, ask me.
  If the repository builds several applications, measure each.

## 3. Measure every build from its output

Read the final output chunks, for example in a plugin's `generateBundle` hook with `order: 'post'`, where each chunk has `fileName`, `code`, `imports` and `dynamicImports`.
Gzip each JS file separately.

- Record the number of JS files in the build.
- For each initial load, count the entry chunk and every chunk it reaches through `imports`.
  Record the file count and gzip bytes.
- For each route, record the same measurements for the chunks that open it.
  Count only files the initial load does not already include.
- For a visit that starts with the initial load and opens every measured route, record the file count and gzip bytes, counting each file once.
- Record the total gzip bytes of all JS files in the build.

## 4. Build the baselines and the range

- The current configuration.
- The current configuration with `output.strictExecutionOrder: true` and inlining off.
  Enabling inlining turns strict execution order on when it is unset.
  This baseline shows what strict execution order changes on its own.
- `maxSize` at 4, 8, 16, 24, 32, 48 and 64 KiB.
  Leave `maxDuplicatedSize` unset for this first range.
- If the configuration has `codeSplitting.groups` or `manualChunks` that only merge small chunks, also build the range without them.
  Keep groups that serve another purpose, such as a separate vendor chunk for caching.

## 5. Pick the value

- Compare each value with the strict-execution-order baseline.
  Count the files it removes from the visit and the gzip bytes it adds to the visit and to the total.
- Look for a jump in added bytes with few more files removed.
  This can happen when a common chunk starts being copied into many files.
  Try a value or two between the jump and the value before it.
- If extra copies drive up the total, try a cap with `maxDuplicatedSize` on the promising builds.
  A chunk stays separate when its size in bytes times its number of copies beyond the first reaches the cap.
  Use the same size calculation as `maxSize` and estimate the cap from the chunks that account for the extra bytes.
  Try caps around that estimate and keep one if the measured file count and gzip bytes justify it.
- Among the values below the jump, or all values if none jumps, pick the smallest `maxSize` that removes the most files.
  If applications share the configuration, pick a value below the jump of each.
- If no value removes files, leave the option off.

## 6. Check the application

- Set the chosen configuration and run the project's tests.
- Serve the production build locally and open each measured page.
  Compare with the current configuration and check for new console errors.
- If enabling inlining changes behavior, run the same check on the strict-execution-order baseline to see whether strict execution order alone causes it.
- For a Vite build, compare the pages' styles.
  Inlining can copy a CSS rule into several stylesheets and change which rule wins.
  Prefer styles that work regardless of rule order, such as an override with a more specific selector.
  If the styles must keep their order, try `exclude: /\.(css|scss|sass|less|styl|stylus|pcss|postcss|sss)(\?|$)/` and measure again.
- If a difference occurs only with inlining, try excluding the module involved.
  Report the difference so I can follow up at https://github.com/rolldown/rolldown/issues/11040.
- Keep the local preview running and give me its URL.

## 7. Compare with the current configuration

Compare the chosen build with the current configuration using the measurements from step 3.
If you can drive a browser with network throttling, compare the medians of several cold loads and moves between the measured pages.

- For a new setting, recommend inlining when initial loads need fewer files and run at least as fast.
- Say what it costs when moving between pages and for returning visitors after a deploy.
  A changed file makes them download the copies inside it again.

## 8. Report

- Remove anything added only for measuring.
- Report any version updates, a table of the builds and measurements from step 3, the chosen configuration and the reason, the comparison with the current configuration, and the check results.
- If another value favors moving between pages, name it as an alternative.
```

</div>
