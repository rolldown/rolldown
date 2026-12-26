# Configure Inline Chunks

Paste this prompt into your coding agent to configure [Inline Chunks](/in-depth/inline-chunks).

## Example result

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

The agent reports the file count and gzip bytes per page for each `maxSize` it tried, and gives you a local preview URL to try the result.

## Prompt

<div class="prompt">

```md
Configure Rolldown's `output.codeSplitting.inlineChunks` for this project.

The option copies eligible common chunks smaller than `maxSize` into the chunks that use them, which can save JS requests.
`maxSize` counts module sizes in bytes before rendering and minification.
Rolldown uses `declaredModuleSize` from a `transform` hook or, if absent, from a `load` hook.
If neither declares a size, Rolldown counts the UTF-8 bytes in the transformed source.
See https://rolldown.rs/in-depth/inline-chunks.md for details.

## Rules

- Change only the build configuration and any Rolldown or Vite update needed in step 1.
- Ask me before upgrading to a new major version.
- Write build outputs and measurement files outside the project or to a folder Git ignores.
  Tools such as Tailwind CSS scan project files and may generate different CSS if they see the trial builds.

## 1. Set up

- Check the Rolldown version the build resolves, including any overrides.
  Keep existing pins and overrides that resolve a compatible version.
  If you upgrade a pinned dependency, update its pin or override too.
  `inlineChunks` needs Rolldown 1.5.0 or later, which Vite 8.4.4 and later depend on.
  If the build resolves an older version, upgrade within the same major version.
- Build and run the project's tests on its current configuration.
  If either fails, stop and tell me.
- Enable inlining only for a browser application build.
  If the project builds a library or an SSR entry, explain why you left inlining off there.
- For the browser build, check that the output is ESM and that `output.preserveModules` and `experimental.onDemandWrapping` are off.
  `output.strictExecutionOrder` must be `true` or unset.
  If any of these does not hold, leave inlining off and report which setting.
- Check whether code outside the bundle uses any browser entry exports.
  Look for another project, a framework loader, or a script on the host page that depends on them.
  `preserveEntrySignatures: false` lets Rolldown remove unused entry exports, and `'exports-only'` keeps them.
- Inlining requires `preserveEntrySignatures` set explicitly to `false` or `'exports-only'`.
  For a standalone Rolldown browser app with no entry export consumers, set it to `false` in the trials if it is unset.
  If consumers need entry exports, use `'exports-only'`.
  It inlines fewer chunks than `false`, because a common chunk keeps its own file when an entry exports a binding declared in it.
  Keep the setting you used if you enable inlining.
  Vite normally sets it to `false` for a browser app, and React Router framework mode uses `'exports-only'`.
  If the build uses `'strict'` or `'allow-extension'`, keep it, leave inlining off, and report the mode.
- In Rolldown, the option goes under `output.codeSplitting`.
  In a Vite app that only builds for the browser, use `build.rolldownOptions.output.codeSplitting`.
  If the Vite config also builds for SSR, use `environments.client.build.rolldownOptions.output.codeSplitting`.
  Use that same client output section for the strict-execution-order baseline (step 4).
- If the project does not use inlining yet, leave it off until you have measured both baselines in step 4.
- If the config uses `experimentalInlineCommonChunks`, measure the current build using steps 2 and 3.
  Rename the key to `inlineChunks` and keep its value.
  Measure the renamed build and check that the deprecation warning is gone.
  Skip steps 4 and 5.

## 2. Choose the loads to measure

- The initial load of each entry.
- For each entry, choose its most visited routes that load through dynamic imports.
  Include any layout and page chunks needed to open each route.
- If you cannot tell from the code which routes users visit most, ask me.
- If the repository builds several applications, measure each.

## 3. Measure every build from its output

Read the final output chunks, for example in a plugin's `generateBundle` hook with `order: 'post'`, where each chunk has `fileName`, `code`, `imports` and `dynamicImports`.
Gzip each JS file separately.

- Record the number of JS files in the build.
- For each initial load, count the entry chunk and every chunk it reaches through `imports`.
  Record the file count and gzip bytes.
- For each route from each entry, record the file count and gzip bytes it adds to that entry's initial load.
- For each entry, record the file count and gzip bytes for a visit that starts there and opens all measured routes it reaches.
  Count each file once in the visit.
- Record the total gzip bytes of all JS files in the build.
- For Vite, also record the stylesheet count and gzip bytes for each load.
  Include stylesheets linked in the HTML and those loaded with the chunks.
  Gzip each stylesheet separately.

## 4. Build the baselines and the range

- The current configuration.
- The current configuration with `output.strictExecutionOrder: true` and inlining off.
  Enabling inlining turns strict execution order on when it is unset.
- `maxSize` at 4, 8, 16, 24, 32, 48 and 64 KiB.
  Leave `maxDuplicatedSize` at its default of 50 KiB for this first range.
- If the configuration has `codeSplitting.groups` or `manualChunks` that only merge small chunks, also build the range without them.
  Keep groups that serve another purpose, such as a separate vendor chunk for caching.

## 5. Pick the value

- Compare each value with the strict-execution-order baseline.
  Count the files it removes from the visit and the gzip bytes it adds to the visit and to the total.
- If you tried removing small-chunk groups, compare the file counts and gzip bytes with and without those groups.
  Say whether to keep them.
- Look for a value where the added bytes jump but few more files are removed.
  This can happen when a common chunk starts being copied into many files.
  Try a value or two between that value and the one before it.
- If extra copies drive up the total, try a lower `maxDuplicatedSize` on the promising builds.
  A chunk stays separate when its size in bytes times its number of copies beyond the first reaches the cap.
  Use the same size calculation as `maxSize` and estimate the cap from the chunks that account for the extra bytes.
  Try caps around that estimate and keep one if the measured file count and gzip bytes justify it.
- Among the values below the jump, or all values if none jumps, pick the smallest `maxSize` that removes the most files.
  If applications share the configuration, pick a value below the jump of each.
- If no value removes files, leave the option off.

## 6. Check the application

- Set the chosen configuration and run the project's tests.
- Serve the production build locally.
  If you can automate a browser, open each measured page in the current build and the chosen build.
  Compare page behavior and check for new console errors.
  If browser automation is unavailable, give me the URLs to check.
- If enabling inlining changes behavior, run the same check on the strict-execution-order baseline to see whether strict execution order alone causes it.
- When checking Vite pages, compare their styles.
  Inlining can copy a CSS rule into several stylesheets and change which rule wins.
  If rule order changes a style, report the rule and suggest a more specific selector for the rule that should win.
  Leave the CSS files untouched.
  If the styles must keep their order, try `exclude: /\.(css|scss|sass|less|styl|stylus|pcss|postcss|sss)(\?|$)/` and measure again.
- If a difference occurs only with inlining, try excluding the module involved.
  Report the difference so I can follow up at https://github.com/rolldown/rolldown/issues/11040.
- Keep the local preview running and give me its URL.

## 7. Compare with the current configuration

Compare the chosen build with the current configuration using the measurements from step 3.
If you can drive a browser with network throttling, compare the medians of several cold loads and navigations between the measured pages.

- If the project does not use inlining yet, recommend it when initial loads need fewer files.
  If you timed them, also require that they are not slower.
  Treat differences within the spread of your runs as equal.
  Report the timings.
- Say what it costs when moving between pages and for returning visitors after a deploy.
  A changed file makes them download the copies inside it again.

## 8. Report

- Remove anything added only for measuring.
- Report any version updates, a table of the builds and measurements from step 3, the chosen configuration and the reason, the comparison with the current configuration, and the check results.
- If another value favors moving between pages, name it as an alternative.
```

</div>
